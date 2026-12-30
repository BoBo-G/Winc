//! macOS 上从磁盘映像或被系统复制到随机位置运行时，询问是否将应用移到「应用程序」文件夹（见
//! `crate::macos::install`）。

use std::sync::atomic::{AtomicBool, Ordering};

use winc_i18n::t;

use super::*;
use crate::app::AlertButton;
use crate::macos::install::{self, Location};

/// 本进程是否已询问过：每次启动只询问一次，之后新开的窗口不询问。
static ASKED: AtomicBool = AtomicBool::new(false);

impl App {
    /// `NSBundle` 在主线程读取。解析原始 URL 和查询已挂载映像可能等待磁盘服务，
    /// 安装提示属于整个应用。探测期间首窗口可能关闭，结果交给仍在的当前窗口。
    pub(super) fn check_install_location(&self) {
        if self.state.stay_outside_applications || ASKED.swap(true, Ordering::Relaxed) {
            return;
        }
        let (Some(proxy), Some(path)) = (&self.link.proxy, install::candidate_path()) else {
            return;
        };
        let proxy = proxy.active();
        winc_editor::background::spawn_blocking(move || {
            let location = objc2::rc::autoreleasepool(|_| install::needs_install(&path));
            if let Some(location) = location {
                let _ = proxy.send_event(UserEvent::OfferMoveToApplications(location));
            }
        });
    }

    /// 应用需要安装到「应用程序」文件夹时询问是否移动；用户曾选择不移动并勾选「不再询问」时
    /// 跳过。
    ///
    /// 按钮为「移到「应用程序」文件夹」（↩）和「不移动」（Esc），上方是「不再询问」勾选框。
    pub(super) fn offer_move_to_applications(&mut self, location: Location) {
        let detail = if location.image.is_some() {
            t!("app-move-detail-image").to_owned()
        } else {
            let folder = location.bundle.parent().unwrap_or(&location.bundle);
            t!("app-move-detail", folder = folder.display().to_string())
        };
        let buttons = vec![
            AlertButton::new(t!("app-move-button")),
            AlertButton::cancel(t!("app-move-stay")),
        ];
        let asked = Some((t!("workspace-tree-dont-ask"), false));
        self.present_alert(
            t!("app-move-title"),
            &detail,
            buttons,
            asked,
            move |index, never| {
                Some(UserEvent::MoveToApplications(
                    location.clone(),
                    index == 0,
                    never,
                ))
            },
        );
    }

    /// 处理是否移到「应用程序」文件夹的选择：`accept` 为真时复制到该文件夹，退出后从新位置重新
    /// 启动；选择不移动并勾选「不再询问」（`never`）时记入状态，以后启动时不询问。
    pub(super) fn answer_move_to_applications(
        &mut self,
        location: &Location,
        accept: bool,
        never: bool,
    ) {
        if !accept {
            if never {
                self.update_state(move |state| state.stay_outside_applications = true);
            }
            return;
        }
        // 提示出现后用户可能已经移动了应用。不能把之前的同意用于另一个来源。
        let current = install::candidate_path().and_then(|path| install::needs_install(&path));
        if current.as_ref() != Some(location) {
            return;
        }
        let moved = install::move_to_applications(location)
            .and_then(|target| install::relaunch_from(&target, location));
        match moved {
            Ok(()) => self.request_quit(),
            Err(error) => self.notify(NoticeKind::Error, t!("app-move-failed", error = error)),
        }
    }
}
