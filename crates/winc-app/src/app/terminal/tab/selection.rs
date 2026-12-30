//! 终端选区覆盖的范围和其中的文字。

use super::*;

impl SelectionRange {
    /// 线性选区在中间行覆盖整行，矩形选区每行覆盖相同的列。
    fn columns(self, line: u64) -> (usize, usize) {
        let start = if self.block || line == self.from.line {
            self.from.col
        } else {
            0
        };
        let end = if self.block || line == self.to.line {
            self.to.col
        } else {
            usize::MAX
        };
        (start, end)
    }

    /// 第 `line` 行上绘制选区的格范围。矩形边界落在宽字符中间时整字选中。
    pub fn selected_cols(self, line: u64, text: &str) -> Option<(usize, usize)> {
        if !(self.from.line..=self.to.line).contains(&line) {
            return None;
        }
        let (start, end) = self.columns(line);
        if self.block {
            return Some(covered_cells(text, start, end).0);
        }
        (start < end).then_some((start, end))
    }
}

impl TermTab {
    /// 选区按单位扩好的（起点，终点），终点那一格不含；空选区返回 `None`。
    ///
    /// 矩形选区的两点是它的左上角和右下角。
    pub fn selection_range(&self) -> Option<SelectionRange> {
        let s = self.selection?;
        let (from, to) = if s.anchor <= s.head {
            (s.anchor, s.head)
        } else {
            (s.head, s.anchor)
        };
        let (from, to) = match s.unit {
            Unit::Char => (from, to),
            Unit::Block => {
                let (left, right) = (from.col.min(to.col), from.col.max(to.col));
                if left == right {
                    return None;
                }
                (Point { col: left, ..from }, Point { col: right, ..to })
            }
            Unit::Word => {
                let start = self.word_at(from).map_or_else(
                    || Point {
                        col: self
                            .char_span(from.line, from.col)
                            .map_or(from.col, |(s, _)| s),
                        ..from
                    },
                    |(start, _)| start,
                );
                let end = self.word_at(to).map_or_else(
                    || Point {
                        col: self
                            .char_span(to.line, to.col)
                            .map_or_else(|| to.col.saturating_add(1), |(_, e)| e),
                        ..to
                    },
                    |(_, end)| end,
                );
                (start, end)
            }
            // 按逻辑行选：折成几个显示行的一条命令整条选中。
            Unit::Line => (
                Point {
                    line: self.logical_rows(from.line).0,
                    col: 0,
                },
                Point {
                    line: self.logical_rows(to.line).1,
                    col: usize::MAX,
                },
            ),
        };
        (from < to).then_some(SelectionRange {
            from,
            to,
            block: s.unit == Unit::Block,
        })
    }

    /// 鼠标所在位置 `at`（以格为单位，带小数）对应的整字边界。
    ///
    /// 落在字符的左半边取起点、右半边取终点：窄字符在半格处切换，宽字符在两格
    /// 之间切换，不会停在宽字符中间；行还没取回来或超出内容末尾时按单格四舍五入。
    pub(in crate::app::terminal) fn char_boundary(&self, line: u64, at: f32) -> usize {
        if at <= 0.0 {
            return 0;
        }
        match self.char_span(line, at.floor() as usize) {
            Some((start, end)) if at < (start + end) as f32 * 0.5 => start,
            Some((_, end)) => end,
            None => at.round() as usize,
        }
    }

    /// 第 `line` 行第 `col` 格所在字符的格范围（起点，终点），终点不含。
    ///
    /// 行还没取回来或 `col` 超出内容末尾时返回 `None`。
    fn char_span(&self, line: u64, col: usize) -> Option<(usize, usize)> {
        let (range, text) = covered_cells(&self.line(line)?.text, col, col.saturating_add(1));
        (!text.is_empty()).then_some(range)
    }

    /// 选中的文字：软换行的行接起来不加换行，其余行去掉行尾空格、用换行分开。矩形选区每行都分开。
    ///
    /// 没有选区时返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 选区里有还没缓存的历史行时返回 `Err`，带上要先取回的范围；已经滚出回滚缓冲的行不算缺
    /// （取不回来了）。
    pub fn selected_text(&self) -> Result<Option<String>, (u64, u64)> {
        self.text_of_selection(false)
    }

    /// 同 [`TermTab::selected_text`]，但缺的行直接跳过：取过一次还缺（辅助进程那边已经不再保留）
    /// 时用，不会一直要下去。
    pub fn selected_text_lossy(&self) -> Option<String> {
        self.text_of_selection(true).ok().flatten()
    }

    fn text_of_selection(&self, lossy: bool) -> Result<Option<String>, (u64, u64)> {
        let Some(range) = self.selection_range() else {
            return Ok(None);
        };
        let top = range.from.line.max(self.history.0);
        let bottom = range.to.line;
        if bottom < top {
            return Ok(None);
        }
        let mut text = String::new();
        for l in top..=bottom {
            let Some(line) = self.line(l) else {
                if lossy {
                    continue;
                }
                let last = (l + 1..=bottom)
                    .rfind(|&row| self.line(row).is_none())
                    .unwrap_or(l);
                return Err((l, last + 1));
            };
            let (start, end) = range.columns(l);
            let wrapped = line.wrapped && l != bottom && !range.block;
            let selected = covered_cells(logical_text(line), start, end).1;
            if wrapped {
                text.push_str(selected);
            } else {
                text.push_str(selected.trim_end_matches(' '));
                if l != bottom {
                    text.push('\n');
                }
            }
        }
        Ok(Some(text))
    }
}
