//! `OpenAPI` 3.0 / 3.1 与 Swagger 2.0（JSON / YAML）导入转标准 5 段式 Markdown 接口文档。

use std::collections::HashSet;

use crate::import::{ImportError, ImportOptions, ImportResult, push_env_once};
use crate::json::JsonValue;
use crate::model::{
    ApiDocument, DetectionLevel, Endpoint, Frontmatter, HttpRequestBlock, HttpResponseBlock,
    ParamLocation, ParamRow, ParamTable, ParamTableKind, RequiredFlag,
};
use crate::parser::parse_document;
use crate::patch::render_document_markdown;
use crate::sync::build_url_with_query;
use crate::yaml_bridge::parse_json_or_yaml;

const MAX_REF_DEPTH: usize = 16;

const OPENAPI_METHODS: &[(&str, &str)] = &[
    ("get", "GET"),
    ("post", "POST"),
    ("put", "PUT"),
    ("patch", "PATCH"),
    ("delete", "DELETE"),
    ("head", "HEAD"),
    ("options", "OPTIONS"),
];

/// 将 `OpenAPI` 3.0 / 3.1 或 Swagger 2.0 文档（支持 JSON 与 YAML）转换为标准 5 段式 Markdown 接口文档。
///
/// 会自动展开 `$ref`、`allOf` / `oneOf` / `anyOf`、提取 `servers` 基础地址与鉴权方案，并为每个接口
/// 生成「请求参数」「请求示例」「响应参数」「响应示例」。
///
/// # Errors
///
/// 输入既不是合法 JSON 也不是合法 YAML，或缺少 OpenAPI/Swagger 特征字段（`openapi` / `swagger` / `paths`）时返回 [`ImportError`]。
pub fn import_openapi(input: &str, options: &ImportOptions) -> Result<ImportResult, ImportError> {
    let root = parse_json_or_yaml(input)
        .map_err(|e| ImportError::new(format!("无法解析 OpenAPI 文档：{e}")))?;

    let is_oas3 = root
        .get("openapi")
        .and_then(JsonValue::as_str)
        .is_some_and(|v| v.starts_with("3."));
    let is_swagger2 = root
        .get("swagger")
        .and_then(JsonValue::as_str)
        .is_some_and(|v| v.starts_with("2."));
    let paths_obj = root
        .get("paths")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            ImportError::new("未在文档中找到 `paths` 定义，不是有效的 OpenAPI / Swagger 规范")
        })?;

    if !is_oas3 && !is_swagger2 {
        return Err(ImportError::new(
            "缺少 `openapi: 3.x` 或 `swagger: 2.0` 版本声明",
        ));
    }

    let mut warnings = Vec::new();
    let mut suggested_env = Vec::new();

    let info_title = root
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned);
    let title = options
        .title_override
        .clone()
        .or(info_title)
        .unwrap_or_else(|| "API 接口文档".to_owned());

    let detected_base_url = if is_oas3 {
        extract_oas3_base_url(&root)
    } else {
        extract_swagger2_base_url(&root)
    };
    let base_url = options
        .base_url_override
        .clone()
        .or(detected_base_url)
        .unwrap_or_else(|| "https://api.example.com".to_owned());

    let auth_kind = detect_security_scheme(&root, is_oas3, &mut suggested_env);

    let mut fm_vars = vec![("base_url".to_owned(), base_url.clone())];
    if let Some(ver) = root
        .get("info")
        .and_then(|i| i.get("version"))
        .and_then(JsonValue::as_str)
    {
        fm_vars.push(("api_version".to_owned(), ver.to_owned()));
    }

    let frontmatter = Frontmatter {
        span: None,
        doc_type: Some("api".to_owned()),
        title: Some(title.clone()),
        base_url: Some(base_url),
        env_file: (!suggested_env.is_empty()).then(|| ".env".to_owned()),
        auth: auth_kind.clone(),
        vars: fm_vars,
        extra: Vec::new(),
    };

    let mut endpoints = Vec::new();

    for (path_key, path_item_raw) in paths_obj {
        let Some(path_item) = resolve_node(&root, path_item_raw, 0) else {
            continue;
        };
        let path_level_params = collect_parameters(&root, path_item.get("parameters"));

        for &(method_key, method_upper) in OPENAPI_METHODS {
            let Some(op) = path_item.get(method_key) else {
                continue;
            };
            let ep = build_endpoint(
                &root,
                is_oas3,
                path_key,
                method_upper,
                op,
                &path_level_params,
                auth_kind.as_deref(),
                &mut warnings,
            );
            endpoints.push(ep);
        }
    }

    if endpoints.is_empty() {
        warnings.push("OpenAPI `paths` 中未发现可导入的 HTTP 接口".to_owned());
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

    Ok(ImportResult {
        markdown,
        document,
        suggested_env,
        warnings,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_endpoint(
    root: &JsonValue,
    is_oas3: bool,
    path: &str,
    method: &str,
    op: &JsonValue,
    path_level_params: &[&JsonValue],
    default_auth: Option<&str>,
    warnings: &mut Vec<String>,
) -> Endpoint {
    let summary = op
        .get("summary")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let op_id = op
        .get("operationId")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = summary
        .or(op_id)
        .map_or_else(|| format!("{method} {path}"), ToOwned::to_owned);

    let description = op
        .get("description")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    // 合并路径级与接口级参数（接口级同名同位置覆盖路径级）
    let mut merged_params: Vec<&JsonValue> = path_level_params.to_vec();
    for p in collect_parameters(root, op.get("parameters")) {
        let p_name = p.get("name").and_then(JsonValue::as_str).unwrap_or("");
        let p_in = p.get("in").and_then(JsonValue::as_str).unwrap_or("");
        merged_params.retain(|existing| {
            !(existing.get("name").and_then(JsonValue::as_str) == Some(p_name)
                && existing.get("in").and_then(JsonValue::as_str) == Some(p_in))
        });
        merged_params.push(p);
    }

    let mut req_rows: Vec<ParamRow> = Vec::new();
    let mut query_pairs: Vec<(String, String)> = Vec::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut req_body = String::new();
    let mut content_type: Option<String> = None;

    // 1. 常规参数（path / query / header / cookie / swagger2 body & formData）
    let mut swagger_body_param: Option<&JsonValue> = None;
    let mut form_fields: Vec<(String, String)> = Vec::new();

    for param in merged_params {
        let p_name = param
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        let p_in = param
            .get("in")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let required = if param
            .get("required")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)
            || p_in == "path"
        {
            RequiredFlag::Yes
        } else {
            RequiredFlag::No
        };
        let desc = param
            .get("description")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();

        if p_in == "body" {
            swagger_body_param = Some(param);
            continue;
        }
        if p_name.is_empty() {
            continue;
        }

        let schema = param.get("schema").unwrap_or(param);
        let schema_type = infer_schema_type(root, schema, 0);
        let example_val = param
            .get("example")
            .cloned()
            .or_else(|| {
                schema
                    .get("example")
                    .or_else(|| schema.get("default"))
                    .cloned()
            })
            .unwrap_or_else(|| synthesize_example(root, schema, 0, &mut HashSet::new()));
        let example_str = example_val.to_scalar_string();

        if p_in == "formdata" {
            content_type = Some("application/x-www-form-urlencoded".to_owned());
            form_fields.push((p_name.to_owned(), example_str.clone()));
            req_rows.push(ParamRow::new_request(
                p_name,
                ParamLocation::Body,
                schema_type,
                required,
                example_str,
                desc,
            ));
            continue;
        }

        let location = match p_in.as_str() {
            "path" => ParamLocation::Path,
            "query" => ParamLocation::Query,
            "header" => ParamLocation::Header,
            "cookie" => ParamLocation::Cookie,
            _ => ParamLocation::Query,
        };

        if location == ParamLocation::Query {
            query_pairs.push((p_name.to_owned(), example_str.clone()));
        } else if location == ParamLocation::Header {
            headers.push((p_name.to_owned(), example_str.clone()));
        }

        req_rows.push(ParamRow::new_request(
            p_name,
            location,
            schema_type,
            required,
            example_str,
            desc,
        ));
    }

    // 2. 请求体（OAS 3 `requestBody` 或 Swagger 2 `in: body`）
    if is_oas3 {
        if let Some(raw_rb) = op.get("requestBody")
            && let Some(rb) = resolve_node(root, raw_rb, 0)
            && let Some((ct, media)) = pick_media_type(rb.get("content"))
        {
            content_type = Some(ct.clone());
            if let Some(schema) = media.get("schema") {
                collect_schema_param_rows(
                    root,
                    schema,
                    "",
                    ParamLocation::Body,
                    false,
                    0,
                    &mut HashSet::new(),
                    &mut req_rows,
                );
                let example_json = extract_media_example(root, media, schema);
                if ct.contains("x-www-form-urlencoded") {
                    if let Some(entries) = example_json.as_object() {
                        let pairs: Vec<(String, String)> = entries
                            .iter()
                            .map(|(k, v)| (k.clone(), v.to_scalar_string()))
                            .collect();
                        req_body = pairs
                            .into_iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join("&");
                    }
                } else {
                    req_body = example_json.to_pretty_string();
                }
            }
        }
    } else if let Some(body_param) = swagger_body_param {
        content_type = Some("application/json".to_owned());
        if let Some(schema) = body_param.get("schema") {
            collect_schema_param_rows(
                root,
                schema,
                "",
                ParamLocation::Body,
                false,
                0,
                &mut HashSet::new(),
                &mut req_rows,
            );
            let example_json = body_param
                .get("example")
                .cloned()
                .unwrap_or_else(|| synthesize_example(root, schema, 0, &mut HashSet::new()));
            req_body = example_json.to_pretty_string();
        }
    } else if !form_fields.is_empty() {
        req_body = form_fields
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
    }

    // 请求头补全 Auth 与 Content-Type
    if let Some(auth) = default_auth {
        if auth == "bearer"
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        {
            headers.insert(
                0,
                ("Authorization".to_owned(), "Bearer {{token}}".to_owned()),
            );
        } else if auth == "apikey"
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("x-api-key"))
        {
            headers.insert(0, ("X-API-Key".to_owned(), "{{api_key}}".to_owned()));
        }
    }
    if let Some(ct) = content_type
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("Content-Type".to_owned(), ct));
    }

    let normalized_path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let url = build_url_with_query(&format!("{{{{base_url}}}}{normalized_path}"), &query_pairs);

    let request = HttpRequestBlock {
        fence_span: 0..0,
        inner_span: 0..0,
        start_line: 0,
        method: method.to_owned(),
        url,
        http_version: None,
        headers,
        body: req_body,
        inline_vars: Vec::new(),
        captures: Vec::new(),
        leading_comments: Vec::new(),
    };

    let request_params = (!req_rows.is_empty()).then(|| ParamTable {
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
        rows: req_rows,
    });

    // 3. 响应参数与响应示例（取主成功响应 200/201/2xx/default）
    let (response_params, response_example) =
        extract_response_sections(root, is_oas3, op, warnings);

    Endpoint {
        id: format!("{method} {normalized_path}"),
        name,
        heading_level: 2,
        heading_span: 0..0,
        section_span: 0..0,
        description,
        description_span: None,
        request_params,
        request: Some(request),
        response_params,
        response_example,
    }
}

fn extract_response_sections(
    root: &JsonValue,
    is_oas3: bool,
    op: &JsonValue,
    _warnings: &mut Vec<String>,
) -> (Option<ParamTable>, Option<HttpResponseBlock>) {
    let Some(responses) = op.get("responses").and_then(JsonValue::as_object) else {
        return (None, None);
    };
    let preferred_codes = ["200", "201", "202", "204"];
    let picked = preferred_codes
        .iter()
        .find_map(|code| responses.iter().find(|(k, _)| k == code))
        .or_else(|| responses.iter().find(|(k, _)| k.starts_with('2')))
        .or_else(|| responses.iter().find(|(k, _)| k == "default"))
        .or_else(|| responses.first());

    let Some((code_str, raw_resp)) = picked else {
        return (None, None);
    };
    let Some(resp) = resolve_node(root, raw_resp, 0) else {
        return (None, None);
    };

    let status: u16 = code_str.parse().unwrap_or(200);
    let reason = status_reason(status);
    let status_line = format!("HTTP/1.1 {status} {reason}");

    let mut resp_rows: Vec<ParamRow> = Vec::new();
    let mut resp_body = String::new();
    let mut resp_ct = "application/json".to_owned();

    if is_oas3 {
        if let Some((ct, media)) = pick_media_type(resp.get("content")) {
            resp_ct = ct;
            if let Some(schema) = media.get("schema") {
                collect_schema_param_rows(
                    root,
                    schema,
                    "",
                    ParamLocation::Unknown,
                    true,
                    0,
                    &mut HashSet::new(),
                    &mut resp_rows,
                );
                let example_json = extract_media_example(root, media, schema);
                resp_body = example_json.to_pretty_string();
            } else if let Some(ex) = media.get("example") {
                resp_body = ex.to_pretty_string();
            }
        }
    } else if let Some(schema) = resp.get("schema") {
        collect_schema_param_rows(
            root,
            schema,
            "",
            ParamLocation::Unknown,
            true,
            0,
            &mut HashSet::new(),
            &mut resp_rows,
        );
        let example_json = resp
            .get("examples")
            .and_then(|e| e.get("application/json"))
            .cloned()
            .unwrap_or_else(|| synthesize_example(root, schema, 0, &mut HashSet::new()));
        resp_body = example_json.to_pretty_string();
    }

    let response_params = (!resp_rows.is_empty()).then(|| ParamTable {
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
        rows: resp_rows,
    });

    let headers = if resp_body.is_empty() {
        Vec::new()
    } else {
        vec![("Content-Type".to_owned(), resp_ct)]
    };

    let response_example = Some(HttpResponseBlock {
        fence_span: 0..0,
        inner_span: 0..0,
        language: "http".to_owned(),
        status_line,
        status,
        headers,
        body: resp_body,
    });

    (response_params, response_example)
}

fn collect_parameters<'a>(
    root: &'a JsonValue,
    params_node: Option<&'a JsonValue>,
) -> Vec<&'a JsonValue> {
    let Some(items) = params_node.and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| resolve_node(root, item, 0))
        .collect()
}

fn pick_media_type(content: Option<&JsonValue>) -> Option<(String, &JsonValue)> {
    let entries = content?.as_object()?;
    let preferred = [
        "application/json",
        "application/problem+json",
        "application/x-www-form-urlencoded",
        "multipart/form-data",
        "text/plain",
        "*/*",
    ];
    for p in preferred {
        if let Some((k, v)) = entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(p)) {
            return Some((k.clone(), v));
        }
    }
    if let Some((k, v)) = entries.iter().find(|(k, _)| k.contains("json")) {
        return Some((k.clone(), v));
    }
    entries.first().map(|(k, v)| (k.clone(), v))
}

fn extract_media_example(root: &JsonValue, media: &JsonValue, schema: &JsonValue) -> JsonValue {
    if let Some(ex) = media.get("example") {
        return ex.clone();
    }
    if let Some(examples) = media.get("examples").and_then(JsonValue::as_object)
        && let Some((_, first)) = examples.first()
        && let Some(resolved) = resolve_node(root, first, 0)
        && let Some(val) = resolved.get("value")
    {
        return val.clone();
    }
    synthesize_example(root, schema, 0, &mut HashSet::new())
}

fn resolve_node<'a>(
    root: &'a JsonValue,
    node: &'a JsonValue,
    depth: usize,
) -> Option<&'a JsonValue> {
    if depth >= MAX_REF_DEPTH {
        return Some(node);
    }
    if let Some(ref_str) = node.get("$ref").and_then(JsonValue::as_str) {
        let target = root.pointer(ref_str)?;
        return resolve_node(root, target, depth + 1);
    }
    Some(node)
}

#[allow(clippy::too_many_arguments)]
fn collect_schema_param_rows(
    root: &JsonValue,
    schema_raw: &JsonValue,
    prefix: &str,
    location: ParamLocation,
    include_containers: bool,
    depth: usize,
    visiting: &mut HashSet<String>,
    out: &mut Vec<ParamRow>,
) {
    if depth >= MAX_REF_DEPTH {
        return;
    }
    let ref_key = schema_raw
        .get("$ref")
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned);
    if let Some(rk) = &ref_key
        && !visiting.insert(rk.clone())
    {
        return;
    }

    let Some(schema) = resolve_node(root, schema_raw, 0) else {
        if let Some(rk) = &ref_key {
            visiting.remove(rk);
        }
        return;
    };

    // 合并 allOf 下的所有子 Schema
    if let Some(all_of) = schema.get("allOf").and_then(JsonValue::as_array) {
        for sub in all_of {
            collect_schema_param_rows(
                root,
                sub,
                prefix,
                location,
                include_containers,
                depth + 1,
                visiting,
                out,
            );
        }
        if let Some(rk) = &ref_key {
            visiting.remove(rk);
        }
        return;
    }

    // oneOf / anyOf：选第一个非 null 变体展开
    if let Some(variants) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(JsonValue::as_array)
    {
        if let Some(first) = variants
            .iter()
            .find(|v| v.get("type").and_then(JsonValue::as_str) != Some("null"))
            .or_else(|| variants.first())
        {
            collect_schema_param_rows(
                root,
                first,
                prefix,
                location,
                include_containers,
                depth + 1,
                visiting,
                out,
            );
        }
        if let Some(rk) = &ref_key {
            visiting.remove(rk);
        }
        return;
    }

    let required_set: HashSet<&str> = schema
        .get("required")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();

    if let Some(props) = schema.get("properties").and_then(JsonValue::as_object) {
        for (prop_name, prop_raw) in props {
            let prop_path = if prefix.is_empty() {
                prop_name.clone()
            } else {
                format!("{prefix}.{prop_name}")
            };
            let is_req = required_set.contains(prop_name.as_str());
            let req_flag = if is_req {
                RequiredFlag::Yes
            } else {
                RequiredFlag::No
            };

            let prop_resolved = resolve_node(root, prop_raw, 0).unwrap_or(prop_raw);
            let prop_type = infer_schema_type(root, prop_raw, depth + 1);
            let desc = format_schema_description(prop_raw, prop_resolved);

            let has_nested_props =
                prop_resolved.get("properties").is_some() || prop_resolved.get("allOf").is_some();
            let is_object_array = prop_type == "object[]";

            if has_nested_props {
                if include_containers {
                    out.push(ParamRow::new_request(
                        prop_path.clone(),
                        location,
                        "object",
                        req_flag,
                        String::new(),
                        desc,
                    ));
                }
                collect_schema_param_rows(
                    root,
                    prop_raw,
                    &prop_path,
                    location,
                    include_containers,
                    depth + 1,
                    visiting,
                    out,
                );
            } else if is_object_array {
                if include_containers {
                    out.push(ParamRow::new_request(
                        prop_path.clone(),
                        location,
                        "object[]",
                        req_flag,
                        String::new(),
                        desc,
                    ));
                }
                if let Some(items) = prop_resolved.get("items") {
                    collect_schema_param_rows(
                        root,
                        items,
                        &format!("{prop_path}[]"),
                        location,
                        include_containers,
                        depth + 1,
                        visiting,
                        out,
                    );
                }
            } else {
                let example = synthesize_example(root, prop_raw, depth + 1, &mut HashSet::new())
                    .to_example_cell();
                out.push(ParamRow::new_request(
                    prop_path, location, prop_type, req_flag, example, desc,
                ));
            }
        }
    } else if schema.get("items").is_some() && !prefix.is_empty() {
        if let Some(items) = schema.get("items") {
            let item_prefix = if prefix.ends_with("[]") {
                prefix.to_owned()
            } else {
                format!("{prefix}[]")
            };
            collect_schema_param_rows(
                root,
                items,
                &item_prefix,
                location,
                include_containers,
                depth + 1,
                visiting,
                out,
            );
        }
    } else if prefix.is_empty()
        && let Some(items) = schema.get("items")
    {
        collect_schema_param_rows(
            root,
            items,
            "[]",
            location,
            include_containers,
            depth + 1,
            visiting,
            out,
        );
    }

    if let Some(rk) = &ref_key {
        visiting.remove(rk);
    }
}

fn infer_schema_type(root: &JsonValue, schema_raw: &JsonValue, depth: usize) -> String {
    if depth >= MAX_REF_DEPTH {
        return "object".to_owned();
    }
    let Some(schema) = resolve_node(root, schema_raw, 0) else {
        return "string".to_owned();
    };
    if let Some(ty) = schema.get("type") {
        let base = if let Some(s) = ty.as_str() {
            s.to_owned()
        } else if let Some(arr) = ty.as_array() {
            // OpenAPI 3.1 支持 `type: ["string", "null"]`
            arr.iter()
                .filter_map(JsonValue::as_str)
                .find(|&t| t != "null")
                .unwrap_or("string")
                .to_owned()
        } else {
            "string".to_owned()
        };
        if base == "array" {
            if let Some(items) = schema.get("items") {
                let inner = infer_schema_type(root, items, depth + 1);
                return format!("{inner}[]");
            }
            return "array".to_owned();
        }
        return base;
    }
    if schema.get("properties").is_some() || schema.get("allOf").is_some() {
        return "object".to_owned();
    }
    if let Some(items) = schema.get("items") {
        let inner = infer_schema_type(root, items, depth + 1);
        return format!("{inner}[]");
    }
    "string".to_owned()
}

fn synthesize_example(
    root: &JsonValue,
    schema_raw: &JsonValue,
    depth: usize,
    visiting: &mut HashSet<String>,
) -> JsonValue {
    if depth >= MAX_REF_DEPTH {
        return JsonValue::Null;
    }
    if let Some(ex) = schema_raw.get("example") {
        return ex.clone();
    }
    if let Some(def) = schema_raw.get("default") {
        return def.clone();
    }

    let ref_key = schema_raw
        .get("$ref")
        .and_then(JsonValue::as_str)
        .map(ToOwned::to_owned);
    if let Some(rk) = &ref_key
        && !visiting.insert(rk.clone())
    {
        return JsonValue::Object(Vec::new());
    }

    let result = if let Some(schema) = resolve_node(root, schema_raw, 0) {
        if let Some(ex) = schema.get("example") {
            ex.clone()
        } else if let Some(def) = schema.get("default") {
            def.clone()
        } else if let Some(first_enum) = schema
            .get("enum")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
        {
            first_enum.clone()
        } else if let Some(all_of) = schema.get("allOf").and_then(JsonValue::as_array) {
            let mut merged = JsonValue::Object(Vec::new());
            for sub in all_of {
                if let JsonValue::Object(entries) =
                    synthesize_example(root, sub, depth + 1, visiting)
                {
                    for (k, v) in entries {
                        merged.set_field(k, v);
                    }
                }
            }
            merged
        } else if let Some(variants) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(JsonValue::as_array)
        {
            variants
                .iter()
                .find(|v| v.get("type").and_then(JsonValue::as_str) != Some("null"))
                .or_else(|| variants.first())
                .map_or(JsonValue::Null, |v| {
                    synthesize_example(root, v, depth + 1, visiting)
                })
        } else {
            let ty = infer_schema_type(root, schema, depth);
            let format = schema
                .get("format")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            match ty.as_str() {
                "object" => {
                    let mut entries = Vec::new();
                    if let Some(props) = schema.get("properties").and_then(JsonValue::as_object) {
                        for (k, prop_schema) in props {
                            let val = synthesize_example(root, prop_schema, depth + 1, visiting);
                            entries.push((k.clone(), val));
                        }
                    }
                    JsonValue::Object(entries)
                }
                t if t == "array" || t.ends_with("[]") => {
                    if let Some(items) = schema.get("items") {
                        JsonValue::Array(vec![synthesize_example(root, items, depth + 1, visiting)])
                    } else {
                        JsonValue::Array(Vec::new())
                    }
                }
                "integer" => JsonValue::Int(0),
                "number" => JsonValue::Float(0.0),
                "boolean" => JsonValue::Bool(true),
                "null" => JsonValue::Null,
                _ => JsonValue::String(default_string_for_format(format).to_owned()),
            }
        }
    } else {
        JsonValue::String(String::new())
    };

    if let Some(rk) = &ref_key {
        visiting.remove(rk);
    }
    result
}

fn default_string_for_format(format: &str) -> &'static str {
    match format {
        "date-time" => "2026-01-01T12:00:00Z",
        "date" => "2026-01-01",
        "uuid" => "00000000-0000-4000-8000-000000000001",
        "email" => "user@example.com",
        "uri" | "url" => "https://example.com",
        _ => "string",
    }
}

fn format_schema_description(raw: &JsonValue, resolved: &JsonValue) -> String {
    let mut desc = raw
        .get("description")
        .or_else(|| resolved.get("description"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    if let Some(enums) = resolved.get("enum").and_then(JsonValue::as_array) {
        let labels: Vec<String> = enums.iter().map(JsonValue::to_scalar_string).collect();
        if !labels.is_empty() {
            let hint = format!("可选值：{}", labels.join(", "));
            if desc.is_empty() {
                desc = hint;
            } else if !desc.contains("可选值") {
                desc.push('（');
                desc.push_str(&hint);
                desc.push('）');
            }
        }
    }
    desc
}

fn extract_oas3_base_url(root: &JsonValue) -> Option<String> {
    let server = root.get("servers")?.as_array()?.first()?;
    let mut url = server.get("url")?.as_str()?.trim().to_owned();
    if let Some(vars) = server.get("variables").and_then(JsonValue::as_object) {
        for (name, var_def) in vars {
            if let Some(def) = var_def.get("default").and_then(JsonValue::as_str) {
                url = url.replace(&format!("{{{name}}}"), def);
            }
        }
    }
    Some(url.trim_end_matches('/').to_owned())
}

fn extract_swagger2_base_url(root: &JsonValue) -> Option<String> {
    let host = root.get("host").and_then(JsonValue::as_str)?.trim();
    if host.is_empty() {
        return None;
    }
    let scheme = root
        .get("schemes")
        .and_then(JsonValue::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .find(|&s| s == "https")
                .or_else(|| arr.first().and_then(JsonValue::as_str))
        })
        .unwrap_or("https");
    let base_path = root
        .get("basePath")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim_end_matches('/');
    Some(format!("{scheme}://{host}{base_path}"))
}

fn detect_security_scheme(
    root: &JsonValue,
    is_oas3: bool,
    suggested_env: &mut Vec<(String, String)>,
) -> Option<String> {
    let schemes = if is_oas3 {
        root.get("components")
            .and_then(|c| c.get("securitySchemes"))
            .and_then(JsonValue::as_object)
    } else {
        root.get("securityDefinitions")
            .and_then(JsonValue::as_object)
    }?;

    for (_, def) in schemes {
        let ty = def
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let scheme = def
            .get("scheme")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if (ty == "http" && scheme == "bearer") || ty == "oauth2" {
            push_env_once(suggested_env, "token", "");
            return Some("bearer".to_owned());
        }
        if ty == "apikey" {
            push_env_once(suggested_env, "api_key", "");
            return Some("apikey".to_owned());
        }
    }
    None
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    }
}
