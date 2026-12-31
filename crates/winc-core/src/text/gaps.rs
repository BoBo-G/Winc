//! 行内的虚拟宽度：内联提示等内容占用的显示列，以及中西文之间的自动间距。
//!
//! 虚拟宽度记在其后的字符上，即该字符的显示范围从虚拟内容开始：光标位于该列时绘制在虚拟内容
//! 之前，点击虚拟内容落在该列。自动换行时提示与其后的字符在同一段，自动间距只在相邻字符
//! 位于同一段时生效。行尾的虚拟宽度记在列号等于字符数的一项上，只增加行宽。

use ropey::RopeSlice;

use super::{Advance, Behind, CellLayout, CellRule, SUB};

/// 一行中各列之前的虚拟宽度。只有定点坐标计入自动间距，逻辑显示列保持不变。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gaps<'a> {
    /// 内联提示等内容占用的整列：`(列, 显示列数)`，列严格递增，显示列数大于 0。
    pub cells: &'a [(usize, usize)],
    /// 需要在字符前留白的列号，严格递增。只对长度不超过整行读取上限的行记录。
    spacing: &'a [u16],
    /// 一个汉字的定点宽度。
    wide: usize,
}

impl<'a> Gaps<'a> {
    /// 没有虚拟宽度。
    pub const NONE: Gaps<'static> = Gaps::new(&[]);

    /// 仅含整列虚拟内容。
    pub const fn new(cells: &'a [(usize, usize)]) -> Self {
        Self {
            cells,
            spacing: &[],
            wide: 0,
        }
    }

    /// 保留自动间距，替换整列虚拟内容（例如加入输入法组字）。
    pub fn with_cells(self, cells: &'a [(usize, usize)]) -> Self {
        Self { cells, ..self }
    }

    /// 在 `cols` 指定的字符之前留出八分之一汉字宽的间距。
    pub fn with_spacing(self, cols: &'a [u16], advance: Advance) -> Self {
        Self {
            spacing: cols,
            wide: advance.wide_units(),
            ..self
        }
    }

    /// 是否没有虚拟宽度。
    pub fn is_empty(self) -> bool {
        self.cells.is_empty() && self.spacing.is_empty()
    }

    /// 返回第 `col` 列之前的整列虚拟宽度；没有时为 0。
    pub fn at(self, col: usize) -> usize {
        match self.cells.binary_search_by_key(&col, |&(at, _)| at) {
            Ok(i) => self.cells[i].1,
            Err(_) => 0,
        }
    }

    /// 返回列号小于 `col` 的各处整列虚拟宽度之和。
    pub fn before(self, col: usize) -> usize {
        let end = self.cells.partition_point(|&(at, _)| at < col);
        self.cells[..end].iter().map(|&(_, cells)| cells).sum()
    }

    /// 返回整行自动间距的定点宽度上界，包含可能因换行或提示而省略的间距。
    pub fn spacing_units(self) -> usize {
        self.spacing_prefix(self.spacing.len())
    }

    /// 对累计宽度取整，避免每处单独取整使长行逐渐偏移。
    fn spacing_prefix(self, count: usize) -> usize {
        (self.wide * count + 4) / 8
    }

    /// 第 `index` 处间距的定点宽度。按整行的序号分配余数，分段测量与逐列绘制结果相同。
    fn spacing_step(self, index: usize) -> usize {
        self.spacing_prefix(index + 1) - self.spacing_prefix(index)
    }

    /// 返回第 `col` 列之前的虚拟宽度（定点单位）。段首和已有提示的位置不再留白。
    pub fn units_at(self, col: usize, start: usize) -> usize {
        let cells = self.at(col);
        if cells != 0 || col == start {
            return cells * SUB;
        }
        self.spacing
            .binary_search_by_key(&col, |&at| usize::from(at))
            .map_or(0, |i| self.spacing_step(i))
    }

    /// 组字盖住原文时，去掉选区内部和两端的自动间距，保留提示等整列内容。
    pub fn replacing(self, from: usize, to: usize, kept: &'a mut Vec<u16>) -> Self {
        let first = self.spacing.partition_point(|&at| usize::from(at) < from);
        let end = self.spacing.partition_point(|&at| usize::from(at) <= to);
        if first == end {
            return self;
        }
        kept.clear();
        kept.extend_from_slice(&self.spacing[..first]);
        kept.extend_from_slice(&self.spacing[end..]);
        Self {
            spacing: kept,
            ..self
        }
    }
}

/// 按顺序逐列读取虚拟宽度，列号须递增查询。
#[derive(Debug, Clone, Copy)]
pub struct GapCursor<'a> {
    /// 全部虚拟宽度。
    gaps: Gaps<'a>,
    /// 下一处整列虚拟内容在整行中的序号。
    cell: usize,
    /// 下一处自动间距在整行中的序号。
    space: usize,
}

impl<'a> GapCursor<'a> {
    /// 创建从第 `col` 列开始的显示段的读取状态，跳过段首的自动间距。
    pub fn new(gaps: Gaps<'a>, col: usize) -> Self {
        let cell = gaps.cells.partition_point(|&(at, _)| at < col);
        let space = gaps.spacing.partition_point(|&at| usize::from(at) <= col);
        Self { gaps, cell, space }
    }

    /// 返回第 `col` 列之前的整列虚拟宽度。
    pub fn at(&mut self, col: usize) -> usize {
        let items = self.gaps.cells;
        while items.get(self.cell).is_some_and(|&(at, _)| at < col) {
            self.cell += 1;
        }
        match items.get(self.cell) {
            Some(&(at, cells)) if at == col => cells,
            _ => 0,
        }
    }

    /// 返回第 `col` 列之前的虚拟宽度（定点单位），规则同 [`Gaps::units_at`]。
    #[inline]
    pub fn units_at(&mut self, col: usize) -> usize {
        let cells = self.at(col);
        let items = self.gaps.spacing;
        if cells != 0 || items.is_empty() {
            return cells * SUB;
        }
        while items
            .get(self.space)
            .is_some_and(|&at| usize::from(at) < col)
        {
            self.space += 1;
        }
        match items.get(self.space) {
            Some(&at) if usize::from(at) == col => self.gaps.spacing_step(self.space),
            _ => 0,
        }
    }
}

/// 带虚拟宽度的行内列与显示列的换算，制表位按虚拟宽度之后的位置计算。
#[derive(Debug, Clone, Copy)]
pub struct Gapped<'a> {
    /// 列宽计算规则。
    pub rule: CellRule,
    /// 该行的虚拟宽度。
    pub gaps: Gaps<'a>,
}

impl CellLayout for Gapped<'_> {
    fn col_to_cell(&self, line: RopeSlice<'_>, col: usize) -> usize {
        col_to_cell_gapped(line, col, self.rule, self.gaps)
    }

    fn cell_to_col(&self, line: RopeSlice<'_>, cell: usize) -> usize {
        cell_to_col_gapped(line, cell, self.rule, self.gaps)
    }
}

/// 返回 `line` 前 `col` 个字符连同其间的虚拟宽度占用的显示列，即光标位于第 `col` 列时的位置。
///
/// # Panics
///
/// `line` 的前 `col` 个字符中含制表符且 `rule.tab_width` 为 0 时 panic。
pub fn col_to_cell_gapped(
    line: RopeSlice<'_>,
    col: usize,
    rule: impl Into<CellRule>,
    gaps: Gaps<'_>,
) -> usize {
    let rule = rule.into();
    let mut cell = 0;
    let mut behind = Behind::default();
    let mut cursor = GapCursor::new(gaps, 0);
    for (i, c) in line.chars().take(col).enumerate() {
        cell += cursor.at(i);
        cell += behind.cells(c, cell, rule);
    }
    cell
}

/// 把显示列 `target` 换算为 `line` 的行内列：落在字符（连同其前的虚拟宽度）中间时取距离更近
/// 的一侧，落在虚拟内容上时取其后字符的列。
///
/// # Panics
///
/// 在到达目标列之前遇到制表符且 `rule.tab_width` 为 0 时 panic。
pub fn cell_to_col_gapped(
    line: RopeSlice<'_>,
    target: usize,
    rule: impl Into<CellRule>,
    gaps: Gaps<'_>,
) -> usize {
    let rule = rule.into();
    let mut cell = 0;
    let mut behind = Behind::default();
    let mut cursor = GapCursor::new(gaps, 0);
    for (col, c) in line.chars().enumerate() {
        let gap = cursor.at(col);
        if target < cell + gap {
            return col;
        }
        let width = behind.cells(c, cell + gap, rule);
        let start = cell + gap;
        if start + width > target {
            return if target - start > width / 2 {
                col + 1
            } else {
                col
            };
        }
        cell = start + width;
    }
    line.len_chars()
}

/// 返回 `chars` 中每个字符起始处（光标位于该列时）的显示列，共 `chars.len() + 1` 项。
///
/// 第 `i` 项含第 `i` 列之前的虚拟宽度以外的全部宽度；第 `i` 个字符绘制在第 `i` 项加
/// [`Gaps::at`]`(i)` 处。末项不含行尾的虚拟宽度。
///
/// # Panics
///
/// `chars` 中含制表符且 `rule.tab_width` 为 0 时 panic。
pub fn prefix_cells_gapped(
    chars: &[char],
    rule: impl Into<CellRule>,
    gaps: Gaps<'_>,
) -> Vec<usize> {
    let rule = rule.into();
    if gaps.cells.is_empty() {
        return super::prefix_cells(chars, rule);
    }
    let mut cell = 0;
    let mut behind = Behind::default();
    let mut cursor = GapCursor::new(gaps, 0);
    let mut out = Vec::with_capacity(chars.len() + 1);
    out.push(0);
    for (i, &c) in chars.iter().enumerate() {
        cell += cursor.at(i);
        cell += behind.cells(c, cell, rule);
        out.push(cell);
    }
    out
}

#[cfg(test)]
mod tests;
