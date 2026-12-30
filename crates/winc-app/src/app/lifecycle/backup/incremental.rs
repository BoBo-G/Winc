//! 增量只能在确认磁盘原文未变后恢复。恢复完成前，即使关闭标签也不能删除备份。

use super::*;

#[derive(Default)]
pub(super) struct Recovery {
    pub(super) pending: HashMap<DocumentId, PathBuf>,
    /// 连续超限时只提示一次，恢复正常备份后重置。
    warned: HashSet<DocumentId>,
}

impl Recovery {
    pub(super) fn needs_warning(&self, doc: &Document) -> bool {
        doc.is_large()
            && doc.is_dirty()
            && Backups::incremental(doc)
            && !doc.in_provisional()
            && !doc.recovery_failed()
            && !self.warned.contains(&doc.id)
    }
}

impl BackupState {
    /// 增量备份归来源窗口持锁，接收方不一定能取得同一把锁。包括快照尚在排队、
    /// 或超预算而必须保留旧快照的情况，移走标签前都要先保存原文。
    pub(in crate::app) fn needs_save_before_move(&self, doc: &Document) -> bool {
        doc.is_dirty()
            && doc.is_large()
            && (self.written.get(&doc.id).is_some_and(|w| w.incremental)
                || self.root.is_some() && Backups::incremental(doc))
    }

    /// 关闭未加载的后台标签不等于用户放弃了尚未看到的编辑。
    pub(in crate::app) fn forget_recovery(&mut self, id: DocumentId) {
        self.incremental.pending.remove(&id);
        self.incremental.warned.remove(&id);
        if self.written.get(&id).is_some_and(|w| w.incremental) {
            self.prefix_changed(id, true);
        }
    }
}

impl App {
    pub(super) fn warn_incremental_recovery(&mut self, file: &Path) {
        self.notify(
            NoticeKind::Warning,
            winc_i18n::t!(
                "workspace-backup-recovery-failed",
                path = file.to_string_lossy()
            ),
        );
    }

    /// 只在已接受的读取任务完成后调用。待恢复和核对失败的文件从未交给常规清理。
    pub(in crate::app) fn finish_incremental_recovery(&mut self, id: DocumentId) -> bool {
        let Some(file) = self.backup.incremental.pending.remove(&id) else {
            return false;
        };
        let Some(doc) = self
            .editor
            .document(id)
            .filter(|doc| !doc.recovery_failed() && doc.is_large() && doc.is_dirty())
        else {
            self.warn_incremental_recovery(&file);
            return false;
        };
        self.mark_written(id, file, doc.revision, None);
        true
    }

    /// 与临时首段共用短时合并窗口，避免大份普通备份推迟增量，或每次输入都重写快照。
    pub(super) fn schedule_incremental(&mut self, now: Instant) {
        let Some(root) = &self.backup.root else {
            return;
        };
        let backups = Backups::new(root, self.editor.root());
        let mut warning = None;
        // 锁被其他窗口占用时，由普通定时器重试；仍须为不能备份的文档保留退出确认。
        let locked = matches!(self.backup.lock, Some((_, None)));
        for doc in &self.editor.documents {
            let id = doc.id;
            if !doc.is_dirty() {
                // 保存或撤销后立即清理，避免用户再次看见已经放弃的修改。
                if !locked && self.backup.written.get(&id).is_some_and(|w| w.incremental) {
                    self.backup.schedule_prefix(id, now, true);
                }
                self.backup.incremental.warned.remove(&id);
                continue;
            }
            if !doc.is_large() || !Backups::incremental(doc) {
                continue;
            }
            if !Backups::wanted(doc) {
                if self.backup.incremental.needs_warning(doc) {
                    self.backup.incremental.warned.insert(id);
                    warning = Some(doc.name().into_owned());
                }
                continue;
            }
            self.backup.incremental.warned.remove(&id);
            let previous = self.backup.written.get(&id);
            if locked || previous.is_some_and(|w| w.current(doc, backups.dir())) {
                continue;
            }
            self.backup.schedule_prefix(id, now, previous.is_none());
        }
        if let Some(name) = warning {
            self.notify(
                NoticeKind::Warning,
                winc_i18n::t!("workspace-backup-incremental-unavailable", name = name),
            );
        }
    }
}
