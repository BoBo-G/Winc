//! 环境变量分层解析、内置动态变量、请求模板展开与响应捕获（`# @capture`）。
//!
//! 变量优先级从高到低：
//! 1. 请求块内 / 文档行内 `@var = value`
//! 2. 调试会话中通过 `# @capture` 捕获的运行时变量
//! 3. YAML Frontmatter 中声明的变量（如 `base_url`、`vars`）
//! 4. `.env.<profile>`（如 `.env.dev`、`.env.prod`）
//! 5. `.env`

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{JsonValue, eval_jsonpath};
use crate::model::{
    ApiDocument, CaptureRule, CaptureSource, Endpoint, HttpRequestBlock, LiveResponse,
    ParamLocation, ResolvedRequest, VarDef,
};
use crate::parser::split_url_query;

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 分层环境变量仓库。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvStore {
    /// 当前激活的环境名（例如 `"dev"`、`"prod"`）；`None` 表示仅用基础 `.env`。
    pub active_profile: Option<String>,
    /// 基础 `.env` 中的变量（最低优先级）。
    pub base_env: Vec<(String, String)>,
    /// `.env.<profile>` 中的变量。
    pub profile_env: Vec<(String, String)>,
    /// YAML Frontmatter 中声明的变量。
    pub frontmatter_vars: Vec<(String, String)>,
    /// 调试过程中由 `# @capture` 或界面临时覆写的运行时变量。
    pub runtime_vars: Vec<(String, String)>,
    /// 文档级 `@var = value` 行内变量（最高优先级，仅次于请求块自身 `@var`）。
    pub doc_inline_vars: Vec<(String, String)>,
}

impl EnvStore {
    /// 根据接口文档路径、解析结果与可选环境名加载分层变量。
    ///
    /// 若 `doc_path` 所在目录存在 `.env`（或 Frontmatter 指定的 `env` 文件），自动读取；
    /// 若指定了 `profile`，继续尝试读取同目录下的 `.env.<profile>`。
    #[must_use]
    pub fn load_for_document(
        doc_path: Option<&Path>,
        doc: &ApiDocument,
        profile: Option<&str>,
    ) -> Self {
        let mut store = Self {
            active_profile: profile.map(ToOwned::to_owned),
            ..Self::default()
        };

        if let Some(dir) = doc_path.and_then(Path::parent) {
            let base_file = resolve_env_path(dir, doc.frontmatter.env_file.as_deref());
            if let Ok(content) = fs::read_to_string(&base_file) {
                store.base_env = parse_env_file(&content);
            }
            if let Some(prof) = profile.filter(|p| !p.trim().is_empty()) {
                let profile_file = dir.join(format!(".env.{}", prof.trim()));
                if let Ok(content) = fs::read_to_string(&profile_file) {
                    store.profile_env = parse_env_file(&content);
                }
            }
        }

        store.frontmatter_vars = doc.frontmatter.vars.clone();
        store.doc_inline_vars = doc
            .doc_vars
            .iter()
            .map(|v| (v.name.clone(), v.value.clone()))
            .collect();

        store
    }

    /// 写入或更新一条运行时变量（如 `# @capture` 捕获到的 `token`）。
    pub fn set_runtime(&mut self, name: impl Into<String>, value: impl Into<String>) {
        upsert_kv(&mut self.runtime_vars, name.into(), value.into());
    }

    /// 批量写入响应捕获结果到运行时变量层。
    pub fn apply_captures(&mut self, captured: impl IntoIterator<Item = (String, String)>) {
        for (k, v) in captured {
            self.set_runtime(k, v);
        }
    }

    /// 按优先级查询变量值（含 `$uuid`、`$timestamp` 等内置动态变量）。
    #[must_use]
    pub fn get(&self, name: &str, block_inline: &[VarDef]) -> Option<String> {
        if let Some(dynamic) = eval_builtin_var(name) {
            return Some(dynamic);
        }
        if let Some(v) = block_inline.iter().rev().find(|v| v.name == name) {
            return Some(v.value.clone());
        }
        if let Some((_, v)) = self.doc_inline_vars.iter().rev().find(|(k, _)| k == name) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.runtime_vars.iter().rev().find(|(k, _)| k == name) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.frontmatter_vars.iter().rev().find(|(k, _)| k == name) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.profile_env.iter().rev().find(|(k, _)| k == name) {
            return Some(v.clone());
        }
        if let Some((_, v)) = self.base_env.iter().rev().find(|(k, _)| k == name) {
            return Some(v.clone());
        }
        None
    }

    /// 展开文本中的 `{{var}}` 占位符，返回 `(展开后文本, 未解析的变量名列表)`。
    ///
    /// 最多递归展开 8 轮，支持变量引用其他变量（例如 `base_url=https://{{host}}/api`），同时防止循环引用死循环。
    #[must_use]
    pub fn substitute(&self, text: &str, block_inline: &[VarDef]) -> (String, Vec<String>) {
        let mut current = text.to_owned();
        let mut unresolved: Vec<String> = Vec::new();

        for _ in 0..8 {
            let mut changed = false;
            let mut next = String::with_capacity(current.len());
            let mut rest = current.as_str();
            let mut round_unresolved: Vec<String> = Vec::new();

            while let Some(open) = rest.find("{{") {
                let Some(close) = rest[open + 2..].find("}}") else {
                    break;
                };
                let raw_name = rest[open + 2..open + 2 + close].trim();
                next.push_str(&rest[..open]);
                if let Some(val) = self.get(raw_name, block_inline) {
                    next.push_str(&val);
                    changed = true;
                } else {
                    next.push_str(&rest[open..open + 4 + close]);
                    if !raw_name.is_empty() && !round_unresolved.iter().any(|u| u == raw_name) {
                        round_unresolved.push(raw_name.to_owned());
                    }
                }
                rest = &rest[open + 4 + close..];
            }
            next.push_str(rest);
            current = next;
            unresolved = round_unresolved;
            if !changed {
                break;
            }
        }

        (current, unresolved)
    }

    /// 合并导出所有当前生效的静态变量视图（供调试界面环境变量列表展示）。
    #[must_use]
    pub fn effective_vars(&self) -> Vec<(String, String)> {
        let mut merged = Vec::new();
        for layer in [
            &self.base_env,
            &self.profile_env,
            &self.frontmatter_vars,
            &self.runtime_vars,
            &self.doc_inline_vars,
        ] {
            for (k, v) in layer {
                upsert_kv(&mut merged, k.clone(), v.clone());
            }
        }
        merged
    }
}

/// 扫描目录下可用的 `.env.<profile>` 环境名称列表（按字典序去重）。
///
/// 会自动忽略 `.env.example`、`.env.sample`、`.env.template` 等模板文件。
#[must_use]
pub fn list_env_profiles(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(profile) = name_str.strip_prefix(".env.") {
            let lower = profile.to_ascii_lowercase();
            if profile.is_empty()
                || matches!(lower.as_str(), "example" | "sample" | "template" | "dist")
            {
                continue;
            }
            profiles.push(profile.to_owned());
        }
    }
    profiles.sort();
    profiles.dedup();
    profiles
}

/// 解析 `.env` 文件文本为保序键值对列表。
///
/// 支持 `export KEY=VAL`、单引号原样字符串、双引号转义字符串、`#` 注释与行尾注释。
#[must_use]
pub fn parse_env_file(content: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line = trimmed
            .strip_prefix("export ")
            .map_or(trimmed, str::trim_start);
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            continue;
        }
        let val = parse_env_value(raw_val.trim());
        upsert_kv(&mut vars, key.to_owned(), val);
    }

    vars
}

/// 将键值对渲染为标准 `.env` 文件内容（用于导入提取密钥时落盘）。
#[must_use]
pub fn format_env_entries(entries: &[(String, String)]) -> String {
    let mut lines = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let needs_quote = v.contains([' ', '\t', '#', '"', '\'', '\n']);
        if needs_quote {
            let escaped = v
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            lines.push(format!("{k}=\"{escaped}\""));
        } else {
            lines.push(format!("{k}={v}"));
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// 将单个 [`Endpoint`] 解析为可直接交给 `curl` 发送的 [`ResolvedRequest`]。
///
/// 自动完成：
/// 1. `{{var}}` 分层变量展开
/// 2. 路径参数 `{id}` / `:id` 按请求参数表中的 `path` 示例值替换
/// 3. 文档级默认 `auth`（如 `bearer`）注入
#[must_use]
pub fn resolve_endpoint_request(
    endpoint: &Endpoint,
    default_auth: Option<&str>,
    env: &EnvStore,
) -> Option<ResolvedRequest> {
    let req = endpoint.request.as_ref()?;
    let path_params: Vec<(String, String)> = endpoint
        .request_params
        .as_ref()
        .map(|table| {
            table
                .rows
                .iter()
                .filter(|r| r.enabled && r.location == ParamLocation::Path && !r.example.is_empty())
                .map(|r| (r.name.clone(), r.example.clone()))
                .collect()
        })
        .unwrap_or_default();

    Some(resolve_http_block(req, &path_params, default_auth, env))
}

/// 解析单个 [`HttpRequestBlock`] 为可直接发送的 [`ResolvedRequest`]。
#[must_use]
pub fn resolve_http_block(
    req: &HttpRequestBlock,
    path_params: &[(String, String)],
    default_auth: Option<&str>,
    env: &EnvStore,
) -> ResolvedRequest {
    let mut unresolved: Vec<String> = Vec::new();
    let push_unresolved = |dst: &mut Vec<String>, items: Vec<String>| {
        for item in items {
            if !dst.contains(&item) {
                dst.push(item);
            }
        }
    };

    // 先替换路径参数，再展开 `{{var}}`（路径参数值本身也可能含 `{{var}}`）
    let url_with_paths = apply_path_params(&req.url, path_params);
    let (url, u_url) = env.substitute(&url_with_paths, &req.inline_vars);
    push_unresolved(&mut unresolved, u_url);

    let mut headers = Vec::with_capacity(req.headers.len() + 1);
    for (name, val) in &req.headers {
        let (k, uk) = env.substitute(name, &req.inline_vars);
        let (v, uv) = env.substitute(val, &req.inline_vars);
        push_unresolved(&mut unresolved, uk);
        push_unresolved(&mut unresolved, uv);
        headers.push((k, v));
    }

    // 若文档声明了默认认证且请求未显式覆盖，自动注入对应请求头
    if let Some(auth_kind) = default_auth {
        inject_default_auth(
            auth_kind,
            &mut headers,
            env,
            &req.inline_vars,
            &mut unresolved,
        );
    }

    // 对 `application/x-www-form-urlencoded` 请求体：先还原键值对、展开 `{{var}}`，再按标准百分号编码
    let body = if crate::sync::detect_body_format(req) == crate::sync::BodyFormat::FormUrlEncoded
        && !req.body.trim().is_empty()
    {
        let raw_pairs = crate::sync::parse_form_pairs(&req.body);
        if raw_pairs.is_empty() {
            let (b, u_body) = env.substitute(&req.body, &req.inline_vars);
            push_unresolved(&mut unresolved, u_body);
            b
        } else {
            let mut resolved_pairs = Vec::with_capacity(raw_pairs.len());
            for (k, v) in raw_pairs {
                let (rk, uk) = env.substitute(&k, &req.inline_vars);
                let (rv, uv) = env.substitute(&v, &req.inline_vars);
                push_unresolved(&mut unresolved, uk);
                push_unresolved(&mut unresolved, uv);
                resolved_pairs.push((rk, rv));
            }
            crate::sync::encode_form_body(&resolved_pairs)
        }
    } else {
        let (b, u_body) = env.substitute(&req.body, &req.inline_vars);
        push_unresolved(&mut unresolved, u_body);
        b
    };

    ResolvedRequest {
        method: req.method.clone(),
        url,
        headers,
        body,
        unresolved_vars: unresolved,
    }
}

/// 按请求块中的 `# @capture` 规则从实测 [`LiveResponse`] 提取变量键值对。
#[must_use]
pub fn extract_captures(rules: &[CaptureRule], live: &LiveResponse) -> Vec<(String, String)> {
    if rules.is_empty() {
        return Vec::new();
    }
    let body_text = live.body_text();
    let parsed_json = JsonValue::parse_lenient(&body_text).ok();
    let mut captured = Vec::new();

    for rule in rules {
        let value = match &rule.source {
            CaptureSource::JsonPath(expr) => parsed_json
                .as_ref()
                .and_then(|root| eval_jsonpath(root, expr))
                .map(JsonValue::to_scalar_string),
            CaptureSource::Header(name) => live.header(name).map(ToOwned::to_owned),
            CaptureSource::Status => Some(live.status.to_string()),
            CaptureSource::Body => Some(body_text.clone()),
        };
        if let Some(val) = value {
            upsert_kv(&mut captured, rule.var_name.clone(), val);
        }
    }

    captured
}

fn apply_path_params(url: &str, path_params: &[(String, String)]) -> String {
    if path_params.is_empty() {
        return url.to_owned();
    }
    let (base, query) = split_url_query(url);
    let mut replaced = base.to_owned();

    for (name, value) in path_params {
        // 替换单大括号 `{name}`，避免误伤双大括号 `{{name}}`
        replaced = replace_single_brace_param(&replaced, name, value);
        // 替换 `:name` 路径段
        let colon_target = format!("/{}:{name}", "");
        if replaced.contains(&colon_target) {
            let parts: Vec<String> = replaced
                .split('/')
                .map(|seg| {
                    if seg.strip_prefix(':') == Some(name.as_str()) {
                        value.clone()
                    } else {
                        seg.to_owned()
                    }
                })
                .collect();
            replaced = parts.join("/");
        }
    }

    match query {
        Some(q) => format!("{replaced}?{q}"),
        None => replaced,
    }
}

fn replace_single_brace_param(input: &str, name: &str, value: &str) -> String {
    let needle = format!("{{{name}}}");
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < bytes.len() {
        if input[i..].starts_with("{{")
            && let Some(close) = input[i + 2..].find("}}")
        {
            out.push_str(&input[i..i + 4 + close]);
            i += 4 + close;
            continue;
        }
        if input[i..].starts_with(&needle) {
            out.push_str(value);
            i += needle.len();
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn inject_default_auth(
    auth_kind: &str,
    headers: &mut Vec<(String, String)>,
    env: &EnvStore,
    inline: &[VarDef],
    unresolved: &mut Vec<String>,
) {
    let lower = auth_kind.trim().to_ascii_lowercase();
    match lower.as_str() {
        "bearer" => {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            {
                let (val, unres) = env.substitute("Bearer {{token}}", inline);
                for u in unres {
                    if !unresolved.contains(&u) {
                        unresolved.push(u);
                    }
                }
                headers.push(("Authorization".to_owned(), val));
            }
        }
        "apikey" | "api-key" | "api_key"
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("x-api-key")) =>
        {
            let (val, unres) = env.substitute("{{api_key}}", inline);
            for u in unres {
                if !unresolved.contains(&u) {
                    unresolved.push(u);
                }
            }
            headers.push(("X-API-Key".to_owned(), val));
        }
        _ => {}
    }
}

fn resolve_env_path(dir: &Path, configured: Option<&str>) -> PathBuf {
    match configured.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            let p = Path::new(custom);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                dir.join(p)
            }
        }
        None => dir.join(".env"),
    }
}

fn parse_env_value(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.to_owned();
    }
    // 未加引号时剥离行尾 ` # comment`
    match raw.find(" #") {
        Some(pos) => raw[..pos].trim_end().to_owned(),
        None => raw.to_owned(),
    }
}

fn eval_builtin_var(name: &str) -> Option<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    match name {
        "$uuid" | "$guid" => Some(generate_uuid_v4(now.as_nanos() as u64)),
        "$timestamp" => Some(now.as_secs().to_string()),
        "$timestampMs" => Some(now.as_millis().to_string()),
        "$isoTimestamp" => {
            let (y, m, d, hh, mm, ss) = unix_secs_to_utc(now.as_secs());
            Some(format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z"))
        }
        "$datetime" => {
            let (y, m, d, hh, mm, ss) = unix_secs_to_utc(now.as_secs());
            Some(format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}"))
        }
        "$date" => {
            let (y, m, d, _, _, _) = unix_secs_to_utc(now.as_secs());
            Some(format!("{y:04}-{m:02}-{d:02}"))
        }
        _ => None,
    }
}

fn generate_uuid_v4(nanos: u64) -> String {
    let seq = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let hi = splitmix64(nanos ^ (seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    let lo = splitmix64(nanos.wrapping_add(pid << 32) ^ seq.wrapping_mul(0xbf58_476d_1ce4_e5b9));

    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    // RFC 4122 version 4 & variant 1
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Howard Hinnant 算法：将 Unix 秒数转换为 UTC `(年, 月, 日, 时, 分, 秒)`。
fn unix_secs_to_utc(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = (rem / 3_600) as u32;
    let mm = ((rem % 3_600) / 60) as u32;
    let ss = (rem % 60) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };

    (y, m, d, hh, mm, ss)
}

fn upsert_kv(list: &mut Vec<(String, String)>, key: String, value: String) {
    if let Some((_, slot)) = list.iter_mut().find(|(k, _)| k == &key) {
        *slot = value;
    } else {
        list.push((key, value));
    }
}
