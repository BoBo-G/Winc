//! 无损局部文本补丁生成与标准 Markdown 渲染。
//!
//! 所有的参数表修改、请求联动、响应同步和新增接口均输出最小化的 [`TextEdit`] 列表，
//! 既可直接通过 [`apply_edits`] 应用到字符串，也能在 Winc 编辑器内作为单次撤销事务写入 `Rope`。

use std::fmt;

use crate::model::{
    ApiDocument, ByteSpan, CaptureSource, Endpoint, Frontmatter, HttpRequestBlock,
    HttpResponseBlock, ParamColumn, ParamTable, ParamTableKind,
};

/// 单条无损字节范围替换补丁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// 原文中的 UTF-8 字节区间（`start == end` 表示纯插入）。
    pub range: ByteSpan,
    /// 替换后的文本。
    pub replacement: String,
}

/// 应用补丁时可能出现的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// 范围越界或 `start > end`。
    OutOfBounds(ByteSpan),
    /// 字节偏移不在 UTF-8 字符边界上。
    InvalidCharBoundary(usize),
    /// 两条补丁的范围发生重叠。
    OverlappingEdits {
        /// 第一条补丁范围。
        first: ByteSpan,
        /// 第二条补丁范围。
        second: ByteSpan,
    },
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds(r) => write!(f, "补丁范围越界：{}..{}", r.start, r.end),
            Self::InvalidCharBoundary(pos) => write!(f, "补丁偏移不在 UTF-8 字符边界：{pos}"),
            Self::OverlappingEdits { first, second } => write!(
                f,
                "补丁范围重叠：{}..{} 与 {}..{}",
                first.start, first.end, second.start, second.end
            ),
        }
    }
}

impl std::error::Error for PatchError {}

/// 将一组不重叠的 [`TextEdit`] 应用到 `source`，返回更新后的文本。
///
/// 内部会自动按起始偏移降序排序，因此调用方无需手动控制顺序。
///
/// # Errors
///
/// 若存在越界、非 UTF-8 字符边界或区间重叠，返回 [`PatchError`]。
pub fn apply_edits(source: &str, edits: &[TextEdit]) -> Result<String, PatchError> {
    if edits.is_empty() {
        return Ok(source.to_owned());
    }

    let mut ordered: Vec<&TextEdit> = edits.iter().collect();
    ordered.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then(a.range.end.cmp(&b.range.end))
    });

    for edit in &ordered {
        if edit.range.start > edit.range.end || edit.range.end > source.len() {
            return Err(PatchError::OutOfBounds(edit.range.clone()));
        }
        if !source.is_char_boundary(edit.range.start) {
            return Err(PatchError::InvalidCharBoundary(edit.range.start));
        }
        if !source.is_char_boundary(edit.range.end) {
            return Err(PatchError::InvalidCharBoundary(edit.range.end));
        }
    }

    for pair in ordered.windows(2) {
        if pair[0].range.end > pair[1].range.start {
            return Err(PatchError::OverlappingEdits {
                first: pair[0].range.clone(),
                second: pair[1].range.clone(),
            });
        }
    }

    let mut out = source.to_owned();
    for edit in ordered.into_iter().rev() {
        out.replace_range(edit.range.clone(), &edit.replacement);
    }
    Ok(out)
}

/// 将 [`ParamTable`] 渲染为整洁的 GFM Markdown 表格（不含末尾多余换行）。
#[must_use]
pub fn render_param_table(table: &ParamTable) -> String {
    let columns = if table.columns.is_empty() {
        match table.kind {
            ParamTableKind::Request => ParamTable::standard_request_columns(),
            ParamTableKind::Response => ParamTable::standard_response_columns(),
        }
    } else {
        table.columns.clone()
    };

    let headers: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            table
                .raw_headers
                .get(i)
                .filter(|h| !h.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| col.header_label(table.kind).to_owned())
        })
        .collect();

    let mut lines = Vec::with_capacity(table.rows.len() + 2);
    lines.push(format_table_row(&headers));
    let sep: Vec<String> = headers.iter().map(|_| "---".to_owned()).collect();
    lines.push(format_table_row(&sep));

    for row in &table.rows {
        let cells: Vec<String> = columns
            .iter()
            .map(|col| match col {
                ParamColumn::Name => {
                    let display = if row.enabled {
                        row.name.as_str()
                    } else {
                        // 禁用参数加 `~` 前缀，便于解析往返保持禁用状态
                        return format!("`~{}`", escape_md_cell(&row.name));
                    };
                    format!("`{}`", escape_md_cell(display))
                }
                ParamColumn::Location => escape_md_cell(row.location.as_str()),
                ParamColumn::Type => escape_md_cell(&row.param_type),
                ParamColumn::Required => escape_md_cell(row.required.as_table_text()),
                ParamColumn::Example => escape_md_cell(&row.example),
                ParamColumn::Description => escape_md_cell(&row.description),
                ParamColumn::Custom(header) => row
                    .extra_cells
                    .iter()
                    .find(|(h, _)| h == header)
                    .map_or_else(String::new, |(_, v)| escape_md_cell(v)),
            })
            .collect();
        lines.push(format_table_row(&cells));
    }

    lines.join("\n")
}

/// 将 [`HttpRequestBlock`] 渲染为代码块内部正文（不含围栏首尾反引号）。
#[must_use]
pub fn render_http_request_inner(req: &HttpRequestBlock) -> String {
    let mut lines: Vec<String> = Vec::new();

    for comment in &req.leading_comments {
        lines.push(comment.clone());
    }
    for var in &req.inline_vars {
        lines.push(format!("@{} = {}", var.name, var.value));
    }
    for cap in &req.captures {
        let expr = match &cap.source {
            CaptureSource::JsonPath(p) => p.clone(),
            CaptureSource::Header(h) => format!("header:{h}"),
            CaptureSource::Status => "status".to_owned(),
            CaptureSource::Body => "body".to_owned(),
        };
        lines.push(format!("# @capture {} = {}", cap.var_name, expr));
    }

    let req_line = match &req.http_version {
        Some(ver) if !ver.is_empty() => format!("{} {} {}", req.method, req.url, ver),
        _ => format!("{} {}", req.method, req.url),
    };
    lines.push(req_line);

    for (name, val) in &req.headers {
        lines.push(format!("{name}: {val}"));
    }

    if !req.body.trim().is_empty() {
        lines.push(String::new());
        lines.push(req.body.trim_end_matches(['\r', '\n']).to_owned());
    }

    lines.join("\n")
}

/// 将 [`HttpResponseBlock`] 渲染为代码块内部正文（不含围栏首尾反引号）。
#[must_use]
pub fn render_http_response_inner(resp: &HttpResponseBlock) -> String {
    if !resp.language.eq_ignore_ascii_case("http") && !resp.language.eq_ignore_ascii_case("rest") {
        return resp.body.trim_end_matches(['\r', '\n']).to_owned();
    }
    let mut lines: Vec<String> = Vec::new();
    let status_line = if resp.status_line.trim().is_empty() {
        format!("HTTP/1.1 {}", resp.status)
    } else {
        resp.status_line.clone()
    };
    lines.push(status_line);
    for (name, val) in &resp.headers {
        lines.push(format!("{name}: {val}"));
    }
    if !resp.body.trim().is_empty() {
        lines.push(String::new());
        lines.push(resp.body.trim_end_matches(['\r', '\n']).to_owned());
    }
    lines.join("\n")
}

/// 将单个 [`Endpoint`] 渲染为标准 5 段式 Markdown 文本。
#[must_use]
pub fn render_endpoint_markdown(ep: &Endpoint) -> String {
    let hashes = "#".repeat(ep.heading_level.clamp(2, 5) as usize);
    let sub_hashes = "#".repeat((ep.heading_level.clamp(2, 5) + 1).min(6) as usize);
    let mut sections: Vec<String> = Vec::new();

    sections.push(format!("{hashes} {}", ep.name));

    if !ep.description.trim().is_empty() {
        sections.push(ep.description.trim().to_owned());
    }

    if let Some(table) = &ep.request_params
        && !table.rows.is_empty()
    {
        sections.push(format!(
            "{sub_hashes} 请求参数\n\n{}",
            render_param_table(table)
        ));
    }

    if let Some(req) = &ep.request {
        sections.push(format!(
            "{sub_hashes} 请求示例\n\n```http\n{}\n```",
            render_http_request_inner(req)
        ));
    }

    if let Some(table) = &ep.response_params
        && !table.rows.is_empty()
    {
        sections.push(format!(
            "{sub_hashes} 响应参数\n\n{}",
            render_param_table(table)
        ));
    }

    if let Some(resp) = &ep.response_example {
        let lang = if resp.language.is_empty() {
            "http"
        } else {
            resp.language.as_str()
        };
        sections.push(format!(
            "{sub_hashes} 响应示例\n\n```{lang}\n{}\n```",
            render_http_response_inner(resp)
        ));
    }

    sections.join("\n\n")
}

/// 将 [`Frontmatter`] 渲染为 YAML Frontmatter 文本块。
#[must_use]
pub fn render_frontmatter(fm: &Frontmatter) -> String {
    let mut lines = vec!["---".to_owned()];
    lines.push(format!("type: {}", fm.doc_type.as_deref().unwrap_or("api")));
    if let Some(title) = &fm.title {
        lines.push(format!("title: {}", yaml_scalar(title)));
    }
    if let Some(base_url) = &fm.base_url {
        lines.push(format!("base_url: {}", yaml_scalar(base_url)));
    }
    if let Some(env_file) = &fm.env_file {
        lines.push(format!("env: {}", yaml_scalar(env_file)));
    }
    if let Some(auth) = &fm.auth {
        lines.push(format!("auth: {}", yaml_scalar(auth)));
    }
    for (k, v) in &fm.extra {
        lines.push(format!("{k}: {}", yaml_scalar(v)));
    }
    let extra_vars: Vec<&(String, String)> = fm
        .vars
        .iter()
        .filter(|(k, _)| k != "base_url" && !fm.extra.iter().any(|(ek, _)| ek == k))
        .collect();
    if !extra_vars.is_empty() {
        lines.push("vars:".to_owned());
        for (k, v) in extra_vars {
            lines.push(format!("  {k}: {}", yaml_scalar(v)));
        }
    }
    lines.push("---".to_owned());
    lines.join("\n")
}

/// 将整份 [`ApiDocument`] 渲染为完整的标准 Markdown 接口文档。
#[must_use]
pub fn render_document_markdown(doc: &ApiDocument) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(render_frontmatter(&doc.frontmatter));

    let heading_title = doc
        .title
        .as_deref()
        .or(doc.frontmatter.title.as_deref())
        .unwrap_or("API 接口文档");
    parts.push(format!("# {heading_title}"));

    for ep in &doc.endpoints {
        parts.push(render_endpoint_markdown(ep));
    }

    let mut out = parts.join("\n\n");
    out.push('\n');
    out
}

/// 生成局部补丁：替换或插入接口的「请求参数表」。
#[must_use]
pub fn patch_request_params(
    source: &str,
    endpoint: &Endpoint,
    new_table: &ParamTable,
) -> Vec<TextEdit> {
    let rendered = render_param_table(new_table);
    if let Some(old) = &endpoint.request_params
        && old.table_span.start < old.table_span.end
        && old.table_span.end <= source.len()
    {
        return vec![TextEdit {
            range: old.table_span.clone(),
            replacement: rendered,
        }];
    }

    let sub_hashes = "#".repeat((endpoint.heading_level.clamp(2, 5) + 1).min(6) as usize);
    let block = format!("\n\n{sub_hashes} 请求参数\n\n{rendered}");
    let insert_at = if let Some(req) = &endpoint.request {
        // 插在请求示例小节标题或代码块之前
        req.fence_span.start
    } else {
        endpoint.section_span.end
    };
    let replacement = if insert_at < endpoint.section_span.end {
        format!("{sub_hashes} 请求参数\n\n{rendered}\n\n")
    } else {
        block
    };
    vec![TextEdit {
        range: insert_at..insert_at,
        replacement,
    }]
}

/// 生成局部补丁：替换接口的 `http` 请求代码块正文（保留原始围栏标记与外部排版）。
#[must_use]
pub fn patch_http_request(
    source: &str,
    endpoint: &Endpoint,
    new_req: &HttpRequestBlock,
) -> Vec<TextEdit> {
    let newline = detect_newline(source);
    let rendered = format!(
        "{}{newline}",
        render_http_request_inner(new_req).replace('\n', newline)
    );
    if let Some(old) = &endpoint.request
        && old.inner_span.end <= source.len()
        && old.fence_span.start < old.fence_span.end
    {
        return vec![TextEdit {
            range: old.inner_span.clone(),
            replacement: rendered,
        }];
    }
    let sub_hashes = "#".repeat((endpoint.heading_level.clamp(2, 5) + 1).min(6) as usize);
    let insert_at = endpoint.section_span.end.min(source.len());
    vec![TextEdit {
        range: insert_at..insert_at,
        replacement: format!(
            "{newline}{newline}{sub_hashes} 请求示例{newline}{newline}```http{newline}{rendered}```"
        ),
    }]
}

/// 原子生成局部补丁：同时更新「请求参数表」与「请求示例」代码块。
#[must_use]
pub fn patch_request_sync_both(
    source: &str,
    endpoint: &Endpoint,
    new_table: &ParamTable,
    new_req: &HttpRequestBlock,
) -> Vec<TextEdit> {
    let mut edits = patch_request_params(source, endpoint, new_table);
    edits.extend(patch_http_request(source, endpoint, new_req));
    edits
}

/// 生成局部补丁：将实测/编辑后的「响应参数表」与「响应示例」无损回写到接口区块。
///
/// - 已有对应表格/代码块时仅原位替换该区块
/// - 原本缺失时按 `响应参数` → `响应示例` 顺序干净追加到当前接口区块末尾，不影响文档其他接口
#[must_use]
pub fn patch_response_sync(
    source: &str,
    endpoint: &Endpoint,
    new_resp_params: Option<&ParamTable>,
    new_resp_example: &HttpResponseBlock,
) -> Vec<TextEdit> {
    let newline = detect_newline(source);
    let sub_hashes = "#".repeat((endpoint.heading_level.clamp(2, 5) + 1).min(6) as usize);
    let mut edits = Vec::new();
    let mut append_parts: Vec<String> = Vec::new();

    if let Some(table) = new_resp_params {
        let rendered_table = render_param_table(table).replace('\n', newline);
        if let Some(old) = &endpoint.response_params
            && old.table_span.start < old.table_span.end
            && old.table_span.end <= source.len()
        {
            edits.push(TextEdit {
                range: old.table_span.clone(),
                replacement: rendered_table,
            });
        } else if !table.rows.is_empty() {
            append_parts.push(format!(
                "{sub_hashes} 响应参数{newline}{newline}{rendered_table}"
            ));
        }
    }

    let rendered_resp = format!(
        "{}{newline}",
        render_http_response_inner(new_resp_example).replace('\n', newline)
    );
    if let Some(old) = &endpoint.response_example
        && old.fence_span.start < old.fence_span.end
        && old.inner_span.end <= source.len()
    {
        // 如果原响应示例是纯 `json` 块，替换整个围栏为标准 `http` 块（带状态行），否则仅替换内部正文
        if old.language.eq_ignore_ascii_case("http") || old.language.eq_ignore_ascii_case("rest") {
            edits.push(TextEdit {
                range: old.inner_span.clone(),
                replacement: rendered_resp,
            });
        } else {
            edits.push(TextEdit {
                range: old.fence_span.clone(),
                replacement: format!("```http{newline}{rendered_resp}```"),
            });
        }
    } else {
        append_parts.push(format!(
            "{sub_hashes} 响应示例{newline}{newline}```http{newline}{rendered_resp}```"
        ));
    }

    if !append_parts.is_empty() {
        let insert_at = endpoint.section_span.end.min(source.len());
        let prefix = if insert_at > 0 && !source[..insert_at].ends_with('\n') {
            format!("{newline}{newline}")
        } else if insert_at > 1 && !source[..insert_at].ends_with("\n\n") {
            newline.to_owned()
        } else {
            String::new()
        };
        edits.push(TextEdit {
            range: insert_at..insert_at,
            replacement: format!(
                "{prefix}{}",
                append_parts.join(&format!("{newline}{newline}"))
            ),
        });
    }

    edits
}

/// 生成局部补丁：在文档末尾追加一个新建的接口区块。
#[must_use]
pub fn patch_append_endpoint(source: &str, new_endpoint: &Endpoint) -> TextEdit {
    let newline = detect_newline(source);
    let rendered = render_endpoint_markdown(new_endpoint).replace('\n', newline);
    let end = source.len();
    let trimmed_end = source.trim_end_matches(['\r', '\n']).len();
    let replacement = if trimmed_end == 0 {
        format!("{rendered}{newline}")
    } else {
        format!("{newline}{newline}{rendered}{newline}")
    };
    TextEdit {
        range: trimmed_end..end,
        replacement,
    }
}

fn format_table_row(cells: &[String]) -> String {
    let mut out = String::from("| ");
    out.push_str(&cells.join(" | "));
    out.push_str(" |");
    out
}

fn escape_md_cell(text: &str) -> String {
    text.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

fn detect_newline(source: &str) -> &'static str {
    if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn yaml_scalar(val: &str) -> String {
    let needs_quote = val.is_empty()
        || val.starts_with([
            ' ', '\t', '-', '?', ':', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"',
            '%', '@', '`',
        ])
        || val.ends_with([' ', '\t'])
        || val.contains(": ")
        || val.contains(" #")
        || val.contains('\n');
    if needs_quote {
        let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        val.to_owned()
    }
}
