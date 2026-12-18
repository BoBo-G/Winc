//! 原生 CPUI Markdown 接口调试视图绘制。
//!
//! 严格遵循 Winc 原生界面设计语言：
//! - 无框柔底输入框与像素对齐聚焦外环（`field_box`）
//! - 统一分段切换轨道（`segment_track`），取代传统下划线页签
//! - `group_bg` + `RADIUS_CARD` 无边框分组卡片与内缩 `separator` 细分隔线
//! - 无框悬停工具按钮（`draw_button`）与设置页风格强调色 `+ 添加` 操作行
//! - 带真实模糊投影的浮层卡片菜单（`draw_card_frame`）
//! - 请求体与响应体均支持 JSON / XML 语法高亮、逻辑行号栏与细滚动条；所有悬停接入 `Hover::Api`

use cpui_render::{Color, Font, Frame, Rect};
use winc_api::{
    BodyFormat, Endpoint, ParamRow, detect_body_format, parse_form_pairs, parse_multipart_pairs,
};

use crate::app::api::{
    API_METHODS, ApiDropdown, ApiEditTarget, ApiHit, ApiRequestTab, ApiResponseTab,
};
use crate::app::{App, Focus, Hover};
use crate::field::TextField;
use crate::icons;
use crate::layout::scrollbar_thumb;
use crate::theme::{Palette, RADIUS_CARD, RADIUS_POPUP, RADIUS_ROW};
use crate::view::controls::segment_track;
use crate::view::fields::{
    AREA_LINE, AreaSyntax, draw_area_field_mono, draw_form_field, draw_json_highlighted_line,
    draw_xml_highlighted_line, wrap_area_field_mono,
};
use crate::view::{
    draw_button, draw_card_frame, ellipsize, field_box, label, ui_text, ui_text_small,
};

const EP_STRIP_H: f32 = 34.0;
const REQ_BAR_H: f32 = 50.0;
const PATH_BAR_H: f32 = 34.0;
const HEADER_H: f32 = 38.0;
const ROW_H: f32 = 32.0;
const CODE_LINE_H: f32 = 20.0;
const PAD: f32 = 18.0;

/// 绘制原生 Markdown 接口调试视图（填充 `area`），同时刷新本帧 `app.hits.api` 与滚动几何。
pub(in crate::view) fn draw(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    app.ensure_api_parsed();
    app.hits.api.clear();
    app.api.area = area;
    app.api.dropdown_rect = None;

    if area.w <= 1.0 || area.h <= 1.0 {
        return;
    }

    let p = app.palette.clone();
    frame.rect_clipped(area, 0.0, p.editor_bg, area);

    let mut top = area.y;

    // 1. 单文件包含多个接口时（例如 GET + HEAD），展示紧凑的一行原生胶囊切换条
    let ep_count = app.api.parsed.as_ref().map_or(0, |d| d.endpoints.len());
    if ep_count > 1 && area.bottom() - top > EP_STRIP_H + 100.0 {
        let strip = Rect::new(area.x, top, area.w, EP_STRIP_H);
        draw_endpoint_strip(app, frame, strip);
        frame.rect_clipped(
            Rect::new(area.x + PAD, strip.bottom() - 1.0, (area.w - PAD * 2.0).max(0.0), 1.0),
            0.0,
            p.separator,
            area,
        );
        top = strip.bottom();
    }

    // 2. 全宽主调试工作台（统一请求栏 + 请求区 + 响应区）
    let main = Rect::new(area.x, top, area.w, (area.bottom() - top).max(0.0));
    if main.h <= 1.0 {
        return;
    }
    let method_anchor = draw_workspace(app, frame, main);

    // 3. 顶层原生浮层下拉菜单（HTTP 方法）
    if app.api.dropdown == ApiDropdown::Method
        && let Some(anchor) = method_anchor
    {
        draw_method_dropdown(app, frame, anchor, area);
    }
}

#[inline]
fn is_hovered(app: &App, hit: ApiHit) -> bool {
    app.pointer.hover == Hover::Api(hit)
}

/// 当单份 `.md` 包含多个接口时，在顶部按 Winc 面板标签风格绘制横向切换胶囊。
fn draw_endpoint_strip(app: &mut App, frame: &mut Frame<'_>, strip: Rect) {
    let p = app.palette.clone();
    let selected = app.api_selected_index();
    let items: Vec<(String, String)> = app
        .api
        .parsed
        .as_ref()
        .map(|d| {
            d.endpoints
                .iter()
                .map(|ep| {
                    let method = ep
                        .request
                        .as_ref()
                        .map_or("API", |r| r.method.as_str())
                        .to_owned();
                    (method, ep.name.clone())
                })
                .collect()
        })
        .unwrap_or_default();

    let mut x = strip.x + PAD;
    let right_limit = strip.right() - PAD;
    let pill_h = 24.0;
    let py = strip.y + (strip.h - pill_h) / 2.0;

    for (idx, (method, name)) in items.iter().enumerate() {
        if x >= right_limit - 36.0 {
            break;
        }
        let hit = ApiHit::Endpoint(idx);
        let short = short_method(method);
        let badge_w = frame.measure(Font::ui(10.5), short) + 8.0;
        let max_name_w = (right_limit - x - badge_w - 24.0).clamp(24.0, 220.0);
        let shown = ellipsize(frame, name, app.fonts.ui_small, max_name_w);
        let name_w = frame.measure(Font::ui(app.fonts.ui_small), &shown);
        let pill_w = (6.0 + badge_w + 5.0 + name_w + 10.0).min(right_limit - x);
        let pill = Rect::new(x, py, pill_w, pill_h);

        let active = idx == selected;
        let hovered = is_hovered(app, hit);
        draw_button(frame, &p, pill, strip, hovered && !active, active);

        let m_color = method_color(&p, method);
        let badge = Rect::new(pill.x + 5.0, pill.y + 4.0, badge_w, pill.h - 8.0);
        frame.rect_clipped(badge, 4.0, m_color.alpha(0.14), strip);
        let sw = frame.measure(Font::ui(10.5), short);
        label(
            frame,
            app,
            10.5,
            (badge.x + (badge.w - sw) / 2.0, badge),
            short,
            m_color,
            strip,
        );

        ui_text_small(
            frame,
            app,
            badge.right() + 5.0,
            pill,
            &shown,
            if active || hovered {
                p.text
            } else {
                p.text_muted
            },
            strip,
        );
        app.hits.api.push((pill, hit));
        x = pill.right() + 6.0;
    }
}

/// 绘制主调试工作台，返回方法按钮矩形（供方法下拉弹层定位）。
fn draw_workspace(app: &mut App, frame: &mut Frame<'_>, main: Rect) -> Option<Rect> {
    if main.w <= 24.0 || main.h <= 24.0 {
        return None;
    }
    let p = app.palette.clone();
    let Some(ep) = app.api_selected_endpoint().cloned() else {
        draw_empty_state(app, frame, main);
        return None;
    };

    // 1. 顶部原生一体式请求栏（`field_box` 柔底 + `accent_fill` 主按钮）
    let req_bar = Rect::new(main.x, main.y, main.w, REQ_BAR_H);
    let method_anchor = draw_request_bar(app, frame, req_bar, &ep);
    let mut split_top = req_bar.bottom();

    // 1.5 按需路径参数条：仅当 URL 含 `{xxx}` 或 `:xxx` 占位符时出现，平时完全隐藏不占位
    let path_params = app.active_path_params();
    if !path_params.is_empty() && main.bottom() - split_top > PATH_BAR_H + 120.0 {
        let path_bar = Rect::new(main.x, split_top, main.w, PATH_BAR_H);
        draw_path_params_bar(app, frame, path_bar, &path_params);
        split_top = path_bar.bottom();
    }

    // 2. 上下分栏：支持鼠标拖动分隔线（双击恢复自适应）；无请求体接口默认压缩上半区把更多空间让给响应
    let rest = Rect::new(
        main.x,
        split_top,
        main.w,
        (main.bottom() - split_top).max(0.0),
    );
    app.api.split_area = rest;
    let body_fmt = ep
        .request
        .as_ref()
        .map_or(BodyFormat::None, detect_body_format);
    let min_pane = 112.0_f32.min((rest.h * 0.45).max(40.0));
    let req_h = if let Some(ratio) = app.api.split_ratio {
        (rest.h * ratio)
            .round()
            .clamp(min_pane, (rest.h - min_pane).max(min_pane))
    } else if app.api.req_tab == ApiRequestTab::Body && body_fmt == BodyFormat::None {
        (HEADER_H + 80.0).clamp(min_pane, (rest.h * 0.36).max(min_pane))
    } else {
        (rest.h * 0.48)
            .round()
            .clamp(min_pane, (rest.h - min_pane).max(min_pane))
    };
    let req_panel = Rect::new(rest.x, rest.y, rest.w, req_h.min(rest.h));
    let resp_panel = Rect::new(
        rest.x,
        req_panel.bottom(),
        rest.w,
        (rest.h - req_panel.h).max(0.0),
    );

    draw_request_panel(app, frame, req_panel, &ep);
    if resp_panel.h > 28.0 {
        draw_response_panel(app, frame, resp_panel, &ep);
        let div_active = is_hovered(app, ApiHit::SplitDivider) || app.api_dragging_split();
        let (div_h, div_color) = if div_active {
            (2.0, p.accent)
        } else {
            (1.0, p.separator)
        };
        frame.rect_clipped(
            Rect::new(
                rest.x + PAD,
                resp_panel.y - div_h / 2.0,
                (rest.w - PAD * 2.0).max(0.0),
                div_h,
            ),
            if div_active { 1.0 } else { 0.0 },
            div_color,
            rest,
        );
        let div_hit = Rect::new(rest.x, resp_panel.y - 4.0, rest.w, 8.0).intersect(rest);
        app.hits.api.push((div_hit, ApiHit::SplitDivider));
    }

    Some(method_anchor)
}

fn draw_empty_state(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    let p = app.palette.clone();
    let cy = area.y + area.h / 2.0 - 24.0;
    let msg = "当前文档中暂无接口定义";
    let w = frame.measure(Font::ui(app.fonts.ui), msg);
    let row = Rect::new(area.x, cy, area.w, 24.0);
    ui_text(
        frame,
        app,
        area.x + (area.w - w) / 2.0,
        row,
        msg,
        p.text_muted,
        area,
    );

    let sub = "请切换到「源码」补充 ```http 请求块，或按 ⇧⌘P 导入 OpenAPI / Bruno";
    let sw = frame.measure(Font::ui(app.fonts.ui_small), sub);
    let sub_row = Rect::new(area.x, cy + 28.0, area.w, 22.0);
    ui_text_small(
        frame,
        app,
        area.x + (area.w - sw) / 2.0,
        sub_row,
        sub,
        p.text_dim,
        area,
    );
}

fn draw_request_bar(app: &mut App, frame: &mut Frame<'_>, bar: Rect, ep: &Endpoint) -> Rect {
    let p = app.palette.clone();
    let method = ep.request.as_ref().map_or("GET", |r| r.method.as_str());
    let m_color = method_color(&p, method);

    let field_h = 32.0;
    let fy = bar.y + (bar.h - field_h) / 2.0;

    // 右侧：主操作按钮 [▶ 发送] / [■ 取消]（与 Winc 其余主按钮一致：`accent_fill` + `RADIUS_ROW`）
    let busy = app.http_busy();
    let send_label = if busy { "取消" } else { "发送" };
    let send_w = (frame.measure(Font::ui(app.fonts.ui), send_label) + 40.0).max(80.0);
    let send_rect = Rect::new(bar.right() - PAD - send_w, fy, send_w, field_h);
    let send_hovered = is_hovered(app, ApiHit::SendRequest);
    let send_base = if busy { p.error } else { p.accent_fill };
    let send_bg = if send_hovered {
        send_base.alpha((send_base.a * 0.90).clamp(0.0, 1.0))
    } else {
        send_base
    };
    let send_ink = crate::theme::readable(p.text_on_accent, send_bg, 4.5);
    frame.rect_clipped(send_rect, RADIUS_ROW, send_bg, bar);
    let icon_center = (send_rect.x + 16.0, send_rect.y + send_rect.h / 2.0);
    if busy {
        frame.rect_clipped(
            Rect::new(icon_center.0 - 4.0, icon_center.1 - 4.0, 8.0, 8.0),
            1.5,
            send_ink,
            bar,
        );
    } else {
        icons::play(frame, icon_center, send_ink, bar);
    }
    ui_text(
        frame,
        app,
        send_rect.x + 27.0,
        send_rect,
        send_label,
        send_ink,
        bar,
    );
    app.hits.api.push((send_rect, ApiHit::SendRequest));

    // 左侧一体式输入条：沿用 Winc 原生 `field_box`（平时无框柔底，聚焦时出现 1 物理像素强调色外环）
    let combo = Rect::new(
        bar.x + PAD,
        fy,
        (send_rect.x - 10.0 - (bar.x + PAD)).max(120.0),
        field_h,
    );
    let url_focused = app.focus == Focus::ApiField && app.api.editing == Some(ApiEditTarget::Url);
    field_box(app, frame, combo, p.editor_bg, url_focused, false);

    // 方法选择区（按方法文字实际宽度自适应，确保 DELETE / OPTIONS 不贴近下拉箭头）
    let method_text_w = frame.measure(Font::ui(app.fonts.ui), method);
    let method_w = (method_text_w + 42.0).clamp(76.0, (combo.w * 0.38).max(76.0));
    let method_rect = Rect::new(combo.x + 2.0, combo.y + 2.0, method_w - 2.0, combo.h - 4.0);
    let m_hover =
        is_hovered(app, ApiHit::MethodButton) || app.api.dropdown == ApiDropdown::Method;
    if m_hover {
        frame.rect_clipped(method_rect, RADIUS_ROW - 1.0, p.hover, bar);
    }
    let dot_r = 3.0;
    frame.rect_clipped(
        Rect::new(
            method_rect.x + 9.0,
            method_rect.y + method_rect.h / 2.0 - dot_r,
            dot_r * 2.0,
            dot_r * 2.0,
        ),
        dot_r,
        m_color,
        bar,
    );
    ui_text(
        frame,
        app,
        method_rect.x + 20.0,
        method_rect,
        method,
        m_color,
        bar,
    );
    icons::chevron(
        frame,
        (method_rect.right() - 10.0, method_rect.y + method_rect.h / 2.0),
        7.5,
        icons::Direction::Down,
        p.text_dim,
        bar,
    );
    app.hits.api.push((method_rect, ApiHit::MethodButton));

    // 方法与 URL 之间的短竖线（14px 居中，与标签栏分隔线同比例）
    let div_x = combo.x + method_w + 2.0;
    frame.rect_clipped(
        Rect::new(div_x, combo.y + (combo.h - 14.0) / 2.0, 1.0, 14.0),
        0.0,
        p.separator,
        bar,
    );

    // URL 输入区
    let url_hit = Rect::new(
        div_x + 2.0,
        combo.y,
        (combo.right() - div_x - 2.0).max(40.0),
        combo.h,
    );
    let inner = url_hit.inset(9.0, 2.0);
    let mut field = std::mem::take(&mut app.api.url_field);
    let caret = draw_form_field(
        app,
        frame,
        inner,
        &mut field,
        "https://api.example.com/v1/... 或 {{base_url}}/...",
        url_focused,
    );
    app.api.url_field = field;
    if let Some(c) = caret {
        app.ime.cursor = Some(c);
    }
    app.hits.api.push((url_hit, ApiHit::UrlField));

    Rect::new(combo.x, combo.y, method_w + 4.0, combo.h)
}

/// 当 URL 包含 `{id}` / `:id` 路径占位符时，按需在请求栏下方绘制一行紧凑的路径参数填值条。
fn draw_path_params_bar(
    app: &mut App,
    frame: &mut Frame<'_>,
    bar: Rect,
    params: &[(String, String)],
) {
    let p = app.palette.clone();
    let label_txt = "路径参数";
    let lw = frame.measure(Font::ui(app.fonts.ui_small), label_txt);
    let mut x = bar.x + PAD;
    ui_text_small(frame, app, x, bar, label_txt, p.text_dim, bar);
    x += lw + 12.0;

    let right_limit = bar.right() - PAD;
    let field_h = 24.0;
    let fy = bar.y + (bar.h - field_h) / 2.0;
    let count = params.len().max(1);
    let per_slot = ((right_limit - x) / count as f32).clamp(110.0, 260.0);

    for (idx, (name, val)) in params.iter().enumerate() {
        if x + 90.0 > right_limit {
            break;
        }
        let key_tag = format!("{{{name}}}");
        let kw = frame.measure(Font::ui(app.fonts.ui_small), &key_tag);
        ui_text_small(frame, app, x, bar, &key_tag, p.syntax_property, bar);
        x += kw + 6.0;

        let input_w = (per_slot - kw - 18.0)
            .clamp(76.0, 180.0)
            .min((right_limit - x).max(0.0));
        if input_w < 48.0 {
            break;
        }
        let rect = Rect::new(x, fy, input_w, field_h);
        let target = ApiEditTarget::PathParam(idx);
        let hit = ApiHit::PathParam(idx);
        let active = app.focus == Focus::ApiField && app.api.editing == Some(target);
        if active {
            frame.within(bar, |frame| {
                field_box(app, frame, rect, p.editor_bg, true, false);
            });
            let inner = rect.inset(7.0, 1.0);
            let mut field = std::mem::take(&mut app.api.cell_field);
            let caret = draw_form_field(app, frame, inner, &mut field, "填写路径值…", true);
            app.api.cell_field = field;
            if let Some(c) = caret {
                app.ime.cursor = Some(c);
            }
        } else {
            field_box(app, frame, rect, p.editor_bg, false, false);
            let shown = if val.is_empty() { "填写路径值…" } else { val.as_str() };
            let ink = if val.is_empty() { p.text_dim } else { p.text };
            let elided = ellipsize(frame, shown, app.fonts.ui_small, (rect.w - 14.0).max(0.0));
            ui_text_small(frame, app, rect.x + 7.0, rect, &elided, ink, bar);
        }
        app.hits.api.push((rect.intersect(bar), hit));
        x = rect.right() + 12.0;
    }
}

fn draw_request_panel(app: &mut App, frame: &mut Frame<'_>, panel: Rect, ep: &Endpoint) {
    let header_count = ep.request.as_ref().map_or(0, |r| r.headers.len());
    let body_fmt = ep
        .request
        .as_ref()
        .map_or(BodyFormat::None, detect_body_format);

    let header_label = if header_count > 0 {
        format!("请求头 ({header_count})")
    } else {
        "请求头".to_owned()
    };
    let req_tabs = [
        (ApiRequestTab::Body, "请求体".to_owned()),
        (ApiRequestTab::Headers, header_label),
        (ApiRequestTab::Preview, "解析预览".to_owned()),
    ];

    // 顶部控制条：左侧为原生分段控件 [请求体 | 请求头 | 解析预览]；
    // 当处于「请求体」且宽度足够时，右侧同一行直接放格式分段 [无 | JSON | Form | ...] 与「格式化」，减少一层工具栏高度
    let bar = Rect::new(panel.x, panel.y, panel.w, HEADER_H);
    let seg_h = 22.0;
    let seg_pad = 2.0;
    let sy = bar.y + (bar.h - seg_h) / 2.0;

    let left_track = draw_tab_segment(
        app,
        frame,
        bar.x + PAD,
        sy,
        seg_h,
        seg_pad,
        bar,
        &req_tabs,
        app.api.req_tab,
        ApiHit::ReqTab,
    );

    let mut content_top = bar.bottom();
    if app.api.req_tab == ApiRequestTab::Body {
        let fmt_need = measure_body_format_strip(frame, app, body_fmt);
        let inline_fits = left_track.right() + 14.0 + fmt_need <= bar.right() - PAD;
        if inline_fits {
            let right_x = bar.right() - PAD - fmt_need;
            draw_body_format_controls(app, frame, right_x, sy, seg_h, seg_pad, bar, body_fmt);
        } else {
            let sub = Rect::new(panel.x, bar.bottom(), panel.w, 34.0);
            let sub_sy = sub.y + (sub.h - seg_h) / 2.0;
            draw_body_format_controls(
                app,
                frame,
                sub.x + PAD,
                sub_sy,
                seg_h,
                seg_pad,
                sub,
                body_fmt,
            );
            content_top = sub.bottom();
        }
    }

    let content = Rect::new(
        panel.x,
        content_top + 2.0,
        panel.w,
        (panel.bottom() - content_top - 10.0).max(0.0),
    );
    app.api.req_rect = content;

    match app.api.req_tab {
        ApiRequestTab::Body => draw_request_body_content(app, frame, content, ep, body_fmt),
        ApiRequestTab::Headers => draw_request_headers_table(app, frame, content, ep),
        ApiRequestTab::Preview => draw_resolved_preview(app, frame, content),
    }
}

fn measure_body_format_strip(frame: &mut Frame<'_>, app: &App, current_fmt: BodyFormat) -> f32 {
    let mut track_w = 4.0;
    for fmt in BodyFormat::ALL {
        let w = (frame.measure(Font::ui(app.fonts.ui_small), fmt.label()) + 16.0).max(34.0);
        track_w += w;
    }
    // 宽度保持恒定，不随 JSON 校验中间态增减，避免编辑时顶栏折行跳动
    if current_fmt == BodyFormat::Json {
        track_w + 62.0
    } else {
        track_w
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_body_format_controls(
    app: &mut App,
    frame: &mut Frame<'_>,
    start_x: f32,
    sy: f32,
    seg_h: f32,
    seg_pad: f32,
    clip: Rect,
    current_fmt: BodyFormat,
) {
    let p = app.palette.clone();
    let mut seg_rects: Vec<(BodyFormat, Rect)> = Vec::with_capacity(BodyFormat::ALL.len());
    let mut sx = start_x + seg_pad;
    for fmt in BodyFormat::ALL {
        let w = (frame.measure(Font::ui(app.fonts.ui_small), fmt.label()) + 16.0).max(34.0);
        seg_rects.push((fmt, Rect::new(sx, sy, w, seg_h)));
        sx += w;
    }
    let track = Rect::new(
        start_x,
        sy - seg_pad,
        (sx - start_x + seg_pad).min((clip.right() - PAD - start_x).max(0.0)),
        seg_h + seg_pad * 2.0,
    );
    let active_slot = seg_rects
        .iter()
        .find(|(f, _)| *f == current_fmt)
        .map(|(_, r)| *r);
    segment_track(frame, &p, track, p.editor_bg, active_slot, clip);

    for (fmt, r) in seg_rects {
        if r.right() > track.right() + 0.5 {
            break;
        }
        let hit = ApiHit::BodyFormat(fmt);
        let active = fmt == current_fmt;
        let hovered = is_hovered(app, hit);
        if hovered && !active {
            frame.rect_clipped(r, RADIUS_ROW, p.hover.alpha(p.hover.a * 0.6), clip);
        }
        let lbl = fmt.label();
        let tw = frame.measure(Font::ui(app.fonts.ui_small), lbl);
        let ink = if active || hovered {
            p.text
        } else {
            p.text_muted
        };
        ui_text_small(frame, app, r.x + (r.w - tw) / 2.0, r, lbl, ink, clip);
        app.hits.api.push((r.intersect(clip), hit));
    }

    if current_fmt == BodyFormat::Json {
        let bx = track.right() + 8.0;
        let fmt_w = 54.0;
        if bx + fmt_w <= clip.right() - PAD + 2.0 {
            let fmt_rect = Rect::new(bx, sy - 1.0, fmt_w, seg_h + 2.0);
            draw_subtle_button(app, frame, fmt_rect, "格式化", clip, ApiHit::FormatBodyJson);
        }
    }
}

fn draw_request_body_content(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    ep: &Endpoint,
    current_fmt: BodyFormat,
) {
    let p = app.palette.clone();
    if area.h <= 16.0 {
        return;
    }

    if current_fmt == BodyFormat::None {
        let card = Rect::new(
            area.x + PAD,
            area.y,
            (area.w - PAD * 2.0).max(40.0),
            area.h.clamp(48.0, 76.0),
        );
        frame.rect_clipped(card, RADIUS_CARD, p.group_bg, area);
        let hint = "当前无请求体 · 可在上方切换 JSON / Form / Multipart / XML / Text";
        let hw = frame.measure(Font::ui(app.fonts.ui_small), hint);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - hw) / 2.0).max(12.0),
            card,
            hint,
            p.text_dim,
            card,
        );
        app.api.req_max_scroll = 0.0;
        return;
    }

    if matches!(current_fmt, BodyFormat::FormUrlEncoded | BodyFormat::Multipart) {
        draw_form_body_table(app, frame, area, ep, current_fmt == BodyFormat::Multipart);
        return;
    }

    let (placeholder, syntax) = match current_fmt {
        BodyFormat::Json => (
            "输入 JSON 请求体，编辑后自动同步到 Markdown 文档…",
            AreaSyntax::Json,
        ),
        BodyFormat::Xml => ("输入 XML 请求正文…", AreaSyntax::Xml),
        BodyFormat::Text => ("输入纯文本请求正文…", AreaSyntax::Plain),
        BodyFormat::None | BodyFormat::FormUrlEncoded | BodyFormat::Multipart => {
            ("", AreaSyntax::Plain)
        }
    };

    let box_rect = Rect::new(
        area.x + PAD,
        area.y,
        (area.w - PAD * 2.0).max(40.0),
        area.h.max(48.0),
    );
    let focused = app.focus == Focus::ApiField && app.api.editing == Some(ApiEditTarget::Body);
    let json_err = current_fmt == BodyFormat::Json && !app.api.body_json_valid;
    // 沿用 Winc 原生 `field_box`：常态为柔底无外框，聚焦呈现细强调环，JSON 语法错呈现细红环
    field_box(app, frame, box_rect, p.editor_bg, focused, json_err);

    let logical_lines = app.api.body_field.text().lines().count().max(1);
    let gutter_w = line_gutter_width(logical_lines);
    let gutter_x = box_rect.x + 10.0;
    let text_x = gutter_x + gutter_w + 12.0;
    let inner = Rect::new(
        text_x,
        box_rect.y + 8.0,
        (box_rect.right() - text_x - 12.0).max(32.0),
        (box_rect.h - 16.0).max(20.0),
    );

    // 行号栏与正文之间一道极细竖线
    frame.rect_clipped(
        Rect::new(
            gutter_x + gutter_w + 5.0,
            box_rect.y + 8.0,
            1.0,
            (box_rect.h - 16.0).max(0.0),
        ),
        0.0,
        p.separator.alpha(p.separator.a * 0.7),
        box_rect,
    );

    let mut field = std::mem::replace(&mut app.api.body_field, TextField::multiline());
    let wrap = wrap_area_field_mono(app, frame, inner.w, &mut field, focused);
    let content_h = wrap.lines() as f32 * AREA_LINE + 8.0;
    app.api.req_max_scroll = (content_h - inner.h).max(0.0);
    let caret = draw_area_field_mono(
        app,
        frame,
        inner,
        Some((gutter_x, gutter_w)),
        &mut field,
        wrap,
        placeholder,
        focused,
        syntax,
        false,
    );
    let scroll_y = field.view.scroll;
    app.api.body_field = field;
    if let Some(c) = caret {
        app.ime.cursor = Some(c);
    }
    // JSON 语法有误时在编辑框右下角给出不占位柔和胶囊提示（不会令顶栏换行跳动）
    if json_err && box_rect.w > 140.0 && box_rect.h > 44.0 {
        let err_txt = "JSON 格式有误";
        let ew = frame.measure(Font::ui(11.0), err_txt) + 20.0;
        let pill = Rect::new(box_rect.right() - ew - 10.0, box_rect.bottom() - 26.0, ew, 20.0);
        frame.rect_clipped(pill, 5.0, p.error.alpha(0.14), box_rect);
        frame.rect_clipped(
            Rect::new(pill.x + 6.0, pill.y + 7.5, 5.0, 5.0),
            2.5,
            p.error,
            box_rect,
        );
        label(frame, app, 11.0, (pill.x + 15.0, pill), err_txt, p.error, box_rect);
    }
    app.hits.api.push((box_rect, ApiHit::BodyField));
    if content_h > inner.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 2, box_rect.inset(2.0, 5.0), scroll_y, content_h, inner.h);
    }
}

/// 按 Winc 设置页分组卡片风格绘制 `Form` / `Multipart` 键值表格。
fn draw_form_body_table(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    ep: &Endpoint,
    is_multipart: bool,
) {
    let p = app.palette.clone();
    let mut pairs: Vec<(String, String)> = ep
        .request
        .as_ref()
        .map(|req| {
            if is_multipart {
                parse_multipart_pairs(&req.body)
            } else {
                parse_form_pairs(&req.body)
            }
        })
        .unwrap_or_default();
    if let Some(draft) = &app.api.pending_form {
        pairs.push(draft.clone());
    }

    let card = Rect::new(
        area.x + PAD,
        area.y,
        (area.w - PAD * 2.0).max(200.0),
        area.h.max(40.0),
    );
    let head_h = 28.0;
    let action_h = 34.0;
    let body_rows_h = if pairs.is_empty() {
        ROW_H + 4.0
    } else {
        pairs.len() as f32 * ROW_H + 4.0
    };
    let ideal_card_h = (head_h + body_rows_h).min((card.h - action_h).max(head_h + ROW_H));
    let card_box = Rect::new(card.x, card.y, card.w, ideal_card_h);
    frame.rect_clipped(card_box, RADIUS_CARD, p.group_bg, area);

    let pad_x = 12.0;
    let inner_w = (card_box.w - pad_x * 2.0).max(160.0);
    let c_del = 26.0;
    let c_type = if is_multipart { 60.0 } else { 0.0 };
    let flex = (inner_w - c_del - c_type).max(100.0);
    let c_key = (flex * 0.34).round();
    let c_val = (flex - c_key).max(60.0);
    let x0 = card_box.x + pad_x;

    let head = Rect::new(card_box.x, card_box.y, card_box.w, head_h);
    ui_text_small(frame, app, x0 + 6.0, head, "字段名", p.text_dim, card_box);
    if is_multipart {
        ui_text_small(frame, app, x0 + c_key + 6.0, head, "类型", p.text_dim, card_box);
        ui_text_small(
            frame,
            app,
            x0 + c_key + c_type + 6.0,
            head,
            "值 / 文件路径",
            p.text_dim,
            card_box,
        );
    } else {
        ui_text_small(frame, app, x0 + c_key + 6.0, head, "值", p.text_dim, card_box);
    }
    frame.rect_clipped(
        Rect::new(x0, head.bottom() - 1.0, inner_w, 1.0),
        0.0,
        p.separator,
        card_box,
    );

    let body = Rect::new(
        card_box.x,
        head.bottom(),
        card_box.w,
        (card_box.h - head.h).max(0.0),
    );
    if pairs.is_empty() {
        let hint = if is_multipart {
            "暂无表单字段，点击下方「+ 添加字段」或「+ 上传文件」"
        } else {
            "暂无表单字段，点击下方「+ 添加字段」新增"
        };
        ui_text_small(frame, app, x0 + 6.0, body, hint, p.text_dim, body);
        app.api.req_max_scroll = 0.0;
    }
    let total_h = pairs.len() as f32 * ROW_H + 4.0;
    app.api.req_max_scroll = (total_h - body.h).max(0.0);
    app.api.req_scroll = app.api.req_scroll.clamp(0.0, app.api.req_max_scroll);
    let scroll = app.api.req_scroll;

    let first = (scroll / ROW_H).floor().max(0.0) as usize;
    let visible = ((body.h / ROW_H).ceil() as usize + 2).min(pairs.len().saturating_sub(first));

    for (i, (k, v)) in pairs.iter().enumerate().skip(first).take(visible) {
        let y = body.y + i as f32 * ROW_H - scroll;
        let row_hovered = matches!(
            app.pointer.hover,
            Hover::Api(
                ApiHit::FormKey(r)
                    | ApiHit::FormTypeToggle(r)
                    | ApiHit::FormValue(r)
                    | ApiHit::FormPickFile(r)
                    | ApiHit::FormDelete(r)
            ) if r == i
        );
        if row_hovered {
            frame.rect_clipped(
                Rect::new(card_box.x + 4.0, y + 1.0, card_box.w - 8.0, ROW_H - 2.0),
                RADIUS_ROW,
                p.hover.alpha(p.hover.a * 0.55),
                body,
            );
        }
        if i + 1 < pairs.len() {
            frame.rect_clipped(
                Rect::new(x0, y + ROW_H - 1.0, inner_w, 1.0),
                0.0,
                p.separator.alpha(p.separator.a * 0.7),
                body,
            );
        }

        let k_cell = Rect::new(x0 + 2.0, y + 3.0, c_key - 6.0, ROW_H - 6.0);
        draw_editable_cell(
            app,
            frame,
            k_cell,
            body,
            p.group_bg,
            ApiEditTarget::FormKey(i),
            ApiHit::FormKey(i),
            k,
            "key",
            p.text,
        );

        let is_file = is_multipart && v.starts_with('@');
        if is_multipart {
            let ty_hit = ApiHit::FormTypeToggle(i);
            let ty_cell = Rect::new(x0 + c_key + 4.0, y + 5.0, c_type - 10.0, ROW_H - 10.0);
            let ty_color = if is_file { p.accent } else { p.text_muted };
            let ty_hover = is_hovered(app, ty_hit);
            frame.rect_clipped(
                ty_cell,
                4.0,
                ty_color.alpha(if ty_hover { 0.20 } else { 0.11 }),
                body,
            );
            let ty_text = if is_file { "文件" } else { "文本" };
            let tw = frame.measure(Font::ui(11.0), ty_text);
            label(
                frame,
                app,
                11.0,
                (ty_cell.x + (ty_cell.w - tw) / 2.0, ty_cell),
                ty_text,
                ty_color,
                body,
            );
            app.hits.api.push((ty_cell.intersect(body), ty_hit));
        }

        let pick_w = if is_file { 62.0 } else { 0.0 };
        let val_x = x0 + c_key + c_type + 2.0;
        let v_cell = Rect::new(val_x, y + 3.0, (c_val - pick_w - 6.0).max(40.0), ROW_H - 6.0);
        draw_editable_cell(
            app,
            frame,
            v_cell,
            body,
            p.group_bg,
            ApiEditTarget::FormValue(i),
            ApiHit::FormValue(i),
            v,
            if is_file { "@/绝对路径/文件名" } else { "value" },
            if is_file { p.accent } else { p.text_muted },
        );

        if is_file {
            let pick_rect = Rect::new(v_cell.right() + 4.0, y + 4.0, pick_w - 6.0, ROW_H - 8.0);
            draw_subtle_button(
                app,
                frame,
                pick_rect,
                "选文件",
                body,
                ApiHit::FormPickFile(i),
            );
        }

        let del = Rect::new(x0 + c_key + c_type + c_val + 2.0, y + 5.0, 22.0, ROW_H - 10.0);
        let del_hover = is_hovered(app, ApiHit::FormDelete(i));
        if del_hover {
            frame.rect_clipped(del, 4.0, p.error.alpha(0.14), body);
        }
        let icon_color = if del_hover {
            p.error
        } else if row_hovered {
            p.text_muted
        } else {
            p.text_dim.alpha(0.35)
        };
        icons::close(
            frame,
            (del.x + del.w / 2.0, del.y + del.h / 2.0),
            8.0,
            icon_color,
            body,
        );
        app.hits
            .api
            .push((del.intersect(body), ApiHit::FormDelete(i)));
    }

    if total_h > body.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 0, body.inset(2.0, 4.0), scroll, total_h, body.h);
    }

    // 卡片下方：与 Winc 设置页一致的强调色无框操作行（`+ 添加字段` / `+ 上传文件`）
    let action_y = card_box.bottom() + 6.0;
    if action_y + 24.0 <= area.bottom() + 2.0 {
        let add_rect = Rect::new(card.x + 2.0, action_y, 88.0, 24.0);
        draw_accent_action(app, frame, add_rect, "+ 添加字段", area, ApiHit::FormAdd);
        if is_multipart {
            let file_rect = Rect::new(add_rect.right() + 8.0, action_y, 88.0, 24.0);
            draw_accent_action(
                app,
                frame,
                file_rect,
                "+ 上传文件",
                area,
                ApiHit::FormAddFile,
            );
        }
    }
}

fn draw_request_headers_table(app: &mut App, frame: &mut Frame<'_>, area: Rect, ep: &Endpoint) {
    let p = app.palette.clone();
    let mut headers: Vec<(String, String)> = ep
        .request
        .as_ref()
        .map(|r| r.headers.clone())
        .unwrap_or_default();
    if let Some(draft) = &app.api.pending_header {
        headers.push(draft.clone());
    }

    let card = Rect::new(
        area.x + PAD,
        area.y,
        (area.w - PAD * 2.0).max(200.0),
        area.h.max(40.0),
    );
    let head_h = 28.0;
    let action_h = 34.0;
    let body_rows_h = if headers.is_empty() {
        ROW_H + 4.0
    } else {
        headers.len() as f32 * ROW_H + 4.0
    };
    let ideal_card_h = (head_h + body_rows_h).min((card.h - action_h).max(head_h + ROW_H));
    let card_box = Rect::new(card.x, card.y, card.w, ideal_card_h);
    frame.rect_clipped(card_box, RADIUS_CARD, p.group_bg, area);

    let pad_x = 12.0;
    let inner_w = (card_box.w - pad_x * 2.0).max(160.0);
    let c_del = 26.0;
    let c_name = ((inner_w - c_del) * 0.34).round();
    let c_val = (inner_w - c_del - c_name).max(60.0);
    let x0 = card_box.x + pad_x;

    let head = Rect::new(card_box.x, card_box.y, card_box.w, head_h);
    ui_text_small(frame, app, x0 + 6.0, head, "请求头名称", p.text_dim, card_box);
    ui_text_small(frame, app, x0 + c_name + 6.0, head, "值", p.text_dim, card_box);
    frame.rect_clipped(
        Rect::new(x0, head.bottom() - 1.0, inner_w, 1.0),
        0.0,
        p.separator,
        card_box,
    );

    let body = Rect::new(
        card_box.x,
        head.bottom(),
        card_box.w,
        (card_box.h - head.h).max(0.0),
    );
    if headers.is_empty() {
        ui_text_small(
            frame,
            app,
            x0 + 6.0,
            body,
            "暂无自定义请求头，点击下方「+ 添加请求头」新增",
            p.text_dim,
            body,
        );
        app.api.req_max_scroll = 0.0;
    }
    let total_h = headers.len() as f32 * ROW_H + 4.0;
    app.api.req_max_scroll = (total_h - body.h).max(0.0);
    app.api.req_scroll = app.api.req_scroll.clamp(0.0, app.api.req_max_scroll);
    let scroll = app.api.req_scroll;

    let first = (scroll / ROW_H).floor().max(0.0) as usize;
    let visible = ((body.h / ROW_H).ceil() as usize + 2).min(headers.len().saturating_sub(first));

    for (i, (k, v)) in headers.iter().enumerate().skip(first).take(visible) {
        let y = body.y + i as f32 * ROW_H - scroll;
        let row_hovered = matches!(
            app.pointer.hover,
            Hover::Api(ApiHit::HeaderName(r) | ApiHit::HeaderValue(r) | ApiHit::HeaderDelete(r))
                if r == i
        );
        if row_hovered {
            frame.rect_clipped(
                Rect::new(card_box.x + 4.0, y + 1.0, card_box.w - 8.0, ROW_H - 2.0),
                RADIUS_ROW,
                p.hover.alpha(p.hover.a * 0.55),
                body,
            );
        }
        if i + 1 < headers.len() {
            frame.rect_clipped(
                Rect::new(x0, y + ROW_H - 1.0, inner_w, 1.0),
                0.0,
                p.separator.alpha(p.separator.a * 0.7),
                body,
            );
        }

        let k_cell = Rect::new(x0 + 2.0, y + 3.0, c_name - 6.0, ROW_H - 6.0);
        draw_editable_cell(
            app,
            frame,
            k_cell,
            body,
            p.group_bg,
            ApiEditTarget::HeaderName(i),
            ApiHit::HeaderName(i),
            k,
            "Header",
            p.text,
        );
        let v_cell = Rect::new(x0 + c_name + 2.0, y + 3.0, c_val - 6.0, ROW_H - 6.0);
        draw_editable_cell(
            app,
            frame,
            v_cell,
            body,
            p.group_bg,
            ApiEditTarget::HeaderValue(i),
            ApiHit::HeaderValue(i),
            v,
            "Value",
            p.text_muted,
        );

        let del = Rect::new(x0 + c_name + c_val + 2.0, y + 5.0, 22.0, ROW_H - 10.0);
        let del_hover = is_hovered(app, ApiHit::HeaderDelete(i));
        if del_hover {
            frame.rect_clipped(del, 4.0, p.error.alpha(0.14), body);
        }
        let icon_color = if del_hover {
            p.error
        } else if row_hovered {
            p.text_muted
        } else {
            p.text_dim.alpha(0.35)
        };
        icons::close(
            frame,
            (del.x + del.w / 2.0, del.y + del.h / 2.0),
            8.0,
            icon_color,
            body,
        );
        app.hits
            .api
            .push((del.intersect(body), ApiHit::HeaderDelete(i)));
    }

    if total_h > body.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 0, body.inset(2.0, 4.0), scroll, total_h, body.h);
    }

    let action_y = card_box.bottom() + 6.0;
    if action_y + 24.0 <= area.bottom() + 2.0 {
        let add_rect = Rect::new(card.x + 2.0, action_y, 98.0, 24.0);
        draw_accent_action(app, frame, add_rect, "+ 添加请求头", area, ApiHit::HeaderAdd);
    }
}

fn draw_resolved_preview(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    let p = app.palette.clone();
    let count = app.ensure_api_preview_cached();

    let card = Rect::new(
        area.x + PAD,
        area.y,
        (area.w - PAD * 2.0).max(40.0),
        area.h.max(40.0),
    );
    frame.rect_clipped(card, RADIUS_CARD, p.group_bg, area);

    if count == 0 {
        let msg = "当前接口缺少请求示例";
        let mw = frame.measure(Font::ui(app.fonts.ui_small), msg);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - mw) / 2.0).max(12.0),
            card,
            msg,
            p.text_dim,
            card,
        );
        app.api.req_max_scroll = 0.0;
        return;
    }

    let gutter_w = line_gutter_width(count);
    let gx = card.x + 10.0;
    let text_x = gx + gutter_w + 12.0;
    let inner = Rect::new(
        text_x,
        card.y + 8.0,
        (card.right() - text_x - 12.0).max(32.0),
        (card.h - 16.0).max(20.0),
    );

    frame.rect_clipped(
        Rect::new(gx + gutter_w + 5.0, card.y + 8.0, 1.0, (card.h - 16.0).max(0.0)),
        0.0,
        p.separator.alpha(p.separator.a * 0.7),
        card,
    );

    let focused = app.focus == Focus::ApiField && app.api.editing == Some(ApiEditTarget::Preview);
    let mut field = std::mem::replace(&mut app.api.preview_field, TextField::multiline());
    let wrap = wrap_area_field_mono(app, frame, inner.w, &mut field, focused);
    let content_h = wrap.lines() as f32 * AREA_LINE + 8.0;
    app.api.req_max_scroll = (content_h - inner.h).max(0.0);
    draw_area_field_mono(
        app,
        frame,
        inner,
        Some((gx, gutter_w)),
        &mut field,
        wrap,
        "",
        focused,
        AreaSyntax::HttpPreview,
        true,
    );
    let scroll_y = field.view.scroll;
    app.api.preview_field = field;
    app.hits.api.push((card, ApiHit::PreviewField));
    if content_h > inner.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 4, card.inset(2.0, 5.0), scroll_y, content_h, inner.h);
    }
}

fn draw_response_panel(app: &mut App, frame: &mut Frame<'_>, panel: Rect, ep: &Endpoint) {
    let p = app.palette.clone();
    let live = app.api_active_live_response().cloned();
    let report = app.api_active_sync_report().cloned();

    // 响应顶栏（与请求顶栏同高，使用原生 `segment_track` + 状态胶囊 + 无框工具按钮）
    let bar = Rect::new(panel.x, panel.y + 2.0, panel.w, HEADER_H);
    let seg_h = 22.0;
    let seg_pad = 2.0;
    let sy = bar.y + (bar.h - seg_h) / 2.0;

    let resp_param_count = ep.response_params.as_ref().map_or(0, |t| t.rows.len());
    let resp_tabs = [
        (ApiResponseTab::Body, "正文".to_owned()),
        (ApiResponseTab::Headers, "响应头".to_owned()),
        (
            ApiResponseTab::Params,
            if resp_param_count > 0 {
                format!("响应参数 ({resp_param_count})")
            } else {
                "响应参数".to_owned()
            },
        ),
    ];

    let tab_track = draw_tab_segment(
        app,
        frame,
        bar.x + PAD,
        sy,
        seg_h,
        seg_pad,
        bar,
        &resp_tabs,
        app.api.resp_tab,
        ApiHit::RespTab,
    );

    // 状态徽章放在分段控件右侧（紧凑自然，不喧宾夺主）
    let mut x = tab_track.right() + 10.0;
    if let Some(resp) = &live {
        let status_color = if resp.status < 300 {
            p.git_added
        } else if resp.status < 400 {
            p.accent
        } else if resp.status < 500 {
            p.warning
        } else {
            p.error
        };
        let badge_text = format!(
            "{} · {} ms · {}",
            resp.status,
            resp.elapsed_ms,
            resp.formatted_size()
        );
        let bw = frame.measure(Font::ui(11.5), &badge_text) + 22.0;
        let badge = Rect::new(x, sy, bw, seg_h);
        frame.rect_clipped(badge, RADIUS_ROW, status_color.alpha(0.13), bar);
        frame.rect_clipped(
            Rect::new(badge.x + 7.0, badge.y + (badge.h - 6.0) / 2.0, 6.0, 6.0),
            3.0,
            status_color,
            bar,
        );
        label(
            frame,
            app,
            11.5,
            (badge.x + 17.0, badge),
            &badge_text,
            status_color,
            bar,
        );
        x = badge.right() + 8.0;
    } else if let Some(ex) = &ep.response_example {
        let badge_text = format!("文档示例 {}", ex.status);
        let bw = frame.measure(Font::ui(11.5), &badge_text) + 14.0;
        let badge = Rect::new(x, sy, bw, seg_h);
        frame.rect_clipped(badge, RADIUS_ROW, p.hover, bar);
        label(
            frame,
            app,
            11.5,
            (badge.x + 7.0, badge),
            &badge_text,
            p.text_muted,
            bar,
        );
        x = badge.right() + 8.0;
    }

    // 右侧无框工具按钮：[对比变更]  [复制]
    let mut right = bar.right() - PAD;
    let copy_w = 46.0;
    if right - copy_w > x + 6.0 {
        let r = Rect::new(right - copy_w, sy - 1.0, copy_w, seg_h + 2.0);
        draw_subtle_button(app, frame, r, "复制", bar, ApiHit::CopyResponseBody);
        right = r.x - 4.0;
    }
    if live.is_some() {
        let diff_label = "对比变更";
        let diff_w = frame.measure(Font::ui(app.fonts.ui_small), diff_label) + 16.0;
        if right - diff_w > x + 6.0 {
            let r = Rect::new(right - diff_w, sy - 1.0, diff_w, seg_h + 2.0);
            draw_subtle_button(
                app,
                frame,
                r,
                diff_label,
                bar,
                ApiHit::CompareExpectedResponse,
            );
        }
    }

    let content = Rect::new(
        panel.x,
        bar.bottom() + 2.0,
        panel.w,
        (panel.bottom() - bar.bottom() - 12.0).max(0.0),
    );
    app.api.resp_rect = content;

    match app.api.resp_tab {
        ApiResponseTab::Body => draw_response_body(app, frame, content),
        ApiResponseTab::Headers => draw_response_headers(app, frame, content, ep, live.as_ref()),
        ApiResponseTab::Params => {
            draw_response_params_table(app, frame, content, ep, report.as_ref());
        }
    }
}

fn draw_response_body(app: &mut App, frame: &mut Frame<'_>, content: Rect) {
    let p = app.palette.clone();
    let code_size = (app.fonts.code - 0.5).max(11.5);
    app.ensure_api_resp_body_cached();
    let (count, is_json, looks_xml, binary_summary) = app
        .api
        .resp_body_cache
        .as_ref()
        .map_or((0, false, false, None), |c| {
            let xml = !c.is_json
                && c.lines
                    .first()
                    .is_some_and(|l| l.trim_start().starts_with('<'));
            let bin = c.is_binary.then(|| c.binary_summary.clone());
            (c.lines.len(), c.is_json, xml, bin)
        });

    let card = Rect::new(
        content.x + PAD,
        content.y,
        (content.w - PAD * 2.0).max(40.0),
        content.h.max(40.0),
    );
    frame.rect_clipped(card, RADIUS_CARD, p.group_bg, content);

    if let Some(summary) = binary_summary {
        let cy = card.y + (card.h / 2.0 - 22.0).max(12.0);
        let sw = frame.measure(Font::ui(app.fonts.ui), &summary);
        ui_text(
            frame,
            app,
            card.x + ((card.w - sw) / 2.0).max(12.0),
            Rect::new(card.x, cy, card.w, 22.0),
            &summary,
            p.text,
            card,
        );
        let hint = "非文本内容未按 UTF-8 解码，不会覆盖 Markdown 文档中的响应示例";
        let hw = frame.measure(Font::ui(app.fonts.ui_small), hint);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - hw) / 2.0).max(12.0),
            Rect::new(card.x, cy + 24.0, card.w, 20.0),
            hint,
            p.text_dim,
            card,
        );
        app.api.resp_max_scroll = 0.0;
        return;
    }

    if count == 0 {
        let msg = "点击「发送」执行请求，2xx 响应将自动同步回 Markdown 文档";
        let mw = frame.measure(Font::ui(app.fonts.ui_small), msg);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - mw) / 2.0).max(12.0),
            card,
            msg,
            p.text_dim,
            card,
        );
        app.api.resp_max_scroll = 0.0;
        return;
    }

    let gutter_w = line_gutter_width(count);
    let gx = card.x + 10.0;
    let text_x = gx + gutter_w + 12.0;

    frame.rect_clipped(
        Rect::new(gx + gutter_w + 5.0, card.y + 8.0, 1.0, (card.h - 16.0).max(0.0)),
        0.0,
        p.separator.alpha(p.separator.a * 0.7),
        card,
    );

    // 常规响应（<= 64 KiB）使用只读多行字段，原生支持软折行、鼠标划选局部文本与 `⌘C` 复制
    if app.api.resp_body_use_field {
        let inner = Rect::new(
            text_x,
            card.y + 8.0,
            (card.right() - text_x - 12.0).max(32.0),
            (card.h - 16.0).max(20.0),
        );
        let syntax = if is_json {
            AreaSyntax::Json
        } else if looks_xml {
            AreaSyntax::Xml
        } else {
            AreaSyntax::Plain
        };
        let focused =
            app.focus == Focus::ApiField && app.api.editing == Some(ApiEditTarget::RespBody);
        let mut field = std::mem::replace(&mut app.api.resp_body_field, TextField::multiline());
        let wrap = wrap_area_field_mono(app, frame, inner.w, &mut field, focused);
        let content_h = wrap.lines() as f32 * AREA_LINE + 8.0;
        app.api.resp_max_scroll = (content_h - inner.h).max(0.0);
        draw_area_field_mono(
            app,
            frame,
            inner,
            Some((gx, gutter_w)),
            &mut field,
            wrap,
            "",
            focused,
            syntax,
            true,
        );
        let scroll_y = field.view.scroll;
        app.api.resp_body_field = field;
        app.hits.api.push((card, ApiHit::RespBodyField));
        if content_h > inner.h + 1.0 {
            draw_interactive_scrollbar(
                app,
                frame,
                3,
                card.inset(2.0, 5.0),
                scroll_y,
                content_h,
                inner.h,
            );
        }
        return;
    }

    // 超大响应回退 O(visible) 可见行切片，保证 120fps 流畅
    let total_h = count as f32 * CODE_LINE_H + 16.0;
    app.api.resp_max_scroll = (total_h - card.h).max(0.0);
    app.api.resp_scroll = app.api.resp_scroll.clamp(0.0, app.api.resp_max_scroll);
    let scroll = app.api.resp_scroll;

    let first = ((scroll - 8.0) / CODE_LINE_H).floor().max(0.0) as usize;
    let visible = ((card.h / CODE_LINE_H).ceil() as usize + 2).min(count.saturating_sub(first));
    let font = Font::mono(code_size);
    let m = frame.metrics(font);

    if let Some(cache) = &app.api.resp_body_cache {
        for (idx, line) in cache.lines.iter().enumerate().skip(first).take(visible) {
            let y = card.y + 8.0 + idx as f32 * CODE_LINE_H - scroll;
            let baseline = (y + (CODE_LINE_H + m.ascent - m.descent) / 2.0).round();
            draw_line_number(frame, font, gx, gutter_w, baseline, idx + 1, p.gutter_text, card);
            if is_json {
                draw_json_highlighted_line(frame, font, text_x, baseline, line, &p, card);
            } else if looks_xml {
                draw_xml_highlighted_line(frame, font, text_x, baseline, line, &p, card);
            } else {
                frame.text(font, (text_x, baseline), line, p.syntax_text, card);
            }
        }
    }

    if total_h > card.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 1, card.inset(2.0, 5.0), scroll, total_h, card.h);
    }
}

fn draw_response_headers(
    app: &mut App,
    frame: &mut Frame<'_>,
    content: Rect,
    ep: &Endpoint,
    live: Option<&winc_api::LiveResponse>,
) {
    let p = app.palette.clone();
    let headers: &[(String, String)] = if let Some(resp) = live {
        resp.headers.as_slice()
    } else if let Some(ex) = &ep.response_example {
        ex.headers.as_slice()
    } else {
        &[]
    };

    let card = Rect::new(
        content.x + PAD,
        content.y,
        (content.w - PAD * 2.0).max(200.0),
        content.h.max(40.0),
    );
    frame.rect_clipped(card, RADIUS_CARD, p.group_bg, content);

    if headers.is_empty() {
        let msg = "暂无响应头";
        let mw = frame.measure(Font::ui(app.fonts.ui_small), msg);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - mw) / 2.0).max(12.0),
            card,
            msg,
            p.text_dim,
            card,
        );
        app.api.resp_max_scroll = 0.0;
        return;
    }

    let pad_x = 14.0;
    let inner_w = (card.w - pad_x * 2.0).max(160.0);
    let c_key = (inner_w * 0.32).round().clamp(110.0, 260.0);
    let x0 = card.x + pad_x;
    let total_h = headers.len() as f32 * ROW_H + 10.0;
    app.api.resp_max_scroll = (total_h - card.h).max(0.0);
    app.api.resp_scroll = app.api.resp_scroll.clamp(0.0, app.api.resp_max_scroll);
    let scroll = app.api.resp_scroll;

    let first = (scroll / ROW_H).floor().max(0.0) as usize;
    let visible = ((card.h / ROW_H).ceil() as usize + 2).min(headers.len().saturating_sub(first));

    for (i, (k, v)) in headers.iter().enumerate().skip(first).take(visible) {
        let y = card.y + 4.0 + i as f32 * ROW_H - scroll;
        if i + 1 < headers.len() {
            frame.rect_clipped(
                Rect::new(x0, y + ROW_H - 1.0, inner_w, 1.0),
                0.0,
                p.separator.alpha(p.separator.a * 0.7),
                card,
            );
        }
        let k_shown = ellipsize(frame, k, app.fonts.ui_small, (c_key - 12.0).max(0.0));
        let v_shown = ellipsize(frame, v, app.fonts.ui_small, (inner_w - c_key - 8.0).max(0.0));
        ui_text_small(
            frame,
            app,
            x0,
            Rect::new(x0, y, c_key, ROW_H),
            &k_shown,
            p.syntax_property,
            card,
        );
        ui_text_small(
            frame,
            app,
            x0 + c_key + 6.0,
            Rect::new(x0 + c_key, y, inner_w - c_key, ROW_H),
            &v_shown,
            p.text_muted,
            card,
        );
    }

    if total_h > card.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 1, card.inset(2.0, 5.0), scroll, total_h, card.h);
    }
}

fn draw_response_params_table(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    ep: &Endpoint,
    report: Option<&winc_api::ResponseSyncReport>,
) {
    let p = app.palette.clone();
    let rows: &[ParamRow] = ep.response_params.as_ref().map_or(&[], |t| t.rows.as_slice());

    let card = Rect::new(
        area.x + PAD,
        area.y,
        (area.w - PAD * 2.0).max(200.0),
        area.h.max(40.0),
    );
    frame.rect_clipped(card, RADIUS_CARD, p.group_bg, area);

    if rows.is_empty() {
        let msg = "收到一次 2xx JSON 响应后将自动生成响应参数表并写入文档";
        let mw = frame.measure(Font::ui(app.fonts.ui_small), msg);
        ui_text_small(
            frame,
            app,
            card.x + ((card.w - mw) / 2.0).max(12.0),
            card,
            msg,
            p.text_dim,
            card,
        );
        app.api.resp_max_scroll = 0.0;
        return;
    }

    let pad_x = 14.0;
    let inner_w = (card.w - pad_x * 2.0).max(180.0);
    let c_type = 82.0;
    let c_req = 46.0;
    let flex = (inner_w - c_type - c_req).max(100.0);
    let c_name = (flex * 0.30).round();
    let c_ex = (flex * 0.28).round();
    let c_desc = (flex - c_name - c_ex).max(40.0);
    let x0 = card.x + pad_x;

    let head = Rect::new(card.x, card.y, card.w, 28.0);
    ui_text_small(frame, app, x0 + 2.0, head, "参数", p.text_dim, card);
    ui_text_small(frame, app, x0 + c_name + 4.0, head, "类型", p.text_dim, card);
    ui_text_small(frame, app, x0 + c_name + c_type + 4.0, head, "必含", p.text_dim, card);
    ui_text_small(
        frame,
        app,
        x0 + c_name + c_type + c_req + 4.0,
        head,
        "示例值",
        p.text_dim,
        card,
    );
    ui_text_small(
        frame,
        app,
        x0 + c_name + c_type + c_req + c_ex + 4.0,
        head,
        "说明（点击可编辑）",
        p.text_dim,
        card,
    );
    frame.rect_clipped(
        Rect::new(x0, head.bottom() - 1.0, inner_w, 1.0),
        0.0,
        p.separator,
        card,
    );

    let body = Rect::new(card.x, head.bottom(), card.w, (card.h - head.h).max(0.0));
    let total_h = rows.len() as f32 * ROW_H + 8.0;
    app.api.resp_max_scroll = (total_h - body.h).max(0.0);
    app.api.resp_scroll = app.api.resp_scroll.clamp(0.0, app.api.resp_max_scroll);
    let scroll = app.api.resp_scroll;

    let first = (scroll / ROW_H).floor().max(0.0) as usize;
    let visible = ((body.h / ROW_H).ceil() as usize + 2).min(rows.len().saturating_sub(first));

    for (i, row) in rows.iter().enumerate().skip(first).take(visible) {
        let y = body.y + i as f32 * ROW_H - scroll;
        if i + 1 < rows.len() {
            frame.rect_clipped(
                Rect::new(x0, y + ROW_H - 1.0, inner_w, 1.0),
                0.0,
                p.separator.alpha(p.separator.a * 0.7),
                body,
            );
        }

        let is_missing = report.is_some_and(|r| r.missing_in_live.contains(&row.name));
        let is_mismatch =
            report.is_some_and(|r| r.type_mismatches.iter().any(|m| m.name == row.name));

        let name_display = if is_missing {
            format!("{} [未返回]", row.name)
        } else if is_mismatch {
            format!("{} [类型不符]", row.name)
        } else {
            row.name.clone()
        };
        let name_color = if is_mismatch {
            p.error
        } else if is_missing {
            p.warning
        } else {
            p.text
        };
        let name_shown =
            ellipsize(frame, &name_display, app.fonts.ui_small, (c_name - 8.0).max(0.0));
        ui_text_small(
            frame,
            app,
            x0 + 2.0,
            Rect::new(x0, y, c_name, ROW_H),
            &name_shown,
            name_color,
            body,
        );

        let ty_shown = ellipsize(frame, &row.param_type, 11.5, (c_type - 8.0).max(0.0));
        label(
            frame,
            app,
            11.5,
            (x0 + c_name + 4.0, Rect::new(x0 + c_name, y, c_type, ROW_H)),
            &ty_shown,
            p.syntax_builtin,
            body,
        );

        let req_hit = ApiHit::RespParamRequired(i);
        let req_cell = Rect::new(x0 + c_name + c_type + 2.0, y + 5.0, c_req - 8.0, ROW_H - 10.0);
        if is_hovered(app, req_hit) {
            frame.rect_clipped(req_cell, 4.0, p.hover, body);
        }
        let req_text = row.required.as_table_text();
        let rw = frame.measure(Font::ui(11.5), req_text);
        label(
            frame,
            app,
            11.5,
            (req_cell.x + (req_cell.w - rw) / 2.0, req_cell),
            req_text,
            if row.required.is_yes() {
                p.accent
            } else {
                p.text_dim
            },
            body,
        );
        app.hits.api.push((req_cell.intersect(body), req_hit));

        let ex_shown = ellipsize(frame, &row.example, app.fonts.ui_small, (c_ex - 8.0).max(0.0));
        ui_text_small(
            frame,
            app,
            x0 + c_name + c_type + c_req + 4.0,
            Rect::new(x0 + c_name + c_type + c_req, y, c_ex, ROW_H),
            &ex_shown,
            p.text_muted,
            body,
        );

        let desc_cell = Rect::new(
            x0 + c_name + c_type + c_req + c_ex + 2.0,
            y + 3.0,
            c_desc - 4.0,
            ROW_H - 6.0,
        );
        draw_editable_cell(
            app,
            frame,
            desc_cell,
            body,
            p.group_bg,
            ApiEditTarget::RespParamDesc(i),
            ApiHit::RespParamDesc(i),
            &row.description,
            "填写面向第三方的字段说明…",
            p.text_muted,
        );
    }

    if total_h > body.h + 1.0 {
        draw_interactive_scrollbar(app, frame, 1, body.inset(2.0, 5.0), scroll, total_h, body.h);
    }
}

/// 复用 Winc 原生 `segment_track` 绘制一组互斥标签，返回整个底槽矩形。
#[allow(clippy::too_many_arguments)]
fn draw_tab_segment<T: Copy + PartialEq>(
    app: &mut App,
    frame: &mut Frame<'_>,
    start_x: f32,
    sy: f32,
    seg_h: f32,
    seg_pad: f32,
    clip: Rect,
    items: &[(T, String)],
    active: T,
    to_hit: impl Fn(T) -> ApiHit,
) -> Rect {
    let p = app.palette.clone();
    let mut rects: Vec<(T, &str, Rect)> = Vec::with_capacity(items.len());
    let mut sx = start_x + seg_pad;
    for (val, text) in items {
        let w = (frame.measure(Font::ui(app.fonts.ui_small), text) + 18.0).max(46.0);
        rects.push((*val, text.as_str(), Rect::new(sx, sy, w, seg_h)));
        sx += w;
    }
    let track = Rect::new(start_x, sy - seg_pad, sx - start_x + seg_pad, seg_h + seg_pad * 2.0);
    let slot = rects.iter().find(|(v, _, _)| *v == active).map(|(_, _, r)| *r);
    segment_track(frame, &p, track, p.editor_bg, slot, clip);

    for (val, text, r) in rects {
        let hit = to_hit(val);
        let on = val == active;
        let hovered = is_hovered(app, hit);
        if hovered && !on {
            frame.rect_clipped(r, RADIUS_ROW, p.hover.alpha(p.hover.a * 0.6), clip);
        }
        let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
        let ink = if on || hovered { p.text } else { p.text_muted };
        ui_text_small(frame, app, r.x + (r.w - tw) / 2.0, r, text, ink, clip);
        app.hits.api.push((r.intersect(clip), hit));
    }

    track
}

#[allow(clippy::too_many_arguments)]
fn draw_editable_cell(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    base: Color,
    target: ApiEditTarget,
    hit: ApiHit,
    text: &str,
    placeholder: &str,
    color: Color,
) {
    let p = app.palette.clone();
    let active = app.focus == Focus::ApiField && app.api.editing == Some(target);
    let hovered = is_hovered(app, hit);

    if active {
        frame.within(clip, |frame| {
            field_box(app, frame, rect, base, true, false);
        });
        let inner = rect.inset(6.0, 1.0);
        let mut field = std::mem::take(&mut app.api.cell_field);
        let caret = draw_form_field(app, frame, inner, &mut field, placeholder, true);
        app.api.cell_field = field;
        if let Some(c) = caret {
            app.ime.cursor = Some(c);
        }
    } else {
        if hovered {
            frame.rect_clipped(rect, RADIUS_ROW - 1.0, p.hover, clip);
        }
        let shown = if text.is_empty() { placeholder } else { text };
        let ink = if text.is_empty() { p.text_dim } else { color };
        let elided = ellipsize(frame, shown, app.fonts.ui_small, (rect.w - 10.0).max(0.0));
        ui_text_small(frame, app, rect.x + 6.0, rect, &elided, ink, clip);
    }
    app.hits.api.push((rect.intersect(clip), hit));
}

/// Winc 原生无框悬停工具按钮（`draw_button`）。
fn draw_subtle_button(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    clip: Rect,
    hit: ApiHit,
) {
    let p = app.palette.clone();
    let hovered = is_hovered(app, hit);
    draw_button(frame, &p, rect, clip, hovered, false);
    let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
    let ink = if hovered { p.text } else { p.text_muted };
    ui_text_small(
        frame,
        app,
        rect.x + (rect.w - tw) / 2.0,
        rect,
        text,
        ink,
        clip,
    );
    app.hits.api.push((rect.intersect(clip), hit));
}

/// Winc 设置页风格强调色无框操作行（如 `+ 添加字段`、`+ 添加请求头`）。
fn draw_accent_action(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    clip: Rect,
    hit: ApiHit,
) {
    let p = app.palette.clone();
    let hovered = is_hovered(app, hit);
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
    let tw = frame.measure(Font::ui(app.fonts.ui_small), text);
    ui_text_small(
        frame,
        app,
        rect.x + (rect.w - tw) / 2.0,
        rect,
        text,
        p.accent,
        clip,
    );
    app.hits.api.push((rect.intersect(clip), hit));
}

/// 复用 Winc 原生 `draw_card_frame` 绘制带真实模糊投影的 HTTP 方法浮层菜单。
fn draw_method_dropdown(app: &mut App, frame: &mut Frame<'_>, anchor: Rect, clip: Rect) {
    let p = app.palette.clone();
    let current = app
        .api_selected_endpoint()
        .and_then(|e| e.request.as_ref())
        .map_or("GET", |r| r.method.as_str())
        .to_owned();
    let row_h = 26.0;
    let pad = 4.0;
    let h = API_METHODS.len() as f32 * row_h + pad * 2.0;
    let card = Rect::new(anchor.x, anchor.bottom() + 4.0, anchor.w.max(114.0), h);
    app.api.dropdown_rect = Some(card);

    draw_card_frame(frame, &p, card, RADIUS_POPUP);
    frame.rect_clipped(card, RADIUS_POPUP, p.popup_bg, clip);

    for (idx, &method) in API_METHODS.iter().enumerate() {
        let hit = ApiHit::MethodChoice(idx);
        let row = Rect::new(
            card.x + pad,
            card.y + pad + idx as f32 * row_h,
            card.w - pad * 2.0,
            row_h,
        );
        let active = method == current;
        let hovered = is_hovered(app, hit);
        if hovered {
            frame.rect_clipped(row, RADIUS_ROW, p.hover, clip);
        }
        let m_color = method_color(&p, method);
        frame.rect_clipped(
            Rect::new(row.x + 8.0, row.y + row.h / 2.0 - 3.0, 6.0, 6.0),
            3.0,
            m_color,
            clip,
        );
        ui_text_small(frame, app, row.x + 20.0, row, method, m_color, clip);
        if active {
            icons::check(
                frame,
                (row.right() - 12.0, row.y + row.h / 2.0),
                9.0,
                p.accent,
                clip,
            );
        }
        app.hits.api.push((row, hit));
    }
}

fn line_gutter_width(total_lines: usize) -> f32 {
    let digits = total_lines.max(1).ilog10() as usize + 1;
    (digits.max(2) as f32) * 8.0 + 4.0
}

#[allow(clippy::too_many_arguments)]
fn draw_line_number(
    frame: &mut Frame<'_>,
    font: Font,
    x: f32,
    gutter_w: f32,
    baseline: f32,
    number: usize,
    color: Color,
    clip: Rect,
) {
    let s = number.to_string();
    let w = frame.measure(font, &s);
    frame.text(font, (x + (gutter_w - w).max(0.0), baseline), &s, color, clip);
}

/// 绘制支持鼠标悬停加粗与拖拽的细滚动条。
fn draw_interactive_scrollbar(
    app: &mut App,
    frame: &mut Frame<'_>,
    id: u8,
    area: Rect,
    scroll: f32,
    content_h: f32,
    view_h: f32,
) {
    let p = app.palette.clone();
    let hit = ApiHit::Scrollbar(id);
    let active = is_hovered(app, hit) || app.api_dragging_scrollbar(id);
    let bar_w = if active { 6.0 } else { 4.0 };
    let track = Rect::new(area.right() - bar_w - 2.0, area.y, bar_w, area.h);
    if let Some(slot) = app.api.scrollbar_tracks.get_mut(id as usize) {
        *slot = (track, content_h, view_h);
    }
    if let Some(thumb) = scrollbar_thumb(track, scroll, content_h) {
        let color = if active { p.scrollbar_active } else { p.scrollbar };
        frame.rect_clipped(thumb, bar_w / 2.0, color, area);
        let hit_strip = Rect::new(area.right() - 10.0, area.y, 10.0, area.h);
        app.hits.api.push((hit_strip, hit));
    }
}

fn method_color(p: &Palette, method: &str) -> Color {
    match method {
        "GET" | "HEAD" => p.git_added,
        "POST" => p.accent,
        "PUT" | "PATCH" => p.warning,
        "DELETE" => p.error,
        _ => p.text_muted,
    }
}

fn short_method(method: &str) -> &str {
    match method {
        "DELETE" => "DEL",
        "OPTIONS" => "OPT",
        "PATCH" => "PAT",
        other => other,
    }
}
