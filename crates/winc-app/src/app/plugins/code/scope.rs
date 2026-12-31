//! 文件授权与已打开文档的异步范围核对。

use std::path::Path;
use std::sync::OnceLock;

use winc_editor::Document;

use super::workspace::Receipt;
use super::*;
use crate::app::workspace::files::OpenOrigin;

/// 不限制目录时返回空根目录，未获授权时返回错误。
///
/// # Errors
///
/// 没有文件权限或工作区不可用时拒绝访问。
pub(super) fn root<'a>(
    grants: &[Permission],
    folder: Option<&'a Path>,
) -> Result<Option<&'a Path>, (i32, String)> {
    if grants.contains(&Permission::AllFiles) {
        return Ok(None);
    }
    if grants.contains(&Permission::WorkspaceFiles) && folder.is_some() {
        return Ok(folder);
    }
    Err(host::denied())
}

/// 工作区文件权限覆盖的根目录（主目录与用户添加的附加目录）及其已缓存的真实路径。
#[derive(Clone, Copy, Default)]
pub(in crate::app::plugins) struct WorkspaceRoots<'a> {
    root: Option<&'a Path>,
    workspace: Option<&'a winc_editor::Workspace>,
    single_real: Option<&'a Path>,
}

impl<'a> WorkspaceRoots<'a> {
    /// 从编辑器当前工作区构建多根视图，不分配内存。
    pub(in crate::app::plugins) fn from_editor(editor: &'a winc_editor::Editor) -> Self {
        Self {
            root: editor.root(),
            workspace: editor.workspace.as_ref(),
            single_real: None,
        }
    }

    /// 空工作区视图。
    pub(in crate::app::plugins) fn empty() -> Self {
        Self::default()
    }

    /// 供测试使用的单根视图。
    #[cfg(test)]
    pub(super) fn single(root: Option<&'a Path>, real: Option<&'a Path>) -> Self {
        Self {
            root,
            workspace: None,
            single_real: real,
        }
    }

    /// 返回主根目录。
    pub(super) fn primary(self) -> Option<&'a Path> {
        self.root
    }

    /// 返回按 `given` 打开的根目录已缓存的真实路径。
    fn real_of(self, given: &Path) -> Option<&'a Path> {
        if let Some(workspace) = self.workspace {
            workspace.links().real_of(given)
        } else if self.root == Some(given) {
            self.single_real
        } else {
            None
        }
    }

    /// 依次返回主目录与用户添加的各个附加目录及其已缓存的真实路径。
    pub(super) fn iter(self) -> impl Iterator<Item = (&'a Path, Option<&'a Path>)> + 'a {
        let extra = self.workspace.into_iter().flat_map(|ws| {
            (ws.extra_folders().iter().map(PathBuf::as_path)).filter(|dir| ws.is_chosen(dir))
        });
        (self.root.into_iter())
            .chain(extra)
            .map(move |dir| (dir, self.real_of(dir)))
    }

    /// 根目录 `dir` 是否仍属于当前工作区（匹配逻辑根或已缓存真实根）。
    pub(super) fn contains_root(self, dir: &Path) -> bool {
        self.iter().any(|(logical, real)| {
            winc_backend::fs::same_path(logical, dir)
                || real.is_some_and(|r| winc_backend::fs::same_path(r, dir))
        })
    }
}

/// 在解析前排除其他目录和上级路径，兼容 Windows 盘符大小写与 verbatim 前缀。
pub(super) fn inside(path: &Path, dir: &Path) -> bool {
    winc_backend::fs::path_inside(path, dir)
}

/// 路径是否位于工作区任一显式根目录或其规范化真实根目录之内。
pub(super) fn inside_roots(path: &Path, roots: WorkspaceRoots<'_>) -> bool {
    roots.iter().any(|(root, real_root)| {
        inside(path, root) || real_root.is_some_and(|dir| inside(path, dir))
    })
}

/// 仅拥有文件访问权限的插件可以读取未命名缓冲区。
pub(super) fn untitled_permitted(grants: &[Permission]) -> bool {
    grants.contains(&Permission::AllFiles) || grants.contains(&Permission::WorkspaceFiles)
}

/// 按插件已批准的文件权限决定路径是否可见。
pub(super) fn path_visible<'a>(
    grants: &[Permission],
    roots: WorkspaceRoots<'_>,
    path: Option<&'a Path>,
) -> Option<&'a Path> {
    let path = path?;
    if grants.contains(&Permission::AllFiles)
        || (grants.contains(&Permission::WorkspaceFiles) && inside_roots(path, roots))
    {
        Some(path)
    } else {
        None
    }
}

/// 仅复用与文档内容来源一致的核对结果。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Identity {
    path: PathBuf,
    inode: Option<(u64, u64)>,
}

/// 将逻辑工作区根下的本机路径换算为真实根下的路径，以兼容符号链接工作区。
fn canonical_under(path: &Path, roots: WorkspaceRoots<'_>) -> Option<PathBuf> {
    if winc_backend::is_remote(path) {
        return None;
    }
    for (root, real_root) in roots.iter() {
        if winc_backend::is_remote(root) {
            continue;
        }
        let Some(rel) = winc_backend::fs::strip_root_relative(path, root) else {
            continue;
        };
        let real = real_root
            .map(Path::to_path_buf)
            .or_else(|| winc_config::files::canonicalize(root).ok())?;
        return Some(real.join(rel));
    }
    None
}

fn paths_match(a: &Path, b: &Path, roots: WorkspaceRoots<'_>) -> bool {
    winc_backend::fs::same_path(a, b)
        || canonical_under(a, roots).is_some_and(|ca| winc_backend::fs::same_path(&ca, b))
        || canonical_under(b, roots).is_some_and(|cb| winc_backend::fs::same_path(&cb, a))
}

/// 若 `file` 位于工作区任一逻辑根或已缓存真实根内，返回命中的根目录（有缓存时不回退系统解析）。
pub(in crate::app::plugins) fn match_workspace_root(
    file: &Path,
    roots: WorkspaceRoots<'_>,
) -> Option<PathBuf> {
    for (root, real) in roots.iter() {
        if inside(file, root) {
            return Some(root.to_path_buf());
        }
        if let Some(real) = real
            && inside(file, real)
        {
            return Some(real.to_path_buf());
        }
    }
    for (root, real) in roots.iter() {
        if real.is_none()
            && !winc_backend::is_remote(root)
            && let Ok(cr) = winc_config::files::canonicalize(root)
            && inside(file, &cr)
        {
            return Some(cr);
        }
    }
    None
}

/// 把 `path` 与 `root` 都解析为真实路径，确认前者位于后者之内，返回真实 `path`。
pub(super) fn canonical_inside(path: &Path, root: &Path) -> Result<PathBuf, super::host::Failure> {
    let (Ok(real_path), Ok(real_root)) = (
        winc_config::files::canonicalize(path),
        winc_config::files::canonicalize(root),
    ) else {
        return Err(super::host::denied());
    };
    if !winc_backend::fs::path_inside(&real_path, &real_root) {
        return Err(super::host::denied());
    }
    Ok(real_path)
}

impl App {
    /// 插件 `plugin` 是否获准了权限 `permission`。
    pub(in crate::app::plugins) fn code_has_permission(
        &self,
        plugin: &str,
        permission: &Permission,
    ) -> bool {
        (self.contributions().and_then(|all| all.code.get(plugin)))
            .is_some_and(|code| code.grants.contains(permission))
    }

    /// 文件页面已获准访问指定文件。没有全部文件权限时，工作区内的文件还要受该根目录约束。
    pub(super) fn code_page_root(&self, plugin: &str, path: &Path) -> Option<PathBuf> {
        if self.code_has_permission(plugin, &Permission::AllFiles) {
            return None;
        }
        self.workspace_root_for(path)
    }

    /// 确认目录 `dir` 不含 `..` 且位于已打开的工作区内，返回命中的根目录。
    pub(super) fn code_workspace_dir(&self, dir: &Path) -> Result<PathBuf, super::host::Failure> {
        if self.editor.root().is_none() {
            return Err(super::host::denied());
        }
        if dir
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(super::host::denied());
        }
        self.workspace_root_for(dir).ok_or_else(super::host::denied)
    }
}

impl Identity {
    /// 保存时记录的文件来源。
    pub(super) fn saved(doc: &Document) -> Option<Self> {
        let (path, inode) = doc.file_source()?;
        Some(Self {
            path: path.to_owned(),
            inode,
        })
    }

    /// 保留真实路径所需的字节数。
    pub(super) fn bytes(&self) -> usize {
        self.path.as_os_str().len()
    }

    pub(super) fn from_file((path, metadata): (PathBuf, fs::Metadata)) -> Self {
        Self {
            path,
            inode: metadata.identity,
        }
    }

    pub(super) fn matches(&self, doc: &Document, roots: WorkspaceRoots<'_>) -> bool {
        doc.file_source().is_some_and(|(path, inode)| {
            inode == self.inode && paths_match(path, &self.path, roots)
        })
    }

    pub(super) fn same_path(&self, other: &Self, roots: WorkspaceRoots<'_>) -> bool {
        paths_match(&self.path, &other.path, roots)
    }

    pub(super) fn matches_identity(&self, other: &Self, roots: WorkspaceRoots<'_>) -> bool {
        self.inode == other.inode && self.same_path(other, roots)
    }
}

/// 仅在核对期间持有位置与进程所属的连接。
#[derive(Debug)]
pub(super) struct Check {
    document: DocumentId,
    stamp: (Option<fs::Stamp>, u64),
    path: PathBuf,
    folder: PathBuf,
    receipt: Receipt,
    result: Arc<OnceLock<Option<Arc<Identity>>>>,
}

impl Check {
    pub(super) fn identity(&self) -> Option<Arc<Identity>> {
        self.result.get()?.clone()
    }

    /// 返回本次核对命中的工作区根目录。
    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    /// 未命名文档无磁盘位置。工作区内的文件由所在主机核对，等待期间返回空。
    pub(super) fn permitted(
        slot: &mut Option<Box<Self>>,
        grants: &[Permission],
        roots: WorkspaceRoots<'_>,
        doc: &Document,
        receipt: &Receipt,
    ) -> Option<bool> {
        let Some(path) = doc.path.as_deref() else {
            *slot = None;
            return Some(untitled_permitted(grants));
        };
        let stamp = doc.disk_stamp();
        if slot.as_ref().is_some_and(|check| {
            check.receipt.valid()
                && (check.document != doc.id || check.stamp != stamp || check.path != path)
        }) {
            *slot = None;
        }
        Self::permitted_file(
            slot,
            grants,
            roots,
            (doc.id, path, stamp),
            receipt,
            |file| file.matches(doc, roots),
        )
    }

    /// 文档关闭后仍按保存时记录的来源核对权限。
    pub(super) fn permitted_file(
        slot: &mut Option<Box<Self>>,
        grants: &[Permission],
        roots: WorkspaceRoots<'_>,
        (document, path, stamp): (DocumentId, &Path, (Option<fs::Stamp>, u64)),
        receipt: &Receipt,
        matches: impl FnOnce(&Identity) -> bool,
    ) -> Option<bool> {
        let dir = match root(grants, roots.primary()) {
            Ok(None) => return Some(true),
            Ok(Some(_)) => match match_workspace_root(path, roots) {
                Some(dir) => dir,
                None => return Some(false),
            },
            _ => return Some(false),
        };
        if let Some(check) = slot {
            if check.document != document
                || check.stamp != stamp
                || check.path != path
                || check.folder != dir
                || !check.receipt.valid()
            {
                return Some(false);
            }
            return Some(
                check
                    .result
                    .get()?
                    .as_ref()
                    .is_some_and(|file| matches(file)),
            );
        }
        let receipt = receipt.clone();
        let result = Arc::new(OnceLock::new());
        let done = Arc::downgrade(&result);
        *slot = Some(Box::new(Self {
            document,
            stamp,
            path: path.to_owned(),
            folder: dir.clone(),
            receipt: receipt.clone(),
            result,
        }));
        let (path, folder) = (path.to_owned(), dir);
        let deadline = Instant::now() + host::FILE_TIMEOUT;
        winc_editor::background::spawn_blocking(move || {
            let access = fs::FileAccess {
                root: Some(&folder),
                limit: usize::MAX,
                session: receipt.session.as_ref(),
                deadline,
                cancelled: &|| done.strong_count() == 0 || !receipt.valid(),
            };
            let allowed = access
                .inspect(&path)
                .ok()
                .map(Identity::from_file)
                .map(Arc::new);
            if let Some(done) = done.upgrade() {
                let _ = done.set(allowed);
            }
        });
        None
    }
}

impl App {
    /// 按进程当前的批准记录确定读写范围。
    ///
    /// # Errors
    ///
    /// 没有插件声明或文件权限时拒绝访问。
    pub(super) fn code_file_root(&self, plugin: &str) -> Result<Option<PathBuf>, (i32, String)> {
        let code = self
            .contributions()
            .and_then(|all| all.code.get(plugin))
            .ok_or_else(host::denied)?;
        root(&code.grants, self.editor.root()).map(|root| root.map(Path::to_owned))
    }

    /// 按进程当前的批准记录确定访问 `path` 时的工作区根目录约束；有全部文件权限时返回 `None`。
    ///
    /// # Errors
    ///
    /// 没有插件声明、缺少文件权限，或 `path` 不在当前工作区任一根目录内时拒绝访问。
    pub(super) fn code_file_root_for(
        &self,
        plugin: &str,
        path: &Path,
    ) -> Result<Option<PathBuf>, (i32, String)> {
        match self.code_file_root(plugin)? {
            None => Ok(None),
            Some(_) => self
                .workspace_root_for(path)
                .map(Some)
                .ok_or_else(host::denied),
        }
    }

    /// 按发起顺序打开经过核对的快照，至多保留两份。
    pub(super) fn code_open_scoped(
        &mut self,
        plugin: &str,
        root: PathBuf,
        path: PathBuf,
        position: (Option<usize>, Option<usize>),
        how: messages::Opens,
        receipt: Receipt,
    ) {
        let Some(process) = self
            .plugins
            .as_mut()
            .and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        if process.opening.len() >= MAX_OPEN {
            return self.code_log(plugin, &t!("plugin-log-code-busy", count = MAX_OPEN));
        }
        let (sender, result) = std::sync::mpsc::sync_channel(1);
        let done = Arc::downgrade(&process.owner);
        process.opening.push_back(Opening {
            root: root.clone(),
            receipt: receipt.clone(),
            position,
            how,
            result,
        });
        let proxy = self.link.proxy.clone();
        let name = plugin.to_owned();
        let deadline = Instant::now() + host::FILE_TIMEOUT;
        winc_editor::background::spawn_blocking(move || {
            let access = fs::FileAccess {
                root: Some(&root),
                limit: winc_editor::shell::PLUGIN_TEXT_LIMIT,
                session: receipt.session.as_ref(),
                deadline,
                cancelled: &|| done.strong_count() == 0 || !receipt.valid(),
            };
            let result = (|| {
                let file = access.resolve_file(&path)?;
                let mut version = None;
                let bytes = access.transfer_checked(&file, None, &mut version)?;
                let version = version.ok_or(std::io::ErrorKind::InvalidData)?;
                let opened = winc_editor::Opened::from_snapshot(&file, &bytes, version, &access);
                if Instant::now() >= deadline {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                Ok((file, opened))
            })();
            if sender.send(result).is_err() {
                return;
            }
            if let Some(proxy) = proxy {
                let _ = proxy.send_event(UserEvent::CodePlugin(name));
            }
        });
    }

    /// 已切换工作区或连接的请求不能打开标签。
    pub(super) fn code_take_openings(&mut self, plugin: &str) {
        for _ in 0..MAX_OPEN {
            let Some(process) = self
                .plugins
                .as_mut()
                .and_then(|p| p.code.running.get_mut(plugin))
            else {
                return;
            };
            if !process.running() {
                return;
            }
            let Some(open) = process.opening.pop_front() else {
                return;
            };
            let result = match open.result.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    process.opening.push_front(open);
                    return;
                }
                Err(_) => continue,
            };
            if !self.workspace_roots().contains_root(&open.root) || !open.receipt.valid() {
                continue;
            }
            let (path, opened) = match result {
                Ok((path, opened)) => {
                    let logical = self
                        .editor
                        .workspace
                        .as_ref()
                        .and_then(|ws| ws.links().logical(&path));
                    (logical.unwrap_or(path), opened)
                }
                Err(error) => {
                    self.code_log(
                        plugin,
                        &t!(
                            "plugin-log-code-open-unreachable",
                            reason = error.to_string()
                        ),
                    );
                    continue;
                }
            };
            self.code_open_in(plugin, open.how, |app| {
                let origin = super::super::file_pages::OpenOrigin::Checked;
                if !open.how.text && app.open_in_file_page(&path, false, origin) {
                    return app.request_redraw();
                }
                let before = app.code_text_opening(&path, open.how);
                app.open_checked_text(&path, opened, before.origin());
                app.code_text_opened(&before, open.position);
            });
        }
    }

    /// 在前台窗格执行 `open`，`how.beside` 为真时在旁边的窗格。
    pub(super) fn code_open_in(
        &mut self,
        plugin: &str,
        how: messages::Opens,
        open: impl FnOnce(&mut Self),
    ) {
        // 工作区文件异步读完时，切走焦点可能提交尚未输完的名称。
        if self.code_prompt_open() {
            return self.code_log(plugin, t!("plugin-log-code-open-input"));
        }
        if how.beside {
            self.in_side_pane(open);
        } else {
            open(self);
        }
    }

    /// 插件即将按方式 `how` 在文本编辑器中打开文件 `path`，记下此时的标签。
    pub(super) fn code_text_opening(&self, path: &Path, how: messages::Opens) -> Before {
        let file = self.editor.document_path(path);
        let open = (self.editor.documents.iter()).any(|doc| doc.path.as_ref() == Some(&file));
        Before {
            active: self.editor.active().map(|doc| doc.id),
            lock: how.read_only && !open,
            outside: how.workspace && !self.file_in_workspace(&file),
        }
    }

    /// 插件已在文本编辑器中打开文件，`before` 为打开之前的标签：新开的标签按要求设为只读，读好
    /// 之后跳到 `position`（行号和列号从 1 起）。换了标签时直接到位，不做平滑滚动。
    pub(super) fn code_text_opened(
        &mut self,
        before: &Before,
        position: (Option<usize>, Option<usize>),
    ) {
        let active = self.editor.active().map(|doc| doc.id);
        let switched = active != before.active;
        if let Some(id) = active.filter(|_| before.lock && switched) {
            self.set_read_only(id, true);
        }
        if let (Some(line), column) = position {
            self.when_loaded(move |app| {
                app.jump_to(line - 1, column.unwrap_or(1) - 1, 0);
                if switched {
                    app.scroll.glide = None;
                }
            });
        }
    }
}

/// 插件在文本编辑器中打开文件之前的状态。
pub(super) struct Before {
    active: Option<DocumentId>,
    /// 文件尚未打开，且新开的标签要设为只读。
    lock: bool,
    /// 文件在项目之外，且要使用当前项目的语言服务器。
    outside: bool,
}

impl Before {
    /// 新开的标签的来源。
    pub(super) fn origin(&self) -> Option<OpenOrigin> {
        self.outside.then_some(OpenOrigin::Workspace)
    }
}

const MAX_OPEN: usize = 2;

/// 进程结束时连同未完成的读取一并释放。
pub(super) struct Opening {
    root: PathBuf,
    receipt: Receipt,
    position: (Option<usize>, Option<usize>),
    how: messages::Opens,
    result: std::sync::mpsc::Receiver<std::io::Result<(PathBuf, winc_editor::Opened)>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_real_root_rejects_outside_path_without_canonicalizing() {
        let missing = Path::new("/nonexistent-winc-root-for-scope-test");
        let real = Path::new("/real-winc-root-for-scope-test");
        let outside = Path::new("/outside/file.txt");
        let ws = super::super::workspace::Workspace::default();
        let receipt = ws.capture().bind(Some(outside)).unwrap();
        let grants = [Permission::WorkspaceFiles];
        let mut slot = None;
        let allowed = Check::permitted_file(
            &mut slot,
            &grants,
            WorkspaceRoots::single(Some(missing), Some(real)),
            (DocumentId(1), outside, (None, 0)),
            &receipt,
            |_| true,
        );
        assert_eq!(allowed, Some(false));
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path(), &link).unwrap();
            let inside_file = dir.path().join("ok.txt");
            std::fs::write(&inside_file, "ok").unwrap();
            let ws2 = super::super::workspace::Workspace::default();
            let r2 = ws2.capture().bind(Some(&inside_file)).unwrap();
            let mut slot2 = None;
            let allowed2 = Check::permitted_file(
                &mut slot2,
                &grants,
                WorkspaceRoots::single(Some(link.as_path()), Some(real)),
                (DocumentId(2), &inside_file, (None, 0)),
                &r2,
                |_| true,
            );
            assert_eq!(allowed2, Some(false));
        }
    }

    #[test]
    fn only_folders_added_by_the_user_extend_workspace_files() {
        let dir = tempfile::tempdir().unwrap();
        let base = winc_config::files::canonicalize(dir.path()).unwrap();
        let [repo, added, listed] = ["repo", "added", "listed"].map(|name| base.join(name));
        for folder in [&repo, &added, &listed] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut app = App::for_test(Editor::default(), Config::default());
        app.plugins = Some(Box::default());
        app.code_fake_grants("acme.ghost", &[Permission::WorkspaceFiles]);
        app.editor.workspace = Some(winc_editor::Workspace::open_later(&repo).unwrap());
        (app.editor.workspace.as_mut().unwrap().add_folder(&listed)).unwrap();
        app.add_folder(&added);
        let scope = |app: &App, dir: &Path| app.code_file_root_for("acme.ghost", &dir.join("a"));
        assert_eq!(scope(&app, &added).unwrap(), Some(added.clone()));
        assert!(scope(&app, &listed).is_err());

        // 会话记住来源，重新打开后项目文件带来的目录仍不放行。
        let session = app.current_session().cloned();
        app.editor.workspace = Some(winc_editor::Workspace::open_later(&repo).unwrap());
        app.restore_group(session.as_ref());
        assert_eq!(app.extra_folders(), [listed.clone(), added.clone()]);
        assert!(scope(&app, &added).is_ok());
        assert!(scope(&app, &listed).is_err());

        app.remove_folder(&added);
        assert!(scope(&app, &added).is_err());
    }
}
