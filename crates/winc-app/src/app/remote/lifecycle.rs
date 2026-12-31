//! 远端会话的询问轮询、断线重连、取消与断开。

use super::*;

/// 同一轮连接中若上一条通知仍在排队，只覆盖进度，不重复唤醒界面。
#[derive(Default)]
pub(super) struct Updates(Mutex<Option<(Stage, Option<u8>)>>);

impl Updates {
    pub(super) fn record(&self, stage: Stage, percent: Option<u8>) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace((stage, percent))
            .is_none()
    }

    fn take(&self) -> Option<(Stage, Option<u8>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl RemoteState {
    /// 再次发起连接时保留当前主机的实际阶段，避免把安装进度改回「正在连接」。
    pub(super) fn connection_message(&self, target: &Target) -> String {
        let host = target.display_name();
        match self.progress {
            None => t!("workspace-remote-connecting", host = host),
            Some((Stage::Checking, _)) => t!("workspace-remote-checking", host = host),
            Some((Stage::Fetching, Some(percent))) => {
                t!(
                    "workspace-remote-downloading",
                    host = host,
                    percent = percent
                )
            }
            Some((Stage::Fetching, None)) => t!("workspace-remote-preparing", host = host),
            Some((Stage::Uploading, _)) => t!("workspace-remote-installing", host = host),
            Some((Stage::Starting, _)) => t!("workspace-remote-starting", host = host),
        }
    }

    pub(super) fn begin_attempt(&mut self) -> (Arc<Updates>, Sender<Question>) {
        let (send, receive) = channel();
        self.questions = Some(receive);
        self.declined = false;
        self.progress = None;
        self.updates = Arc::default();
        (Arc::clone(&self.updates), send)
    }
}

impl App {
    /// 处理 `ssh` 送达的输入请求；没有连接在进行时丢弃，askpass 程序按取消处理。
    pub(in crate::app) fn poll_remote_questions(&mut self) {
        while let Some(questions) = &self.remote.questions
            && let Ok(question) = questions.try_recv()
        {
            self.open_question(Asker::Remote, question);
        }
    }

    /// 收到中断通知或切回窗口时检查当前目录，忽略其他主机和已经恢复的连接。
    pub(in crate::app) fn check_remote(&mut self, closed: Option<&Target>) {
        self.code_watch_host();
        let Some(at) = self.editor.root().and_then(winc_backend::locate) else {
            return;
        };
        if closed.is_some_and(|host| host != &at.target)
            || !self.target_allowed(&at.target)
            || remote::is_connected(&at.target)
        {
            return;
        }
        if at.target.is_ssh() && self.link.key.is_some() {
            self.link.shared.begin_recovery(at.target);
        } else if !self.remote.paused && self.can_retry_remote() {
            self.retry_remote(true);
        }
    }

    /// 包括手动发起的连接，避免其他窗口同时向该主机发起重试。
    pub(crate) fn connecting_host(&self) -> Option<&Target> {
        self.remote.connecting.as_ref()
    }

    /// 不抢占用户正在填写的连接对话框。
    pub(crate) fn can_retry_remote(&self) -> bool {
        self.remote.connecting.is_none() && self.remote.form.is_none()
    }

    /// 只恢复当前工作区的连接。自动重试不询问口令，用户点「重新连接」时才询问。
    pub(crate) fn retry_remote(&mut self, quiet: bool) {
        if let Some(at) = self.editor.root().and_then(winc_backend::locate)
            && self.target_allowed(&at.target)
            && !remote::is_connected(&at.target)
        {
            let path = String::from_utf8_lossy(&at.path).into_owned();
            self.remote_open(at.target, path, After::Restore { quiet });
        }
    }

    /// 同一次中断只提示一次，后续自动重试不追加通知。
    pub(crate) fn remote_lost(&mut self, target: &Target) {
        if self.remote.lost.is_none()
            && let Some(root) = self.editor.root().map(Path::to_path_buf)
        {
            self.remote.lost = Some(root.clone());
            self.notify_with(
                NoticeKind::Error,
                t!("workspace-remote-lost", host = target.display_name()),
                NoticeAction::Reconnect(root),
            );
        }
    }

    /// 重连和切换目录后移除指向旧目录的操作。
    pub(in crate::app) fn clear_remote_loss(&mut self) {
        self.remote.paused = false;
        if let Some(root) = self.remote.lost.take() {
            self.dismiss_notices_with(&NoticeAction::Reconnect(root));
        }
    }

    /// 重新连接后按窗口获得焦点处理。断开期间主机系统未知，重新收集按系统筛选的插件贡献。
    pub(crate) fn remote_restored(&mut self) {
        self.clear_remote_loss();
        self.check_disk();
        self.restore_remote_picker();
        if self.plugins.is_some() {
            self.refresh_plugins();
        }
    }

    /// 记为正在连接 `devbox`，返回这次连接的中止入口；不启动 `ssh`。用到它的测试只在 Unix 上
    /// 编译。
    #[cfg(all(test, unix))]
    pub(in crate::app) fn begin_connection_for_test(&mut self) -> remote::Abort {
        let abort = remote::Abort::default();
        self.remote.abort = Some(abort.clone());
        self.remote.begin_attempt();
        self.remote.connecting = Target::new("devbox");
        abort
    }

    #[cfg(all(test, unix))]
    pub(in crate::app) fn set_connecting_folder_for_test(&mut self, folder: String) {
        self.remote.connecting_folder = folder;
    }

    /// 取消正在进行的连接（提示上的「取消」）：结束 `ssh`，后台的连接随即以失败返回；服务
    /// 进程已经启动、正在取得目录的路径时同样有效。
    pub(in crate::app) fn cancel_remote(&mut self) {
        if let Some(abort) = &self.remote.abort {
            if let Some(target) = &self.remote.connecting {
                self.link.shared.pause_recovery(target);
            }
            self.remote.declined = true;
            self.remote.questions = None;
            self.remote.progress = None;
            abort.abort();
            self.end_remote_questions();
            self.dismiss_notice(NoticeKey::Connect);
        }
    }

    /// 是否正在连接远端主机，以打开目录 `folder`。
    pub(crate) fn connecting_to(&self, folder: &Path) -> bool {
        let Some(target) = &self.remote.connecting else {
            return false;
        };
        self.remote.after == After::Open
            && winc_backend::locate(folder).is_some_and(|at| {
                at.target == *target && at.path == self.remote.connecting_folder.as_bytes()
            })
    }

    /// 命令「断开 SSH 连接」先走正常的关闭流程，允许用户保存文档或取消。
    pub(in crate::app) fn remote_disconnect(&mut self) {
        let target = (self.editor.root())
            .and_then(winc_backend::locate)
            .map(|location| location.target);
        let Some(target) = target else {
            return;
        };
        self.request_folder_close(Some(target));
    }

    /// 只在最后一个使用者关闭目录后断开，保留其他窗口的终端、端口转发和语言服务器。
    pub(in crate::app) fn disconnect_unused(&mut self, target: &Target) {
        let shared = self.link.shared.other_window_on(target, self.link.key);
        if self.connecting_host() == Some(target) {
            // 已确认关闭目录，晚到的手动连接也不能重新打开它。其他窗口仍在使用时允许连接完成。
            self.remote.after = After::Restore { quiet: true };
            if !shared {
                self.cancel_remote();
            }
        }
        if shared {
            return;
        }
        self.link.shared.stop_recovery(Some(target));
        remote::disconnect(target);
    }

    /// 关闭 SSH 远程模块时调用：断开全部非 WSL 的远端连接（WSL 为本机子系统，不受该开关影响）。
    pub(in crate::app) fn stop_remote(&mut self) {
        self.clear_remote_loss();
        if self
            .connecting_host()
            .is_some_and(|target| target.distro().is_none())
        {
            self.cancel_remote();
        }
        self.link.shared.stop_recovery(None);
        for target in remote::connected() {
            if target.distro().is_none() {
                remote::disconnect(&target);
            }
        }
    }

    /// 下载百分比只显示在正在连接的对话框里，不能借给同时打开的其他表单。
    pub(crate) fn remote_download_progress(&self) -> Option<u8> {
        let dialog = self.overlays.form_dialog.as_ref()?;
        if !matches!(dialog.kind, FormKind::Connect) || dialog.running.is_none() {
            return None;
        }
        match self.remote.progress {
            Some((Stage::Fetching, percent)) => percent,
            _ => None,
        }
    }

    /// 只接收当前连接的最新阶段；取消或结束后的迟到事件不重新显示进度。
    pub(in crate::app) fn remote_stage_changed(&mut self) {
        let (Some(progress), Some(target)) = (self.remote.updates.take(), &self.remote.connecting)
        else {
            return;
        };
        if self.remote.declined || self.remote.progress == Some(progress) {
            return;
        }
        self.remote.progress = Some(progress);
        if self.notices.shows(NoticeKey::Connect) {
            let message = self.remote.connection_message(target);
            self.pin_notice(NoticeKey::Connect, message, NoticeAction::CancelConnect);
        }
        self.request_redraw();
    }

    /// 取走这一轮的结果，先处理同时到达的取消，再决定是否重试。
    pub(super) fn take_connection(&mut self) -> Option<(Target, Outcome)> {
        let outcome = self
            .remote
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let outcome = outcome?;
        let target = self.remote.connecting.take()?;
        self.remote.questions = None;
        self.remote.progress = None;
        self.end_remote_questions();
        // 取消与完成同时发生时以取消为准：不打开用户已经放弃的目录。
        let aborted = (self.remote.abort.take()).is_some_and(|abort| abort.is_aborted());
        let outcome = match outcome {
            Ok(_) if aborted => Err(String::new()),
            other => other,
        };
        self.settle_remote_password(target.as_str(), outcome.is_ok());
        // 连接的提示到此为止；它的按钮已经没有可取消的对象。
        self.dismiss_notice(NoticeKey::Connect);
        if !matches!(self.remote.after, After::Restore { quiet: true })
            && let Err(error) = &outcome
            && (self.remote.declined || aborted || login_error(error).is_some())
        {
            self.link.shared.pause_recovery(&target);
        }
        Some((target, outcome))
    }
}
