//! 未保存内容的备份：退出时无需逐个询问是否保存，下次启动时原样恢复；进程异常中止后也能找回。
//!
//! 每个目录（没有打开目录时为「空窗口」）的备份放在一个子目录里，每个文档一个文件：第一行是
//! `MAGIC` 前缀加一行 JSON 头（对应的文件、磁盘文件的修改时间、选区、标签序号、保存用的编码、
//! 行尾和选择的语言），其后是普通文档的完整 UTF-8 正文（版本 1），或大文件的增量记录（版本 2）。
//! 同一目录被两个 winc 实例打开时，只有
//! 先启动的实例读取、写入、删除该目录的备份，即同一时刻只允许一个实例处理同一目录
//! （[`Backups::lock`]）。

#![allow(
    clippy::disallowed_methods,
    reason = "只访问本机：备份保存在本机的数据目录中"
)]

use std::fs;
use std::io::{self, BufRead, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use winc_backend::fs::Stamp;

use ropey::Rope;
use winc_config::Json;
use winc_core::Selection;
use winc_core::text::LineEnding;

use crate::document::large::recovery::{Delta, MAX_BODY};
use crate::{Content, Document, Editor, Encoding, LoadedFile, Opened};

/// 两种正文使用不同版本，旧程序不会把增量片段误读成完整的文本。
const MAGIC: &str = "winc-backup 1 ";
const INCREMENTAL: &str = "winc-backup 2 ";
/// 第一行（[`MAGIC`] 加 JSON 头）最多读多少字节（64 KiB）：头里只有路径和几个数，读到该长度
/// 还没有换行的不是备份，不必把整个文件读进来。
const HEADER_LIMIT: u64 = 64 << 10;

/// 一个目录对应的备份集合，即存放这些备份的子目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backups {
    dir: PathBuf,
}

/// 对一个目录的备份的独占锁。
///
/// 由 [`Backups::lock`] 或 [`Backups::lock_within`] 取得。`Lock` 被丢弃、进程退出或异常
/// 中止时，系统自动释放该锁。
#[derive(Debug)]
pub struct Lock {
    /// 持有锁的文件句柄；关闭它即释放锁。
    _file: fs::File,
    /// 锁文件的路径，记在 [`HELD`] 中。
    path: PathBuf,
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Ok(mut held) = HELD.lock() {
            held.retain(|path| *path != self.path);
        }
    }
}

/// 本进程当前持有的各把锁的锁文件路径。
///
/// 取不到锁时据此分辨占用者：锁文件中记着本进程的编号、而这里没有该路径时，占用者是本进程
/// 启动的外部程序（见 [`Backups::lock_within`]）。
static HELD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// 待写出的备份：记录取快照那一刻的内容（rope 以共享方式持有，不复制），可以交给其他线程写出。
pub struct Snapshot {
    /// 备份文件的完整路径。
    pub file: PathBuf,
    /// 第一行的 JSON 头（不含 [`MAGIC`] 前缀和换行符）。
    header: String,
    /// 取快照时的文档内容。
    body: Body,
}

enum Body {
    Text(Rope),
    Incremental(Delta),
}

/// 从磁盘读回的备份文件的头；正文要用时才读（[`Backup::text`]）。
///
/// 普通备份不限大小：启动时把所有备份的正文一起读进来，几份大的未保存内容加起来就是启动时的内存
/// 峰值。恢复时逐个读取，每恢复一个就释放它的正文，峰值只是最大的备份占用的内存。
#[derive(Debug, Clone, PartialEq)]
pub struct Backup {
    /// 备份文件的完整路径。
    pub file: PathBuf,
    /// 对应的文件；未命名的新文件为 `None`。
    pub path: Option<PathBuf>,
    /// 正文在文件里从第几个字节开始（第一行之后）。
    body: u64,
    /// 增量备份头的校验值。加载任务读正文时复核，不能拼接不同快照的头和片段表。
    incremental: Option<u64>,
    /// 写备份时磁盘文件的修改时间。
    pub mtime: Option<Stamp>,
    /// 备份时的选区，恢复后光标回到原处。
    pub selection: Selection,
    /// 备份时的标签序号（从 0 起）；备份头中缺失时为 `usize::MAX`。
    pub tab: usize,
    /// 备份时文档是否处于冲突中（磁盘文件已被其他程序修改，用户还没选择保留哪一边）。
    ///
    /// 冲突时记下的修改时间已是对方写入后的时间，单靠修改时间看不出冲突，因此另外记下：否则
    /// 退出或异常中止后再打开，冲突就不见了，保存会覆盖对方的修改而不提示用户。
    pub conflict: bool,
    /// 备份时保存用的编码；备份头中缺失或不认识时为 `None`，恢复时沿用打开文件时识别出的编码。
    ///
    /// 正文一律按 UTF-8 存放，编码只在保存时用到。不记下时，磁盘上的文件已被删除（恢复成只带
    /// 路径的标签）、或用户按别的编码重新打开过的文件，恢复后保存会改用 UTF-8 或识别出的编码。
    pub encoding: Option<Encoding>,
    /// 备份时新输入的换行使用的行尾；缺失时为 `None`，沿用打开文件时识别出的行尾。
    pub line_ending: Option<LineEnding>,
    /// 备份时指定的语言标识。恢复时由窗口查找对应的语言。
    pub language: Option<Box<str>>,
}

impl Backups {
    /// 创建 `folder` 目录对应的备份集合，备份放在 `root` 下；`folder` 为 `None` 表示没有
    /// 打开目录的窗口。
    ///
    /// 子目录名是 `folder` 路径的 FNV-1a 哈希（16 位十六进制），空窗口使用 `empty`。
    pub fn new(root: &Path, folder: Option<&Path>) -> Backups {
        let key = folder.map_or_else(|| "empty".to_owned(), folder_key);
        Backups {
            dir: root.join(key),
        }
    }

    /// 返回备份所在的目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 独占该目录的备份；另一个 winc 实例已经占用，或无法创建锁文件时返回 `None`。
    ///
    /// 同一时刻只允许一个实例处理同一目录，否则后启动的实例会把先启动的实例仍在使用的备份当作
    /// 遗留内容恢复并删除。加锁对象是目录旁边的 `<目录>.lock` 文件，使用建议锁且不删除该文件
    /// （否则两个进程可能各锁一个文件）；文件系统不支持建议锁时视为加锁成功。取到锁后写入本进程
    /// 的编号，供 [`Self::lock_within`] 分辨占用者；写入失败不影响加锁。
    pub fn lock(&self) -> Option<Lock> {
        let path = self.lock_path();
        if let Some(root) = path.parent() {
            fs::create_dir_all(root).ok()?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .ok()?;
        match file.try_lock() {
            Err(fs::TryLockError::WouldBlock) => None,
            Ok(()) | Err(fs::TryLockError::Error(_)) => {
                let _ = file.set_len(0);
                let _ = file.write_all(std::process::id().to_string().as_bytes());
                if let Ok(mut held) = HELD.lock() {
                    held.push(path.clone());
                }
                Some(Lock { _file: file, path })
            }
        }
    }

    /// 同 [`Self::lock`]，占用者是本进程启动的外部程序时每隔 5 ms 重试，最多等待 `wait`。
    ///
    /// 本进程启动外部程序时，子进程在 fork 之后、exec 之前继承锁文件的描述符；本进程此时放开
    /// 锁，建议锁仍由子进程占用到 exec 为止。这一占用很快结束，重试到取到锁；占用者是另一个
    /// winc 实例时不等待，立即返回 `None`。
    pub fn lock_within(&self, wait: std::time::Duration) -> Option<Lock> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            if let Some(lock) = self.lock() {
                return Some(lock);
            }
            if !self.held_by_own_child() || std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// 返回锁文件的路径。
    fn lock_path(&self) -> PathBuf {
        self.dir.with_extension("lock")
    }

    /// 锁的占用者是否为本进程启动的外部程序：锁文件中记着本进程的编号，而本进程没有持有它。
    ///
    /// 只有 Unix 上子进程会继承建议锁，其他平台总是返回 `false`。
    fn held_by_own_child(&self) -> bool {
        if !cfg!(unix) {
            return false;
        }
        let path = self.lock_path();
        let ours =
            fs::read_to_string(&path).is_ok_and(|pid| pid.trim().parse() == Ok(std::process::id()));
        ours && HELD.lock().is_ok_and(|held| !held.contains(&path))
    }

    /// 返回 `doc` 的备份文件路径。
    ///
    /// 有路径的文档按路径的哈希命名，路径变化（另存为、改名）后对应另一份备份；未命名的
    /// 文档使用 `untitled` 给出的名字，通常来自 [`untitled_name`]。
    pub fn file_for(&self, doc: &Document, untitled: &str) -> PathBuf {
        match &doc.path {
            Some(path) => self.dir.join(format!("{:016x}", hash(path))),
            None => self.dir.join(untitled),
        }
    }

    /// 文档是否依赖原文件做增量备份。即使暂时超出预算或有冲突，旧备份也应保留。
    pub fn incremental(doc: &Document) -> bool {
        matches!(doc.text(), Content::Large(text) if text.supports_incremental())
            && doc
                .path
                .as_deref()
                .is_some_and(|path| path.is_absolute() && !winc_backend::is_remote(path))
    }

    /// 是否需要备份。普通文档备份完整正文，大文件限于可验证原文件的有界增量。
    /// 每帧都可能调用，只检查内存中的状态，不读取原文件或遍历片段表。
    pub fn wanted(doc: &Document) -> bool {
        doc.was_dirty()
            && doc.text_editable()
            && doc.title.is_none()
            && doc.recovery.is_none()
            && match doc.text() {
                Content::Rope(_) => true,
                Content::Large(text) => {
                    Self::incremental(doc)
                        && !doc.in_provisional()
                        && !doc.in_conflict()
                        && !doc.is_deleted_on_disk()
                        && text.within_recovery_budget(doc)
                }
            }
    }

    /// 取 `doc` 当前内容的快照；`tab` 是文档当前的标签序号（从 0 起）。
    ///
    /// 不需要备份时返回 `None`，条件见 [`Backups::wanted`]。
    pub fn snapshot(&self, doc: &Document, untitled: &str, tab: usize) -> Option<Snapshot> {
        if !Backups::wanted(doc) {
            return None;
        }
        // 临时编辑（就地重命名）期间备份开始前的内容，光标换算到其中：临时修改在结束时撤回或另行
        // 记录。
        let body = match doc.text() {
            Content::Rope(_) => Body::Text(doc.rope_before_provisional()?),
            Content::Large(text) => Body::Incremental(text.delta(doc)?),
        };
        let selection = doc.selection_before_provisional();

        let mut fields = vec![
            ("anchor".to_owned(), number(selection.anchor)),
            ("head".to_owned(), number(selection.head)),
            ("tab".to_owned(), number(tab)),
        ];
        if let Some(path) = &doc.path {
            fields.push(("path".to_owned(), winc_config::files::tab_path_json(path)));
        }
        // 纪元之前的修改时间不记录：读取时只接受非负的秒数。
        if let Some(stamp) = doc.disk_mtime().filter(|stamp| stamp.secs >= 0) {
            let mtime = vec![
                Json::Number(stamp.secs as f64),
                Json::Number(f64::from(stamp.nanos)),
            ];
            fields.push(("mtime".to_owned(), Json::Array(mtime)));
        }
        if doc.in_conflict() {
            fields.push(("conflict".to_owned(), Json::Bool(true)));
        }
        if let Some(key) = doc.encoding.key() {
            fields.push(("encoding".to_owned(), Json::String(key.to_owned())));
        }
        let eol = match doc.line_ending {
            LineEnding::Lf => "lf",
            LineEnding::CrLf => "crlf",
            LineEnding::Cr => "cr",
        };
        fields.push(("eol".to_owned(), Json::String(eol.to_owned())));
        let language = doc
            .chosen_language()
            .map(|language| language.id)
            .or(doc.restored_language.as_deref());
        if let Some(id) = language {
            fields.push(("language".to_owned(), Json::String(id.to_owned())));
        }
        let header = Json::Object(fields.into_iter().collect()).compact();

        Some(Snapshot {
            file: self.file_for(doc, untitled),
            header,
            body,
        })
    }

    /// 读出该目录中的全部备份（只读头，正文见 [`Backup::text`]），按备份时的标签序号排序
    /// （序号相同时按文件路径）。
    ///
    /// 无法读取或头的格式不对的文件被跳过，遗留的 `.tmp` 临时文件会被删除。调用前必须已独占
    /// 该目录（[`Backups::lock`]）。
    pub fn read_all(&self) -> Vec<Backup> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut backups: Vec<Backup> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            // 写到一半断电留下的临时文件不是备份：其内容可能不完整，恢复它会覆盖完好的备份。
            // 该目录已被本实例独占，没有其他写入者，遗留的临时文件可以全部删除。
            .filter(|e| {
                let tmp = e.path().extension().is_some_and(|x| x == "tmp");
                if tmp {
                    let _ = fs::remove_file(e.path());
                }
                !tmp
            })
            .filter_map(|e| read_header(&e.path()))
            .collect();
        backups.sort_by(|a, b| a.tab.cmp(&b.tab).then_with(|| a.file.cmp(&b.file)));
        backups
    }
}

impl Backup {
    /// 增量备份必须连同原文件恢复，见 [`Editor::restore_pending_backup`]。
    pub fn is_incremental(&self) -> bool {
        self.incremental.is_some()
    }

    /// 后台加载时再次读取同一快照，限制包括头和校验值在内的总字节数。
    pub(crate) fn read_incremental(&self) -> Option<Vec<u8>> {
        let header = self.incremental?;
        let mut file = fs::File::open(&self.file).ok()?;
        let len = file.metadata().ok()?.len().checked_sub(self.body)?;
        if len > MAX_BODY as u64 {
            return None;
        }
        let mut first = vec![0; self.body as usize];
        file.read_exact(&mut first).ok()?;
        let mut hash = winc_core::hash::Fnv::new();
        hash.write(&first);
        if hash.finish() != header {
            return None;
        }
        let mut body = vec![0; len as usize];
        file.read_exact(&mut body).ok()?;
        let (payload, check) = body.split_last_chunk::<8>()?;
        hash.write(payload);
        if hash.finish() != u64::from_le_bytes(*check) || file.read(&mut [0]).ok()? != 0 {
            return None;
        }
        body.truncate(body.len() - 8);
        Some(body)
    }

    /// 读出普通备份的正文。
    ///
    /// # Errors
    ///
    /// 增量备份返回 `InvalidData`。文件读不了或正文不是 UTF-8 时返回对应的 I/O 错误。
    pub fn text(&self) -> io::Result<String> {
        if self.is_incremental() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut file = fs::File::open(&self.file)?;
        let len = file.metadata()?.len().saturating_sub(self.body);
        file.seek(io::SeekFrom::Start(self.body))?;
        let mut text = String::with_capacity(usize::try_from(len).unwrap_or(0));
        file.read_to_string(&mut text)?;
        Ok(text)
    }
}

/// 恢复一个备份要从磁盘读的内容，由 [`Backup::read`] 读好，交给
/// [`Editor::restore_backup_with`]。
pub struct BackupRead {
    /// 备份的正文。
    text: String,
    /// 对应的文件规范化后的路径和现在的内容；未命名的备份、文件已不存在时为 `None`。
    file: Option<(PathBuf, Opened)>,
}

impl Backup {
    /// 读出恢复这个备份要用的内容：正文，和对应的文件现在的内容。
    ///
    /// 耗时与两个文件的大小成正比，界面线程上交给后台线程调用。
    ///
    /// # Errors
    ///
    /// 同 [`Backup::text`]；这时不读对应的文件。
    pub fn read(&self) -> io::Result<BackupRead> {
        let text = self.text()?;
        let file = (self.path.as_deref()).filter(|path| winc_backend::fs::exists(path));
        let file = file.map(|path| {
            let path = crate::canonical_path(path);
            let opened = Document::read(&path, false, None, None);
            (path, opened)
        });
        Ok(BackupRead { text, file })
    }
}

impl Snapshot {
    /// 第一行的 JSON 头：光标位置、标签序号、对应的文件等，不含正文。
    pub fn header(&self) -> &str {
        &self.header
    }

    /// 写入磁盘：先在同一目录下新建临时文件并写入（不覆盖已有文件），同步到磁盘后再改名覆盖
    /// 目标文件。
    ///
    /// 写入过程中断电不会损坏原有的备份。
    ///
    /// # Errors
    ///
    /// 创建目录、写临时文件、同步或改名失败时返回对应的 `std::io::Error`。
    pub fn write(&self) -> io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let dir = self.file.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .file
            .with_extension(format!("{:x}-{n:x}.tmp", std::process::id()));

        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        // 备份可能来自只有本人可读的文件，不让其他用户读到。
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // 只清理本次成功创建的临时文件，不能删除已存在的同名文件。
        let file = options.open(&tmp)?;
        let result = (|| {
            let mut out = io::BufWriter::with_capacity(1 << 20, file);
            let magic = match &self.body {
                Body::Text(_) => MAGIC,
                Body::Incremental(_) => INCREMENTAL,
            };
            let first = format!("{magic}{}\n", self.header);
            if first.len() as u64 > HEADER_LIMIT {
                return Err(io::ErrorKind::InvalidData.into());
            }
            out.write_all(first.as_bytes())?;
            match &self.body {
                Body::Text(rope) => {
                    for chunk in rope.chunks() {
                        out.write_all(chunk.as_bytes())?;
                    }
                }
                Body::Incremental(delta) => delta.write(&mut out, first.as_bytes())?,
            }
            let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
            // 只保证内容先于改名落盘（`winc_config::files::sync_file`），不等磁盘清空写缓存：
            // 备份在编辑的间隙反复写，断电时最多丢失最近这一次。
            winc_config::files::sync_file(&file)?;
            winc_config::files::replace_file(&tmp, &self.file)?;
            crate::document::sync_dir(dir);
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

/// 删除备份文件（文档已保存、已放弃或已关闭），所在目录变空时一并删除目录。
///
/// 文件原本就不存在时同样返回成功。
///
/// # Errors
///
/// 删除文件或目录失败时返回对应的 `std::io::Error`。
pub fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if let Some(dir) = file.parent() {
        // 目录内还有其他备份时 `remove_dir` 会失败，这里需要的正是该行为，因此忽略错误。
        let _ = fs::remove_dir(dir);
    }
    Ok(())
}

/// 为未命名的文档生成备份文件名。
///
/// 名字由时间（纳秒）、进程号和计数组成，同一目录中不会与已有的备份重名。
pub fn untitled_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("untitled-{now:x}-{:x}-{n:x}", std::process::id())
}

impl Document {
    /// 加载任务将尝试恢复此标签的增量备份。此时不能另行编辑首段或清理备份。
    pub fn recovery_pending(&self) -> bool {
        self.recovery.is_some() && self.is_pending()
    }

    /// 已加载，但原文件或增量备份未通过校验。备份仍保留在磁盘。
    pub fn recovery_failed(&self) -> bool {
        self.recovery.is_some() && !self.is_pending()
    }
}

impl Editor {
    /// 把增量备份挂接到未读标签。备份记录的是原文档路径，不在前台解析路径或读正文。
    /// 由 [`crate::LoadJob::run`] 在后台随索引一并恢复，失败见 [`Document::recovery_failed`]。
    pub fn restore_pending_backup(&mut self, backup: &Backup) -> Option<usize> {
        let path = backup.path.as_deref()?;
        if !backup.is_incremental()
            || backup.conflict
            || backup.mtime.is_none()
            || !backup
                .encoding
                .is_some_and(crate::encoding::large_reopen_encoding)
            || backup.line_ending.is_none()
            || !path.is_absolute()
            || winc_backend::is_remote(path)
        {
            return None;
        }
        let index = self.pending_at(path.to_path_buf(), None);
        let doc = &mut self.documents[index];
        if !doc.is_pending() || doc.recovery.is_some() {
            return None;
        }
        doc.recovery = Some(std::sync::Arc::new(backup.clone()));
        Some(self.bring(index))
    }

    /// 按恢复后的正文设置书签、断点和折叠，保留恢复期间新设的标记。未读取的标签在读取时取用。
    pub fn restore_annotations(&mut self, bookmarks: crate::BookmarkMap, folds: crate::FoldMap) {
        self.bookmarks = bookmarks;
        self.folds = folds;
        for doc in &mut self.documents {
            if doc.is_pending() {
                continue;
            }
            if doc.bookmarks().is_empty() {
                crate::adopt_bookmarks(&mut self.bookmarks, doc);
            }
            if doc.folds().is_empty() {
                crate::adopt_folds(&mut self.folds, doc, self.tab_width);
            }
        }
    }

    /// 把一个备份恢复为标签，返回（标签序号，是否冲突）。
    ///
    /// 对应的文件已打开时恢复到该标签；没有打开但磁盘上存在时先打开它；磁盘上已不存在时创建一个
    /// 只带路径的标签；未命名的备份新建一个标签。冲突指备份之后磁盘上的文件被其他程序修改过。
    /// 文件无法打开或只读时内容放进新的未命名标签；备份的正文读不出来时返回 `None`，备份文件
    /// 保留不变。增量备份校验失败时也返回 `None`，只交付磁盘原文或错误占位标签。
    /// 读磁盘就在调用的线程上进行，异步恢复见 [`Editor::restore_backup_with`] 和
    /// [`Editor::restore_pending_backup`]。
    pub fn restore_backup(&mut self, backup: &Backup) -> Option<(usize, bool)> {
        if backup.is_incremental() {
            let index = self.restore_pending_backup(backup)?;
            return (self.load(index) && !self.documents[index].recovery_failed())
                .then_some((index, false));
        }
        // 读完这一个备份就恢复、释放，不和其他备份的内容同时留在内存里。
        let read = backup.read().ok()?;
        Some(self.restore_backup_with(backup, read))
    }

    /// 同 [`Editor::restore_backup`]，用已经读好的 `read`，不访问备份和对应的文件。
    pub fn restore_backup_with(&mut self, backup: &Backup, read: BackupRead) -> (usize, bool) {
        let BackupRead { text, file } = read;
        let (index, has_disk_baseline) = match (&backup.path, file) {
            (Some(path), Some((canonical, opened))) => {
                let index = self.open_tab(path);
                let doc = &self.documents[index];
                // 读的时候按默认的方式读；标签要按别的方式读（用户选了编码等）时就地重读。
                let plain =
                    !doc.reads_as_text() && !doc.reads_as_hex() && doc.chosen_encoding().is_none();
                if plain {
                    let (id, encoding) = (doc.id, None);
                    // 后台读时按规范化的路径记下；经符号链接打开的目录中，标签用链接下的写法。
                    let links = self.workspace.as_ref().map(crate::Workspace::links);
                    let path = links.and_then(|links| links.logical(&canonical));
                    // 已经读过的标签保留原样，读到的内容不用。
                    self.finish_load(LoadedFile {
                        id,
                        path: path.unwrap_or(canonical),
                        opened,
                        encoding,
                        new: false,
                        recovery: None,
                        recovered: false,
                    });
                }
                // 读好之后文件换了位置（规范化的路径变了）时标签仍未读取：就地读。
                self.load(index);
                (Some(index), true)
            }
            (Some(path), None) => {
                let id = self.allocate_id();
                let doc = Document::missing(id, path.clone(), backup.mtime);
                (Some(self.insert_tab(doc)), false)
            }
            (None, _) => (None, false),
        };

        // 几个备份的路径可能经符号链接指向同一个标签，已恢复的修改不覆盖。
        if let Some(index) = index
            && !self.documents[index].is_dirty()
        {
            let doc = &mut self.documents[index];
            let restored = if has_disk_baseline {
                doc.restore_unsaved(&text, backup.mtime, backup.selection, backup.conflict)
            } else {
                doc.restore_draft(&text, backup.selection, backup.conflict)
            };
            if let Some(conflict) = restored {
                self.restore_format(index, backup);
                return (index, conflict);
            }
        }

        let index = self.new_untitled();
        self.documents[index].restore_draft(&text, backup.selection, false);
        self.restore_format(index, backup);
        (index, false)
    }

    pub(super) fn finish_incremental_recovery(&mut self, index: usize, backup: &Backup) {
        use winc_core::text::Lines;
        let doc = &mut self.documents[index];
        doc.history.mark_unsaved();
        doc.recovered_incremental = true;
        doc.selection = backup.selection.clamped(doc.text().end_pos());
        self.restore_format(index, backup);
    }

    /// 恢复编码和行尾，再以备份中选定的语言确定 Markdown 草稿的初始视图。
    fn restore_format(&mut self, index: usize, backup: &Backup) {
        let doc = &mut self.documents[index];
        let associations = self.file_associations.as_deref();
        if let Some(encoding) = backup.encoding {
            // 只看预览期间文档暂时只读，设置编码时临时解除。
            let editable = doc.text_editable();
            let readonly = std::mem::replace(&mut doc.readonly, !editable);
            doc.set_save_encoding(encoding);
            doc.readonly = readonly;
        }
        if let Some(line_ending) = backup.line_ending {
            doc.line_ending = line_ending;
        }
        if let Some(id) = backup.language.as_deref() {
            let language =
                associations.map_or_else(|| winc_syntax::by_id(id), |types| types.by_id(id));
            if let Some(language) = language {
                doc.choose_window_language(language, associations);
            } else {
                doc.restored_language = backup.language.clone();
            }
        }
        if doc.preview_kind() == Some(crate::PreviewKind::Markdown) {
            self.apply_default_preview(index);
        }
    }
}

/// 读取备份文件的头（第一行）；无法读取或头的格式不对时返回 `None`。
fn read_header(file: &Path) -> Option<Backup> {
    let mut first = Vec::new();
    io::BufReader::new(fs::File::open(file).ok()?.take(HEADER_LIMIT))
        .read_until(b'\n', &mut first)
        .ok()?;
    let line = std::str::from_utf8(first.strip_suffix(b"\n")?).ok()?;
    let (json, incremental) = match line.strip_prefix(INCREMENTAL) {
        Some(json) => (json, Some(winc_core::hash::fnv(first.iter().copied()))),
        None => (line.strip_prefix(MAGIC)?, None),
    };
    let header = Json::parse(json)?;
    let header = header.as_object()?;

    let count = |key: &str| -> Option<usize> {
        header
            .get(key)?
            .as_number()
            .filter(|n| *n >= 0.0 && n.fract() == 0.0)
            .map(|n| n as usize)
    };
    let mtime = header.get("mtime").and_then(Json::as_array).and_then(|t| {
        let secs = t.first()?.as_number()?;
        let nanos = t.get(1)?.as_number()?;
        // 损坏的头（数值过大、为负或 NaN）不能引发 panic：备份在每次启动时读取，panic 会使
        // 程序一直无法启动。
        if !(0.0..=i64::MAX as f64).contains(&secs) || !(0.0..1e9).contains(&nanos) {
            return None;
        }
        Some(Stamp {
            secs: secs as i64,
            nanos: nanos as u32,
        })
    });

    Some(Backup {
        file: file.to_path_buf(),
        path: header
            .get("path")
            .and_then(winc_config::files::read_tab_path),
        body: first.len() as u64,
        incremental,
        mtime,
        selection: Selection::new(count("anchor")?, count("head")?),
        tab: count("tab").unwrap_or(usize::MAX),
        conflict: header
            .get("conflict")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        encoding: header
            .get("encoding")
            .and_then(Json::as_str)
            .and_then(Encoding::from_key),
        line_ending: match header.get("eol").and_then(Json::as_str) {
            Some("lf") => Some(LineEnding::Lf),
            Some("crlf") => Some(LineEnding::CrLf),
            Some("cr") => Some(LineEnding::Cr),
            _ => None,
        },
        language: header.get("language").and_then(Json::as_str).map(Box::from),
    })
}

fn number(n: usize) -> Json {
    Json::Number(n as f64)
}

/// 返回目录 `folder` 的短名字（路径的 FNV-1a 哈希，16 位十六进制）：备份子目录以它命名，
/// 同一目录在各个 winc 进程中算出的名字相同。
pub fn folder_key(folder: &Path) -> String {
    format!("{:016x}", hash(folder))
}

/// 返回路径字节的 64 位 FNV-1a 哈希（[`winc_core::hash`]）。
///
/// 结果在每次运行、每台机器上都相同；`std` 的哈希器每次运行使用不同的种子，不能用于这里。
fn hash(path: &Path) -> u64 {
    winc_core::hash::fnv(path.as_os_str().as_encoded_bytes().iter().copied())
}

#[cfg(test)]
mod tests;
