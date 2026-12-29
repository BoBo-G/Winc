//! 共享 SSH 连接的断开与恢复。每台主机同时只发起一次重试，各窗口保留原工作区。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use winc_backend::{Target, remote};

use super::{Shared, Winc, WindowKey};

/// 网络恢复初期尽快接回，长时间离线时每分钟最多尝试一次。单位为秒。
const DELAYS: [u64; 5] = [2, 5, 10, 30, 60];

#[derive(Debug)]
pub(super) struct Retry {
    /// 该主机的虚拟根。事件循环检查窗口归属时不重复构造路径。
    root: PathBuf,
    /// 用户取消或需要交互时暂停，直到手动连接成功或最后一个目录关闭。
    due: Option<Instant>,
    step: usize,
    /// 发起连接的窗口可能先关闭，重试结果由主机接收。
    active: Option<(remote::Abort, Receiver<bool>)>,
}

impl Retry {
    fn cancel(&mut self) {
        if let Some((abort, _)) = self.active.take() {
            abort.abort();
        }
    }
}

impl Shared {
    /// 是否还有其他窗口使用该主机。目录快照在事件结束时刷新，需排除刚关闭目录的窗口。
    pub(crate) fn other_window_on(&self, target: &Target, except: Option<WindowKey>) -> bool {
        let root = winc_backend::virtual_path(target, b"/");
        // 附加目录与主目录必须位于同一主机，见 Workspace::add_folder。
        self.roots
            .borrow()
            .iter()
            .any(|(key, folder)| Some(*key) != except && folder.starts_with(&root))
    }

    /// 登记断线的主机。重复通知和切回窗口都不能绕过退避或取消。
    pub(crate) fn begin_recovery(&self, target: Target) {
        self.reconnect
            .borrow_mut()
            .entry(target)
            .or_insert_with_key(|host| Retry {
                root: winc_backend::virtual_path(host, b"/"),
                due: Some(Instant::now()),
                step: 0,
                active: None,
            });
    }

    /// 是否由事件循环负责恢复端口转发和各窗口的目录。
    pub(crate) fn recovery_pending(&self, target: &Target) -> bool {
        self.reconnect.borrow().contains_key(target)
    }

    /// 返回本轮登录专用的通道。主动断开后，旧任务的结果不会传给下次登录。
    pub(crate) fn recovering(&self, target: &Target, abort: remote::Abort) -> Option<Sender<bool>> {
        let mut pending = self.reconnect.borrow_mut();
        let retry = pending.get_mut(target)?;
        let (send, receive) = mpsc::channel();
        retry.active = Some((abort, receive));
        Some(send)
    }

    /// 暂停其他窗口对同一主机的自动登录。
    pub(crate) fn pause_recovery(&self, target: &Target) {
        if let Some(retry) = self.reconnect.borrow_mut().get_mut(target) {
            retry.due = None;
        }
    }

    /// 取消一台主机的重试。关闭远程模块时传入 `None`，取消全部。
    pub(crate) fn stop_recovery(&self, target: Option<&Target>) {
        self.reconnect.borrow_mut().retain(|host, retry| {
            if target.is_some_and(|target| target != host) {
                return true;
            }
            retry.cancel();
            false
        });
    }
}

impl Winc {
    /// 用事件循环的唤醒时刻安排重试。等待连接结果或用户输入期间由相应事件唤醒。
    pub(crate) fn retry_remotes(&mut self, now: Instant) -> Option<Instant> {
        let mut pending = self.shared.reconnect.borrow_mut();
        if pending.is_empty() {
            return None;
        }
        let mut next = None;
        let mut starts = Vec::new();
        let mut restored = Vec::new();
        pending.retain(|target, retry| {
            let uses = |slot: &super::Slot| {
                slot.app.target_allowed(target)
                    && slot
                        .app
                        .editor
                        .root()
                        .is_some_and(|p| p.starts_with(&retry.root))
            };
            if !self.windows.iter().any(uses) {
                retry.cancel();
                return false;
            }
            if self
                .windows
                .iter()
                .any(|slot| slot.app.connecting_host() == Some(target))
            {
                return true;
            }
            let result = if let Some((abort, result)) = &retry.active {
                let pause = match result.try_recv() {
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => true,
                    Ok(asked) => asked,
                };
                Some((abort.is_aborted(), pause))
            } else {
                None
            };
            if remote::is_connected(target) {
                restored.push((target.clone(), std::mem::take(&mut retry.root)));
                return false;
            }
            if let Some((canceled, pause)) = result {
                retry.active = None;
                // 用户刚取消时，晚到的网络错误不能恢复重试。
                if canceled || retry.due.is_none() {
                    retry.due = None;
                    return true;
                }
                retry.due = (!pause).then(|| now + Duration::from_secs(DELAYS[retry.step]));
                retry.step = (retry.step + 1).min(DELAYS.len() - 1);
                for slot in self.windows.iter_mut().filter(|slot| uses(slot)) {
                    slot.app.remote_lost(target);
                }
            }
            if let Some(due) = retry.due {
                if due > now {
                    next = Some(next.map_or(due, |when: Instant| when.min(due)));
                } else if let Some(index) = self
                    .windows
                    .iter()
                    .position(|slot| uses(slot) && slot.app.can_retry_remote())
                {
                    starts.push(index);
                }
            }
            true
        });
        // 连接和刷新都可能再次访问重试表，调用前先释放借用。
        drop(pending);
        for index in starts {
            self.windows[index].app.retry_remote(true);
        }
        for (target, root) in restored {
            let users = self
                .windows
                .iter_mut()
                .filter(|slot| slot.app.editor.root().is_some_and(|p| p.starts_with(&root)));
            for (index, slot) in users.enumerate() {
                if index == 0 {
                    slot.app.restore_port_forwards(&target);
                }
                slot.app.remote_restored();
            }
        }
        next
    }
}
