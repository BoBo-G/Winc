//! 只读分页的页头、范围和自动折行的正文。滚动条只描述当前页，偏移始终相对于整个文件。

use super::*;
use crate::app::scroll::set_scroll_line;

pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>, index: usize, parts: &HexParts) {
    let body = parts.body;
    let lh = app.fonts.line_height;
    let x = parts.offset_x;
    let columns = ((body.right() - x - 20.0) / parts.cell.max(1.0)).max(1.0) as usize;
    let doc = &mut app.editor.documents[index];
    let Some(view) = doc.hex.as_deref_mut() else {
        return;
    };
    frame.surface(app.layout.editor, app.palette.editor_bg);
    if let Some(row) = view.prepare_page(columns) {
        let visible = (body.h / lh).floor().max(1.0) as usize;
        let first = row.min(view.rows().saturating_sub(visible));
        set_scroll_line(doc, first as f64);
    }
    let doc = &app.editor.documents[index];
    let Some(view) = doc.hex.as_deref() else {
        return;
    };
    if let Some(error) = view.failure() {
        let actions = [
            (PlaceholderAction::BrowseText, t!("editor-retry")),
            (PlaceholderAction::ShowHex, t!("editor-browse-hex")),
        ];
        return draw_placeholder(
            app,
            frame,
            t!("editor-unreadable-failed", error = error),
            &actions,
        );
    }
    let p = &*app.palette;
    let header = parts.header;
    let mut left = x;
    for (action, label, enabled) in [
        (
            PlaceholderAction::PreviousPage,
            t!("hex-page-previous"),
            view.adjacent_page(false).is_some(),
        ),
        (
            PlaceholderAction::NextPage,
            t!("hex-page-next"),
            view.adjacent_page(true).is_some(),
        ),
        (PlaceholderAction::ShowHex, t!("editor-encoding-hex"), true),
        (PlaceholderAction::GoToOffset, t!("hex-goto-title"), true),
    ] {
        let Some(hit) = button(app, frame, header, left, action, label, enabled) else {
            break;
        };
        left = hit.0.right() + 6.0;
        if enabled {
            app.hits.placeholder.push(hit);
        }
    }
    let info = match view.page() {
        Some(page) => t!(
            "hex-page-range",
            start = page.start().to_string(),
            end = page.end().saturating_sub(1).to_string(),
            size = view.size().to_string()
        ),
        None => t!("hex-page-loading").to_owned(),
    };
    ui_text_small(frame, app, left + 4.0, header, &info, p.text_dim, header);
    frame.rect(
        Rect::new(header.x, header.bottom() - 1.0, header.w, 1.0),
        p.border,
    );
    let Some(page) = view.page() else { return };
    let selection = view.selection();
    let scroll = drawn_scroll_line(doc.scroll_line, lh);
    let first = scroll.floor().max(0.0) as usize;
    let visible = (body.h / lh).ceil() as usize + 1;
    for row in first..(first + visible).min(page.rows()) {
        let y = body.y + ((row as f64 - scroll) * f64::from(lh)) as f32;
        let band = Rect::new(body.x, y, body.w, lh);
        if selection.contains(&page.offset(row)) {
            let shade = if app.focus == Focus::Editor {
                p.selection
            } else {
                p.selection_inactive
            };
            frame.rect_clipped(band, 0.0, shade, body);
        }
        let baseline = baseline_in(band, app.metrics.mono.ascent, app.metrics.mono.descent);
        let text = page.row(row);
        let expanded;
        let text = if text.contains('\t') {
            expanded = text.replace('\t', "    ");
            &expanded
        } else {
            text
        };
        frame.text(
            Font::mono(app.fonts.code),
            (x, baseline),
            text,
            p.text,
            body,
        );
    }
    let content = scroll_content_height(app.text_max_scroll(page.rows(), body.h), body.h, lh);
    draw_scrollbar(
        app,
        frame,
        ScrollArea::Editor,
        doc.id.0,
        body,
        (scroll * f64::from(lh)) as f32,
        content,
    );
}

pub(super) fn button(
    app: &App,
    frame: &mut Frame<'_>,
    header: Rect,
    x: f32,
    action: PlaceholderAction,
    label: &str,
    enabled: bool,
) -> Option<(Rect, PlaceholderAction)> {
    let p = &*app.palette;
    let width = frame.measure(Font::ui(app.fonts.ui_small), label).ceil() + 12.0;
    let rect = Rect::new(x, header.y, width, (header.h - 1.0).max(0.0));
    if rect.right() > header.right() {
        return None;
    }
    if enabled && app.pointer.hover == Hover::Placeholder(action) {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, header);
    }
    let color = if enabled { p.accent } else { p.text_dim };
    ui_text_small(frame, app, rect.x + 6.0, rect, label, color, header);
    Some((rect, action))
}
