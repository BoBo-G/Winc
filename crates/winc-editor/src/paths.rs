//! 本地与远端路径的显示、规范化和改名后的路径换算。

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// 返回 `from` 改名为 `to` 后路径 `path` 的新路径。
///
/// `path` 位于 `from` 之下（或等于 `from`）时返回 `to` 之下的对应路径；否则返回 `None`。
pub fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// 返回路径的最后一段（文件名或目录名），远端路径按远端的写法；没有最后一段（如根目录）时
/// 返回 `None`。
pub fn file_name(path: &Path) -> Option<Cow<'_, str>> {
    if let Some(remote) = winc_backend::locate(path) {
        let name = remote.name();
        return (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned().into());
    }
    path.file_name().map(|name| name.to_string_lossy())
}

/// 按文件所在主机上的路径识别语言。窗口级规则由 [`crate::Editor::apply_file_types`] 补充。
pub fn file_language(path: &Path) -> &'static winc_syntax::Language {
    winc_syntax::detect(&winc_backend::native_lossy(path))
}

/// 返回用于显示的名称：路径的最后一段（见 [`file_name`]）；没有最后一段时返回整个路径，
/// 远端的根目录显示为 `目标:/`。
pub fn display_name(path: &Path) -> Cow<'_, str> {
    file_name(path).unwrap_or_else(|| match winc_backend::locate(path) {
        Some(_) => winc_backend::display(path).unwrap_or_default().into(),
        None => path.to_string_lossy(),
    })
}

/// 返回用于显示的路径。
///
/// 位于 `root` 之下时返回相对路径；位于用户主目录（环境变量 `HOME`）之下时返回 `~/…`；
/// 其余情况返回完整路径。远端主机上的路径不在 `root` 之下时写成 `目标:/路径`。
pub fn display_path(path: &Path, root: Option<&Path>) -> String {
    if let Some(relative) = root.and_then(|root| winc_backend::relative_lossy(path, root)) {
        return relative;
    }
    if let Some(remote) = winc_backend::display(path) {
        return remote;
    }

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(relative) = path.strip_prefix(&home)
    {
        return format!("~/{}", relative.display());
    }

    path.display().to_string()
}

/// 返回 `path` 打开时记录的写法：绝对路径，按字面消去 `.` 和 `..`，不解开符号链接。
///
/// 相对路径相对于进程的当前目录；远端主机上的路径原样返回。不访问文件系统。
pub fn given_path(path: &Path) -> PathBuf {
    if winc_backend::is_remote(path) {
        return path.to_path_buf();
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => _ = out.pop(),
            other => out.push(other),
        }
    }
    out
}

/// 把真实路径 `path` 换成目录 `given`（真实路径为 `real`）的写法；换不了时返回 `None`。
///
/// `path` 在 `real` 下时直接换前缀。否则取 `given` 与 `real` 末尾相同的各段之前的部分作为链接
/// 两端（`/var/x` 与 `/private/var/x` 是 `/var` 与 `/private/var`），换前缀后解开符号链接仍是
/// `path` 才采用：链接也可能只指向 `real` 本身，不涉及它的上级。
pub fn respell(path: &Path, given: &Path, real: &Path) -> Option<PathBuf> {
    if let Some(given_path) = rebase(path, real, given) {
        return Some(given_path);
    }
    let (mut link, mut target) = (given, real);
    while link.file_name().is_some() && link.file_name() == target.file_name() {
        (link, target) = (link.parent()?, target.parent()?);
    }
    let candidate = rebase(path, target, link)?;
    let same = winc_config::files::canonicalize(&candidate).is_ok_and(|c| c == path);
    same.then_some(candidate)
}

/// `a` 与 `b` 是否为同一个目录：写法相同，或解开符号链接后相同。
///
/// 写法不同时访问文件系统；任一路径无法规范化时按不同处理。
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || winc_config::files::canonicalize(a)
            .is_ok_and(|a| winc_config::files::canonicalize(b).is_ok_and(|b| a == b))
}

/// 返回规范化后的绝对路径，解析符号链接（例如 macOS 上 `/var` 解析为 `/private/var`）。
///
/// 文件不存在时，规范化其所在目录并保留原文件名，使占位标签的路径也能与已有路径比较；
/// 所在目录同样无法规范化时返回原路径，只去掉 Windows 上不必要的 `\\?\` 前缀，与文件建立之后的
/// 写法一致。
pub fn canonical_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = winc_config::files::canonicalize(path) {
        return canonical;
    }

    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => winc_config::files::canonicalize(parent).map_or_else(
            |_| winc_config::files::simplify_verbatim(path.to_path_buf()),
            |parent| parent.join(name),
        ),
        _ => path.to_path_buf(),
    }
}
