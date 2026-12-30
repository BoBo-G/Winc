//! 查找条中可以换行的查找、替换输入框：输入框随文字的行数增高，以及换行和上下移动的按键。

use winit::keyboard::{Key, NamedKey};

use super::*;

use crate::app::editor::find::FindBar;
use winc_layout::{PANEL_FIELD, SEARCH_PAD};
use winc_theme::SIDEBAR_GAP;

/// 查找、替换输入框最多显示的行数（取自调参），更多的行在框内滚动。
const FIELD_MAX_LINES: usize = 5;
/// 输入框每多一行增加的高度（逻辑像素），与折行的行高相同。
const FIELD_LINE: f32 = 20.0;

fn field_height(lines: usize) -> f32 {
    PANEL_FIELD + (lines.clamp(1, FIELD_MAX_LINES) - 1) as f32 * FIELD_LINE
}

impl FindBar {
    /// 第一行包含外边距，第二行按展开比例计入行间距与替换框。
    pub(crate) fn row_heights(&self) -> (f32, f32) {
        if !self.open {
            return (0.0, 0.0);
        }
        let find = field_height(self.field_lines.0) + 2.0 * SEARCH_PAD;
        let replace = (SIDEBAR_GAP + self.replace_height()) * self.replace_share();
        (find, replace)
    }

    pub(crate) fn replace_height(&self) -> f32 {
        field_height(self.field_lines.1)
    }

    pub(crate) fn replace_share(&self) -> f32 {
        self.replace_fx.share(self.replace_open)
    }
}

impl App {
    /// 记下查找、替换输入框折成的行数（绘制时得到）。高度因此改变时，本帧的查找条随之改变，
    /// 之后的布局按新的高度计算。
    pub(crate) fn set_find_field_lines(&mut self, lines: (usize, usize)) {
        if lines == self.bars.find.field_lines {
            return;
        }
        self.bars.find.field_lines = lines;
        if self.layout.search.h <= 0.0 {
            return;
        }
        let (find, replace) = self.bars.find.row_heights();
        self.layout.search.h =
            find + replace + winc_layout::SearchParts::toolbar_height(self.layout.search.w);
        self.layout.search_find_h = find;
        self.place_find_gap(self.bars.find.top_gap);
        self.request_redraw();
    }

    /// 处理查找、替换输入框中与换行有关的按键，返回是否已处理。
    ///
    /// `⌃↩`（各系统相同）插入换行：`↩`、`⇧↩` 仍是查找下一个、上一个（替换输入框中是替换）。
    /// `↑` `↓`（或 `⌥↑` `⌥↓`）翻阅历史，翻过最新一条时清空。文字有多行时不带修饰键的 `↑` `↓`
    /// 先在行间移动，到了第一行、最后一行的一端再翻阅历史。
    pub(in crate::app) fn find_field_key(&mut self, key: &Key) -> bool {
        let m = self.pointer.modifiers;
        let plain = !m.shift_key() && !m.alt_key() && !m.super_key();
        match key {
            Key::Named(NamedKey::Enter) if plain && m.control_key() => {
                self.edit_field(|field| field.insert("\n"));
            }
            Key::Named(key @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if !m.shift_key() => {
                let down = *key == NamedKey::ArrowDown;
                let rows = plain && !m.control_key();
                self.edit_field(|field| {
                    // 单行的文字没有显示行的几何，`move_vertical` 不移动。
                    !(rows && field.move_vertical(down, false)) && field.recall(!down)
                });
            }
            _ => return false,
        }
        true
    }
}
