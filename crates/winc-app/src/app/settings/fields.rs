//! 设置项的输入框：编辑文本与数值草稿、提交与放弃。字体的检查和选择见 `fonts`。

use super::*;
use crate::credentials::AppSecret;

impl App {
    /// 开始编辑文本或数值设置，输入框中是当前的设置并全选，直接键入即替换。
    pub(in crate::app) fn settings_start_editing(&mut self, setting: Setting) {
        if matches!(&self.settings.editing, Some((s, _)) if *s == setting) {
            self.set_focus(Focus::Setting);
            return;
        }

        self.settings_leave_field();

        let current = match tool_setting(setting) {
            Some((task, id)) => self.user_command(task, id),
            None if let Setting::LspCommand(id, slot) = setting => self
                .lsp_commands_for(id)
                .and_then(|list| list.get(slot))
                .map(|entry| entry.line.clone()),
            None if self.plugin_value_secret(setting).is_some() => None,
            None if matches!(setting, Setting::GithubToken | Setting::AiApiKey) => None,
            None if matches!(setting, Setting::PluginValue(..)) => self.plugin_value_text(setting),
            None if setting == Setting::TerminalShell => self.config.terminal_shell.clone(),
            None if setting == Setting::Proxy => self.config.network_proxy.clone(),
            None if setting == Setting::GitPath => self.config.git_path.clone(),
            None if setting == Setting::LatexPath => self.config.latex_path.clone(),
            None if matches!(
                setting,
                Setting::AddDebugAdapter | Setting::DebugLanguage(_)
            ) =>
            {
                None
            }
            None if let Setting::DebugAdapter(name) = setting => {
                self.config.debug_adapters.get(name).cloned()
            }
            None if setting == Setting::EditorRulers => rulers_text(&self.config.editor_rulers),
            None if setting == Setting::FilesExclude => exclude_text(&self.config.files_exclude),
            None if setting == Setting::FilesFallbackEncodings => {
                fallback_encodings_text(&self.config.files_fallback_encodings)
            }
            None if setting.is_plain_text() => plain_text(&mut self.config, setting).clone(),
            None if setting.control() == SettingControl::Stepper => {
                Some(self.stepper_text(setting))
            }
            None if setting.is_ai_header() => self.ai_header_value(setting),
            None if setting.is_host_setting() => self.host_value(setting),
            None => self.font_value(setting).clone(),
        };
        // 输入密钥和机密设置时以圆点代替明文，输入框从空白开始。
        let mut field = match setting {
            Setting::AiApiKey | Setting::GithubToken => TextField::masked(),
            _ if self.plugin_value_secret(setting).is_some() => TextField::masked(),
            _ if self.plugin_value_multiline(setting) => TextField::multiline(),
            _ => TextField::default(),
        };
        field.set_text(current.as_deref().unwrap_or(match setting {
            Setting::WordSeparators => winc_core::movement::DEFAULT_WORD_SEPARATORS,
            _ => "",
        }));
        // 多行输入框会统一换行符。以实际显示的内容判断是否改动，失焦时不改写原始值。
        self.settings.editing_original = field.text().to_owned();
        self.settings.selected = setting;
        self.settings.editing = Some((setting, field));
        self.settings.error = None;
        self.set_focus(Focus::Setting);
        self.reset_blink();
        self.request_redraw();
    }

    /// 失焦时提交。输入无效则一起撤下草稿和错误提示，返回 `false`，避免在原值上继续步进。
    pub(in crate::app) fn settings_leave_field(&mut self) -> bool {
        if self.settings.editing.is_none() {
            return true;
        }
        self.settings_commit_field();
        let accepted = self.settings.error.is_none();
        self.settings_cancel_field();
        accepted
    }

    /// 结束编辑，释放草稿及其校验结果。输入框之外的菜单也可直接提交。
    pub(in crate::app) fn settings_close_field(&mut self) {
        self.settings.editing = None;
        self.settings.editing_original = String::new();
        self.settings.error = None;
        self.set_focus(Focus::Settings);
    }

    /// 放弃编辑。所有输入在提交前都只保存在草稿中。
    pub(in crate::app) fn settings_cancel_field(&mut self) {
        let Some((setting, _)) = self.settings.editing.as_ref() else {
            return;
        };
        let setting = *setting;
        self.settings_close_field();
        if setting.control() == SettingControl::Font {
            self.settings.error = self.broken_font(setting.page());
        }
        self.request_redraw();
    }

    /// 提交正在编辑的文本或数值设置。
    pub(in crate::app) fn settings_commit_field(&mut self) {
        let Some((setting, field)) = self.settings.editing.as_ref() else {
            return;
        };
        let setting = *setting;
        let text = field.text();
        // 拒绝整次粘贴后，输入框仍显示原来的文字，不能误提交此前的草稿。
        if setting.control() == SettingControl::Stepper
            && matches!(&self.settings.error, Some((s, _)) if *s == setting)
        {
            return;
        }
        // 仅查看或撤销了所有修改时，不覆盖其他窗口的新值，也不改写手动配置的格式。
        if text == self.settings.editing_original {
            return self.settings_cancel_field();
        }
        if setting.control() == SettingControl::Stepper {
            return self.edit_stepper(None);
        }
        // 插件按原始内容校验，令牌由凭据模块读取，避免再复制一份明文。
        match setting {
            Setting::PluginValue(..) => return self.commit_plugin_field(setting),
            Setting::GithubToken => return self.commit_github_token(),
            _ => {}
        }
        // 空格本身也可作为 Vim 映射的前缀键。
        let text = if setting == Setting::VimLeader {
            text
        } else {
            text.trim()
        };
        let value = (!text.is_empty()).then(|| text.to_owned());

        match tool_setting(setting) {
            Some((task, id)) => self.settings_commit_command(task, id, value),
            // 留空提交不改变已保存的密钥。
            None if setting == Setting::AiApiKey => {
                self.settings_cancel_field();
                if let Some(key) = value {
                    self.save_app_secret(AppSecret::AiApiKey, key);
                }
            }
            None if let Setting::LspCommand(id, slot) = setting => {
                self.settings_commit_lsp(id, slot, value)
            }
            None if setting == Setting::TerminalShell => {
                self.settings_close_field();
                self.set_terminal_shell(value);
            }
            // 地址无效时留在输入框中并说明原因，配置不变。
            None if setting == Setting::Proxy => {
                if value
                    .as_deref()
                    .is_some_and(|a| Config::proxy_address(a).is_none())
                {
                    self.settings.error = Some((setting, t!("settings-proxy-invalid").to_owned()));
                    self.request_redraw();
                    return;
                }
                self.settings_cancel_field();
                self.set_proxy(value, self.config.system_proxy);
            }
            None if setting == Setting::GitPath => {
                self.settings_close_field();
                self.set_git_path(value);
            }
            None if setting == Setting::LatexPath => {
                self.settings_close_field();
                self.set_latex_path(value);
            }
            None if matches!(
                setting,
                Setting::DebugAdapter(_) | Setting::DebugLanguage(_) | Setting::AddDebugAdapter
            ) =>
            {
                self.settings_commit_debug_adapter(setting, value);
            }
            None if setting == Setting::EditorRulers => self.settings_commit_rulers(value),
            None if setting == Setting::FilesExclude => self.settings_commit_exclude(value),
            None if setting == Setting::FilesFallbackEncodings => {
                self.settings_commit_fallback_encodings(value)
            }
            None if setting.is_ai_header() => self.settings_commit_ai_header(setting, value),
            None if setting.is_host_setting() => self.settings_commit_host(setting, value),
            None if setting.is_plain_text() => {
                self.settings_close_field();
                let value = if setting == Setting::WordSeparators
                    && value.as_deref() == Some(winc_core::movement::DEFAULT_WORD_SEPARATORS)
                {
                    None
                } else {
                    value
                };
                let field = plain_text(&mut self.config, setting);
                if *field != value {
                    *field = value;
                    match setting {
                        Setting::WordSeparators => winc_core::movement::set_word_separators(
                            self.config.word_separators.as_deref(),
                        ),
                        Setting::VimLeader => self.vim_apply_config(),
                        _ => {}
                    }
                    self.save_config();
                }
                self.request_redraw();
            }
            None => self.settings_commit_font(setting, value),
        }
    }

    /// 提交格式化（修复）命令并写回配置；`command` 为 `None`（清空）表示自动选择。
    ///
    /// 打开的目录在远端主机上时格式化命令写入这台主机的 `formatCommands`，清空即去掉主机的这一
    /// 项，改用全局的设置。命令对应的程序找不到时同样保存（工具可能只装在其他项目里，或稍后才
    /// 安装），在名称旁标出警告。
    pub(super) fn settings_commit_command(
        &mut self,
        task: Task,
        id: &'static str,
        command: Option<String>,
    ) {
        self.settings_close_field();
        if task == Task::Format && self.settings.listed.remote_host.is_some() {
            self.update_host(|host| {
                match command {
                    Some(command) => host.format_commands.insert(id.to_owned(), command),
                    None => host.format_commands.remove(id),
                };
            });
        } else {
            let commands = task_commands_mut(&mut self.config, task);
            match command {
                Some(command) => commands.insert(id.to_owned(), command),
                None => commands.remove(id),
            };
            self.save_config();
        }
        self.refresh_format_rows(false);
        self.request_redraw();
    }
}

/// 返回照原样保存的一项文本设置在配置中的值：调用模型的接口地址、模型名或推理强度
/// （见 [`Setting::is_ai_text`]），粘贴图片的目录、文件名（见 [`Setting::is_markdown_image`]），
/// 终端的启动目录和外部程序、工作树目录、Vim 前缀键或单词分隔符。
fn plain_text(config: &mut Config, setting: Setting) -> &mut Option<String> {
    match setting {
        Setting::AiBaseUrl => &mut config.ai_base_url,
        Setting::AiModel => &mut config.ai_model,
        Setting::AiReasoningEffort => &mut config.ai_reasoning_effort,
        Setting::MarkdownImageFolder => &mut config.markdown_image_folder,
        Setting::MarkdownImageName => &mut config.markdown_image_name,
        Setting::TerminalStartFolder => &mut config.terminal_start_folder,
        Setting::ExternalTerminal => &mut config.external_terminal,
        Setting::GitWorktreeRoot => &mut config.git_worktree_root,
        Setting::VimLeader => &mut config.vim_leader,
        _ => &mut config.word_separators,
    }
}
