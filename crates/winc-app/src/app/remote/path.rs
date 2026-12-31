//! 解析连接时给出的远端目录或项目文件，并用同一连接的主目录展开面板中的路径。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use winc_backend::Target;
use winc_backend::remote::{self, Connection, Exec};

use super::{Outcome, Reached, read_project};

/// 取得目录在远端的真实路径的脚本，参数是用户输入的目录或项目文件。
///
/// 先输出以 NUL 分隔的主目录，再输出解析结果，避免再发一次请求。
/// 相对路径和以 `~/` 开头的路径相对于主目录，空的输入表示主目录；`pwd -P` 给出不经过符号
/// 链接的路径。是文件时给出所在目录的真实路径加文件名，退出码为 [`FILE`]。不存在时依次给出
/// 主目录、该目录的绝对路径和仍然存在的最近一级上级目录（进不去时为主目录），各占一行，退出码
/// 为 [`MISSING`]。
const RESOLVE: &str = concat!(
    r#"p=$1; case $p in ""|"~") p=. ;; "~/"*) p=${p#"~/"} ;; esac; "#,
    r#"if [ -n "$HOME" ] && cd -P 2>/dev/null; then h=$PWD; printf '%s\0' "$h"; "#,
    r#"else cd / || exit 1; h=/; printf '\0'; fi; "#,
    r#"if [ -f "$p" ]; then cd -- "$(dirname -- "$p")" || exit 1; "#,
    r#"printf '%s/%s\n' "$(pwd -P)" "$(basename -- "$p")"; exit 4; fi; "#,
    r#"if [ -e "$p" ]; then cd -- "$p" && pwd -P; exit; fi; "#,
    r#"case $p in /*) w=$p ;; *) w=$h/$p ;; esac; printf '%s\n%s\n' "$h" "$w"; "#,
    r#"while [ ! -d "$p" ]; do p=$(dirname -- "$p"); done; "#,
    r#"cd -- "$p" 2>/dev/null || cd 2>/dev/null || cd /; pwd -P; exit 3"#,
);

/// [`RESOLVE`] 在目录不存在时的退出码。
const MISSING: i32 = 3;

/// [`RESOLVE`] 在给出的路径是文件时的退出码。
const FILE: i32 = 4;

/// 固定取得路径时使用的连接，重连后不把旧连接的结果写入新连接。
fn connection(target: &Target) -> Option<Arc<Connection>> {
    remote::connection_to(target)?.upgrade()
}

/// 返回 `folder` 在 `target` 上的真实路径所对应的虚拟路径；不存在时给出最近一级上级目录，
/// 不是目录或无法进入时返回原因。
pub(super) fn resolve(
    target: &Target,
    folder: &str,
    abort: &remote::Abort,
) -> std::io::Result<Outcome> {
    let connection = connection(target).ok_or(std::io::ErrorKind::NotConnected)?;
    let exec = if connection.host().is_windows() {
        Exec::this_server().arg("resolve").arg(folder).arg("--home")
    } else {
        Exec::new("sh")
            .arg("-c")
            .arg(RESOLVE)
            .arg("winc")
            .arg(folder)
    };
    let output = connection.exec_at_root(exec, &|| abort.is_aborted())?;
    let text = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    // Windows 服务未返回主目录前缀时，只有查询主目录本身才可复用结果。
    let text = if let Some(end) = text.iter().position(|&b| b == 0) {
        connection.remember_home(&text[..end]);
        &text[end + 1..]
    } else {
        if matches!(folder, "" | "~") && output.code == Some(0) {
            connection.remember_home(text);
        }
        text
    };
    let path = |bytes| winc_backend::virtual_path(target, bytes);
    Ok(match output.code {
        Some(0) => Ok(Reached::Folder(path(text))),
        Some(FILE) => Ok(read_project(path(text))),
        Some(MISSING) => {
            let mut lines = text.splitn(3, |&b| b == b'\n');
            let mut next = || path(lines.next().unwrap_or_default());
            let (home, wanted, nearest) = (next(), next(), next());
            Ok(Reached::Missing {
                wanted,
                home,
                nearest,
            })
        }
        _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    })
}

/// 返回目录 `dir` 中名为 `name` 的子目录的路径。
pub(super) fn child(dir: &str, name: &str) -> String {
    match dir {
        "/" => format!("/{name}"),
        _ => format!("{dir}/{name}"),
    }
}

/// 只读取当前连接的主目录，不在输入时等待远端应答。
pub(super) fn remote_home(target: &Target) -> String {
    connection(target)
        .and_then(|connection| connection.home().map(str::to_owned))
        .unwrap_or_default()
}

/// 单独的波浪号或其后紧跟斜杠才表示主目录。
pub(in crate::app) fn home_relative(input: &str) -> bool {
    input == "~" || input.starts_with("~/")
}

/// 展开快速打开中的主目录路径。单独的波浪号是目录，主目录未知时也不提供文件候选。
pub(in crate::app) fn home_path(root: &Path, query: &str) -> Option<String> {
    if query == "~" {
        return None;
    }
    let target = winc_backend::locate(root)?.target;
    expand_home(query, connection(&target)?.home()?)
}

/// 远端项目打开时，把快速打开中输入的 POSIX 绝对路径按当前远端主机解析为虚拟路径。
///
/// 不访问网络（界面线程禁止阻塞）；文件是否存在交由打开流程异步确认。不是绝对路径、以 `/` 结尾
/// 或解析为根目录时返回 `None`。
pub(in crate::app) fn typed_file(root: &Path, query: &str) -> Option<PathBuf> {
    let query = query.trim();
    if !query.starts_with('/') || query.ends_with('/') {
        return None;
    }
    let resolved = winc_backend::resolve(root, query)?;
    winc_backend::locate(&resolved)
        .is_some_and(|loc| !loc.name().is_empty())
        .then_some(resolved)
}

/// 只展开路径开头的主目录标记。主目录未知时返回 `None`，避免误用根目录。
pub(super) fn expand_home(typed: &str, home: &str) -> Option<String> {
    if !home_relative(typed) {
        return Some(typed.to_owned());
    }
    if home.is_empty() {
        return None;
    }
    Some(match typed.strip_prefix("~/") {
        Some(rest) => child(home, rest),
        None => home.to_owned(),
    })
}
