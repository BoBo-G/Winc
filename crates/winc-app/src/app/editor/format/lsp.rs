//! 由已关联的语言服务器格式化、全文修复（`source.fixAll`）文档，或在保存时整理导入
//! （`source.organizeImports`）。
//!
//! 格式化和修复仅在未配置外部命令、无代码插件格式化该语言，项目中也没有使用其他工具的迹象时使用，
//! 整理导入只由语言服务器执行。
//! 请求、超时与结果应用接入统一的 [`Running`] 队列，手动调用与保存时自动执行共用同一套状态机。

mod commands;

use std::sync::Arc;

use winc_config::plugin::Server;
use winc_core::Indent;
use winc_lsp::{
    Capabilities, CodeAction, Formatting, InteractiveRequest, InteractiveResponse,
    PositionEncoding, Request, RequestError, Response, SyncKind, WorkspaceEdit,
};

use super::*;
use crate::app::lsp::ServerKey;
use crate::app::lsp::actions::actions_request;
use crate::app::lsp::edits::changes;

/// 全文修复的代码操作类别。
pub(super) const FIX_ALL: &str = "source.fixAll";

/// 返回由语言服务器执行 `task` 时的第一步。
pub(super) fn task_step(task: Task) -> LspTaskStep {
    match task {
        Task::Format => LspTaskStep::Format,
        Task::Fix => LspTaskStep::Source(FIX_ALL.to_owned(), false),
    }
}

/// 语言服务器 `server` 是否就是命令行工具 `tool`，或自己会按该工具的配置处理：`known` 中有同名
/// 或以其名称开头的服务器声明了该工具。
fn runs_tool(known: &[Arc<Server>], server: &str, tool: &str) -> bool {
    let server = server.to_ascii_lowercase();
    let tool = tool.to_ascii_lowercase();
    server.contains(&tool)
        || tool == "swift-format" && server.starts_with("sourcekit-lsp")
        || known.iter().any(|known| {
            server.starts_with(&known.name.to_ascii_lowercase())
                && known
                    .tools
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(&tool))
        })
}

/// 等待语言服务器应答的格式化或全文修复请求。
pub(super) struct LspCall {
    /// 任务在 `FormatState` 与 `Feature::FormatTask` 之间的唯一标识。
    pub(super) token: u64,
    /// 应答的时限：保存时为 [`SAVE_TIMEOUT`]，手动触发为 [`TIMEOUT`]。
    timeout: Duration,
    /// 允许下一次保存命令编辑的文档修订号。只随本任务成功应用的编辑前进。
    revision: u64,
    /// 直接编辑和命令回调已经修改的行数。
    applied_lines: usize,
}

impl App {
    /// 任务标识在文档切换后仍指向原来的请求。
    pub(super) fn lsp_task_index(&self, token: u64) -> Option<usize> {
        (self.format.running.iter()).position(|r| r.lsp.as_ref().is_some_and(|c| c.token == token))
    }

    /// 返回第一个可以对文档 `id` 执行 `step`、且名称符合 `fits` 的已就绪服务器，没有时返回 `None`。
    /// `selection` 为 `true` 时只格式化选中部分。
    pub(super) fn lsp_task_server(
        &self,
        step: &LspTaskStep,
        id: DocumentId,
        selection: bool,
        fits: impl Fn(&str) -> bool,
    ) -> Option<ServerKey> {
        let doc = self.editor.document(id)?;
        if doc.in_provisional() {
            return None;
        }
        let dirty = doc.is_dirty();
        self.lsp_find_in(id, |key, caps| {
            (supports(caps, step, selection, dirty) && fits(&key.name())).then(|| key.clone())
        })
    }

    /// 由语言服务器处理文档 `id` 的格式化或代码操作，返回任务是否已接手。
    /// `sent` 为发出请求时的快照，`sections` 记录要格式化的区段，`only` 限定服务器。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_lsp_task(
        &mut self,
        step: LspTaskStep,
        id: DocumentId,
        sent: Rope,
        save: bool,
        sections: &mut Option<Box<Sections>>,
        only: Option<ServerKey>,
        code_action: Option<String>,
    ) -> bool {
        let selected = sections.as_ref().map(|s| s.current());
        let selection = selected.is_some();
        if save
            && code_action.is_none()
            && let LspTaskStep::Source(kind, _) = &step
        {
            if self.fix_all_disabled_on_save(id) {
                return false;
            }
            // 自动保存已发出同一操作时，手动接管只补齐其余步骤。
            if self.format.save_action_started(id, kind) {
                self.save_step_done(Task::Fix, id, None);
                return true;
            }
        }
        let Some(doc) = self.editor.document(id) else {
            return false;
        };
        let (dirty, revision) = (doc.is_dirty(), doc.revision);
        let step_for_caps = step.clone();
        let supported = move |caps: &Capabilities| supports(caps, &step_for_caps, selection, dirty);

        self.format.next_lsp_token += 1;
        let token = self.format.next_lsp_token;
        let is_format = matches!(step, LspTaskStep::Format);
        let sent_ok = match &step {
            LspTaskStep::Format => {
                let tab_size = self.editor.tab_width;
                self.send_lsp_task(only, id, token, step.clone(), move |doc, caps| {
                    supported(caps).then_some(())?;
                    let rope = doc.text().rope()?;
                    let range = match &selected {
                        Some(chars) => Some(winc_lsp::Range {
                            start: caps.encoding.position(rope, chars.start)?,
                            end: caps.encoding.position(rope, chars.end)?,
                        }),
                        None => None,
                    };
                    let options = Formatting {
                        range,
                        tab_size: doc.indent_size(tab_size),
                        insert_spaces: matches!(doc.indent(), Indent::Spaces(_)),
                    };
                    Some(Request::Interactive(InteractiveRequest::Format(options)))
                })
            }
            LspTaskStep::ResolveSource(_) | LspTaskStep::ExecuteSource => return false,
            LspTaskStep::Source(kind, _) => {
                let kind = kind.clone();
                self.send_lsp_task(only, id, token, step.clone(), move |doc, caps| {
                    supported(caps).then_some(())?;
                    let rope = doc.text().rope()?;
                    actions_request(doc, caps, 0..rope.len_chars(), Some(kind.clone()), save)
                })
            }
        };
        if !sent_ok {
            return false;
        }

        let (started, timeout) = selection::timing(save, sections.as_deref());
        if save && let LspTaskStep::Source(kind, _) = step {
            let actions = self.format.code_actions.entry(id).or_default();
            actions.started.insert(kind);
        }
        self.format.running.push(Running {
            id,
            task: if is_format { Task::Format } else { Task::Fix },
            code_action,
            source: RunningSource::Rope(sent),
            save,
            sections: sections.take(),
            started,
            shown: false,
            cancel: Cancel::default(),
            call: None,
            lsp: Some(LspCall {
                token,
                timeout,
                revision,
                applied_lines: 0,
            }),
        });
        true
    }

    /// 发出任务 `token` 的请求：给出 `only` 时只交给该服务器，否则交给第一个能处理的。
    fn send_lsp_task(
        &mut self,
        only: Option<ServerKey>,
        id: DocumentId,
        token: u64,
        step: LspTaskStep,
        make: impl Fn(&winc_editor::Document, &Capabilities) -> Option<Request> + 'static,
    ) -> bool {
        match only {
            Some(key) => self.request_lsp_format_task_to(id, key, token, step, make),
            None => self.request_lsp_format_task(id, token, step, make),
        }
    }

    /// 后台选择工具之后，尝试由已就绪的语言服务器执行任务 `launch`，返回任务是否已处理。
    ///
    /// 项目中有使用预设工具的迹象（`launch.sign`，如 `.prettierrc`）时，只交给以它为自己工具的
    /// 服务器，没有这样的服务器时返回 `false`。
    pub(super) fn launch_lsp(&mut self, launch: &mut Launch) -> bool {
        let (id, step) = (launch.id, task_step(launch.task));
        let selected = launch.range.is_some();
        // Windows 上程序的文件名带扩展名，如 `eslint.cmd`。
        let sign = launch
            .sign
            .as_deref()
            .map(|tool| Path::new(tool).with_extension(""));
        let sign = sign.as_deref().and_then(Path::to_str);
        let known = self.lsp_choices();
        let server = self.lsp_task_server(&step, id, selected, |server| {
            sign.is_none_or(|tool| runs_tool(&known, server, tool))
        });
        let Some(server) = server else {
            return false;
        };
        // 选择工具期间文档可能已修改，请求针对当前内容。
        let Some(doc) = self.editor.document(id) else {
            return false;
        };
        let Ok(sent) = doc.format_source() else {
            return false;
        };
        // 选中的部分按修改前的内容记录，修改后不再对应。
        if selected && !matches!(&launch.source, LaunchSource::Rope(before) if *before == sent) {
            if launch.save {
                self.save_step_done(launch.task, id, None);
            } else {
                self.flash(t!("format-modified-during", task = launch.task.key()));
            }
            return true;
        }
        let only = sign.is_some().then_some(server);
        self.start_lsp_task(step, id, sent, launch.save, &mut launch.range, only, None)
    }

    /// 处理语言服务器对格式化或全文修复任务 `token` 的应答。
    pub(in crate::app) fn lsp_format_task_answered(
        &mut self,
        key: ServerKey,
        token: u64,
        step: LspTaskStep,
        encoding: PositionEncoding,
        result: Result<Response, RequestError>,
    ) {
        let Some(at) = self.lsp_task_index(token) else {
            return;
        };
        let running = &self.format.running[at];
        let (RunningSource::Rope(sent), Some(call)) = (&running.source, &running.lsp) else {
            return;
        };
        let (id, task, save) = (running.id, running.task, running.save);
        let tool = key.name();
        let timeout_secs = call.timeout.as_secs();
        let applied_lines = call.applied_lines;
        // 命令的编辑已在执行期间应用。收尾时只报告行数，不能重复应用。
        let completed = |lines| {
            Ok(FormatOutput::Rope(Formatted {
                changes: Vec::new(),
                lines,
                tool: tool.clone(),
            }))
        };
        let outcome = match (step, result) {
            (
                LspTaskStep::Format,
                Ok(Response::Interactive(InteractiveResponse::Format(edits))),
            ) => {
                let line_ending = self
                    .editor
                    .document(id)
                    .map_or(LineEnding::Lf, |d| d.line_ending);
                changes(sent, encoding, line_ending, edits)
                    .map(|changes| FormatOutput::Rope(formatted_from_changes(changes, tool)))
                    .ok_or_else(|| lsp_task_failed(Task::Format))
            }
            (
                LspTaskStep::Source(kind, _),
                Ok(Response::Interactive(InteractiveResponse::Actions(mut actions))),
            ) => {
                let Some(index) = self.save_action_index(&key, token, &actions, &kind) else {
                    if save && !actions.is_empty() {
                        self.lsp_append_log(&key, format!(
                            "codeActionsOnSave: skipped '{kind}' (no usable edit or authorized command in lsp.servers.{}.commandsOnSave)",
                            winc_config::plugin::server_name(&key.program)
                        ));
                    }
                    return self.formatting_done(id, completed(0));
                };
                let action = actions.swap_remove(index);
                if !action.needs_resolve() {
                    return self.apply_lsp_source(at, &key, encoding, &kind, action);
                }
                if self.editor.document(id).and_then(|d| d.text().rope()) != Some(sent) {
                    // 文档已变化，不能再解析原操作。由保存流程统一处理并发修改。
                    completed(0)
                } else if self.request_lsp_format_task_to(
                    id,
                    key,
                    token,
                    LspTaskStep::ResolveSource(kind),
                    move |_, caps| {
                        caps.interactive.resolve_action.then(|| {
                            Request::Interactive(InteractiveRequest::ResolveAction(Box::new(
                                action.clone(),
                            )))
                        })
                    },
                ) {
                    return;
                } else {
                    Err(lsp_task_failed(Task::Fix))
                }
            }
            (
                LspTaskStep::ResolveSource(kind),
                Ok(Response::Interactive(InteractiveResponse::ResolvedAction(action))),
            ) => {
                if action.disabled.is_some()
                    || action
                        .kind
                        .as_deref()
                        .is_some_and(|k| !winc_lsp::code_action_kind_within(k, &kind))
                {
                    self.lsp_append_log(&key, format!(
                        "codeActionsOnSave: skipped resolved '{kind}' (disabled or mismatched kind)"
                    ));
                    completed(0)
                } else {
                    return self.apply_lsp_source(at, &key, encoding, &kind, *action);
                }
            }
            (
                LspTaskStep::ExecuteSource,
                Ok(Response::Interactive(InteractiveResponse::Executed)),
            ) => completed(applied_lines),
            (_, Err(RequestError::Closed)) if save => Err(FormatError::Cancelled),
            (_, Err(RequestError::Timeout)) => Err(FormatError::Failed(t!(
                "format-timeout",
                tool = tool.as_str(),
                count = timeout_secs
            ))),
            (_, Err(RequestError::Server(err))) if !err.message.trim().is_empty() => {
                Err(FormatError::Failed(err.message))
            }
            _ => Err(lsp_task_failed(task)),
        };
        self.formatting_done(id, outcome);
    }

    /// 从代码操作的 `WorkspaceEdit` 中提取作用于文档 `id` 原快照 `sent` 的修改。
    /// 涉及文件重命名/删除、其他文件或落后于已同步版本的编辑时拒绝。
    fn extract_fix_changes(
        &self,
        id: DocumentId,
        key: &ServerKey,
        encoding: PositionEncoding,
        sent: &Rope,
        edit: Option<WorkspaceEdit>,
    ) -> Option<Vec<Change>> {
        let Some(edit) = edit else {
            return Some(Vec::new());
        };
        let doc = self.editor.document(id)?;
        // 请求在途期间用户已修改或重载了文档：交回空修改，由 `apply_formatted` 统一按并发修改收尾，
        // 避免误报「无法应用语言服务器的修改」。
        if doc.text().rope() != Some(sent) {
            return Some(Vec::new());
        }
        if edit.resource_operations {
            return None;
        }
        if edit.documents.is_empty() {
            return Some(Vec::new());
        }
        if !edit
            .documents
            .iter()
            .all(|item| self.lsp_edit_targets_doc(key, id, &item.uri, item.version))
        {
            return None;
        }
        let line_ending = doc.line_ending;
        if edit.documents.len() == 1 {
            let only = edit.documents.into_iter().next()?;
            return changes(sent, encoding, line_ending, only.edits);
        }
        let mut scratch = sent.clone();
        for item in edit.documents {
            let step = changes(&scratch, encoding, line_ending, item.edits)?;
            for change in step {
                let end = change.start + change.removed.chars().count();
                scratch.remove(change.start..end);
                if !change.inserted.is_empty() {
                    scratch.insert(change.start, &change.inserted);
                }
            }
        }
        let (old, new) = (sent.to_string(), scratch.to_string());
        Some(if old == new {
            Vec::new()
        } else {
            winc_core::diff::line_changes(&old, &new)
        })
    }

    /// 取消仍在等待语言服务器应答的格式化/修复请求。
    pub(super) fn cancel_lsp_call(&mut self, call: Option<LspCall>) {
        if let Some(call) = call {
            let _ = self.lsp_format_task_cancel(call.token);
        }
    }

    /// 检查等待语言服务器的格式化/修复请求是否超时或已脱离会话，返回下一个时限。
    pub(super) fn lsp_calls_tick(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut finished = Vec::new();
        for running in &self.format.running {
            let Some(call) = &running.lsp else {
                continue;
            };
            let at = running.started + call.timeout;
            if now >= at || !self.lsp_format_task_waiting(call.token) {
                finished.push((
                    running.id,
                    running.task,
                    running.save,
                    call.token,
                    call.timeout,
                ));
            } else {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }

        // 收尾可能启动同一文档的下一步，遍历结束后再更新运行队列。
        for (id, task, save, token, timeout) in finished {
            let error = if let Some(key) = self.lsp_format_task_cancel(token) {
                let count = timeout.as_secs();
                self.lsp_append_log(&key, format!("format: request timed out after {count}s"));
                FormatError::Failed(t!("format-timeout", tool = key.name(), count = count))
            } else if save {
                FormatError::Cancelled
            } else {
                lsp_task_failed(task)
            };
            self.formatting_done(id, Err(error));
        }
        next
    }
}

/// 返回语言服务器执行 `task` 失败时的统一错误。
fn lsp_task_failed(task: Task) -> FormatError {
    let message = match task {
        Task::Format => t!("lsp-format-failed"),
        Task::Fix => t!("lsp-edit-failed"),
    };
    FormatError::Failed(message.to_owned())
}

/// 能力为 `caps` 的服务器能否执行 `step`。`selection` 为 `true` 时只格式化选中部分，`dirty` 表示
/// 文档有未保存的修改。
///
/// 不接收增量同步（`SyncKind::None`）的服务器仅知晓磁盘内容，存在未保存修改时不得接管，
/// 避免用旧磁盘内容的编辑覆盖用户尚未落盘的修改。
fn supports(caps: &Capabilities, step: &LspTaskStep, selection: bool, dirty: bool) -> bool {
    (caps.sync.change != SyncKind::None || !dirty)
        && match step {
            LspTaskStep::Format if selection => caps.interactive.range_formatting,
            LspTaskStep::Format => caps.interactive.formatting,
            LspTaskStep::Source(_, _) if selection => false,
            LspTaskStep::Source(kind, configured) => {
                if *configured {
                    caps.interactive.offers_configured_action(kind)
                } else {
                    caps.interactive.offers_action(kind)
                }
            }
            LspTaskStep::ResolveSource(_) | LspTaskStep::ExecuteSource => false,
        }
}
