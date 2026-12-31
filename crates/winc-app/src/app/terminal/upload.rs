//! 粘贴、拖放到远端终端的图片和文件：先传到那台主机上，再把那里的路径粘贴给程序。
//!
//! 终端里的程序（Claude Code、Codex、Pi 等）粘贴图片时读的是程序所在机器的剪贴板；程序在远端
//! 主机上运行时，本机剪贴板里的截图和从文件管理器复制的文件它都读不到。这些程序都接受粘贴进来
//! 的图片路径（与把文件拖进终端相同），因此把剪贴板里的图片或本机文件传到那台主机上的缓存目录
//! （[`PREPARE`]），再把那里的路径按程序的粘贴模式发给它。
//!
//! 传到的是标签所在的那台主机：在标签里又 `ssh` 到别的主机时，那里的程序打不开这个路径。

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winc_backend::remote::{self, Exec};
use winc_backend::{Target, fs};
use winc_i18n::t;

use super::editor::{path_text, shell_safe};
use super::*;
use crate::app::NoticeKind;
use crate::app::editor::clipboard::ClipImage;

/// 在远端准备存放目录的脚本：`$XDG_CACHE_HOME/winc/paste`（没有设置时为 `~/.cache/winc/paste`），
/// 只有用户本人可以访问（截图里可能有不想给同一台主机上其他用户看的内容）。顺便删掉 7 天前传上来
/// 的文件，目录不会越积越大。输出目录的绝对路径。
pub(super) const PREPARE: &str = concat!(
    r#"d="${XDG_CACHE_HOME:-$HOME/.cache}/winc/paste"; "#,
    r#"mkdir -p "$d" && chmod 700 "$d" || exit 1; "#,
    r#"find "$d" -type f -mtime +7 -exec rm -f {} + 2>/dev/null; "#,
    r#"printf %s "$d""#,
);

/// 准备存放目录最长等待的时间（10 秒）：连接没有响应时不一直等下去。
const PREPARE_TIMEOUT: Duration = Duration::from_secs(10);

/// 一次粘贴最多传的大小（字节）：截图和随手附上的文件远小于此，误粘贴的大文件不会在后台一直
/// 传下去。取自调参。
pub(crate) const MAX_UPLOAD: u64 = 50 << 20;

/// 与其他后台文件请求相同，单次传输最多等待一分钟。
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

enum Payload {
    /// 剪贴板里的图片，在后台线程上编码。
    Image(ClipImage),
    /// 本机文件需要上传，同一主机上的文件保留原路径。
    Files(Vec<PathBuf>),
}

/// 测试中代替远端 `$XDG_CACHE_HOME` 的目录，避免写进运行测试的用户的主目录。
#[cfg(test)]
pub(crate) static CACHE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 在收到拖放或粘贴时固定终端实例、主机和连接，重建终端或同名主机重连后不再发送。
#[derive(Debug)]
pub(super) struct UploadTarget {
    tab: (u16, u64),
    host: Target,
    session: remote::Session,
}

impl UploadTarget {
    fn current(&self, panel: &TerminalPanel) -> bool {
        !panel.crashed
            && panel.tab().is_some_and(|tab| {
                (tab.id, tab.instance) == self.tab
                    && tab.ended.is_none()
                    && tab.upload_target().as_ref() == Some(&self.host)
            })
            && self.session.current()
    }
}

/// 远端可用的路径。拖放时每个附件单独粘贴。
#[derive(Debug)]
pub(crate) struct Uploaded {
    to: UploadTarget,
    paths: Vec<PathBuf>,
    dropped: bool,
}

/// 在后台核对整批文件，再逐个分块上传。每个文件按核对过的长度读取，文件增长或
/// 缩短时不发布，不能用一次元数据检查替代传输过程中的大小限制。
fn upload(
    target: &Target,
    session: &remote::Session,
    payload: Payload,
) -> io::Result<Vec<PathBuf>> {
    let mut pending = Vec::new();
    let mut total = 0_u64;
    let mut paths = match payload {
        Payload::Image(image) => {
            let png = image
                .into_png()
                .ok_or_else(|| io::Error::other(t!("terminal-upload-no-image")))?;
            total = png.len() as u64;
            pending.push((0, total, Some(png)));
            vec![PathBuf::from("paste.png")]
        }
        Payload::Files(files) => {
            for (i, file) in files.iter().enumerate() {
                if winc_backend::is_remote(file) {
                    continue;
                }
                let meta = fs::metadata(file)?;
                if meta.is_dir() {
                    return Err(io::Error::other(t!(
                        "terminal-upload-folder",
                        name = winc_editor::display_name(file)
                    )));
                }
                total = total.saturating_add(meta.len);
                pending.push((i, meta.len, None));
            }
            files
        }
    };
    if total > MAX_UPLOAD {
        return Err(io::Error::other(too_large(total)));
    }
    let dir = prepare(target, session)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    for (i, len, png) in pending {
        let source = &paths[i];
        let name = source.file_name().map(|n| n.to_string_lossy());
        let name = safe_name(name.as_deref().unwrap_or("file"));
        let access = fs::FileAccess {
            root: Some(&dir),
            limit: len as usize,
            session: Some(session),
            deadline: Instant::now() + UPLOAD_TIMEOUT,
            cancelled: &|| false,
        };
        paths[i] = write_new(&dir, stamp, &name, |dest| {
            let send = |reader: &mut dyn Read| {
                access.write_from_checked(dest, reader, len as usize, &mut None, &[])
            };
            match &png {
                Some(bytes) => send(&mut bytes.as_slice()),
                None => send(&mut fs::open(source, 0)?.reader()?),
            }
        })?;
    }
    Ok(paths)
}

/// 说明 `size` 字节超过了 [`MAX_UPLOAD`]、没有传的提示。
fn too_large(size: u64) -> String {
    use winc_preview::image::size_label;
    t!(
        "terminal-upload-too-large",
        size = size_label(size),
        limit = size_label(MAX_UPLOAD)
    )
}

/// 在 `dir` 中新建 `<stamp>-<name>` 并由 `create` 写入内容，返回它的路径；已有同名文件时在时间戳后加
/// 编号再试，不覆盖已有的文件。
pub(super) fn write_new(
    dir: &Path,
    stamp: u128,
    name: &str,
    mut create: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let mut n = 0;
    loop {
        let file = match n {
            0 => format!("{stamp}-{name}"),
            n => format!("{stamp}-{n}-{name}"),
        };
        let path = winc_backend::join(dir, &file);
        match create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// 在 `target` 上准备存放目录（[`PREPARE`]），返回它的虚拟路径。Windows 主机上没有 `sh`，由服务
/// 进程准备同样的目录（在 `%LOCALAPPDATA%` 之下）。
fn prepare(target: &Target, session: &remote::Session) -> io::Result<PathBuf> {
    let windows = session.host().is_windows();
    #[allow(unused_mut, reason = "测试中另设缓存目录")]
    let mut exec = match windows {
        true => Exec::this_server().arg("paste-dir"),
        false => Exec::new("sh").arg("-c").arg(PREPARE),
    };
    #[cfg(test)]
    if let Some(cache) = CACHE.lock().unwrap().clone() {
        exec = exec.env("XDG_CACHE_HOME", os_bytes(cache.as_os_str()));
    }
    let root = winc_backend::virtual_path(target, b"/");
    let deadline = Instant::now() + PREPARE_TIMEOUT;
    let mut task = session.spawn(&root, exec, deadline, &|| false)?;
    let mut stdout = Vec::new();
    task.read_to_end(&mut stdout)?;
    if task.code() != Some(Some(0)) || !stdout.starts_with(b"/") {
        let reason = String::from_utf8_lossy(task.stderr()).trim().to_owned();
        let reason = if reason.is_empty() {
            t!("terminal-upload-no-folder").to_owned()
        } else {
            reason
        };
        return Err(io::Error::other(reason));
    }
    Ok(winc_backend::virtual_path(target, &stdout))
}

/// 把文件名中 shell 需要引号的字符（见 [`shell_safe`]）换成 `_`；`/` 也换掉。
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| if shell_safe(c) && c != '/' { c } else { '_' })
        .collect()
}

impl App {
    /// 剪贴板里没有图片或文件时，交还原来的文字粘贴流程。
    pub(super) fn upload_paste(&mut self, target: Target, text_empty: bool) -> bool {
        let files = self.clipboard.files();
        let payload = if !files.is_empty() {
            Payload::Files(files)
        } else if text_empty && let Some(image) = self.clipboard.image() {
            Payload::Image(image)
        } else {
            return false;
        };
        if let Some(to) = self.upload_receiver(target) {
            self.upload_terminal(to, payload, false);
        }
        true
    }

    fn upload_receiver(&mut self, host: Target) -> Option<UploadTarget> {
        let tab = self.terminal.tab()?;
        if tab.ended.is_some() || self.terminal.crashed {
            return None;
        }
        Some(UploadTarget {
            tab: (tab.id, tab.instance),
            session: self.terminal_session(&host)?,
            host,
        })
    }

    /// macOS 和 X11 逐个传递同一次拖放的文件。按整批核算大小，落点变化时不转发给其他终端。
    pub(super) fn queue_remote_drop(&mut self, target: Target, paths: &[PathBuf]) {
        let (to, mut files) = match self.terminal.pending_drop.take() {
            Some((to, files)) if to.current(&self.terminal) => (to, files),
            Some(_) => return,
            None => {
                let Some(to) = self.upload_receiver(target) else {
                    return;
                };
                (to, Vec::new())
            }
        };
        files.extend_from_slice(paths);
        self.terminal.pending_drop = Some((to, files));
    }

    pub(in crate::app) fn flush_terminal_drop(&mut self) {
        if let Some((to, paths)) = self.terminal.pending_drop.take()
            && to.current(&self.terminal)
        {
            self.upload_terminal(to, Payload::Files(paths), true);
        }
    }

    fn upload_terminal(&mut self, to: UploadTarget, payload: Payload, dropped: bool) {
        if let Payload::Files(paths) = &payload {
            let mut local = false;
            for path in paths {
                match winc_backend::locate(path) {
                    Some(at) if at.target == to.host => {}
                    None if winc_editor::wsl::locate_here(path).is_none()
                        && !winc_backend::is_remote(path) =>
                    {
                        local = true
                    }
                    _ => {
                        self.notify(NoticeKind::Warning, t!("terminal-upload-other-host"));
                        return;
                    }
                }
            }
            if !local {
                self.send_remote_paths(&to, paths, dropped);
                return;
            }
        }
        let host = to.host.as_str().to_owned();
        let task = move || {
            let paths = upload(&to.host, &to.session, payload).map_err(|e| e.to_string())?;
            Ok(Uploaded { to, paths, dropped })
        };
        match self.link.proxy.clone() {
            Some(proxy) => {
                self.flash(t!("terminal-upload-started", host = host));
                winc_editor::background::spawn_blocking(self.window_job(move || {
                    let _ = proxy.send_event(UserEvent::TerminalUploaded(task()));
                }));
            }
            None => self.terminal_uploaded(remote::allow_blocking(task)),
        }
    }

    /// 拖入多个附件时每个路径是一次独立的粘贴。未开启括号粘贴的 shell 沿用尾随空格。
    fn send_remote_paths(&mut self, to: &UploadTarget, paths: &[PathBuf], dropped: bool) {
        let paths: Vec<_> = paths.iter().map(|path| path_text(path)).collect();
        if !to.current(&self.terminal) {
            self.notify(
                NoticeKind::Done,
                t!("terminal-upload-elsewhere", path = paths.join(" ")),
            );
            return;
        }
        let id = to.tab.0;
        if paths.iter().any(|p| p.contains(char::is_control)) {
            return;
        }
        if !dropped {
            self.confirmed_terminal_paste(id, paths.join(" "));
            return;
        }
        let Some(tab) = self.terminal.tab() else {
            return;
        };
        let mut bytes = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            input::paste(path, tab.modes, &mut bytes);
            if !tab.modes.has(Modes::BRACKETED_PASTE) || index + 1 < paths.len() {
                bytes.push(b' ');
            }
        }
        self.terminal_input_to(id, &bytes);
    }

    /// 重连或当前标签已变时，只提示文件的位置，不再向终端写入内容。
    pub(crate) fn terminal_uploaded(&mut self, result: Result<Uploaded, String>) {
        let uploaded = match result {
            Ok(uploaded) => uploaded,
            Err(error) => {
                self.notify(
                    NoticeKind::Error,
                    t!("terminal-upload-failed", error = error),
                );
                return;
            }
        };
        self.send_remote_paths(&uploaded.to, &uploaded.paths, uploaded.dropped);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{PREPARE, Path};

    /// 准备目录的脚本：目录建在 `$XDG_CACHE_HOME` 下，只有本人可以访问，旧文件被删掉。
    #[test]
    #[allow(clippy::disallowed_methods, reason = "测试只访问本机的临时目录")]
    fn the_paste_folder_is_private_and_old_files_are_removed() {
        use std::os::unix::fs::PermissionsExt;
        {
            let cache = std::env::temp_dir().join(format!("winc-paste-dir-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&cache);
            let dir = cache.join("winc/paste");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("old.png"), "x").unwrap();
            std::fs::write(dir.join("new.png"), "x").unwrap();
            let touched = std::process::Command::new("touch")
                .args(["-t", "202001010000"])
                .arg(dir.join("old.png"))
                .status()
                .unwrap();
            assert!(touched.success());
            let output = std::process::Command::new("sh")
                .args(["-c", PREPARE])
                .env("XDG_CACHE_HOME", &cache)
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(Path::new(std::str::from_utf8(&output.stdout).unwrap()), dir);
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            assert!(!dir.join("old.png").exists() && dir.join("new.png").exists());
            std::fs::remove_dir_all(&cache).unwrap();
        }
    }
}
