//! 把当前的配色和编辑器字体告诉插件进程，供插件自行绘制的内容与界面一致。

use cpui_render::Color;
use winc_theme::Palette;

use super::*;

/// 告诉插件的颜色名及其在配色中的取值。
type Named = (&'static str, fn(&Palette) -> Color);

/// 告诉插件的各个颜色。
const COLORS: [Named; 26] = [
    ("background", |p| p.editor_bg),
    ("popup", |p| p.popup_bg),
    ("border", |p| p.border),
    ("text", |p| p.text),
    ("textMuted", |p| p.text_muted),
    ("textDim", |p| p.text_dim),
    ("accent", |p| p.accent),
    ("error", |p| p.error),
    ("warning", |p| p.warning),
    ("hover", |p| p.hover),
    ("selection", |p| p.selection),
    ("selectionInactive", |p| p.selection_inactive),
    ("caret", |p| p.caret),
    ("currentLine", |p| p.current_line),
    ("lineNumber", |p| p.gutter_text),
    ("lineNumberCurrent", |p| p.gutter_text_current),
    ("searchMatch", |p| p.search_match),
    ("searchCurrent", |p| p.search_current),
    ("modified", |p| p.git_modified),
    ("added", |p| p.git_added),
    ("deleted", |p| p.git_deleted),
    ("keyword", |p| p.syntax_keyword),
    ("string", |p| p.syntax_string),
    ("number", |p| p.syntax_number),
    ("comment", |p| p.syntax_comment),
    ("function", |p| p.syntax_function),
];

/// `color` 的 `#rrggbbaa` 写法。
fn hex(color: Color) -> Json {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(byte);
    Json::String(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
}

/// 插件页面中正文的行高，以及代码的字号和行高，按界面字号 `size` 计算，与编辑区字号无关。
fn page_metrics(size: f32) -> Json {
    use crate::plugin_page::{code_line, code_size, text_line};
    let code_size = (f64::from(code_size(size)) * 100.0).round() / 100.0;
    Json::object([
        ("lineHeight", Json::Number(text_line(size).into())),
        ("codeSize", Json::Number(code_size)),
        ("codeLine", Json::Number(code_line(size).into())),
    ])
}

impl App {
    /// 当前的配色，以及编辑器字体的名称、字重、字号和行高。没有设置字体时名称为空值。
    pub(super) fn code_appearance(&self) -> Json {
        let family = self.config.editor_font.as_deref().map(str::trim);
        let family = family.filter(|name| !name.is_empty());
        let weight = crate::app::lifecycle::appearance::editor_font_weight(&self.config);
        let font = Json::object([
            (
                "family",
                family.map_or(Json::Null, |name| Json::String(name.to_owned())),
            ),
            ("weight", Json::Number(weight.into())),
            ("size", Json::Number(self.fonts.code.into())),
            ("lineHeight", Json::Number(self.fonts.line_height.into())),
        ]);
        let colors = COLORS.map(|(name, of)| (name, hex(of(&self.palette))));
        Json::object([
            ("dark", Json::Bool(self.palette.dark)),
            ("colors", Json::object(colors)),
            ("page", page_metrics(self.fonts.ui)),
            ("font", font),
        ])
    }

    /// 配色或字体变化后通知正在运行的插件，内容与上次相同时不发送。
    pub(in crate::app) fn code_appearance_changed(&mut self) {
        if (self.plugins.as_ref()).is_none_or(|plugins| plugins.code.running.is_empty()) {
            return;
        }
        let appearance = self.code_appearance();
        let mut message = None;
        let running = self
            .plugins
            .iter_mut()
            .flat_map(|p| p.code.running.values_mut());
        for process in running {
            if process.phase == Phase::Running && process.appearance != appearance {
                process.appearance = appearance.clone();
                let message = message.get_or_insert_with(|| {
                    messages::notification("winc/appearanceChanged", appearance.clone()).into()
                });
                process.broadcast(Arc::clone(message));
            }
        }
    }
}
