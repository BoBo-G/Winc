//! 索引期间只在独立的无路径文档中编辑首段。待载入的标签仍禁止保存、格式化和全文替换。
//! 完成时以原始的字符位置一次合入；无法验证时保留为未命名文档，不能丢掉已经接受的输入。

use super::*;
use winc_editor::{Document, Encoding};
use winc_i18n::t;

/// 原始前缀至多 64 KiB。新输入与删除历史分别受输入字节和操作次数限制。
const INPUT_BYTES: usize = 64 << 10;
const EDIT_COUNT: usize = 1024;

pub(super) struct Draft {
    progress: ReadProgress,
    doc: Document,
    inserted: usize,
    edits: usize,
}

impl Draft {
    fn apply(&self, doc: &mut Document) -> bool {
        if !doc.is_large()
            || doc.readonly_reason().is_some()
            || !matches!(doc.encoding, Encoding::Utf8 | Encoding::Utf8Bom)
        {
            return false;
        }
        let Some(base) = self.progress.verified_prefix(doc) else {
            return false;
        };
        let len = base.chars().count();
        if !self.doc.is_dirty() {
            doc.selection = self.doc.selection;
            return true;
        }
        let Some(edited) = self.doc.text_range(0, self.doc.text().end_pos()) else {
            return false;
        };
        // 只替换实际改变的范围，保留前后未修改部分的行标记及原文片段。
        let left = base
            .chars()
            .zip(edited.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let end = self.doc.text().end_pos();
        let right = base
            .chars()
            .rev()
            .zip(edited.chars().rev())
            .take(len.min(end) - left)
            .take_while(|(a, b)| a == b)
            .count();
        let replacement = self.doc.text_range(left, end - right).unwrap();
        doc.replace_text_range(left..len - right, replacement, self.doc.selection)
    }
}

impl Loads {
    /// 挂起标签只表示磁盘文件，用户已经输入的首段独立备份到未命名文档。
    pub(in crate::app) fn prefix_documents(&self) -> impl Iterator<Item = &Document> {
        self.drafts.values().map(|draft| &draft.doc)
    }
}

impl App {
    /// 只在实际显示当前文件开头、无需跳转或恢复光标时，允许本机普通文本的受限编辑。
    pub(crate) fn prefix_editable(&self) -> bool {
        let Some(doc) = self.editor.active().filter(|doc| doc.is_pending()) else {
            return false;
        };
        let Some(path) = doc.path.as_deref() else {
            return false;
        };
        self.vim.is_none()
            && !doc.recovery_pending()
            && !doc.is_locked()
            && !self.editor.all_locked()
            && !winc_backend::is_remote(path)
            && self.reading_lines().is_some()
            && self
                .state
                .place_of(path)
                .and_then(|p| p.text)
                .is_none_or(|p| p == (0, 0, 0))
            && self.disk.loads.progress[&doc.id]
                .complete_prefix(path)
                .is_some()
    }

    pub(crate) fn prefix_draft(&self) -> Option<&Document> {
        let doc = self.editor.active().filter(|d| d.is_pending())?;
        Some(&self.disk.loads.drafts.get(&doc.id)?.doc)
    }

    fn begin_prefix_edit(&mut self) -> Option<DocumentId> {
        let doc = self.editor.active()?;
        let id = doc.id;
        if self.disk.loads.drew_prefix != Some(id) || !self.prefix_editable() {
            return None;
        }
        let controls = self.render_control_characters();
        let loads = &mut self.disk.loads;
        if let std::collections::hash_map::Entry::Vacant(entry) = loads.drafts.entry(id) {
            let progress = &loads.progress[&id];
            let (base, ending) = progress.complete_prefix(doc.path.as_deref()?)?;
            // 单独预留编号，取消读取转为未命名标签时连同备份一起接手。
            let mut draft = Document::from_text(self.editor.allocate_id(), base);
            draft.line_ending = ending;
            draft.set_advance(self.metrics.advance);
            draft.set_render_controls(controls);
            draft.show_whole_lines(true);
            entry.insert(Draft {
                progress: progress.clone(),
                doc: draft,
                inserted: 0,
                edits: 0,
            });
        }
        loads.launch_prefix = None;
        Some(id)
    }

    pub(in crate::app) fn place_prefix_caret(&mut self, line: usize, col: usize) {
        let new = self.prefix_draft().is_none();
        let Some(id) = self.begin_prefix_edit() else {
            return;
        };
        let doc = &mut self.disk.loads.drafts.get_mut(&id).unwrap().doc;
        if line >= doc.text().line_count() {
            if new {
                self.disk.loads.drafts.remove(&id);
            }
            self.flash(t!("editor-reading-draft-limit"));
            return;
        }
        doc.selection = Selection::point(doc.text().line_col_to_pos(line, col));
        doc.goal_cell = None;
        self.reset_blink();
        self.request_redraw();
    }

    /// 返回真时命令已处理。只支持单光标与当前片段内的操作，不能将片段末尾解释为文件尾。
    pub(in crate::app) fn prefix_command(&mut self, command: &Command) -> bool {
        use Command::*;
        let input = match command {
            Insert(s) | Paste(s) => Some(s.as_str()),
            Newline => Some("\n"),
            Backspace { .. }
            | Delete { .. }
            | MoveLeft { extend: false, .. }
            | MoveRight { extend: false, .. }
            | MoveUp { extend: false }
            | MoveDown { extend: false }
            | LineStart { extend: false }
            | LineEnd { extend: false }
            | WholeLineStart { extend: false }
            | WholeLineEnd { extend: false }
            | Undo
            | Redo => None,
            _ => return false,
        };
        let Some(id) = self.begin_prefix_edit() else {
            return false;
        };
        let page = self.page_lines();
        let tabs = self.editor.active_tab_width();
        let draft = self.disk.loads.drafts.get_mut(&id).unwrap();
        let edit = command.is_edit() && !matches!(command, Undo | Redo);
        let remaining = INPUT_BYTES - draft.inserted;
        if edit && (draft.edits >= EDIT_COUNT || input.is_some_and(|s| s.len() > remaining)) {
            self.flash(t!("editor-reading-draft-limit"));
            return true;
        }
        // 先限制输入，再核算换行转换后的实际字节数。片段内不做语法推断和自动缩进。
        let revision = draft.doc.revision;
        let mut bytes = 0;
        if let Some(s) = input {
            let text = winc_editor::normalize_newlines(s, draft.doc.line_ending.as_str());
            bytes = text.len();
            if bytes > remaining || text.contains('\0') {
                self.flash(t!("editor-reading-draft-limit"));
                return true;
            }
            let pos = draft.doc.selection.head;
            let after = Selection::point(pos + text.chars().count());
            draft
                .doc
                .replace_text_range(pos..pos, text.into_owned(), after);
        } else {
            draft.doc.execute(command.clone(), page, tabs);
        }
        if revision != draft.doc.revision {
            let immediate = draft.edits == 0 || !draft.doc.is_dirty();
            self.backup.prefix_changed(draft.doc.id, immediate);
            if edit {
                draft.inserted += bytes;
                draft.edits += 1;
                self.forget_preview_tab(id);
            }
        }
        self.reset_blink();
        self.request_redraw();
        true
    }

    /// 占位文档自己的历史为空，但增量恢复和独立的首段草稿都依赖磁盘原文。
    pub(in crate::app) fn pending_edits(&self, doc: &Document) -> bool {
        doc.recovery_pending()
            || self
                .disk
                .loads
                .drafts
                .get(&doc.id)
                .is_some_and(|draft| draft.doc.is_dirty())
    }

    pub(in crate::app) fn unsaved_prefixes(
        &self,
    ) -> impl Iterator<Item = (DocumentId, (u64, u64))> + '_ {
        self.disk
            .loads
            .drafts
            .iter()
            .filter(|(_, d)| d.doc.is_dirty())
            .map(|(&id, d)| (id, (d.doc.revision, 0)))
    }

    /// 关闭或退出前将尚未交接的输入转成真实未命名标签，沿用正常的备份与关闭确认。
    pub(in crate::app) fn preserve_prefixes(&mut self, closing: Option<&[DocumentId]>) {
        let ids: Vec<_> = self
            .unsaved_prefixes()
            .map(|(id, _)| id)
            .filter(|id| closing.is_none_or(|ids| ids.contains(id)))
            .collect();
        for id in ids {
            self.finish_prefix(id, None);
        }
    }

    pub(super) fn finish_prefix(&mut self, id: DocumentId, loaded: Option<usize>) -> bool {
        let Some(draft) = self.disk.loads.drafts.remove(&id) else {
            return false;
        };
        if let Some(index) = loaded
            && draft.apply(&mut self.editor.documents[index])
        {
            self.backup
                .merged_prefix(&self.editor.documents[index], draft.doc);
            return true;
        }
        if !draft.doc.is_dirty() {
            return false;
        }
        // 原样保留光标和撤销栈，包括草稿正文已全部删除的情况。不要改变其他标签的焦点。
        let active = self.editor.active().map(|doc| doc.id);
        self.backup.prefix_changed(draft.doc.id, true);
        self.editor.insert_document(draft.doc);
        if let Some(index) = active.and_then(|id| self.editor.index_of(id)) {
            self.editor.active = Some(index);
        }
        self.flash(t!("editor-reading-draft-recovered"));
        self.relayout();
        self.request_redraw();
        false
    }
}
