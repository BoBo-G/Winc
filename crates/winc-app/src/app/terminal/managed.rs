//! 插件受管的终端：同一插件的受管终端在标签栏上合占一个标签，其余的收在后台，程序继续运行。
//!
//! 收在后台的终端各占一栏，这一栏不停靠在面板里，也不对应编辑器标签，因此不参与排版和绘制，
//! 辅助进程的消息仍按编号送达。

use winc_editor::DocumentId;

use super::groups::TermGroup;
use super::*;
use crate::app::ScrollArea;

/// 收在后台的栏在 [`TermGroup::editor`] 中的取值，不对应任何打开的文档。
const PARKED: DocumentId = DocumentId(u64::MAX);

impl TermTab {
    /// 管理这个终端的插件，不是受管终端时为 `None`。
    pub(super) fn manager(&self) -> Option<&str> {
        self.run.as_ref()?.managed.as_deref()
    }
}

impl TerminalPanel {
    /// 第 `at` 栏是否是收在后台的受管终端。
    pub(super) fn is_parked(&self, at: usize) -> bool {
        self.editor_at(at) == Some(PARKED)
    }

    /// 把受管终端 `tab` 收在后台。
    pub(super) fn park(&mut self, tab: TermTab) {
        // 没有分栏记录时现有的标签属于隐含的第一栏。
        if self.groups.is_empty() {
            self.groups.push(TermGroup::empty(1.0));
        }
        self.groups.push(TermGroup {
            tabs: vec![tab],
            editor: Some(PARKED),
            ..TermGroup::empty(1.0)
        });
    }

    /// 插件 `plugin` 的受管终端在标签栏上占用的标签：第几栏和其中的第几个。
    fn managed_slot(&self, plugin: &str) -> Option<(usize, usize)> {
        (0..self.group_count())
            .filter(|&at| !self.is_parked(at))
            .find_map(|at| {
                let mut tabs = self.group_tabs(at).iter();
                Some((
                    at,
                    tabs.position(|tab| tab.pane_count() == 1 && tab.manager() == Some(plugin))?,
                ))
            })
    }

    fn group_tabs_mut(&mut self, at: usize) -> &mut Vec<TermTab> {
        match self.groups.get_mut(at) {
            Some(group) if at != self.group_at => &mut group.tabs,
            _ => &mut self.tabs,
        }
    }
}

impl App {
    /// 关闭标签时终端 `id` 是否只是收在后台：停靠在面板里、程序仍在运行的受管终端。
    pub(super) fn terminal_parks_on_close(&self, id: u16) -> bool {
        let t = &self.terminal;
        !self.terminal_in_editor()
            && (t.tabs.iter())
                .any(|tab| tab.id == id && tab.ended.is_none() && tab.manager().is_some())
    }

    /// 把正在用的一栏中的受管终端 `id` 收在后台，程序继续运行。最后一个标签收起时面板也收起。
    pub(super) fn park_terminal(&mut self, id: u16) {
        let Some(index) = self.terminal.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.finish_terminal_rename(true);
        if index == self.terminal.active {
            self.blur_terminal_tab();
        }
        self.animate_terminal_close(index);
        self.exchange_terminal_scrollbars();
        let t = &mut self.terminal;
        let tab = t.tabs.remove(index);
        if t.active > index || t.active >= t.tabs.len() {
            t.active = t.active.saturating_sub(1);
        }
        t.park(tab);
        self.exchange_terminal_scrollbars();
        self.tidy_terminal_groups();
        if self.terminal.tabs.is_empty() && self.focus.in_terminal() {
            self.set_focus(Focus::Editor);
        }
        self.terminal_activated();
        self.relayout();
        self.request_redraw();
    }

    /// 让收在后台的终端 `id` 回到标签栏：换下同一插件正占用标签的终端，没有时加在默认面板的
    /// 末尾。不在后台的终端不变。
    pub(super) fn unpark_terminal(&mut self, id: u16) {
        let Some(from) = (self.terminal.group_of(id)).filter(|&at| self.terminal.is_parked(at))
        else {
            return;
        };
        self.finish_terminal_rename(true);
        self.blur_terminal_tab();
        self.exchange_terminal_scrollbars();
        let t = &mut self.terminal;
        let manager = t.groups[from].tabs[0].manager().unwrap_or_default();
        match t.managed_slot(manager) {
            Some((at, index)) => {
                let mut tab = t.groups[from].tabs.remove(0);
                std::mem::swap(&mut t.group_tabs_mut(at)[index], &mut tab);
                t.groups[from].tabs.push(tab);
            }
            None => {
                let to = self.ensure_terminal_panel_group();
                // 新加的栏可能排在前面，按编号重新查找。
                let from = self.terminal.group_of(id).unwrap_or(from);
                let tab = self.terminal.groups[from].tabs.remove(0);
                self.terminal.place_tab_quietly(to, tab);
            }
        }
        self.exchange_terminal_scrollbars();
        self.tidy_terminal_groups();
        self.terminal_activated();
    }

    /// 插件不再持有终端 `handle`：收在后台的受管终端关掉，标签栏上的成为普通的标签。
    pub(in crate::app) fn release_managed_terminal(&mut self, (id, instance): (u16, u64)) {
        let t = &mut self.terminal;
        let Some(at) = t.group_of(id) else {
            return;
        };
        let parked = t.is_parked(at);
        let Some(tab) = TerminalPanel::find_tab(t.group_tabs_mut(at), id)
            .filter(|tab| tab.instance == instance)
        else {
            return;
        };
        if parked {
            self.confirmed_terminal_close(id, true);
        } else if let Some(run) = &mut tab.run {
            run.managed = None;
        }
    }

    /// 在正在看的标签和窗口之间交换滚动条的显示状态，换标签前后各调用一次。
    fn exchange_terminal_scrollbars(&mut self) {
        if let Some(tab) = self.terminal.tab_mut() {
            (self.scroll.bars).exchange(&mut tab.scrollbars, &[ScrollArea::Terminal]);
        }
    }
}
