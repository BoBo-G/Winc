//! 命令「终端：转到最近使用的目录」：按会话环境（本机、SSH/容器、本地 WSL）记录并隔离
//! 最近访问过的目录，通过快速选择器筛选后向空闲的 shell 发送 `cd` 命令。

use std::collections::HashMap;

use winc_i18n::t;

use super::blocks::rerun_bytes;
use super::helper::bytes_path;
use super::run::{self, ShellKind};
use super::{App, Focus, TermTab};
use crate::app::input::palette::{matched, needle, rate};
use crate::app::workspace::picker::{PickerMode, home_dir};
use crate::app::workspace::recent::folder_rank;

/// 每个会话环境最多保留的最近目录数量。
const MAX_RECENT_DIRS: usize = 64;

/// 终端目录历史的隔离范围：本机、远端目标、本机 `wsl.exe` 发行版互不相通。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::app) enum DirScope {
    Local,
    Remote(winc_backend::Target),
    LocalWsl(String),
}

/// 快速选择器中列出的终端最近目录快照。
#[derive(Debug)]
pub(crate) struct TerminalDirs {
    /// 打开选择器时的目标终端标签 `(id, instance)`。
    tab: (u16, u64),
    /// 是否为远端或 WSL 会话（决定图标与 `~` 缩写）。
    pub(crate) remote: bool,
    /// 最近访问过的目录（不含当前目录），按最近优先排列。
    pub(crate) dirs: Vec<String>,
}

impl TermTab {
    /// 返回该终端目录历史所属的隔离范围。
    pub(super) fn dir_scope(&self) -> DirScope {
        if let Some(target) = &self.remote_target {
            DirScope::Remote(target.clone())
        } else if let Some(distro) = &self.local_wsl {
            DirScope::LocalWsl(distro.clone())
        } else {
            DirScope::Local
        }
    }
}

fn is_windows_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_root(path: &str) -> bool {
    path.strip_suffix(['/', '\\']).is_some_and(is_windows_drive)
}

/// 将路径规范化为适合发送给 shell 的目录字符串；空值或含控制字符时返回 `None`。
fn normalize_dir(raw: String) -> Option<String> {
    if raw.is_empty() || raw.contains(['\r', '\n', '\0']) {
        return None;
    }
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return raw.starts_with('/').then(|| "/".to_owned());
    }
    if is_windows_drive(trimmed) && raw.len() > 2 {
        return Some(raw[..3].to_owned());
    }
    Some(trimmed.to_owned())
}

/// 提取终端标签当前的 shell 工作目录。
fn shell_cwd(tab: &TermTab) -> Option<String> {
    if tab.cwd.is_empty() {
        return None;
    }
    let path = bytes_path(&tab.cwd);
    let raw = if tab.remote_target.is_some() {
        let loc = winc_backend::locate(&path)?;
        if winc_backend::remote::host(&loc.target)
            .is_some_and(winc_backend::remote::Host::is_windows)
        {
            winc_backend::host_path::windows_text(&loc.path)?
        } else {
            String::from_utf8(loc.path).ok()?
        }
    } else if tab.local_wsl.is_some() {
        winc_editor::wsl::locate(&path)?.path
    } else {
        std::str::from_utf8(&tab.cwd).ok()?.to_owned()
    };
    normalize_dir(raw)
}

/// 去重并将 `dir` 放到该范围历史列表的首位。
fn record_dir(history: &mut HashMap<DirScope, Vec<String>>, scope: DirScope, dir: String) {
    let Some(dir) = normalize_dir(dir) else {
        return;
    };
    let list = history.entry(scope).or_default();
    if list.first() == Some(&dir) {
        return;
    }
    list.retain(|existing| existing != &dir);
    list.insert(0, dir);
    list.truncate(MAX_RECENT_DIRS);
}

/// 将 `tab` 当前工作目录记录到 `history`。
pub(super) fn record_tab_cwd(history: &mut HashMap<DirScope, Vec<String>>, tab: &TermTab) {
    if tab.run.is_some() {
        return;
    }
    if let Some(dir) = shell_cwd(tab) {
        record_dir(history, tab.dir_scope(), dir);
    }
}

/// 推断终端标签当前正在运行的 shell 类别，用于生成安全的 `cd` 命令。
fn shell_kind_for_tab(tab: &TermTab, configured_shell: Option<&str>) -> ShellKind {
    let remote_windows = tab.remote_target.as_ref().is_some_and(|target| {
        winc_backend::remote::host(target).is_some_and(winc_backend::remote::Host::is_windows)
    });
    if remote_windows {
        for candidate in [tab.process.as_str(), tab.shell.as_deref().unwrap_or("")] {
            let kind = run::shell_kind(candidate.trim().trim_start_matches('-').as_bytes());
            if matches!(
                kind,
                ShellKind::Cmd | ShellKind::PowerShell | ShellKind::Fish | ShellKind::Nu
            ) {
                return kind;
            }
        }
        return ShellKind::PowerShell;
    }
    if tab.remote_target.is_some() || tab.local_wsl.is_some() {
        for candidate in [tab.process.as_str(), tab.shell.as_deref().unwrap_or("")] {
            let kind = run::shell_kind(candidate.trim().trim_start_matches('-').as_bytes());
            if matches!(kind, ShellKind::Fish | ShellKind::Nu) {
                return kind;
            }
        }
        return ShellKind::Posix;
    }
    let process = tab.process.trim().trim_start_matches('-');
    let candidate = if !process.is_empty() {
        Some(process)
    } else {
        tab.shell.as_deref().or(configured_shell)
    };
    match candidate {
        Some(program) if !program.trim().is_empty() => run::shell_kind(program.as_bytes()),
        _ if cfg!(windows) => ShellKind::PowerShell,
        _ => ShellKind::Posix,
    }
}

/// 为指定 shell 生成切换目录的命令字符串。
fn cd_command(dir: &str, kind: ShellKind) -> String {
    match kind {
        ShellKind::Cmd => format!("cd /d \"{}\"", dir.replace('"', "\"\"")),
        ShellKind::PowerShell => format!("cd -LiteralPath '{}'", run::powershell_single(dir)),
        ShellKind::Nu => format!("cd {}", run::quote(dir, kind)),
        ShellKind::Posix | ShellKind::Wsl | ShellKind::Fish => {
            format!("cd -- {}", run::quote(dir, kind))
        }
    }
}

/// 把目录拆为 `(目录名, 上级目录)` 供展示和搜索；本机路径的上级目录以 `$HOME` 开头时缩写为 `~`。
fn dir_label(dir: &str, local: bool) -> (String, String) {
    let (name, parent) = if dir == "/" || is_windows_root(dir) {
        (dir, "")
    } else if let Some(at) = dir.rfind(['/', '\\']) {
        let name = &dir[at + 1..];
        let parent = if at == 0 && dir.starts_with('/') {
            "/"
        } else {
            &dir[..at]
        };
        (name, parent)
    } else {
        (dir, "")
    };
    let parent = if local && !parent.is_empty() {
        shorten_home(parent)
    } else {
        parent.to_owned()
    };
    (name.to_owned(), parent)
}

fn shorten_home(parent: &str) -> String {
    let Some(home) = home_dir() else {
        return parent.to_owned();
    };
    let Some(home_str) = home.to_str() else {
        return parent.to_owned();
    };
    let home_trimmed = home_str.trim_end_matches(['/', '\\']);
    if home_trimmed.is_empty() {
        return parent.to_owned();
    }
    if parent == home_trimmed {
        return "~".to_owned();
    }
    if let Some(rest) = parent.strip_prefix(home_trimmed)
        && rest.starts_with(['/', '\\'])
    {
        return format!("~{rest}");
    }
    parent.to_owned()
}

impl App {
    /// 校验当前活动终端是否仍为可安全发送 `cd` 命令的目标标签。
    fn cd_target_tab(&self, expected: Option<(u16, u64)>) -> Result<&TermTab, &'static str> {
        let Some(tab) = self.terminal.tab() else {
            return Err(t!("terminal-recent-dirs-unavailable"));
        };
        if tab.ended.is_some()
            || self.terminal.crashed
            || expected.is_some_and(|target| (tab.id, tab.instance) != target)
        {
            return Err(t!("terminal-recent-dirs-unavailable"));
        }
        if !tab.is_idle_shell() {
            return Err(t!("terminal-recent-dirs-busy"));
        }
        Ok(tab)
    }

    /// 命令「终端：转到最近使用的目录」：列出当前终端会话环境中最近访问过的其他目录。
    pub(in crate::app) fn open_terminal_recent_dirs(&mut self) {
        if self.overlays.picker.open && self.overlays.picker.terminal_dirs().is_some() {
            self.picker_move(true);
            return;
        }
        let tab = match self.cd_target_tab(None) {
            Ok(tab) => tab,
            Err(msg) => {
                self.flash(msg);
                return;
            }
        };
        let target = (tab.id, tab.instance);
        let scope = tab.dir_scope();
        let remote = !matches!(scope, DirScope::Local);
        let current = shell_cwd(tab);
        if let Some(cur) = &current {
            record_dir(&mut self.terminal.recent_dirs, scope.clone(), cur.clone());
        }
        let dirs: Vec<String> = self
            .terminal
            .recent_dirs
            .get(&scope)
            .into_iter()
            .flatten()
            .filter(|dir| current.as_ref() != Some(dir))
            .cloned()
            .collect();
        if dirs.is_empty() {
            self.flash(t!("terminal-recent-dirs-empty"));
            return;
        }
        self.open_name_list(|picker| {
            picker.mode = PickerMode::TerminalDirs(TerminalDirs {
                tab: target,
                remote,
                dirs,
            });
        });
    }

    /// 按输入框查询筛选并排序当前终端的最近目录。
    pub(in crate::app) fn terminal_dirs_refresh(&mut self) {
        let Some(list) = self.overlays.picker.terminal_dirs() else {
            return;
        };
        let needle = needle(self.overlays.picker.input.text());
        let local = !list.remote;
        let mut ranked: Vec<(u8, usize)> = list
            .dirs
            .iter()
            .enumerate()
            .filter_map(|(i, dir)| {
                if needle.is_empty() {
                    return Some((0, i));
                }
                let (name, parent) = dir_label(dir, local);
                folder_rank(&needle, &name, &parent)
                    .or_else(|| rate(&needle, dir).map(|_| 4))
                    .map(|rank| (rank, i))
            })
            .collect();
        ranked.sort_by_key(|&(rank, _)| rank);
        self.overlays.picker.hits = ranked.into_iter().map(|(_, i)| i).collect();
    }

    /// 返回第 `row` 行（`Picker::hits` 下标）的 `(目录名, 上级目录, 名称高亮下标, 上级目录高亮下标)`。
    pub(crate) fn terminal_dir_row(
        &self,
        row: usize,
    ) -> Option<(String, String, Vec<usize>, Vec<usize>)> {
        let list = self.overlays.picker.terminal_dirs()?;
        let index = *self.overlays.picker.hits.get(row)?;
        let dir = list.dirs.get(index)?;
        let (name, parent) = dir_label(dir, !list.remote);
        let needle = needle(self.overlays.picker.input.text());
        if needle.is_empty() {
            return Some((name, parent, Vec::new(), Vec::new()));
        }
        let in_name = matched(&needle, &name);
        let in_parent = if in_name.is_empty() {
            matched(&needle, &parent)
        } else {
            Vec::new()
        };
        Some((name, parent, in_name, in_parent))
    }

    /// 确认选中的目录：重新校验目标终端仍为空闲 shell 后发送 `cd` 命令。
    pub(in crate::app) fn terminal_dirs_accept(&mut self) {
        let selection = self.overlays.picker.terminal_dirs().and_then(|list| {
            let index = *self
                .overlays
                .picker
                .hits
                .get(self.overlays.picker.selected)?;
            let dir = list.dirs.get(index)?.clone();
            Some((list.tab, dir))
        });
        self.close_picker();
        let Some((target, dir)) = selection else {
            return;
        };
        let tab = match self.cd_target_tab(Some(target)) {
            Ok(tab) => tab,
            Err(msg) => {
                self.flash(msg);
                return;
            }
        };
        let kind = shell_kind_for_tab(tab, self.config.terminal_shell.as_deref());
        let cmd = cd_command(&dir, kind);
        let bytes = rerun_bytes(&cmd, tab.modes);
        self.terminal_input(bytes);
        self.set_focus(Focus::Terminal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_directory_labels_preserve_utf8_and_drive_roots() {
        assert_eq!(dir_label("/é", false), ("é".into(), "/".into()));
        for root in ["C:\\", "D:/"] {
            assert_eq!(dir_label(root, false), (root.into(), String::new()));
        }
    }

    #[test]
    fn scope_isolation_dedup_and_cd_quoting() {
        let mut history = HashMap::new();
        let ssh = DirScope::Remote(winc_backend::Target::new("devbox").unwrap());
        let wsl = DirScope::LocalWsl("Ubuntu".into());

        record_dir(&mut history, DirScope::Local, "/work/a/".into());
        record_dir(&mut history, DirScope::Local, "/work/b".into());
        record_dir(&mut history, DirScope::Local, "/work/a".into());
        record_dir(&mut history, DirScope::Local, "/bad\nrm -rf /".into());
        record_dir(&mut history, DirScope::Local, "///".into());
        record_dir(&mut history, DirScope::Local, "C:\\\\".into());
        record_dir(&mut history, ssh.clone(), "/srv/app".into());
        record_dir(&mut history, wsl.clone(), "/home/u/proj".into());

        assert_eq!(
            history[&DirScope::Local],
            ["C:\\", "/", "/work/a", "/work/b"]
        );
        assert_eq!(history[&ssh], ["/srv/app"]);
        assert_eq!(history[&wsl], ["/home/u/proj"]);

        assert_eq!(
            cd_command("/tmp/my dir", ShellKind::Posix),
            "cd -- '/tmp/my dir'"
        );
        assert_eq!(cd_command("-weird", ShellKind::Posix), "cd -- -weird");
        assert_eq!(
            cd_command("C:\\my dir", ShellKind::Cmd),
            "cd /d \"C:\\my dir\""
        );
        assert_eq!(cd_command("C:\\", ShellKind::Cmd), "cd /d \"C:\\\"");
        assert_eq!(
            cd_command("C:\\[proj]\\a'b", ShellKind::PowerShell),
            "cd -LiteralPath 'C:\\[proj]\\a''b'"
        );
        assert_eq!(cd_command("/a/b'c", ShellKind::Fish), "cd -- '/a/b\\'c'");
        assert_eq!(cd_command("/a/b\"c", ShellKind::Nu), "cd \"/a/b\\\"c\"");
    }
}
