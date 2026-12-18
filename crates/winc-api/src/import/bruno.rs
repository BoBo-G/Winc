//! Bruno 集合与单文件导入器：同时支持经典 `.bru` 格式与 Bruno `OpenCollection` `.yml` 格式。
//!
//! 导入时自动提取公共域名为 Frontmatter `base_url`、从请求头和环境变量中剥离硬编码密钥到
//! `suggested_env`，并自动将 `vars:post-response` 转为 `# @capture` 规则。

use std::fs;
use std::path::Path;

use crate::import::{
    ImportError, ImportOptions, ImportResult, push_env_once, sanitize_header_secret,
};
use crate::json::JsonValue;
use crate::model::{
    ApiDocument, CaptureRule, CaptureSource, DetectionLevel, Endpoint, Frontmatter,
    HttpRequestBlock,
};
use crate::parser::{normalize_endpoint_path, parse_document, split_url_query};
use crate::patch::render_document_markdown;
use crate::sync::{build_url_with_query, parse_query_pairs, sync_http_to_request_params};
use crate::yaml_bridge::parse_yaml;

const BRU_METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "head", "options", "trace", "connect",
];

#[derive(Debug, Clone)]
struct ImportedBrunoEndpoint {
    seq: i64,
    file_stem: String,
    name: String,
    description: String,
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: String,
    captures: Vec<CaptureRule>,
}

/// 导入单个 Bruno `.bru` 文件内容为标准 Markdown 接口文档。
///
/// # Errors
///
/// 文件中不包含合法 HTTP 方法与 URL 时返回 [`ImportError`]。
pub fn import_bru_file(
    content: &str,
    options: &ImportOptions,
) -> Result<ImportResult, ImportError> {
    let mut suggested_env = Vec::new();
    let parsed = parse_bru_request(content, "接口", options.extract_secrets, &mut suggested_env)
        .ok_or_else(|| ImportError::new("无法从 `.bru` 文件解析出 HTTP 请求定义"))?;

    let title = options
        .title_override
        .clone()
        .unwrap_or_else(|| parsed.name.clone());
    Ok(finalize_bruno_import(
        title,
        vec![parsed],
        suggested_env,
        Vec::new(),
        options,
    ))
}

/// 导入单个 Bruno `OpenCollection` `.yml` 请求文件为标准 Markdown 接口文档。
///
/// # Errors
///
/// YAML 语法无效或不包含 `http.method` / `http.url` 时返回 [`ImportError`]。
pub fn import_opencollection_yaml(
    content: &str,
    options: &ImportOptions,
) -> Result<ImportResult, ImportError> {
    let mut suggested_env = Vec::new();
    let parsed =
        parse_opencollection_request(content, "接口", options.extract_secrets, &mut suggested_env)
            .ok_or_else(|| ImportError::new("无法从 OpenCollection `.yml` 解析出 HTTP 请求定义"))?;

    let title = options
        .title_override
        .clone()
        .unwrap_or_else(|| parsed.name.clone());
    Ok(finalize_bruno_import(
        title,
        vec![parsed],
        suggested_env,
        Vec::new(),
        options,
    ))
}

/// 导入整个 Bruno 集合目录（兼容经典 `bruno.json` + `*.bru` 与 `opencollection.yml` + `*.yml`）。
///
/// 会递归扫描子目录中的接口定义、按 `seq` 排序、读取 `environments/*.bru` 中的环境变量并汇总到
/// `suggested_env`。
///
/// # Errors
///
/// 目录不可读或目录内未发现任何可导入的接口定义时返回 [`ImportError`]。
pub fn import_bruno_dir(dir: &Path, options: &ImportOptions) -> Result<ImportResult, ImportError> {
    if !dir.is_dir() {
        return Err(ImportError::new(format!("路径不是目录：{}", dir.display())));
    }

    let mut warnings = Vec::new();
    let mut suggested_env = Vec::new();
    let mut items = Vec::new();

    let detected_title = detect_collection_name(dir).unwrap_or_else(|| {
        dir.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Bruno 接口集合")
            .to_owned()
    });
    let title = options.title_override.clone().unwrap_or(detected_title);

    // 扫描 environments/*.bru
    let env_dir = dir.join("environments");
    if env_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&env_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("bru")
                && let Ok(content) = fs::read_to_string(&path)
            {
                for (k, v) in parse_bru_env_vars(&content) {
                    push_env_once(&mut suggested_env, &k, &v);
                }
            }
        }
    }

    collect_bruno_dir_recursive(
        dir,
        options.extract_secrets,
        &mut items,
        &mut suggested_env,
        &mut warnings,
    );

    if items.is_empty() {
        return Err(ImportError::new(format!(
            "目录 {} 中未找到可导入的 `.bru` 或 OpenCollection `.yml` 接口文件",
            dir.display()
        )));
    }

    items.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.file_stem.cmp(&b.file_stem)));

    Ok(finalize_bruno_import(
        title,
        items,
        suggested_env,
        warnings,
        options,
    ))
}

fn collect_bruno_dir_recursive(
    dir: &Path,
    extract_secrets: bool,
    items: &mut Vec<ImportedBrunoEndpoint>,
    suggested_env: &mut Vec<(String, String)>,
    warnings: &mut Vec<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') || file_name == "node_modules" || file_name == "environments"
        {
            continue;
        }
        if path.is_dir() {
            collect_bruno_dir_recursive(&path, extract_secrets, items, suggested_env, warnings);
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(file_name);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "bru" {
            if file_name.eq_ignore_ascii_case("collection.bru")
                || file_name.eq_ignore_ascii_case("folder.bru")
            {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(content) => {
                    if let Some(ep) =
                        parse_bru_request(&content, stem, extract_secrets, suggested_env)
                    {
                        items.push(ep);
                    }
                }
                Err(e) => warnings.push(format!("无法读取 {}：{e}", path.display())),
            }
        } else if ext == "yml" || ext == "yaml" {
            if file_name.eq_ignore_ascii_case("opencollection.yml")
                || file_name.eq_ignore_ascii_case("folder.yml")
            {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(content) => {
                    if let Some(ep) =
                        parse_opencollection_request(&content, stem, extract_secrets, suggested_env)
                    {
                        items.push(ep);
                    }
                }
                Err(e) => warnings.push(format!("无法读取 {}：{e}", path.display())),
            }
        }
    }
}

fn detect_collection_name(dir: &Path) -> Option<String> {
    let bruno_json = dir.join("bruno.json");
    if let Ok(text) = fs::read_to_string(&bruno_json)
        && let Ok(val) = JsonValue::parse_lenient(&text)
        && let Some(name) = val.get("name").and_then(JsonValue::as_str)
        && !name.trim().is_empty()
    {
        return Some(name.trim().to_owned());
    }
    let oc_yml = dir.join("opencollection.yml");
    if let Ok(text) = fs::read_to_string(&oc_yml)
        && let Ok(val) = parse_yaml(&text)
        && let Some(name) = val
            .get("info")
            .and_then(|i| i.get("name"))
            .and_then(JsonValue::as_str)
        && !name.trim().is_empty()
    {
        return Some(name.trim().to_owned());
    }
    None
}

fn finalize_bruno_import(
    title: String,
    items: Vec<ImportedBrunoEndpoint>,
    suggested_env: Vec<(String, String)>,
    warnings: Vec<String>,
    options: &ImportOptions,
) -> ImportResult {
    let common_origin = options
        .base_url_override
        .clone()
        .or_else(|| detect_common_origin(&items));

    let mut fm_vars = Vec::new();
    if let Some(base) = &common_origin {
        fm_vars.push(("base_url".to_owned(), base.clone()));
    }

    let frontmatter = Frontmatter {
        span: None,
        doc_type: Some("api".to_owned()),
        title: Some(title.clone()),
        base_url: common_origin.clone(),
        env_file: (!suggested_env.is_empty()).then(|| ".env".to_owned()),
        auth: None,
        vars: fm_vars,
        extra: Vec::new(),
    };

    let mut endpoints = Vec::with_capacity(items.len());

    for item in items {
        let rewritten_url = if let Some(origin) = &common_origin {
            if let Some(rest) = item.url.strip_prefix(origin.as_str()) {
                format!("{{{{base_url}}}}{rest}")
            } else {
                item.url.clone()
            }
        } else {
            item.url.clone()
        };

        let pretty_body = if item.body.trim().is_empty() {
            String::new()
        } else if let Ok(json) = JsonValue::parse_lenient(&item.body) {
            json.to_pretty_string()
        } else {
            item.body.trim().to_owned()
        };

        let request = HttpRequestBlock {
            fence_span: 0..0,
            inner_span: 0..0,
            start_line: 0,
            method: item.method.clone(),
            url: rewritten_url.clone(),
            http_version: None,
            headers: item.headers,
            body: pretty_body,
            inline_vars: Vec::new(),
            captures: item.captures,
            leading_comments: Vec::new(),
        };

        let generated_table = sync_http_to_request_params(&request, None, false);
        let request_params = (!generated_table.rows.is_empty()).then_some(generated_table);

        endpoints.push(Endpoint {
            id: format!(
                "{} {}",
                item.method,
                normalize_endpoint_path(&rewritten_url)
            ),
            name: item.name,
            heading_level: 2,
            heading_span: 0..0,
            section_span: 0..0,
            description: item.description,
            description_span: None,
            request_params,
            request: Some(request),
            response_params: None,
            response_example: None,
        });
    }

    let draft = ApiDocument {
        detection: DetectionLevel::Strong,
        frontmatter,
        title: Some(title),
        doc_vars: Vec::new(),
        endpoints,
    };

    let markdown = render_document_markdown(&draft);
    let document = parse_document(&markdown);

    ImportResult {
        markdown,
        document,
        suggested_env,
        warnings,
    }
}

/// 统计所有接口 URL 的协议+主机前缀，提取出现最多的作为文档 `base_url`。
fn detect_common_origin(items: &[ImportedBrunoEndpoint]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for item in items {
        if let Some(origin) = extract_origin(&item.url) {
            if let Some((_, count)) = counts.iter_mut().find(|(o, _)| o == &origin) {
                *count += 1;
            } else {
                counts.push((origin, 1));
            }
        }
    }
    counts.sort_by_key(|a| std::cmp::Reverse(a.1));
    counts.into_iter().next().map(|(origin, _)| origin)
}

fn extract_origin(url: &str) -> Option<String> {
    let (scheme, rest) = if let Some(r) = url.strip_prefix("https://") {
        ("https://", r)
    } else {
        ("http://", url.strip_prefix("http://")?)
    };
    let host_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}{host}"))
}

fn parse_bru_request(
    content: &str,
    fallback_name: &str,
    extract_secrets: bool,
    suggested_env: &mut Vec<(String, String)>,
) -> Option<ImportedBrunoEndpoint> {
    let blocks = parse_bru_blocks(content);
    let mut name = fallback_name.to_owned();
    let mut seq = i64::MAX;
    let mut method = String::new();
    let mut url = String::new();
    let mut body_mode = String::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut extra_queries: Vec<(String, String)> = Vec::new();
    let mut body = String::new();
    let mut description = String::new();
    let mut captures = Vec::new();

    for (block_name, raw_body) in &blocks {
        let lower = block_name.to_ascii_lowercase();
        if lower == "meta" {
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if disabled {
                    continue;
                }
                match k.as_str() {
                    "name" if !v.is_empty() => name = v,
                    "seq" => {
                        if let Ok(n) = v.parse::<i64>() {
                            seq = n;
                        }
                    }
                    _ => {}
                }
            }
        } else if BRU_METHODS.contains(&lower.as_str()) {
            method = lower.to_ascii_uppercase();
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if disabled {
                    continue;
                }
                match k.as_str() {
                    "url" => url = v,
                    "body" => body_mode = v,
                    _ => {}
                }
            }
        } else if lower == "headers" {
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if disabled {
                    continue;
                }
                let safe_v = sanitize_header_secret(&k, &v, extract_secrets, suggested_env);
                headers.push((k, safe_v));
            }
        } else if lower == "query" || lower == "params:query" {
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if !disabled {
                    extra_queries.push((k, v));
                }
            }
        } else if lower == "body:json"
            || lower == "body:text"
            || lower == "body:xml"
            || lower == "body:graphql"
        {
            body = dedent_block(raw_body);
        } else if lower == "body:form-urlencoded" {
            let pairs: Vec<String> = parse_bru_kv(raw_body)
                .into_iter()
                .filter(|(_, _, disabled)| !disabled)
                .map(|(k, v, _)| format!("{k}={v}"))
                .collect();
            body = pairs.join("&");
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push((
                    "Content-Type".to_owned(),
                    "application/x-www-form-urlencoded".to_owned(),
                ));
            }
        } else if lower == "auth:bearer" {
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if !disabled && k == "token" && !v.is_empty() {
                    let safe = sanitize_header_secret(
                        "Authorization",
                        &format!("Bearer {v}"),
                        extract_secrets,
                        suggested_env,
                    );
                    headers.push(("Authorization".to_owned(), safe));
                }
            }
        } else if lower == "auth:apikey" {
            let kvs = parse_bru_kv(raw_body);
            let key = kvs
                .iter()
                .find(|(k, _, d)| !d && k == "key")
                .map(|(_, v, _)| v.clone());
            let val = kvs
                .iter()
                .find(|(k, _, d)| !d && k == "value")
                .map(|(_, v, _)| v.clone());
            let placement = kvs
                .iter()
                .find(|(k, _, d)| !d && k == "placement")
                .map_or("header", |(_, v, _)| v.as_str());
            if let (Some(k), Some(v)) = (key, val) {
                let safe = sanitize_header_secret(&k, &v, extract_secrets, suggested_env);
                if placement.eq_ignore_ascii_case("query") {
                    extra_queries.push((k, safe));
                } else {
                    headers.push((k, safe));
                }
            }
        } else if lower == "vars:post-response" {
            for (k, v, disabled) in parse_bru_kv(raw_body) {
                if disabled || v.is_empty() {
                    continue;
                }
                if let Some(expr) = v.strip_prefix("res.body.") {
                    captures.push(CaptureRule {
                        var_name: k,
                        source: CaptureSource::JsonPath(format!("$.{expr}")),
                    });
                } else if let Some(expr) = v.strip_prefix("res.headers.") {
                    captures.push(CaptureRule {
                        var_name: k,
                        source: CaptureSource::Header(expr.to_owned()),
                    });
                }
            }
        } else if lower == "docs" {
            description = dedent_block(raw_body);
        }
    }

    if method.is_empty() || url.is_empty() {
        return None;
    }

    if !extra_queries.is_empty() {
        let (base, existing_q) = split_url_query(&url);
        let mut pairs = existing_q.map(parse_query_pairs).unwrap_or_default();
        for (k, v) in extra_queries {
            if !pairs.iter().any(|(ek, _)| ek == &k) {
                pairs.push((k, v));
            }
        }
        url = build_url_with_query(base, &pairs);
    }

    if body_mode == "json"
        && !body.trim().is_empty()
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    }

    Some(ImportedBrunoEndpoint {
        seq,
        file_stem: fallback_name.to_owned(),
        name,
        description,
        method,
        url,
        headers,
        body,
        captures,
    })
}

fn parse_opencollection_request(
    content: &str,
    fallback_name: &str,
    extract_secrets: bool,
    suggested_env: &mut Vec<(String, String)>,
) -> Option<ImportedBrunoEndpoint> {
    let doc = parse_yaml(content).ok()?;
    let http = doc.get("http")?;
    let method = http
        .get("method")
        .and_then(JsonValue::as_str)?
        .trim()
        .to_ascii_uppercase();
    let mut url = http
        .get("url")
        .and_then(JsonValue::as_str)?
        .trim()
        .to_owned();
    if method.is_empty() || url.is_empty() {
        return None;
    }

    let info = doc.get("info");
    let name = info
        .and_then(|i| i.get("name"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_owned();
    let seq = info
        .and_then(|i| i.get("seq"))
        .and_then(JsonValue::as_i64)
        .unwrap_or(i64::MAX);
    let description = doc
        .get("docs")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    let mut headers = Vec::new();
    if let Some(arr) = http.get("headers").and_then(JsonValue::as_array) {
        for item in arr {
            if item
                .get("disabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(k) = item.get("name").and_then(JsonValue::as_str) {
                let v = item
                    .get("value")
                    .map(JsonValue::to_scalar_string)
                    .unwrap_or_default();
                let safe = sanitize_header_secret(k, &v, extract_secrets, suggested_env);
                headers.push((k.to_owned(), safe));
            }
        }
    }

    let mut extra_queries = Vec::new();
    if let Some(arr) = http.get("params").and_then(JsonValue::as_array) {
        for item in arr {
            if item
                .get("disabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let p_type = item
                .get("type")
                .and_then(JsonValue::as_str)
                .unwrap_or("query");
            if p_type.eq_ignore_ascii_case("query")
                && let Some(k) = item.get("name").and_then(JsonValue::as_str)
            {
                let v = item
                    .get("value")
                    .map(JsonValue::to_scalar_string)
                    .unwrap_or_default();
                extra_queries.push((k.to_owned(), v));
            }
        }
    }
    if !extra_queries.is_empty() {
        let (base, existing_q) = split_url_query(&url);
        let mut pairs = existing_q.map(parse_query_pairs).unwrap_or_default();
        for (k, v) in extra_queries {
            if !pairs.iter().any(|(ek, _)| ek == &k) {
                pairs.push((k, v));
            }
        }
        url = build_url_with_query(base, &pairs);
    }

    // 处理 auth 块（OpenCollection 格式）
    if let Some(auth) = http.get("auth") {
        let auth_type = auth
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if auth_type == "bearer"
            && let Some(token) = auth.get("token").and_then(JsonValue::as_str)
            && !token.is_empty()
        {
            let safe = sanitize_header_secret(
                "Authorization",
                &format!("Bearer {token}"),
                extract_secrets,
                suggested_env,
            );
            headers.push(("Authorization".to_owned(), safe));
        } else if auth_type == "apikey"
            && let (Some(k), Some(v)) = (
                auth.get("key").and_then(JsonValue::as_str),
                auth.get("value").and_then(JsonValue::as_str),
            )
        {
            let safe = sanitize_header_secret(k, v, extract_secrets, suggested_env);
            headers.push((k.to_owned(), safe));
        }
    }

    let mut body = String::new();
    if let Some(body_obj) = http.get("body") {
        let body_type = body_obj
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(data) = body_obj.get("data") {
            if let Some(s) = data.as_str() {
                body = s.trim().to_owned();
            } else if !data.is_null() {
                body = data.to_pretty_string();
            }
        }
        if body_type == "json"
            && !body.is_empty()
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
    }

    Some(ImportedBrunoEndpoint {
        seq,
        file_stem: fallback_name.to_owned(),
        name,
        description,
        method,
        url,
        headers,
        body,
        captures: Vec::new(),
    })
}

/// 解析 `.bru` 文件中的顶层块（按列首 `name {` 与列首 `}` 切分，不干扰 `body:json` 内部嵌套花括号）。
fn parse_bru_blocks(content: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut current_name: Option<String> = None;
    let mut buf: Vec<&str> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(name) = &current_name {
            // 顶层结束括号固定在列首（无前导缩进）
            if line == "}" {
                blocks.push((name.clone(), buf.join("\n")));
                current_name = None;
                buf.clear();
            } else {
                buf.push(line);
            }
        } else {
            let trimmed = line.trim();
            if let Some(header) = trimmed.strip_suffix('{') {
                let block_name = header.trim();
                if !block_name.is_empty() && !block_name.contains(char::is_whitespace) {
                    current_name = Some(block_name.to_owned());
                    buf.clear();
                }
            }
        }
    }

    blocks
}

/// 解析 `.bru` 键值块，返回 `(键, 值, 是否以 ~ 禁用)`。
fn parse_bru_kv(raw: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let (disabled, rest) = match trimmed.strip_prefix('~') {
            Some(r) => (true, r.trim()),
            None => (false, trimmed),
        };
        if let Some((k, v)) = rest.split_once(':') {
            let key = k.trim();
            if !key.is_empty() {
                out.push((key.to_owned(), v.trim().to_owned(), disabled));
            }
        }
    }
    out
}

fn parse_bru_env_vars(content: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for (block_name, body) in parse_bru_blocks(content) {
        if block_name.eq_ignore_ascii_case("vars") {
            for (k, v, disabled) in parse_bru_kv(&body) {
                if !disabled {
                    vars.push((k, v));
                }
            }
        }
    }
    vars
}

fn dedent_block(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);

    lines
        .into_iter()
        .map(|l| {
            if l.len() >= min_indent && l[..min_indent].trim().is_empty() {
                &l[min_indent..]
            } else {
                l.trim_start()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}
