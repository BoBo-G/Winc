//! 共用控件的绘制，包括菜单值、开关、分段控件、按钮和勾选项。
//!
//! 这里只绘制，控件的位置、状态和点击区域由调用方决定。

use super::*;

const POPUP_LEFT: f32 = 10.0;
const POPUP_ARROW: f32 = 16.0;
const POPUP_PADDING: f32 = POPUP_LEFT + POPUP_ARROW + SETTINGS_GLYPH_PAD;

/// 菜单控件容纳宽度为 `text_width` 的文字所需的总宽度，不超过 `available`。
///
/// 文字宽度向上取整，避免绘制时扣除边距和箭头后比实测宽度略窄而触发省略。
pub(in crate::view) fn popup_width(text_width: f32, available: f32) -> f32 {
    (text_width.max(0.0).ceil() + POPUP_PADDING).min(available.max(0.0))
}

/// 菜单控件扣除边距和箭头后可显示文字的宽度。
pub(in crate::view) fn popup_text_width(width: f32) -> f32 {
    (width - POPUP_PADDING).max(0.0)
}

/// 绘制点击后弹出菜单的值：平时是一段右对齐的淡色文本（未选择时 `dim` 为真，颜色更淡），
/// 其后一对上下小箭头表示可选；悬停时铺悬停底色。
///
/// 不绘制边框，样式与字体名等其他设置项一致。
pub(in crate::view) fn popup_value(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    dim: bool,
    hovered: bool,
    clip: Rect,
) {
    let arrows = popup_text(app, frame, rect, text, dim, hovered, clip);
    icons::up_down(frame, arrows, app.palette.text_dim, clip);
}

/// 绘制 [`popup_value`] 中除箭头以外的部分，返回箭头的中心。
pub(in crate::view) fn popup_text(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    dim: bool,
    hovered: bool,
    clip: Rect,
) -> (f32, f32) {
    let p = &*app.palette;
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
    let area = Rect::new(
        rect.x + POPUP_LEFT,
        rect.y,
        (rect.w - POPUP_LEFT - SETTINGS_GLYPH_PAD).max(0.0),
        rect.h,
    );
    let room = Rect::new(area.x, area.y, popup_text_width(rect.w), area.h);
    let text = ellipsize(frame, text, app.fonts.ui, room.w);
    let w = frame.measure(Font::ui(app.fonts.ui), &text);
    let color = if dim { p.text_dim } else { p.text_muted };
    ui_text(frame, app, room.right() - w, room, &text, color, room);
    (area.right() - 3.0, rect.y + rect.h / 2.0)
}

/// 绘制开关 `track`：圆角底色，开启时为强调色、圆钮在右侧，关闭时为灰色、圆钮在左侧。
///
/// `t` 是开启程度：0 为关闭，1 为开启，切换途中在两者之间，圆钮和强调色随之过渡。
pub(in crate::view) fn switch(frame: &mut Frame<'_>, p: &Palette, track: Rect, t: f32, clip: Rect) {
    let radius = track.h / 2.0;
    frame.rect_clipped(track, radius, p.switch_off, clip);
    if t > 0.0 {
        frame.rect_clipped(track, radius, p.accent.alpha(p.accent.a * t), clip);
    }
    let knob = track.h - 4.0;
    let left = track.x + 2.0;
    let x = left + (track.right() - 2.0 - knob - left) * t;
    let knob = Rect::new(x, track.y + 2.0, knob, knob);
    frame.rect_clipped(knob, knob.h / 2.0, p.switch_knob, clip);
}

/// 绘制分段控件的底槽 `track` 和其中凸起的一段 `slot`（没有选中项时为 `None`），各段的文字由
/// 调用方压在上面。`under` 是控件下面的底色，凸起段的颜色据此算出。
pub(in crate::view) fn segment_track(
    frame: &mut Frame<'_>,
    p: &Palette,
    track: Rect,
    under: Color,
    slot: Option<Rect>,
    clip: Rect,
) {
    frame.rect_clipped(track, RADIUS_ROW + 2.0, p.hover, clip);
    let track_bg = super::workspace::panel::over(under, p.hover);
    let (raised, edge) = super::workspace::panel::segment_colors(p, track_bg);
    if let Some(slot) = slot {
        frame.rect_clipped(slot, RADIUS_ROW, edge, clip);
        frame.rect_clipped(slot.inset(0.5, 0.5), RADIUS_ROW - 0.5, raised, clip);
    }
}

/// 对话框、提示框底部按钮的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::view) enum ButtonRole {
    /// 主按钮：强调色实底、白色文字，按回车等同于点击该按钮。
    Primary,
    /// 默认的危险主按钮（如「移到废纸篓」「删除分支」）：实心错误色配亮字。
    PrimaryDestructive,
    /// 其他按钮：浅灰底。
    Normal,
    /// 非默认的危险操作（如「不保存」）：浅灰底，文字用错误色。
    Destructive,
}

/// 按文字定宽的对话框、提示框按钮的宽度（逻辑像素）：文字（字号 `size`）加两边的留白，不窄于
/// [`DIALOG_BUTTON_W`]。
pub(in crate::view) fn fitted_button_w(frame: &mut Frame<'_>, size: f32, text: &str) -> f32 {
    (frame.measure(Font::ui(size), text) + 2.0 * DIALOG_BUTTON_PAD).max(DIALOG_BUTTON_W)
}

/// 返回按钮文字居中后的起点，进度条两侧的文字共用同一起点。
fn button_text_x(app: &App, frame: &mut Frame<'_>, rect: Rect, text: &str) -> f32 {
    let width = frame.measure(Font::ui(app.fonts.ui), text);
    (center(rect).0 - width / 2.0).round()
}

/// 绘制对话框、提示框底部的一个按钮，文字居中。
///
/// `enabled` 为假时按钮不响应悬停。主按钮不可用时改为灰底淡字，而不用减淡的强调色填充：
/// 减淡后的强调色与可用状态不易区分。
pub(in crate::view) fn draw_action_button(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    role: ButtonRole,
    enabled: bool,
    hovered: bool,
) {
    let (fill, color) = action_colours(&app.palette, role, enabled, hovered);
    frame.rounded(rect, RADIUS_ROW, fill);
    let at = button_text_x(app, frame, rect, text);
    ui_text(frame, app, at, rect, text, color, rect);
}

pub(in crate::view) fn action_colours(
    p: &Palette,
    role: ButtonRole,
    enabled: bool,
    hovered: bool,
) -> (Color, Color) {
    let hovered = enabled && hovered;
    match (role, enabled, hovered) {
        (_, false, _) => (p.hover, p.text_dim),
        (ButtonRole::Primary, true, false) => (p.accent_fill, p.text_on_accent),
        (ButtonRole::Primary, true, true) => (p.accent_fill.alpha(0.85), p.text_on_accent),
        (ButtonRole::PrimaryDestructive, true, _) => (p.danger_fill(hovered), p.text_on_accent),
        (ButtonRole::Normal, true, false) => (p.hover, p.text),
        (ButtonRole::Normal, true, true) => (p.selected_inactive, p.text),
        (ButtonRole::Destructive, true, false) => (p.hover, p.error),
        (ButtonRole::Destructive, true, true) => (p.selected_inactive, p.error),
    }
}

/// 绘制显示进度的主按钮，文字居中：灰底上从左向右铺强调色，宽度占按钮的 `fraction`（0 到 1）。
///
/// 强调色上的文字用白色，其余部分用正文色，文字跨过进度的边界时两侧各自清晰。进行中的按钮不可按，
/// 不响应悬停。
pub(in crate::view) fn draw_progress_button(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    fraction: f32,
) {
    let p = &*app.palette;
    frame.rounded(rect, RADIUS_ROW, p.hover);
    let split = (rect.x + rect.w * fraction.clamp(0.0, 1.0)).round();
    let filled = Rect::new(rect.x, rect.y, split - rect.x, rect.h);
    let rest = Rect::new(split, rect.y, rect.right() - split, rect.h);
    frame.rect_clipped(rect, RADIUS_ROW, p.accent_fill, filled);
    let at = button_text_x(app, frame, rect, text);
    ui_text(frame, app, at, rect, text, p.text_on_accent, filled);
    ui_text(frame, app, at, rect, text, p.text, rest);
}

/// 在 `row` 中绘制一行勾选项，返回名称右端的 x 坐标。
///
/// 勾选框的左边与 `row` 的左边对齐，名称跟在勾选框之后。
pub(in crate::view) fn draw_check_option(
    app: &App,
    frame: &mut Frame<'_>,
    row: Rect,
    text: &str,
    on: bool,
) -> f32 {
    let p = &*app.palette;
    let at = (row.x + 6.0, row.y + row.h / 2.0);
    let state = on.then_some(true);
    icons::checkbox(
        frame,
        at,
        state,
        p.accent,
        p.text_dim,
        p.text_on_accent,
        row,
    );
    ui_text(frame, app, row.x + 20.0, row, text, p.text, row)
}

/// 绘制按钮底色：按下（`on`）时用中性的选中色，悬停时再叠加一层浅色；超出 `clip` 的部分不绘制。
pub(in crate::view) fn draw_button(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    hovered: bool,
    on: bool,
) {
    if on {
        frame.rect_clipped(rect, RADIUS_ROW, p.selected_inactive, clip);
    }
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
}

/// 绘制选项开关（`Aa`、`ab`、`.*`）的底色：打开时用淡强调色，悬停时再叠加一层浅色。
pub(in crate::view) fn draw_toggle(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    hovered: bool,
    on: bool,
) {
    if on {
        frame.rect_clipped(rect, RADIUS_ROW, p.selected, clip);
    }
    draw_button(frame, p, rect, clip, hovered, false);
}

/// 绘制查找选项的三个开关：区分大小写 `Aa`、全字匹配 `ab`、正则 `.*`。
///
/// 查找条和搜索面板共用这一控件。`toggles` 的每一项依次为：位置、是否开启、鼠标是否悬停。
pub(in crate::view) fn draw_search_options(
    app: &App,
    frame: &mut Frame<'_>,
    toggles: [(Rect, bool, bool); 3],
    clip: Rect,
) {
    let p = &*app.palette;

    for (i, (rect, on, hovered)) in toggles.into_iter().enumerate() {
        draw_toggle(frame, p, rect, clip, hovered, on);
        let color = if on { p.accent } else { p.text_muted };
        let (cx, cy) = center(rect);

        match i {
            0 => {
                let w = frame.measure(Font::ui(app.fonts.ui_small), "Aa");
                ui_text_small(frame, app, cx - w / 2.0, rect, "Aa", color, clip);
            }
            1 => {
                let w = frame.measure(Font::ui(app.fonts.ui_small), "ab");
                let raised = Rect::new(rect.x, rect.y - 2.0, rect.w, rect.h);
                ui_text_small(frame, app, cx - w / 2.0, raised, "ab", color, clip);
                icons::word_bracket(frame, (cx, cy + 6.0), 13.0, color, clip);
            }
            _ => icons::regex(frame, (cx, cy), color, clip),
        }
    }
}

/// 绘制带旋转图标的进行中按钮（如「正在下载…」「正在克隆…」）。
pub(in crate::view) fn draw_busy_pill(app: &App, frame: &mut Frame<'_>, rect: Rect, label: &str) {
    let p = &*app.palette;
    let text = ellipsize(frame, label, app.fonts.ui, (rect.w - 28.0).max(0.0));
    frame.rounded(rect, RADIUS_ROW, p.accent.alpha(0.12));
    let tw = frame.measure(Font::ui(app.fonts.ui), &text);
    let start = (center(rect).0 - (18.0 + tw) / 2.0).max(rect.x + 8.0);
    icons::refresh_turned(
        frame,
        (start + 6.0, center(rect).1),
        icons::spin_turn(),
        p.accent,
        rect,
    );
    ui_text(frame, app, start + 18.0, rect, &text, p.accent, rect);
}
