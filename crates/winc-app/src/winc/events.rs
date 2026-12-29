//! 窗口事件和后台消息的分发，以及事件循环的唤醒和退出。

use super::*;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::ControlFlow;

impl ApplicationHandler<Envelope> for Winc {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        for slot in &mut self.windows {
            slot.app.resumed(event_loop);
        }
        self.sync_plugin_watch();
        self.after_event(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, envelope: Envelope) {
        match envelope.event {
            UserEvent::Launched(launch, answer) => self.launched(event_loop, *launch, answer),
            UserEvent::Opened(targets) => self.opened(event_loop, &targets),
            // 程序坞菜单在别的应用位于前台时也能用，新建后还要把窗口切到前台。
            UserEvent::NewWindow => {
                let key = self.new_window(event_loop, None, None, true);
                if let Some(app) = key.and_then(|key| self.by_key(key)) {
                    app.raise();
                }
            }
            UserEvent::UpdateFound(version) => {
                *self.shared.update.borrow_mut() = version;
                for slot in &mut self.windows {
                    slot.app.request_redraw();
                }
            }
            UserEvent::UpdateState(state) => {
                let failed = match &state {
                    UpdateState::InstallFailed(error) => Some(error.clone()),
                    _ => None,
                };
                let already_failed = matches!(
                    *self.shared.update_state.borrow(),
                    UpdateState::InstallFailed(_)
                );
                *self.shared.update_state.borrow_mut() = state;
                if let Some(error) = failed
                    && !already_failed
                    && let Some(app) = self.active_editor_key().and_then(|key| self.by_key(key))
                {
                    app.notify(
                        crate::app::NoticeKind::Error,
                        winc_i18n::t!("settings-updates-install-failed", error = error.as_str()),
                    );
                }
                for slot in &mut self.windows {
                    slot.app.request_redraw();
                }
            }
            // Windows 的每个窗口都会收到系统广播，门户则只发一次。
            UserEvent::SystemThemeChanged(theme) if cfg!(windows) => {
                if let Some(app) = self.recipient(envelope.to) {
                    app.system_theme_changed(theme);
                }
            }
            UserEvent::SystemThemeChanged(theme) => {
                for slot in &mut self.windows {
                    slot.app.system_theme_changed(theme);
                }
            }
            UserEvent::WindowControlsChanged(controls) => {
                for slot in &mut self.windows {
                    slot.app.set_window_controls(controls.clone());
                }
            }
            // 语言服务器由各窗口共用：取出事件后在收尾时交给各窗口。
            UserEvent::Lsp(wake) => self.shared.lsp.borrow_mut().drain(Some(wake)),
            UserEvent::LspInstallChecked(result) => self.lsp_install_checked(envelope.to, &result),
            UserEvent::PluginCommandFinished(done) => {
                self.plugin_command_finished(event_loop, envelope.to, done);
            }
            UserEvent::PluginsLoaded(started, seq, catalog) => {
                self.apply_plugins(started, seq, catalog)
            }
            UserEvent::RefreshPlugins => drop(self.refresh_plugin_watch()),
            UserEvent::OfficialPlugin(id, outcome, notify) => {
                self.official_plugin_checked(envelope.to, id, outcome, notify);
            }
            UserEvent::PluginOperation(result) => {
                self.deliver_plugin_operation(envelope.to, None, *result);
            }
            UserEvent::PluginFsOperation(plugin, result) => {
                self.deliver_plugin_operation(envelope.to, Some(&plugin), *result);
            }
            UserEvent::ThemesLoaded(started, loaded) => {
                self.apply_theme_reload(started, loaded.0, loaded.1);
            }
            // 连接由各窗口共用，每个窗口都处理。
            UserEvent::RemoteClosed(target) if target.is_ssh() => {
                for slot in &mut self.windows {
                    slot.app
                        .user_event(event_loop, UserEvent::RemoteClosed(target.clone()));
                }
            }
            UserEvent::RemoteShells => {
                for slot in &mut self.windows {
                    slot.app.user_event(event_loop, UserEvent::RemoteShells);
                }
            }
            // 设置是各窗口同步的，看哪个窗口都一样。
            UserEvent::UpdateTick => {
                let on = self
                    .windows
                    .first()
                    .is_some_and(|slot| slot.app.config.update_auto_check != Some(false));
                #[cfg(target_os = "macos")]
                if on {
                    crate::macos::check_for_updates(false);
                }
                #[cfg(not(target_os = "macos"))]
                if on
                    && !matches!(
                        *self.shared.update_state.borrow(),
                        UpdateState::InstallFailed(_)
                    )
                {
                    crate::updates::check();
                }
            }
            UserEvent::PluginSecrets(done) => self.secrets_done(event_loop, envelope.to, done),
            event => {
                // 发出事件的窗口已经关掉了：后台任务的结果没有窗口接收，直接丢弃。
                if let Some(app) = self.recipient(envelope.to) {
                    app.user_event(event_loop, event);
                }
            }
        }
        self.after_event(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(key) = self.key_of(id) else {
            return;
        };
        // 右键菜单可以在没有焦点的窗口上弹出，菜单项选中的结果交给当前窗口：按下鼠标的窗口
        // 也算当前窗口，菜单的结果才回到弹出它的那个窗口。
        if matches!(
            event,
            WindowEvent::Focused(true)
                | WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
        ) {
            self.activate(key);
        }
        // 光标同一时刻只位于一个窗口上：某个窗口在光标处位于最上层并收到移动时，其余仍认为光标
        // 在内的窗口按光标离开处理。被遮挡的窗口不一定再收到移动或离开事件。
        if matches!(event, WindowEvent::CursorMoved { .. })
            && self.by_key(key).is_some_and(|app| app.under_cursor())
        {
            for slot in &mut self.windows {
                if slot.key != key && slot.app.cursor_inside() {
                    slot.app.cursor_left();
                }
            }
        }
        if let Some(app) = self.by_key(key) {
            app.window_event(event_loop, id, event);
        }
        self.after_event(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let wake = self.next_wake();
        let ask = self.windows.iter().any(|slot| slot.app.asks_before_quit());
        self.shared.ask_on_quit.store(ask, Ordering::Relaxed);
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // 隐藏窗口时已经记过现场的不再写入：其间启动的新进程可能已经更新状态文件。
        if !self.left_screen {
            self.record_exit();
        }
        winc_backend::remote::stop_port_forwards();
    }
}
