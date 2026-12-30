//! 编辑区的说明页：正在读取或打不开的文件、没有打开文件时的欢迎页。

use winc_i18n::t;

use super::*;
use crate::app::StartAction;

/// 一个按钮的操作、文字和宽度。
type Button<'a> = (PlaceholderAction, &'a str, f32);

/// 绘制编辑区不显示文本时的说明页：正中是描边的文档图标、一句原因和可用的操作按钮。
///
/// 第一个按钮是主要操作，可以没有按钮；编辑区高度不足 200 逻辑像素时不绘制图标。
pub(super) fn draw_placeholder(
    app: &mut App,
    frame: &mut Frame<'_>,
    message: impl AsRef<str>,
    actions: &[(PlaceholderAction, &str)],
) {
    let area = app.layout.editor;
    let message = message.as_ref();
    draw_page(app, frame, area, (message, message), actions, None);
}

/// 在 `area` 里绘制等待中的说明页：图标和一句 `message`，没有按钮。
pub(in crate::view) fn draw_waiting(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    message: &str,
) {
    draw_page(app, frame, area, (message, message), &[], None);
}

/// 首段使用自己的视口。点击和绘制以同一个光标和裁剪框计算偏移，不改变全文的恢复位置。
struct PrefixView<'a> {
    draft: Option<&'a winc_editor::Document>,
    rule: text::CellRule,
    clip: Rect,
    rows: usize,
    top: usize,
    origin: f32,
    units: Range<usize>,
    caret: Option<(usize, usize)>,
}

impl<'a> PrefixView<'a> {
    fn new(app: &'a App) -> Option<Self> {
        let area = app.layout.editor;
        let lh = app.fonts.line_height;
        let band = lh.max(app.fonts.ui_small + 8.0);
        let x = app.layout.text.x + app.text_pad();
        let clip = Rect::new(x, area.y, app.layout.text.right() - x, area.h - band);
        if clip.w < app.metrics.cell || clip.h < lh {
            return None;
        }
        let rows = (clip.h / lh).floor() as usize;
        let rule = app.cell_rule(app.editor.active_tab_width());
        let draft = app.prefix_draft();
        let (line, col) =
            draft.map_or((0, 0), |doc| doc.text().pos_to_line_col(doc.selection.head));
        let top = line.saturating_sub(rows - 1);
        let mut origin = x;
        if let Some(doc) = draft.filter(|_| col > 0) {
            let units = if doc.cell_rule(rule.tab_width) == rule {
                doc.col_to_x(line, col, rule.tab_width)
            } else {
                // 索引期间换了字体或控制字符显示方式，旧的列缓存不再适用。
                let content = doc.text().line_content(line);
                text::text_units(content.slice().chars().take(col), 0, rule)
            };
            // 给光标和输入法组字留出空间。横向滚动时各行保持相同的制表位。
            let preedit = text::text_units(app.preedit_at(Focus::Editor).chars(), 0, rule);
            let axis = app.metrics.text_x(x);
            let right = axis.x(units) + (axis.x(preedit) - x).min(clip.w / 2.0) + 3.0;
            origin -= (right - clip.right()).max(0.0);
        }
        let axis = app.metrics.text_x(origin);
        let caret = app.prefix_editable().then_some((line, col));
        Some(Self {
            draft,
            rule,
            clip,
            rows,
            top,
            origin,
            units: axis.units(clip.x)..axis.units(clip.right()) + text::SUB,
            caret,
        })
    }

    /// 返回窗口首字符的列号和从行首算起的定点坐标。长行草稿沿用正文的列索引和窗口缓存。
    fn row(
        &self,
        line: usize,
        raw: Option<&str>,
        chars: &mut Vec<char>,
        cell: f32,
    ) -> Option<(usize, text::RowX)> {
        chars.clear();
        if let Some(doc) = self.draft {
            if line >= doc.text().line_count() {
                return None;
            }
            if doc.text().line_len(line) > MAX_LINE_CHARS
                && doc.cell_rule(self.rule.tab_width) == self.rule
                && let Some(span) =
                    doc.long_line_span_units(line, self.units.clone(), self.rule.tab_width)
            {
                chars.extend_from_slice(&span.chars);
                let row = text::RowX::of(chars, span.units, self.rule, text::Gaps::NONE);
                return Some((span.col, row));
            }
            chars.extend(doc.text().line_content(line).slice().chars());
        } else {
            let columns = (self.clip.w / cell.max(1.0)).ceil() as usize + 1;
            chars.extend(raw?.chars().take(columns));
        }
        Some((0, text::RowX::of(chars, 0, self.rule, text::Gaps::NONE)))
    }
}

impl App {
    /// 只命中实际绘制的首段行。底部的读取进度和剩余空白不属于正文。
    pub(crate) fn prefix_caret_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let view = PrefixView::new(self)?;
        view.caret?;
        let row = ((y - view.clip.y) / self.fonts.line_height) as usize;
        if !view.clip.contains(x, y) || row >= view.rows {
            return None;
        }
        let line = view.top + row;
        let raw = self.reading_lines().and_then(|mut lines| lines.nth(line));
        let (first, positions) = view.row(line, raw, &mut Vec::new(), self.metrics.cell)?;
        let units = self.metrics.text_x(view.origin).units(x);
        Some((line, first + positions.col_at(units)))
    }
}

/// 草稿独立显示输入法组字，候选框跟随实际绘出的插入点。
pub(super) fn draw_reading_lines(app: &mut App, frame: &mut Frame<'_>, index: usize) -> bool {
    let mut cursor = None;
    let shown = draw_prefix(app, frame, index, &mut cursor);
    if shown && cursor.is_some() {
        app.ime.cursor = cursor;
    }
    shown
}

/// 只绘制可见行，沿用正文的字宽、制表位和控制字符绘制。底部留一行说明范围和进度。
fn draw_prefix(app: &App, frame: &mut Frame<'_>, index: usize, cursor: &mut Option<Rect>) -> bool {
    let mut lines = app.reading_lines();
    let Some(view) = PrefixView::new(app) else {
        return false;
    };
    if lines.is_none() && view.draft.is_none() {
        return false;
    }
    let layout = &app.layout;
    let area = layout.editor;
    let lh = app.fonts.line_height;
    let clip = view.clip;
    let x = view.origin;
    let p = &*app.palette;
    let doc = &app.editor.documents[index];
    let mut chars = Vec::new();
    let mut number = String::new();
    // 用户删空首段后仍须显示插入点，不能退回读取进度页。
    let mut visible = view.draft.is_some();
    frame.surface(area, p.editor_bg);
    let axis = app.metrics.text_x(x);
    let style = LineStyle {
        tokens: &[],
        faded: &[],
        brackets: &[],
    };
    for i in 0..view.rows {
        let line = view.top + i;
        let raw = lines.as_mut().and_then(Iterator::next);
        let Some((first, positions)) = view.row(line, raw, &mut chars, app.metrics.cell) else {
            break;
        };
        let row = Rect::new(x, clip.y + i as f32 * lh, clip.w, lh);
        let baseline = baseline_in(row, app.metrics.mono.ascent, app.metrics.mono.descent);
        if app.line_numbers_shown() {
            number.clear();
            let _ = write!(number, "{}", line + 1);
            let left =
                layout.gutter.right() - GUTTER_PADDING - number.len() as f32 * app.metrics.cell;
            frame.text(
                Font::mono(app.fonts.code),
                (left, baseline),
                &number,
                p.gutter_text,
                layout.gutter,
            );
        }
        let gaps = text::Gaps::NONE;
        if !visible {
            visible = chars.iter().enumerate().any(|(i, c)| {
                !c.is_whitespace()
                    && !c.is_control()
                    && positions.x_of(i + 1) > positions.x_of(i)
                    && axis.x(positions.x_of(i)) < clip.right()
            });
        }
        draw_glyph_run(
            app,
            frame,
            (&chars, 0..chars.len()),
            style,
            (x, baseline),
            (&positions, gaps),
            clip,
        );
        if let Some((_, col)) = view.caret.filter(|&(at, _)| at == line)
            && app.focus == Focus::Editor
            && !app.panes.drawing_background
        {
            let caret = axis.x(positions.x_of(col.saturating_sub(first)));
            *cursor = Some(draw_caret(app, frame, caret, None, row.y, baseline, clip));
        }
    }
    if !visible {
        frame.surface(area, p.editor_bg);
        return false;
    }
    let footer = Rect::new(area.x, clip.bottom(), area.w, area.h - clip.h);
    let fraction = app.reading_progress(doc.id).unwrap_or(0.0);
    let percent = (fraction * 100.0) as u32;
    let info = if view.caret.is_some() {
        t!("editor-reading-prefix-editable", percent = percent)
    } else {
        t!("editor-reading-prefix", percent = percent)
    };
    frame.surface(footer, p.editor_bg);
    frame.rect(Rect::new(footer.x, footer.y, footer.w, 1.0), p.border);
    frame.rect(
        Rect::new(footer.x, footer.y, footer.w * fraction, 2.0),
        p.accent,
    );
    ui_text_small(
        frame,
        app,
        footer.x + 10.0,
        footer,
        &info,
        p.text_dim,
        footer,
    );
    true
}

/// 绘制正在读取的说明页：文件名 `name`、读了百分之几，下面是读了 `fraction`（0 到 1）的进度条。
pub(super) fn draw_reading(app: &mut App, frame: &mut Frame<'_>, name: &str, fraction: f32) {
    let percent = (fraction * 100.0) as u32;
    let message = t!("editor-reading-progress", name = name, percent = percent);
    // 按 100% 时的宽度居中，百分数变化时文字不左右移动。
    let widest = t!("editor-reading-progress", name = name, percent = 100);
    let area = app.layout.editor;
    draw_page(app, frame, area, (&message, &widest), &[], Some(fraction));
}

/// 说明页在区域 `editor` 里的布局：`anchor` 是决定原因居中位置的文字，`bar` 是进度条读了多少。
fn draw_page(
    app: &mut App,
    frame: &mut Frame<'_>,
    editor: Rect,
    (message, anchor): (&str, &str),
    actions: &[(PlaceholderAction, &str)],
    bar: Option<f32>,
) {
    // 远端主机上的文件不提供交给本机程序的操作，除非它所在的目录挂载在本机
    // （`remote.localFolders`）：此时这些操作作用于本机上的那一份。
    let remote = (app.editor.active())
        .and_then(|doc| doc.path.as_deref())
        .is_some_and(|path| winc_backend::is_remote(path) && app.local_folder(path).is_none());
    let local_only = |action: PlaceholderAction| {
        matches!(
            action,
            PlaceholderAction::OpenWithDefaultApp | PlaceholderAction::Reveal
        )
    };
    // 插件模块关闭或文件没有扩展名时不能在插件市场中搜索。单个字符的扩展名几乎匹配全部插件，
    // 也不提供。
    let searchable = app.plugins_enabled()
        && (app.editor.active())
            .and_then(|doc| doc.path.as_deref())
            .and_then(std::path::Path::extension)
            .is_some_and(|extension| extension.len() > 1);
    let kept: Vec<(PlaceholderAction, &str)> = (actions.iter().copied())
        .filter(|&(action, _)| !(remote && local_only(action)))
        .filter(|&(action, _)| action != PlaceholderAction::SearchMarketplace || searchable)
        .collect();
    let actions = kept.as_slice();

    // 图标、原因与按钮的尺寸及间距（逻辑像素）。
    const ICON: (f32, f32) = (30.0, 38.0);
    const MESSAGE_H: f32 = 20.0;
    const BUTTON_H: f32 = 28.0;
    const GAP: f32 = 8.0;
    const BAR: (f32, f32) = (200.0, 4.0);

    let p = &*app.palette;
    let icon_h = if editor.h >= 200.0 {
        ICON.1 + 18.0
    } else {
        0.0
    };
    let max = editor.w - 48.0;
    // 一行放不下的按钮排到下一行，每行单独居中。
    let mut rows: Vec<(f32, Vec<Button<'_>>)> = Vec::new();
    for &(action, label) in actions {
        let w = (frame.measure(Font::ui(app.fonts.ui_small), label) + 24.0).round();
        match rows.last_mut() {
            Some((row_w, row)) if *row_w + GAP + w <= max => {
                *row_w += GAP + w;
                row.push((action, label, w));
            }
            _ => rows.push((w, vec![(action, label, w)])),
        }
    }
    let buttons_h = match (rows.is_empty(), bar) {
        (false, _) => 18.0 + (BUTTON_H + GAP) * rows.len() as f32 - GAP,
        (true, Some(_)) => 18.0 + BAR.1,
        (true, None) => 0.0,
    };
    let total = icon_h + MESSAGE_H + buttons_h;
    let cx = editor.x + editor.w / 2.0;
    let mut y = (editor.y + (editor.h - total) / 2.0).round();

    if icon_h > 0.0 {
        let x = (cx - ICON.0 / 2.0).round();
        icons::document(frame, (x, y), ICON, p.text_dim, editor);
        y += icon_h;
    }

    let message = ellipsize(frame, message, app.fonts.ui, max);
    let anchor = ellipsize(frame, anchor, app.fonts.ui, max);
    let w = frame.measure(Font::ui(app.fonts.ui), &anchor);
    let row = Rect::new(editor.x, y, editor.w, MESSAGE_H);
    ui_text(
        frame,
        app,
        (cx - w / 2.0).round(),
        row,
        &message,
        p.text_muted,
        editor,
    );
    y = row.bottom() + 18.0;

    if let Some(fraction) = bar {
        let w = BAR.0.min(max);
        let track = Rect::new((cx - w / 2.0).round(), y, w.round(), BAR.1);
        let radius = BAR.1 / 2.0;
        frame.rect_clipped(track, radius, p.accent.alpha(p.accent.a * 0.3), editor);
        let filled = Rect::new(
            track.x,
            y,
            (track.w * fraction.clamp(0.0, 1.0)).round(),
            BAR.1,
        );
        if filled.w > 0.0 {
            frame.rect_clipped(filled, radius, p.accent, editor);
        }
    }

    let mut hits = Vec::with_capacity(actions.len());
    for (row_w, row) in rows {
        let mut x = (cx - row_w / 2.0).round();
        for (action, label, w) in row {
            let rect = Rect::new(x, y, w, BUTTON_H);
            let (background, color) = if hits.is_empty() {
                (p.accent_fill, p.text_on_accent)
            } else {
                (p.selected_inactive, p.text)
            };
            frame.rect_clipped(rect, RADIUS_ROW, background, editor);

            if app.pointer.hover == Hover::Placeholder(action) {
                frame.rect_clipped(rect, RADIUS_ROW, p.hover, editor);
            }

            ui_text_small(frame, app, rect.x + 12.0, rect, label, color, editor);
            hits.push((rect, action));
            x = rect.right() + GAP;
        }
        y += BUTTON_H + GAP;
    }

    app.hits.placeholder = hits;
}

/// 绘制打开了目录但没有标签时的欢迎页：几条常用操作，前面是图标，快捷键放在圆角键帽里；
/// 点击一项执行该命令，悬停时铺底色。
pub(super) fn draw_welcome(app: &mut App, frame: &mut Frame<'_>) {
    #[derive(Clone, Copy)]
    enum Icon {
        Open,
        OpenFile,
        New,
        Find,
        Quick,
        Sidebar,
        Settings,
    }

    // 只有 macOS 的选择器能同时选文件和目录，其他平台上打开文件和打开目录是两项。
    let mut items = if cfg!(target_os = "macos") {
        vec![(Icon::Open, t!("editor-welcome-open"), Action::OpenFile)]
    } else {
        vec![
            (
                Icon::OpenFile,
                t!("editor-welcome-open-file"),
                Action::OpenFile,
            ),
            (
                Icon::Open,
                t!("editor-welcome-open-folder"),
                Action::OpenFolder,
            ),
        ]
    };
    items.extend([
        (Icon::New, t!("editor-welcome-new-file"), Action::NewFile),
        (
            Icon::Quick,
            t!("editor-welcome-go-to-file"),
            Action::QuickOpen,
        ),
        (
            Icon::Find,
            t!("editor-welcome-find-in-files"),
            Action::FindInFiles,
        ),
        (
            Icon::Sidebar,
            t!("editor-welcome-toggle-sidebar"),
            Action::ToggleSidebar,
        ),
        (
            Icon::Settings,
            t!("editor-welcome-settings"),
            Action::Settings,
        ),
    ]);
    // 一行的高度与整列的最小宽度（逻辑像素）。英文标签搭配较长快捷键（如 Ctrl+Shift+F12）
    // 可能超过默认宽度，按实际文字和键帽宽度自适应，避免重叠。
    const ROW: f32 = 36.0;
    const MIN_WIDTH: f32 = 280.0;
    const LABEL_LEFT: f32 = 32.0;
    const KEYCAP_GAP: f32 = 24.0;

    let p = &*app.palette;
    let editor = app.layout.editor;
    let rows: Vec<_> = items
        .into_iter()
        .map(|(icon, action, key)| (icon, action, key, winc_keymap::shortcut(key)))
        .collect();
    let content_width = rows.iter().fold(MIN_WIDTH, |widest, (_, action, _, key)| {
        let label_w = frame.measure(Font::ui(app.fonts.ui), action);
        let key_w = key
            .as_deref()
            .map_or(0.0, |k| KEYCAP_GAP + keycap_width(app, frame, k));
        widest.max((LABEL_LEFT + label_w + key_w).ceil())
    });
    let width = content_width.min((editor.w - 32.0).max(200.0));
    let left = (editor.x + (editor.w - width) / 2.0).round();
    let top = (editor.y + (editor.h - rows.len() as f32 * ROW) / 2.0).round();

    let mut hits = Vec::with_capacity(rows.len());
    for (i, (icon, action, key, shortcut)) in rows.into_iter().enumerate() {
        let row = Rect::new(left, top + i as f32 * ROW, width, ROW);
        let (cx, cy) = (row.x + 10.0, icon_center_y(app, row, app.fonts.ui));
        let color = p.text_muted;
        // 悬停底色左右各多出 8，使图标与底色边缘留出间距；上下各收进 4，相邻两行的底色之间
        // 留出空隙。点击范围与底色相同。
        let target = StartAction::Command(key);
        let pill = row.inset(-8.0, 4.0);
        if app.pointer.hover == Hover::Start(target) {
            frame.rect_clipped(pill, RADIUS_ROW, p.hover, editor);
        }
        hits.push((pill, target));

        match icon {
            Icon::Open => icons::folder(frame, (cx - 7.5, cy - 6.0), true, color, editor),
            Icon::OpenFile => icons::files(frame, (cx, cy), 1.0, color, editor),
            Icon::New => icons::new_file(frame, (cx - 6.0, cy - 7.5), color, editor),
            Icon::Find => icons::search(frame, (cx, cy), 1.0, color, editor),
            Icon::Quick => icons::files(frame, (cx, cy), 1.0, color, editor),
            Icon::Sidebar => icons::sidebar(frame, (cx, cy), true, color, editor),
            Icon::Settings => icons::gear(frame, (cx, cy), color, editor),
        }

        ui_text(
            frame,
            app,
            row.x + LABEL_LEFT,
            row,
            action,
            p.text_muted,
            editor,
        );
        if let Some(key) = shortcut {
            draw_keycap(app, frame, row, &key, editor);
        }
    }
    app.hits.start = hits;
}
