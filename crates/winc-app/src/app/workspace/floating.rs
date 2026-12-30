//! 查找对话框与位置浮窗共用的移动、缩放和窗口边界约束。

use super::*;

/// 正在移动或调整大小的浮窗。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Panel {
    Search,
    Places,
}

/// 边缘内外各 6 逻辑像素都能拖动。内部返回 (0, 0)，外部返回 None。
pub(super) fn frame_edge(card: Rect, x: f32, y: f32) -> Option<(i8, i8)> {
    const EDGE: f32 = 6.0;
    let grow = Rect::new(
        card.x - EDGE,
        card.y - EDGE,
        card.w + 2.0 * EDGE,
        card.h + 2.0 * EDGE,
    );
    if !grow.contains(x, y) {
        return None;
    }
    let side = |at: f32, low: f32, high: f32| {
        if at < low + EDGE {
            -1
        } else if at > high - EDGE {
            1
        } else {
            0
        }
    };
    Some((
        side(x, card.x, card.right()),
        side(y, card.y, card.bottom()),
    ))
}

/// 把浮窗限制在窗口 `window` 之内，并保证不小于最小大小（窗口放得下时）。
pub(super) fn clamp_frame(rect: Rect, window: Rect, min: (f32, f32)) -> Rect {
    let w = rect.w.max(min.0).min(window.w - 16.0).max(0.0);
    let h = rect.h.max(min.1).min(window.h - 16.0).max(0.0);
    let x = rect.x.clamp(
        window.x + 8.0,
        (window.right() - 8.0 - w).max(window.x + 8.0),
    );
    let y = rect.y.clamp(
        window.y + 8.0,
        (window.bottom() - 8.0 - h).max(window.y + 8.0),
    );
    Rect::new(x.round(), y.round(), w.round(), h.round())
}

impl App {
    /// 顶栏由系统接管拖动和窗口按钮，位置浮窗的外沿也应留在顶栏下方。
    pub(super) fn places_bounds(&self) -> Rect {
        let window = self.layout.window;
        Rect::new(
            window.x,
            TOP_BAR_END,
            window.w,
            (window.bottom() - TOP_BAR_END).max(0.0),
        )
    }

    /// 仅位置浮窗可拖动边缘，普通快速打开面板保持原样。
    pub(in crate::app) fn places_edge(&self, x: f32, y: f32) -> Option<(i8, i8)> {
        let picker = &self.overlays.picker;
        if !picker.open || picker.places().is_none() {
            return None;
        }
        frame_edge(self.layout.picker, x, y).filter(|&edge| edge != (0, 0))
    }

    /// 外沿也属于浮窗，避免按下时触发下方的窗格。
    pub(in crate::app) fn over_picker(&self, x: f32, y: f32) -> bool {
        self.overlays.picker.open
            && (self.layout.picker.contains(x, y) || self.places_edge(x, y).is_some())
    }

    /// 以按下时的边界为基准跟随鼠标，超出窗口后拖回时不会累积偏移。
    pub(in crate::app) fn drag_floating(
        &mut self,
        panel: Panel,
        edge: (i8, i8),
        from: (f32, f32),
        rect: Rect,
    ) {
        let (window, min) = match panel {
            Panel::Search => (self.layout.window, super::search_dialog::MIN_SIZE),
            Panel::Places => (self.places_bounds(), super::picker::PLACES_MIN_SIZE),
        };
        let (x, y) = self.pointer.mouse;
        let (dx, dy) = (x - from.0, y - from.1);
        let frame = if edge == (0, 0) {
            Rect::new(rect.x + dx, rect.y + dy, rect.w, rect.h)
        } else {
            // 拖到窗口外时，对边保持不动。自动布局的浮窗可能比最小尺寸还小。
            let side = |dir, lo: f32, hi: f32, delta: f32, min: f32, start: f32, end: f32| {
                let min = min.min(hi - lo);
                match dir {
                    -1 => ((lo + delta).max(start + 8.0).min(hi - min), hi),
                    1 => (lo, (hi + delta).min(end - 8.0).max(lo + min)),
                    _ => (lo, hi),
                }
            };
            let (left, right) = side(
                edge.0,
                rect.x,
                rect.right(),
                dx,
                min.0,
                window.x,
                window.right(),
            );
            let (top, bottom) = side(
                edge.1,
                rect.y,
                rect.bottom(),
                dy,
                min.1,
                window.y,
                window.bottom(),
            );
            Rect::new(left, top, right - left, bottom - top)
        };
        let next = clamp_frame(frame, window, (0.0, 0.0));
        match panel {
            Panel::Search => self.search_dialog.frame = Some(next),
            Panel::Places => {
                let old = self.layout.picker;
                if old == next {
                    return;
                }
                let old_span = super::picker::picker_span(self);
                self.overlays.picker.places_frame = Some(next);
                self.overlays.picker.places_in = None;
                self.place_places();
                // 放大到能显示预览时，列表反而可能变短。
                if super::picker::picker_span(self) < old_span {
                    self.picker_reveal();
                }
            }
        }
        self.request_redraw();
    }
}
