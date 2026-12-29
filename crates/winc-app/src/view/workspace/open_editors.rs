//! 侧栏文件视图底部（大纲上方）与辅助栏中的「已打开的编辑器」面板绘制。
//!
//! 标题行、分隔线与行几何与大纲、文件树保持一致：通栏上沿 1px 分隔线、相同的行高（`TREE_ROW`）、
//! 圆角行底色（上下各缩 1px）以及固定的图标与文件名列对齐。

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;

use super::*;
use crate::app::{OUTLINE_GAP, OUTLINE_TOP, OpenEditorTarget};

/// 折叠箭头中心距标题行左边的距离（逻辑像素），与大纲、文件树一级目录箭头对齐。
const ARROW: f32 = 18.0;
/// 标题文字距标题行左边的距离（逻辑像素），与大纲标题对齐。
const TITLE: f32 = 28.0;
/// 侧栏模式下文件图标左缘距列表左边的距离（逻辑像素），与文件树一级文件对齐（`14 + 14 + 1.5`）。
const ICON: f32 = 29.5;
/// 侧栏模式下文件名起点距列表左边的距离（逻辑像素），与文件树、大纲第一级名称同列。
const LABEL: f32 = 48.0;

/// 绘制「已打开的编辑器」面板（侧栏文件视图底部或辅助栏标签内容）。
pub(in crate::view) fn draw_open_editors(app: &mut App, frame: &mut Frame<'_>) {
    let area = app.layout.open_editors;
    if area.w <= 0.0 || area.h <= 0.0 {
        app.hits.open_editors.clear();
        return;
    }
    let docked = app.open_editors_docked();
    let mut hits = Vec::new();
    if !docked {
        // 铺侧栏底色并画上沿通栏分隔线（与大纲、插件收缩栏一致），遮住滚到底的文件树行。
        let clip = app.layout.sidebar.intersect(area);
        frame.surface_clipped(area, 0.0, app.palette.sidebar_bg, clip);
        frame.rect_clipped(
            Rect::new(area.x, area.y, area.w, 1.0),
            0.0,
            app.palette.separator,
            clip,
        );
        draw_header(app, frame, clip, &mut hits);
    }
    let list = app.open_editors_list();
    if list.h > 0.0 {
        draw_rows(app, frame, list, docked, &mut hits);
    }
    app.hits.open_editors = hits;
}

/// 绘制标题行：折叠箭头、标题与打开数量。
fn draw_header(
    app: &App,
    frame: &mut Frame<'_>,
    clip: Rect,
    hits: &mut Vec<(Rect, OpenEditorTarget)>,
) {
    let p = &*app.palette;
    let header = app.open_editors_header();
    let band = Rect::new(
        header.x + 8.0,
        header.y + OUTLINE_TOP,
        (header.w - 16.0).max(0.0),
        (header.h - OUTLINE_TOP - OUTLINE_GAP).max(0.0),
    );
    let hovered = app.pointer.hover == Hover::OpenEditor(OpenEditorTarget::Header);
    if hovered {
        let shade = Rect::new(band.x, band.y + 1.0, band.w, band.h - 2.0);
        frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
    }
    let cy = band.y + band.h / 2.0;
    let open = f32::from(u8::from(!app.panels.open_editors.collapsed));
    let share = app.panels.open_editors.motion.map_or(open, |(_, clock)| {
        let progress = clock.progress();
        if app.panels.open_editors.collapsed {
            1.0 - progress
        } else {
            progress
        }
    });
    icons::chevron_turned(
        frame,
        (header.x + ARROW, cy),
        6.0,
        share * FRAC_PI_2,
        p.text_dim,
        clip,
    );
    let title = t!("workspace-open-editors");
    let size = app.fonts.ui_small;
    let end = label(
        frame,
        app,
        size,
        (header.x + TITLE, band),
        title,
        if hovered { p.text } else { p.text_muted },
        clip,
    );
    let count = app.editor.tabs().len().to_string();
    label(
        frame,
        app,
        size,
        (end + 6.0, band),
        &count,
        p.text_dim,
        clip,
    );
    hits.push((band, OpenEditorTarget::Header));
}

/// 绘制已打开标签页列表：文件图标、文件名、同名消歧目录、未保存圆点与悬停关闭按钮。
fn draw_rows(
    app: &mut App,
    frame: &mut Frame<'_>,
    list: Rect,
    docked: bool,
    hits: &mut Vec<(Rect, OpenEditorTarget)>,
) {
    let content = app.editor.tabs().len() as f32 * TREE_ROW;
    let raw_scroll = app.panels.open_editors.scroll;
    {
        let p = &*app.palette;
        let tabs = app.editor.tabs();
        let active_id = app.editor.active().map(|doc| doc.id);
        let root = app.editor.root();

        // 统计同名文件，只有出现重名时才追加相对目录用于区分。
        let mut counts: HashMap<String, usize> = HashMap::new();
        for doc in tabs {
            *counts.entry(doc.name().into_owned()).or_insert(0) += 1;
        }

        let scroll = drawn_scroll(raw_scroll);
        for (i, doc) in tabs.iter().enumerate() {
            let y = list.y + i as f32 * TREE_ROW - scroll;
            if y + TREE_ROW <= list.y || y >= list.bottom() {
                continue;
            }
            let row = Rect::new(list.x, y, list.w, TREE_ROW);
            let clip = row.intersect(list);
            if clip.h <= 0.0 {
                continue;
            }
            let pill = Rect::new(
                row.x + 8.0,
                row.y + 1.0,
                (row.w - 16.0).max(0.0),
                row.h - 2.0,
            );
            let id = doc.id;
            let is_active = active_id == Some(id);
            let row_hovered = matches!(
                app.pointer.hover,
                Hover::OpenEditor(OpenEditorTarget::Row(h) | OpenEditorTarget::Close(h)) if h == id
            );
            let close_hovered = app.pointer.hover == Hover::OpenEditor(OpenEditorTarget::Close(id));

            if is_active {
                frame.rect_clipped(pill, RADIUS_ROW, p.selected, clip);
            } else if row_hovered {
                frame.rect_clipped(pill, RADIUS_ROW, p.hover, clip);
            }

            let cy = icon_center_y(app, row, app.fonts.ui);
            let name = doc.name().into_owned();
            let (icon_x, label_x) = if docked {
                let ix = pill.x + 8.0;
                (ix, ix + (LABEL - ICON))
            } else {
                (row.x + ICON, row.x + LABEL)
            };
            let _ = draw_file_icon(frame, app, (icon_x, cy), &name, clip);

            // 右端区域：悬停显示关闭按钮，未悬停且有未保存修改时显示圆点。
            let close_rect = Rect::new(
                pill.right() - BUTTON_SMALL - 2.0,
                row.y + (row.h - BUTTON_SMALL) / 2.0,
                BUTTON_SMALL,
                BUTTON_SMALL,
            );
            let right_end = if row_hovered {
                if close_hovered {
                    frame.rect_clipped(close_rect, RADIUS_ROW, p.hover, clip);
                }
                let color = if close_hovered { p.text } else { p.text_muted };
                icons::close(frame, center(close_rect), 8.0, color, clip);
                hits.push((close_rect.intersect(list), OpenEditorTarget::Close(id)));
                close_rect.x - 4.0
            } else if doc.is_dirty() {
                let (cx, cy) = center(close_rect);
                frame.rect_clipped(Rect::new(cx - 3.0, cy - 3.0, 6.0, 6.0), 3.0, p.accent, clip);
                close_rect.x - 4.0
            } else {
                pill.right() - 6.0
            };

            let text_clip =
                Rect::new(label_x, row.y, (right_end - label_x).max(0.0), row.h).intersect(clip);
            let color = if is_active || row_hovered {
                p.text
            } else {
                p.text_muted
            };
            let end = ui_text(frame, app, label_x, row, &name, color, text_clip);

            if counts.get(&name).copied().unwrap_or(0) > 1
                && let Some(dir) = doc.path.as_deref().and_then(std::path::Path::parent)
            {
                let rel = root
                    .and_then(|r| dir.strip_prefix(r).ok())
                    .unwrap_or(dir)
                    .display()
                    .to_string();
                if !rel.is_empty() {
                    let dx = end + 6.0;
                    let avail = (text_clip.right() - dx).max(0.0);
                    if avail > 12.0 {
                        let short = ellipsize(frame, &rel, app.fonts.ui_small, avail);
                        ui_text_small(frame, app, dx, row, &short, p.text_dim, text_clip);
                    }
                }
            }

            hits.push((pill.intersect(list), OpenEditorTarget::Row(id)));
        }
    }
    draw_scrollbar(
        app,
        frame,
        ScrollArea::OpenEditors,
        0,
        list,
        raw_scroll,
        content,
    );
}
