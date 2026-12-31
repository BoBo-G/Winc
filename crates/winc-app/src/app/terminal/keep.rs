//! 关闭工作区后仍然运行的终端：由原来的辅助进程继续持有，重新打开目录时按现场中记下的地址接回。
//!
//! 只用于本机的 shell 终端，并且窗口的现场会保存、终端会随现场恢复，否则之后无法接回。

use super::*;
use crate::app::NoticeKind;

impl TermTab {
    /// 关闭工作区后保持运行时，它的地址的文件名（见 `App::terminal_endpoints_dir`）。
    pub(super) fn kept(&self) -> Option<&str> {
        (self.endpoint.as_deref()).filter(|_| self.keep && self.ended.is_none())
    }
}

impl App {
    /// 存放保持运行的终端的地址的目录，与保存的输出相同，现场不保存或不恢复终端时为 `None`。
    pub(super) fn terminal_endpoints_dir(&self) -> Option<PathBuf> {
        self.session_key()?;
        (self.config.terminal_restore_session != Some(false))
            .then(|| winc_config::terminal_outputs_dir(self.store.state_path.as_deref()?))?
    }

    /// 终端 `id` 当前是否设为关闭工作区后保持运行，不能设置时为 `None`。
    pub(in crate::app) fn terminal_keeps_running(&self, id: u16) -> Option<bool> {
        let tab = (self.terminal.all_tabs().flat_map(TermTab::panes)).find(|tab| tab.id == id)?;
        let shell = tab.run.is_none() && tab.remote_target.is_none();
        let running = tab.ended.is_none() && !self.terminal.crashed;
        (shell && running && self.terminal_endpoints_dir().is_some()).then_some(tab.keep)
    }

    /// 同 [`Self::terminal_keeps_running`]，查询编辑区标签 `document` 中的前台终端。
    pub(in crate::app) fn editor_terminal_keeps_running(
        &self,
        document: winc_editor::DocumentId,
    ) -> Option<bool> {
        let t = &self.terminal;
        let at = (0..t.group_count()).find(|&at| t.editor_at(at) == Some(document))?;
        self.terminal_keeps_running(t.group_tabs(at).first()?.id)
    }

    /// 设置正在用的一栏中的终端 `id` 关闭工作区后是否保持运行，结果由 [`Self::terminal_kept`]
    /// 处理。
    pub(in crate::app) fn keep_terminal(&mut self, id: u16, on: bool) {
        let Some(dir) = self.terminal_endpoints_dir() else {
            return;
        };
        let t = &mut self.terminal;
        let (Some(client), Some(tab)) = (&t.client, TerminalPanel::find_tab(&mut t.tabs, id))
        else {
            return;
        };
        // 同一个终端始终使用同一个地址：辅助进程在终端关闭前一直占用它。
        let name = tab.endpoint.get_or_insert_with(output::new_name);
        let endpoint = on.then(|| os_bytes(dir.join(name).as_os_str()));
        tab.keep = on;
        client.send(&ToHelper::Keep { tab: id, endpoint });
    }

    /// 辅助进程确认了终端 `id` 是否保持运行：记入现场，没能保持运行时提示。
    pub(super) fn terminal_kept(&mut self, id: u16, on: bool) {
        let Some(tab) = self.terminal.by_id(id) else {
            return;
        };
        let failed = std::mem::replace(&mut tab.keep, on) && !on;
        if failed {
            self.notify(NoticeKind::Error, t!("terminal-keep-failed"));
        }
        self.record_session(false);
    }

    /// 各个终端不再保持运行，随窗口结束。
    pub(super) fn release_kept_terminals(&mut self) {
        let t = &mut self.terminal;
        t.want_kept.clear();
        let kept: Vec<u16> = (t.all_tabs().flat_map(TermTab::panes))
            .filter(|tab| tab.keep)
            .map(|tab| tab.id)
            .collect();
        for id in kept {
            if let Some(tab) = TerminalPanel::find_in_groups(&mut t.tabs, &mut t.groups, id) {
                tab.keep = false;
            }
            if let Some(client) = &t.client {
                let endpoint = None;
                client.send(&ToHelper::Keep { tab: id, endpoint });
            }
        }
    }

    /// 结束各个保持运行的终端，用于关掉终端模块。
    pub(super) fn close_kept_terminals(&self) {
        let t = &self.terminal;
        let kept = (t.all_tabs().flat_map(TermTab::panes)).filter(|tab| tab.kept().is_some());
        for tab in kept {
            if let Some(client) = &t.client {
                client.send(&ToHelper::Close { tab: tab.id });
            }
        }
    }
}
