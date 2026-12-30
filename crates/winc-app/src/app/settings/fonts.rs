//! 设置页中的字体设置：检查字体能否使用，提交字体特性，选择字体及后备字体。

use super::*;

/// 返回字体设置值 `value` 不能用的原因；未设置或能用时返回 `None`。
fn font_error(value: &Option<String>) -> Option<String> {
    let (spec, name, error) = unusable_font(value)?;
    let name = name.as_str();
    Some(match (error, spec) {
        (FontError::NotFound, FontSpec::Name(_)) => t!("settings-font-not-installed", name = name),
        (FontError::NotFound, FontSpec::Path(_)) => t!("settings-font-file-not-found", name = name),
        // 渲染层以后可能加入新的原因，都按无法使用处理。
        _ => t!("settings-font-unsupported", name = name),
    })
}

impl App {
    /// 返回 `page` 上配置了但用不了的字体，以及原因；没有时返回 `None`。
    ///
    /// 这样的字体在启动时已改用默认字体，但设置中仍是原来的名字，因此在名称旁提示。
    pub(super) fn broken_font(&self, page: SettingsPage) -> Option<(Setting, String)> {
        let fonts = [
            Setting::EditorFont,
            Setting::UiFont,
            Setting::TerminalFont,
            Setting::MarkdownFont,
        ];
        fonts
            .into_iter()
            .filter(|setting| setting.page() == page)
            .find_map(|setting| font_error(self.font_value(setting)).map(|error| (setting, error)))
    }

    /// 字体设置项 `setting` 在配置中的值：以逗号分隔的字体名或字体特性，未设置时为 `None`。
    pub(in crate::app) fn font_value(&self, setting: Setting) -> &Option<String> {
        match setting {
            Setting::UiFont => &self.config.ui_font,
            Setting::TerminalFont => &self.config.terminal_font,
            Setting::MarkdownFont => &self.config.markdown_font,
            Setting::EditorFontFeatures => &self.config.editor_font_features,
            Setting::TerminalFontFeatures => &self.config.terminal_font_features,
            _ => &self.config.editor_font,
        }
    }

    /// 字体设置项 `setting` 在配置中的值，可以修改，见 [`Self::font_value`]。
    pub(super) fn font_setting(&mut self, setting: Setting) -> &mut Option<String> {
        match setting {
            Setting::UiFont => &mut self.config.ui_font,
            Setting::TerminalFont => &mut self.config.terminal_font,
            Setting::MarkdownFont => &mut self.config.markdown_font,
            Setting::EditorFontFeatures => &mut self.config.editor_font_features,
            Setting::TerminalFontFeatures => &mut self.config.terminal_font_features,
            _ => &mut self.config.editor_font,
        }
    }

    /// 提交字体名或字体特性：立刻应用并写回配置。
    ///
    /// 无法识别时留在输入框里，配置保持原值。清空使用默认值，终端特性随编辑区。
    pub(in crate::app) fn settings_commit_font(&mut self, setting: Setting, value: Option<String>) {
        let features = matches!(
            setting,
            Setting::EditorFontFeatures | Setting::TerminalFontFeatures
        );
        let error = if features {
            // 配置解析允许跳过无效条目，输入框则要保证每一项都能被解析。
            value
                .as_deref()
                .filter(|text| {
                    winc_config::parse_font_features(Some(text)).len() != text.split(',').count()
                })
                .map(|_| t!("settings-font-features-invalid").to_owned())
        } else {
            // 渲染层找不到字体时会静默回退到默认字体，提交之前先检查。
            font_error(&value)
        };
        if let Some(message) = error {
            self.settings.error = Some((setting, message));
            self.request_redraw();
            return;
        }

        let previous = std::mem::replace(self.font_setting(setting), value);

        match self.apply_fonts() {
            Ok(()) => {
                self.settings_close_field();
                self.save_config();
            }
            Err(message) => {
                // 无法应用时退回原值，配置中不保留无法使用的字体。
                *self.font_setting(setting) = previous;
                self.settings.error = Some((setting, message));
            }
        }

        self.request_redraw();
    }

    /// 字体菜单中选中字体 `name`：换掉列表中的第一个字体，其后的后备字体保留（`name` 原在其中
    /// 时从中移去）。
    pub(in crate::app) fn settings_choose_primary_font(&mut self, setting: Setting, name: &str) {
        let current = self.font_value(setting);
        let list = winc_config::font_list(current.as_deref());
        let rest = list.into_iter().skip(1).filter(|&n| n != name);
        let list: Vec<&str> = std::iter::once(name).chain(rest).collect();
        self.settings_commit_font(setting, Some(list.join(", ")));
    }

    /// 「后备字体」中点击字体 `name`：不在列表中时加到末尾，已在其中时移去。第一个字体不变。
    pub(in crate::app) fn settings_toggle_fallback_font(&mut self, setting: Setting, name: &str) {
        let current = self.font_value(setting);
        let mut list = winc_config::font_list(current.as_deref());
        if list.first().is_none_or(|&first| first == name) {
            return;
        }
        match list.iter().position(|&n| n == name) {
            Some(at) => _ = list.remove(at),
            None => list.push(name),
        }
        self.settings_commit_font(setting, Some(list.join(", ")));
    }
}
