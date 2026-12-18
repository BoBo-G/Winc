//! 外部接口规范导入与增量合并：支持 `OpenAPI` 3.0/3.1、Swagger 2.0 与 Bruno（`.bru` / `OpenCollection` `.yml`）。

pub mod bruno;
pub mod openapi;

use std::fmt;

use crate::model::{ApiDocument, Endpoint, ParamLocation, ParamRow, ParamTable};
use crate::parser::parse_document;
use crate::patch::render_document_markdown;

pub use bruno::{import_bru_file, import_bruno_dir, import_opencollection_yaml};
pub use openapi::import_openapi;

/// 导入选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOptions {
    /// 是否自动检测敏感凭据（JWT、`sk-...`、`Authorization`、`api-key` 等）并提取到 `suggested_env`。
    pub extract_secrets: bool,
    /// 可选覆盖文档级 `base_url`。
    pub base_url_override: Option<String>,
    /// 可选覆盖文档标题。
    pub title_override: Option<String>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            extract_secrets: true,
            base_url_override: None,
            title_override: None,
        }
    }
}

/// 导入转换结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportResult {
    /// 生成的标准 5 段式 Markdown 接口文档文本。
    pub markdown: String,
    /// 重新解析后的文档模型（各区块均带准确源码字节范围）。
    pub document: ApiDocument,
    /// 建议写入同目录 `.env` 的变量（含自动提取的密钥或环境配置）。
    pub suggested_env: Vec<(String, String)>,
    /// 导入过程中的非致命提示信息（如跳过无法解析的条目）。
    pub warnings: Vec<String>,
}

/// 导入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    /// 错误说明。
    pub message: String,
}

impl ImportError {
    /// 创建导入错误。
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "导入失败：{}", self.message)
    }
}

impl std::error::Error for ImportError {}

/// 重新导入并与已有 `.md` 增量合并的结果报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeReport {
    /// 本次新增的接口标识列表。
    pub added_endpoints: Vec<String>,
    /// 本次匹配并更新的接口标识列表。
    pub updated_endpoints: Vec<String>,
    /// 原文档中保留的手写接口（未出现在新导入规范中）。
    pub preserved_manual_endpoints: Vec<String>,
    /// 合并后的完整 Markdown 文本。
    pub merged_markdown: String,
}

/// 将新导入的 [`ApiDocument`] 增量合并到已有的 Markdown 文档中。
///
/// 合并策略：
/// - 以标准化 `METHOD /path`（`endpoint.id`）为匹配键，其次按标题名匹配
/// - 保留原文档中人工补充的接口概述、参数「说明」、`# @capture` 规则、行内 `@var` 与手写自定义接口
/// - 更新新增或变更的请求/响应字段定义，并追加新接口
#[must_use]
pub fn merge_into_existing_markdown(existing_md: &str, incoming: &ApiDocument) -> MergeReport {
    let existing = parse_document(existing_md);

    let mut merged_doc = existing.clone();
    if merged_doc.frontmatter.doc_type.is_none() {
        merged_doc.frontmatter.doc_type = Some("api".to_owned());
    }
    if merged_doc.frontmatter.base_url.is_none() {
        merged_doc.frontmatter.base_url = incoming.frontmatter.base_url.clone();
    }
    if merged_doc.frontmatter.auth.is_none() {
        merged_doc.frontmatter.auth = incoming.frontmatter.auth.clone();
    }
    if merged_doc.title.is_none() {
        merged_doc.title = incoming.title.clone();
    }
    for (k, v) in &incoming.frontmatter.vars {
        if !merged_doc.frontmatter.vars.iter().any(|(ek, _)| ek == k) {
            merged_doc.frontmatter.vars.push((k.clone(), v.clone()));
        }
    }

    let mut matched_existing = vec![false; merged_doc.endpoints.len()];
    let mut added_endpoints = Vec::new();
    let mut updated_endpoints = Vec::new();

    for inc_ep in &incoming.endpoints {
        let match_idx = merged_doc
            .endpoints
            .iter()
            .enumerate()
            .find(|(idx, old)| {
                !matched_existing[*idx]
                    && (old.id.eq_ignore_ascii_case(&inc_ep.id) || old.name == inc_ep.name)
            })
            .map(|(idx, _)| idx);

        if let Some(idx) = match_idx {
            matched_existing[idx] = true;
            let merged_ep = merge_single_endpoint(&merged_doc.endpoints[idx], inc_ep);
            updated_endpoints.push(merged_ep.id.clone());
            merged_doc.endpoints[idx] = merged_ep;
        } else {
            added_endpoints.push(inc_ep.id.clone());
            merged_doc.endpoints.push(inc_ep.clone());
        }
    }

    let preserved_manual_endpoints: Vec<String> = existing
        .endpoints
        .iter()
        .enumerate()
        .filter(|(idx, _)| !matched_existing.get(*idx).copied().unwrap_or(false))
        .map(|(_, ep)| ep.id.clone())
        .collect();

    let merged_markdown = render_document_markdown(&merged_doc);
    MergeReport {
        added_endpoints,
        updated_endpoints,
        preserved_manual_endpoints,
        merged_markdown,
    }
}

fn merge_single_endpoint(old: &Endpoint, inc: &Endpoint) -> Endpoint {
    let mut out = inc.clone();
    out.heading_level = old.heading_level;
    if !old.description.trim().is_empty() {
        out.description = old.description.clone();
    }

    // 保留原请求块中的 `# @capture`、`@var` 和顶部注释
    if let (Some(old_req), Some(new_req)) = (&old.request, &mut out.request) {
        if new_req.captures.is_empty() {
            new_req.captures = old_req.captures.clone();
        }
        if new_req.inline_vars.is_empty() {
            new_req.inline_vars = old_req.inline_vars.clone();
        }
        if new_req.leading_comments.is_empty() {
            new_req.leading_comments = old_req.leading_comments.clone();
        }
    }

    // 合并请求参数表：保留手写说明，吸纳新字段
    out.request_params = match (&old.request_params, &inc.request_params) {
        (Some(old_t), Some(inc_t)) => Some(merge_param_tables(old_t, inc_t)),
        (Some(old_t), None) => Some(old_t.clone()),
        (None, Some(inc_t)) => Some(inc_t.clone()),
        (None, None) => None,
    };

    // 合并响应参数表：保留手写说明，吸纳新字段
    out.response_params = match (&old.response_params, &inc.response_params) {
        (Some(old_t), Some(inc_t)) => Some(merge_param_tables(old_t, inc_t)),
        (Some(old_t), None) => Some(old_t.clone()),
        (None, Some(inc_t)) => Some(inc_t.clone()),
        (None, None) => None,
    };

    if out.response_example.is_none() {
        out.response_example = old.response_example.clone();
    }

    out
}

fn merge_param_tables(old: &ParamTable, inc: &ParamTable) -> ParamTable {
    let mut merged = inc.clone();
    for new_row in &mut merged.rows {
        if let Some(old_row) = old.rows.iter().find(|r| same_param_identity(r, new_row)) {
            if !old_row.description.trim().is_empty() {
                new_row.description = old_row.description.clone();
            }
            if new_row.example.trim().is_empty() && !old_row.example.trim().is_empty() {
                new_row.example = old_row.example.clone();
            }
            new_row.enabled = old_row.enabled;
        }
    }
    merged
}

fn same_param_identity(a: &ParamRow, b: &ParamRow) -> bool {
    if a.location != ParamLocation::Unknown
        && b.location != ParamLocation::Unknown
        && a.location != b.location
    {
        return false;
    }
    if a.location == ParamLocation::Header || b.location == ParamLocation::Header {
        a.name.eq_ignore_ascii_case(&b.name)
    } else {
        a.name == b.name
    }
}

/// 检测请求头中的硬编码敏感凭据（JWT、`sk-...`、`Authorization`、`api-key` 等），
/// 提取到 `suggested_env` 并返回替换为 `{{var}}` 后的安全头值。
pub(crate) fn sanitize_header_secret(
    name: &str,
    value: &str,
    extract_secrets: bool,
    suggested_env: &mut Vec<(String, String)>,
) -> String {
    let trimmed = value.trim();
    if !extract_secrets || trimmed.is_empty() || trimmed.contains("{{") {
        return trimmed.to_owned();
    }

    let lower = name.to_ascii_lowercase();
    if lower == "authorization" {
        if let Some(bearer) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let token = bearer.trim();
            if !token.is_empty() && !token.contains("{{") {
                push_env_once(suggested_env, "token", token);
                return "Bearer {{token}}".to_owned();
            }
        } else if looks_like_jwt(trimmed) || trimmed.len() >= 24 {
            push_env_once(suggested_env, "authorization", trimmed);
            return "{{authorization}}".to_owned();
        }
    }

    let sensitive_header = matches!(
        lower.as_str(),
        "x-api-key"
            | "api-key"
            | "apikey"
            | "token"
            | "x-token"
            | "access-token"
            | "x-access-token"
            | "appkey"
            | "app-key"
            | "secret"
            | "appsecret"
            | "x-secret"
            | "key"
    );
    let sensitive_value = looks_like_jwt(trimmed)
        || trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("AKIA");

    if sensitive_header || sensitive_value {
        let var_name = sanitize_var_name(&lower);
        push_env_once(suggested_env, &var_name, trimmed);
        return format!("{{{{{var_name}}}}}");
    }

    trimmed.to_owned()
}

pub(crate) fn push_env_once(list: &mut Vec<(String, String)>, key: &str, value: &str) {
    if !list.iter().any(|(k, _)| k == key) {
        list.push((key.to_owned(), value.to_owned()));
    }
}

fn looks_like_jwt(s: &str) -> bool {
    s.starts_with("eyJ") && s.matches('.').count() == 2 && s.len() > 40
}

fn sanitize_var_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "api_key".to_owned()
    } else {
        trimmed.to_owned()
    }
}
