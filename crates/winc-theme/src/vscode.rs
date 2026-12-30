//! 从本机 VS Code 配色文件读取基本颜色，交给现有主题格式生成预览和可独立使用的文件。

mod colors;
mod sources;
pub use sources::{Source, installed};

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use winc_config::Json;
use winc_i18n::t;

use super::list::BuiltIn;
use super::{Color, Palette, SYNTAX_COUNT, TokenStyle, Tokens, custom, luminance, opaque};

/// 导入自 VS Code 配色文件的结果。
#[derive(Debug)]
pub struct Import {
    /// 主题显示名称。
    pub name: String,
    /// 生成的调色板。
    pub palette: Palette,
    /// 无法转换而跳过的规则数。
    pub skipped: usize,
    tokens: Tokens,
    base: &'static str,
}

impl Import {
    /// 生成可独立保存的 Winc 主题文件内容。
    pub fn file(&self, name: &str) -> String {
        custom::theme_file(name, self.base, &self.tokens, &self.palette)
    }
}

// 一个普通的配色文件通常在几百 KB 以内。对整条继承链共用读取预算。
const BYTE_LIMIT: usize = 16 * 1024 * 1024;

#[allow(
    clippy::disallowed_methods,
    reason = "读取用户选择的本机主题和扩展清单"
)]
fn read(path: &Path, budget: &mut usize) -> Result<String, String> {
    let mut read = || -> std::io::Result<String> {
        if !std::fs::metadata(path)?.is_file() {
            return Err(std::io::Error::other(t!("theme-import-invalid-file")));
        }
        let file = std::fs::File::open(path)?;
        let mut text = String::new();
        file.take(*budget as u64 + 1).read_to_string(&mut text)?;
        *budget = budget
            .checked_sub(text.len())
            .ok_or_else(|| std::io::Error::other(t!("theme-import-too-large")))?;
        Ok(text)
    };
    read().map_err(|error| format!("{}: {error}", path.display()))
}

fn json(path: &Path, budget: &mut usize) -> Result<Json, String> {
    Json::parse_jsonc(&read(path, budget)?)
        .map(|(value, _)| value)
        .ok_or_else(|| {
            format!(
                "{}: {}",
                path.display(),
                t!("config-custom-theme-invalid-json")
            )
        })
}

fn relative(path: &Path, value: &str) -> Result<PathBuf, String> {
    let child = Path::new(value);
    if value.is_empty()
        || child.has_root()
        || child
            .components()
            .any(|part| matches!(part, std::path::Component::Prefix(_)))
    {
        return Err(format!("{}: {value}", path.display()));
    }
    Ok(path.with_file_name(child))
}

#[derive(Default)]
struct Layers {
    /// 只允许读取这一目录（已规范化）之内的文件，`None` 时不限制。
    root: Option<PathBuf>,
    colors: BTreeMap<String, Json>,
    rules: Vec<Json>,
    kind: Option<String>,
    name: Option<String>,
    skipped: usize,
}

impl Layers {
    /// 规范化 `path`。限定了目录而文件在目录之外时返回错误。
    fn confine(&self, path: &Path) -> Result<PathBuf, String> {
        let canonical = winc_config::files::canonicalize(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        match &self.root {
            Some(root) if !canonical.starts_with(root) => Err(format!(
                "{}: {}",
                path.display(),
                t!("cmd-cli-plugin-import-outside")
            )),
            _ => Ok(canonical),
        }
    }

    fn load(
        &mut self,
        path: &Path,
        parents: &mut Vec<PathBuf>,
        budget: &mut usize,
    ) -> Result<(), String> {
        let canonical = self.confine(path)?;
        if parents.len() >= 32 || parents.contains(&canonical) {
            return Err(format!(
                "{}: {}",
                path.display(),
                t!("theme-import-inheritance")
            ));
        }
        let data = json(path, budget)?;
        if ["include", "colors", "tokenColors", "semanticTokenColors"]
            .iter()
            .all(|key| data.get(key).is_none())
        {
            return Err(format!(
                "{}: {}",
                path.display(),
                t!("theme-import-invalid-file")
            ));
        }
        parents.push(canonical);
        let invalid = |field: &str| {
            format!(
                "{}: {field}: {}",
                path.display(),
                t!("theme-import-invalid-file")
            )
        };
        if let Some(base) = data.get("include") {
            self.load(
                &relative(path, base.as_str().ok_or_else(|| invalid("include"))?)?,
                parents,
                budget,
            )?;
        }
        parents.pop();
        if let Some(colors) = data.get("colors") {
            self.colors
                .extend(colors.as_object().ok_or_else(|| invalid("colors"))?.clone());
        }
        if let Some(tokens) = data.get("tokenColors") {
            if let Some(file) = tokens.as_str() {
                let path = self.confine(&relative(path, file)?)?;
                self.rules.extend(sources::textmate(&path, budget)?);
            } else {
                self.rules
                    .extend_from_slice(tokens.as_array().ok_or_else(|| invalid("tokenColors"))?);
            }
        }
        self.skipped += data
            .get("semanticTokenColors")
            .and_then(Json::as_object)
            .map_or(0, BTreeMap::len);
        if let Some(kind) = data.get("type").and_then(Json::as_str) {
            self.kind = Some(kind.to_owned());
        }
        // 子文件未命名时用自己的文件名，不能沿用继承的主题名。
        self.name = data.get("name").and_then(Json::as_str).map(str::to_owned);
        Ok(())
    }
}

fn rgba(value: &str) -> Option<Color> {
    let hex = value.strip_prefix('#')?;
    if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let long = hex.len() >= 6;
    let byte = |i| {
        if long {
            u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()
        } else {
            u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|n| n * 17)
        }
    };
    let mut color = Color::hex(u32::from_be_bytes([0, byte(0)?, byte(1)?, byte(2)?]));
    if matches!(hex.len(), 4 | 8) {
        color.a = f32::from(byte(3)?) / 255.0;
    }
    Some(color)
}

/// 更新作用域槽位的最佳匹配：同样具体的匹配由后出现的规则替换。
fn pick_best<T: Copy>(
    slot: &mut Option<(usize, usize, usize, T)>,
    rank: usize,
    depth: usize,
    index: usize,
    value: Option<T>,
) {
    if let Some(value) = value
        && slot.is_none_or(|(r, d, ..)| rank < r || (rank == r && depth >= d))
    {
        *slot = Some((rank, depth, index, value));
    }
}

/// 规则 `index` 是否为任一槽位的生效规则。
fn won<T>(slots: &[Option<(usize, usize, usize, T)>; SYNTAX_COUNT], index: usize) -> bool {
    slots
        .iter()
        .flatten()
        .any(|&(_, _, winner, _)| winner == index)
}

/// 按作用域规则得出的语法色与字体样式，下标同 [`Tokens::resolved_syntax`]。
///
/// 没有作用域的规则给出普通文字的颜色或字体样式。既没有有效前景色也没有有效字体样式、
/// 不是任何语法槽位的生效规则或带不支持的字体样式修饰词的规则计入跳过的数量。
fn syntax(layers: &mut Layers) -> ([Option<Color>; SYNTAX_COUNT], [TokenStyle; SYNTAX_COUNT]) {
    let mut colors = [None; SYNTAX_COUNT];
    let mut styles = [TokenStyle::PLAIN; SYNTAX_COUNT];
    // 每个语法槽位当前生效的颜色和样式规则：代表作用域的序号、选择器段数、规则序号和值。
    let mut best_color: [Option<(usize, usize, usize, Color)>; SYNTAX_COUNT] = [None; SYNTAX_COUNT];
    let mut best_style: [Option<(usize, usize, usize, TokenStyle)>; SYNTAX_COUNT] =
        [None; SYNTAX_COUNT];
    let mut scoped = Vec::new();
    for (index, rule) in layers.rules.iter().enumerate() {
        let settings = rule.get("settings");
        let fg = settings
            .and_then(|s| s.get("foreground"))
            .and_then(Json::as_str)
            .and_then(rgba);
        let (font_style, unsupported) = match settings.and_then(|s| s.get("fontStyle")) {
            Some(value) => match value.as_str() {
                Some(raw) => {
                    let (style, bad) = TokenStyle::parse_flags(raw);
                    // 仅含不支持修饰词（如 `underline`）的规则不覆盖前序的斜体/粗体；
                    // 空字符串仍作为显式复位为 `PLAIN`。
                    let style = (!(style == TokenStyle::PLAIN && bad)).then_some(style);
                    (style, bad)
                }
                None => (None, true),
            },
            None => (None, false),
        };
        if fg.is_none() && font_style.is_none() {
            layers.skipped += 1;
            continue;
        }
        let Some(scope) = rule.get("scope") else {
            if let Some(color) = fg {
                colors[0] = Some(color);
            }
            if let Some(style) = font_style {
                styles[0] = style;
            }
            if unsupported {
                layers.skipped += 1;
            }
            continue;
        };
        scoped.push((index, unsupported));
        let scopes = scope.as_array().unwrap_or(std::slice::from_ref(scope));
        for selector in scopes
            .iter()
            .filter_map(Json::as_str)
            .flat_map(|s| s.split(','))
            .map(str::trim)
        {
            for (key, names) in colors::SCOPES {
                for (rank, name) in names.iter().enumerate() {
                    let Some(depth) = colors::specificity(selector, name) else {
                        continue;
                    };
                    pick_best(&mut best_color[key], rank, depth, index, fg);
                    pick_best(&mut best_style[key], rank, depth, index, font_style);
                }
            }
        }
    }
    for (index, unsupported) in scoped {
        if !(won(&best_color, index) || won(&best_style, index)) || unsupported {
            layers.skipped += 1;
        }
    }
    for (color, found) in colors.iter_mut().zip(best_color).skip(1) {
        *color = found.map(|(.., fg)| fg);
    }
    for (style, found) in styles.iter_mut().zip(best_style).skip(1) {
        if let Some((.., value)) = found {
            *style = value;
        }
    }
    (colors, styles)
}

/// 加载继承的颜色和语法规则。扩展声明的名称、外观优先于文件本身。
///
/// # Errors
///
/// 文件无法读取、格式无效或超过大小预算时返回原因。
pub fn convert(
    path: &Path,
    source: Option<&Source>,
    fallback_dark: bool,
) -> Result<Import, String> {
    convert_in(Layers::default(), path, source, fallback_dark)
}

/// 同 [`convert`]，但主题文件及其引用的文件都须位于目录 `root` 之内，解析符号链接之后也是。
///
/// # Errors
///
/// 路径超出 `root`、文件无法读取、格式无效或超过大小预算时返回原因。
pub fn convert_inside(root: &Path, path: &Path, source: &Source) -> Result<Import, String> {
    let root =
        winc_config::files::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let layers = Layers {
        root: Some(root),
        ..Layers::default()
    };
    convert_in(layers, path, Some(source), source.dark)
}

fn convert_in(
    mut layers: Layers,
    path: &Path,
    source: Option<&Source>,
    fallback_dark: bool,
) -> Result<Import, String> {
    layers.load(path, &mut Vec::new(), &mut { BYTE_LIMIT })?;
    let (syntax, styles) = syntax(&mut layers);
    let lookup = |key: &str| -> Result<Option<Color>, String> {
        let Some(value) = layers.colors.get(key) else {
            return Ok(None);
        };
        if matches!(value, Json::Null) {
            return Ok(None);
        }
        let color = value.as_str().and_then(rgba).ok_or_else(|| {
            format!(
                "{}: {key}: {}",
                path.display(),
                t!("theme-import-invalid-color")
            )
        })?;
        // 光标色还用作强调色的后备，不能把全透明光标合成为与底色相同的强调色。
        Ok((key != "editorCursor.foreground" || color.a > 0.0).then_some(color))
    };
    let background = lookup(colors::BACKGROUND)?;
    let dark = source
        .map(|s| s.dark)
        .or(match layers.kind.as_deref() {
            Some("dark" | "hc" | "hcDark") => Some(true),
            Some("light" | "hcLight") => Some(false),
            _ => None,
        })
        .or_else(|| background.map(|c| luminance(c) < 0.35))
        .unwrap_or(fallback_dark);
    let base = BuiltIn::closest(dark, background);
    let mut tokens = base.tokens;
    if let Some(c) = background {
        tokens.card = opaque(c, tokens.card);
    }
    let card = tokens.card;
    for (i, color) in syntax.into_iter().enumerate() {
        if let Some(c) = color {
            tokens.set_syntax(i, opaque(c, card));
        }
    }
    for &(slot, keys) in colors::WORKBENCH {
        if let Some(c) = keys.iter().find_map(|key| lookup(key).transpose()) {
            *slot.color(&mut tokens) = opaque(c?, card);
        }
    }
    tokens.overrides.import(lookup)?;
    tokens.overrides.syntax_styles = styles;
    let name = source
        .map(|s| s.name.as_str())
        .or(layers.name.as_deref())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| path.file_stem()?.to_str())
        .unwrap_or("VS Code")
        .to_owned();
    Ok(Import {
        name,
        palette: base.build(tokens),
        tokens,
        skipped: layers.skipped,
        base: base.id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vscode_import_maps_font_style_including_style_only_and_reset_rules() {
        let dir = std::env::temp_dir().join(format!("winc-vscode-style-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("theme.jsonc");
        let text = r##"{
            "name": "Styled",
            "type": "dark",
            "colors": {
                "editor.background": "#1f2430",
                "editor.foreground": "#d4d4d4"
            },
            "tokenColors": [
                { "scope": "keyword", "settings": { "foreground": "#c678dd", "fontStyle": "italic" } },
                { "scope": "keyword.control", "settings": { "fontStyle": "underline" } },
                { "scope": "entity.name.type", "settings": { "fontStyle": "bold" } },
                { "scope": "comment", "settings": { "foreground": "#7f848e", "fontStyle": "italic" } },
                { "scope": "comment.line.double-slash", "settings": { "fontStyle": "" } },
                { "scope": "string", "settings": { "foreground": "#98c379", "fontStyle": "italic underline" } }
            ]
        }"##;
        std::fs::write(&path, text).unwrap();

        let imported = convert(&path, None, true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(imported.skipped, 2);
        assert_eq!(
            imported
                .palette
                .token_style(winc_syntax::TokenKind::Keyword),
            TokenStyle {
                italic: true,
                bold: false
            }
        );
        assert_eq!(
            imported.palette.token_style(winc_syntax::TokenKind::Type),
            TokenStyle {
                italic: false,
                bold: true
            }
        );
        assert_eq!(
            imported
                .palette
                .token_style(winc_syntax::TokenKind::Comment),
            TokenStyle::PLAIN
        );
        assert_eq!(
            imported.palette.token_style(winc_syntax::TokenKind::String),
            TokenStyle {
                italic: true,
                bold: false
            }
        );

        let file = imported.file("Styled");
        let (reloaded, problems) = custom::parse_theme("styled", &file).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(reloaded.palette, imported.palette);
    }
}
