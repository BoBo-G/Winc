//! 保存前的修复、代码操作和格式化。每个文档保留独立的操作队列，手动保存可接管自动保存。

use std::collections::{HashSet, VecDeque};

use winc_config::{CodeActionOnSave, CodeActionsOnSave};

use super::lsp::FIX_ALL;
use super::*;

/// 整理导入及其子类别使用独立的进度和结果提示。
const ORGANIZE_IMPORTS: &str = "source.organizeImports";

pub(super) fn organizes_imports(kind: &str) -> bool {
    winc_lsp::code_action_kind_within(kind, ORGANIZE_IMPORTS)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SaveMode {
    #[default]
    Manual,
    Auto,
    /// 自动保存中收到手动保存，当前操作结束后补齐手动保存的剩余步骤。
    Promoted,
}

#[derive(Default)]
pub(super) struct SaveActions {
    /// 尚待执行的操作：类别和是否显式配置。
    pending: VecDeque<(String, bool)>,
    /// 已发出请求的类别。手动保存接管时保留进度，避免重复执行。
    pub(super) started: HashSet<String>,
    mode: SaveMode,
}

impl FormatState {
    fn save_pending(&self, id: DocumentId) -> bool {
        self.running.iter().any(|r| r.id == id && r.save) || self.planning.contains(&(id, true))
    }

    /// 只有手动保存及其接管的队列可以执行用户授权的服务器命令。
    pub(super) fn manual_save(&self, id: DocumentId) -> bool {
        self.code_actions
            .get(&id)
            .is_some_and(|a| a.mode != SaveMode::Auto)
    }

    pub(super) fn save_action_started(&self, id: DocumentId, kind: &str) -> bool {
        self.code_actions
            .get(&id)
            .is_some_and(|actions| actions.started.contains(kind))
    }
}

impl App {
    /// 是否需要在保存（`⌘S`）前先修复、执行 `codeActionsOnSave` 或格式化文档 `id`。
    pub(in crate::app) fn prepares_on_save(&mut self, id: DocumentId) -> bool {
        if self.format.save_pending(id) {
            return true;
        }
        let project = self.project_format();
        self.on_save_with(project.as_ref(), Task::Fix, id)
            || !self
                .resolve_save_code_actions(project.as_ref(), id, false, false)
                .is_empty()
            || self.on_save_with(project.as_ref(), Task::Format, id)
    }

    /// 用户配置和项目配置中的操作均按当前文档的语言解析。
    fn configured_actions(
        &self,
        project: Option<&Config>,
        language: &str,
    ) -> BTreeMap<String, CodeActionOnSave> {
        CodeActionsOnSave::resolve(
            &self.config.code_actions_on_save,
            project.map(|c| &c.code_actions_on_save),
            language,
        )
    }

    /// 显式禁用全文修复时，`fixOnSave` 也不能发起同一项语言服务器操作。
    pub(super) fn fix_all_disabled_on_save(&mut self, id: DocumentId) -> bool {
        let project = self.project_format();
        self.editor.document(id).is_some_and(|doc| {
            self.configured_actions(project.as_ref(), doc.highlighter.language().id)
                .get(FIX_ALL)
                == Some(&CodeActionOnSave::Never)
        })
    }

    /// 按类别排序并跳过本轮已经发出的操作。每一项标明该类别是否由用户或项目显式配置。
    fn resolve_save_code_actions(
        &self,
        project: Option<&Config>,
        id: DocumentId,
        auto_save: bool,
        log_skips: bool,
    ) -> VecDeque<(String, bool)> {
        let Some(doc) = self.editor.document(id) else {
            return VecDeque::new();
        };
        if doc.is_large() || doc.in_provisional() {
            return VecDeque::new();
        }
        let lang = doc.highlighter.language().id;
        if self.excluded_on_save(project, lang) {
            return VecDeque::new();
        }
        let mut entries = self.configured_actions(project, lang);
        // 只有未显式指定整理导入时，才使用独立开关。服务器对这两种请求的能力要求不同。
        let implicit_imports = !entries.contains_key(ORGANIZE_IMPORTS)
            && project
                .and_then(|c| c.organize_imports_on_save)
                .or(self.config.organize_imports_on_save)
                == Some(true);
        if implicit_imports {
            entries.insert(ORGANIZE_IMPORTS.to_owned(), CodeActionOnSave::Explicit);
        }
        let mut out = VecDeque::new();
        for (kind, mode) in entries {
            let configured = !implicit_imports || kind != ORGANIZE_IMPORTS;
            let active = match mode {
                CodeActionOnSave::Always => true,
                CodeActionOnSave::Explicit => !auto_save,
                CodeActionOnSave::Never => false,
            };
            if !active || self.format.save_action_started(id, &kind) {
                continue;
            }
            let step = LspTaskStep::Source(kind.clone(), configured);
            if self.lsp_task_server(&step, id, false, |_| true).is_some() {
                out.push_back((kind, configured));
            } else if log_skips {
                let dirty = doc.is_dirty();
                if let Some(key) = self.lsp_find_in(id, |key, _| Some(key.clone())) {
                    self.lsp_append_log(
                        &key,
                        format!(
                            "codeActionsOnSave: skipped '{kind}' (unsupported kind or sync, dirty={dirty})"
                        ),
                    );
                }
            }
        }
        out
    }

    /// 自动保存只执行设为 `"always"` 的操作，返回是否已交给异步队列。
    pub(in crate::app) fn start_auto_save_code_actions(&mut self, id: DocumentId) -> bool {
        self.start_save_code_actions(id, true)
    }

    /// 按保存方式计算剩余的 `codeActionsOnSave` 队列并启动第一步，返回保存是否还需等待异步任务。
    fn start_save_code_actions(&mut self, id: DocumentId, auto_save: bool) -> bool {
        let project = self.project_format();
        let actions = self.resolve_save_code_actions(project.as_ref(), id, auto_save, true);
        if actions.is_empty() {
            return false;
        }
        if !auto_save && self.join_task(id, true) {
            return true;
        }
        let queue = self.format.code_actions.entry(id).or_default();
        queue.mode = if auto_save {
            SaveMode::Auto
        } else {
            SaveMode::Manual
        };
        queue.pending = actions;
        let started = self.start_next_save_code_action(id);
        if !started && auto_save {
            self.format.code_actions.remove(&id);
        }
        started
    }

    /// 从文档 `id` 的队列中取出下一个 `codeActionsOnSave` 类别并基于当前最新文档发起请求。
    fn start_next_save_code_action(&mut self, id: DocumentId) -> bool {
        while let Some((kind, configured)) = self
            .format
            .code_actions
            .get_mut(&id)
            .and_then(|q| q.pending.pop_front())
        {
            let source = (self.editor.document(id)).and_then(|doc| doc.format_source().ok());
            let Some(sent) = source else {
                return false;
            };
            let step = LspTaskStep::Source(kind.clone(), configured);
            if self.start_lsp_task(step, id, sent, true, None, None, Some(kind)) {
                return true;
            }
        }
        false
    }

    /// 应用某一步 `codeActionsOnSave` 的结果，然后继续执行队列中的下一步或进入格式化/写盘。
    pub(super) fn save_code_action_done(
        &mut self,
        id: DocumentId,
        kind: &str,
        source: RunningSource,
        result: Result<FormatOutput, FormatError>,
    ) {
        let Some(actions) = self.format.code_actions.get_mut(&id) else {
            return;
        };
        let mode = actions.mode;
        if mode == SaveMode::Promoted {
            actions.mode = SaveMode::Manual;
        }
        let auto_save = mode == SaveMode::Auto;
        let note = match (source, result) {
            (RunningSource::Rope(sent), Ok(FormatOutput::Rope(done))) => {
                let (tool, count) = (done.tool.as_str(), done.lines);
                let applied = self.apply_formatted(id, &sent, done.changes);
                (!auto_save && applied && count > 0).then(|| {
                    if organizes_imports(kind) {
                        t!("format-organize-note", tool = tool, count = count)
                    } else {
                        save_note(Task::Fix, tool, count)
                    }
                })
            }
            (_, Err(error @ FormatError::Failed(_))) if !auto_save => {
                if organizes_imports(kind) {
                    Some(t!("format-organize-failed", error = error.to_string()))
                } else {
                    note_for(Task::Fix, error)
                }
            }
            _ => None,
        };
        if let Some(note) = note {
            self.format.notes.push((id, note));
        }
        if mode == SaveMode::Promoted {
            self.start_save_step(Task::Fix, id);
            return;
        }
        if self.start_next_save_code_action(id) {
            return;
        }
        if auto_save {
            self.format.code_actions.remove(&id);
            // 异步期间文件可能被外部删除、发生冲突或已被丢弃，落盘前重新确认静默保存前提。
            if !self.discarding_document(id)
                && self.editor.document(id).is_some_and(|doc| {
                    doc.is_dirty() && doc.can_save_quietly() && !doc.deleted_on_disk()
                })
            {
                self.write_document_with(id, None, true, true);
            }
        } else {
            self.start_save_step(Task::Format, id);
        }
    }

    /// 手动保存按修复、代码操作、格式化的顺序执行，最后写盘。
    pub(in crate::app) fn format_then_save(&mut self, id: DocumentId) {
        // 接管自动保存时，当前操作立即改用手动保存的授权。连续按保存只接管一次。
        if self.format.save_pending(id) {
            if let Some(actions) = self.format.code_actions.get_mut(&id)
                && actions.mode == SaveMode::Auto
            {
                actions.mode = SaveMode::Promoted;
            }
            return;
        }
        self.format.code_actions.remove(&id);
        self.start_save_step(Task::Fix, id);
    }

    /// 未启用或无法启动的步骤直接交给保存流程收尾。
    fn start_save_step(&mut self, task: Task, id: DocumentId) {
        let note = if self.on_save(task, id) {
            match self.start(task, id, true, None) {
                Ok(()) => return,
                Err(error) => note_for(task, error),
            }
        } else {
            None
        };
        self.save_step_done(task, id, note);
    }

    /// 处理保存前某一步的结束（完成或未能执行），`note` 为保存后要显示的提示。
    ///
    /// 修复后继续执行 `codeActionsOnSave` 队列和格式化，最后执行保存。
    pub(super) fn save_step_done(&mut self, task: Task, id: DocumentId, note: Option<String>) {
        if let Some(note) = note {
            self.format.notes.push((id, note));
        }
        match task {
            Task::Fix if self.start_save_code_actions(id, false) => {}
            Task::Fix => self.start_save_step(Task::Format, id),
            Task::Format => self.save_with_notes(id),
        }
    }

    /// 保存文档 `id`，之后在状态栏提示修复、格式化的结果。
    ///
    /// 保存失败时只提示保存的错误。关闭标签或退出的流程正在等待本次保存时，保存成功后继续关闭，
    /// 保存失败则放弃整个关闭流程（处理方式同直接保存失败）。
    fn save_with_notes(&mut self, id: DocumentId) {
        self.format.code_actions.remove(&id);
        // 等待的是哪个文档由提示记着：另一个文档的保存不能取走它。
        let awaited = |prompt: &mut SavePrompt| prompt.dirty.first().is_some_and(|d| d.0 == id);
        let closing = self.format.then_close.take_if(awaited);
        let (notes, others) = std::mem::take(&mut self.format.notes)
            .into_iter()
            .partition::<Vec<_>, _>(|(d, _)| *d == id);
        self.format.notes = others;
        let Some(name) = self.editor.document(id).map(|d| d.name().into_owned()) else {
            self.plugin_command_save_done(id, false);
            return;
        };
        if !self.save_document(id, None) {
            self.plugin_command_save_done(id, false);
            return;
        }
        if !notes.is_empty() {
            let notes: Vec<String> = notes.into_iter().map(|(_, note)| note).collect();
            let notes = notes.join(t!("format-note-separator"));
            self.flash(t!("format-saved-with-notes", name = name, notes = notes));
        }
        self.plugin_command_save_done(id, true);
        if let Some(prompt) = closing {
            self.save_then_close(prompt);
        }
    }
}

/// 保存时已成功应用的修复或格式化。
pub(super) fn save_note(task: Task, tool: &str, count: usize) -> String {
    t!(
        "format-save-note",
        tool = tool,
        task = task.key(),
        count = count
    )
}

/// 返回保存前的修复或格式化没有开始、或失败时，保存后应显示的提示。
///
/// 无法执行（认不出语言、项目没有配置、没装工具）和已取消的情况不提示，返回 `None`。
pub(super) fn note_for(task: Task, error: FormatError) -> Option<String> {
    match error {
        FormatError::Unavailable(_)
        | FormatError::Unset(_)
        | FormatError::NoTool { .. }
        | FormatError::Cancelled => None,
        error => Some(t!(
            "format-save-step-failed",
            task = task.key(),
            error = error.to_string()
        )),
    }
}
