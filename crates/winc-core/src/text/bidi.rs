//! 用段落的双向层级重排一个显示行。列号一直是源文的字符偏移，只有显示顺序改变。

use std::ops::Range;

use unicode_bidi::{BidiClass, Level, ParagraphBidiInfo};

use super::{CellRule, Gaps, RowX};

/// 字符是否需要从右向左排版或指定了从右向左的方向。
pub fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08ff | 0x200f..=0x2069 | 0xfb1d..=0xfdff | 0xfe70..=0xfeff | 0x10800..=0x10fff | 0x1e800..=0x1efff)
        && matches!(
            unicode_bidi::bidi_class(c),
            BidiClass::R | BidiClass::AL | BidiClass::RLE | BidiClass::RLO | BidiClass::RLI
        )
}

/// 一行在断行前的双向层级，在各个可见段之间共享。
#[derive(Debug)]
pub struct BidiParagraph {
    levels: Vec<Level>,
    base: Level,
}

impl BidiParagraph {
    /// 对完整逻辑行判断一次方向，折行后即使一段仅含数字或空白也继承该行的层级。
    pub fn new(chars: &[char]) -> Option<Self> {
        if chars.len() > super::MAX_LINE_CHARS || !chars.iter().copied().any(is_rtl_char) {
            return None;
        }
        Some(Self::analyze(chars))
    }

    pub(super) fn analyze(chars: &[char]) -> Self {
        let text: String = chars.iter().collect();
        let para = ParagraphBidiInfo::new(&text, None);
        Self {
            levels: para.reordered_levels_per_char(0..text.len()),
            base: para.paragraph_level,
        }
    }

    /// 在断行后重排指定段。定点宽度按断行时的逻辑顺序计算，保留制表位。
    ///
    /// # Panics
    ///
    /// `chars` 须为构造段落时的字符，`part` 须在其中，制表位宽度须大于零。
    pub fn row(&self, chars: &[char], part: Range<usize>, start: usize, rule: CellRule) -> RowX {
        let segment = &chars[part.clone()];
        let logical = RowX::of(segment, start, rule, Gaps::NONE);
        if part.is_empty() {
            return logical;
        }
        RowX::Visual(Box::new(BidiRow::new(self, segment, part, logical)))
    }
}

/// 双向排版后的字符边界。只有含右向左文字的逻辑行才分配这张表。
#[derive(Debug, Clone)]
pub struct BidiRow {
    // 从左到右的逻辑列号、对应的边界。
    order: Vec<usize>,
    xs: Vec<usize>,
    // 按逻辑列号反查显示位置和方向。
    slots: Vec<(usize, bool)>,
}

impl BidiRow {
    fn new(para: &BidiParagraph, chars: &[char], part: Range<usize>, logical: RowX) -> Self {
        let mut levels = para.levels[part].to_vec();
        // UAX #9 L1：软换行前的空白也要回到段落方向。
        for (level, c) in levels.iter_mut().zip(chars).rev() {
            if !c.is_whitespace() {
                break;
            }
            *level = para.base;
        }
        let order = ParagraphBidiInfo::reorder_visual(&levels);
        let mut xs = Vec::with_capacity(order.len() + 1);
        let mut slots = vec![(0, false); order.len()];
        let mut x = logical.x_of(0);
        for (at, &col) in order.iter().enumerate() {
            slots[col] = (at, levels[col].is_rtl());
            xs.push(x);
            x += logical.x_of(col + 1) - logical.x_of(col);
        }
        xs.push(x);
        Self { order, xs, slots }
    }

    /// 字符占据的定点范围，从左到右。
    pub fn bounds(&self, col: usize) -> Range<usize> {
        match self.slots.get(col) {
            Some(&(at, _)) => self.xs[at]..self.xs[at + 1],
            None => self.end()..self.end(),
        }
    }

    /// 指定的逻辑列是否属于从右向左的区间。
    pub fn rtl(&self, col: usize) -> bool {
        self.slots.get(col).is_some_and(|&(_, rtl)| rtl)
    }

    /// 与 `col` 同方向、视觉上连续的一段文字的逻辑终点（不含）。
    pub fn run_end(&self, col: usize) -> usize {
        let mut end = col + 1;
        while end < self.slots.len()
            && self.rtl(col) == self.rtl(end)
            && self.slots[end].0.abs_diff(self.slots[end - 1].0) == 1
        {
            end += 1;
        }
        end
    }

    /// 从当前列起需一起整形的右向左文字，不跨空白、控制字符或方向切换。
    ///
    /// # Panics
    ///
    /// `col` 必须属于当前显示行，`chars` 以显示行开头为起点。
    pub fn word_end(&self, chars: &[char], col: usize) -> usize {
        let mut end = col + 1;
        if chars[col].is_whitespace() || chars[col].is_control() {
            return end;
        }
        while end < chars.len()
            && !chars[end].is_whitespace()
            && !chars[end].is_control()
            && self.rtl(end)
            && self.slots[end].0 + 1 == self.slots[end - 1].0
        {
            end += 1;
        }
        end
    }

    /// 用字体整形后的字形簇宽度替换格网宽度。传给回调的是逻辑顺序的词和从左到右的字符宽度。
    ///
    /// # Panics
    ///
    /// `chars` 必须是构造该显示行时使用的字符。
    pub fn shape_rtl(&mut self, chars: &[char], mut measure: impl FnMut(&[char], &mut [usize])) {
        // 原处转换为步进，最后只做一次前缀和，避免每个词都移动右侧的所有字符。
        for i in (1..self.xs.len()).rev() {
            self.xs[i] -= self.xs[i - 1];
        }
        let mut col = 0;
        while col < chars.len() {
            if !self.rtl(col) || chars[col].is_whitespace() || chars[col].is_control() {
                col += 1;
                continue;
            }
            let end = self.word_end(chars, col);
            let first = self.slots[end - 1].0 + 1;
            measure(&chars[col..end], &mut self.xs[first..first + (end - col)]);
            col = end;
        }
        for i in 1..self.xs.len() {
            self.xs[i] += self.xs[i - 1];
        }
    }

    /// 显示行的视觉右端，不一定是源文末尾的光标位置。
    pub fn end(&self) -> usize {
        self.xs[self.order.len()]
    }

    pub(super) fn caret(&self, col: usize) -> usize {
        // 方向切换处的光标跟随后一个字符，行尾则取最后一个字符的后缘。
        let past = col >= self.slots.len();
        let (at, rtl) = self.slots[col.min(self.slots.len() - 1)];
        self.xs[at + usize::from(rtl != past)]
    }

    pub(super) fn hit(&self, x: usize, under: bool) -> usize {
        let i = self.xs.partition_point(|&at| at <= x).saturating_sub(1);
        if under && i == self.order.len() {
            return i;
        }
        let i = i.min(self.order.len() - 1);
        let col = self.order[i];
        let right = x.saturating_sub(self.xs[i]) > self.xs[i + 1].saturating_sub(x);
        if under || self.rtl(col) == right {
            return col;
        }
        // 点到字母的后半边时，插入点也要越过零宽的音标，否则对齐字素会退回字母前。
        let mut next = col + 1;
        while next < self.slots.len() && self.bounds(next).is_empty() {
            next += 1;
        }
        next
    }

    /// 选中的连续源文在屏幕上可能分成几段，按从左到右的顺序给出相交区间。
    pub fn spans(&self, cols: Range<usize>, mut add: impl FnMut(usize, usize)) {
        let Some(selected) = self.slots.get(cols.start..cols.end.min(self.slots.len())) else {
            return;
        };
        // 小选区和搜索命中只检查所选字符覆盖的视觉范围。
        let mut first = self.order.len();
        let mut end = 0;
        for &(at, _) in selected {
            first = first.min(at);
            end = end.max(at + 1);
        }
        let mut start = None;
        for i in first..end {
            if cols.contains(&self.order[i]) {
                start.get_or_insert(self.xs[i]);
            } else if let Some(left) = start.take() {
                add(left, self.xs[i]);
            }
        }
        if let Some(left) = start {
            add(left, self.xs[end]);
        }
    }
}
