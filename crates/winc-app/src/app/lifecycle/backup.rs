//! 热退出：未保存的内容在修改后约 [`BACKUP_DELAY`] 内（内容大时更久，见 [`backup_delay`]）
//! 在后台写入备份，退出时不再逐个询问是否保存，下次启动时原样恢复。
//!
//! 只有退出时不询问；关闭标签、切换目录、关闭目录仍然询问。备份始终在写，关闭热退出
//! （`editor.hotExit` 为 `false`）时也写，使进程中止或断电后仍能找回内容；关闭热退出时退出
//! 仍然询问，询问完成（保存或放弃）后删除备份。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use winc_config::{Session, Tab};
use winc_editor::backup::{self, Backups, Snapshot};
use winc_editor::{Bookmarks, Document};

use super::*;
use crate::app::plugins::file_pages::FilePage;

mod incremental;

/// 文档修改后到写入备份之间的等待时间（内容不超过 [`BACKUP_SMALL`] 时）。
///
/// 从第一次出现待写备份起计时，持续输入时不会被推迟，因此约每隔该时长写一次。内容大时等得
/// 更久，见 [`backup_delay`]。
const BACKUP_DELAY: Duration = Duration::from_secs(1);

/// 索引可能在普通备份到期前完成。首笔输入在下一次事件循环空闲时提交，随后合并短时间内的编辑。
const PREFIX_DELAY: Duration = Duration::from_millis(250);

/// 内容不超过该大小（字节）时按 [`BACKUP_DELAY`] 的间隔写一次。
const BACKUP_SMALL: usize = 4 << 20;

/// 超过 [`BACKUP_SMALL`] 的部分每多 [`BACKUP_BYTES_PER_SECOND`] 字节（8 MiB）多等 1 秒：
/// 64 MiB 的内容约 8.5 秒写一次。
const BACKUP_BYTES_PER_SECOND: usize = 8 << 20;

/// 备份最多等多久（秒）：内容再大也至少按该间隔写一次，进程中止、断电时丢失的不超过这段时间的
/// 修改。
const BACKUP_MAX_DELAY: Duration = Duration::from_secs(30);

/// 待写的备份里最大的内容有 `bytes` 字节时，修改后等多久再写。
///
/// 每次备份都把整份内容写出：几百 KB 的内容 1 秒写一次，开销可以忽略；几十、几百 MB 的
/// 内容每秒重写一遍，磁盘写入和 CPU 开销都很高。超过 [`BACKUP_SMALL`] 以后按大小线性
/// 放慢，封顶 [`BACKUP_MAX_DELAY`]。
fn backup_delay(bytes: usize) -> Duration {
    let over = bytes.saturating_sub(BACKUP_SMALL);
    let extra = Duration::from_secs_f64(over as f64 / BACKUP_BYTES_PER_SECOND as f64);
    (BACKUP_DELAY + extra).min(BACKUP_MAX_DELAY)
}

/// 热退出备份的运行状态。
#[derive(Default)]
pub struct BackupState {
    /// 存放备份的目录（状态文件旁边的 `backups` 目录）。
    ///
    /// 基准测量和测试中为 `None`：不备份，退出时仍然询问。
    pub root: Option<PathBuf>,
    /// 各文档已写入的备份。
    written: HashMap<DocumentId, Written>,
    /// 未命名文档的备份文件名。
    names: HashMap<DocumentId, String>,
    /// 有待写、待删的备份时，统一处理的时刻。
    due: Option<Instant>,
    /// 只依赖磁盘原文的增量恢复，不能当作可直接热退出的完整备份。
    incremental: incremental::Recovery,
    /// 首段和增量单独调度，不因正在输入短文本而提前重写其他标签的大份备份。
    prefix_due: Option<Instant>,
    prefixes: HashSet<DocumentId>,
    /// 已合入的大文件编号 → （合入后的版本、无路径首段）。仍需确认保存整个大文件。
    merged: HashMap<DocumentId, (u64, Box<Document>)>,
    /// 后台正在写的一批备份；写完后返回写入失败的文档及原因。
    pub(crate) job: Option<mpsc::Receiver<Vec<(DocumentId, String)>>>,
    /// 是否已经提示过写入失败，避免每秒重复提示。
    warned: bool,
    /// 退出过程中已备份好的文档，其备份留到下次启动时恢复。
    ///
    /// 其余文档的备份在询问保存与否之后删除。
    kept: Option<HashSet<DocumentId>>,
    /// 当前占用的备份目录及其锁：（目录，锁）。
    ///
    /// 锁为 `None` 表示该目录已被另一个 winc 进程打开：本进程不读、不写、不删那里的备份，
    /// 退出时仍然询问。
    lock: Option<(PathBuf, Option<backup::Lock>)>,
}

impl BackupState {
    /// 只安排时间，不在输入路径中等待锁或写文件。重复操作不向后推迟到期时刻。
    pub(in crate::app) fn prefix_changed(&mut self, id: DocumentId, immediate: bool) {
        if self.root.is_none() {
            return;
        }
        self.schedule_prefix(id, Instant::now(), immediate);
    }

    fn schedule_prefix(&mut self, id: DocumentId, now: Instant, immediate: bool) {
        self.prefixes.insert(id);
        let due = if immediate { now } else { now + PREFIX_DELAY };
        self.prefix_due = Some(self.prefix_due.map_or(due, |old| old.min(due)));
    }

    /// 合入成功后由全文的增量接管同一个文件。不能备份增量时才保留无路径的首段。
    pub(in crate::app) fn merged_prefix(&mut self, file: &Document, mut draft: Document) {
        if self.root.is_none() || !draft.is_dirty() || !file.is_dirty() {
            return;
        }
        if Backups::wanted(file) {
            self.names.remove(&draft.id);
            self.prefixes.remove(&draft.id);
            if let Some(mut old) = self.written.remove(&draft.id) {
                old.revision = None;
                old.incremental = true;
                self.written.insert(file.id, old);
            }
            self.prefix_changed(file.id, true);
            return;
        }
        self.prefix_changed(draft.id, true);
        // 撤销已归入大文件的一次事务，备份无需再持有输入过程中的历史。
        draft.history = Default::default();
        draft.history.mark_unsaved();
        self.merged
            .insert(file.id, (file.history.version(), Box::new(draft)));
    }

    /// 保存、撤销或继续编辑后，片段已经不再代表该版本，不能在将来恢复过期内容。
    fn expire_prefixes(&mut self, editor: &Editor, now: Instant) {
        // 切换语法也改变 revision，只按正文的历史版本判断。
        self.merged.retain(|&id, (version, draft)| {
            let current = editor.document(id).is_some_and(|doc| {
                doc.is_large() && doc.is_dirty() && doc.history.version() == *version
            });
            if !current {
                self.prefixes.insert(draft.id);
                self.prefix_due = Some(now);
            }
            current
        });
    }

    fn clear_prefix_schedule(&mut self) {
        self.prefix_due = None;
        self.prefixes.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackupMode {
    Regular,
    Prefixes,
    Quit,
}

/// [`App::backup_plan`] 的结果：要写的备份（文档、版本号、快照）、要删除的备份文件（所属的
/// 文档、文件），以及无需重写、原样保留的备份所属的文档。
type BackupPlan = (
    Vec<(DocumentId, u64, Snapshot)>,
    Vec<(DocumentId, PathBuf)>,
    Vec<DocumentId>,
);

/// 一个文档已写入的备份。
struct Written {
    /// 备份文件。
    file: PathBuf,
    /// 写入时文档对应的文件；未命名文档为 `None`。
    ///
    /// 备份文件名由该路径算出，路径变了（另存为、改名）时就要换到新的备份文件。
    source: Option<PathBuf>,
    /// 写入时的文档版本号（`revision`）。未命名备份写入失败时保留文件位置以便清理，版本置空。
    revision: Option<u64>,
    /// 增量依赖原文件，不能单独恢复为未命名文本。
    incremental: bool,
    /// 写入的头（光标位置、标签序号等，见 [`Snapshot::header`]）；启动时恢复的备份为 `None`。
    header: Option<String>,
}

impl Written {
    /// 这份备份是否仍是 `doc` 在备份目录 `dir` 中的最新备份：版本号、文档路径和所在目录都没变。
    ///
    /// 只比较已有的值，不计算备份文件名的哈希，也不分配内存，每次事件之后都可以调用。
    fn current(&self, doc: &Document, dir: &Path) -> bool {
        self.revision == Some(doc.revision)
            && self.source == doc.path
            && self.file.parent() == Some(dir)
    }
}

/// 按现场重新打开标签、恢复未保存的内容之后，需要交给界面记录的信息。
#[derive(Default)]
pub(crate) struct Restored {
    /// 已恢复的文档及其备份文件。备份改为恢复到未命名标签时，还有它原来对应的文件。
    backups: Vec<(DocumentId, PathBuf, Option<PathBuf>)>,
    /// 挂在待加载文档上的备份；真正核对原文并重放后才交给正常的备份清理流程。
    pending: HashMap<DocumentId, PathBuf>,
    /// 已打开的文档不能被覆盖，保留增量并告知用户。
    skipped: Vec<PathBuf>,
    /// 磁盘上的文件在此期间被其他程序修改过的文档名。
    conflicts: Vec<String>,
    /// 占用的备份目录及其锁（见 `BackupState::lock`）。
    lock: Option<(PathBuf, Option<backup::Lock>)>,
    /// 各终端栏的份额和恢复出的编辑器标签，顺序与现场中的原始栏一致。
    terminal_groups: Vec<(f32, Option<DocumentId>)>,
    /// 现场中的文件页面标签：先作为文本标签恢复的文档，以及要换成的插件页面。
    pages: Vec<(DocumentId, FilePage)>,
}

/// 在丢弃找不到的文件、裁掉空窗格之前，把终端标签插回现场中的混合标签位置。
///
/// `opened` 只对应现场的文件和备份；`existing` 用于终端恢复时复用已经创建的标签。
pub(in crate::app) fn restore_session_panes(
    editor: &mut Editor,
    session: &Session,
    opened: &[Option<DocumentId>],
    existing: &[Option<DocumentId>],
) -> Vec<Option<DocumentId>> {
    use winc_editor::panes::{PaneId, PaneTabs};
    let single;
    let panes = match &session.panes {
        Some(panes) => panes,
        None => {
            single = winc_config::SessionPanes {
                tree: winc_config::PaneNode::Pane(0),
                panes: vec![winc_config::SessionPane {
                    tabs: (0..opened.len()).collect(),
                    active: session.active,
                }],
                focused: 0,
                expanded: false,
            };
            &single
        }
    };
    let tree = crate::app::workspace::panes::pane_tree(&panes.tree);
    let leaves = tree.panes();
    let groups = session
        .terminal
        .as_ref()
        .map_or(&[][..], |t| t.groups.as_slice());
    let mut offset = 0;
    let markers: Vec<Option<DocumentId>> = groups
        .iter()
        .enumerate()
        .map(|(at, group)| {
            let start = offset;
            offset += group.tabs;
            let placement = group.editor?;
            if placement.pane >= panes.panes.len()
                || !leaves.contains(&PaneId(placement.pane as u32))
            {
                return None;
            }
            if let Some(id) = existing.get(at).copied().flatten()
                && editor.document(id).is_some_and(|doc| doc.terminal)
            {
                return Some(id);
            }
            let name = session
                .terminal
                .as_ref()
                .and_then(|t| t.names.get(start))
                .filter(|name| !name.is_empty())
                .map_or(winc_i18n::t!("terminal-tab-default-name"), String::as_str);
            let at = editor.new_terminal(name);
            Some(editor.documents[at].id)
        })
        .collect();
    if session.panes.is_none() && markers.iter().all(Option::is_none) {
        return markers;
    }
    let tabs = panes
        .panes
        .iter()
        .enumerate()
        .map(|(i, pane)| {
            // 保留缺失文件的空槽：终端的位置按过滤缺失文件之前的混合顺序记录。
            let mut slots: Vec<Option<DocumentId>> = pane
                .tabs
                .iter()
                .map(|&t| opened.get(t).copied().flatten())
                .collect();
            let mut placements: Vec<_> = groups
                .iter()
                .zip(&markers)
                .filter_map(|(group, id)| {
                    let placement = group.editor?;
                    (placement.pane == i).then_some((placement, (*id)?))
                })
                .collect();
            placements.sort_by_key(|(placement, _)| placement.tab);
            for (placement, id) in &placements {
                slots.insert(placement.tab.min(slots.len()), Some(*id));
            }
            let mut ids = Vec::with_capacity(slots.len());
            for id in slots.into_iter().flatten() {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let active = placements
                .iter()
                .find(|(placement, _)| placement.active)
                .map(|(_, id)| *id)
                .or_else(|| pane.active.and_then(|t| opened.get(t).copied().flatten()));
            PaneTabs {
                id: PaneId(i as u32),
                tabs: ids,
                active,
            }
        })
        .collect();
    editor.restore_panes(tree, tabs);
    editor.focus_pane(PaneId(panes.focused as u32));
    // 恢复后只剩一个窗格（其余窗格的文件都不在了）时不展开。
    editor.panes.expanded = panes.expanded && editor.panes.is_split();
    markers
}

/// 恢复标签之前从磁盘读好的内容，见 [`prepare_restore`]。
#[derive(Default)]
pub(crate) struct Prepared {
    /// 占用的备份目录及其锁（见 `BackupState::lock`）。
    lock: Option<(PathBuf, Option<backup::Lock>)>,
    /// 该目录的各个备份，和已经读好的内容（见 [`PRELOAD_MAX`]）。
    saved: Vec<(backup::Backup, Option<backup::BackupRead>)>,
    /// 现场的标签里磁盘上还在的本机文件。
    files: HashSet<PathBuf>,
}

/// 读出恢复目录 `folder` 的标签要用的内容：占用备份目录 `root` 中它的备份并读出各备份的头，
/// 查出现场 `session` 的标签里哪些文件还在。
///
/// 要等备份锁、读目录，在后台线程上调用；`root` 为 `None` 时不读备份。
pub(crate) fn prepare_restore(
    folder: Option<&Path>,
    session: Option<&Session>,
    root: Option<&Path>,
) -> Prepared {
    let backups = root.map(|root| Backups::new(root, folder));
    let lock = backups
        .as_ref()
        .map(|b| (b.dir().to_owned(), b.lock_within(RESTORE_LOCK_WAIT)));
    // 目录被另一个 winc 进程打开时，那里的备份仍由该进程使用，不恢复。
    let saved = match (&backups, &lock) {
        (Some(backups), Some((_, Some(_)))) => backups.read_all(),
        _ => Vec::new(),
    };
    // 正文和对应的文件也在这里读，恢复时界面线程不碰磁盘；合计超过上限的留到恢复时逐个读。
    let mut left = PRELOAD_MAX;
    let size = |path: &Path| winc_backend::fs::metadata(path).map(|m| m.len);
    let saved = (saved.into_iter())
        .map(|backup| {
            // 增量依赖原文件；激活标签时在同一次后台读取中核对来源并重放。
            if backup.is_incremental() {
                return (backup, None);
            }
            // 对应的文件已不存在时只读正文。
            let file = backup
                .path
                .as_deref()
                .map_or(0, |path| size(path).unwrap_or(0));
            let size = size(&backup.file).map_or(u64::MAX, |text| text.saturating_add(file));
            let read = (size <= left).then(|| backup.read().ok()).flatten();
            left -= read.as_ref().map_or(0, |_| size);
            (backup, read)
        })
        .collect();
    // 远端的文件不在这里查询：仍然恢复标签，文件不存在时由读取报告。
    let files = (session.iter().flat_map(|session| &session.tabs))
        .filter_map(|tab| match tab {
            Tab::File(path) if !winc_backend::is_remote(path) => Some(path),
            _ => None,
        })
        .filter(|path| winc_backend::fs::is_file(path))
        .cloned()
        .collect();
    Prepared { lock, saved, files }
}

/// 按上次的现场和读好的 `prepared` 恢复标签，并把备份中未保存的内容放回文档。
///
/// 标签按原来的顺序重新打开，激活当时的标签；现场中没有记录的备份（进程中止前来不及记录现场）
/// 也会恢复，排在已记录的标签之后。现场中已不存在的文件跳过，除非该文件还有未保存的内容。恢复
/// 之前已打开的标签（命令行给出、双击打开或恢复期间打开的文件）中，现场里有的留在现场中的位置，
/// 其余排在恢复的标签之后；原来的当前标签仍是当前标签。文件树是否展开到当前文件由调用方按设置
/// 决定（[`App::reveal_restored`]）。
pub(crate) fn restore_prepared(
    editor: &mut Editor,
    session: Option<&Session>,
    prepared: Prepared,
    plugins: bool,
) -> Restored {
    let Prepared {
        lock,
        mut saved,
        files,
    } = prepared;
    let mut restored = Restored {
        lock,
        ..Default::default()
    };
    let earlier: Vec<DocumentId> = editor.tabs().iter().map(|doc| doc.id).collect();
    let earlier_active = editor.active().map(|doc| doc.id);
    let mut active = None;
    // 已打开的文件有未保存的修改时，备份恢复到未命名标签，不覆盖这些修改。
    let dirty: HashSet<_> = editor
        .documents
        .iter()
        .filter(|doc| doc.is_dirty())
        .filter_map(|doc| doc.path.clone())
        .collect();
    // 正文读不出来的备份不恢复（和头坏了的一样跳过），文件原样留在磁盘上。
    let mut put_back =
        |editor: &mut Editor, saved: (backup::Backup, Option<backup::BackupRead>)| {
            let (mut backup, read) = saved;
            if backup.is_incremental() {
                let Some(index) = editor.restore_pending_backup(&backup) else {
                    restored.skipped.push(backup.file);
                    return None;
                };
                restored
                    .pending
                    .insert(editor.documents[index].id, backup.file);
                return Some(index);
            }
            let moved = backup.path.take_if(|path| {
                !dirty.is_empty()
                    && (dirty.contains(path) || dirty.contains(&editor.document_path(path)))
            });
            let (index, conflict) = match read {
                Some(read) => editor.restore_backup_with(&backup, read),
                None => editor.restore_backup(&backup)?,
            };
            let doc = &editor.documents[index];
            if conflict {
                restored.conflicts.push(doc.name().into_owned());
            }
            let moved = moved.or(backup.path.filter(|_| doc.path.is_none()));
            restored.backups.push((doc.id, backup.file, moved));
            Some(index)
        };

    let active_tab = session.and_then(|s| s.active);
    let mut opened = Vec::new();
    for (i, tab) in session.map_or(&[][..], |s| &s.tabs).iter().enumerate() {
        let index = match tab {
            Tab::File(path) => take(&mut saved, |(b, _)| {
                b.path.as_deref() == Some(path.as_path())
            })
            .and_then(|backup| put_back(editor, backup))
            .or_else(|| {
                let found = winc_backend::is_remote(path) || files.contains(path);
                found.then(|| editor.open_pending(path))
            }),
            Tab::Untitled(name) => take(&mut saved, |(b, _)| {
                b.path.is_none() && b.file.file_name().is_some_and(|n| *n == **name)
            })
            .and_then(|backup| put_back(editor, backup)),
        };
        if active_tab == Some(i) {
            active = index.map(|i| editor.documents[i].id);
        }
        opened.push(index.map(|i| editor.documents[i].id));
    }
    for backup in saved {
        put_back(editor, backup);
    }
    // 同一个文档在现场中出现不止一次时（文件同时开着文本标签）留作文本标签。
    if let Some(session) = session.filter(|s| plugins && !s.page_tabs.is_empty()) {
        let mut counts = HashMap::<DocumentId, usize>::new();
        for &id in opened.iter().flatten() {
            *counts.entry(id).or_default() += 1;
        }
        for page in &session.page_tabs {
            if let Some(&Some(id)) = opened.get(page.tab)
                && counts.get(&id) == Some(&1)
            {
                restored
                    .pages
                    .push((id, (page.plugin.clone(), page.page.clone())));
            }
        }
    }
    editor.set_all_locked(session.is_some_and(|session| session.readonly_all));
    for path in session.iter().flat_map(|session| &session.readonly) {
        let at = |doc: &&mut Document| doc.path.as_deref() == Some(path.as_path());
        if let Some(doc) = editor.documents.iter_mut().find(at) {
            doc.set_locked(true);
        }
    }
    for path in session.iter().flat_map(|session| &session.pinned) {
        if let Some(index) = editor
            .tabs()
            .iter()
            .position(|doc| doc.path.as_ref() == Some(path))
        {
            editor.pin_tab(index, true);
        }
    }
    // 尚未读取的标签读取后仍沿用此处选择的语言。
    for (path, id) in session.iter().flat_map(|session| &session.languages) {
        let at = |doc: &&mut Document| doc.path.as_deref() == Some(path.as_path());
        let doc = editor.documents.iter_mut().find(at);
        if let (Some(doc), Some(language)) = (doc, winc_syntax::by_id(id)) {
            doc.choose_language(language);
        }
    }
    // 尚未读取的标签读取时按选过的编码解码，取自备份的标签之后从磁盘重读时按该编码解码；恢复
    // 之前已读取的标签不受影响。
    for (path, key) in session.iter().flat_map(|session| &session.encodings) {
        let from_backup = |doc: &Document| restored.backups.iter().any(|(id, ..)| *id == doc.id);
        let doc = (editor.documents.iter_mut())
            .find(|doc| doc.path.as_deref() == Some(path.as_path()))
            .filter(|doc| doc.is_pending() || from_backup(doc));
        if let (Some(doc), Some(encoding)) = (doc, winc_editor::Encoding::from_key(key)) {
            doc.restore_chosen_encoding(encoding);
        }
    }

    let mut terminal_active = None;
    if let Some(session) = session {
        // 行号对应备份中的正文，须在恢复未保存的修改之后应用。
        let mut bookmarks: winc_editor::BookmarkMap = session
            .bookmarks
            .iter()
            .map(|(path, lines)| (path.clone(), Bookmarks::from_lines(lines.clone())))
            .collect();
        for (path, lines) in &session.breakpoints {
            let marks = bookmarks.entry(path.clone()).or_default();
            marks.set_breakpoints(lines.clone());
        }
        editor.restore_annotations(bookmarks, session.folds.iter().cloned().collect());

        let markers = restore_session_panes(editor, session, &opened, &[]);
        let groups = session.terminal.iter().flat_map(|t| &t.groups);
        terminal_active = groups.clone().zip(&markers).find_map(|(group, id)| {
            group.editor.filter(|placement| placement.active)?;
            (*id).filter(|id| editor.active().is_some_and(|doc| doc.id == *id))
        });
        restored.terminal_groups = groups
            .zip(markers)
            .map(|(group, id)| (group.share, id))
            .collect();
    }
    // 恢复之前已打开、现场中没有的标签依次移到前台窗格的末尾，相对顺序不变；现场中有的留在
    // 现场中的位置。
    let tabs = editor.tab_count();
    for id in earlier.iter().filter(|id| !opened.contains(&Some(**id))) {
        if let Some(at) = editor.index_of(*id).filter(|&at| at < tabs) {
            editor.move_document(at, tabs - 1);
        }
    }
    // 用户刚打开的文件只在其他窗格中时，换到那个窗格。
    if let Some(id) = earlier_active
        && !editor.tabs().iter().any(|doc| doc.id == id)
        && let Some(pane) = (editor.panes.others.iter()).find(|pane| pane.tabs.contains(&id))
    {
        editor.focus_pane(pane.id);
    }
    let tabs = editor.tab_count();
    // 用户刚打开的文件优先，其次是现场中的终端、当时的当前标签；当前标签须属于前台窗格。
    let shown = |at: &usize| *at < tabs;
    editor.active = earlier_active
        .or(terminal_active)
        .or(active)
        .and_then(|id| editor.index_of(id))
        .filter(shown)
        .or(editor.active.filter(shown))
        .or(tabs.checked_sub(1));
    restored
}

/// 启动时恢复上次的现场、备份和编码选择，之后才开始读取当前标签。
pub(crate) fn restore_launch(
    editor: &mut Editor,
    session: Option<&Session>,
    root: Option<&Path>,
    plugins: bool,
) -> Restored {
    // 命令行文件先于所在目录打开，按目录的写法匹配现场中的标签和备份。
    if let Some(workspace) = &editor.workspace {
        for doc in &mut editor.documents {
            if doc.is_pending()
                && let Some(path) = doc
                    .path
                    .as_deref()
                    .and_then(|p| workspace.links().logical(p))
            {
                let given = doc.opened_path.take().or_else(|| doc.path.take());
                doc.opened_path = given.filter(|p| *p != path);
                doc.path = Some(path);
            }
        }
    }
    let prepared = prepare_restore(editor.root(), session, root);
    restore_prepared(editor, session, prepared, plugins)
}

#[cfg(test)]
pub(crate) fn restore_at_launch(
    editor: &mut Editor,
    session: Option<&Session>,
    root: Option<&Path>,
) -> Restored {
    restore_launch(editor, session, root, true)
}

/// 恢复之前在后台一并读好的备份正文和对应文件的上限（字节，按文件大小合计 64 MiB）。
///
/// 未保存的内容通常只有几份、每份不大，全部在后台读好，恢复时界面线程不读磁盘。合计超过
/// 上限的留到恢复时逐个读、读完即释放：内存的峰值不随备份的总量增长。
const PRELOAD_MAX: u64 = 64 << 20;

/// 恢复标签时等待备份锁的最长时间。
///
/// 只在占用者是本进程启动的外部程序时等待（见 `Backups::lock_within`）：子进程在 fork 之后、
/// exec 之前持有锁文件的描述符，通常不到 1 毫秒，系统负载很高时测得超过 200 毫秒。取 5 秒
/// 作为上限，远高于测得的最长占用；目录由另一个 winc 进程使用时不等待。
const RESTORE_LOCK_WAIT: Duration = Duration::from_secs(5);

/// 移除并返回 `items` 中第一个满足 `wanted` 的元素；没有时返回 `None`。
fn take<T>(items: &mut Vec<T>, wanted: impl Fn(&T) -> bool) -> Option<T> {
    let index = items.iter().position(wanted)?;
    Some(items.remove(index))
}

impl App {
    /// 返回当前目录（没有打开目录时为空窗口）的备份位置。
    ///
    /// 目录改变时改为占用新目录的备份锁。没有备份目录，或另一个 winc 进程占用该目录时返回
    /// `None`，该目录暂不备份；之后每次到写备份的时刻再试一次，对方退出后由本进程接手。
    /// 加锁要建目录、打开锁文件，只在真正要写备份时调用。
    fn backups(&mut self) -> Option<Backups> {
        let backups = Backups::new(self.backup.root.as_deref()?, self.editor.root());
        match &self.backup.lock {
            Some((dir, held)) if dir == backups.dir() => {
                if held.is_none()
                    && let Some(lock) = backups.lock()
                {
                    self.adopt_lock((backups.dir().to_owned(), Some(lock)));
                }
            }
            _ => {
                let lock = (backups.dir().to_owned(), backups.lock());
                self.adopt_lock(lock);
            }
        }
        self.backup.lock.as_ref()?.1.as_ref()?;
        Some(backups)
    }

    /// 记录占用备份目录的锁；打开的目录没有取到锁（`lock.1` 为 `None`）时提示用户。
    ///
    /// 没打开目录的窗口共用一个「空窗口」的备份目录，那里取不到锁只是不备份未命名的新文件，
    /// 不提示：「目录已在另一个窗口中打开」的提示是错误的。
    fn adopt_lock(&mut self, lock: (PathBuf, Option<backup::Lock>)) {
        if lock.1.is_none() && self.editor.root().is_some() {
            self.notify(
                NoticeKind::Warning,
                winc_i18n::t!("workspace-backup-locked"),
            );
        }
        self.backup.lock = Some(lock);
    }

    /// 记录刚恢复的文档已有备份，不需要立即重写；对磁盘上的文件在此期间被修改过的文档，提示用户。
    pub(crate) fn adopt_restored(&mut self, restored: Restored) {
        if !self.can_restore_terminal() {
            for (_, document) in &restored.terminal_groups {
                if let Some(document) = document {
                    self.detach_terminal_editor_document(*document);
                }
            }
        } else if restored.terminal_groups.iter().any(|(_, id)| id.is_some()) {
            self.terminal.groups = restored
                .terminal_groups
                .into_iter()
                .map(|(share, editor)| {
                    let mut group = crate::app::terminal::groups::TermGroup::empty(share);
                    group.editor = editor;
                    group
                })
                .collect();
            self.terminal.group_at = 0;
            let panel = self.terminal.panel_groups().next().unwrap_or(0);
            self.terminal.panel_at = panel;
            self.sync_terminal_editor_visibility();
        }
        if let Some(lock) = restored.lock {
            self.adopt_lock(lock);
        }
        self.backup.incremental.pending.extend(restored.pending);
        for file in restored.skipped {
            self.warn_incremental_recovery(&file);
        }
        self.watch_document_dirs();
        let pages = (restored.pages.into_iter()).map(|(id, page)| (id, Some(page)));
        self.wait_for_pages(pages);
        for (id, file, moved) in restored.backups {
            let Some(doc) = self.editor.document(id) else {
                continue;
            };
            if doc.path.is_none()
                && moved.is_none()
                && let Some(name) = file.file_name()
            {
                let name = name.to_string_lossy().into_owned();
                self.backup.names.insert(id, name);
            }
            let revision = doc.revision;
            self.mark_written(id, file, revision, None);
            // 有路径的备份恢复成未命名文档后，下次写入自己的备份文件。
            if moved.is_some()
                && let Some(written) = self.backup.written.get_mut(&id)
            {
                written.source = moved;
            }
        }
        if !restored.conflicts.is_empty() {
            let names: Vec<String> = restored
                .conflicts
                .iter()
                .map(|n| winc_i18n::t!("workspace-quoted-name", name = n.as_str()))
                .collect();
            let names = names.join(winc_i18n::t!("workspace-list-separator"));
            self.notify(
                NoticeKind::Warning,
                winc_i18n::t!("workspace-disk-conflicts", names = names),
            );
        }
    }

    /// 记下文档 `id` 已按版本号 `revision` 备份到 `file`，同时记下文档此刻的路径（见
    /// [`Written`]）。
    fn mark_written(
        &mut self,
        id: DocumentId,
        file: PathBuf,
        revision: u64,
        header: Option<String>,
    ) {
        let doc = self.editor.document(id);
        let written = Written {
            file,
            source: doc.and_then(|d| d.path.clone()),
            revision: Some(revision),
            incremental: doc.is_some_and(Document::is_large),
            header,
        };
        self.backup.written.insert(id, written);
    }

    /// 返回要写的备份、要删除的备份文件，以及无需重写、原样保留的备份所属的文档。
    ///
    /// `mode` 为 [`BackupMode::Quit`] 时（退出、关闭窗口），内容没有修改的文档在光标位置、标签顺序等头部信息
    /// 变化时也重写；头部也相同时原样保留，不重写正文（正文可能很大，写入耗时与大小成正比）。
    fn backup_plan(&mut self, mode: BackupMode) -> BackupPlan {
        let mut writes = Vec::new();
        let mut removes = Vec::new();
        let mut unchanged = Vec::new();
        let Some(backups) = self.backups() else {
            return (writes, removes, unchanged);
        };

        let documents = self
            .editor
            .documents
            .iter()
            .chain(self.disk.loads.prefix_documents())
            .chain(self.backup.merged.values().map(|(_, doc)| doc.as_ref()));
        let mut open = HashSet::with_capacity(self.editor.documents.len());
        let selected =
            |id: &DocumentId| mode != BackupMode::Prefixes || self.backup.prefixes.contains(id);
        for (index, doc) in documents.enumerate() {
            let id = doc.id;
            open.insert(id);
            if !selected(&id) {
                continue;
            }
            // 只放弃已确认的版本。其他窗口退出前又产生的修改仍须备份。
            let discarded = self.closing.quit_requested
                && self
                    .closing
                    .approved
                    .contains(&(id, self.close_revision(doc)));
            if discarded || !Backups::wanted(doc) {
                // 超限或冲突时保留最后一份有效增量，明确放弃时才清除。
                if !discarded && doc.is_large() && doc.is_dirty() {
                    continue;
                }
                if let Some(old) = self.backup.written.remove(&id) {
                    removes.push((id, old.file));
                }
                continue;
            }
            let current =
                (self.backup.written.get(&id)).is_some_and(|w| w.current(doc, backups.dir()));
            if mode != BackupMode::Quit && current {
                continue;
            }
            let name = if doc.path.is_none() {
                self.backup
                    .names
                    .entry(id)
                    .or_insert_with(backup::untitled_name)
                    .as_str()
            } else {
                ""
            };
            let Some(mut snapshot) = backups.snapshot(doc, name, index) else {
                continue;
            };
            if doc.is_large() {
                // 每份增量独占一个文件。即使同一路径已有冲突快照或刚取得锁，也不能覆盖它。
                // 合入首段时原子替换原来的无路径备份，中止时只可能看到旧首段或新增量。
                snapshot.file = self
                    .backup
                    .written
                    .get(&id)
                    .filter(|w| w.file.parent() == Some(backups.dir()) && w.incremental)
                    .map_or_else(
                        || backups.dir().join(backup::untitled_name()),
                        |w| w.file.clone(),
                    );
            }
            // 路径变化（另存为、改名、切换目录）时，删除旧路径下的备份。
            if let Some(old) = self.backup.written.get(&id)
                && old.file != snapshot.file
            {
                removes.push((id, old.file.clone()));
            }
            let header = self
                .backup
                .written
                .get(&id)
                .and_then(|w| w.header.as_deref());
            if current && header == Some(snapshot.header()) {
                unchanged.push(id);
            } else {
                writes.push((id, doc.revision, snapshot));
            }
        }

        // 已关闭的标签：删除其备份，并清除名称记录。
        let closed: Vec<DocumentId> = self
            .backup
            .written
            .keys()
            .filter(|id| selected(id) && !open.contains(id))
            .copied()
            .collect();
        for id in closed {
            if let Some(old) = self.backup.written.remove(&id) {
                removes.push((id, old.file));
            }
            self.backup.names.remove(&id);
        }
        (writes, removes, unchanged)
    }

    /// 是否有待写或待删的备份。
    ///
    /// 每次事件之后都会调用，只比较版本号、文档路径和备份目录（见 [`Written::current`]），不加锁、
    /// 不碰磁盘。备份目录被另一个 winc 进程占用时同样按此判断：到了写的时刻 [`App::backup_plan`]
    /// 再试着加锁，取不到就什么也不写。
    pub(super) fn backup_pending(&self) -> bool {
        let Some(root) = self.backup.root.as_deref() else {
            return false;
        };
        let backups = Backups::new(root, self.editor.root());
        let mut tracked = 0;
        let mut documents = self
            .editor
            .documents
            .iter()
            .chain(self.disk.loads.prefix_documents())
            .chain(self.backup.merged.values().map(|(_, doc)| doc.as_ref()));
        let changed = documents.any(|doc| {
            let wanted = Backups::wanted(doc);
            if !wanted && self.backup.incremental.needs_warning(doc) {
                return true;
            }
            match self.backup.written.get(&doc.id) {
                None => wanted,
                Some(written) => {
                    tracked += 1;
                    if wanted {
                        !written.current(doc, backups.dir())
                    } else {
                        !doc.is_large() || !doc.is_dirty()
                    }
                }
            }
        });
        // 文档的标识各不相同：有备份的文档少于备份记录，说明已关闭标签的备份尚未删除。
        changed || tracked < self.backup.written.len()
    }

    /// 待写的备份里最大的那份内容的字节数（等多久再写按它算，见 [`backup_delay`]）。
    fn largest_pending_backup(&self) -> usize {
        self.editor
            .documents
            .iter()
            .filter(|doc| Backups::wanted(doc))
            .filter(|doc| {
                self.backup
                    .written
                    .get(&doc.id)
                    .is_none_or(|written| written.revision != Some(doc.revision))
            })
            .filter_map(|doc| doc.text().rope().map(|rope| rope.len_bytes()))
            .max()
            .unwrap_or(0)
    }

    /// 首次安排备份或重试时按待写内容的大小确定间隔，等待期间不再遍历文档计算大小。
    fn schedule_backup(&mut self, now: Instant) -> Instant {
        let due = now + backup_delay(self.largest_pending_backup());
        self.backup.due = Some(due);
        due
    }

    /// 事件循环空闲时调用：文档修改后等待一段时间（[`backup_delay`]，内容越大等待越久），再在后台
    /// 写备份。
    ///
    /// 返回下一次需要调用的时刻；无需再调用时返回 `None`。
    pub(crate) fn backup_tick(&mut self, now: Instant) -> Option<Instant> {
        self.collect_backups(false);
        // 已经提出退出请求时，备份已在退出流程中写好，不再改动。
        if self.closing.quit_requested {
            return None;
        }
        self.backup.expire_prefixes(&self.editor, now);
        if !self.backup_pending() {
            self.backup.due = None;
            self.backup.clear_prefix_schedule();
            return None;
        }
        // 后台仍在写上一批：写完时 `UserEvent::BackedUp` 唤醒界面，收下结果以后再来这里。
        if self.backup.job.is_some() {
            return None;
        }
        self.schedule_incremental(now);
        let due = self.backup.due.unwrap_or_else(|| self.schedule_backup(now));
        let mode = if now >= due {
            self.backup.due = None;
            BackupMode::Regular
        } else if let Some(prefix_due) = self.backup.prefix_due {
            if now < prefix_due {
                return Some(prefix_due.min(due));
            }
            BackupMode::Prefixes
        } else {
            return Some(due);
        };

        let (writes, removes, _) = self.backup_plan(mode);
        self.backup.clear_prefix_schedule();
        // 备份锁被其他实例占用时按原间隔重试，无需派发空任务再唤醒界面。
        if writes.is_empty() && removes.is_empty() {
            return Some(self.backup.due.unwrap_or_else(|| self.schedule_backup(now)));
        }
        for (id, revision, snapshot) in &writes {
            let header = Some(snapshot.header().to_owned());
            self.mark_written(*id, snapshot.file.clone(), *revision, header);
        }
        let (send, receive) = mpsc::channel();
        self.backup.job = Some(receive);
        self.spawn_then(UserEvent::BackedUp, move || {
            let _ = send.send(write_backups(writes, removes));
        });
        None
    }

    /// 收取后台写完的一批备份的结果；`wait` 为 `true` 时阻塞等待写完。
    ///
    /// 写入失败的文档下次重写，并在第一次失败时提示用户。
    pub(crate) fn collect_backups(&mut self, wait: bool) {
        let Some(job) = &self.backup.job else {
            return;
        };
        let failed = if wait {
            job.recv().ok()
        } else {
            match job.try_recv() {
                Ok(failed) => Some(failed),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => None,
            }
        };
        self.backup.job = None;
        self.backup_failed(failed.unwrap_or_default());
    }

    /// 处理写入失败的备份 `failed`：使这些文档的已写记录失效以便下次重写，并只在第一次失败时
    /// 提示用户。
    fn backup_failed(&mut self, failed: Vec<(DocumentId, String)>) {
        let Some((_, reason)) = failed.first().cloned() else {
            return;
        };
        for (id, _) in &failed {
            // 未命名文档和增量独占备份文件。原子替换失败后旧文件仍在，不能在撤销或放弃后遗留。
            if let Some(written) = self.backup.written.get_mut(id)
                && (written.source.is_none() || written.incremental)
            {
                written.revision = None;
            } else {
                self.backup.written.remove(id);
            }
        }
        if !self.backup.warned {
            self.backup.warned = true;
            self.notify(
                NoticeKind::Error,
                winc_i18n::t!("workspace-backup-failed", error = reason.to_string()),
            );
        }
    }

    /// 文档 `doc` 退出时是否会写进备份、不必询问：开着热退出，文档可以备份，且之前已为它写过
    /// 备份（备份目录可用，写入没有失败）。
    ///
    /// 只看内存里的状态，不碰磁盘；每处理完一批事件都调用。
    pub(crate) fn kept_on_quit(&self, doc: &winc_editor::Document) -> bool {
        self.config.hot_exit != Some(false)
            && !doc.is_large()
            && Backups::wanted(doc)
            && self
                .backup
                .written
                .get(&doc.id)
                .is_some_and(|w| w.revision.is_some())
    }

    /// 退出前备份全部未保存的内容：等待后台正在写的一批完成，再同步写入内容或头部有变化的文档
    /// （见 [`App::backup_plan`]）。
    ///
    /// 返回已备份、退出时无需再询问的文档。没有备份目录，或关闭了热退出时返回空集合，
    /// 所有未保存的文档仍然询问。
    pub(super) fn back_up_for_quit(&mut self) -> HashSet<DocumentId> {
        self.collect_backups(true);
        if self.config.hot_exit == Some(false) {
            self.backup.kept = Some(HashSet::new());
            return HashSet::new();
        }
        self.backup.expire_prefixes(&self.editor, Instant::now());
        let (writes, removes, unchanged) = self.backup_plan(BackupMode::Quit);
        let mut done: HashSet<DocumentId> = unchanged.into_iter().collect();
        let mut failed = Vec::new();
        for (id, revision, snapshot) in writes {
            match snapshot.write() {
                Ok(()) => {
                    done.insert(id);
                    let header = Some(snapshot.header().to_owned());
                    self.mark_written(id, snapshot.file, revision, header);
                }
                Err(e) => failed.push((id, e.to_string())),
            }
        }
        let wrote: Vec<&Path> = self
            .backup
            .written
            .values()
            .map(|w| w.file.as_path())
            .collect();
        remove_stale(removes, &wrote, &failed);
        self.backup_failed(failed);
        // 首段和增量仅用于意外中止后的恢复。正常退出时整份文件仍须保存或明确放弃。
        done.retain(|id| !self.backup.written.get(id).is_some_and(|w| w.incremental));
        for (_, draft) in self.backup.merged.values() {
            done.remove(&draft.id);
        }
        self.backup.kept = Some(done.clone());
        done
    }

    /// 这次关闭不为任何文档留备份：清除上一次退出（已被取消）记下的 `kept`，否则放弃了的
    /// 修改仍留在备份里，下次被恢复出来。
    pub(super) fn keep_no_backups(&mut self) {
        self.backup.kept = None;
    }

    /// 确认退出时调用（询问过的文档都已保存或放弃）：删除除 `kept` 之外的所有备份。
    ///
    /// `kept` 中的备份留到下次启动时恢复。
    pub(super) fn quit_backups(&mut self) {
        // 无目录窗口可能未经热退出备份而直接关闭，先等在途的原子改名完成再删。
        self.collect_backups(true);
        // 已确认保存或放弃，不能在 prepare_exit 时再把内存里的旧片段写回去。
        self.backup.merged.clear();
        self.backup.clear_prefix_schedule();
        let kept = self.backup.kept.take().unwrap_or_default();
        let gone: Vec<DocumentId> = self
            .backup
            .written
            .keys()
            .filter(|id| !kept.contains(id))
            .copied()
            .collect();
        for id in gone {
            if let Some(old) = self.backup.written.remove(&id) {
                let _ = backup::remove(&old.file);
            }
        }
    }

    /// 立即删除已关闭的文档的备份，在放开备份目录的锁之前调用：重新打开该目录时不恢复放弃了的
    /// 修改。仍打开的文档的备份保留。
    pub(super) fn drop_closed_backups(&mut self) {
        self.collect_backups(true);
        let editor = &self.editor;
        let gone = (self.backup.written).extract_if(|id, _| editor.document(*id).is_none());
        for (id, old) in gone {
            self.backup.names.remove(&id);
            let _ = backup::remove(&old.file);
        }
    }

    /// 把已写好的备份交给磁盘保管，同时放开备份目录的锁。
    ///
    /// 本进程不再记着这些备份，之后关闭标签时不会删除，以后打开该目录时由 `restore_prepared` 读回；
    /// 锁放开以后，在本进程中重新打开该目录时也能再取到锁。在已记下现场、准备关闭所有标签时
    /// 调用（切换目录或在 macOS 上关闭窗口）。
    pub(super) fn leave_backups_on_disk(&mut self) {
        self.collect_backups(true);
        self.backup.written.clear();
        self.backup.incremental = Default::default();
        self.backup.names.clear();
        self.backup.merged.clear();
        self.backup.clear_prefix_schedule();
        self.backup.kept = None;
        self.backup.due = None;
        self.release_folder_lock();
    }

    /// 放开目录的备份锁。
    ///
    /// 关闭目录、关闭窗口时调用。如果保留锁，之后在本窗口重新打开该目录时自己的锁就无法取得
    /// （`flock` 在同一个进程里也互斥），会提示「已在另一个 winc 窗口中打开」，上次的备份也
    /// 不恢复。
    pub(in crate::app) fn release_folder_lock(&mut self) {
        self.backup.lock = None;
    }

    /// 返回 `doc` 在现场中的记录方式；不需要记录时返回 `None`。
    ///
    /// 有路径的文档记录路径（文件已不在磁盘上但仍有未保存内容的也记录）；从未保存过的新文档
    /// 只有存在备份时才记录为未命名标签。文件页面标签记录所示文件的路径，页面另记在
    /// [`Session::page_tabs`] 中。
    pub(in crate::app) fn session_tab(&self, doc: &winc_editor::Document) -> Option<Tab> {
        self.session_tab_with(doc, |path| winc_backend::fs::is_file(path))
    }

    /// 同 [`Self::session_tab`]，由 `exists` 判断本机文件是否在磁盘上。
    pub(in crate::app) fn session_tab_with(
        &self,
        doc: &winc_editor::Document,
        exists: impl FnOnce(&Path) -> bool,
    ) -> Option<Tab> {
        if doc.terminal {
            return None;
        }
        let backed_up = self
            .backup
            .written
            .get(&doc.id)
            .is_some_and(|w| w.revision.is_some());
        if !backed_up && !self.editor.has_tab(doc.id) {
            return None;
        }
        let page_file = self.plugin_page_file(doc.id).map(Path::to_path_buf);
        match doc.path.as_ref().or(page_file.as_ref()) {
            // 文件在远端主机上时无法在界面线程判断是否存在，保留标签。
            Some(path) if backed_up || winc_backend::is_remote(path) || exists(path) => {
                Some(Tab::File(path.clone()))
            }
            Some(_) => None,
            None if backed_up => self.backup.names.get(&doc.id).cloned().map(Tab::Untitled),
            None => None,
        }
    }
}

/// 先写入 `writes` 中的备份，再删除 `removes` 中过时的备份文件（见 [`remove_stale`]），返回
/// 写入失败的文档及原因。
///
/// 先写后删：路径变化（另存为、改名）的文档在两步之间中止时，新旧两份备份都保留在磁盘上。
/// 在后台线程中调用。
fn write_backups(
    writes: Vec<(DocumentId, u64, Snapshot)>,
    removes: Vec<(DocumentId, PathBuf)>,
) -> Vec<(DocumentId, String)> {
    let failed: Vec<(DocumentId, String)> = writes
        .iter()
        .filter_map(|(id, _, snapshot)| snapshot.write().err().map(|e| (*id, e.to_string())))
        .collect();
    let wrote: Vec<&Path> = writes.iter().map(|(_, _, s)| s.file.as_path()).collect();
    remove_stale(removes, &wrote, &failed);
    failed
}

/// 删除过时的备份文件 `removes`，跳过以下两种：
///
/// - 文件就是刚写的备份之一（`wrote`）：关闭的标签和新打开的标签对应同一个
///   文件时，删掉的是新写的备份。
/// - 所属文档这一次写新备份失败（`failed`）：旧备份是该文档仅有的备份。
fn remove_stale(
    removes: Vec<(DocumentId, PathBuf)>,
    wrote: &[&Path],
    failed: &[(DocumentId, String)],
) {
    for (id, file) in removes {
        if wrote.contains(&file.as_path()) || failed.iter().any(|(f, _)| *f == id) {
            continue;
        }
        let _ = backup::remove(&file);
    }
}

#[cfg(test)]
mod tests;
