//! 后台保存，以及后台和同步保存共用的磁盘写入。大文件写出与远端操作在后台完成。
//!
//! 大文件：发起时复制片段表（[`LargeText::try_clone`]，与原文件共用，不复制内容），后台按这份
//! 片段表写出并替换原文件，界面线程上可以继续编辑。写完时期间没有再改就改为引用刚写好的文件；
//! 期间又改过则继续引用原文件（已被改名替换，打开着的文件句柄仍指向原来的内容）。
//!
//! 远端主机上的普通文档：发起时复制文本（与文档共用，不复制内容），在后台写出。
//!
//! 后台写出前先确认目标自上次读写后没有被其他程序修改，发布前再次核对。界面线程上不能等待远端的
//! 应答，这项检查因此放在这里。

use super::*;

use winc_backend::fs::{SaveError, SaveOptions, StagedSave};
use winc_backend::remote::Session;
use winc_i18n::t;

#[cfg(test)]
mod tests;

/// 一次要在后台做的保存，由 [`Document::begin_save`] 创建。
pub struct SaveJob {
    /// 发起时文档的路径。
    path: PathBuf,
    /// 写给哪个文件：路径是符号链接时取链接指向的文件。
    target: PathBuf,
    /// 远端保存可能先排队。即使同名目标已重连，也不能在新会话上查询或新建文件。
    session: Option<Session>,
    /// 发起时的内容。
    text: Snapshot,
    /// 发起时记录的上次读写时文件的修改时间和大小。
    known: (Option<Stamp>, u64),
    /// 发起时的撤销版本，即 [`winc_core::History::seal`] 的返回值。
    version: u64,
    /// 发起时的文档版本号（`revision`）。
    revision: u64,
    private: bool,
    /// 核验同长度、同修改时间的文件是否被替换或改写。
    known_version: Option<FileVersion>,
    /// 文件已被删除时不重新创建。
    keep_deleted: bool,
}

/// 发起保存时的内容。
enum Snapshot {
    /// 大文件的片段表副本、写出编码，以及 UTF-16 是否带 BOM。
    Large {
        text: Box<LargeText>,
        encoding: Encoding,
        utf16_bom: bool,
    },
    /// 普通文档的文本和编码。
    Rope { rope: Rope, format: SaveFormat },
}

impl Snapshot {
    fn capture(doc: &Document) -> io::Result<Self> {
        Ok(match doc.text() {
            Content::Rope(rope) => Snapshot::Rope {
                rope: rope.clone(),
                format: doc.save_format(),
            },
            Content::Large(large) if large.original_changed() => {
                return Err(io::Error::other(t!("editor-original-changed")));
            }
            Content::Large(large) => Snapshot::Large {
                text: Box::new(large.try_clone()?),
                encoding: doc.encoding,
                utf16_bom: doc.utf16_bom,
            },
        })
    }

    fn write(
        &self,
        target: &Path,
        private: bool,
        expected: &Option<Metadata>,
        session: Option<&Session>,
    ) -> io::Result<(Metadata, Option<PathBuf>)> {
        let scope = session.map(Scope::Remote);
        match self {
            // 片段引用原文件的字节范围，不用原地写入（会先截断原文件）。
            Self::Large {
                text,
                encoding,
                utf16_bom,
            } => write_checked(
                target,
                *encoding == Encoding::Utf8Bom,
                false,
                private,
                Some(expected),
                scope,
                &mut |out| text.write_as(out, *encoding, *utf16_bom),
            ),
            Self::Rope { rope, format } => {
                write_rope(target, rope, format, private, Some(expected), scope, |_| {})
            }
        }
    }
}

/// 后台保存的结果，交给 [`Document::finish_save`]。
pub struct Saved {
    path: PathBuf,
    session: Option<Session>,
    version: u64,
    revision: u64,
    result: Result<Written, Failure>,
}

impl Saved {
    /// 排队期间或收到回执后，原会话都可能已被替换。
    fn lost_session(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !session.current())
    }

    /// 后台写入的文本版本。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 目标会话或发布结果已不可靠。保留编辑，等待用户核对，不自动重试。
    pub fn needs_verification(&self) -> bool {
        self.lost_session()
            || matches!(
                self.result,
                Err(Failure::Unconfirmed(_) | Failure::Mirror(_) | Failure::Replaced)
            )
    }
}

enum Failure {
    Write(io::Error),
    /// 文件在写出前或传输期间被替换。保留发生冲突时的磁盘版本供用户确认。
    Conflict(Option<Metadata>),
    /// 文件已被删除，自动保存不重新创建它。
    Deleted,
    /// 发布与重建索引之间目标又被修改。
    Replaced,
    /// 发布请求已发出，未收到可验证的回执。
    Unconfirmed(io::Error),
    /// 远端已确认写入，重新打开或校验本机镜像失败。
    Mirror(io::Error),
}

impl Failure {
    fn message(self, path: &Path) -> io::Error {
        let name = crate::display_name(path);
        match self {
            Self::Write(error) => error,
            Self::Deleted => io::ErrorKind::NotFound.into(),
            Self::Conflict(_) | Self::Replaced => io::Error::other(t!("editor-original-changed")),
            Self::Unconfirmed(error) => io::Error::new(
                error.kind(),
                t!(
                    "editor-remote-save-unconfirmed",
                    name = name.as_ref(),
                    error = error.to_string()
                ),
            ),
            Self::Mirror(error) => io::Error::new(
                error.kind(),
                t!(
                    "editor-remote-save-mirror",
                    name = name.as_ref(),
                    error = error.to_string()
                ),
            ),
        }
    }
}

/// 交给另一个进程写出的保存（以管理员身份写入），由 [`Document::begin_handed_save`] 创建：内容已
/// 按文档的编码写进一个临时文件，那个进程把它写进 [`HandedSave::target`]。
pub struct HandedSave {
    path: PathBuf,
    target: PathBuf,
    version: u64,
    revision: u64,
}

impl HandedSave {
    /// 要写入的文件：路径是符号链接时为链接指向的文件。
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// 那个进程写完，结果为 `result`：读取文件此刻的状态，得到交给 [`Document::finish_save`] 的
    /// 结果。在后台线程上调用。
    pub fn finish(self, result: io::Result<()>) -> Saved {
        let result = result.and_then(|()| {
            let metadata = winc_backend::fs::metadata(&self.target)?;
            Ok(Written {
                fresh: None,
                remote: None,
                metadata,
            })
        });
        Saved {
            path: self.path,
            session: None,
            version: self.version,
            revision: self.revision,
            result: result.map_err(Failure::Write),
        }
    }
}

/// 写好的文件。
struct Written {
    /// 重新打开的刚写好的文件；打不开时为 `None`，继续引用原来的原文件。
    fresh: Option<LargeText>,
    remote: Option<PathBuf>,
    metadata: Metadata,
}

impl SaveJob {
    /// 在本机 Unix 上使用私有权限原子替换目标。
    pub fn require_private_permissions(&mut self) {
        self.private = true;
    }

    /// 文件自上次读写后已被删除或替换时不写入，用于自动保存。
    pub fn keep_deleted(&mut self) {
        self.keep_deleted = true;
    }

    /// 写出并改名替换原文件（在后台线程上调用）。大文件随后打开写好的文件并建好行索引，耗时
    /// 和文件大小成正比。
    pub fn run(self) -> Saved {
        self.run_with_index(true)
    }

    /// 同步保存本机大文件时仍引用打开的旧文件，避免在前台再扫描一遍全文。
    pub(super) fn run_with_index(self, reindex: bool) -> Saved {
        let result = self.write(reindex).map_err(|e| match e {
            Failure::Write(error) if winc_backend::remote::save_unconfirmed(&error) => {
                Failure::Unconfirmed(error)
            }
            Failure::Write(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Failure::Conflict(
                    target_metadata(&self.target, self.session.as_ref())
                        .ok()
                        .flatten(),
                )
            }
            _ => e,
        });
        Saved {
            path: self.path,
            session: self.session,
            version: self.version,
            revision: self.revision,
            result,
        }
    }

    fn write(&self, reindex: bool) -> Result<Written, Failure> {
        // 原文件句柄未变不代表路径仍指向它。写临时文件期间发生的替换由发布前的版本检查拦截。
        let expected =
            target_metadata(&self.target, self.session.as_ref()).map_err(Failure::Write)?;
        if self.keep_deleted && self.known.0.is_some() && expected.is_none() {
            return Err(Failure::Deleted);
        }
        if expected.is_some_and(|m| version_differs(&m, self.known, self.known_version)) {
            return Err(Failure::Conflict(expected));
        }
        let (written, remote) = self
            .text
            .write(&self.target, self.private, &expected, self.session.as_ref())
            .map_err(Failure::Write)?;
        let fresh = match &self.text {
            Snapshot::Large { encoding, .. } if reindex || remote.is_some() => {
                match self.reopen(*encoding, written, remote.as_deref()) {
                    Ok(text) => Some(text),
                    Err(e) if remote.is_some() => return Err(Failure::Mirror(e)),
                    Err(_) if winc_backend::fs::metadata(&self.target).ok() != Some(written) => {
                        return Err(Failure::Replaced);
                    }
                    Err(e) => {
                        eprintln!(
                            "winc: 无法为保存后的文件 {} 重建索引（{e}）",
                            self.target.display()
                        );
                        None
                    }
                }
            }
            _ => None,
        };
        Ok(Written {
            remote,
            fresh,
            metadata: written,
        })
    }

    /// 用发布回执核对重开的目标。重建索引结束时还要核对回读期间的变动。
    fn reopen(
        &self,
        encoding: Encoding,
        written: Metadata,
        remote: Option<&Path>,
    ) -> io::Result<LargeText> {
        let opened = match &self.session {
            Some(session) => session.reopen(&self.target)?,
            None => winc_backend::fs::open(&self.target, 0)?,
        };
        if opened.metadata != written || opened.remote_source().as_deref() != remote {
            return Err(io::Error::other(t!("editor-original-changed")));
        }
        let (text, found) = read_large(&self.target, opened, Some(encoding), false, None)?;
        if found != encoding
            || target_metadata(&self.target, self.session.as_ref())? != Some(written)
        {
            return Err(io::Error::other(t!("editor-original-changed")));
        }
        Ok(text)
    }
}

impl Document {
    /// 远端写副本时固定排队前的正文和会话，写入前读取目标版本，发布时再次核对。
    ///
    /// # Errors
    ///
    /// 原文件已变化、复制句柄失败或远端不可用时返回错误。
    pub fn copy_job(
        &self,
        target: PathBuf,
    ) -> io::Result<impl FnOnce() -> io::Result<()> + Send + 'static + use<>> {
        let session = Session::for_path(&target)?;
        let snapshot = Snapshot::capture(self)?;
        Ok(move || {
            let expected = session.metadata_if_exists(&target)?;
            snapshot
                .write(&target, false, &expected, Some(&session))
                .map(drop)
        })
    }

    /// 发起后台保存；本机上的普通文档返回 `None`。
    ///
    /// 返回的 [`SaveJob`] 在后台线程上调用 `SaveJob::run`，写完交给 [`Document::finish_save`]；
    /// 返回 `None` 时调用方走 [`Document::save`]。
    ///
    /// # Errors
    ///
    /// 与 [`Document::save`] 能发现的错误相同：没有路径、只读、原文件在打开后被其他程序修改。
    /// 复制文件句柄失败或远端不可用时同样返回错误。写入时的错误在 [`Document::finish_save`] 里返回。
    pub fn begin_save(&mut self) -> io::Result<Option<SaveJob>> {
        self.begin_save_in(None)
    }

    /// 另存为已在后台核实远端目标时，沿用当时的会话。
    ///
    /// # Errors
    ///
    /// 同 [`Document::begin_save`]。
    pub fn begin_save_in(&mut self, session: Option<Session>) -> io::Result<Option<SaveJob>> {
        let Some(path) = &self.path else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                t!("editor-file-no-path"),
            ));
        };
        if let Some(reason) = self.unwritable_reason() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        if self.conflict {
            return Err(io::Error::other(t!("editor-original-changed")));
        }
        // 另存为已经确认过的目标若在等待期间被移动或删除，不能在原路径重新创建。
        let keep_deleted = session.is_some();
        let session = match session {
            Some(session) => Some(session),
            None => save_session(path)?,
        };
        if session.is_none() && matches!(self.text, Content::Rope(_)) {
            return Ok(None);
        }
        let text = Snapshot::capture(self)?;
        Ok(Some(SaveJob {
            path: path.clone(),
            target: winc_config::files::canonicalize(path).unwrap_or_else(|_| path.clone()),
            session,
            text,
            known: self.disk_stamp(),
            version: self.history.seal(),
            revision: self.revision,
            private: false,
            known_version: self.known_version(),
            keep_deleted,
        }))
    }

    /// 发起交给另一个进程的保存：把内容按当前的编码写到 `copy`，返回之后用的 [`HandedSave`]。
    ///
    /// # Errors
    ///
    /// 与 [`Document::save`] 相同：没有路径、只读、内容无法按当前的编码写出，或写 `copy` 失败。
    /// 大文件不交给其他进程：片段引用原文件的字节范围，那个进程原地写入后就对不上了。
    pub fn begin_handed_save(&mut self, copy: &Path) -> io::Result<HandedSave> {
        if self.is_large() {
            return Err(io::Error::other(t!("editor-large-handed-save")));
        }
        let Some(path) = self.path.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                t!("editor-file-no-path"),
            ));
        };
        if let Some(reason) = self.unwritable_reason() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        self.write_copy(copy, true)?;
        Ok(HandedSave {
            target: winc_config::files::canonicalize(&path).unwrap_or_else(|_| path.clone()),
            path,
            version: self.history.seal(),
            revision: self.revision,
        })
    }

    /// 收下后台保存的结果：把发起时的版本记为已保存，记下磁盘文件的当前状态，清除冲突标记。
    ///
    /// # Errors
    ///
    /// 写入失败时保留正文和历史。远端发布结果未确认或镜像未更新时标记为待核对，
    /// 暂停自动保存。保存期间文档路径改变（重命名、移动）时返回错误且文档不变。
    pub fn finish_save(&mut self, saved: Saved) -> io::Result<()> {
        if self.path.as_ref() != Some(&saved.path) {
            return Err(io::Error::other(t!("editor-moved-while-saving")));
        }
        let lost = saved.lost_session();
        // 不采用旧会话的回执、磁盘版本或删除状态。保留明确的传输和回读错误。
        let result = match saved.result {
            Ok(_) | Err(Failure::Conflict(_) | Failure::Deleted) if lost => Err(Failure::Replaced),
            result => result,
        };
        let written = result.map_err(|failure| {
            match &failure {
                Failure::Conflict(found) => {
                    if let Some(metadata) = found {
                        self.observe_disk_version(metadata);
                    }
                    self.conflict = true;
                }
                Failure::Deleted => self.deleted_on_disk = true,
                Failure::Unconfirmed(_) | Failure::Mirror(_) | Failure::Replaced => {
                    // 旧的已保存版本也已不可靠，不能让同步或自动保存丢弃用户的修改。
                    self.history.mark_unsaved();
                    self.conflict = true;
                }
                // 尚未发布时也要阻止自动保存借同名新会话重试，已有撤销历史仍有效。
                Failure::Write(_) => self.conflict |= lost,
            }
            failure.message(&saved.path)
        })?;
        if (self.revision != saved.revision || written.fresh.is_none())
            && let Content::Large(large) = &mut self.text
        {
            large.retire_recovery_base();
        }
        if self.revision == saved.revision {
            // 期间没改过：和 `save` 一样封口，之后的键入另起一个撤销单元。
            self.history.mark_saved();
            if let Some(fresh) = written.fresh {
                self.text = Content::Large(Box::new(fresh));
            }
        } else {
            self.history.mark_saved_version(saved.version);
        }
        self.record_write(written.metadata, written.remote);
        Ok(())
    }
}

fn save_session(path: &Path) -> io::Result<Option<Session>> {
    if !winc_backend::is_remote(path) {
        return Ok(None);
    }
    Session::for_path(path).map(Some)
}

fn target_metadata(path: &Path, session: Option<&Session>) -> io::Result<Option<Metadata>> {
    match session {
        Some(session) => session.metadata_if_exists(path),
        None => winc_backend::fs::metadata_if_exists(path),
    }
}

/// 大文件另存或写副本也可能持续很久。只替换开始写入时看到的目标。
pub(in crate::document) fn write_atomic(
    path: &Path,
    bom: bool,
    private: bool,
    mut write: impl FnMut(&mut dyn Write) -> io::Result<()>,
) -> io::Result<(Metadata, Option<PathBuf>)> {
    let session = save_session(path)?;
    let expected = target_metadata(path, session.as_ref())?;
    write_checked(
        path,
        bom,
        false,
        private,
        Some(&expected),
        session.as_ref().map(Scope::Remote),
        &mut write,
    )
    .map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            io::Error::other(t!("editor-original-changed"))
        } else {
            error
        }
    })
}

pub(super) enum Scope<'a> {
    Bounded(&'a Path, bool),
    Remote(&'a Session),
}

fn write_checked(
    path: &Path,
    bom: bool,
    in_memory: bool,
    private: bool,
    expected: Option<&Option<Metadata>>,
    scope: Option<Scope<'_>>,
    write: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
) -> io::Result<(Metadata, Option<PathBuf>)> {
    let in_distro = crate::wsl::locate_here(path).is_some();
    with_save_options(
        bom,
        in_memory,
        private,
        in_distro,
        expected,
        |options| match scope {
            Some(Scope::Bounded(root, allow_git)) => {
                winc_backend::fs::save_bounded(path, root, allow_git, options, write)
                    .map(|metadata| (metadata, None))
            }
            Some(Scope::Remote(session)) => session.save_resolved(path, options, write),
            None => winc_backend::fs::save_resolved(path, options, write),
        },
    )
}

fn with_save_options<T>(
    bom: bool,
    in_memory: bool,
    private: bool,
    prefer_in_place: bool,
    expected: Option<&Option<Metadata>>,
    save: impl FnOnce(&SaveOptions<'_>) -> Result<T, SaveError>,
) -> io::Result<T> {
    let options = SaveOptions {
        bom,
        in_memory,
        private,
        prefer_in_place,
        before_replace: None,
        expected,
    };
    match save(&options) {
        Ok(written) => Ok(written),
        Err(SaveError::ReadOnly) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            t!("editor-file-read-only"),
        )),
        Err(SaveError::IdentityWouldChange) => Err(io::Error::other(t!("editor-large-identity"))),
        Err(SaveError::TemporaryFile) => Err(io::Error::other(t!("editor-temp-file-failed"))),
        Err(SaveError::Io(error)) => Err(error),
    }
}

/// 按文档格式保存文字。`observe` 按顺序接收写入的字节（含 BOM），仅保存成功时结果有效。
/// 非 UTF-8 编码遇到无法表示的字符时不写入。Unicode 转义保留未修改行的原有写法。
pub(super) fn write_rope(
    target: &Path,
    rope: &Rope,
    format: &SaveFormat,
    private: bool,
    expected: Option<&Option<Metadata>>,
    scope: Option<Scope<'_>>,
    mut observe: impl FnMut(&[u8]),
) -> io::Result<(Metadata, Option<PathBuf>)> {
    let encoding = format.encoding;
    if matches!(encoding, Encoding::Utf8 | Encoding::Utf8Bom) {
        return write_checked(
            target,
            encoding == Encoding::Utf8Bom,
            true,
            private,
            expected,
            scope,
            &mut |out| {
                observe(encoding.bom());
                for chunk in rope.chunks() {
                    out.write_all(chunk.as_bytes())?;
                    observe(chunk.as_bytes());
                }
                Ok(())
            },
        );
    }
    let encoded = format.encode(&rope.to_string())?;
    let bytes = format.payload(&encoded);
    let mut write = |out: &mut dyn Write| {
        out.write_all(bytes)?;
        observe(bytes);
        Ok(())
    };
    write_checked(target, false, true, private, expected, scope, &mut write)
}

impl SaveFormat {
    fn encode(&self, text: &str) -> io::Result<Vec<u8>> {
        charset::encode_with(text, self.encoding, self.escape_origin.as_deref())
            .map_err(|c| unencodable(c, self.encoding))
    }

    fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        if matches!(self.encoding, Encoding::Utf16Le | Encoding::Utf16Be) && !self.utf16_bom {
            bytes.strip_prefix(self.encoding.bom()).unwrap_or(bytes)
        } else {
            bytes
        }
    }

    /// 在后台按原有编码写好关闭文档的基线，UTF-8 直接借用共享文字。
    ///
    /// # Errors
    ///
    /// 文件版本不符、只读、编码无法表示文字或写入失败时返回错误。
    pub fn stage_text_copy(
        &self,
        path: &Path,
        root: &Path,
        allow_git: bool,
        text: &str,
        private: bool,
        expected: Metadata,
    ) -> io::Result<StagedSave> {
        let encoded;
        let bytes = if matches!(self.encoding, Encoding::Utf8 | Encoding::Utf8Bom) {
            text.as_bytes()
        } else {
            encoded = self.encode(text)?;
            self.payload(&encoded)
        };
        with_save_options(
            self.encoding == Encoding::Utf8Bom,
            true,
            private,
            false,
            Some(&Some(expected)),
            |options| {
                StagedSave::prepare_bounded(path, root, allow_git, options, |out| {
                    out.write_all(bytes)
                })
            },
        )
    }
}
