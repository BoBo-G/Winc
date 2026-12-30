//! 设置项的输入错误与工具警告。指针命中和绘制都只看当前页实际可见的控件。

use super::*;

/// 一条设置提示。错误来自用户输入，警告来自工具的可用状态。
pub(crate) struct SettingIssue<'a> {
    pub setting: Setting,
    pub area: Rect,
    pub row: Rect,
    pub message: &'a str,
    pub error: bool,
}

impl App {
    /// 绘制和点击共用图标位置。再次确认提示仍生效，失焦回退后立即释放原来的点击区域。
    pub(crate) fn settings_issues<'a>(
        &'a self,
        layout: &'a SettingsLayout,
    ) -> impl Iterator<Item = SettingIssue<'a>> {
        self.hits
            .setting_issues
            .iter()
            .filter_map(|&(setting, area)| {
                let row = layout.title_row(setting, area)?;
                let (message, error) = self.setting_issue(setting)?;
                Some(SettingIssue {
                    setting,
                    area,
                    row,
                    message,
                    error,
                })
            })
    }

    /// 返回提示内容和是否为错误。编辑时暂时隐藏旧命令的警告，保留当前草稿的校验结果。
    pub(crate) fn setting_issue(&self, setting: Setting) -> Option<(&str, bool)> {
        if let Some((s, message)) = &self.settings.error
            && *s == setting
        {
            return Some((message, true));
        }
        if matches!(&self.settings.editing, Some((s, _)) if *s == setting) {
            return None;
        }
        let message = match setting {
            Setting::GitModule if self.git_enabled() => self.git.problem.as_deref()?,
            Setting::DebugLanguage(id) => {
                let name = self.config.debug_languages.get(id)?;
                let folder = self.plugin_folder().unwrap_or(Path::new(""));
                if name.is_empty()
                    || self.installed_debug_adapter(folder, name).is_some()
                    || self.standalone_debug_command(folder, name).is_some()
                {
                    return None;
                }
                t!("settings-debug-adapter-unavailable")
            }
            Setting::FormatCommand(_) | Setting::FixCommand(_) | Setting::LspCommand(..) => {
                self.settings.tool_row(setting)?.warning.as_deref()?
            }
            _ => return None,
        };
        Some((message, false))
    }

    /// 上层菜单和对话框期间隐藏设置提示。
    pub(crate) fn settings_tips_visible(&self) -> bool {
        self.settings.open
            && self.settings.motion.is_none()
            && !self.modal_open()
            && !self.overlays.has_dialog()
            && !self.overlays.has_native_menu()
    }

    /// 输入错误和键盘选中时直接显示原因，无需移动鼠标。
    pub(crate) fn setting_issue_focused(&self, setting: Setting) -> bool {
        self.settings.selected == setting
            && (self.focus == Focus::Setting
                || self.focus == Focus::Settings && self.settings.keyboard)
    }
}
