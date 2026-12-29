//! 缩进参考线和括号对引导线的定位与绘制。

use super::*;
use winc_config::BracketGuides;

/// 返回光标所在代码块的缩进参考线（所在的格与行范围），用于加深绘制以标示嵌套层级。
///
/// 光标位于块的开头一行（下一个非空行缩进更深，如 `if x {`）时取块内一层，否则取光标行
/// 所在的层；从光标向上、向下扩展，空行和缩进更深的行均属于该块。只在 `visible` 内查找：
/// 光标不在屏幕上时返回 `None`，块很长时只计算到屏幕边缘。
pub(in crate::view::editor) fn active_guide(
    text: &impl Lines,
    caret_line: usize,
    visible: &Range<usize>,
    tab_width: usize,
    unit: usize,
) -> Option<(usize, Range<usize>)> {
    if !visible.contains(&caret_line) || unit == 0 {
        return None;
    }
    let indent = |line: usize| {
        let content = text.line_prefix(line, MAX_LINE_BYTES);
        let slice = content.slice();
        (!text::is_blank(slice)).then(|| text::indent_cells(slice, tab_width))
    };
    // 空行按其下方第一个非空行计算缩进，与参考线在空行上连续绘制的规则一致。
    let own = (caret_line..visible.end).find_map(indent)?;
    let next = (caret_line + 1..visible.end).find_map(indent);
    let (level, first) = match next {
        Some(next) if next > own && indent(caret_line).is_some() => {
            (own / unit * unit, caret_line + 1)
        }
        _ if own == 0 => return None,
        _ => ((own - 1) / unit * unit, caret_line),
    };
    let inside = |line: usize| indent(line).is_none_or(|i| i > level);
    let start = (visible.start..first)
        .rev()
        .take_while(|&l| inside(l))
        .last()
        .unwrap_or(first);
    let end = (first..visible.end).take_while(|&l| inside(l)).last()? + 1;
    // 块尾的空行不属于该块：参考线只绘制到最后一个非空行。
    let end = (start..end).rev().find(|&l| indent(l).is_some())? + 1;
    Some((level, start..end))
}

impl Screen<'_> {
    /// 绘制缩进参考线和括号对引导线。
    ///
    /// 同一列上两者都要画时只画括号对引导线。空行的缩进参考线沿用上一行的缩进 `guide_indent`。
    pub(super) fn draw_guides(
        &self,
        frame: &mut Frame<'_>,
        row: &Row<'_>,
        guide_indent: &mut usize,
        (vertical, horizontal): (&mut Vec<VerticalGuide>, &mut Vec<HorizontalGuide>),
    ) {
        let breaks = &row.breaks;
        if !text::is_blank(row.head) {
            *guide_indent = text::indent_cells(row.head, self.tab_width);
        }
        vertical.clear();
        horizontal.clear();
        self.bracket_guides(row, vertical, horizontal);

        let indent_mode = self.app.indent_guides();
        if indent_mode != BracketGuides::Off {
            for level in (0..*guide_indent).step_by(self.indent_unit.max(1)) {
                if vertical.iter().any(|guide| guide.cells as usize == level) {
                    continue;
                }
                let active = self
                    .active_guide
                    .as_ref()
                    .is_some_and(|(at, lines)| *at == level && lines.contains(&row.line));
                if indent_mode == BracketGuides::Active && !active {
                    continue;
                }
                let x = (self.origin_x + level as f32 * self.cell).round();
                // 折成多段且后续各段与第一段缩进相同时，参考线绘制到最后一段；后续各段不缩进时
                // 只绘制在整行的第一段上。
                let spanned = match (level < breaks.indent / text::SUB, row.first_part) {
                    (true, _) => breaks.rows(),
                    (false, 0) => 1,
                    (false, _) => 0,
                };
                let height = self.lh * spanned as f32;
                let guide = Rect::new(x, row.y, 1.0, height);
                let p = &*self.app.palette;
                let color = if active {
                    p.indent_guide_active
                } else {
                    p.indent_guide
                };
                frame.rect_clipped(guide, 0.0, color, self.text_rect);
            }
        }

        // 括号对竖线穿过本行显示的各段，软换行的后续各段也延续竖线。
        for guide in vertical.iter() {
            let x = self.guide_x(guide.cells);
            for part in row.parts.clone() {
                let y = row.y + part as f32 * self.lh;
                let line = Rect::new(x, y, 1.0, self.lh);
                frame.rect_clipped(line, 0.0, guide.color, self.text_rect);
            }
        }
        for guide in horizontal.iter() {
            let rect = Rect::new(guide.x0, guide.y, (guide.x1 - guide.x0).max(1.0), 1.0);
            frame.rect_clipped(rect, 0.0, guide.color, self.text_rect);
        }
    }

    /// 收集本行的括号对引导线。
    ///
    /// 竖线按逻辑行定位，覆盖本行显示的各段；横线只在括号所在的那一段上，把竖线与括号连
    /// 起来。缩进（而非开括号）决定竖线所在的列，见 [`winc_syntax::Brackets::guide`]。
    fn bracket_guides(
        &self,
        row: &Row<'_>,
        vertical: &mut Vec<VerticalGuide>,
        horizontal: &mut Vec<HorizontalGuide>,
    ) {
        let vertical_mode = self.app.bracket_pair_guides();
        if vertical_mode == BracketGuides::Off {
            return;
        }
        let Some(brackets) = self.doc.brackets() else {
            return;
        };
        let horizontal_mode = self.app.bracket_pair_guides_horizontal();
        let include_inactive = vertical_mode == BracketGuides::All;
        // 光标所在的括号对总是显示；其余括号对只在「全部显示」时绘制。
        // `highlightActiveBracketPair` 只决定激活对的颜色：关掉后仍显示激活对，只是改用普通色。
        let shown = |is_active: bool| is_active || include_inactive;
        // 激活括号对的横线在「只显示激活对」时也画，其余括号对的横线只在「全部显示」时画。
        let horizontal_shown = |is_active: bool| {
            if is_active {
                horizontal_mode != BracketGuides::Off
            } else {
                horizontal_mode == BracketGuides::All
            }
        };
        let color = |level: u32, is_active: bool| self.bracket_guide_color(level, is_active);

        // 本行开始的括号对：单行括号对从开括号之后连到闭括号；多行括号对在开括号下方补横线。
        for open in brackets.opening_on(row.line) {
            let Some(guide) = brackets.guide(open) else {
                continue;
            };
            let is_active = self.active_pairs.contains(&open);
            if !shown(is_active) || !horizontal_shown(is_active) {
                continue;
            }
            if guide.single_line {
                // 只在开、闭括号落在同一段时画：软换行把它们分到两段时无从连接。
                let Some((open_part, x0)) = self.bracket_at(row, guide.open.col + 1) else {
                    continue;
                };
                let Some((close_part, x1)) = self.bracket_at(row, guide.close.col) else {
                    continue;
                };
                if open_part != close_part {
                    continue;
                }
                let y = row.y + open_part as f32 * self.lh + self.lh - 1.0;
                horizontal.push(HorizontalGuide {
                    x0: x0.min(x1),
                    x1: x0.max(x1),
                    y,
                    color: color(guide.level, is_active),
                });
                continue;
            }
            if guide.open_aligned() {
                continue;
            }
            let Some((part, x)) = self.bracket_at(row, guide.open.col) else {
                continue;
            };
            let guide_x = self.guide_x(guide.cells);
            let y = row.y + part as f32 * self.lh + self.lh - 1.0;
            horizontal.push(HorizontalGuide {
                x0: guide_x.min(x),
                x1: guide_x.max(x),
                y,
                color: color(guide.level, is_active),
            });
        }

        // 行首已打开的括号对：竖线、闭括号所在的横线。按从最内层到最外层的顺序处理，同一列
        // 上只画最内层的那条，除非它是激活括号对。
        let mut last = u32::MAX;
        for open in brackets.enclosing(row.line) {
            let Some(guide) = brackets.guide(open) else {
                continue;
            };
            let is_active = self.active_pairs.contains(&open);
            let color = color(guide.level, is_active);
            if guide.close.line == row.line
                && shown(is_active)
                && horizontal_shown(is_active)
                && !guide.close_aligned()
                && let Some((part, x, bottom)) = self.close_position(brackets, row, &guide)
            {
                let guide_x = self.guide_x(guide.cells);
                let y = row.y + part as f32 * self.lh;
                let y = if bottom { y + self.lh - 1.0 } else { y };
                horizontal.push(HorizontalGuide {
                    x0: guide_x.min(x),
                    x1: guide_x.max(x),
                    y,
                    color,
                });
                // 横线在行的下边时，竖线要向下延伸到这一行，才能接上横线。
                if bottom {
                    vertical.push(VerticalGuide {
                        cells: guide.cells,
                        color,
                    });
                }
            }
            if !guide.single_line && guide.open.line < row.line && row.line < guide.close.line {
                if guide.cells >= last && !is_active {
                    continue;
                }
                last = guide.cells;
                if shown(is_active) {
                    vertical.push(VerticalGuide {
                        cells: guide.cells,
                        color,
                    });
                }
            }
        }
    }

    /// 返回括号在行内的段号和横坐标；括号不在绘制范围内时为 `None`。
    fn bracket_at(&self, row: &Row<'_>, col: usize) -> Option<(usize, f32)> {
        let pos = row.origin + col;
        if pos < row.line_start || pos >= row.line_end {
            return None;
        }
        let (part, x) = self.place(row, pos);
        row.parts.contains(&part).then_some((part, x))
    }

    /// 返回闭括号的段号、横坐标，以及横线是否画在行的下边。
    ///
    /// 闭括号前面还有其他非空白字符时，横线画在行的下边，并补一段竖线；闭括号是行首第一个
    /// 非空白字符时画在行的上边，与上方的竖线相连。
    fn close_position(
        &self,
        brackets: &winc_syntax::Brackets,
        row: &Row<'_>,
        guide: &winc_syntax::Guide,
    ) -> Option<(usize, f32, bool)> {
        let (part, x) = self.bracket_at(row, guide.close.col)?;
        let bottom = brackets
            .indent(row.line)
            .is_some_and(|indent| guide.close_cells > indent);
        Some((part, x, bottom))
    }

    /// 返回括号对引导线的颜色：按嵌套层级复用彩虹括号的 6 色循环。
    ///
    /// 引导线与彩虹括号共用主题已有的语法色，不单独定义颜色。不透明度取自调参：普通色低于文字、
    /// 高于缩进参考线（`indent_guide`），激活色接近文字。
    fn bracket_guide_color(&self, level: u32, active: bool) -> Color {
        let p = &*self.app.palette;
        let base = bracket_level_color(p, level);
        if active && self.app.highlight_active_bracket_pair() {
            base.alpha(0.9)
        } else {
            base.alpha(if p.dark { 0.4 } else { 0.45 })
        }
    }

    /// 返回显示列 `cells` 处的横坐标。
    ///
    /// 长行只显示可见的列时以行内窗口的起点计算，避免由数千万像素之外的行首算起的精度损失。
    fn guide_x(&self, cells: u32) -> f32 {
        (self.origin_x + cells as f32 * self.cell).round()
    }
}
