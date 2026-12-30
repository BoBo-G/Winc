//! 设置窗口向编辑器转交的操作，以及本地和远端项目配置文件的打开流程。

use super::*;
use winc_config::ConfigFile;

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
            Request::OpenGlobalConfigKey(key) => self.open_global_config_key(key),
            Request::OpenProjectConfig(key) => self.open_project_config(key),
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

    /// 从搜索结果定位全局配置文件中的 `key`，由编辑窗口读取包括未保存修改在内的内容。
    pub(in crate::app) fn open_global_config_key(&mut self, key: &'static str) {
        if self.is_settings_window() {
            self.hand_to_editor(crate::winc::EditorRequest::OpenGlobalConfigKey(key));
            return;
        }
        let Some(path) = self.store.config_path.clone() else {
            self.show_settings_error(t!("settings-config-unavailable"));
            return;
        };
        self.close_settings();
        self.open_config_location(&path, ConfigFile::User, key);
    }

    /// 配置文件不存在时使用新文档，保存前不在磁盘上创建文件或写入默认配置。
    fn open_config_location(&mut self, path: &Path, kind: ConfigFile, key: &'static str) {
        let target = self.editor.document_path(path);
        // 跳回正在编辑的配置时不切换标签，避免触发离开标签时的自动保存。
        let current = self.editor.active().is_some_and(|doc| {
            doc.path.as_ref() == Some(&target) && !doc.is_pending() && doc.unsupported.is_none()
        });
        if current {
            self.make_room_for_editor();
            self.set_focus(Focus::Editor);
        } else {
            self.open_file_text(path, false, true, None, None);
        }
        self.when_loaded(move |app| app.locate_config_key(target, kind, key));
    }

    /// 在文档快照中查找配置项，等结果时改过文档或移动了光标就不再跳转。
    fn locate_config_key(&mut self, target: PathBuf, kind: ConfigFile, key: &'static str) {
        let Some(doc) = self
            .editor
            .active()
            .filter(|doc| doc.path.as_ref() == Some(&target) && doc.unsupported.is_none())
        else {
            return;
        };
        let Some(rope) = doc.text().rope().cloned() else {
            return;
        };
        let before = (doc.id, doc.revision, doc.selection);
        self.file_work_in_background(
            Some(Vec::new()),
            move || {
                let (range, example) = kind.setting_location(&rope.to_string(), key)?;
                let start = rope.byte_to_char(range.start);
                let len = rope.byte_to_char(range.end) - start;
                Some((start, len, example))
            },
            move |app, location| {
                let Some((start, len, example)) = location else {
                    return;
                };
                let Some(doc) = app.editor.active().filter(|doc| {
                    doc.path.as_ref() == Some(&target)
                        && (doc.id, doc.revision, doc.selection) == before
                }) else {
                    return;
                };
                let (line, col) = doc.text().pos_to_line_col(start);
                let editable = doc.readonly_reason().is_none();
                app.go_to(line, col, len);
                if len == 0 {
                    let message = match example.filter(|_| editable) {
                        Some(example) => t!("settings-config-key-missing", key = example),
                        None => t!("settings-config-key-unset", key = key),
                    };
                    app.notify(NoticeKind::Info, message);
                }
            },
        );
    }

    /// 打开或新建当前项目的 `.winc/config.json`（多根目录时取主目录）。
    ///
    /// 独立设置窗口将请求交由最近活跃的主编辑窗口处理；远端项目在后台线程准备文件，避免阻塞
    /// 界面线程。
    pub(in crate::app) fn open_project_config(&mut self, key: Option<&'static str>) {
        if self.is_settings_window() {
            self.hand_to_editor(crate::winc::EditorRequest::OpenProjectConfig(key));
            return;
        }
        let Some(root) = self.editor.root().map(Path::to_path_buf) else {
            self.flash(t!("settings-open-project-config-no-folder"));
            return;
        };
        self.close_settings();
        let path = winc_config::project_config_path(&root);
        if let Some(at) = winc_backend::locate(&path)
            && !winc_backend::remote::is_connected(&at.target)
        {
            self.notify(
                NoticeKind::Error,
                t!("workspace-remote-lost", host = at.target.display_name()),
            );
            return;
        }
        if let Some(key) = key {
            self.open_config_location(&path, ConfigFile::Project, key);
            return;
        }
        let target = path.clone();
        self.file_work(
            &path,
            move || prepare_project_config(&target).map(|created| (target, created)),
            |app, result| match result {
                Ok((path, created)) => app.open_path_then(&path, move |app| {
                    if created {
                        app.jump_to(0, 1, 0);
                    }
                }),
                Err(error) => app.notify(
                    NoticeKind::Error,
                    t!(
                        "settings-open-project-config-failed",
                        error = error.to_string()
                    ),
                ),
            },
        );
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
    // 检查和创建之间，其他窗口或进程可能已经写入了配置。
    match winc_backend::fs::create_new(path, b"{}\n") {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}
