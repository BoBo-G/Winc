//! 编辑区的滚动：滚动位置的写入、限制范围、跳转过渡，以及使光标保持可见的滚动。
//!
//! `Document::scroll_line` 只经 [`set_scroll_line`] 和 [`swap_scroll_line`] 写入，由 `xtask` 的
//! 测试检查。跳转过渡期间字段保存目标位置，绘制时换入插值位置（见 [`super::glide`]）。

use super::*;

use winc_editor::Document;

/// 触发平滑滚动的最小滚动距离（显示行）。
///
/// 键入或上下移动光标通常只滚动一两行，此时直接到达；否则连续按方向键时画面会滞后于光标。
pub(crate) const GLIDE_MIN_ROWS: f64 = 2.0;
/// 打字机模式中平滑滚动的最短距离（行）：更近时直接到达，几乎不可见的移动不启动过渡。
pub(crate) const TYPEWRITER_MIN: f64 = 0.05;

/// 编辑区平滑滚动的状态。
///
/// 文档的滚动位置已经是目标，绘制时按时钟从 `from` 插值到目标。
#[derive(Debug, Clone)]
pub struct ScrollGlide {
    /// 正在滚动的文档；切换标签页后停止平滑滚动。
    pub doc: DocumentId,
    /// 开始时屏幕上的滚动位置（显示行）。
    pub from: f64,
    /// 本次平滑滚动的时钟。
    pub clock: Clock,
}

impl ScrollGlide {
    /// 返回目标位置为 `to`（显示行）时此刻屏幕上的滚动位置。
    pub(crate) fn shown(&self, to: f64) -> f64 {
        self.clock.between_rows(self.from, to)
    }
}

/// 把 `doc` 的滚动位置设为 `row`（显示行，可为小数），不限制范围。
///
/// 当前文档需要限制范围时之后调用 [`App::clamp_scroll`]；需要平滑滚动时，写入前记下原位置，
/// 写入后调用 [`App::glide_scroll`]。
pub(crate) fn set_scroll_line(doc: &mut Document, row: f64) {
    doc.scroll_line = row;
}

/// 交换 `doc` 的滚动位置与 `row`（显示行）。
///
/// 供绘制时临时换入另一状态下的滚动位置，绘制后再次调用以换回。
pub(crate) fn swap_scroll_line(doc: &mut Document, row: &mut f64) {
    std::mem::swap(&mut doc.scroll_line, row);
}

/// 断行变化前屏幕顶部的位置：（行号，段号，显示行内的小数部分）。
///
/// 重新断行后按同一行、同一段恢复滚动位置，顶部文字不随上方各行段数的变化而移动。
pub(crate) struct TopRow(usize, usize, f64);

impl TopRow {
    /// 记录 `doc` 当前的顶部位置。
    pub(crate) fn of(doc: &Document) -> Self {
        let (line, part) = doc.line_and_part(doc.scroll_line.max(0.0) as usize);
        TopRow(line, part, doc.scroll_line.fract())
    }

    /// 按记录的位置恢复 `doc` 的滚动位置；`wrapping` 为 `true` 时横向滚动归零。
    pub(crate) fn restore(&self, doc: &mut Document, wrapping: bool) {
        let TopRow(line, part, fraction) = *self;
        let part = part.min(doc.rows_of(line).saturating_sub(1));
        set_scroll_line(doc, (doc.row_of(line) + part) as f64 + fraction);
        if wrapping {
            doc.scroll_x = 0.0;
        }
    }
}

impl App {
    /// 返回 `scroll_line` 的最大值（显示行）。普通文档见 [`Self::text_max_scroll`]，
    /// 差异标签还需容纳展开折叠段后的阅读位置。
    pub(in crate::app) fn max_scroll_line(&self) -> f64 {
        let height = self.scroll_track().h;
        if let Some(view) = self.editor.active().and_then(|d| d.diff.as_deref()) {
            return crate::app::diff::diff_max_scroll(view, height, self.fonts.line_height);
        }
        self.text_max_scroll(self.row_count(), height)
    }

    /// 返回有 `rows` 行、可见高度为 `height` 的当前视图的最大滚动位置（显示行）。
    ///
    /// `editor.scrollBeyondLastLine` 只扩展文本和十六进制视图的滚动范围。
    /// 合并差异和提交日志沿用 [`winc_layout::editor_max_scroll`]，与滚动条绘制一致。
    pub(crate) fn text_max_scroll(&self, rows: usize, height: f32) -> f64 {
        let max = winc_layout::editor_max_scroll(rows, height, self.fonts.line_height);
        if max > 0.0
            && self.config.scroll_beyond_last_line == Some(true)
            && self.text_scroll_active()
        {
            return (rows - 1) as f64;
        }
        max
    }

    /// 当前视图是否采用 `editor.scrollBeyondLastLine` 设置。
    fn text_scroll_active(&self) -> bool {
        self.active_shows_text() || self.hex_active()
    }

    /// 返回当前文档纵向滚动位置的上限（显示行）。
    ///
    /// 打字机模式下文末的行同样居中：上限放宽到光标所在行居中时的位置。
    fn scroll_limit(&self) -> f64 {
        let max = self.max_scroll_line();
        let Some(doc) = self.editor.active().filter(|_| self.markdown_typewriter()) else {
            return max;
        };
        let row = doc.row_at(doc.selection.head) as f64;
        max.max(row + 0.5 - self.visible_lines() as f64 / 2.0)
    }

    /// 把当前文档的滚动位置设为 `row`（显示行），不限制范围，不做平滑滚动。
    ///
    /// 进行中的平滑滚动继续滚向新的目标。
    pub(in crate::app) fn set_active_scroll(&mut self, row: f64) {
        if let Some(doc) = self.editor.active_mut() {
            set_scroll_line(doc, row);
            if row > 0.0 && self.bars.find.top_gap > 0.0 {
                self.place_find_gap(0.0);
            }
        }
    }

    /// 查找条从编辑区顶部实际遮住的高度。只为正文留出滚动余量，至少留一行可见。
    pub(in crate::app) fn find_scroll_room(&self) -> f32 {
        let l = &self.layout;
        if l.search.h <= 0.0 || !self.find_in_text() || self.merge_panes_placed() {
            return 0.0;
        }
        (l.search.bottom() - l.editor.y).clamp(0.0, (l.editor.h - self.fonts.line_height).max(0.0))
    }

    /// 只移动正文和行号的共同起点，查找条、缩略图和滚动条仍以完整编辑区为准。
    pub(in crate::app) fn place_find_gap(&mut self, pixels: f32) {
        if pixels <= 0.0 && self.bars.find.top_gap == 0.0 {
            return;
        }
        let room = self.find_scroll_room();
        let gap = if self.editor.active().is_some_and(|d| d.scroll_line > 0.0) {
            0.0
        } else {
            pixels.clamp(0.0, room)
        };
        self.bars.find.top_gap = gap;
        if room > 0.0 {
            let l = &mut self.layout;
            for area in [&mut l.text, &mut l.gutter] {
                area.y = l.editor.y + gap;
                area.h = l.editor.h - gap;
            }
        }
    }

    /// 行号为负的部分只在查找条打开时可用，文档自身始终从第零行起滚动。
    pub(in crate::app) fn scroll_editor_to_row(&mut self, row: f64) {
        self.set_active_scroll(row.max(0.0));
        if row <= 0.0 {
            self.place_find_gap((-row * f64::from(self.fonts.line_height)) as f32);
        }
    }

    /// 滚动条的零点位于查找条留白的最上端。
    pub(crate) fn editor_scroll_pixels(&self, line: f64) -> f32 {
        (line * f64::from(self.fonts.line_height)) as f32 + self.find_scroll_room()
            - self.bars.find.top_gap
    }

    /// 按滚轮或触控板的增量 `dx`、`dy`（逻辑像素，向右、向下滚动为负）滚动文档 `id`；`id` 不是
    /// 当前文档时不滚动。
    pub(in crate::app) fn scroll_editor_by_pixels(&mut self, id: DocumentId, dx: f32, dy: f32) {
        let lh = self.fonts.line_height;
        // 三栏合并中鼠标位于左/右只读栏上时，横向滚动仅作用于该栏，纵向仍联动三栏。
        let merge_side = if self.merge_panes_placed() && dx != 0.0 {
            let (mx, my) = self.pointer.mouse;
            (0..2).find(|&side| self.git.merge.pane_rects[side].contains(mx, my))
        } else {
            None
        };
        if let Some(side) = merge_side {
            self.scroll_merge_side_x(side, dx);
        }
        let Some(doc) = self.editor.active_mut().filter(|d| d.id == id) else {
            return;
        };
        let row = doc.scroll_line - f64::from(dy + self.bars.find.top_gap) / f64::from(lh);
        if merge_side.is_none() {
            // 展开的超长行可达数千万像素宽，`f32` 在该处的间隔大于一次滚动的距离：没有体现在滚动
            // 位置上的部分留到下一次，不丢弃。
            let x = f64::from(doc.scroll_x) - f64::from(dx) + self.scroll.wheel.carry_x;
            doc.scroll_x = x as f32;
            self.scroll.wheel.carry_x = x - f64::from(doc.scroll_x);
        }
        let wanted = doc.scroll_x;
        if dy != 0.0 {
            self.scroll_editor_to_row(row);
        }

        self.clamp_scroll();
        // 到达两端后不再累计。
        if self
            .editor
            .active()
            .is_some_and(|doc| doc.scroll_x != wanted)
        {
            self.scroll.wheel.carry_x = 0.0;
        }
    }

    /// 把编辑区向上（`down` 为真时向下）滚动一行，光标不动。返回是否已处理。
    ///
    /// 作用于文本、差异和可编辑的 Markdown 预览。焦点在 Git 面板、表格或只读的预览上，以及显示
    /// 图片、日志等其他内容时返回 `false`，按键仍按该视图原有的方式处理。
    pub(in crate::app) fn scroll_one_line(&mut self, down: bool) -> bool {
        if self.git_panel_focused() || self.table_focused() || self.markdown_focused() {
            return false;
        }
        let step = if down { 1.0 } else { -1.0 } * self.fonts.line_height;
        if self.markdown_live() {
            self.scroll_markdown_to(self.preview.markdown.scroll() + step);
            return true;
        }
        let Some(doc) = self.editor.active() else {
            return false;
        };
        if !doc.shows_text() && doc.diff.is_none() {
            return false;
        }
        self.scroll_editor_by_pixels(doc.id, 0.0, -step);
        self.request_redraw();
        true
    }

    /// 视口以上的内容变高、变矮，文档 `doc` 的滚动位置随之移动了 `delta` 行后调用：正在进行的
    /// 平滑滚动的起点一起移动，屏幕上的内容不跳。
    pub(in crate::app) fn shift_scroll_glide(&mut self, doc: DocumentId, delta: f64) {
        if let Some(glide) = self.scroll.glide.as_mut().filter(|g| g.doc == doc) {
            glide.from += delta;
        }
    }

    /// 在编辑区纵向滚动位置从 `from` 变为当前值后调用，距离较远时启动平滑滚动。
    ///
    /// 距离不小于 [`GLIDE_MIN_ROWS`] 行时按 [`ScrollGlide`] 平滑滚动，否则直接到达目标。
    /// 已在滚动时从屏幕上的当前位置继续滚动，不跳回起点。
    /// 动态效果关闭或没有窗口时不播放动画。
    pub(in crate::app) fn glide_scroll(&mut self, from: f64) {
        self.glide_scroll_over(from, GLIDE_MIN_ROWS);
    }

    /// 同 [`Self::glide_scroll`]，距离不小于 `min` 行时平滑滚动。
    fn glide_scroll_over(&mut self, from: f64, min: f64) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        let (id, to) = (doc.id, doc.scroll_line);
        let shown = match &self.scroll.glide {
            Some(g) if g.doc == id => g.shown(from),
            _ => from,
        };
        if (to - shown).abs() < min {
            // 距离较近时直接到达；同一文档正在进行的平滑滚动保留，继续滚向新目标。
            if self.scroll.glide.as_ref().is_some_and(|g| g.doc != id) {
                self.scroll.glide = None;
            }
            return;
        }
        self.scroll.glide = self
            .clock(crate::app::animation::SCROLL_GLIDE)
            .map(|clock| ScrollGlide {
                doc: id,
                from: shown,
                clock,
            });
    }

    /// 视口是否正在平滑滚动到当前文档的某一位置（跳转、居中光标）。
    ///
    /// 这种滚动由移动光标引起，光标的目标会随之一帧帧移动；光标动画应跟着目标走，而不是把
    /// 它当成滚轮滚动而直接跳到目标。
    pub(crate) fn caret_scrolls(&self) -> bool {
        self.scroll
            .glide
            .as_ref()
            .is_some_and(|glide| self.editor.active().is_some_and(|doc| doc.id == glide.doc))
    }

    /// Markdown 预览是否正在平滑滚动（打字机模式或跳转过渡）。
    ///
    /// 这种滚动随光标移动开始，移动中的预览光标应跟着目标走；普通滚轮滚动不在此列，光标随文字
    /// 直接移动，不额外滞后。
    pub(crate) fn markdown_caret_scrolls(&self) -> bool {
        self.scroll
            .pane_glides
            .iter()
            .any(|glide| glide.target == ScrollTarget::Markdown)
    }

    /// 结束编辑区的平滑滚动，滚动位置停在此刻屏幕上显示的位置。
    ///
    /// 用于用户直接控制滚动（按下鼠标、滚轮、触摸、拖动滚动条或缩略图）时：此后的命中测试和
    /// 滚动都从屏幕上看到的位置开始，画面不跳到目标位置。
    pub(in crate::app) fn settle_editor_glide(&mut self) {
        let Some(glide) = self.scroll.glide.take() else {
            return;
        };
        if let Some(doc) = self.editor.active_mut().filter(|d| d.id == glide.doc) {
            let shown = glide.shown(doc.scroll_line);
            set_scroll_line(doc, shown);
        }
    }

    /// 滚动编辑区，使光标保持在可见范围内。
    ///
    /// 上下各留一行余量（顶部有固定行时，留出固定行占用的行数），左右各留 4 个单元格。
    /// 选区的任一端处在折叠的块内（查找、转到行、撤销都可能把光标移到折叠处）时，先展开。
    ///
    /// 打字机模式下光标所在行停在中间，每换一行都平滑滚动，不论距离远近。
    pub(in crate::app) fn ensure_caret_visible(&mut self) {
        let before = self.editor.active().map(|d| d.scroll_line);
        let typewriter = self.markdown_typewriter() && self.scroll.keyed;
        self.reveal_position(self.vim_scroll_caret());
        if let Some(before) = before {
            let min = if typewriter {
                TYPEWRITER_MIN
            } else {
                GLIDE_MIN_ROWS
            };
            self.glide_scroll_over(before, min);
        }
    }

    /// 把光标所在行滚到编辑区的中间，光标位置不变；光标在折叠的块内时先展开。
    pub(in crate::app) fn recenter_caret(&mut self) {
        let before = self.editor.active().map(|doc| doc.scroll_line);
        let Some(row) = self.reveal_position(self.vim_scroll_caret()) else {
            return;
        };
        let visible = self.visible_lines() as f64;
        let max_scroll = self.max_scroll_line();
        let Some(doc) = self.editor.active_mut() else {
            return;
        };
        set_scroll_line(doc, (row + 0.5 - visible / 2.0).clamp(0.0, max_scroll));
        self.clamp_scroll();
        if let Some(before) = before {
            self.glide_scroll(before);
        }
        self.request_redraw();
    }

    /// 直接滚动到指定位置，未指定时显示选区的光标端。返回目标所在的显示行。
    pub(in crate::app) fn reveal_position(&mut self, position: Option<usize>) -> Option<f64> {
        let doc = self.editor.active_mut()?;
        let range = position.map_or(doc.selection, Selection::point);
        if !range.is_empty() {
            doc.reveal(range.anchor);
        }
        doc.reveal(range.head);
        let line = doc.text().line_of(range.head);
        let row = doc.row_at(range.head) as f64;
        let mut scroll = doc.scroll_line;
        let visible = self.visible_lines();
        let centered = self.markdown_typewriter() && self.scroll.keyed;
        let top = if !centered && visible >= 3 && row < scroll + sticky_limit(visible) as f64 {
            (self.sticky_depth(line) as f64).max(1.0)
        } else {
            1.0
        };
        let visible = visible as f64;
        if centered {
            scroll = (row + 0.5 - visible / 2.0).max(0.0);
        } else if visible < 3.0 {
            scroll = scroll.clamp((row + 1.0 - visible).max(0.0), row);
        } else if row < scroll + top {
            scroll = (row - top).max(0.0);
        } else if row > scroll + visible - 2.0 {
            scroll = (row - visible + 2.0).max(0.0);
        }
        self.set_active_scroll(scroll.clamp(0.0, self.max_scroll_line().max(row)));
        self.scroll_selection_x(range);
        self.clamp_scroll_x();
        Some(row)
    }

    /// 按匹配首尾的显示行居中。能放下时完整显示，过高时优先露出开头。
    pub(in crate::app) fn scroll_to_match(&mut self, range: Selection) {
        self.scroll_selection_x(range);
        let Some(doc) = self.editor.active() else {
            return;
        };
        let first = doc.row_at(range.from());
        let last = doc.row_at(range.to());
        let line = doc.text().line_of(range.from());
        let visible = self.visible_lines() as f64;
        let scroll = doc.scroll_line;
        let covered = self.match_overlap(doc, range.to(), first, last);
        let top = covered.max(self.sticky_depth(line) as f64);
        if (first as f64) < scroll + top.max(1.0) || last as f64 > scroll + visible - 2.0 {
            let spare = visible - top - (last - first + 1) as f64;
            let target = first as f64 - top - spare.max(0.0) * 0.5;
            self.set_active_scroll(target.clamp(0.0, self.max_scroll_line()));
            // 文件开头无法继续上滚时，只补足仍被查找条挡住的部分。
            if (first as f64) < covered {
                let missing = (covered - first as f64) * f64::from(self.fonts.line_height);
                self.place_find_gap(self.bars.find.top_gap + missing as f32);
            }
        }
        self.clamp_scroll_x();
    }

    /// 返回查找条遮挡的高度（显示行）。跨行匹配的末段可能很短，检查查找条下方的每一段。
    fn match_overlap(&self, doc: &Document, end: usize, first: usize, last: usize) -> f64 {
        let bar = self.layout.search;
        if bar.h <= 0.0 {
            return 0.0;
        }
        let text = self.layout.text;
        let height = (bar.bottom() - text.y) / self.fonts.line_height;
        let rows = height.ceil() as usize;
        let axis = self.metrics.text_x(text.x + self.text_pad() - doc.scroll_x);
        let tab_width = self.editor.active_tab_width();
        for row in first..(last + 1).min(first + rows) {
            let overlap = f64::from(height) - (row - first) as f64;
            let (line, part) = doc.line_and_part(row);
            let col = if row == last {
                doc.text().pos_to_line_col(end).1
            } else if part + 1 < doc.rows_of(line) {
                // 匹配延伸到下一折行，当前段一直到达右边缘。
                return overlap;
            } else {
                doc.text().line_len(line)
            };
            let right = doc.x_in_row_units(line, col.min(doc.line_limit(line)), tab_width);
            if axis.x(right) > bar.x {
                return overlap;
            }
        }
        0.0
    }

    /// 横向显示选区。调用方确定纵向位置后，再按最终视口中的行宽限制滚动量。
    fn scroll_selection_x(&mut self, range: Selection) {
        let width = self.layout.text.w;
        let pad = self.text_pad();
        let cell = self.metrics.cell;
        let tab_width = self.editor.active_tab_width();
        let bar = self.layout.scrollbar_hit();
        let Some(doc) = self.editor.active_mut() else {
            return;
        };
        if doc.is_wrapping() {
            doc.scroll_x = 0.0;
            return;
        }
        // Vim 普通模式的光标停在匹配起点，整段放不下时优先露出这一端。
        let (head, anchor) = if range.anchor == doc.selection.head {
            (range.anchor, range.head)
        } else {
            (range.head, range.anchor)
        };
        let (line, col) = doc.text().pos_to_line_col(head);
        // 按列对齐的 CSV 先计算并记录当前版本的列信息，之后的换算和绘制都使用该结果。
        doc.columns(tab_width);
        // 截断行只滚动到显示部分的末尾，避免视口移到空白处。
        let limit = doc.line_limit(line);
        let axis = self.metrics.text_x(0.0);
        let measured = self.hits.bidi_hit(doc, line, 0);
        let fallback = measured
            .is_none()
            .then(|| doc.visual_row(line, tab_width))
            .flatten();
        let visual = measured.map(|hit| &hit.layout).or(fallback.as_ref());
        let x = |col: usize| {
            axis.x(visual.map_or_else(
                || doc.col_to_x(line, col.min(limit), tab_width),
                |row| row.x_of(col),
            ))
        };
        let caret_x = x(col);
        let room = (width - pad - bar).max(0.0);
        let margin = (cell * 4.0).min(room / 2.0);
        let right = room - margin;

        // 单行选区能放进视口时，两端都要可见。
        let (mut need_left, mut need_right) = (caret_x, caret_x);
        if !range.is_empty() {
            let (anchor_line, col) = doc.text().pos_to_line_col(anchor);
            if anchor_line == line {
                let anchor_x = x(col);
                if (anchor_x - caret_x).abs() <= right - margin {
                    need_left = anchor_x.min(caret_x);
                    need_right = anchor_x.max(caret_x);
                }
            }
        }

        if need_left < doc.scroll_x + margin {
            doc.scroll_x = (need_left - margin).max(0.0);
        } else if need_right > doc.scroll_x + right {
            // 目标在视口之外时右侧留出三分之一，使其后的内容可见。
            let jumped = need_right > doc.scroll_x + room + margin;
            let right = if jumped {
                right.min(room * 2.0 / 3.0)
            } else {
                right
            };
            // 起止两端放不进剩下的宽度时，以左端为准。
            doc.scroll_x = (need_right - right).min(need_left - margin).max(0.0);
        }
    }

    /// 把当前文档的纵向和横向滚动位置限制在有效范围内；纵向上限见 [`Self::scroll_limit`]。
    pub(in crate::app) fn clamp_scroll(&mut self) {
        self.clamp_scroll_y();
        self.clamp_scroll_x();
    }

    /// 切换标签、窗格或更改滚过末行的设置后，只调整可见文本或十六进制视图的纵向位置。
    pub(in crate::app) fn clamp_text_scroll(&mut self) {
        if self.text_scroll_active() {
            self.clamp_scroll_y();
        }
    }

    /// 把当前文档的纵向滚动位置限制在有效范围内。
    fn clamp_scroll_y(&mut self) {
        let max_scroll = self.scroll_limit();
        if let Some(doc) = self.editor.active() {
            self.set_active_scroll(doc.scroll_line.clamp(0.0, max_scroll));
        }
    }

    /// 把当前文档的横向滚动位置限制在有效范围内。
    fn clamp_scroll_x(&mut self) {
        // 合并差异标签的文档本身是空的，横向范围按其中的各段。
        let combined = self.combined_tab().map(|tab| tab.doc);
        let Some(doc) = self.editor.active_mut() else {
            return;
        };
        if doc.diff.is_some() || combined == Some(doc.id) {
            // 差异的两侧共用一个横向滚动位置。
            let max_x = self.diff_hscroll().map_or(0.0, |h| h.max);
            if let Some(doc) = self.editor.active_mut() {
                doc.scroll_x = doc.scroll_x.clamp(0.0, max_x);
            }
            return;
        }
        if doc.is_wrapping() {
            doc.scroll_x = 0.0;
            return;
        }

        let max_x = self.text_max_scroll_x();
        if let Some(doc) = self.editor.active_mut() {
            doc.scroll_x = doc.scroll_x.clamp(0.0, max_x);
        }
    }
}
