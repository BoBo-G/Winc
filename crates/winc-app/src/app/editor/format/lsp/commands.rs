//! 手动保存时执行用户授权的代码操作命令。直接编辑先应用并同步，再执行同一服务器的命令。
//! 命令发来的每次 workspace/applyEdit 都沿用保存任务的文档、版本和时限。

use super::*;

impl App {
    /// 只取用户配置中的授权，不从项目、插件声明或服务器返回的操作类别推断权限。
    fn save_command_allowed(&self, key: &ServerKey, running: &Running, name: &str) -> bool {
        running.save
            && self.format.manual_save(running.id)
            && !name.is_empty()
            && self
                .config
                .lsp_servers
                .get(&winc_config::plugin::server_name(&key.program))
                .is_some_and(|server| server.commands_on_save.iter().any(|cmd| cmd == name))
            && self.lsp_server_caps(key).is_some_and(|caps| {
                caps.sync.change != SyncKind::None
                    && caps.interactive.commands.iter().any(|cmd| cmd == name)
            })
    }

    /// 选取和改问其他服务器共用判断。优先精确类别，其次取首个可用的子类别。
    pub(in crate::app) fn save_action_index(
        &self,
        key: &ServerKey,
        token: u64,
        actions: &[CodeAction],
        kind: &str,
    ) -> Option<usize> {
        let running = &self.format.running[self.lsp_task_index(token)?];
        let can_resolve = self.lsp_server_caps(key)?.interactive.resolve_action;
        let mut first = None;
        for (index, action) in actions.iter().enumerate() {
            if !action.can_apply_within(kind, can_resolve, |name| {
                self.save_command_allowed(key, running, name)
            }) {
                continue;
            }
            if action.kind.as_deref() == Some(kind) {
                return Some(index);
            }
            first.get_or_insert(index);
        }
        first
    }

    pub(super) fn apply_lsp_source(
        &mut self,
        at: usize,
        key: &ServerKey,
        encoding: PositionEncoding,
        kind: &str,
        action: CodeAction,
    ) {
        let running = &self.format.running[at];
        let (RunningSource::Rope(sent), Some(call)) = (&running.source, &running.lsp) else {
            return;
        };
        let (id, token) = (running.id, call.token);
        let Some(command) = action.command.filter(|command| {
            let allowed = self.save_command_allowed(key, running, &command.name);
            if running.save && !allowed {
                self.lsp_append_log(key, format!(
                    "codeActionsOnSave: skipped '{}' for '{kind}' (requires manual save, document sync, server declaration and user permission in lsp.servers.{}.commandsOnSave)",
                    command.name, winc_config::plugin::server_name(&key.program)
                ));
            }
            allowed
        }) else {
            let outcome = self.extract_fix_changes(id, key, encoding, sent, action.edit)
                .map(|changes| FormatOutput::Rope(formatted_from_changes(changes, key.name())))
                .ok_or_else(|| lsp_task_failed(Task::Fix));
            self.formatting_done(id, outcome);
            return;
        };
        // 编辑和命令是一个操作。共享服务器忙时连同直接编辑一起跳过。
        let available = self.lsp_hub().borrow().accepts_command(key, true);
        if available
            && self.commit_save_edit(at, key, encoding, action.edit)
            && self.request_lsp_format_task_to(
                id,
                key.clone(),
                token,
                LspTaskStep::ExecuteSource,
                move |_, _| {
                    Some(Request::Interactive(InteractiveRequest::Execute(
                        command.clone(),
                    )))
                },
            )
        {
            return;
        }
        self.lsp_append_log(key, format!(
            "codeActionsOnSave: skipped command for '{kind}' (stale or invalid edit, timeout, or busy server)"
        ));
        self.formatting_done(id, Err(lsp_task_failed(Task::Fix)));
    }

    /// 仅在命令执行期间由对应服务器的收件箱调用。不得走允许打开其他文件的工作区编辑流程。
    pub(in crate::app) fn apply_save_command_edit(
        &mut self,
        key: &ServerKey,
        token: u64,
        edit: WorkspaceEdit,
    ) -> Result<(), String> {
        if let Some(at) = self.lsp_task_index(token)
            && let Some(caps) = self.lsp_server_caps(key)
            && self.commit_save_edit(at, key, caps.encoding, Some(edit))
        {
            return Ok(());
        }
        self.lsp_append_log(
            key,
            "codeActionsOnSave: rejected stale, invalid or out-of-scope workspace/applyEdit".into(),
        );
        Err(t!("lsp-edit-failed").to_owned())
    }

    /// 先校验整组修改。文档改变后即使用户已撤销到相同内容，也不能继续使用先前的命令。
    fn commit_save_edit(
        &mut self,
        at: usize,
        key: &ServerKey,
        encoding: PositionEncoding,
        edit: Option<WorkspaceEdit>,
    ) -> bool {
        let running = &self.format.running[at];
        let id = running.id;
        let (RunningSource::Rope(sent), Some(call)) = (&running.source, &running.lsp) else {
            return false;
        };
        if self.editor.all_locked()
            || self.discarding_document(id)
            || running.started.elapsed() >= call.timeout
            || !self.editor.document(id).is_some_and(|doc| {
                doc.revision == call.revision
                    && !doc.in_provisional()
                    && doc.readonly_reason().is_none()
                    && doc.text().rope() == Some(sent)
            })
        {
            return false;
        }
        let Some(edit) = edit else { return true };
        let sent = sent.clone();
        let Some(changes) = self.extract_fix_changes(id, key, encoding, &sent, Some(edit)) else {
            return false;
        };
        let formatted = formatted_from_changes(changes, key.name());
        if !self.apply_formatted(id, &sent, formatted.changes) {
            return false;
        }
        let Some(doc) = self.editor.document(id) else {
            return false;
        };
        let Some(rope) = doc.text().rope() else {
            return false;
        };
        let running = &mut self.format.running[at];
        let Some(call) = &mut running.lsp else {
            return false;
        };
        call.revision = doc.revision;
        call.applied_lines += formatted.lines;
        running.source = RunningSource::Rope(rope.clone());
        true
    }
}
