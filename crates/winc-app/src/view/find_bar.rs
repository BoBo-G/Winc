//! 查找条：浮在编辑区右上角，第一行是查找输入框和选项、翻页按钮，展开后第二行是替换输入框。

use winc_i18n::t;

use super::*;
use crate::app::{Focus, SearchHistorySource};
use crate::icons::Direction;
use winc_layout::{PANEL_FIELD, PanelParts, SearchButton, SearchParts};

/// 绘制一处匹配的底色，`current` 为真时使用更醒目的当前匹配底色。
pub(in crate::view) fn draw_match(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    radius: f32,
    current: bool,
    clip: Rect,
) {
    let fill = if current {
        p.search_current
    } else {
        p.search_match
    };
    frame.rect_clipped(rect, radius, fill, clip);
}

/// 两处查找框的展开箭头跟随替换行转动。
pub(super) fn draw_expand_button(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    share: f32,
    enabled: bool,
    hovered: bool,
) {
    draw_button(frame, p, rect, clip, enabled && hovered, false);
    let color = if enabled { p.text_muted } else { p.text_dim };
    icons::chevron_turned(
        frame,
        center(rect),
        6.5,
        share * std::f32::consts::FRAC_PI_2,
        color,
        clip,
    );
}

/// 框内替换操作只在悬停时铺底，禁用时保留图标位置。
pub(super) fn draw_replace_button(
    frame: &mut Frame<'_>,
    p: &Palette,
    rect: Rect,
    clip: Rect,
    button: SearchButton,
    enabled: bool,
    hovered: bool,
) {
    draw_button(frame, p, rect, clip, enabled && hovered, false);
    let color = if enabled { p.text_muted } else { p.text_dim };
    let icon = if button == SearchButton::ReplaceAll {
        icons::replace_all
    } else {
        icons::replace_one
    };
    icon(frame, center(rect), color, clip);
}

/// 绘制各查询框共用的搜索历史下拉按钮。
pub(super) fn draw_history_button(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    hovered: bool,
    source: SearchHistorySource,
) {
    let p = &*app.palette;
    let active = app.overlays.menu_button == Some(MenuButton::SearchHistory(source));
    draw_button(frame, p, rect, clip, hovered, active);
    let color = if active {
        p.accent
    } else if app.state.search_history.is_empty() {
        p.text_dim
    } else {
        p.text_muted
    };
    icons::history(frame, center(rect), color, clip);
}

/// 绘制查找条（⌘F、⌥⌘F）：浮在编辑区右上角，内含查找输入框，展开后含替换输入框。
pub(super) fn draw_search(app: &mut App, frame: &mut Frame<'_>) {
    // 绘制时需要更新输入框中记录的几何信息：先将输入框从 `app` 中取出，绘制后放回。
    let mut find = std::mem::take(&mut app.bars.find.input);
    let mut replace = std::mem::take(&mut app.bars.find.replace_input);
    let parts = app.layout.search_parts();
    let count = match_count(app, frame, parts.query.w);
    // 有多行的文字先按输入框的宽度折好行（宽度与高度无关），查找条两行的高度按行数定，绘制时
    // 继续使用折好的行。单行的文字按单行输入框绘制，不折行。
    let wraps = {
        let find_w = parts.query.w - count.width;
        let mut wrap = |field: &mut TextField, width: f32, focus: Focus| {
            (width > 0.0 && field.text().contains('\n'))
                .then(|| wrap_ui_area(app, frame, width, field, app.focus == focus))
        };
        (
            wrap(&mut find, find_w, Focus::Search),
            wrap(&mut replace, parts.replace_text_area().w, Focus::Replace),
        )
    };
    let lines = |wrap: &Option<AreaWrap>| wrap.as_ref().map_or(1, AreaWrap::lines);
    app.set_find_field_lines((lines(&wraps.0), lines(&wraps.1)));
    let caret = draw_search_bar(app, frame, (&mut find, &mut replace), count, wraps);
    app.bars.find.input = find;
    app.bars.find.replace_input = replace;

    if caret.is_some() {
        app.ime.cursor = caret;
    }
}

struct MatchCount {
    text: String,
    color: Color,
    can_step: bool,
    invalid: bool,
    width: f32,
}

/// 表格按单元格计数。计数文案和操作状态取自同一次查询。
fn match_count(app: &App, frame: &mut Frame<'_>, available: f32) -> MatchCount {
    let p = &*app.palette;
    let search = &app.bars.search;
    let (matches, current, searching, incomplete, invalid) = if app.find_pending() {
        (0, None, true, false, false)
    } else if app.table_find_active() {
        let table = &app.preview.table_search;
        (
            table.total(),
            table.current_index(),
            !table.is_complete(),
            table.exceeds_limit(),
            table.error().is_some(),
        )
    } else {
        app.document_count().unwrap_or_else(|| {
            (
                search.total_matches(),
                search.current,
                !search.is_counted(),
                search.gave_up(),
                search.error().is_some(),
            )
        })
    };
    let more = if incomplete { "+" } else { "" };
    let mut text = match (matches, current) {
        (0, _) if search.query.is_empty() => String::new(),
        _ if invalid => t!("workspace-find-regex-invalid").to_owned(),
        (0, _) if searching => t!("workspace-find-searching").to_owned(),
        (0, _) => t!("workspace-find-no-results").to_owned(),
        (_, Some(i)) => format!("{}/{matches}{more}", i + 1),
        (_, None) => t!("workspace-find-count", count = matches, more = more),
    };
    if matches > 0 && searching && !invalid {
        text.push('…');
    }
    let failed = invalid || (!search.query.is_empty() && matches == 0 && !searching);
    // 输入区至少保留 64 像素，避免计数把查询文字挤出视口。
    let width = frame.measure(Font::ui(app.fonts.ui_small), &text) + 8.0;
    MatchCount {
        width: if text.is_empty() || available - width < 64.0 {
            0.0
        } else {
            width
        },
        text,
        color: if failed { p.error } else { p.text_dim },
        can_step: matches > 0 && !invalid,
        invalid,
    }
}

/// 在 `area` 中绘制查找条的一个输入框，返回有焦点时的光标矩形。
///
/// 文字有多行时按折好的行 `wrap` 绘制，文字行在第一行的高度上居中，超出高度时纵向滚动。
/// 只有一行时按单行输入框绘制在第一行。
fn draw_find_field(
    app: &App,
    frame: &mut Frame<'_>,
    area: Rect,
    field: &mut TextField,
    wrap: Option<AreaWrap>,
    placeholder: &str,
    focused: bool,
) -> Option<Rect> {
    let Some(wrap) = wrap else {
        let row = Rect::new(area.x, area.y, area.w, PANEL_FIELD);
        return draw_form_field(app, frame, row, field, placeholder, focused);
    };
    let pad = (PANEL_FIELD - AREA_LINE) / 2.0;
    let lines = Rect::new(
        area.x,
        area.y + pad,
        area.w,
        (area.h - 2.0 * pad).max(AREA_LINE),
    );
    frame.within(area, |frame| {
        draw_ui_area(app, frame, lines, field, wrap, placeholder, focused)
    })
}

/// 绘制查找条的内容，返回有焦点的输入框的光标矩形（供输入法候选框定位）。
///
/// 第一行放查询和导航，第二行放替换内容和操作。多行文字沿用测量高度时的折行结果。
fn draw_search_bar(
    app: &App,
    frame: &mut Frame<'_>,
    (find, replace): (&mut TextField, &mut TextField),
    count: MatchCount,
    (find_wrap, replace_wrap): (Option<AreaWrap>, Option<AreaWrap>),
) -> Option<Rect> {
    let p = &*app.palette;
    let bar = app.layout.search;
    let parts = app.layout.search_parts();
    let hovered = |button| app.pointer.hover == Hover::Search(button);
    let share = app.bars.find.replace_share();
    draw_card(frame, p, bar, RADIUS_BAR, p.popup_bg);

    let focused = app.focus == Focus::Search;
    field_box(app, frame, parts.field, p.popup_bg, focused, count.invalid);
    draw_expand_button(
        frame,
        p,
        parts.expand,
        bar,
        share,
        app.can_replace(),
        hovered(SearchButton::Expand),
    );
    draw_history_button(
        app,
        frame,
        parts.history,
        bar,
        hovered(SearchButton::History),
        SearchHistorySource::FindBar,
    );

    let mut text_area = parts.query;
    text_area.w -= count.width;
    if count.width > 0.0 {
        let row = Rect::new(text_area.right(), text_area.y, count.width, PANEL_FIELD);
        ui_text_small(frame, app, row.x + 8.0, row, &count.text, count.color, row);
    }
    let placeholder = t!("workspace-find-placeholder");
    let caret = draw_find_field(app, frame, text_area, find, find_wrap, placeholder, focused);

    draw_navigation(app, frame, &parts, count.can_step);
    if parts.replace_field.h <= 0.0 {
        return caret;
    }

    // 与侧栏一样，按完整行高排版，从查询框下方滑出。裁剪区域给焦点描边留一像素。
    let mut input = parts.replace_field;
    let clip = input.inset(-1.0, -1.0);
    let height = app.bars.find.replace_height();
    input.y = input.bottom() - height;
    input.h = height;
    let replace_caret = frame.within(clip, |frame| {
        frame.with_opacity(share, |frame| {
            let focused = app.focus == Focus::Replace;
            field_box(app, frame, input, p.popup_bg, focused, false);
            let area = PanelParts::text_area(input, parts.replace_one.x);
            let caret = draw_find_field(
                app,
                frame,
                area,
                replace,
                replace_wrap,
                t!("workspace-find-replace-placeholder"),
                focused,
            );
            for button in [SearchButton::ReplaceOne, SearchButton::ReplaceAll] {
                let mut rect = parts.rect(button);
                rect.y += input.y - parts.replace_field.y;
                draw_replace_button(frame, p, rect, bar, button, count.can_step, hovered(button));
            }
            caret
        })
    });
    caret.or(replace_caret)
}

/// 查找选项和导航按钮共用布局提供的命中区域，窄窗格中随工具行下移。
fn draw_navigation(app: &App, frame: &mut Frame<'_>, parts: &SearchParts, can_step: bool) {
    let p = &*app.palette;
    let bar = app.layout.search;
    let search = &app.bars.search;
    let hovered = |button| app.pointer.hover == Hover::Search(button);
    let toggles = [
        (
            parts.case_toggle,
            search.case_sensitive,
            hovered(SearchButton::Case),
        ),
        (
            parts.word_toggle,
            search.whole_word,
            hovered(SearchButton::Word),
        ),
        (
            parts.regex_toggle,
            search.regex,
            hovered(SearchButton::Regex),
        ),
    ];
    draw_search_options(app, frame, toggles, bar);

    if parts.filter.y == parts.prev.y {
        let x = (parts.filter.right() + parts.prev.x) * 0.5;
        frame.rect(
            Rect::new(x, parts.prev.y + 3.0, 1.0, parts.prev.h - 6.0),
            p.popup_border,
        );
    }
    let step = if can_step { p.text_muted } else { p.text_dim };
    for button in [SearchButton::Prev, SearchButton::Next] {
        let rect = parts.rect(button);
        draw_button(frame, p, rect, bar, can_step && hovered(button), false);
    }
    let on = app.bars.find.filter_lines;
    let filter_usable = app.find_in_text();
    draw_toggle(
        frame,
        p,
        parts.filter,
        bar,
        filter_usable && hovered(SearchButton::Filter),
        on,
    );
    let filter_color = match (filter_usable, on) {
        (false, _) => p.text_dim,
        (true, true) => p.accent,
        (true, false) => p.text_muted,
    };
    icons::filter(frame, center(parts.filter), filter_color, bar);
    let dock_usable = !search.query.is_empty() && app.active_searchable_document().is_some();
    draw_button(
        frame,
        p,
        parts.dock,
        bar,
        dock_usable && hovered(SearchButton::Dock),
        false,
    );
    let dock_color = if dock_usable {
        p.text_muted
    } else {
        p.text_dim
    };
    icons::panel(
        frame,
        center(parts.dock),
        app.result_tab_right(None),
        dock_color,
        bar,
    );
    draw_button(
        frame,
        p,
        parts.close,
        bar,
        hovered(SearchButton::Close),
        false,
    );
    icons::chevron(frame, center(parts.prev), 6.5, Direction::Up, step, bar);
    icons::chevron(frame, center(parts.next), 6.5, Direction::Down, step, bar);
    icons::close(frame, center(parts.close), 7.0, p.text_muted, bar);
}
