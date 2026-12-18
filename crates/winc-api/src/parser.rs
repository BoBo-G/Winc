//! Markdown 接口文档无损解析器。
//!
//! 基于 `pulldown-cmark` 的偏移量迭代器提取 Frontmatter、接口标题、概述、请求参数表、
//! 请求示例、响应参数表与响应示例，同时为每个区块记录精确的源码 [`ByteSpan`]。

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::detect::{
    detect_api_document, extract_frontmatter_slice, is_http_comment, is_http_fence_lang,
    parse_request_line, parse_status_line, parse_var_line,
};
use crate::json::JsonValue;
use crate::model::{
    ApiDocument, ByteSpan, CaptureRule, CaptureSource, Endpoint, Frontmatter, HttpRequestBlock,
    HttpResponseBlock, ParamColumn, ParamLocation, ParamRow, ParamTable, ParamTableKind,
    RequiredFlag, VarDef,
};
use crate::yaml_bridge::parse_yaml;

/// 解析整份 Markdown 文本为 [`ApiDocument`]。
///
/// 即使文档不是标准 5 段式（例如仅有散落的 `http` 代码块或手写表格），也会尽最大可能提取可调试结构。
#[must_use]
pub fn parse_document(markdown: &str) -> ApiDocument {
    let detection = detect_api_document(markdown);
    let frontmatter = parse_frontmatter(markdown);
    let blocks = collect_blocks(markdown);

    let title = blocks.iter().find_map(|b| match b {
        DocBlock::Heading { level: 1, text, .. } => Some(text.clone()),
        _ => None,
    });

    let mut doc_vars = collect_doc_vars(markdown, &blocks);
    let endpoints = extract_endpoints(markdown, &blocks, &title);

    // 汇总代码块内的行内变量（若调用方需要全文视角）
    for ep in &endpoints {
        if let Some(req) = &ep.request {
            for v in &req.inline_vars {
                upsert_var(&mut doc_vars, v.clone());
            }
        }
    }

    ApiDocument {
        detection,
        frontmatter,
        title,
        doc_vars,
        endpoints,
    }
}

/// 单独解析一段 `http` / `rest` 围栏代码块内容为 [`HttpRequestBlock`]。
///
/// 适合预览区代码块右上角 `▶ Run` 按钮直接调用，不依赖完整 5 段式结构。
#[must_use]
pub fn parse_http_request_block(
    inner: &str,
    fence_span: ByteSpan,
    inner_span: ByteSpan,
    start_line: usize,
) -> Option<HttpRequestBlock> {
    let mut inline_vars = Vec::new();
    let mut captures = Vec::new();
    let mut leading_comments = Vec::new();

    let lines: Vec<&str> = inner.lines().collect();
    let mut idx = 0usize;

    // 1. 跳过请求行前的空行、注释、@capture 与 @var
    let mut req_line = None;
    while idx < lines.len() {
        let trimmed = lines[idx].trim();
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }
        if let Some((name, val)) = parse_var_line(trimmed) {
            upsert_var(
                &mut inline_vars,
                VarDef {
                    name: name.to_owned(),
                    value: val.to_owned(),
                    span: None,
                },
            );
            idx += 1;
            continue;
        }
        if let Some(cap) = parse_capture_line(trimmed) {
            captures.push(cap);
            idx += 1;
            continue;
        }
        if is_http_comment(trimmed) {
            leading_comments.push(lines[idx].to_owned());
            idx += 1;
            continue;
        }
        if parse_status_line(trimmed).is_some() {
            return None;
        }
        if let Some(parsed) = parse_request_line(trimmed) {
            req_line = Some(parsed);
            idx += 1;
        }
        break;
    }

    let (method, mut url, http_version) = req_line?;

    // 2. 请求头与查询参数续行，直到首个空行
    let mut headers = Vec::new();
    while idx < lines.len() {
        let raw = lines[idx];
        let trimmed = raw.trim();
        idx += 1;
        if trimmed.is_empty() {
            break;
        }
        if let Some(cap) = parse_capture_line(trimmed) {
            captures.push(cap);
            continue;
        }
        if is_http_comment(trimmed) {
            continue;
        }
        if raw.starts_with(char::is_whitespace) && trimmed.starts_with(['?', '&']) {
            url.push_str(trimmed);
        } else if let Some((name, val)) = trimmed.split_once(':') {
            headers.push((name.trim().to_owned(), val.trim().to_owned()));
        }
    }

    // 3. 正文（同时允许正文末尾附带 `# @capture` 注释行）
    let mut body_lines: Vec<&str> = lines[idx..].to_vec();
    while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
        body_lines.pop();
    }
    while let Some(last) = body_lines.last() {
        if let Some(cap) = parse_capture_line(last.trim()) {
            captures.push(cap);
            body_lines.pop();
            while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
                body_lines.pop();
            }
        } else {
            break;
        }
    }

    Some(HttpRequestBlock {
        fence_span,
        inner_span,
        start_line,
        method,
        url,
        http_version,
        headers,
        body: body_lines.join("\n"),
        inline_vars,
        captures,
        leading_comments,
    })
}

/// 单独解析一段 `http` 响应示例或 `json` 响应示例代码块。
#[must_use]
pub fn parse_http_response_block(
    inner: &str,
    language: &str,
    fence_span: ByteSpan,
    inner_span: ByteSpan,
) -> Option<HttpResponseBlock> {
    let trimmed_all = inner.trim();
    if trimmed_all.is_empty() {
        return None;
    }

    if is_http_fence_lang(language) {
        let lines: Vec<&str> = inner.lines().collect();
        let mut idx = 0usize;
        while idx < lines.len() && lines[idx].trim().is_empty() {
            idx += 1;
        }
        let first = lines.get(idx)?.trim();
        let (status_line, status) = parse_status_line(first)?;
        idx += 1;
        let mut headers = Vec::new();
        while idx < lines.len() {
            let trimmed = lines[idx].trim();
            idx += 1;
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, val)) = trimmed.split_once(':') {
                headers.push((name.trim().to_owned(), val.trim().to_owned()));
            }
        }
        let mut body_lines: Vec<&str> = lines[idx..].to_vec();
        while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
            body_lines.pop();
        }
        return Some(HttpResponseBlock {
            fence_span,
            inner_span,
            language: language.to_owned(),
            status_line,
            status,
            headers,
            body: body_lines.join("\n"),
        });
    }

    // `### 响应示例` 下的纯 JSON/XML/文本代码块
    Some(HttpResponseBlock {
        fence_span,
        inner_span,
        language: language.to_owned(),
        status_line: String::new(),
        status: 200,
        headers: Vec::new(),
        body: trimmed_all.to_owned(),
    })
}

/// 解析捕获注释行：`# @capture token = $.data.token` 或 `// @capture trace = header:X-Trace-Id`。
#[must_use]
pub fn parse_capture_line(trimmed: &str) -> Option<CaptureRule> {
    let rest = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("//"))?
        .trim();
    let rest = rest.strip_prefix("@capture")?.trim();
    let (var_name, expr) = rest.split_once('=')?;
    let var_name = var_name.trim();
    let expr = expr.trim();
    if var_name.is_empty() || expr.is_empty() || var_name.contains(char::is_whitespace) {
        return None;
    }
    let source = if expr.eq_ignore_ascii_case("status") {
        CaptureSource::Status
    } else if expr.eq_ignore_ascii_case("body") {
        CaptureSource::Body
    } else if let Some(header_name) = expr
        .strip_prefix("header:")
        .or_else(|| expr.strip_prefix("HEADER:"))
    {
        CaptureSource::Header(header_name.trim().to_owned())
    } else if expr.starts_with('$') {
        CaptureSource::JsonPath(expr.to_owned())
    } else {
        CaptureSource::JsonPath(format!("$.{expr}"))
    };
    Some(CaptureRule {
        var_name: var_name.to_owned(),
        source,
    })
}

/// 解析顶部 YAML Frontmatter。
#[must_use]
pub fn parse_frontmatter(markdown: &str) -> Frontmatter {
    let mut fm = Frontmatter::default();
    let Some((body, span)) = extract_frontmatter_slice(markdown) else {
        return fm;
    };
    fm.span = Some(span);

    if let Ok(JsonValue::Object(entries)) = parse_yaml(body) {
        for (key, value) in entries {
            apply_frontmatter_entry(&mut fm, &key, &value);
        }
        return fm;
    }

    // YAML 含不规则语法时退化为逐行 `key: value` 解析
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            let clean = val.trim().trim_matches(['"', '\'']).to_owned();
            apply_frontmatter_entry(&mut fm, key.trim(), &JsonValue::String(clean));
        }
    }
    fm
}

fn apply_frontmatter_entry(fm: &mut Frontmatter, key: &str, value: &JsonValue) {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "type" => fm.doc_type = Some(value.to_scalar_string()),
        "title" => fm.title = Some(value.to_scalar_string()),
        "base_url" | "baseurl" => {
            let v = value.to_scalar_string();
            fm.base_url = Some(v.clone());
            upsert_pair(&mut fm.vars, "base_url", v);
        }
        "env" | "env_file" | "envfile" => fm.env_file = Some(value.to_scalar_string()),
        "auth" => fm.auth = Some(value.to_scalar_string()),
        "vars" | "variables" => {
            if let Some(entries) = value.as_object() {
                for (vk, vv) in entries {
                    upsert_pair(&mut fm.vars, vk, vv.to_scalar_string());
                }
            }
        }
        _ => {
            let v = value.to_scalar_string();
            fm.extra.push((key.to_owned(), v.clone()));
            if !matches!(value, JsonValue::Array(_) | JsonValue::Object(_)) {
                upsert_pair(&mut fm.vars, key, v);
            }
        }
    }
}

#[derive(Debug)]
enum DocBlock {
    Heading {
        level: u8,
        text: String,
        span: ByteSpan,
    },
    Paragraph {
        text: String,
        span: ByteSpan,
    },
    Table {
        raw_headers: Vec<String>,
        rows: Vec<Vec<String>>,
        span: ByteSpan,
    },
    CodeBlock {
        lang: String,
        fence_span: ByteSpan,
        inner_span: ByteSpan,
        start_line: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubSectionKind {
    None,
    RequestParams,
    RequestExample,
    ResponseParams,
    ResponseExample,
}

fn classify_subsection(title: &str) -> SubSectionKind {
    let normalized = title
        .trim()
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '、' || c == ' ')
        .trim()
        .to_ascii_lowercase();

    match normalized.as_str() {
        "请求参数" | "入参" | "入参说明" | "参数说明" | "请求头" | "请求 header"
        | "request parameters" | "request params" | "parameters" | "params" => {
            SubSectionKind::RequestParams
        }
        "请求示例" | "请求报文" | "请求" | "调用示例" | "request example" | "request" => {
            SubSectionKind::RequestExample
        }
        "响应参数"
        | "返回参数"
        | "出参"
        | "出参说明"
        | "响应字段"
        | "返回字段"
        | "response parameters"
        | "response params"
        | "response fields" => SubSectionKind::ResponseParams,
        "响应示例" | "返回示例" | "响应报文" | "返回报文" | "响应" | "response example"
        | "response" => SubSectionKind::ResponseExample,
        _ => {
            if normalized.contains("请求参数") || normalized.contains("request param") {
                SubSectionKind::RequestParams
            } else if normalized.contains("请求示例") || normalized.contains("request example")
            {
                SubSectionKind::RequestExample
            } else if normalized.contains("响应参数")
                || normalized.contains("返回参数")
                || normalized.contains("response param")
            {
                SubSectionKind::ResponseParams
            } else if normalized.contains("响应示例")
                || normalized.contains("返回示例")
                || normalized.contains("response example")
            {
                SubSectionKind::ResponseExample
            } else {
                SubSectionKind::None
            }
        }
    }
}

fn collect_blocks(markdown: &str) -> Vec<DocBlock> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut blocks = Vec::new();

    let mut in_heading: Option<(u8, usize, String)> = None;
    let mut in_paragraph: Option<(usize, String)> = None;
    let mut in_table: Option<TableBuilder> = None;
    let mut in_code: Option<(String, usize)> = None;
    let mut in_metadata = false;
    let mut list_depth = 0usize;

    for (event, range) in Parser::new_ext(markdown, opts).into_offset_iter() {
        match event {
            Event::Start(Tag::MetadataBlock(_)) => {
                in_metadata = true;
            }
            Event::End(TagEnd::MetadataBlock(_)) => {
                in_metadata = false;
            }
            _ if in_metadata => {}
            Event::Start(Tag::List(_)) => {
                list_depth += 1;
            }
            Event::End(TagEnd::List(_)) => {
                list_depth = list_depth.saturating_sub(1);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some((heading_level_num(level), range.start, String::new()));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, start, text)) = in_heading.take() {
                    blocks.push(DocBlock::Heading {
                        level,
                        text: text.trim().to_owned(),
                        span: start..range.end,
                    });
                }
            }
            Event::Start(Tag::Paragraph) if list_depth == 0 => {
                in_paragraph = Some((range.start, String::new()));
            }
            Event::End(TagEnd::Paragraph) if list_depth == 0 => {
                if let Some((start, text)) = in_paragraph.take() {
                    blocks.push(DocBlock::Paragraph {
                        text: text.trim().to_owned(),
                        span: start..range.end,
                    });
                }
            }
            Event::Start(Tag::Table(_)) => {
                in_table = Some(TableBuilder::new(range.start));
            }
            Event::Start(Tag::TableHead) => {
                if let Some(tb) = &mut in_table {
                    tb.in_head = true;
                    tb.current_row.clear();
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(tb) = &mut in_table {
                    tb.headers = std::mem::take(&mut tb.current_row);
                    tb.in_head = false;
                }
            }
            Event::Start(Tag::TableRow) => {
                if let Some(tb) = &mut in_table {
                    tb.current_row.clear();
                }
            }
            Event::End(TagEnd::TableRow) => {
                if let Some(tb) = &mut in_table {
                    let row = std::mem::take(&mut tb.current_row);
                    tb.rows.push(row);
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some(tb) = &mut in_table {
                    tb.current_cell.clear();
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(tb) = &mut in_table {
                    let cell = std::mem::take(&mut tb.current_cell).trim().to_owned();
                    tb.current_row.push(cell);
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(tb) = in_table.take() {
                    let span = expand_table_span(markdown, tb.start..range.end);
                    blocks.push(DocBlock::Table {
                        raw_headers: tb.headers,
                        rows: tb.rows,
                        span,
                    });
                }
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let lang = info
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                in_code = Some((lang, range.start));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, start)) = in_code.take() {
                    let fence_span = start..range.end;
                    let inner_span = compute_fence_inner_span(markdown, &fence_span);
                    let start_line = line_number_at(markdown, start);
                    blocks.push(DocBlock::CodeBlock {
                        lang,
                        fence_span,
                        inner_span,
                        start_line,
                    });
                }
            }
            Event::Text(text) => {
                if let Some((_, _, buf)) = &mut in_heading {
                    buf.push_str(&text);
                } else if let Some(tb) = &mut in_table {
                    tb.current_cell.push_str(&text);
                } else if let Some((_, buf)) = &mut in_paragraph {
                    buf.push_str(&text);
                }
            }
            Event::Code(code) => {
                if let Some((_, _, buf)) = &mut in_heading {
                    buf.push_str(&code);
                } else if let Some(tb) = &mut in_table {
                    tb.current_cell.push_str(&code);
                } else if let Some((_, buf)) = &mut in_paragraph {
                    buf.push('`');
                    buf.push_str(&code);
                    buf.push('`');
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(tb) = &mut in_table {
                    tb.current_cell.push(' ');
                } else if let Some((_, buf)) = &mut in_paragraph {
                    buf.push('\n');
                }
            }
            _ => {}
        }
    }

    blocks
}

struct TableBuilder {
    start: usize,
    in_head: bool,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
}

impl TableBuilder {
    fn new(start: usize) -> Self {
        Self {
            start,
            in_head: false,
            headers: Vec::new(),
            rows: Vec::new(),
            current_row: Vec::new(),
            current_cell: String::new(),
        }
    }
}

fn expand_table_span(markdown: &str, span: ByteSpan) -> ByteSpan {
    let mut end = span.end.min(markdown.len());
    while end > span.start && matches!(markdown.as_bytes()[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    span.start..end
}

fn compute_fence_inner_span(markdown: &str, fence_span: &ByteSpan) -> ByteSpan {
    let slice = &markdown[fence_span.start..fence_span.end];
    let inner_start = slice
        .find('\n')
        .map_or(fence_span.end, |nl| fence_span.start + nl + 1);
    if inner_start >= fence_span.end {
        return fence_span.end..fence_span.end;
    }
    let after_open = &markdown[inner_start..fence_span.end];
    let trimmed_end = after_open.trim_end_matches(['\r', '\n']);
    let last_line_rel = trimmed_end.rfind('\n').map_or(0, |i| i + 1);
    let last_line = trimmed_end[last_line_rel..].trim();
    let is_closing_fence = last_line.len() >= 3
        && (last_line.bytes().all(|b| b == b'`') || last_line.bytes().all(|b| b == b'~'));
    let inner_end = if is_closing_fence {
        inner_start + last_line_rel
    } else {
        fence_span.end
    };
    inner_start..inner_end.max(inner_start)
}

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn line_number_at(src: &str, byte_offset: usize) -> usize {
    src[..byte_offset.min(src.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
}

fn collect_doc_vars(markdown: &str, blocks: &[DocBlock]) -> Vec<VarDef> {
    let mut vars = Vec::new();
    for block in blocks {
        if let DocBlock::Paragraph { text, span } = block {
            for line in text.lines() {
                if let Some((name, val)) = parse_var_line(line.trim()) {
                    upsert_var(
                        &mut vars,
                        VarDef {
                            name: name.to_owned(),
                            value: val.to_owned(),
                            span: Some(span.clone()),
                        },
                    );
                }
            }
        }
    }
    // 也扫描文档非围栏区域独立行（例如未被段合并的 `@var = value`）
    let mut offset = 0usize;
    for line in markdown.split_inclusive('\n') {
        let end = offset + line.len();
        let inside_code = blocks.iter().any(|b| match b {
            DocBlock::CodeBlock { fence_span, .. } => {
                offset >= fence_span.start && offset < fence_span.end
            }
            _ => false,
        });
        if !inside_code && let Some((name, val)) = parse_var_line(line.trim()) {
            upsert_var(
                &mut vars,
                VarDef {
                    name: name.to_owned(),
                    value: val.to_owned(),
                    span: Some(offset..end),
                },
            );
        }
        offset = end;
    }
    vars
}

fn extract_endpoints(
    markdown: &str,
    blocks: &[DocBlock],
    doc_title: &Option<String>,
) -> Vec<Endpoint> {
    // 找出所有非小节标题（且 level >= 2）作为候选接口区间
    let mut candidates: Vec<(usize, u8, String, ByteSpan)> = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        if let DocBlock::Heading { level, text, span } = block
            && *level >= 2
            && classify_subsection(text) == SubSectionKind::None
        {
            candidates.push((idx, *level, text.clone(), span.clone()));
        }
    }

    let mut endpoints = Vec::new();

    for &(start_idx, level, ref name, ref heading_span) in &candidates {
        // 找到同级或更高级标题作为整个区块的终点
        let end_idx = blocks[start_idx + 1..]
            .iter()
            .position(|b| matches!(b, DocBlock::Heading { level: l, .. } if *l <= level))
            .map_or(blocks.len(), |rel| start_idx + 1 + rel);

        // 仅收集属于当前标题的“直接子块”（遇到下一个非小节子标题即停止）
        let direct_end_idx = blocks[start_idx + 1..end_idx]
            .iter()
            .position(|b| match b {
                DocBlock::Heading { text, .. } => classify_subsection(text) == SubSectionKind::None,
                _ => false,
            })
            .map_or(end_idx, |rel| start_idx + 1 + rel);

        let section_end = compute_section_end(markdown, blocks, end_idx);
        let section_span = heading_span.start..section_end;

        let extracted = parse_endpoint_slice(
            markdown,
            name,
            level,
            heading_span.clone(),
            section_span,
            &blocks[start_idx + 1..direct_end_idx],
        );
        endpoints.extend(extracted);
    }

    // 如果没有 H2+ 候选接口，尝试将整篇文档（或 H1）作为单接口/多块文档解析
    if endpoints.is_empty() {
        let heading = blocks.iter().find_map(|b| match b {
            DocBlock::Heading {
                level: 1,
                text,
                span,
            } => Some((text.clone(), span.clone())),
            _ => None,
        });
        let (name, heading_span) = heading.unwrap_or_else(|| {
            (
                doc_title.clone().unwrap_or_else(|| "默认接口".to_owned()),
                0..0,
            )
        });
        let extracted =
            parse_endpoint_slice(markdown, &name, 1, heading_span, 0..markdown.len(), blocks);
        endpoints.extend(extracted);
    }

    assign_unique_ids(&mut endpoints);
    endpoints
}

fn compute_section_end(markdown: &str, blocks: &[DocBlock], next_idx: usize) -> usize {
    if let Some(next_block) = blocks.get(next_idx) {
        let start = block_start(next_block);
        let mut end = start;
        while end > 0 && matches!(markdown.as_bytes()[end - 1], b'\n' | b'\r') {
            end -= 1;
        }
        end
    } else {
        markdown.trim_end_matches(['\r', '\n']).len()
    }
}

fn block_start(block: &DocBlock) -> usize {
    match block {
        DocBlock::Heading { span, .. }
        | DocBlock::Paragraph { span, .. }
        | DocBlock::Table { span, .. } => span.start,
        DocBlock::CodeBlock { fence_span, .. } => fence_span.start,
    }
}

fn parse_endpoint_slice(
    markdown: &str,
    name: &str,
    heading_level: u8,
    heading_span: ByteSpan,
    section_span: ByteSpan,
    slice: &[DocBlock],
) -> Vec<Endpoint> {
    let mut current_sub = SubSectionKind::None;
    let mut current_sub_heading_span: Option<ByteSpan> = None;

    let mut description_parts: Vec<String> = Vec::new();
    let mut description_span: Option<ByteSpan> = None;
    let mut request_params: Option<ParamTable> = None;
    let mut requests: Vec<HttpRequestBlock> = Vec::new();
    let mut response_params: Option<ParamTable> = None;
    let mut response_example: Option<HttpResponseBlock> = None;
    let mut saw_api_subsection = false;

    for block in slice {
        match block {
            DocBlock::Heading { text, span, .. } => {
                let kind = classify_subsection(text);
                if kind != SubSectionKind::None {
                    saw_api_subsection = true;
                    current_sub = kind;
                    current_sub_heading_span = Some(span.clone());
                }
            }
            DocBlock::Paragraph { text, span } => {
                if current_sub == SubSectionKind::None && requests.is_empty() {
                    // 跳过纯 `@var = val` 行，避免混入接口概述
                    let filtered: Vec<&str> = text
                        .lines()
                        .filter(|l| parse_var_line(l.trim()).is_none())
                        .collect();
                    let cleaned = filtered.join("\n").trim().to_owned();
                    if !cleaned.is_empty() {
                        description_parts.push(cleaned);
                        description_span = Some(match description_span {
                            Some(prev) => prev.start..span.end,
                            None => span.clone(),
                        });
                    }
                }
            }
            DocBlock::Table {
                raw_headers,
                rows,
                span,
            } => {
                let target_kind = match current_sub {
                    SubSectionKind::RequestParams => Some(ParamTableKind::Request),
                    SubSectionKind::ResponseParams => Some(ParamTableKind::Response),
                    SubSectionKind::None => infer_table_kind(raw_headers, requests.is_empty()),
                    _ => None,
                };
                if let Some(kind) = target_kind {
                    let table = build_param_table(
                        kind,
                        current_sub_heading_span.clone(),
                        span.clone(),
                        raw_headers,
                        rows,
                    );
                    match kind {
                        ParamTableKind::Request => {
                            if request_params.is_none() {
                                request_params = Some(table);
                            }
                        }
                        ParamTableKind::Response => {
                            if response_params.is_none() {
                                response_params = Some(table);
                            }
                        }
                    }
                }
            }
            DocBlock::CodeBlock {
                lang,
                fence_span,
                inner_span,
                start_line,
            } => {
                let inner = &markdown[inner_span.start..inner_span.end];
                if is_http_fence_lang(lang) {
                    if let Some(req) = parse_http_request_block(
                        inner,
                        fence_span.clone(),
                        inner_span.clone(),
                        *start_line,
                    ) {
                        requests.push(req);
                    } else if let Some(resp) = parse_http_response_block(
                        inner,
                        lang,
                        fence_span.clone(),
                        inner_span.clone(),
                    ) && response_example.is_none()
                    {
                        response_example = Some(resp);
                    }
                } else if current_sub == SubSectionKind::ResponseExample
                    && response_example.is_none()
                    && (lang.is_empty() || lang == "json" || lang == "xml" || lang == "text")
                {
                    response_example = parse_http_response_block(
                        inner,
                        lang,
                        fence_span.clone(),
                        inner_span.clone(),
                    );
                }
            }
        }
    }

    if requests.is_empty() && !saw_api_subsection {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut iter = requests.into_iter();
    let first_req = iter.next();

    if let (Some(table), Some(req)) = (&mut request_params, &first_req) {
        infer_missing_param_locations(table, req);
    }

    out.push(Endpoint {
        id: String::new(),
        name: name.to_owned(),
        heading_level,
        heading_span: heading_span.clone(),
        section_span: section_span.clone(),
        description: description_parts.join("\n\n"),
        description_span,
        request_params,
        request: first_req,
        response_params,
        response_example,
    });

    // 若同一标题下存在多个散落的 `http` 请求块，为额外请求块补齐独立可调试条目
    for (extra_i, extra_req) in iter.enumerate() {
        let span = extra_req.fence_span.clone();
        out.push(Endpoint {
            id: String::new(),
            name: format!("{name} #{}", extra_i + 2),
            heading_level,
            heading_span: span.clone(),
            section_span: span,
            description: String::new(),
            description_span: None,
            request_params: None,
            request: Some(extra_req),
            response_params: None,
            response_example: None,
        });
    }

    out
}

fn infer_table_kind(raw_headers: &[String], before_request: bool) -> Option<ParamTableKind> {
    let cols: Vec<ParamColumn> = raw_headers
        .iter()
        .map(|h| ParamColumn::from_header(h))
        .collect();
    if !cols.contains(&ParamColumn::Name) {
        return None;
    }
    if cols.contains(&ParamColumn::Location) {
        return Some(ParamTableKind::Request);
    }
    if raw_headers.iter().any(|h| h.trim() == "必含") {
        return Some(ParamTableKind::Response);
    }
    if before_request {
        Some(ParamTableKind::Request)
    } else {
        Some(ParamTableKind::Response)
    }
}

fn build_param_table(
    kind: ParamTableKind,
    heading_span: Option<ByteSpan>,
    table_span: ByteSpan,
    raw_headers: &[String],
    raw_rows: &[Vec<String>],
) -> ParamTable {
    let columns: Vec<ParamColumn> = raw_headers
        .iter()
        .map(|h| ParamColumn::from_header(h))
        .collect();
    let mut rows = Vec::with_capacity(raw_rows.len());

    for cells in raw_rows {
        let mut name = String::new();
        let mut location = ParamLocation::Unknown;
        let mut param_type = String::new();
        let mut required = RequiredFlag::No;
        let mut example = String::new();
        let mut description = String::new();
        let mut extra_cells = Vec::new();

        for (i, col) in columns.iter().enumerate() {
            let raw_val = cells.get(i).map_or("", String::as_str).trim();
            match col {
                ParamColumn::Name => {
                    name = raw_val.trim_matches('`').to_owned();
                }
                ParamColumn::Location => {
                    location = ParamLocation::parse(raw_val);
                }
                ParamColumn::Type => {
                    param_type = raw_val.trim_matches('`').to_owned();
                }
                ParamColumn::Required => {
                    required = RequiredFlag::parse(raw_val);
                }
                ParamColumn::Example => {
                    example = raw_val.trim_matches('`').to_owned();
                }
                ParamColumn::Description => {
                    description = raw_val.to_owned();
                }
                ParamColumn::Custom(header) => {
                    extra_cells.push((header.clone(), raw_val.to_owned()));
                }
            }
        }

        if name.is_empty() {
            continue;
        }
        let mut enabled = true;
        if let Some(stripped) = name.strip_prefix('~') {
            name = stripped.trim().to_owned();
            enabled = false;
        }

        rows.push(ParamRow {
            name,
            location,
            param_type,
            required,
            example,
            description,
            enabled,
            extra_cells,
        });
    }

    ParamTable {
        kind,
        heading_span,
        table_span,
        columns,
        raw_headers: raw_headers.to_vec(),
        rows,
    }
}

fn infer_missing_param_locations(table: &mut ParamTable, req: &HttpRequestBlock) {
    let (base_path, query_part) = split_url_query(&req.url);
    let query_keys: Vec<&str> = query_part
        .map(|q| {
            q.split('&')
                .filter_map(|pair| pair.split('=').next())
                .filter(|k| !k.is_empty())
                .collect()
        })
        .unwrap_or_default();

    for row in &mut table.rows {
        if row.location != ParamLocation::Unknown {
            continue;
        }
        let path_brace = format!("{{{}}}", row.name);
        let path_colon = format!(":{}", row.name);
        if base_path.contains(&path_brace) || base_path.split('/').any(|seg| seg == path_colon) {
            row.location = ParamLocation::Path;
        } else if query_keys.iter().any(|&k| k == row.name) {
            row.location = ParamLocation::Query;
        } else if req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(&row.name))
        {
            row.location = ParamLocation::Header;
        } else {
            row.location = ParamLocation::Body;
        }
    }
}

/// 拆分 URL 为 `(路径部分, 可选查询串)`（不含 `?`）。
#[must_use]
pub fn split_url_query(url: &str) -> (&str, Option<&str>) {
    match url.split_once('?') {
        Some((base, q)) => (base, Some(q)),
        None => (url, None),
    }
}

/// 将 URL 规范化为稳定的路径键（去掉 `{{base_url}}`、`http(s)://host` 和查询参数），供接口 ID 与增量合并匹配。
#[must_use]
pub fn normalize_endpoint_path(url: &str) -> String {
    let (no_query, _) = split_url_query(url.trim());
    let without_var = if let Some(rest) = no_query.strip_prefix("{{") {
        rest.split_once("}}").map_or(no_query, |(_, tail)| tail)
    } else if let Some(rest) = no_query
        .strip_prefix("https://")
        .or_else(|| no_query.strip_prefix("http://"))
    {
        rest.find('/').map_or("/", |idx| &rest[idx..])
    } else {
        no_query
    };
    let trimmed = without_var.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn assign_unique_ids(endpoints: &mut [Endpoint]) {
    let mut seen: Vec<String> = Vec::with_capacity(endpoints.len());
    for ep in endpoints {
        let base_id = if let Some(req) = &ep.request {
            format!("{} {}", req.method, normalize_endpoint_path(&req.url))
        } else {
            ep.name.clone()
        };
        let mut id = base_id.clone();
        let mut suffix = 2usize;
        while seen.contains(&id) {
            id = format!("{base_id} #{suffix}");
            suffix += 1;
        }
        seen.push(id.clone());
        ep.id = id;
    }
}

fn upsert_var(list: &mut Vec<VarDef>, def: VarDef) {
    list.retain(|item| item.name != def.name);
    list.push(def);
}

fn upsert_pair(list: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some((_, slot)) = list.iter_mut().find(|(k, _)| k == key) {
        *slot = value;
    } else {
        list.push((key.to_owned(), value));
    }
}
