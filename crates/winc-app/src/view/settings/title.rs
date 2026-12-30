//! 设置名称、提示和恢复按钮。按实际文字宽度排布，悬停提示等正文裁剪结束后再画。

use super::*;
use crate::app::hits::ResetLink;

/// 提示和恢复按钮紧跟名称，右侧控件的位置和点击范围不随校验结果改变。
/// 返回名称的末尾，用于在仓库名后追加路径。
pub(super) fn draw_setting_title(
    app: &mut App,
    frame: &mut Frame<'_>,
    row: &SettingRow,
    line: Rect,
    clip: Rect,
    searching: bool,
) -> f32 {
    let setting = row.setting;
    let plugin_value = app.settings.listed.plugin_value(setting);
    let label = match setting {
        Setting::DebugLanguage(id)
        | Setting::FormatCommand(id)
        | Setting::FixCommand(id)
        | Setting::LspCommand(id, _) => app
            .editor
            .find_language(id)
            .map_or(id, |language| language.name),
        Setting::GitTrustedRepo(i) => app
            .settings
            .listed
            .git_trusted_repos
            .get(i)
            .map_or("", |(name, _)| name.as_str()),
        _ => plugin_value.map_or_else(|| setting.label(), |value| value.title.as_str()),
    };
    let issue = app.setting_issue(setting).is_some();
    let reset = (plugin_value.is_none() || !searching) && app.settings.changed.contains(&setting);
    if !issue && !reset && plugin_value.is_none() {
        return ui_text(frame, app, line.x, line, label, app.palette.text, clip);
    }
    // 单个图标和两个并排的图标都留在名称区。很窄时先压缩两端留白，再截短名称。
    let buttons = match (issue, reset) {
        (true, true) => 2.0 * BUTTON_SMALL + BUTTON_GAP,
        (false, false) => 0.0,
        _ => BUTTON_SMALL,
    };
    let (gap, room) = if buttons == 0.0 {
        (0.0, line.w)
    } else {
        let available = row.control.x - line.x - buttons;
        // 尽量留出三个汉字宽度，图标两侧的间隔相等。
        let gap = ((available - 3.0 * app.fonts.ui) / 2.0)
            .floor()
            .clamp(BUTTON_GAP, 6.0);
        (gap, available - 2.0 * gap)
    };
    let label = ellipsize(frame, label, app.fonts.ui, room.max(0.0));
    let end = ui_text(frame, app, line.x, line, &label, app.palette.text, clip);
    let y = text_icon_center_y(app, line, app.fonts.ui, &label) - BUTTON_SMALL / 2.0;
    let mut area = Rect::new(end.ceil() + gap, y, BUTTON_SMALL, BUTTON_SMALL);
    if issue {
        app.hits.setting_issues.push((setting, area));
        area.x = area.right() + BUTTON_GAP;
    }
    if reset {
        let part = SettingsPart::Reset(setting);
        draw_reset_icon(app, frame, area, clip, part, reset_focused(app, setting));
        app.hits.reset_links.push(ResetLink { setting, area });
    }
    end
}

/// 插件设置的恢复操作可以单独获得键盘焦点。
fn reset_focused(app: &App, setting: Setting) -> bool {
    matches!(setting, Setting::PluginValue(plugin, index, kind, SettingsPage::Plugins)
        if app.settings.keyboard && app.focus == Focus::Settings
            && app.settings.selected == Setting::PluginReset(plugin, index, kind))
}

/// 单项恢复、整组恢复与清除分别用折返箭头、环形箭头和删除图标。返回鼠标是否在按钮上。
pub(super) fn draw_reset_icon(
    app: &App,
    frame: &mut Frame<'_>,
    area: Rect,
    clip: Rect,
    part: SettingsPart,
    focused: bool,
) -> bool {
    let p = &*app.palette;
    let (x, y) = app.mouse();
    let hovered = app.settings.hover == Some(part) && area.contains(x, y) && clip.contains(x, y);
    draw_button(frame, p, area, clip, hovered, false);
    let color = if hovered || focused {
        p.accent
    } else {
        p.text_dim
    };
    match part {
        SettingsPart::Reset(setting) if app.clear_label(setting).is_some() => {
            icons::trash(frame, center(area), color, clip);
        }
        SettingsPart::Action(Setting::PluginResetAll(_)) => {
            icons::reset_all(frame, center(area), color, clip);
        }
        _ => icons::rollback(frame, center(area), color, clip),
    }
    if focused {
        outline(frame, p.accent, area, RADIUS_ROW, clip);
    }
    hovered
}

/// 提示对准图标中心，向左最多延伸到分组边缘。
pub(super) fn tip_anchor(row: Rect, area: Rect) -> Rect {
    Rect::new(row.x, area.y, center(area).0 - row.x, area.h).inset(0.0, -BUTTON_GAP)
}

/// 一次只显示一张提示，鼠标主动查看的操作优先于当前焦点。
pub(super) fn draw_tips(app: &App, frame: &mut Frame<'_>, layout: &SettingsLayout) {
    let p = &*app.palette;
    let (x, y) = app.mouse();
    let mut tip = None;
    let mut focus_tip = None;
    for issue in app.settings_issues(layout) {
        let area = issue.area;
        let hovered =
            app.settings.hover == Some(SettingsPart::Issue(issue.setting)) && area.contains(x, y);
        draw_button(frame, p, area, issue.row, hovered, false);
        if issue.error {
            icons::error(frame, center(area), p.error, area);
        } else {
            icons::warning(frame, center(area), p.warning, area);
        }
        let content = (tip_anchor(issue.row, area), issue.message);
        if hovered {
            tip = Some(content);
        } else if app.setting_issue_focused(issue.setting) {
            focus_tip = Some(content);
        }
    }
    if !app.settings_tips_visible() {
        return;
    }
    for link in &app.hits.reset_links {
        let hovered = app.settings.hover == Some(SettingsPart::Reset(link.setting))
            && link.area.contains(x, y);
        if (hovered || reset_focused(app, link.setting))
            && let Some(row) = layout.title_row(link.setting, link.area)
        {
            let content = (tip_anchor(row, link.area), app.reset_label(link.setting));
            if hovered {
                tip = Some(content);
                break;
            }
            focus_tip = Some(content);
        }
    }
    // 分组标题中的恢复按钮由布局定位，作用于整组插件设置。
    let bulk = match app.settings.hover {
        Some(SettingsPart::Action(setting @ Setting::PluginResetAll(_))) => setting,
        _ => app.settings.selected,
    };
    if matches!(bulk, Setting::PluginResetAll(_))
        && let Some(row) = layout.row(bulk)
        && let Some(area) = layout.title_row(bulk, row.row)
    {
        let content = (tip_anchor(layout.body, area), bulk.label());
        if app.settings.hover == Some(SettingsPart::Action(bulk)) && area.contains(x, y) {
            tip = Some(content);
        } else if app.settings.keyboard
            && app.focus == Focus::Settings
            && app.settings.selected == bulk
        {
            focus_tip = Some(content);
        }
    }
    if let Some((anchor, message)) = tip.or(focus_tip) {
        super::super::tooltip::draw_field_tip(app, frame, anchor, message);
    }
}
