//! 设置搜索中的配置文件入口。设置页已提供控件时优先使用控件，复杂配置按文件分别列出。

use super::*;
use winc_config::ConfigFile;

impl Setting {
    // 部分控件共用多个配置键，或有单独的写回逻辑。搜索别名不参与通用的「恢复默认」操作。
    pub(super) fn search_alias(self) -> Option<&'static str> {
        match self {
            Self::Keymap => Some("keyboard.keymap"),
            Self::Proxy => Some("network.systemProxy"),
            Self::ConfigKey(key) | Self::ProjectConfigKey(key) => Some(key),
            _ => None,
        }
    }

    pub(super) fn matches_key(self, query: &str) -> bool {
        let exact = |key: &str| key.eq_ignore_ascii_case(query);
        self.key().is_some_and(exact) || self.search_alias().is_some_and(exact)
    }
}

/// 对象和列表的本地化名称。模块关闭时也能按完整键名转到配置文件。
pub(super) fn label(key: &str) -> Option<&'static str> {
    Some(match key {
        "editor.extensionLanguages" => t!("settings-config-extension-languages"),
        "terminal.shells" => t!("settings-config-shells"),
        "vim.keys" => t!("settings-config-vim-keys"),
        "vim.handleKeys" => t!("settings-config-vim-handle-keys"),
        "git.ignoredRepositories" => t!("settings-config-ignored-repositories"),
        "git.worktreeCopy" => t!("settings-config-worktree-copy"),
        "git.forges" => t!("settings-config-forges"),
        "ai.headers" => t!("settings-config-ai-headers"),
        "remote.hosts" => t!("settings-config-remote-hosts"),
        "remote.localFolders" => t!("settings-config-local-folders"),
        "remote.ignoreRecentHosts" => t!("settings-config-ignore-recent-hosts"),
        "remote.env" => t!("settings-config-remote-env"),
        "keyboard.shortcuts" => t!("settings-config-shortcuts"),
        "format.commands" => t!("settings-config-format-commands"),
        "format.fixCommands" => t!("settings-config-fix-commands"),
        "format.codeActionsOnSave" => t!("settings-config-code-actions"),
        "lsp.commands" => t!("settings-config-lsp-commands"),
        "lsp.servers" => t!("settings-config-lsp-servers"),
        "debug.languages" => t!("settings-config-debug-languages"),
        "debug.adapters" => t!("settings-config-adapters"),
        "plugins.active" => t!("settings-config-plugin-active"),
        "plugins.settings" => t!("settings-config-plugin-settings"),
        "plugins.dev" => t!("settings-config-plugin-dev"),
        "window.color" => t!("settings-config-window-color"),
        "lsp.select" => t!("settings-config-lsp-select"),
        _ => return None,
    })
}

/// 搜索结果只列出键名，不读取或展示配置值。全局与项目都可配置时，完整键名能找到两个入口。
pub(super) fn append(groups: &mut Vec<Section>, query: &str) {
    if query.is_empty() {
        return;
    }
    let mut global = Vec::new();
    let mut project = Vec::new();
    let global_keys = ConfigFile::User.setting_keys();
    let displayed = |key| {
        groups
            .iter()
            .flat_map(|g| &g.items)
            .any(|s| s.matches_key(key))
    };
    let matches = |key: &str| {
        if key.eq_ignore_ascii_case(query) {
            return true;
        }
        label(key).is_some_and(|title| {
            key.to_ascii_lowercase().contains(query) || title.to_lowercase().contains(query)
        })
    };
    for key in global_keys {
        if matches(key) && !displayed(key) {
            global.push(Setting::ConfigKey(key));
        }
    }
    for key in ConfigFile::Project.setting_keys() {
        if key.eq_ignore_ascii_case(query) || (!global_keys.contains(key) && matches(key)) {
            project.push(Setting::ProjectConfigKey(key));
        }
    }
    if !global.is_empty() {
        groups.push(Section {
            title: Some(t!("settings-config-global-group")),
            items: global,
        });
    }
    if !project.is_empty() {
        groups.push(Section {
            title: Some(t!("settings-config-project-group")),
            items: project,
        });
    }
}
