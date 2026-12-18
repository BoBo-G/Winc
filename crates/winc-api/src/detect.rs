//! 快速识别一份 Markdown 文档是否为接口文档，以及识别 HTTP 请求/响应起始行。

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

use crate::model::DetectionLevel;

/// 支持识别的标准 HTTP 请求方法。
pub const HTTP_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

/// 判断文本是否为接口文档并返回触发级别。
///
/// - [`DetectionLevel::Strong`]：顶部 YAML Frontmatter 包含 `type: api`、`winc-api: true` 或 `api: true`
/// - [`DetectionLevel::Weak`]：文档中包含至少一个可执行的 `http` / `rest` 请求代码块（排除 `HTTP/1.x` 响应块）
/// - [`DetectionLevel::None`]：普通 Markdown 文档
#[must_use]
pub fn detect_api_document(markdown: &str) -> DetectionLevel {
    if has_strong_frontmatter_marker(markdown) {
        return DetectionLevel::Strong;
    }
    if has_executable_http_block(markdown) {
        return DetectionLevel::Weak;
    }
    DetectionLevel::None
}

/// 快速判断 Markdown 文档是否命中接口文档识别（强触发或弱触发）。
#[must_use]
pub fn is_api_document(markdown: &str) -> bool {
    detect_api_document(markdown).is_api()
}

/// 解析 HTTP 请求行，返回 `(方法, URL, 可选协议版本)`；不是有效请求行时返回 `None`。
///
/// 与 `winc-editor::tools::http` 保持一致：既支持 `POST https://... HTTP/1.1`，也支持省略 `GET`
/// 直接写 `https://...` 或 `{{base_url}}/...`。
#[must_use]
pub fn parse_request_line(line: &str) -> Option<(String, String, Option<String>)> {
    let mut words = line.split_whitespace();
    let first = words.next()?;
    let upper = first.to_ascii_uppercase();
    if HTTP_METHODS.contains(&upper.as_str()) {
        let url = words.next()?;
        let version = words
            .next()
            .filter(|w| w.starts_with("HTTP/"))
            .map(ToOwned::to_owned);
        return Some((upper, url.to_owned(), version));
    }
    let looks_like_url = ["http://", "https://", "{{"]
        .iter()
        .any(|prefix| first.starts_with(prefix));
    if looks_like_url {
        let version = words
            .next()
            .filter(|w| w.starts_with("HTTP/"))
            .map(ToOwned::to_owned);
        return Some(("GET".to_owned(), first.to_owned(), version));
    }
    None
}

/// 解析 HTTP 响应状态行（例如 `HTTP/1.1 200 OK`），返回 `(完整状态行, 状态码)`。
#[must_use]
pub fn parse_status_line(line: &str) -> Option<(String, u16)> {
    let trimmed = line.trim();
    if !trimmed.starts_with("HTTP/") {
        return None;
    }
    let mut words = trimmed.split_whitespace();
    let _proto = words.next()?;
    let code_str = words.next()?;
    let status: u16 = code_str.parse().ok()?;
    Some((trimmed.to_owned(), status))
}

/// 解析变量定义行 `@name = value`。
#[must_use]
pub fn parse_var_line(trimmed: &str) -> Option<(&str, &str)> {
    let (name, value) = trimmed.strip_prefix('@')?.split_once('=')?;
    let name = name.trim();
    let valid = !name.is_empty() && !name.contains(char::is_whitespace);
    valid.then(|| (name, value.trim()))
}

/// 判断一行是否为 HTTP 块内的注释（`#` 或 `//` 开头）。
#[must_use]
pub fn is_http_comment(trimmed: &str) -> bool {
    trimmed.starts_with('#') || trimmed.starts_with("//")
}

/// 判断代码块语言标签是否为 HTTP 代码块（`http` 或 `rest`）。
#[must_use]
pub fn is_http_fence_lang(info: &str) -> bool {
    let lang = info.split_whitespace().next().unwrap_or("");
    lang.eq_ignore_ascii_case("http") || lang.eq_ignore_ascii_case("rest")
}

/// 判断一段 `http` 代码块正文是否为可执行请求（而非 `HTTP/1.x` 响应示例）。
#[must_use]
pub fn is_executable_http_content(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_http_comment(trimmed) || parse_var_line(trimmed).is_some() {
            continue;
        }
        if parse_status_line(trimmed).is_some() {
            return false;
        }
        return parse_request_line(trimmed).is_some();
    }
    false
}

/// 提取文档顶部的 YAML Frontmatter 原文及其完整字节范围（含首尾 `---`）。
#[must_use]
pub fn extract_frontmatter_slice(markdown: &str) -> Option<(&str, std::ops::Range<usize>)> {
    let bom = if markdown.starts_with('\u{feff}') {
        3
    } else {
        0
    };
    let rest = &markdown[bom..];
    let after_open = rest
        .strip_prefix("---\r\n")
        .or_else(|| rest.strip_prefix("---\n"))?;
    let open_len = rest.len() - after_open.len();
    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" || trimmed == "..." {
            let body = &after_open[..offset];
            let full_end = bom + open_len + offset + line.len();
            return Some((body, bom..full_end));
        }
        offset += line.len();
    }
    None
}

fn has_strong_frontmatter_marker(markdown: &str) -> bool {
    let Some((body, _)) = extract_frontmatter_slice(markdown) else {
        return false;
    };
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, raw_val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = raw_val
            .trim()
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        if (key == "type" && (val == "api" || val == "http-api" || val == "openapi"))
            || ((key == "winc-api" || key == "winc_api" || key == "api") && val == "true")
        {
            return true;
        }
    }
    false
}

fn has_executable_http_block(markdown: &str) -> bool {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut in_http_block = false;
    let mut buf = String::new();
    for event in Parser::new_ext(markdown, opts) {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                if is_http_fence_lang(&info) {
                    in_http_block = true;
                    buf.clear();
                }
            }
            Event::Text(text) if in_http_block => {
                buf.push_str(&text);
            }
            Event::End(pulldown_cmark::TagEnd::CodeBlock) if in_http_block => {
                in_http_block = false;
                if is_executable_http_content(&buf) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
