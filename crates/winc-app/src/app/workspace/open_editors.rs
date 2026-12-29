//! 「已打开的编辑器」面板：同步显示当前打开的所有标签页，支持切换、关闭及右键菜单，
//! 放在侧栏文件视图底部、大纲上方，或停靠到下方/右侧辅助栏（`editor.openEditors` / `editor.openEditorsPosition`）。

use winc_config::OutlinePosition;

use super::aux_tabs::AuxTab;
use super::outline::{OUTLINE_GAP, OUTLINE_HEADER, OUTLINE_HEIGHT, OUTLINE_MIN};
use super::*;
use crate::app::animation::{Clock, TREE_ANIMATION};

/// 列表底端与下方分隔线之间的留白（逻辑像素）。
const BOTTOM_PAD: f32 = OUTLINE_GAP;

/// 「已打开的编辑器」面板的界面状态。
#[derive(Default)]
pub(crate) struct OpenEditorsState {
    /// 旧会话里记下的侧栏显示状态（配置中未显式写 `editor.openEditors` 时作兼容回退）。
    pub visible: bool,
    /// 面板是否折叠（仅显示标题行，仅侧栏模式生效）。
    pub collapsed: bool,
    /// 用户拖动调整过的最大列表高度（逻辑像素）；`None` 时按实际文件行数撑高，上限为 [`OUTLINE_HEIGHT`]。
    pub height: Option<f32>,
    /// 展开、收起的过渡：起点的列表区高度（含底边距）与时钟；不在过渡中时为 `None`。
    pub motion: Option<(f32, Clock)>,
    /// 停靠在辅助栏时，当前是否选中显示「已打开的编辑器」标签。
    pub in_panel: bool,
    /// 列表的纵向滚动偏移（逻辑像素）。
    pub scroll: f32,
}

/// 「已打开的编辑器」面板上的可点击目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenEditorTarget {
    /// 面板标题行（点击折叠/展开，拖动可移入辅助栏）。
    Header,
    /// 列表中的某一行（点击切换对应标签页）。
    Row(DocumentId),
    /// 行右侧的关闭按钮。
    Close(DocumentId),
}

impl App {
    /// 是否启用「已打开的编辑器」面板：配置优先，未写配置时沿用会话记录（默认关闭）。
    pub(crate) fn open_editors_enabled(&self) -> bool {
        self.config
            .open_editors
            .unwrap_or(self.panels.open_editors.visible)
    }

    /// 「已打开的编辑器」是否停靠在辅助栏（`editor.openEditorsPosition` 为 `bottom` 或 `right`）。
    pub(crate) fn open_editors_docked(&self) -> bool {
        self.open_editors_enabled()
            && (self.config.open_editors_position).is_some_and(|p| p != OutlinePosition::Sidebar)
    }

    /// 「已打开的编辑器」列表是否正在显示：在侧栏时侧栏可见且列表高度大于 0；
    /// 在辅助栏时它的标签显示着。
    pub(crate) fn open_editors_shown(&self) -> bool {
        let list = self.open_editors_list();
        if self.open_editors_docked() {
            return list.w > 0.0 && list.h > 0.0;
        }
        self.layout.sidebar.right() > 0.0 && list.h > 0.0
    }

    /// 侧栏中「已打开的编辑器」至少需要保留的高度（含标题行；展开且有标签时至少保留最小列表高度）。
    pub(in crate::app) fn open_editors_min_height(&self) -> f32 {
        if !self.open_editors_enabled() || self.open_editors_docked() {
            return 0.0;
        }
        let content = self.editor.tabs().len() as f32 * winc_theme::TREE_ROW;
        if self.panels.open_editors.collapsed || content <= 0.0 {
            OUTLINE_HEADER
        } else {
            OUTLINE_HEADER + content.min(OUTLINE_MIN) + BOTTOM_PAD
        }
    }

    /// 在文件树底部、大纲上方排出「已打开的编辑器」区域（标题行 + 列表），文件树让出这一段。
    /// 停靠在辅助栏时由 [`Self::place_docked_open_editors`] 排出。
    ///
    /// 默认按实际打开的文件行数逐行增高，上限与大纲默认高度（[`OUTLINE_HEIGHT`]）相同；
    /// 用户拖动标题行上沿分隔线后改用记住的高度上限，并为上方文件树保留最小空间。
    pub(in crate::app) fn place_open_editors(&mut self) {
        if self.open_editors_docked() {
            return;
        }
        let enabled = self.open_editors_enabled();
        let l = &mut self.layout;
        l.open_editors = Rect::default();
        if self.panels.sidebar.view != SidebarView::Files
            || l.tree.w <= 0.0
            || l.tree.h <= 0.0
            || !enabled
        {
            return;
        }
        let header = OUTLINE_HEADER.min(l.tree.h);
        let room = (l.tree.h - header - BOTTOM_PAD - OUTLINE_MIN).max(0.0);
        let count = self.editor.tabs().len();
        let content = count as f32 * winc_theme::TREE_ROW;
        let cap = self
            .panels
            .open_editors
            .height
            .unwrap_or(OUTLINE_HEIGHT)
            .clamp(OUTLINE_MIN.min(room), room);
        let target = if self.panels.open_editors.collapsed || count == 0 {
            0.0
        } else {
            content.min(cap) + BOTTOM_PAD
        };
        let body = self
            .panels
            .open_editors
            .motion
            .map_or(target, |(from, clock)| clock.between(from, target));
        let total = (header + body.max(0.0)).min(l.tree.h);
        l.open_editors = Rect::new(l.tree.x, l.tree.bottom() - total, l.tree.w, total);
        l.tree.h -= total;
        self.panels.open_editors.scroll = self
            .panels
            .open_editors
            .scroll
            .clamp(0.0, self.open_editors_max_scroll());
    }

    /// 拖动调整「已打开的编辑器」高度的一条：标题行的上沿（上下各 3 逻辑像素），与大纲一致；
    /// 收起、不显示、停靠在辅助栏或打开的文件数不超过最小高度时为空。
    pub(crate) fn open_editors_divider(&self) -> Rect {
        let r = self.layout.open_editors;
        let content = self.editor.tabs().len() as f32 * winc_theme::TREE_ROW;
        if self.panels.open_editors.collapsed
            || self.open_editors_docked()
            || r.h <= OUTLINE_HEADER
            || r.w <= 0.0
            || content <= OUTLINE_MIN
        {
            return Rect::default();
        }
        Rect::new(r.x, r.y - 3.0, r.w, 6.0)
    }

    /// 开始拖动 [`Self::open_editors_divider`]：返回鼠标纵坐标与列表当前高度。
    pub(in crate::app) fn open_editors_drag_start(&self, y: f32) -> (f32, f32) {
        (y, self.open_editors_list().h)
    }

    /// 拖动 [`Self::open_editors_divider`]：向上拖动增大高度（与大纲一致）；
    /// 到达实际可用上限时立即贴边无死区，且文件数少于默认上限时向上拉满自动恢复默认自动撑高。
    pub(in crate::app) fn drag_open_editors_divider(&mut self, start: f32, size: f32, y: f32) {
        let content = self.editor.tabs().len() as f32 * winc_theme::TREE_ROW;
        let total_avail = self.layout.tree.h + self.layout.open_editors.h;
        let room = (total_avail - OUTLINE_HEADER - BOTTOM_PAD - OUTLINE_MIN).max(0.0);
        let max_h = content.min(room);
        let min_h = OUTLINE_MIN.min(max_h);
        let wanted = (size - (y - start)).clamp(min_h, max_h);
        self.panels.open_editors.height = if wanted >= content && content < OUTLINE_HEIGHT {
            None
        } else {
            Some(wanted)
        };
        self.panels.open_editors.motion = None;
        self.relayout();
        self.request_redraw();
    }

    /// 双击分隔线恢复默认高度上限（随打开文件数自动增高至 [`OUTLINE_HEIGHT`]）。
    pub(in crate::app) fn reset_open_editors_height(&mut self) {
        self.panels.open_editors.height = None;
        self.panels.open_editors.motion = None;
        self.update_state(|state| state.panel_sizes.open_editors = 0.0);
        self.relayout();
        self.request_redraw();
    }

    /// 停靠在辅助栏时，把「已打开的编辑器」排满所在面板标签栏以下的部分；在终端面板排好之后调用。
    pub(in crate::app) fn place_docked_open_editors(&mut self) {
        if !self.open_editors_docked() {
            return;
        }
        self.layout.open_editors = Rect::default();
        if !self.open_editors_tab_shown() {
            return;
        }
        let dock = self.aux_tab_dock(AuxTab::OpenEditors);
        let card = self.terminal_dock_card(dock);
        let top = card.y + crate::app::terminal::header_height(card);
        self.layout.open_editors = Rect::new(card.x, top, card.w, (card.bottom() - top).max(0.0));
        self.panels.open_editors.scroll = self
            .panels
            .open_editors
            .scroll
            .clamp(0.0, self.open_editors_max_scroll());
    }

    /// 「已打开的编辑器」面板的标题行区域；停靠在辅助栏时没有标题行（标签即标题），高度为 0。
    pub(crate) fn open_editors_header(&self) -> Rect {
        let r = self.layout.open_editors;
        let h = if self.open_editors_docked() {
            0.0
        } else {
            OUTLINE_HEADER
        };
        Rect::new(r.x, r.y, r.w, h.min(r.h))
    }

    /// 「已打开的编辑器」面板的列表区域。
    pub(crate) fn open_editors_list(&self) -> Rect {
        let r = self.layout.open_editors;
        let h = self.open_editors_header().h;
        let pad = if self.open_editors_docked() {
            0.0
        } else {
            BOTTOM_PAD
        };
        Rect::new(r.x, r.y + h, r.w, (r.h - h - pad).max(0.0))
    }

    /// 「已打开的编辑器」列表的最大滚动量（逻辑像素）。
    pub(in crate::app) fn open_editors_max_scroll(&self) -> f32 {
        let content = self.editor.tabs().len() as f32 * winc_theme::TREE_ROW;
        (content - self.open_editors_list().h).max(0.0)
    }

    /// 切换「已打开的编辑器」面板的显示状态，写回配置并同步辅助栏。
    pub(in crate::app) fn toggle_open_editors_visible(&mut self) {
        let next = !self.open_editors_enabled();
        self.settings_set_switch(winc_layout::Setting::OpenEditors, next);
    }

    /// 展开或收起文件树下方的「已打开」面板，带过渡动画。
    pub(in crate::app) fn toggle_open_editors_collapsed(&mut self) {
        if self.open_editors_docked() {
            return;
        }
        let from = (self.layout.open_editors.h - self.open_editors_header().h).max(0.0);
        self.panels.open_editors.collapsed = !self.panels.open_editors.collapsed;
        self.panels.open_editors.motion = self.clock(TREE_ANIMATION).map(|clock| (from, clock));
        self.relayout();
        self.request_redraw();
    }

    /// 切换「已打开」的显示与隐藏（IDEA：`⌘8` / `Alt+8`；VS Code：`⌘K E` / `Ctrl+K E`）。
    /// 未启用时自动开启并展示；停靠在辅助栏时切换面板开合；在侧栏时展开或收起抽屉。
    pub(in crate::app) fn show_open_editors(&mut self) {
        if !self.open_editors_enabled() {
            self.settings_set_switch(winc_layout::Setting::OpenEditors, true);
            if !self.open_editors_docked() {
                self.set_sidebar_view(SidebarView::Files);
                if !self.panels.sidebar.visible {
                    self.set_sidebar(true);
                }
            }
            self.request_redraw();
            return;
        }
        if self.open_editors_docked() {
            if self.open_editors_tab_shown() {
                let dock = self.aux_tab_dock(AuxTab::OpenEditors);
                self.set_dock_open(dock, false);
                self.relayout();
                self.request_redraw();
            } else {
                self.show_open_editors_tab();
            }
            return;
        }
        if self.panels.sidebar.visible
            && self.panels.sidebar.view == SidebarView::Files
            && !self.panels.open_editors.collapsed
        {
            self.toggle_open_editors_collapsed();
            return;
        }
        self.set_sidebar_view(SidebarView::Files);
        if !self.panels.sidebar.visible {
            self.set_sidebar(true);
        }
        if self.panels.open_editors.collapsed {
            self.toggle_open_editors_collapsed();
        }
        self.request_redraw();
    }

    /// 响应「已打开的编辑器」面板上的点击。
    pub(in crate::app) fn press_open_editors(&mut self, target: OpenEditorTarget) {
        match target {
            OpenEditorTarget::Header => self.toggle_open_editors_collapsed(),
            OpenEditorTarget::Row(id) => {
                if let Some(index) = self.tab_index(id) {
                    self.activate_tab(index);
                    self.set_focus(Focus::Editor);
                }
            }
            OpenEditorTarget::Close(id) => {
                if let Some(index) = self.tab_index(id) {
                    self.close_tab(index);
                }
            }
        }
    }
}
