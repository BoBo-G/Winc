//! 终端启动时的连接目标，以及远端终端中 `winc` 命令发出的打开请求。
//!
//! 请求由集成脚本经 OSC 777 发出，辅助进程核对会话随机数和路径后转为 [`Event::Open`]。

use std::path::Path;

use super::*;
use crate::app::NoticeKind;

impl TermTab {
    /// 本机启动的 WSL 只影响终端输入，不参与远端文件打开或主机标签的处理。
    pub(super) fn set_launch_target(
        &mut self,
        target: Option<winc_backend::Target>,
        open_host: Option<&winc_backend::Target>,
        launch: &helper::Launch,
    ) {
        self.local_wsl = launch.local_wsl(cfg!(windows)).map(str::to_owned);
        self.set_host_shown(target.is_some() && target.as_ref() != open_host);
        self.set_remote_target(target);
    }

    /// 记下启动终端时连接的远端目标并更新标签上的主机名。
    pub(crate) fn set_remote_target(&mut self, target: Option<winc_backend::Target>) {
        self.remote_target = target;
        self.refresh_remote_label();
    }

    /// 只采用启动时确定的发行版，不能从程序上报的当前目录推断 shell。
    pub(super) fn wsl_distro(&self) -> Option<&str> {
        match &self.remote_target {
            Some(target) => target.distro(),
            None => self.local_wsl.as_deref(),
        }
    }
}

impl App {
    fn terminal_pane(&self, id: u16) -> Option<&TermTab> {
        self.terminal
            .all_tabs()
            .flat_map(TermTab::panes)
            .find(|pane| pane.id == id)
    }

    /// 终端 `id`（可以是拆分出的）启动时连接的远端目标。本机启动的终端没有远端目标。
    ///
    /// 取来源终端的连接，不取活动终端或工作区：两者可能在另一台主机上。
    pub(super) fn terminal_remote_target(&self, id: u16) -> Option<winc_backend::Target> {
        self.terminal_pane(id)?.remote_target.clone()
    }

    /// 文件和网址打开请求只来自安装了集成脚本的 Unix 远端终端。
    fn terminal_open_target(&self, id: u16) -> Option<winc_backend::Target> {
        self.terminal_remote_target(id).filter(|target| {
            !winc_backend::remote::host(target).is_some_and(winc_backend::remote::Host::is_windows)
        })
    }

    /// 没有连接时文件和管道都无法读取，避免留下空标签。
    fn connected_terminal(
        &mut self,
        id: u16,
    ) -> Option<(winc_backend::Target, winc_backend::remote::Session)> {
        let target = self.terminal_open_target(id)?;
        let session = self.terminal_session(&target)?;
        Some((target, session))
    }

    /// 打开文件和上传附件都固定在请求时的连接上。
    pub(super) fn terminal_session(
        &mut self,
        target: &winc_backend::Target,
    ) -> Option<winc_backend::remote::Session> {
        let Some(session) = winc_backend::remote::Session::capture(target) else {
            self.notify(
                NoticeKind::Error,
                t!("workspace-remote-lost", host = target.display_name()),
            );
            return None;
        };
        Some(session)
    }

    /// 终端报告的绝对路径属于启动时连接的主机。独立远端终端用自己的目录解析相对路径。
    pub(in crate::app) fn terminal_root(&self, id: u16) -> Option<PathBuf> {
        let pane = self.terminal_pane(id)?;
        let root = self.editor.root();
        if pane.remote_target == self.open_folder_host() {
            return root.map(PathBuf::from);
        }
        let target = pane.remote_target.as_ref()?;
        let cwd = bytes_path(&pane.cwd);
        Some(match winc_backend::locate(&cwd) {
            Some(at) if &at.target == target => cwd,
            _ => winc_backend::virtual_path(target, b"/"),
        })
    }

    /// 只接受来自终端所在主机的路径。远端不在界面线程查询磁盘，明确的路径由打开时异步读取。
    pub(super) fn terminal_target(&self, root: Option<&Path>, path: &Path, explicit: bool) -> bool {
        let Some(at) = winc_backend::locate(path) else {
            return !root.is_some_and(winc_backend::is_remote) && winc_backend::fs::exists(path);
        };
        root.and_then(winc_backend::locate)
            .is_some_and(|dir| dir.target == at.target)
            && (explicit || self.known_folder(path).is_some())
    }

    /// 打开的目录所在的远端主机，没有打开目录或目录在本机时为 `None`。
    pub(super) fn open_folder_host(&self) -> Option<winc_backend::Target> {
        let at = self.editor.root().and_then(winc_backend::locate);
        at.map(|at| at.target)
    }

    /// 按打开的目录所在的主机重新决定各终端标签上是否显示主机，并按当前语言重新生成标签。
    pub(in crate::app) fn sync_terminal_labels(&mut self) {
        let own = self.open_folder_host();
        let t = &mut self.terminal;
        let groups = t.groups.iter_mut().flat_map(|group| group.tabs.iter_mut());
        for tab in t.tabs.iter_mut().chain(groups) {
            let others = tab
                .split
                .iter_mut()
                .flat_map(|split| split.others.iter_mut());
            for pane in others {
                pane.set_host_shown(pane.remote_target.is_some() && pane.remote_target != own);
            }
            tab.set_host_shown(tab.remote_target.is_some() && tab.remote_target != own);
        }
    }

    /// 在终端 `id` 所连的主机上打开 `path`：目录按窗口设置打开，文件在本窗口打开并转到
    /// `line` 行 `col` 列（从 1 起，0 表示未指定）。
    ///
    /// 来源终端没有远端目标、目标是 Windows 主机或路径不合法时忽略请求，连接已断开时提示错误。
    pub(super) fn terminal_open(
        &mut self,
        id: u16,
        path: &[u8],
        directory: bool,
        line: u64,
        col: u64,
    ) {
        // 辅助进程已校验路径；主程序仍逐项核对，不依赖对端的实现。
        if !winc_pty::protocol::is_remote_open_path(path) {
            return;
        }
        let Some((target, _)) = self.connected_terminal(id) else {
            return;
        };

        let path = winc_backend::virtual_path(&target, path);
        if directory {
            self.open_folder(&path);
            return;
        }
        let pos = pos_from_1based(line, col);
        self.open_path_or_new(&path, pos);
        self.raise();
    }

    /// 远端 `GIT_EDITOR` 或 `winc --wait` 请求：打开文件并经独占 FIFO 等待标签全部关闭后返回 `ok`。
    pub(super) fn terminal_open_wait(
        &mut self,
        id: u16,
        fifo: &[u8],
        files: &[(Vec<u8>, u64, u64)],
    ) {
        if !winc_pty::protocol::is_remote_fifo_path(fifo, b"wait")
            || files.is_empty()
            || files.len() > 64
            || !files
                .iter()
                .all(|(path, _, _)| winc_pty::protocol::is_remote_open_path(path))
        {
            return;
        }
        let Some((target, session)) = self.connected_terminal(id) else {
            return;
        };
        let targets: Vec<crate::cli::Target> = files
            .iter()
            .map(|(path, line, col)| crate::cli::Target {
                path: winc_backend::virtual_path(&target, path),
                pos: pos_from_1based(*line, *col),
            })
            .collect();
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        self.sync_documents(|path| targets.iter().any(|t| t.path == path));
        self.open_files_for_caller(&targets, Some(answer_tx));
        let waiting = !matches!(
            answer_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
        spawn_remote_wait(session, fifo.to_vec(), waiting, answer_rx);
    }

    /// 标准输入只能从原终端所在的主机读取，不把管道路径交给普通文件或保存流程。
    pub(super) fn terminal_stdin(&mut self, id: u16, path: &[u8]) {
        if !winc_pty::protocol::is_remote_stdin_path(path) {
            return;
        }
        let Some((_, session)) = self.connected_terminal(id) else {
            return;
        };
        self.open_remote_stdin(session, path);
        self.raise();
    }

    /// 打开远端终端 `id` 中 `$BROWSER` 助手发出的网址：指向回环地址时先转发端口再在本机打开，
    /// 其余合法网址交给系统默认浏览器。
    ///
    /// 来源终端不是 Unix 远端终端（SSH、容器、WSL）或网址不合法时忽略请求。
    pub(super) fn terminal_open_url(&mut self, id: u16, url: &str) {
        if let Some(target) = self.terminal_open_target(id)
            && winc_pty::protocol::is_remote_open_url(url)
        {
            self.open_url_for_target(Some(target), url);
            self.request_redraw();
        }
    }
}

/// 将 1 起算的行列号转为编辑器的跳转位置；`line == 0` 表示未指定位置。
fn pos_from_1based(line: u64, col: u64) -> Option<winc_editor::goto::TargetPos> {
    (line > 0).then(|| {
        let line = i64::try_from(line).unwrap_or(i64::MAX);
        let col = (col > 0).then(|| usize::try_from(col).unwrap_or(usize::MAX));
        winc_editor::goto::TargetPos::point(line, col)
    })
}

/// 路径单独传参，禁止把普通文件或符号链接当作等待管道。先向 stdout 与 fd 3 发送 `.\n` 确认
/// 已接通，再等待主程序经 stdin 送来结果行（`ok` 或关闭）。
const WAIT_PIPE: &str = r#"
[ -p "$1" ] && [ ! -L "$1" ] && [ ! -L "${1%/*}" ] || exit 1
exec 3> "$1" || exit 1
if [ -d /dev/fd ]; then [ -p /dev/fd/3 ] || exit 1; fi
printf '.\n'
printf '.\n' >&3 || exit 1
IFS= read -r status || exit 1
printf '%s\n' "$status" >&3 || exit 1
"#;

/// 在后台线程通过远端 `WAIT_PIPE` 保持 FIFO 直到所有等待的标签关闭。
fn spawn_remote_wait(
    session: winc_backend::remote::Session,
    fifo: Vec<u8>,
    waiting: bool,
    answer_rx: std::sync::mpsc::Receiver<bool>,
) {
    let _ = std::thread::Builder::new()
        .name("winc-remote-wait".into())
        .spawn(move || {
            use std::io::{Read, Write};
            use std::time::{Duration, Instant};

            let exec = winc_backend::remote::Exec::new("sh")
                .arg("-c")
                .arg(WAIT_PIPE)
                .arg("winc-wait")
                .arg(fifo)
                .keep_stdin();
            let Ok(mut running) = session.spawn_at_root(exec, &|| !session.current()) else {
                return;
            };
            running.forward_stderr(|_| {});
            let mut feed = running.input();
            running.read_until(Some(Instant::now() + Duration::from_secs(35)));
            let mut ready = [0; 2];
            if running.read_exact(&mut ready).is_err() || ready != *b".\n" {
                return;
            }
            running.read_until(None);
            if waiting {
                while answer_rx.recv().is_ok() {}
                if session.current() {
                    let _ = feed.write_all(b"ok\n");
                }
            }
            drop(feed);
            // 等待远端脚本读完结果行、写入 FIFO 并退出，避免提前丢弃 `running` 终止进程。
            running.read_until(Some(Instant::now() + Duration::from_secs(5)));
            let _ = std::io::copy(&mut running, &mut std::io::sink());
        });
}
