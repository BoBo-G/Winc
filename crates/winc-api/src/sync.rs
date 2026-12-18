//! 请求参数表 ↔ 请求示例双向联动、实测响应 → 响应参数表/示例同步，以及期望与实测响应对比。

use crate::json::{JsonValue, PathSegment, parse_path_segments, parse_typed_example};
use crate::model::{
    Endpoint, HttpRequestBlock, HttpResponseBlock, LiveResponse, ParamLocation, ParamRow,
    ParamTable, ParamTableKind, RequiredFlag,
};
use crate::parser::split_url_query;

/// HTTP 请求体格式类型（用于支持 JSON 以外的表单、文件上传、XML、纯文本与无请求体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFormat {
    /// 无请求体（如 `GET` / `HEAD`）。
    None,
    /// `application/json`。
    Json,
    /// `application/x-www-form-urlencoded`。
    FormUrlEncoded,
    /// `multipart/form-data`（支持 `key=value` 与 `file=@/path` 文件上传）。
    Multipart,
    /// `application/xml`。
    Xml,
    /// `text/plain`。
    Text,
}

impl BodyFormat {
    /// 全部可选请求体格式（供界面切换条顺序展示）。
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Json,
        Self::FormUrlEncoded,
        Self::Multipart,
        Self::Xml,
        Self::Text,
    ];

    /// 短标签文案。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::Json => "JSON",
            Self::FormUrlEncoded => "Form",
            Self::Multipart => "Multipart",
            Self::Xml => "XML",
            Self::Text => "Text",
        }
    }

    /// 对应的标准 `Content-Type` 值；[`Self::None`] 返回 `None`。
    #[must_use]
    pub const fn content_type(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Json => Some("application/json"),
            Self::FormUrlEncoded => Some("application/x-www-form-urlencoded"),
            Self::Multipart => Some("multipart/form-data"),
            Self::Xml => Some("application/xml"),
            Self::Text => Some("text/plain"),
        }
    }
}

/// 根据请求头中的 `Content-Type` 与正文内容推断当前请求体格式。
#[must_use]
pub fn detect_body_format(req: &HttpRequestBlock) -> BodyFormat {
    if let Some((_, ct)) = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("json") {
            return BodyFormat::Json;
        }
        if lower.contains("x-www-form-urlencoded") {
            return BodyFormat::FormUrlEncoded;
        }
        if lower.contains("multipart/form-data") {
            return BodyFormat::Multipart;
        }
        if lower.contains("xml") {
            return BodyFormat::Xml;
        }
        if lower.contains("text/") {
            return BodyFormat::Text;
        }
    }
    let trimmed = req.body.trim();
    if trimmed.is_empty() {
        BodyFormat::None
    } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
        BodyFormat::Json
    } else if trimmed.starts_with('<') {
        BodyFormat::Xml
    } else {
        BodyFormat::Text
    }
}

/// 切换请求块的请求体格式：同步更新 `Content-Type` 并在 `JSON` / `Form` / `Multipart` 间平滑转换已有字段。
pub fn set_body_format(req: &mut HttpRequestBlock, target: BodyFormat) {
    let current = detect_body_format(req);
    if current == target {
        return;
    }

    let pairs = extract_flat_body_pairs(req, current);
    let was_empty_template = is_empty_template_body(&req.body, current);
    match target {
        BodyFormat::None => {
            req.body.clear();
            req.headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        }
        BodyFormat::Json => {
            if !pairs.is_empty() && !matches!(current, BodyFormat::Json) {
                let mut obj = JsonValue::Object(Vec::new());
                for (k, v) in pairs {
                    obj.set_by_path(&k, parse_typed_example(&v, "", None));
                }
                req.body = obj.to_pretty_string();
            } else if was_empty_template
                || matches!(
                    current,
                    BodyFormat::FormUrlEncoded | BodyFormat::Multipart | BodyFormat::Xml
                )
            {
                req.body = "{\n  \n}".to_owned();
            }
            set_content_type_header(req, "application/json");
        }
        BodyFormat::FormUrlEncoded => {
            req.body = format_form_pairs(&pairs);
            set_content_type_header(req, "application/x-www-form-urlencoded");
        }
        BodyFormat::Multipart => {
            req.body = format_multipart_pairs(&pairs);
            set_content_type_header(req, "multipart/form-data");
        }
        BodyFormat::Xml => {
            if (was_empty_template
                || matches!(
                    current,
                    BodyFormat::Json | BodyFormat::FormUrlEncoded | BodyFormat::Multipart
                ))
                && !req.body.trim_start().starts_with('<')
            {
                req.body = "<request>\n</request>".to_owned();
            }
            set_content_type_header(req, "application/xml");
        }
        BodyFormat::Text => {
            if was_empty_template {
                req.body.clear();
            }
            set_content_type_header(req, "text/plain");
        }
    }
}

fn is_empty_template_body(body: &str, format: BodyFormat) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }
    match format {
        BodyFormat::Json => {
            let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
            compact == "{}" || compact == "[]"
        }
        BodyFormat::Xml => {
            let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
            compact == "<request></request>" || compact == "<request/>"
        }
        _ => false,
    }
}

fn set_content_type_header(req: &mut HttpRequestBlock, ct: &str) {
    if let Some((_, val)) = req
        .headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        *val = ct.to_owned();
    } else {
        req.headers.push(("Content-Type".to_owned(), ct.to_owned()));
    }
}

fn extract_flat_body_pairs(req: &HttpRequestBlock, format: BodyFormat) -> Vec<(String, String)> {
    match format {
        BodyFormat::Json => JsonValue::parse_lenient(&req.body)
            .ok()
            .map(|j| {
                j.flatten_fields(false)
                    .into_iter()
                    .map(|f| (f.path, f.example))
                    .collect()
            })
            .unwrap_or_default(),
        BodyFormat::FormUrlEncoded => parse_form_pairs(&req.body),
        BodyFormat::Multipart => parse_multipart_pairs(&req.body),
        BodyFormat::None | BodyFormat::Xml | BodyFormat::Text => Vec::new(),
    }
}

/// 解析 `application/x-www-form-urlencoded` 正文中的键值对列表（自动还原 `%XX` 编码，忽略非表单残留文本）。
#[must_use]
pub fn parse_form_pairs(body: &str) -> Vec<(String, String)> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('\n')
        && (trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('<'))
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for segment in trimmed.split('&') {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        if let Some((k, v)) = seg.split_once('=') {
            let key = decode_form_component(k.trim());
            if !key.trim().is_empty() {
                out.push((key, decode_form_component(v.trim())));
            }
        } else if !seg.starts_with(['{', '}', '[', ']', '<', '>']) {
            out.push((decode_form_component(seg), String::new()));
        }
    }
    out
}

/// 解析 `multipart/form-data` 简化正文（每行 `name=value` 或 `file=@/path/to/file`）。
#[must_use]
pub fn parse_multipart_pairs(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("--") {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                out.push((key.to_owned(), v.trim().to_owned()));
            }
        }
    }
    out
}

/// 将键值对渲染为人类可读的 `application/x-www-form-urlencoded` Markdown 正文串。
///
/// 保留中文与普通空格可读，仅对会破坏表单分隔的 `%`、`&`、`=` 与换行做百分号转义；
/// 实际经 `curl` 发送前再由 [`encode_form_body`] 执行完整的 RFC 百分号编码。
#[must_use]
pub fn format_form_pairs(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| {
            format!(
                "{}={}",
                escape_form_doc_component(k.trim()),
                escape_form_doc_component(v.trim())
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// 将键值对按标准 `application/x-www-form-urlencoded` 规则百分号编码（供实际 HTTP 发送使用）。
#[must_use]
pub fn encode_form_body(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| {
            format!(
                "{}={}",
                encode_form_component(k.trim()),
                encode_form_component(v.trim())
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// 对单个表单键或值执行 RFC 3986 百分号编码（保留 `A-Za-z0-9-_.~`，其余 UTF-8 字节编码为 `%XX`）。
#[must_use]
pub fn encode_form_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn escape_form_doc_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '&' => out.push_str("%26"),
            '=' => out.push_str("%3D"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            other => out.push(other),
        }
    }
    out
}

fn decode_form_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 将键值对渲染为 `multipart/form-data` 多行正文（文件值以 `@/path` 表示）。
#[must_use]
pub fn format_multipart_pairs(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| format!("{}={}", k.trim(), v.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 响应同步或对比时发现的类型不一致记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldTypeMismatch {
    /// 字段路径（如 `data.total`）。
    pub name: String,
    /// 文档声明的类型。
    pub doc_type: String,
    /// 实测响应推断的类型。
    pub live_type: String,
}

/// 响应同步摘要报告，供界面高亮提示文档漂移。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseSyncReport {
    /// 实测中新增、已追加到响应参数表的字段路径。
    pub added_fields: Vec<String>,
    /// 示例值已刷新的已有字段路径。
    pub updated_fields: Vec<String>,
    /// 文档中已存在、但本次实测未返回的字段路径（不自动删除，仅提示）。
    pub missing_in_live: Vec<String>,
    /// 文档类型与实测类型不一致的字段列表。
    pub type_mismatches: Vec<FieldTypeMismatch>,
}

/// 实测响应同步产物：包含更新后的响应参数表、响应示例代码块以及同步报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveResponseSync {
    /// 同步后的响应参数表（若响应体非 JSON 且原本无参数表，则为 `None`）。
    pub response_params: Option<ParamTable>,
    /// 格式化后的响应示例代码块。
    pub response_example: HttpResponseBlock,
    /// 同步差异报告。
    pub report: ResponseSyncReport,
}

/// 期望响应（文档声明）与实测响应的结构化对比结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseDiff {
    /// 文档期望的状态码（若有响应示例）。
    pub expected_status: Option<u16>,
    /// 实际返回的状态码。
    pub actual_status: u16,
    /// 状态码是否一致。
    pub status_matches: bool,
    /// 文档要求必含（或响应示例中存在）但实测缺失的字段。
    pub missing_fields: Vec<String>,
    /// 实测多出、文档未记录的字段。
    pub extra_fields: Vec<String>,
    /// 类型不一致的字段。
    pub type_mismatches: Vec<FieldTypeMismatch>,
    /// 格式化后的文档期望正文（便于直接传入 Winc 内置 diff 视图）。
    pub expected_body_pretty: String,
    /// 格式化后的实测正文（便于直接传入 Winc 内置 diff 视图）。
    pub actual_body_pretty: String,
}

/// 正向联动：将「请求参数表」同步到 `http` 请求代码块。
///
/// - `query` 参数自动同步到 URL 查询串（保留表中未列出的已有查询参数）
/// - `header` 参数自动同步到请求头（大小写不敏感匹配，保留其他请求头）
/// - `body` 参数按点号/数组嵌套路径写入 JSON 正文（保留字段顺序与表中未列出的其他字段）
/// - `path` 参数保持 URL 中的 `{name}` / `:name` 占位符不变，实际值在发送请求解析阶段注入
/// - `enabled == false` 的参数会从对应位置移除，实现调试界面勾选开关联动
#[must_use]
pub fn sync_request_params_to_http(table: &ParamTable, req: &HttpRequestBlock) -> HttpRequestBlock {
    let mut updated = req.clone();

    // 1. Query 参数联动
    let (base_url, existing_query) = split_url_query(&updated.url);
    let base_url = base_url.to_owned();
    let mut query_pairs: Vec<(String, String)> =
        existing_query.map(parse_query_pairs).unwrap_or_default();
    let mut touched_query = false;

    for row in &table.rows {
        if row.location != ParamLocation::Query {
            continue;
        }
        touched_query = true;
        if !row.enabled {
            query_pairs.retain(|(k, _)| k != &row.name);
            continue;
        }
        if let Some((_, val)) = query_pairs.iter_mut().find(|(k, _)| k == &row.name) {
            *val = row.example.clone();
        } else {
            query_pairs.push((row.name.clone(), row.example.clone()));
        }
    }
    if touched_query {
        updated.url = build_url_with_query(&base_url, &query_pairs);
    }

    // 2. Header 参数联动
    for row in &table.rows {
        if row.location != ParamLocation::Header {
            continue;
        }
        if !row.enabled {
            updated
                .headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case(&row.name));
            continue;
        }
        if let Some((_, val)) = updated
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(&row.name))
        {
            *val = row.example.clone();
        } else {
            updated
                .headers
                .push((row.name.clone(), row.example.clone()));
        }
    }

    // 3. Body 参数联动（按当前请求体格式分派：JSON / Form / Multipart；XML 与纯文本不覆盖原文）
    let body_rows: Vec<&ParamRow> = table
        .rows
        .iter()
        .filter(|r| matches!(r.location, ParamLocation::Body | ParamLocation::Unknown))
        .collect();

    if !body_rows.is_empty() {
        let format = detect_body_format(&updated);
        match format {
            BodyFormat::FormUrlEncoded => {
                let mut pairs = parse_form_pairs(&updated.body);
                for row in &body_rows {
                    if !row.enabled {
                        pairs.retain(|(k, _)| k != &row.name);
                        continue;
                    }
                    if let Some((_, val)) = pairs.iter_mut().find(|(k, _)| k == &row.name) {
                        *val = row.example.clone();
                    } else {
                        pairs.push((row.name.clone(), row.example.clone()));
                    }
                }
                updated.body = format_form_pairs(&pairs);
            }
            BodyFormat::Multipart => {
                let mut pairs = parse_multipart_pairs(&updated.body);
                for row in &body_rows {
                    if !row.enabled {
                        pairs.retain(|(k, _)| k != &row.name);
                        continue;
                    }
                    if let Some((_, val)) = pairs.iter_mut().find(|(k, _)| k == &row.name) {
                        *val = row.example.clone();
                    } else {
                        pairs.push((row.name.clone(), row.example.clone()));
                    }
                }
                updated.body = format_multipart_pairs(&pairs);
            }
            BodyFormat::Xml | BodyFormat::Text => {
                // XML / 纯文本正文保持原文，不强制覆写为 JSON
            }
            BodyFormat::Json | BodyFormat::None => {
                let mut json = if updated.body.trim().is_empty() {
                    JsonValue::Object(Vec::new())
                } else {
                    JsonValue::parse_lenient(&updated.body)
                        .unwrap_or_else(|_| JsonValue::Object(Vec::new()))
                };

                let enabled_paths: Vec<&str> = body_rows
                    .iter()
                    .filter(|r| r.enabled)
                    .map(|r| r.name.as_str())
                    .collect();

                for row in &body_rows {
                    if !row.enabled {
                        remove_json_path(&mut json, &row.name);
                        continue;
                    }
                    // 若该行是纯容器声明（如 `dept` / `items` 且无示例值）且后续已有子路径，跳过覆盖以免清空子字段
                    let has_children = enabled_paths.iter().any(|&other| {
                        other != row.name
                            && (other.starts_with(&format!("{}.", row.name))
                                || other.starts_with(&format!("{}[", row.name)))
                    });
                    if has_children && row.example.trim().is_empty() {
                        continue;
                    }
                    let existing_hint = json.get_by_path(&row.name).cloned();
                    let value =
                        parse_typed_example(&row.example, &row.param_type, existing_hint.as_ref());
                    json.set_by_path(&row.name, value);
                }

                updated.body = json.to_pretty_string();

                // 若尚未设置 Content-Type 且存在 JSON 正文，自动补齐
                let has_ct = updated
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
                if !has_ct && !updated.body.is_empty() {
                    updated
                        .headers
                        .push(("Content-Type".to_owned(), "application/json".to_owned()));
                }
            }
        }
    }

    updated
}

/// 反向联动：从 `http` 请求代码块提取路径参数、查询参数、业务请求头与 JSON 正文字段，合并回请求参数表。
///
/// - 严格保留已有行的 `必填`（[`RequiredFlag`]）、`说明` 与自定义列
/// - `prune_missing` 为 `false` 时不删除已有表行（保护文档中的可选参数说明）
#[must_use]
pub fn sync_http_to_request_params(
    req: &HttpRequestBlock,
    existing: Option<&ParamTable>,
    prune_missing: bool,
) -> ParamTable {
    let mut extracted: Vec<ParamRow> = Vec::new();
    let (base_url, query_str) = split_url_query(&req.url);

    // 1. 提取路径占位符 `{id}` 与 `:id`（排除 `{{var}}`）
    for name in extract_path_params(base_url) {
        extracted.push(ParamRow::new_request(
            name,
            ParamLocation::Path,
            "string",
            RequiredFlag::Yes,
            String::new(),
            String::new(),
        ));
    }

    // 2. 提取查询参数
    if let Some(q) = query_str {
        for (k, v) in parse_query_pairs(q) {
            if k.is_empty() {
                continue;
            }
            extracted.push(ParamRow::new_request(
                k,
                ParamLocation::Query,
                infer_scalar_type(&v),
                RequiredFlag::No,
                v,
                String::new(),
            ));
        }
    }

    // 3. 提取请求头（跳过常规样板头，除非已有表中本来就记录了该头）
    for (k, v) in &req.headers {
        let already_in_table = existing.is_some_and(|t| {
            t.rows
                .iter()
                .any(|r| r.location == ParamLocation::Header && r.name.eq_ignore_ascii_case(k))
        });
        if !already_in_table && is_boilerplate_request_header(k) {
            continue;
        }
        extracted.push(ParamRow::new_request(
            k.clone(),
            ParamLocation::Header,
            "string",
            RequiredFlag::Yes,
            v.clone(),
            String::new(),
        ));
    }

    // 4. 提取请求体字段（兼容 JSON、x-www-form-urlencoded 与 multipart/form-data）
    if !req.body.trim().is_empty() {
        match detect_body_format(req) {
            BodyFormat::FormUrlEncoded => {
                for (k, v) in parse_form_pairs(&req.body) {
                    if k.is_empty() {
                        continue;
                    }
                    extracted.push(ParamRow::new_request(
                        k,
                        ParamLocation::Body,
                        infer_scalar_type(&v),
                        RequiredFlag::Yes,
                        v,
                        String::new(),
                    ));
                }
            }
            BodyFormat::Multipart => {
                for (k, v) in parse_multipart_pairs(&req.body) {
                    let ty = if v.starts_with('@') {
                        "file"
                    } else {
                        infer_scalar_type(&v)
                    };
                    extracted.push(ParamRow::new_request(
                        k,
                        ParamLocation::Body,
                        ty,
                        RequiredFlag::Yes,
                        v,
                        String::new(),
                    ));
                }
            }
            BodyFormat::Json => {
                if let Ok(json) = JsonValue::parse_lenient(&req.body) {
                    for field in json.flatten_fields(false) {
                        extracted.push(ParamRow::new_request(
                            field.path,
                            ParamLocation::Body,
                            field.param_type,
                            if field.non_null {
                                RequiredFlag::Yes
                            } else {
                                RequiredFlag::No
                            },
                            field.example,
                            String::new(),
                        ));
                    }
                }
            }
            BodyFormat::None | BodyFormat::Xml | BodyFormat::Text => {}
        }
    }

    merge_request_param_table(existing, extracted, prune_missing)
}

/// 将实测 HTTP 响应同步到「响应参数表」与「响应示例」代码块。
///
/// - 严格保留已有响应参数表中的 `说明` 与 `必含` 标记
/// - 自动追加实测中新出现的字段
/// - 不会删除文档中原本存在但实测未返回的字段，而在 [`ResponseSyncReport::missing_in_live`] 中标出
#[must_use]
pub fn sync_live_response(
    live: &LiveResponse,
    existing_params: Option<&ParamTable>,
    existing_example: Option<&HttpResponseBlock>,
) -> LiveResponseSync {
    let raw_body = live.body_text();
    let parsed_json = JsonValue::parse_lenient(&raw_body).ok();
    let pretty_body = parsed_json
        .as_ref()
        .map_or_else(|| raw_body.trim().to_owned(), JsonValue::to_pretty_string);

    let mut kept_headers = Vec::new();
    for (k, v) in &live.headers {
        if is_doc_worthy_response_header(k) {
            kept_headers.push((k.clone(), v.clone()));
        }
    }
    if kept_headers.is_empty() && parsed_json.is_some() {
        kept_headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    }

    let status_line = if live.status_line.trim().is_empty() {
        format!("HTTP/1.1 {}", live.status)
    } else {
        live.status_line.clone()
    };

    let response_example = HttpResponseBlock {
        fence_span: existing_example.map_or(0..0, |e| e.fence_span.clone()),
        inner_span: existing_example.map_or(0..0, |e| e.inner_span.clone()),
        language: "http".to_owned(),
        status_line,
        status: live.status,
        headers: kept_headers,
        body: pretty_body,
    };

    if let Some(json) = parsed_json {
        let (table, report) = merge_json_into_response_params(&json, existing_params);
        LiveResponseSync {
            response_params: Some(table),
            response_example,
            report,
        }
    } else {
        LiveResponseSync {
            response_params: existing_params.cloned(),
            response_example,
            report: ResponseSyncReport::default(),
        }
    }
}

/// 从文档中的「响应示例」代码块同步更新「响应参数表」。
#[must_use]
pub fn sync_response_example_to_params(
    resp: &HttpResponseBlock,
    existing_params: Option<&ParamTable>,
) -> Option<(ParamTable, ResponseSyncReport)> {
    let json = JsonValue::parse_lenient(&resp.body).ok()?;
    Some(merge_json_into_response_params(&json, existing_params))
}

/// 对比文档期望（响应参数表 + 响应示例）与实测响应的差异。
#[must_use]
pub fn compare_response(endpoint: &Endpoint, live: &LiveResponse) -> ResponseDiff {
    let expected_status = endpoint.response_example.as_ref().map(|r| r.status);
    let status_matches = expected_status.is_none_or(|exp| exp == live.status);

    let expected_raw = endpoint
        .response_example
        .as_ref()
        .map_or("", |r| r.body.as_str());
    let actual_raw = live.body_text();

    let expected_json = JsonValue::parse_lenient(expected_raw).ok();
    let actual_json = JsonValue::parse_lenient(&actual_raw).ok();

    let expected_body_pretty = expected_json.as_ref().map_or_else(
        || expected_raw.trim().to_owned(),
        JsonValue::to_pretty_string,
    );
    let actual_body_pretty = actual_json
        .as_ref()
        .map_or_else(|| actual_raw.trim().to_owned(), JsonValue::to_pretty_string);

    let mut missing_fields = Vec::new();
    let mut extra_fields = Vec::new();
    let mut type_mismatches = Vec::new();

    if let Some(live_json) = &actual_json {
        let live_fields = live_json.flatten_fields(true);

        if let Some(table) = &endpoint.response_params {
            for row in &table.rows {
                if let Some(live_f) = live_fields.iter().find(|f| f.path == row.name) {
                    if !row.param_type.is_empty()
                        && !types_compatible(&row.param_type, &live_f.param_type)
                    {
                        type_mismatches.push(FieldTypeMismatch {
                            name: row.name.clone(),
                            doc_type: row.param_type.clone(),
                            live_type: live_f.param_type.clone(),
                        });
                    }
                } else if row.required.is_yes() {
                    missing_fields.push(row.name.clone());
                }
            }
            for live_f in &live_fields {
                if !table.rows.iter().any(|r| r.name == live_f.path) {
                    extra_fields.push(live_f.path.clone());
                }
            }
        } else if let Some(exp_json) = &expected_json {
            let exp_fields = exp_json.flatten_fields(true);
            for exp_f in &exp_fields {
                if let Some(live_f) = live_fields.iter().find(|f| f.path == exp_f.path) {
                    if !types_compatible(&exp_f.param_type, &live_f.param_type) {
                        type_mismatches.push(FieldTypeMismatch {
                            name: exp_f.path.clone(),
                            doc_type: exp_f.param_type.clone(),
                            live_type: live_f.param_type.clone(),
                        });
                    }
                } else {
                    missing_fields.push(exp_f.path.clone());
                }
            }
            for live_f in &live_fields {
                if !exp_fields.iter().any(|f| f.path == live_f.path) {
                    extra_fields.push(live_f.path.clone());
                }
            }
        }
    }

    ResponseDiff {
        expected_status,
        actual_status: live.status,
        status_matches,
        missing_fields,
        extra_fields,
        type_mismatches,
        expected_body_pretty,
        actual_body_pretty,
    }
}

fn merge_request_param_table(
    existing: Option<&ParamTable>,
    extracted: Vec<ParamRow>,
    prune_missing: bool,
) -> ParamTable {
    let mut table = existing.cloned().unwrap_or_else(|| ParamTable {
        kind: ParamTableKind::Request,
        heading_span: None,
        table_span: 0..0,
        columns: ParamTable::standard_request_columns(),
        raw_headers: vec![
            "参数".to_owned(),
            "位置".to_owned(),
            "类型".to_owned(),
            "必填".to_owned(),
            "示例值".to_owned(),
            "说明".to_owned(),
        ],
        rows: Vec::new(),
    });

    if prune_missing {
        table
            .rows
            .retain(|old| extracted.iter().any(|new_r| same_request_param(old, new_r)));
    }

    for new_row in extracted {
        if let Some(old) = table
            .rows
            .iter_mut()
            .find(|old| same_request_param(old, &new_row))
        {
            if !new_row.example.is_empty() {
                old.example = new_row.example;
            }
            if (old.param_type.is_empty()
                || new_row.param_type == "file"
                || old.param_type == "file")
                && !new_row.param_type.is_empty()
            {
                old.param_type = new_row.param_type;
            }
            if old.location == ParamLocation::Unknown {
                old.location = new_row.location;
            }
        } else {
            table.rows.push(new_row);
        }
    }

    table
}

fn same_request_param(a: &ParamRow, b: &ParamRow) -> bool {
    let same_loc = a.location == b.location
        || a.location == ParamLocation::Unknown
        || b.location == ParamLocation::Unknown;
    if !same_loc {
        return false;
    }
    if a.location == ParamLocation::Header || b.location == ParamLocation::Header {
        a.name.eq_ignore_ascii_case(&b.name)
    } else {
        a.name == b.name
    }
}

fn merge_json_into_response_params(
    json: &JsonValue,
    existing: Option<&ParamTable>,
) -> (ParamTable, ResponseSyncReport) {
    let fields = json.flatten_fields(true);
    let mut report = ResponseSyncReport::default();

    let mut table = existing.cloned().unwrap_or_else(|| ParamTable {
        kind: ParamTableKind::Response,
        heading_span: None,
        table_span: 0..0,
        columns: ParamTable::standard_response_columns(),
        raw_headers: vec![
            "参数".to_owned(),
            "类型".to_owned(),
            "必含".to_owned(),
            "示例值".to_owned(),
            "说明".to_owned(),
        ],
        rows: Vec::new(),
    });

    // 检查已有行是否在实测中缺失
    for old in &table.rows {
        if !fields.iter().any(|f| f.path == old.name) {
            report.missing_in_live.push(old.name.clone());
        }
    }

    for field in fields {
        if let Some(old) = table.rows.iter_mut().find(|r| r.name == field.path) {
            if !old.param_type.is_empty() && !types_compatible(&old.param_type, &field.param_type) {
                report.type_mismatches.push(FieldTypeMismatch {
                    name: field.path.clone(),
                    doc_type: old.param_type.clone(),
                    live_type: field.param_type.clone(),
                });
            }
            if old.param_type.is_empty() {
                old.param_type = field.param_type;
            }
            if old.example != field.example && !field.example.is_empty() {
                old.example = field.example;
                report.updated_fields.push(field.path);
            }
        } else {
            report.added_fields.push(field.path.clone());
            table.rows.push(ParamRow::new_response(
                field.path,
                field.param_type,
                if field.non_null {
                    RequiredFlag::Yes
                } else {
                    RequiredFlag::No
                },
                field.example,
                String::new(),
            ));
        }
    }

    (table, report)
}

fn types_compatible(doc_type: &str, live_type: &str) -> bool {
    let a = normalize_type(doc_type);
    let b = normalize_type(live_type);
    if a == b || a == "any" || b == "any" || b == "null" {
        return true;
    }
    // `number` 兼容 `integer`；`array` 兼容 `string[]` / `object[]` 等具体数组类型
    if a == "number" && b == "integer" {
        return true;
    }
    if (a == "array" && b.ends_with("[]")) || (b == "array" && a.ends_with("[]")) {
        return true;
    }
    false
}

fn normalize_type(ty: &str) -> String {
    match ty.trim().to_ascii_lowercase().as_str() {
        "int" | "int32" | "int64" | "long" | "short" | "integer" => "integer".to_owned(),
        "float" | "double" | "decimal" | "number" => "number".to_owned(),
        "bool" | "boolean" => "boolean".to_owned(),
        "str" | "string" | "date" | "datetime" | "date-time" | "uuid" | "email" | "uri" => {
            "string".to_owned()
        }
        "obj" | "map" | "object" => "object".to_owned(),
        "" => "any".to_owned(),
        other => other.to_owned(),
    }
}

/// 解析查询串 `a=1&b=2`（保留原始编码与变量占位符，不破坏 `{{var}}`）。
#[must_use]
pub fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((k, v)) => pairs.push((k.to_owned(), v.to_owned())),
            None => pairs.push((part.to_owned(), String::new())),
        }
    }
    pairs
}

/// 将基础路径和查询参数对重新拼回完整 URL。
#[must_use]
pub fn build_url_with_query(base: &str, pairs: &[(String, String)]) -> String {
    if pairs.is_empty() {
        return base.to_owned();
    }
    let query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| {
            if v.is_empty() {
                k.clone()
            } else {
                format!("{k}={v}")
            }
        })
        .collect();
    format!("{base}?{}", query.join("&"))
}

/// 从 URL 路径部分提取 `{id}` 与 `:id` 路径参数名（自动跳过 `{{var}}` 双大括号变量）。
#[must_use]
pub fn extract_path_params(base_url: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = base_url.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                // 跳过 `{{var}}`
                if let Some(close) = base_url[i + 2..].find("}}") {
                    i += 2 + close + 2;
                    continue;
                }
                break;
            }
            if let Some(close) = base_url[i + 1..].find('}') {
                let name = base_url[i + 1..i + 1 + close].trim();
                if !name.is_empty()
                    && !name.contains('/')
                    && !out.iter().any(|existing| existing == name)
                {
                    out.push(name.to_owned());
                }
                i += 1 + close + 1;
                continue;
            }
        }
        i += 1;
    }

    // 处理 `:param` 形式（跳过协议端口如 `http://localhost:8080/...`）
    let path_only = if let Some(rest) = base_url
        .strip_prefix("https://")
        .or_else(|| base_url.strip_prefix("http://"))
    {
        rest.find('/').map_or("", |pos| &rest[pos..])
    } else if let Some(rest) = base_url.strip_prefix("{{") {
        rest.split_once("}}").map_or(base_url, |(_, tail)| tail)
    } else {
        base_url
    };

    for seg in path_only.split('/') {
        if let Some(name) = seg.strip_prefix(':') {
            let clean = name.trim();
            if !clean.is_empty()
                && clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !out.iter().any(|existing| existing == clean)
            {
                out.push(clean.to_owned());
            }
        }
    }
    out
}

fn infer_scalar_type(val: &str) -> &'static str {
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.contains("{{") {
        return "string";
    }
    if trimmed == "true" || trimmed == "false" {
        return "boolean";
    }
    if trimmed.parse::<i64>().is_ok() {
        return "integer";
    }
    if trimmed.parse::<f64>().is_ok() {
        return "number";
    }
    "string"
}

fn is_boilerplate_request_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type" | "accept" | "user-agent" | "content-length" | "host" | "connection"
    )
}

fn is_doc_worthy_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type" | "x-request-id" | "x-trace-id" | "location"
    )
}

fn remove_json_path(root: &mut JsonValue, path: &str) {
    let segments = parse_path_segments(path);
    if segments.is_empty() {
        return;
    }
    remove_segments(root, &segments);
}

fn remove_segments(target: &mut JsonValue, segments: &[PathSegment]) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    match first {
        PathSegment::Key(key) => {
            if let JsonValue::Object(entries) = target {
                if rest.is_empty() {
                    entries.retain(|(k, _)| k != key);
                } else if let Some((_, child)) = entries.iter_mut().find(|(k, _)| k == key) {
                    remove_segments(child, rest);
                }
            }
        }
        PathSegment::ArrayAny => {
            if let JsonValue::Array(items) = target
                && !rest.is_empty()
            {
                for item in items {
                    remove_segments(item, rest);
                }
            }
        }
        PathSegment::ArrayIndex(idx) => {
            if let JsonValue::Array(items) = target {
                if rest.is_empty() {
                    if *idx < items.len() {
                        items.remove(*idx);
                    }
                } else if let Some(child) = items.get_mut(*idx) {
                    remove_segments(child, rest);
                }
            }
        }
    }
}
