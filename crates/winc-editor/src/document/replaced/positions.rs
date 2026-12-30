//! 纯文本全部替换的双向位置映射。记录各处替换在两份正文中的字符偏移，不保留匹配文字。
//! 等长、等间隔的匹配合并为一项。交换快照时只查找当前的标记，不遍历所有匹配。

use super::*;

pub(crate) struct SearchMap {
    runs: Vec<Run>,
    /// 替换模板规范化换行后的字符数，所有匹配共用。
    inserted: usize,
    /// 下一次交换是否从替换后的正文回到原文。
    reverse: bool,
}

struct Run {
    before: usize,
    after: usize,
    removed: usize,
    /// 相邻两处匹配之间保留的字符数。间隔超过 u32 时另起一组。
    gap: u32,
    count: u32,
}

impl SearchMap {
    pub(crate) fn new(inserted: usize) -> Self {
        Self {
            runs: Vec::new(),
            inserted,
            reverse: false,
        }
    }

    /// 按原文顺序加入一处非空匹配。混用 LF 和 CRLF 时原文中各处的字符数可能不同。
    pub(crate) fn push(&mut self, start: usize, end: usize) {
        let removed = end - start;
        let after = if let Some(last) = self.runs.last_mut() {
            let count = last.count as usize;
            let between = last.gap as usize * (count - 1);
            let gap = start - (last.before + last.removed * count + between);
            // 第二处确定间隔。原文和结果中的间隔相同，只有匹配本身的长度不同。
            if removed == last.removed
                && let Ok(gap) = u32::try_from(gap)
                && (count == 1 || gap == last.gap)
                && let Some(next) = last.count.checked_add(1)
            {
                last.gap = gap;
                last.count = next;
                return;
            }
            last.after + self.inserted * count + between + gap
        } else {
            start
        };
        self.runs.push(Run {
            before: start,
            after,
            removed,
            gap: 0,
            count: 1,
        });
    }

    pub(super) fn held_bytes(&self) -> usize {
        self.runs.capacity() * size_of::<Run>()
    }

    /// 起点不晚于 `pos` 的最后一处替换，分别给出在当前文本和待换入文本中的范围。
    fn preceding(&self, pos: usize) -> Option<(Range<usize>, Range<usize>)> {
        let index = self.runs.partition_point(|r| {
            let start = if self.reverse { r.after } else { r.before };
            start <= pos
        });
        let run = self.runs.get(index.checked_sub(1)?)?;
        let (from, to, old, new) = if self.reverse {
            (run.after, run.before, self.inserted, run.removed)
        } else {
            (run.before, run.after, run.removed, self.inserted)
        };
        // 撤销连续删除时，原先的多处匹配现在共用同一个起点，后续文字越过整组插入。
        let last = run.count as usize - 1;
        let gap = run.gap as usize;
        let i = (pos - from)
            .checked_div(old + gap)
            .unwrap_or(last)
            .min(last);
        let start = from + i * (old + gap);
        let target = to + i * (new + gap);
        Some((start..start + old, target..target + new))
    }

    pub(super) fn swap(
        &mut self,
        from: &Content,
        to: &Content,
        bookmarks: &mut Bookmarks,
        marks: &mut Marks,
    ) {
        bookmarks.remap(|line| {
            if line >= from.line_count() {
                return None;
            }
            let pos = from.line_start(line);
            let Some((old, new)) = self.preceding(pos) else {
                return Some(line);
            };
            if pos >= old.end {
                return Some(to.line_of(new.end + (pos - old.end)));
            }
            // 与 Bookmarks::edit 一致，修改落在行内时保留起始行，删除整行时移除标记。
            let whole = from.line_start(from.line_of(old.end)) == old.end;
            (pos == old.start && !whole).then(|| to.line_of(new.start))
        });
        marks.remap(|pos| {
            let pos = pos.min(from.end_pos());
            let Some((old, new)) = self.preceding(pos) else {
                return (pos, false);
            };
            if pos >= old.end {
                return (new.end + (pos - old.end), false);
            }
            // 与 Marks::edit 一致，替换保持排版时保留区间内的相对位置。
            if old.len() == new.len()
                && winc_core::text::same_line_breaks(
                    from.rope().unwrap().slice(old.clone()).chars(),
                    to.rope().unwrap().slice(new.clone()).chars(),
                )
            {
                return (new.start + (pos - old.start), false);
            }
            let line = from.line_of(pos);
            let (start, end) = (from.line_start(line), from.line_end(line));
            let deleted =
                old.start <= start && end <= old.end && (old.start < start || end < old.end);
            (new.start, deleted)
        });
        self.reverse = !self.reverse;
    }
}

#[cfg(test)]
mod tests;
