//! 字符位置、选区和标记共用各显示行的边界表。

use super::*;

impl Screen<'_> {
    /// 双向文字在绘制标记前就需要确定字形边界。
    pub(super) fn prepare_bidi(&self, frame: &mut Frame<'_>, row: &Row<'_>) -> bool {
        let Some(para) = text::BidiParagraph::new(row.chars) else {
            return false;
        };
        let rule = self.doc.cell_rule(self.tab_width);
        for part in row.parts.clone() {
            row.cache(part).get_or_init(|| {
                bidi_layout(self.app, frame, &para, row.chars, &row.breaks, part, rule)
            });
        }
        true
    }

    /// 每个显示行只在首次绘制或定位时计算一次边界。
    pub(super) fn row_x<'r>(&self, row: &'r Row<'_>, part: usize) -> &'r text::RowX {
        row.cache(part).get_or_init(|| {
            let range = row.breaks.range(part, row.chars.len());
            let start = row.base + row.breaks.indent_units(part);
            text::RowX::segment(
                &row.chars[range.clone()],
                start,
                self.doc.cell_rule(self.tab_width),
                row.gaps,
                range.start,
            )
        })
    }

    /// 指定段末尾的边界仍取该段的右端。
    fn boundary(&self, row: &Row<'_>, part: usize, col: usize, extra: usize) -> f32 {
        let units = match row.aligned {
            Some((positions, ..)) => positions[col.min(positions.len() - 1)] * text::SUB,
            None => self
                .row_x(row, part)
                .x_of(col.saturating_sub(row.breaks.start_of(part))),
        };
        self.app.metrics.text_x(row.x0).x(units + extra)
    }

    /// 返回字符所在段和左边界。
    pub(super) fn place(&self, row: &Row<'_>, pos: usize) -> (usize, f32) {
        let col = pos.saturating_sub(row.line_start).min(row.chars.len());
        let part = row.breaks.row_of(col);
        (part, self.boundary(row, part, col, 0))
    }

    /// 块状光标和标记需要字符左边界。右向左文字的插入光标在字符右侧。
    pub(super) fn char_box(&self, row: &Row<'_>, col: usize) -> (usize, f32, f32) {
        let part = row.breaks.row_of(col);
        if col < row.chars.len()
            && row.aligned.is_none()
            && let text::RowX::Visual(visual) = self.row_x(row, part)
        {
            let bounds = visual.bounds(col - row.breaks.start_of(part));
            let axis = self.app.metrics.text_x(row.x0);
            let x = axis.x(bounds.start);
            return (part, x, axis.x(bounds.end) - x);
        }
        let start = row.breaks.start_of(part);
        let gap = row.gaps.units_at(col, start);
        let left = self.boundary(row, part, col, gap);
        let width = self.boundary(row, part, col + 1, 0) - left;
        (part, left, if width > 0.0 { width } else { self.cell })
    }

    /// 对文本范围相交的每段分别给出纵坐标和左右边界。
    pub(super) fn spans(
        &self,
        row: &Row<'_>,
        start: usize,
        end: usize,
        f: &mut dyn FnMut(f32, f32, f32),
    ) {
        let col = |pos: usize| pos.saturating_sub(row.line_start).min(row.chars.len());
        let (a, b) = (col(start), col(end));
        let first = row.breaks.row_of(a);
        let last = row.breaks.row_of(b.saturating_sub(1).max(a));
        for part in first..=last {
            if a < b
                && row.aligned.is_none()
                && let text::RowX::Visual(visual) = self.row_x(row, part)
            {
                let from = row.breaks.start_of(part);
                let axis = self.app.metrics.text_x(row.x0);
                visual.spans(a.saturating_sub(from)..b - from, |left, right| {
                    f(row.y + part as f32 * self.lh, axis.x(left), axis.x(right));
                });
                continue;
            }
            let space = if a < b {
                leading_space(row.gaps, a, row.breaks.start_of(part))
            } else {
                0
            };
            f(
                row.y + part as f32 * self.lh,
                self.boundary(row, part, a, space),
                self.boundary(row, part, b, 0),
            );
        }
    }
}

impl Row<'_> {
    fn cache(&self, part: usize) -> &std::cell::OnceCell<text::RowX> {
        if part == 0 {
            &self.prefix
        } else {
            &self.following[part - 1]
        }
    }

    /// 移交实际绘制用过的边界，点击无需重新整形。
    pub(super) fn record_bidi(self, doc: &Document, hits: &mut Vec<crate::app::hits::BidiHit>) {
        let caches = std::iter::once(self.prefix).chain(self.following);
        for (part, cache) in caches.enumerate() {
            if let Some(layout @ text::RowX::Visual(_)) = cache.into_inner() {
                let range = self.breaks.range(part, self.chars.len());
                hits.push(crate::app::hits::BidiHit {
                    doc: doc.id,
                    revision: doc.revision,
                    wrap: doc.wrap_width(),
                    line: self.line,
                    part,
                    start: self.line_start + range.start,
                    last: self.line_start + range.end - usize::from(part + 1 < self.breaks.rows()),
                    layout,
                });
            }
        }
    }
}
