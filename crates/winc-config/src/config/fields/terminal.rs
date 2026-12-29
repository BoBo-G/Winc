//! 终端设置的读写规则。

use super::*;

/// `terminal` 一节。
pub(super) const TERMINAL: &[Field] = &[
    Field {
        key: "external",
        hint: Hint::String,
        // 只有空白视为没写，使用系统默认的终端程序，不报告。
        read: |config, value, name, problems| match value.as_str() {
            Some(app) => {
                let app = app.trim();
                config.external_terminal = (!app.is_empty()).then(|| app.to_owned());
            }
            None => problems.push(t!("config-not-string", name = name)),
        },
        write: |config| config.external_terminal.clone().map(Json::String),
    },
    bool_field!("enabled", terminal_enabled),
    string_field!("font", terminal_font),
    Field {
        key: "size",
        hint: Hint::Number,
        read: |config, value, name, problems| {
            let label = t!("config-label-font-size");
            config.terminal_size =
                read_number(value, name, Config::EDITOR_SIZE_RANGE, label, problems)
        },
        write: |config| config.terminal_size.map(number),
    },
    Field {
        key: "lineHeight",
        hint: Hint::Number,
        read: |config, value, name, problems| {
            let label = t!("config-label-line-height");
            config.terminal_line_height =
                read_number(value, name, Config::LINE_HEIGHT_RANGE, label, problems)
        },
        write: |config| config.terminal_line_height.map(number),
    },
    weight_field!(terminal_font_weight),
    string_field!("fontFeatures", terminal_font_features),
    Field {
        key: "theme",
        hint: Hint::String,
        read: |config, value, name, problems| {
            config.terminal_theme = match value.as_str() {
                Some("auto") => Some(ThemeChoice::Auto),
                Some("light") => Some(ThemeChoice::Light),
                Some("dark") => Some(ThemeChoice::Dark),
                _ => {
                    problems.push(t!("config-theme-invalid", name = name));
                    None
                }
            }
        },
        write: |config| {
            let value = match config.terminal_theme? {
                ThemeChoice::Auto => "auto",
                ThemeChoice::Light => "light",
                ThemeChoice::Dark => "dark",
            };
            Some(Json::String(value.into()))
        },
    },
    cursor_style_field!(terminal_cursor_style),
    bool_field!("cursorBlinking", terminal_cursor_blinking),
    string_field!("shell", terminal_shell),
    SHELLS,
    string_field!("startFolder", terminal_start_folder),
    bool_field!("shellIntegration", terminal_shell_integration),
    bool_field!("markErrors", terminal_mark_errors),
    bool_field!("confirmClose", terminal_confirm_close),
    bool_field!("restoreSession", terminal_restore_session),
    bool_field!("restoreOutput", terminal_restore_output),
    bool_field!("prompt", terminal_prompt),
    bool_field!("gitEditor", terminal_git_editor),
    bool_field!("copyOnSelect", terminal_copy_on_select),
    Field {
        key: "rightClick",
        hint: Hint::String,
        read: |config, value, name, problems| {
            config.terminal_right_click = match value.as_str() {
                Some("menu") => Some(TerminalRightClick::Menu),
                Some("copyOrPaste") => Some(TerminalRightClick::CopyOrPaste),
                _ => {
                    problems.push(t!("config-right-click-invalid", name = name));
                    None
                }
            }
        },
        write: |config| {
            let value = match config.terminal_right_click? {
                TerminalRightClick::Menu => "menu",
                TerminalRightClick::CopyOrPaste => "copyOrPaste",
            };
            Some(Json::String(value.to_owned()))
        },
    },
    bool_field!("boldIsBright", terminal_bold_is_bright),
    bool_field!("verticalTabs", terminal_vertical_tabs),
    bool_field!("applicationPriority", terminal_application_priority),
    Field {
        // `position` 在配置里是字符串，读入后只保留是否在右边。
        key: "position",
        hint: Hint::String,
        read: |config, value, name, problems| match value.as_str() {
            Some("bottom") => config.terminal_right = Some(false),
            Some("right") => config.terminal_right = Some(true),
            _ => problems.push(t!("config-terminal-position-invalid", name = name)),
        },
        write: |config| {
            let right = config.terminal_right?;
            Some(Json::String(if right { "right" } else { "bottom" }.into()))
        },
    },
    Field {
        key: "scrollback",
        hint: Hint::Number,
        read: |config, value, name, problems| {
            let label = t!("config-label-lines");
            config.terminal_scrollback =
                read_number(value, name, Config::SCROLLBACK_RANGE, label, problems)
                    .map(|n| n.round() as u32);
        },
        write: |config| config.terminal_scrollback.map(|n| number(n as f32)),
    },
    Field {
        key: "minimumContrast",
        hint: Hint::Number,
        read: |config, value, name, problems| {
            let label = t!("config-label-contrast");
            config.terminal_minimum_contrast =
                read_number(value, name, Config::CONTRAST_RANGE, label, problems);
        },
        write: |config| config.terminal_minimum_contrast.map(number),
    },
    Field {
        key: "optionAsMeta",
        hint: Hint::String,
        read: |config, value, name, problems| {
            config.option_as_meta = match value.as_str() {
                Some("left") => Some(OptionAsMeta::Left),
                Some("right") => Some(OptionAsMeta::Right),
                Some("both") => Some(OptionAsMeta::Both),
                Some("none") => Some(OptionAsMeta::None),
                _ => {
                    problems.push(t!("config-option-as-meta-invalid", name = name));
                    None
                }
            }
        },
        write: |config| {
            config
                .option_as_meta
                .map(|o| Json::String(o.name().to_owned()))
        },
    },
];

/// 「名称 → 启动命令」的对象（`terminal.shells`）。名称或命令为空的项略过，记入 `problems`。
const SHELLS: Field = Field {
    key: "shells",
    hint: Hint::Object,
    read: |config, value, name, problems| {
        let shells = string_map(value, name, problems).unwrap_or_default();
        config.terminal_shells = (shells.into_iter())
            .filter_map(|(raw, command)| {
                let shell = raw.trim();
                let command = command.trim();
                if shell.is_empty() {
                    problems.key(&raw).push(t!("config-empty", name = name));
                    return None;
                }
                if command.is_empty() {
                    let entry = format!("{name}.{shell}");
                    problems.key(&raw).push(t!("config-empty", name = entry));
                    return None;
                }
                Some((shell.to_owned(), command.to_owned()))
            })
            .collect();
    },
    write: |config| {
        let shells = &config.terminal_shells;
        let pairs =
            (shells.iter()).map(|(shell, command)| (shell.as_str(), Json::String(command.clone())));
        (!shells.is_empty()).then(|| Json::object(pairs))
    },
};
