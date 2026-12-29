//! 终端查找条和滚动条上的匹配标记。

use super::*;
use crate::app::terminal::{FIND_OPTIONS_MIN, FindPart};
use winc_theme::TOGGLE_W;

/// 在滚动条轨道上标出匹配的位置，当前匹配用强调色。匹配超过上限时等间隔取样。
pub(super) fn draw_find_marks(
    frame: &mut Frame<'_>,
    app: &App,
    tab: &TermTab,
    find: &crate::app::terminal::TermFind,
    card: Rect,
    view: Rect,
) {
    /// 绘制的标记数量上限（个）：轨道高度的物理像素数远小于该值，超出的标记会落在相同像素上。
    const MAX_MARKS: usize = 2000;
    /// 标记的宽和高（逻辑像素）：宽度小于滚动条滑块，高度保证 1× 屏幕上至少 2 个物理像素。
    const MARK_SIZE: (f32, f32) = (4.0, 2.0);
    let p = &*app.palette;
    let lh = app.fonts.terminal_line_height;
    let content = (tab.display_len() as f32 * lh).max(view.h).max(1.0);
    let x = card.right() - 2.0 - MARK_SIZE.0;
    let mark = |frame: &mut Frame<'_>, at: usize, color: Color| {
        let display = tab.display_of(find.matches[at].0.line) as f32;
        let y = view.y + display * lh / content * view.h;
        let rect = Rect::new(x, y, MARK_SIZE.0, MARK_SIZE.1);
        frame.rect_clipped(rect, 0.0, color, view_clip(card, view));
    };
    let step = (find.matches.len() / MAX_MARKS).max(1);
    for at in (0..find.matches.len()).step_by(step) {
        mark(frame, at, p.search_ruler);
    }
    if let Some(current) = find.current.filter(|&i| i < find.matches.len()) {
        mark(frame, current, p.accent);
    }
}

/// 标记的裁剪范围：纵向为内容区，横向为面板，标记位于内容区右侧的留白内。
fn view_clip(card: Rect, view: Rect) -> Rect {
    Rect::new(card.x, view.y, card.w, view.h)
}

/// 查找条：浮在内容区右上角，与编辑区的查找条样式相同。
///
/// 从左到右是输入框、第几处和共几处、三个选项、上一处、下一处、关闭；没有匹配时上一处、下一处置灰。
pub(super) fn draw_find(app: &mut App, frame: &mut Frame<'_>) {
    let p = &*app.palette;
    let Some(bar) = app.terminal_find_bar() else {
        return;
    };
    let Some(mut find) = app.terminal.find.take() else {
        return;
    };
    let focused = app.focus == Focus::TerminalFind
        && !app.terminal.borrowed()
        && !app.panes.drawing_background;
    // 只绘制细边框：查找条紧邻标签栏，阴影会投到标签栏上。
    frame.rounded(bar, RADIUS_TAB, p.popup_bg);
    stroke_card_border(
        frame,
        p,
        bar.inset(-0.5, -0.5),
        RADIUS_TAB + 0.5,
        bar.inset(-2.0, -2.0),
    );
    let inset = (bar.h - BUTTON_SMALL) / 2.0;
    let button = |i: f32| {
        let x = bar.right() - inset - BUTTON_SMALL - i * (BUTTON_SMALL + BUTTON_GAP);
        Rect::new(x, bar.y + inset, BUTTON_SMALL, BUTTON_SMALL)
    };
    let (close, next, previous) = (button(0.0), button(1.0), button(2.0));
    let hovered = |part| app.pointer.hover == Hover::TerminalHeader(HeaderHit::Find(part));
    let can_step = !find.matches.is_empty();
    let step = if can_step { p.text_muted } else { p.text_dim };
    for (rect, part) in [(previous, FindPart::Previous), (next, FindPart::Next)] {
        draw_button(frame, p, rect, bar, can_step && hovered(part), false);
    }
    draw_button(frame, p, close, bar, hovered(FindPart::Close), false);
    icons::chevron(
        frame,
        center(previous),
        8.0,
        icons::Direction::Up,
        step,
        bar,
    );
    icons::chevron(frame, center(next), 8.0, icons::Direction::Down, step, bar);
    icons::close(frame, center(close), 7.0, p.text_muted, bar);

    // 选项位于按钮左侧，查找条窄于 `FIND_OPTIONS_MIN` 时不显示。
    let option = |i: f32| {
        let x = previous.x - 6.0 - (3.0 - i) * (TOGGLE_W + BUTTON_GAP) + BUTTON_GAP;
        Rect::new(x, previous.y, TOGGLE_W, BUTTON_SMALL)
    };
    let options = [
        (option(0.0), find.options.case_sensitive, FindPart::Case),
        (option(1.0), find.options.whole_word, FindPart::Word),
        (option(2.0), find.options.regex, FindPart::Regex),
    ];
    let show_options = bar.w >= FIND_OPTIONS_MIN;
    if show_options {
        draw_search_options(
            app,
            frame,
            options.map(|(rect, on, part)| (rect, on, hovered(part))),
            bar,
        );
    }
    let count = match (
        find.field.text().is_empty(),
        find.matches.len(),
        find.current,
    ) {
        (true, ..) => String::new(),
        _ if find.invalid => t!("workspace-find-regex-invalid").into(),
        (false, 0, _) if !find.loaded => t!("terminal-find-searching").into(),
        (false, 0, _) => t!("terminal-find-no-results").into(),
        (false, n, Some(i)) => format!("{}/{n}", i + 1),
        (false, n, None) => format!("{n}"),
    };
    let failed = find.invalid || (!count.is_empty() && find.loaded && !can_step);
    let count_color = if failed { p.error } else { p.text_dim };
    // 计数靠选项（没有选项时是按钮）左边，输入框用剩下的宽度。
    let right = if show_options {
        options[0].0.x - 6.0
    } else {
        previous.x - 6.0
    };
    let count_x = right - frame.measure(Font::ui(app.fonts.ui_small), &count);
    ui_text_small(frame, app, count_x, bar, &count, count_color, bar);
    let text_right = if count.is_empty() {
        right
    } else {
        count_x - 10.0
    };
    let left = bar.x + 12.0;
    let field = Rect::new(left, bar.y, (text_right - left).max(0.0), bar.h);
    let caret = draw_bar_field(
        app,
        frame,
        field,
        &mut find.field,
        t!("terminal-find-placeholder"),
        focused,
    );
    if focused && caret.is_some() {
        app.ime.cursor = caret;
    }
    app.terminal.find = Some(find);
    // 排在命中列表最前：查找条覆盖下方内容，优先响应点击。
    let shown = options.into_iter().filter(|_| show_options);
    let hits = shown
        .map(|(rect, _, part)| (rect, HeaderHit::Find(part)))
        .chain([
            (previous, HeaderHit::Find(FindPart::Previous)),
            (next, HeaderHit::Find(FindPart::Next)),
            (close, HeaderHit::Find(FindPart::Close)),
            (bar, HeaderHit::Find(FindPart::Bar)),
        ]);
    let hits: Vec<_> = hits.collect();
    app.hits.terminal.splice(0..0, hits);
}
