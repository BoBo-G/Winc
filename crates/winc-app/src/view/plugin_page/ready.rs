//! 已就绪插件页面的布局缓存、滚动定位和可见行绘制。

use super::*;
use crate::app::plugins::pages::Reveal;
use crate::plugin_page::LayoutKey;

/// 在 `area` 中绘制插件发来的内容，内容比 `area` 高时按页面的滚动位置绘制。
pub(super) fn draw_ready(app: &mut App, frame: &mut Frame<'_>, doc: DocumentId, area: Rect) {
    let size = app.fonts.ui;
    let font = [size, app.metrics.ui.cap_height];
    let typing = app.focus == Focus::PageField && app.keyboard_page() == Some(doc);
    let focused = app.focus == app.page_home_focus(doc);
    let (pane, background) = app.page_layout_target(doc);
    let primary = background.is_none()
        || !app
            .editor
            .panes
            .others
            .iter()
            .any(|p| p.active == Some(doc));
    let mut cached = app.preview.pages.take(doc, background);
    let priority = typing
        || app
            .plugin_page(doc)
            .is_some_and(|page| page.view.reveal.is_some());
    let (mut room, reserve) = app.preview.pages.field_room(cached.as_mut(), priority);
    let Some(page) = app.plugin_page_mut(doc) else {
        return;
    };
    let PageState::Ready(tree) = &page.state else {
        return;
    };
    let (tree, sidebar) = (Arc::clone(tree), page.sidebar || page.section);
    let docked = page.docked();
    let (left, width) = page_column(area, tree.wide, page.panel);
    let (pad_top, pad_bottom) = page_pad(page);
    let mut bars = cached
        .as_mut()
        .map(|old| std::mem::take(&mut old.bars))
        .unwrap_or_default();
    let selecting = page
        .view
        .selection
        .as_ref()
        .is_some_and(|s| !s.range().is_empty());
    let mut view = std::mem::take(&mut page.view);
    if !page.controls.patches.is_empty() || !view.picks.is_empty() {
        view.sync_picks(&page.controls.patches);
    }
    let fold_animating = view.sync_folds(&tree);
    let previous_scroll = page.scroll;
    let mut focus = focused.then(|| page.focus.take()).flatten();
    let mut typing = typing.then(|| page.focus.take()).flatten();
    let mut inputs = std::mem::take(&mut page.inputs);
    bars.begin(app);
    let hscroll = std::mem::take(&mut view.hscroll);
    let mut wraps = cached
        .as_mut()
        .map(|old| std::mem::take(&mut old.wraps))
        .unwrap_or_default();
    if cached
        .as_ref()
        .is_none_or(|old| old.key.revision != tree.revision)
    {
        for (index, input) in inputs.iter().enumerate() {
            wraps.entry(input.id.clone()).or_default().index = index;
        }
        wraps.retain(|id, cache| inputs.get(cache.index).is_some_and(|input| input.id == *id));
    }
    let mut resident = cached
        .as_mut()
        .map(|l| std::mem::take(&mut l.resident))
        .unwrap_or_default();
    let base = match sidebar {
        true => app.palette.sidebar_bg,
        false => app.palette.editor_bg,
    };
    let key = LayoutKey {
        revision: tree.revision,
        view: view.revision,
        width,
        font,
        theme: winc_typeset::memo_key(|hasher| {
            use std::hash::Hash;
            (
                typeset::theme_key(&app.palette, base),
                frame.scale().to_bits(),
                app.metrics.cell.to_bits(),
            )
                .hash(hasher);
        }),
        images: app.page_assets_revision(doc),
        height: (tree.roots.iter())
            .any(|node| {
                matches!(
                    node.kind,
                    crate::app::plugins::pages::NodeKind::Box { grow: true, .. }
                )
            })
            .then(|| (area.h - pad_top - pad_bottom).max(0.0)),
    };
    // 图片的内容只随节点、图片库和配色变化，切回被缓存的标签且位置记录已被释放时也重新登记。
    let needs_places =
        !app.has_page_image_places(doc) && tree.roots.iter().any(|node| node.has_images());
    if needs_places
        || cached.as_ref().is_none_or(|old| {
            (old.key.revision, old.key.images, old.key.theme)
                != (key.revision, key.images, key.theme)
        })
    {
        app.track_page_images(doc, &tree);
    }
    let mut measure = Measurer {
        doc,
        images: HashMap::new(),
        app,
        frame,
        inputs: &mut inputs,
        typing: typing.as_deref(),
        reveal: view.reveal.as_deref().map(Arc::from),
        resident: &mut resident,
        room: &mut room,
        background: background.is_some(),
        base,
        wraps: &mut wraps,
    };
    // 多行输入框的高度随文字变化，按排版时的宽度核对。代码框沿用未失效的折行。
    if let Some(old) = &mut cached {
        old.refresh_assets(key.images, &measure);
    }
    let mut unchanged = true;
    let mut previous = None;
    if let Some(old) = &mut cached
        && old.key == key
    {
        previous = old.typing.take();
        if old.edit != view.edit.0 && old.edit + 1 != view.edit.0 {
            unchanged = false;
        }
        // 组字不改变正文的版本，开始、更新和取消组字时同样核对高度。
        let composing = typing.as_deref().is_some_and(|id| {
            let lines = measure.wraps.get(id).and_then(|c| c.lines.as_ref());
            !measure.app.ime.field_preedit.is_empty()
                || lines.is_some_and(|lines| lines.preedit.is_some())
        });
        if old.edit != view.edit.0
            || previous.as_deref() != typing.as_deref()
            || view.reveal.is_some()
            || composing
        {
            let edited = (old.edit != view.edit.0)
                .then_some(view.edit.1.as_deref())
                .flatten();
            for id in [
                previous.as_deref(),
                edited,
                typing.as_deref(),
                view.reveal.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if let Some((_, room, _, _, _, h)) = measure.wraps.get(id).and_then(|c| c.measured)
                {
                    unchanged &= measure.field(id, room + 2.0 * DIALOG_FIELD_INSET) == h;
                }
            }
        }
    }
    let mut rebuilt = false;
    let mut layout = match cached {
        Some(layout) if !layout.pending && layout.key == key && (unchanged || layout.too_large) => {
            layout
        }
        old => {
            rebuilt = true;
            if primary
                && let Some(old) = &old
                && (old.key.revision != key.revision
                    || old.key.images != key.images
                    || old.key == key)
                && !app.page_scrolling(&view)
            {
                old.remember(
                    &tree,
                    &mut view,
                    previous_scroll,
                    typing.as_deref().or(focus.as_deref()),
                );
            }
            let mut layout = PageLayout::new(doc, (&tree, &view), key, old, &mut measure);
            if inputs.is_empty() {
                app.preview.pages.share_geometry(&mut layout);
            }
            layout
        }
    };
    if layout.pending {
        app.request_redraw();
    }
    if fold_animating {
        app.keep_page_moving();
    }
    layout.pane = pane;
    layout.background = background;
    layout.edit = view.edit.0;
    if background.is_none()
        && let Some(Reveal::Field(id, _)) = &view.reveal
        && (layout.placed(&tree, id) || !layout.pending)
        && !wraps.get(id).is_some_and(FieldPaint::wrapping)
    {
        let placed = layout.placed(&tree, id);
        let Some(page) = app.plugin_page_mut(doc) else {
            return;
        };
        page.view = view;
        page.inputs = inputs;
        if let Some(saved) = focus.take().or(typing.take()) {
            page.focus = Some(saved);
        }
        if placed {
            app.apply_page_focus(doc);
        } else {
            page.view.reveal = None;
        }
        let editing = app.focus == Focus::PageField && app.keyboard_page() == Some(doc);
        let Some(page) = app.plugin_page_mut(doc) else {
            return;
        };
        inputs = std::mem::take(&mut page.inputs);
        view = std::mem::take(&mut page.view);
        if editing {
            typing = page.focus.take();
        } else if focused {
            focus = page.focus.take();
        }
    }
    layout.typing = if previous.as_deref() == typing.as_deref() {
        previous
    } else {
        typing.as_deref().map(Arc::from)
    };
    app.page_image_layout(&layout, rebuilt);
    layout.max_scroll = (layout.display_height() + pad_top + pad_bottom - area.h).max(0.0);
    if key.height.is_some() && layout.max_scroll < 0.01 {
        layout.max_scroll = 0.0;
    }
    layout.viewport = (area.h, pad_top);
    if rebuilt && !view.anchors.is_empty() && app.page_scrolling(&view) {
        view.anchors.clear();
    }
    let mut controls = Default::default();
    let scroll = match app.plugin_page_mut(doc) {
        Some(page) => {
            page.view = view;
            if primary {
                if rebuilt && !layout.pending && !page.view.anchors.is_empty() {
                    layout.restore(page);
                }
                let mut followed = None;
                if let Some(id) = typing.as_deref()
                    && let Some(cache) = wraps.get_mut(id)
                    && let Some(input) = inputs.get(cache.index)
                    && input.field.is_multiline()
                    && layout.placed(&tree, id)
                {
                    let field = &input.field;
                    let stamp = (input.revision, field.caret(), field.caret_upstream());
                    if field.caret() <= cache.lines.as_ref().map_or(0, |lines| lines.wrap.end)
                        && cache.follow.replace(stamp) != Some(stamp)
                    {
                        followed = Some(id);
                    }
                }
                let target = match &page.view.reveal {
                    Some(Reveal::Node(id) | Reveal::Top(id))
                        if (!layout.pending || layout.placed(&tree, id))
                            && !wraps.get(id).is_some_and(FieldPaint::wrapping) =>
                    {
                        page.view.reveal.take()
                    }
                    _ => None,
                };
                if let Some(id) = target.as_deref().or(followed) {
                    let caret = wraps
                        .get(id)
                        .and_then(|cache| cache.reveal_caret(inputs.get_mut(cache.index)?));
                    page.view.anchors.clear();
                    let start = matches!(target, Some(Reveal::Top(_)));
                    layout.reveal(page, id, caret, (area.h, pad_top, pad_bottom), start);
                }
            }
            controls = std::mem::take(&mut page.controls);
            let scroll = page.scroll.clamp(0.0, layout.max_scroll);
            if primary && !layout.pending {
                page.scroll = scroll;
            }
            scroll
        }
        None => 0.0,
    };
    let thumb = bars.show(app, None, area, area, scroll, layout.max_scroll);
    // 滚动位置取整到物理像素，触控板的小数位移不使文字逐帧模糊。
    let scroll = (scroll * frame.scale()).round() / frame.scale();
    let top = area.y + pad_top - scroll;
    layout.placement = (left, area.y + pad_top, frame.scale());
    let editing_room = typing.as_ref().map_or(0, |_| room.min(reserve));
    let mut paint = RowPaint {
        selecting,
        mark: None,
        doc,
        stamp: app.page_hit_stamp(doc),
        bars,
        save_offsets: primary && !layout.pending,
        controls,
        labels: std::mem::take(&mut layout.labels),
        readouts: std::mem::take(&mut layout.readouts),
        left,
        right: left + width,
        area,
        ring: area,
        focus,
        keyboard: background.is_none() && app.page_shows_focus(doc),
        typing,
        inputs,
        wraps,
        resident,
        room: room - editing_room,
        editing_room,
        background: background.is_some(),
        base,
        in_card: false,
        docked,
        hscroll,
        shown: std::mem::take(&mut layout.shown),
        floats: Vec::new(),
        drawing_float: false,
    };
    if layout.too_large {
        ui_text(
            frame,
            app,
            area.x + 8.,
            area,
            t!("plugin-layout-limit"),
            app.palette.error,
            area,
        );
    }
    let blocks = layout.display_blocks();
    let first = blocks.partition_point(|block| top + block.y + block.laid.h <= area.y);
    for block in &blocks[first..] {
        let y = top + block.y;
        if y >= area.bottom() {
            break;
        }
        block.laid.visible(area.y - y, area.bottom() - y, |row| {
            draw_row(app, frame, &mut paint, row, y + row.y, &block.laid.images);
        });
    }
    if let Some((thumb, look)) = thumb {
        draw_thumb(frame, &app.palette, thumb, look);
    }
    let floats = std::mem::take(&mut paint.floats);
    if !floats.is_empty() {
        paint.drawing_float = true;
        for (mut float_row, anchor_y, float_images) in floats {
            let max_h = (area.h - 12.0).max(1.0);
            let avail_h = (anchor_y - area.y - 12.0).clamp(1.0, max_h);
            let pop_h = float_row.h.min(avail_h);
            let pop_y = (anchor_y - pop_h - 6.0).max(area.y + 6.0);
            float_row.h = pop_h;
            let pop_rect = Rect::new(paint.left + float_row.x, pop_y, float_row.w, pop_h);
            let hit_start = app.hits.plugin_page.len();
            draw_card(
                frame,
                &app.palette,
                pop_rect,
                RADIUS_POPUP,
                app.palette.popup_bg,
            );
            let saved_base = paint.base;
            let saved_area = paint.area;
            let saved_ring = paint.ring;
            paint.base = app.palette.popup_bg;
            paint.area = area;
            paint.ring = area;
            draw_row(app, frame, &mut paint, &float_row, pop_y, &float_images);
            paint.base = saved_base;
            paint.area = saved_area;
            paint.ring = saved_ring;
            let hit_end = app.hits.plugin_page.len();
            app.hits
                .page_popovers
                .push((pop_rect.intersect(area), hit_start..hit_end));
        }
        paint.drawing_float = false;
    }
    paint.bars.finish();
    if paint.save_offsets {
        app.page_scroll_state(doc, &mut paint.bars);
    }
    layout.bars = paint.bars;
    layout.resident = paint.resident;
    if let Some(page) = app.plugin_page_mut(doc) {
        page.controls = paint.controls;
        page.inputs = paint.inputs;
        page.view.hscroll = paint.hscroll;
        if let Some(focus) = paint.focus.or(paint.typing) {
            page.focus = Some(focus);
        }
    }
    layout.labels = paint.labels;
    layout.readouts = paint.readouts;
    layout.wraps = paint.wraps;
    layout.shown = paint.shown;
    if rebuilt && !layout.pending && background.is_none() {
        typeset::prune(app, doc, &layout);
    }
    app.preview.pages.put(layout);
}
