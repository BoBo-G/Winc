//! 调试页：语言选择适配器类型，各类型共用一条本机命令。没有语言覆盖时由插件决定。

use super::*;
use winc_config::NO_TOOL;
use winc_layout::kept;

impl App {
    /// 插件重新加载或用户配置变更后重建列表。保留用户为暂未安装的插件写的设置。
    pub(in crate::app) fn refresh_debug_rows(&mut self) {
        let folder = self.plugin_folder().unwrap_or(Path::new(""));
        let installed = self
            .installed_adapters(folder)
            .flat_map(|a| a.languages.iter().copied());
        let configured = self.config.debug_languages.keys().map(|id| kept(id));
        let mut languages: Vec<_> = installed.chain(configured).collect();
        languages.sort_unstable();
        languages.dedup();
        languages.sort_by_cached_key(|&id| {
            self.editor
                .find_language(id)
                .map_or(id, |l| l.name)
                .to_lowercase()
        });

        let mut names = self
            .contributions()
            .map(|c| c.debugger_types())
            .unwrap_or_default();
        names.extend(self.config.debug_adapters.keys().map(String::as_str));
        self.settings.listed.debug_adapters = names.into_iter().map(kept).collect();
        self.settings.listed.debug_languages = languages;
        self.settings.cache = None;
        self.settings.scroll_base = None;
    }

    /// 已指定的类型始终按原名显示，避免插件卸载后看起来已自动改用另一种调试器。
    pub(crate) fn debug_choice_text(&self, id: &str) -> (String, bool) {
        match self.config.debug_languages.get(id).map(String::as_str) {
            Some(NO_TOOL) => (t!("format-tool-off").to_owned(), false),
            Some(name) => (name.to_owned(), false),
            None => {
                let folder = self.plugin_folder().unwrap_or(Path::new(""));
                let label = match self.default_debugger_name(folder, id) {
                    Some(name) => t!("settings-debug-default-name", name = name),
                    None => t!("settings-debug-default").to_owned(),
                };
                (label, true)
            }
        }
    }

    /// 和格式化页一样，选择语言后就地选工具，取消菜单不写入配置。
    pub(in crate::app) fn settings_add_debug_language(&mut self, id: &'static str) {
        let languages = &mut self.settings.listed.debug_languages;
        if !languages.contains(&id) {
            languages.push(id);
            self.settings.cache = None;
            self.settings.scroll_base = None;
        }
        let setting = Setting::DebugLanguage(id);
        self.settings.selected = setting;
        self.settings_scroll_into_view();
        self.settings_open_menu(setting);
        self.request_redraw();
    }

    /// 移除覆盖后重新列出插件默认值。手动添加且尚未写入配置的行也允许直接移除。
    pub(in crate::app) fn settings_set_debugger(&mut self, id: &'static str, name: Option<&str>) {
        let mut config = self.config.clone();
        if let Some(name) = name {
            config
                .debug_languages
                .insert(id.to_owned(), name.to_owned());
        } else {
            config.debug_languages.remove(id);
        }
        self.apply_debug_settings(config);
    }

    /// 从语言菜单添加时将命令与语言选择一起保存。编辑已有的命令时只改命令，清空即恢复默认。
    pub(super) fn settings_commit_debug_adapter(
        &mut self,
        setting: Setting,
        value: Option<String>,
    ) {
        let mut config = self.config.clone();
        if let Setting::DebugAdapter(name) = setting {
            if let Some(command) = value {
                config.debug_adapters.insert(name.to_owned(), command);
            } else {
                config.debug_adapters.remove(name);
            }
        } else {
            let Some(line) = value else {
                return self.settings_cancel_field();
            };
            let (name, command) = line.split_once('=').unwrap_or_default();
            let (name, command) = (name.trim(), command.trim());
            let error = if !Config::valid_debug_adapter(name) || command.is_empty() {
                Some(t!("settings-debug-adapter-invalid"))
            } else if self.settings.listed.debug_adapters.contains(&name) {
                Some(t!("settings-debug-adapter-exists"))
            } else {
                None
            };
            if let Some(message) = error {
                self.settings.error = Some((setting, message.to_owned()));
                self.request_redraw();
                return;
            }
            config
                .debug_adapters
                .insert(name.to_owned(), command.to_owned());
            if let Setting::DebugLanguage(id) = setting {
                config
                    .debug_languages
                    .insert(id.to_owned(), name.to_owned());
            } else {
                self.settings.selected = Setting::DebugAdapter(kept(name));
            }
        }
        self.settings_cancel_field();
        self.apply_debug_settings(config);
    }

    fn apply_debug_settings(&mut self, config: Config) {
        if config != self.config {
            self.adopt_config(config);
            self.save_config();
        } else {
            self.refresh_debug_rows();
            self.settle_settings_selection();
        }
        self.settings_scroll_into_view();
        self.request_redraw();
    }
}
