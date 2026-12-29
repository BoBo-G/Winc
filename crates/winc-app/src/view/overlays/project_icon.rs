//! 项目图标选择对话框。

use super::*;
use crate::app::workspace::project_icon::{BUILTIN_PROJECT_ICONS, ProjectIconLayout};
use cpui_render::StrokeStyle;

/// 绘制项目图标选择对话框：顶部实时徽章预览 + 10 色色板 + 8×6 内置图标网格 + 底部操作栏。
pub(in crate::view) fn draw_project_icon_dialog(app: &App, frame: &mut Frame<'_>) {
    let Some(dialog) = app.overlays.project_icon_dialog else {
        return;
    };
    let p = &*app.palette;
    let window = app.layout.window;
    let layout = ProjectIconLayout::compute(window);
    let panel = layout.panel;
    let (mx, my) = app.mouse_position();

    // 半透明遮罩 + 不透明居中卡片（与 Winc 其余模态对话框一致）。
    frame.rect(window, p.scrim);
    draw_card(frame, p, panel, RADIUS_CARD, p.popup_bg);

    // 标题栏 + 关闭按钮。
    let title_rect = Rect::new(
        panel.x + 14.0,
        layout.close.y,
        panel.w - 50.0,
        layout.close.h,
    );
    ui_text(
        frame,
        app,
        title_rect.x,
        title_rect,
        t!("workspace-project-icon-title"),
        p.text,
        panel,
    );
    if layout.close.contains(mx, my) {
        frame.rounded(layout.close, 5.0, p.hover);
    }
    icons::draw(
        frame,
        icons::Icon::Close,
        (
            layout.close.x + layout.close.w / 2.0,
            layout.close.y + layout.close.h / 2.0,
        ),
        11.0,
        1.4,
        p.text_dim,
        panel,
    );

    // 顶部实时徽章预览 + 色板圆点（与网格右边缘齐平）。
    let (bg, fg) = p.badges[dialog.color % winc_config::BADGE_COLORS];
    let selected_icon = BUILTIN_PROJECT_ICONS
        .get(dialog.icon)
        .copied()
        .unwrap_or(icons::Icon::Rocket);
    frame.rounded(layout.preview, 8.0, bg);
    icons::draw(
        frame,
        selected_icon,
        (
            layout.preview.x + layout.preview.w / 2.0,
            layout.preview.y + layout.preview.h / 2.0,
        ),
        18.0,
        1.6,
        fg,
        panel,
    );
    for (i, &rect) in layout.colors.iter().enumerate() {
        let swatch_bg = p.badges[i].0;
        let radius = rect.w / 2.0;
        if i == dialog.color {
            let outer = Rect::new(rect.x - 2.5, rect.y - 2.5, rect.w + 5.0, rect.h + 5.0);
            frame.stroke_rounded(
                outer,
                outer.w / 2.0,
                StrokeStyle::new(1.6),
                swatch_bg,
                panel,
            );
        } else if rect.contains(mx, my) {
            let outer = Rect::new(rect.x - 2.0, rect.y - 2.0, rect.w + 4.0, rect.h + 4.0);
            frame.stroke_rounded(outer, outer.w / 2.0, StrokeStyle::new(1.1), p.border, panel);
        }
        frame.rounded(rect, radius, swatch_bg);
    }

    // 8×6 紧凑内置图标网格（柔和圆角分组底板，仅悬停与选中态高亮）。
    frame.rounded(layout.grid_box, 8.0, p.group_bg);
    for (i, &rect) in layout.icons.iter().enumerate() {
        let Some(&icon) = BUILTIN_PROJECT_ICONS.get(i) else {
            continue;
        };
        let selected = i == dialog.icon;
        let hovered = rect.contains(mx, my);
        if selected {
            frame.rounded(rect, 6.0, bg.alpha(0.16));
            frame.stroke_rounded(rect, 6.0, StrokeStyle::new(1.4), bg, panel);
        } else if hovered {
            frame.rounded(rect, 6.0, p.hover);
        }
        let color = if selected {
            bg
        } else if hovered {
            p.text
        } else {
            p.text_muted
        };
        icons::draw(
            frame,
            icon,
            (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0),
            15.0,
            1.4,
            color,
            panel,
        );
    }

    // 底部按钮栏：「选择图片…」 + 「取消」/「保存」。
    let choose_bg = if layout.choose_file.contains(mx, my) {
        p.hover
    } else {
        p.group_bg
    };
    frame.rounded(layout.choose_file, 6.0, choose_bg);
    let choose_label = t!("workspace-project-icon-choose-file");
    let choose_tw = frame.measure(Font::ui(app.fonts.ui_small), choose_label);
    let choose_start = layout.choose_file.x + (layout.choose_file.w - (16.0 + choose_tw)) / 2.0;
    icons::draw(
        frame,
        icons::Icon::Image,
        (
            choose_start + 5.5,
            layout.choose_file.y + layout.choose_file.h / 2.0,
        ),
        12.0,
        1.3,
        p.text_muted,
        panel,
    );
    ui_text_small(
        frame,
        app,
        choose_start + 16.0,
        layout.choose_file,
        choose_label,
        p.text,
        panel,
    );

    let mut draw_text_button = |rect: Rect, label: &str, bg: Color, fg: Color| {
        frame.rounded(rect, 6.0, bg);
        let tw = frame.measure(Font::ui(app.fonts.ui_small), label);
        ui_text_small(
            frame,
            app,
            rect.x + (rect.w - tw) / 2.0,
            rect,
            label,
            fg,
            panel,
        );
    };
    let cancel_bg = if layout.cancel.contains(mx, my) {
        p.hover
    } else {
        p.group_bg
    };
    draw_text_button(layout.cancel, t!("common-cancel"), cancel_bg, p.text);

    let apply_bg = if layout.apply.contains(mx, my) {
        p.accent_fill.alpha(0.9)
    } else {
        p.accent_fill
    };
    draw_text_button(layout.apply, t!("common-save"), apply_bg, p.text_on_accent);
}
