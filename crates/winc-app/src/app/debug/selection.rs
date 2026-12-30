//! 按当前文件的语言选择调试适配器。只读设置和已加载的插件，命令在启动会话时由后台解析。

use std::path::{Path, PathBuf};

use winc_config::NO_TOOL;
use winc_i18n::t;

use super::Adapter;
use crate::app::plugins::{official_debugger, official_debuggers};
use crate::app::{App, NoticeKind};

/// 调试当前文件的方式。单独指定类型的项目配置不参与选择。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FileDebugger<'a> {
    /// 用户为这种语言关闭了调试。
    Disabled,
    /// 可直接调试，依次是适配器类型和传给它的 `program`。
    File(&'a str, &'a str),
    /// 需要先生成构建配置。
    Native(&'a str),
    /// 有适配器，但需要用户自己提供启动参数。
    Project,
    /// 有指定或默认的适配器类型，但当前主机不能使用。
    Missing(&'a str),
    /// 没有适配器。
    None,
}

impl App {
    /// 尚未按语言指定类型时，优先选能直接调试文件的插件，其次是能生成构建配置的插件。
    fn default_debugger(&self, folder: &Path, language: &str) -> Option<&Adapter> {
        let native = official_debugger(language).filter(|one| one.native);
        self.installed_adapters(folder)
            .filter_map(|adapter| {
                let declared = &adapter.declared;
                let priority = if !adapter.languages.contains(&language) {
                    // 不同官方插件可共用同一原生调试器。
                    native.filter(|one| {
                        adapter.official && one.name == declared.name && declared.native
                    })?;
                    3
                } else if declared.program.is_some() {
                    0
                } else if declared.native {
                    1
                } else {
                    2
                };
                Some((priority, adapter))
            })
            .min_by_key(|(priority, _)| *priority)
            .map(|(_, adapter)| adapter)
    }

    /// 返回不考虑用户设置时，已安装的插件在目录 `folder` 中为语言 `language` 提供的适配器类型。
    pub(in crate::app) fn default_debugger_name(
        &self,
        folder: &Path,
        language: &str,
    ) -> Option<&str> {
        self.default_debugger(folder, language)
            .map(|a| a.declared.name.as_str())
    }

    /// 选择目录 `folder` 中语言为 `language` 的文件使用的适配器。指定类型后不再回退到其他插件。
    pub(super) fn file_debugger(&self, folder: &Path, language: &str) -> FileDebugger<'_> {
        let choice = self
            .config
            .debug_languages
            .get(language)
            .map(String::as_str);
        let official = official_debugger(language);
        let native = official.is_some_and(|one| one.native);
        let adapter = match choice {
            Some(NO_TOOL) => return FileDebugger::Disabled,
            Some(name) => self.installed_debug_adapter(folder, name),
            None => self.default_debugger(folder, language),
        };
        if let Some(adapter) = adapter {
            let declared = &adapter.declared;
            return if let Some(program) = &declared.program {
                FileDebugger::File(&declared.name, program)
            } else if declared.native || choice.is_some() && native {
                FileDebugger::Native(&declared.name)
            } else {
                FileDebugger::Project
            };
        }
        if let Some(name) = choice {
            return if self.standalone_debug_command(folder, name).is_none() {
                FileDebugger::Missing(name)
            } else if native {
                FileDebugger::Native(name)
            } else {
                FileDebugger::File(name, "${file}")
            };
        }
        official.map_or(FileDebugger::None, |one| FileDebugger::Missing(one.name))
    }

    /// 没有现成的配置时，为 `file` 生成配置或提示安装所选适配器。安装完成后按最新设置重新选择。
    pub(super) fn prepare_debug_file(
        &mut self,
        file: PathBuf,
        language: &winc_syntax::Language,
        waited: bool,
    ) {
        let Some(folder) = file.parent() else {
            return self.notify_nothing_to_debug();
        };
        let id = language.id;
        match self.file_debugger(folder, id) {
            FileDebugger::Disabled => {
                let message = t!("debug-language-disabled", language = language.name);
                self.notify(NoticeKind::Info, message);
            }
            FileDebugger::Missing(name) => {
                let name = name.to_owned();
                let exact = official_debugger(id).is_some_and(|one| one.name == name);
                if self.await_official_debugger(
                    |one| one.name == name && (!exact || one.languages.contains(&id)),
                    waited,
                ) {
                    self.wait_for_adapters(|app| app.start_loaded_debug(Some(file), true));
                } else {
                    self.offer_debugger_plugin(&name, Some(id));
                }
            }
            FileDebugger::Native(name) => {
                if !self.draft_debug_config(file, name.to_owned()) {
                    self.notify_nothing_to_debug();
                }
            }
            _ => self.notify_nothing_to_debug(),
        }
    }

    /// 说明没有可以调试的内容，只列出按当前设置可直接调试文件或生成配置的语言。
    pub(in crate::app) fn notify_nothing_to_debug(&mut self) {
        let folder = self
            .editor
            .active()
            .and_then(|doc| doc.path.as_deref()?.parent())
            .or_else(|| self.editor.root())
            .unwrap_or(Path::new(""));
        let official = official_debuggers().flat_map(|one| one.languages.iter().copied());
        let installed = self
            .installed_adapters(folder)
            .flat_map(|a| a.languages.iter().copied());
        let configured = self.config.debug_languages.keys().map(String::as_str);
        let (mut files, mut native) = (Vec::new(), Vec::new());
        for id in official.chain(installed).chain(configured) {
            let list = match self.file_debugger(folder, id) {
                FileDebugger::File(..) => &mut files,
                FileDebugger::Native(_) => &mut native,
                FileDebugger::Missing(name) => {
                    match official_debuggers().find(|one| one.name == name) {
                        Some(one) if one.native => &mut native,
                        Some(_) => &mut files,
                        None => continue,
                    }
                }
                _ => continue,
            };
            if !list.contains(&id) {
                list.push(id);
            }
        }
        let joined = |ids: &[&str], last: fn(&str, &str) -> String| {
            let names: Vec<_> = ids
                .iter()
                .map(|&id| self.editor.find_language(id).map_or(id, |l| l.name))
                .collect();
            match names.as_slice() {
                [] => String::new(),
                [name] => (*name).to_owned(),
                [head @ .., name] => last(&head.join(t!("common-list-separator")), name),
            }
        };
        let files = joined(&files, |head, last| {
            t!("debug-list-or", head = head, last = last)
        });
        let native = joined(&native, |head, last| {
            t!("debug-list-and", head = head, last = last)
        });
        let message = match (files.is_empty(), native.is_empty()) {
            (false, false) => t!("debug-no-configuration", files = files, native = native),
            (false, true) => t!("debug-no-configuration-files", files = files),
            (true, _) => t!("debug-no-configuration-plain").to_owned(),
        };
        self.notify(NoticeKind::Info, message);
    }
}
