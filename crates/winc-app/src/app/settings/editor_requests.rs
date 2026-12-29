//! 设置窗口向编辑器转交的操作，以及本地和远端项目配置文件的打开流程。

use super::*;

impl App {
    /// 在独立设置窗口中把 `request` 交给最近活跃的主编辑窗口，设置窗口保持打开。
    pub(in crate::app) fn hand_to_editor(&self, request: crate::winc::EditorRequest) {
        self.link
            .shared
            .request(crate::winc::Request::InEditor(request));
    }

    /// 执行独立设置窗口交来的 `request`，本窗口是接收它的主编辑窗口。
    pub(crate) fn run_editor_request(&mut self, request: crate::winc::EditorRequest) {
        use crate::winc::EditorRequest as Request;
        match request {
            Request::OpenFile(path) => self.open_path(&path),
            Request::OpenProjectConfig => self.open_project_config(),
            Request::PluginDoc(folder, kind) => self.open_plugin_doc(&folder, kind),
            Request::Output(title, text) => self.show_output_tab(&title, &text),
            Request::PluginLog(plugin, text) => self.show_plugin_log_text(&plugin, &text),
            Request::ShowPluginLog(plugin, fallback) => {
                if let Some(text) = self
                    .plugin_runtime
                    .command_runs
                    .logs
                    .text(&plugin)
                    .or(fallback)
                {
                    self.show_plugin_log_text(&plugin, &text);
                } else {
                    self.show_plugin_log(&plugin);
                }
            }
            Request::ReleaseNotes => self.open_release_notes(crate::release_notes::Scope::All),
            Request::CommunityReadme(doc) => self.open_community_readme_of(doc),
            Request::Changelog(title, text) => self.show_changelog_tab(&title, text),
            Request::RunPluginCommand(id) => self.run_plugin_command_by_id(&id),
        }
    }

    /// 从设置里打开一个可编辑文件：独立设置窗口路由到最近活跃的主编辑窗口，浮层模式关闭设置并在当前窗口打开。
    pub(in crate::app) fn open_from_settings(&mut self, path: PathBuf) {
        if self.is_settings_window() {
            self.hand_to_editor(crate::winc::EditorRequest::OpenFile(path));
        } else {
            self.close_settings();
            self.open_path(&path);
        }
    }

    /// 打开全局配置文件（`config.json`）；文件尚未创建时先写入当前配置。
    pub(in crate::app) fn open_global_config(&mut self) {
        let Some(path) = self.store.config_path.clone() else {
            return;
        };
        if !winc_backend::fs::exists(&path) {
            self.save_config();
        }
        self.open_from_settings(path);
    }

    /// 打开或新建当前项目的 `.winc/config.json`（多根目录时取主目录）。
    ///
    /// 独立设置窗口将请求交由最近活跃的主编辑窗口处理；远端项目在后台线程准备文件，避免阻塞
    /// 界面线程。
    pub(in crate::app) fn open_project_config(&mut self) {
        if self.is_settings_window() {
            self.hand_to_editor(crate::winc::EditorRequest::OpenProjectConfig);
            return;
        }
        let Some(root) = self.editor.root().map(Path::to_path_buf) else {
            self.flash(t!("settings-open-project-config-no-folder"));
            return;
        };
        self.close_settings();
        let path = winc_config::project_config_path(&root);
        let prepare = |path: &Path| prepare_project_config(path).map_err(|e| e.to_string());
        if winc_backend::is_remote(&path) {
            if let Some(at) = winc_backend::locate(&path)
                && !winc_backend::remote::is_connected(&at.target)
            {
                self.notify(
                    NoticeKind::Error,
                    t!("workspace-remote-lost", host = at.target.display_name()),
                );
                return;
            }
            if let Some(proxy) = self.link.proxy.clone() {
                let _ = std::thread::Builder::new()
                    .name("winc-project-config".into())
                    .spawn(move || {
                        let result = prepare(&path);
                        let _ = proxy
                            .send_event(crate::app::UserEvent::ProjectConfigReady(path, result));
                    });
                return;
            }
        }
        let result = prepare(&path);
        self.project_config_ready(path, result);
    }

    /// 项目配置文件准备完成后在编辑器中打开；新建的 `{}` 文件把光标放在两个括号之间。
    pub(in crate::app) fn project_config_ready(
        &mut self,
        path: PathBuf,
        result: Result<bool, String>,
    ) {
        match result {
            Ok(created) => {
                self.open_path_then(&path, move |app| {
                    if created {
                        app.jump_to(0, 1, 0);
                    }
                });
            }
            Err(error) => {
                self.notify(
                    NoticeKind::Error,
                    t!("settings-open-project-config-failed", error = error),
                );
            }
        }
    }
}

/// 确保项目配置文件 `path`（`<项目>/.winc/config.json`）存在：仅在文件明确不存在时创建父目录
/// 并写入 `{}\n`，避免在临时读取错误时误覆写已有配置。返回是否为本次新建。
fn prepare_project_config(path: &Path) -> std::io::Result<bool> {
    match winc_backend::fs::metadata(path) {
        Ok(_) => return Ok(false),
        Err(error) if !winc_backend::fs::is_absent(&error) => return Err(error),
        Err(_) => {}
    }
    if let Some(parent) = path.parent() {
        winc_backend::fs::create_dir_all(parent)?;
    }
    winc_backend::fs::write(path, "{}\n")?;
    Ok(true)
}
