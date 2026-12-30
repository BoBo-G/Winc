//! 设置子项的展开与收起。按完整行排版，只改变可见区域和后续内容的位置。

use super::*;

/// 展开状态下的分组和当前帧的显示比例。收起时仍需排版即将消失的行。
#[derive(Debug, Clone, Copy)]
pub struct SettingsFold<'a> {
    /// 控制这次展开或收起的设置。
    pub parent: Setting,
    /// Vim 模式关闭时冲突键已清空，收起途中仍需排版原有的冲突键。
    pub vim_keys: &'a [char],
    /// 子项当前占完整高度的比例。
    pub share: f32,
}

impl SettingsLayout {
    /// 主项最后一个已列出的子项，可以在后面的组中。
    pub fn last_child(&self, parent: Setting) -> Option<&SettingRow> {
        self.rows
            .iter()
            .rfind(|row| row.setting.fold_parent() == Some(parent))
    }

    /// 主项所在的组随子项一起增高，后面的分组整体平移。文字和控件保持原大小。
    pub(super) fn fold_rows(&mut self, fold: SettingsFold<'_>) {
        let (Some(main), Some(last)) = (self.row(fold.parent), self.last_child(fold.parent)) else {
            return;
        };
        let top = main.row.bottom();
        let end = last.row.bottom();
        let height = (end - top).max(0.0);
        let hidden = (height * (1.0 - fold.share)).round();
        let area = Rect::new(self.body.x, top, self.body.w, height - hidden);
        self.reveal = Some((area, fold.share));
        self.content_h -= hidden;

        // 子项可能跨组（如 Vim 的快捷键冲突），只在可见区内保留标题、分隔线和底色。
        let place = |r: &mut Rect| {
            if r.y >= end {
                r.y -= hidden;
            } else if r.bottom() > top {
                r.h = r.h.min(area.bottom() - r.y);
            }
            r.h > 0.0
        };
        self.groups.retain_mut(place);
        self.separators.retain_mut(place);
        self.headings.retain_mut(|(line, _)| {
            if line.y >= end {
                line.y -= hidden;
            } else if line.y >= top {
                return line.bottom() <= area.bottom();
            }
            true
        });
        self.rows.retain_mut(|row| {
            if row.row.y >= end {
                row.row.y -= hidden;
                row.control.y -= hidden;
            } else if row.row.y >= top {
                return row.row.y < area.bottom();
            }
            true
        });
    }

    /// 正在收放的行只参与绘制，避免点到即将消失或尚未展开的控件。
    pub fn revealing(&self, y: f32) -> bool {
        self.reveal
            .is_some_and(|(area, _)| y >= area.y && y < area.bottom())
    }
}
