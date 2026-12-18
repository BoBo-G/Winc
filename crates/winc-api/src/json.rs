//! 保序 JSON 值、解析、格式化、嵌套路径读写与简易 `JSONPath` 求值。
//!
//! 接口文档中的请求体与响应体必须保留字段声明顺序，且区分整数与浮点数，因此这里使用
//! `Vec<(String, JsonValue)>` 而不是按字典序重排的 `BTreeMap`。

use std::fmt;

/// 保序 JSON 值，区分整数与浮点数。
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    /// `null` 值。
    Null,
    /// 布尔值。
    Bool(bool),
    /// 64 位有符号整数。
    Int(i64),
    /// 双精度浮点数。
    Float(f64),
    /// 字符串。
    String(String),
    /// 数组。
    Array(Vec<JsonValue>),
    /// 保留键顺序的对象。
    Object(Vec<(String, JsonValue)>),
}

/// JSON 解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    /// 出错位置的字节偏移（从 0 起）。
    pub offset: usize,
    /// 错误说明。
    pub message: String,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON 解析失败（偏移 {}）：{}", self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

/// 嵌套参数路径片段，对应 `a.b[].c[0]` 这样的表达式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    /// 对象字段名。
    Key(String),
    /// 任意数组元素（`[]`，写入时落在下标 0）。
    ArrayAny,
    /// 显式数组下标（`[0]`）。
    ArrayIndex(usize),
}

/// 从 JSON 展平出的字段摘要，供参数表联动和响应同步使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlattenedField {
    /// 点号/数组嵌套路径，例如 `Data.VisitId`、`items[].code`。
    pub path: String,
    /// 推断的类型名称，例如 `string`、`integer`、`boolean`、`string[]`、`object`。
    pub param_type: String,
    /// 适合展示在参数表「示例值」列的简洁字符串。
    pub example: String,
    /// 该字段在采样值中是否全部非空（用于初步判断必含/必填）。
    pub non_null: bool,
}

impl JsonValue {
    /// 解析标准 JSON 文本。
    ///
    /// # Errors
    ///
    /// 文本不是合法 JSON 时返回 [`JsonError`]。
    pub fn parse(input: &str) -> Result<Self, JsonError> {
        let mut parser = Parser::new(input, false);
        parser.parse_root()
    }

    /// 宽松解析 JSON / JSONC 文本（允许行注释、块注释与尾逗号）。
    ///
    /// # Errors
    ///
    /// 文本结构不合法时返回 [`JsonError`]。
    pub fn parse_lenient(input: &str) -> Result<Self, JsonError> {
        let mut parser = Parser::new(input, true);
        parser.parse_root()
    }

    /// 序列化为 2 空格缩进的易读 JSON 字符串。
    #[must_use]
    pub fn to_pretty_string(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0);
        out
    }

    /// 序列化为单行紧凑 JSON 字符串。
    #[must_use]
    pub fn to_compact_string(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out);
        out
    }

    /// 作为对象查找指定键的不可变引用。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// 作为对象查找指定键的可变引用。
    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        match self {
            Self::Object(entries) => entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// 若为对象，更新已有键或在末尾插入新键，保留原有字段顺序。
    pub fn set_field(&mut self, key: impl Into<String>, value: Self) {
        let key = key.into();
        if !matches!(self, Self::Object(_)) {
            *self = Self::Object(Vec::new());
        }
        if let Self::Object(entries) = self {
            if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == &key) {
                *slot = value;
            } else {
                entries.push((key, value));
            }
        }
    }

    /// 作为字符串读取引用。
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// 作为布尔值读取。
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// 作为整数读取（若为精确整数浮点也可转换）。
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(n)
                if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 =>
            {
                Some(*n as i64)
            }
            _ => None,
        }
    }

    /// 作为数组读取切片。
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// 作为对象读取键值切片。
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// 是否为 `null`。
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// 按 JSON Pointer（如 `#/components/schemas/Order` 或 `/a/b/0`）定位值。
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&Self> {
        let stripped = pointer.strip_prefix('#').unwrap_or(pointer);
        if stripped.is_empty() || stripped == "/" {
            return Some(self);
        }
        let rest = stripped.strip_prefix('/')?;
        let mut current = self;
        for raw_token in rest.split('/') {
            let token = raw_token.replace("~1", "/").replace("~0", "~");
            match current {
                Self::Object(_) => {
                    current = current.get(&token)?;
                }
                Self::Array(items) => {
                    let index: usize = token.parse().ok()?;
                    current = items.get(index)?;
                }
                _ => return None,
            }
        }
        Some(current)
    }

    /// 按点号/数组路径（如 `dept.id`、`items[].code`、`items[0].qty`）写入值。
    ///
    /// 中间缺失的对象或数组节点会自动补齐，已有其他字段顺序保持不变。
    pub fn set_by_path(&mut self, path: &str, value: Self) {
        let segments = parse_path_segments(path);
        if segments.is_empty() {
            return;
        }
        set_segments(self, &segments, value);
    }

    /// 按点号/数组路径读取值。
    #[must_use]
    pub fn get_by_path(&self, path: &str) -> Option<&Self> {
        let segments = parse_path_segments(path);
        if segments.is_empty() {
            return None;
        }
        let mut current = self;
        for seg in segments {
            match seg {
                PathSegment::Key(key) => current = current.get(&key)?,
                PathSegment::ArrayAny => current = current.as_array()?.first()?,
                PathSegment::ArrayIndex(idx) => current = current.as_array()?.get(idx)?,
            }
        }
        Some(current)
    }

    /// 推断适合接口参数表的类型名。
    #[must_use]
    pub fn type_name(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(_) => "boolean".to_owned(),
            Self::Int(_) => "integer".to_owned(),
            Self::Float(_) => "number".to_owned(),
            Self::String(_) => "string".to_owned(),
            Self::Object(_) => "object".to_owned(),
            Self::Array(items) => {
                if let Some(first) = items.iter().find(|v| !v.is_null()) {
                    match first {
                        Self::String(_) => "string[]".to_owned(),
                        Self::Int(_) => "integer[]".to_owned(),
                        Self::Float(_) => "number[]".to_owned(),
                        Self::Bool(_) => "boolean[]".to_owned(),
                        Self::Object(_) => "object[]".to_owned(),
                        Self::Array(_) => "array".to_owned(),
                        Self::Null => "array".to_owned(),
                    }
                } else {
                    "array".to_owned()
                }
            }
        }
    }

    /// 生成适合填入参数表「示例值」列的简洁字符串。
    #[must_use]
    pub fn to_example_cell(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => format_float(*n),
            Self::String(s) => truncate_example(s, 80),
            Self::Array(_) | Self::Object(_) => truncate_example(&self.to_compact_string(), 80),
        }
    }

    /// 转换为纯标量字符串（用于变量捕获，不额外加引号）。
    #[must_use]
    pub fn to_scalar_string(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => format_float(*n),
            Self::String(s) => s.clone(),
            Self::Array(_) | Self::Object(_) => self.to_compact_string(),
        }
    }

    /// 递归展平 JSON 为参数表字段列表。
    ///
    /// - 嵌套对象展开为 `parent.child`
    /// - 对象数组展开为 `items[].field`（同时合并数组中所有对象的键，避免漏掉后续元素的可选字段）
    /// - 基本类型数组（如 `string[]`）作为叶子节点保留
    /// - `include_containers` 为 `true` 时同时包含对象/对象数组父节点行（适合响应参数文档）
    #[must_use]
    pub fn flatten_fields(&self, include_containers: bool) -> Vec<FlattenedField> {
        let mut out = Vec::new();
        flatten_recursive(self, "", include_containers, &mut out);
        out
    }

    fn write_pretty(&self, out: &mut String, indent: usize) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(n) => out.push_str(&n.to_string()),
            Self::Float(n) => out.push_str(&format_float(*n)),
            Self::String(s) => write_escaped_string(s, out),
            Self::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                let child_indent = indent + 2;
                for (i, item) in items.iter().enumerate() {
                    push_indent(out, child_indent);
                    item.write_pretty(out, child_indent);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                push_indent(out, indent);
                out.push(']');
            }
            Self::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                let child_indent = indent + 2;
                for (i, (key, val)) in entries.iter().enumerate() {
                    push_indent(out, child_indent);
                    write_escaped_string(key, out);
                    out.push_str(": ");
                    val.write_pretty(out, child_indent);
                    if i + 1 < entries.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                push_indent(out, indent);
                out.push('}');
            }
        }
    }

    fn write_compact(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(n) => out.push_str(&n.to_string()),
            Self::Float(n) => out.push_str(&format_float(*n)),
            Self::String(s) => write_escaped_string(s, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_compact(out);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                out.push('{');
                for (i, (key, val)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_escaped_string(key, out);
                    out.push(':');
                    val.write_compact(out);
                }
                out.push('}');
            }
        }
    }
}

/// 解析参数路径表达式，例如 `dept.id`、`items[].code`、`items[0].qty`。
#[must_use]
pub fn parse_path_segments(path: &str) -> Vec<PathSegment> {
    let mut segments = Vec::new();
    let trimmed = path.trim().trim_matches('`');
    if trimmed.is_empty() {
        return segments;
    }
    for part in trimmed.split('.') {
        if part.is_empty() {
            continue;
        }
        let mut rest = part;
        while let Some(open) = rest.find('[') {
            let key = &rest[..open];
            if !key.is_empty() {
                segments.push(PathSegment::Key(key.to_owned()));
            }
            if let Some(close) = rest[open + 1..].find(']') {
                let inside = rest[open + 1..open + 1 + close].trim();
                if inside.is_empty() || inside == "*" {
                    segments.push(PathSegment::ArrayAny);
                } else if let Ok(idx) = inside.parse::<usize>() {
                    segments.push(PathSegment::ArrayIndex(idx));
                } else {
                    let unquoted = inside.trim_matches(['\'', '"']);
                    if !unquoted.is_empty() {
                        segments.push(PathSegment::Key(unquoted.to_owned()));
                    }
                }
                rest = &rest[open + 1 + close + 1..];
            } else {
                // 不完整的括号，当作普通键名处理
                segments.push(PathSegment::Key(rest.to_owned()));
                rest = "";
                break;
            }
        }
        if !rest.is_empty() {
            segments.push(PathSegment::Key(rest.to_owned()));
        }
    }
    segments
}

/// 根据参数表中的类型声明与示例值字符串构造对应的 [`JsonValue`]。
///
/// 当 `param_type` 为空时，如提供了 `existing_hint` 会优先沿用原 JSON 字段的类型。
#[must_use]
pub fn parse_typed_example(
    raw: &str,
    param_type: &str,
    existing_hint: Option<&JsonValue>,
) -> JsonValue {
    let trimmed = strip_md_code(raw.trim());
    let ty = param_type.trim().to_ascii_lowercase();

    // 含变量占位符的按字符串处理（除非明确是 JSON 容器）
    if trimmed.contains("{{") && trimmed.contains("}}") {
        if (ty == "object" || ty == "array" || ty.ends_with("[]"))
            && let Ok(parsed) = JsonValue::parse_lenient(trimmed)
        {
            return parsed;
        }
        return JsonValue::String(trimmed.to_owned());
    }

    if trimmed.eq_ignore_ascii_case("null") && (ty.is_empty() || ty == "null") {
        return JsonValue::Null;
    }

    match ty.as_str() {
        "integer" | "int" | "int32" | "int64" | "long" | "short" | "uint" | "usize" => {
            if let Ok(n) = trimmed.parse::<i64>() {
                return JsonValue::Int(n);
            }
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f.fract() == 0.0
            {
                return JsonValue::Int(f as i64);
            }
            if trimmed.is_empty() {
                return JsonValue::Int(0);
            }
            JsonValue::String(trimmed.to_owned())
        }
        "number" | "float" | "double" | "decimal" => {
            if let Ok(n) = trimmed.parse::<i64>() {
                return JsonValue::Int(n);
            }
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
            {
                return JsonValue::Float(f);
            }
            if trimmed.is_empty() {
                return JsonValue::Float(0.0);
            }
            JsonValue::String(trimmed.to_owned())
        }
        "boolean" | "bool" => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "是" => JsonValue::Bool(true),
            "false" | "0" | "no" | "否" | "" => JsonValue::Bool(false),
            _ => JsonValue::String(trimmed.to_owned()),
        },
        "null" => JsonValue::Null,
        "object" => {
            if let Ok(val @ JsonValue::Object(_)) = JsonValue::parse_lenient(trimmed) {
                return val;
            }
            JsonValue::Object(Vec::new())
        }
        "array" => {
            if let Ok(val @ JsonValue::Array(_)) = JsonValue::parse_lenient(trimmed) {
                return val;
            }
            JsonValue::Array(Vec::new())
        }
        s if s.ends_with("[]") => {
            if let Ok(val @ JsonValue::Array(_)) = JsonValue::parse_lenient(trimmed) {
                return val;
            }
            let inner_ty = s.trim_end_matches("[]");
            if trimmed.is_empty() {
                return JsonValue::Array(Vec::new());
            }
            if inner_ty == "object" {
                return JsonValue::Array(vec![JsonValue::Object(Vec::new())]);
            }
            let items = trimmed
                .split(',')
                .map(|part| parse_typed_example(part.trim(), inner_ty, None))
                .collect();
            JsonValue::Array(items)
        }
        "string" | "str" | "date" | "datetime" | "date-time" | "uuid" | "email" | "uri" => {
            JsonValue::String(unquote_if_json_string(trimmed))
        }
        "" => {
            // 未声明类型时优先参考原 JSON 中该字段的类型
            if let Some(hint) = existing_hint {
                return match hint {
                    JsonValue::Int(_) => parse_typed_example(trimmed, "integer", None),
                    JsonValue::Float(_) => parse_typed_example(trimmed, "number", None),
                    JsonValue::Bool(_) => parse_typed_example(trimmed, "boolean", None),
                    JsonValue::Array(_) => parse_typed_example(trimmed, "array", None),
                    JsonValue::Object(_) => parse_typed_example(trimmed, "object", None),
                    JsonValue::String(_) | JsonValue::Null => {
                        JsonValue::String(unquote_if_json_string(trimmed))
                    }
                };
            }
            // 无类型提示时若字面量明显是 JSON 对象/数组/布尔/整数则转换，否则保持字符串
            if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']')))
                && let Ok(val) = JsonValue::parse_lenient(trimmed)
            {
                return val;
            }
            if trimmed == "true" {
                return JsonValue::Bool(true);
            }
            if trimmed == "false" {
                return JsonValue::Bool(false);
            }
            JsonValue::String(unquote_if_json_string(trimmed))
        }
        _ => JsonValue::String(unquote_if_json_string(trimmed)),
    }
}

/// 在 JSON 值上求值简易 `JSONPath` 表达式（用于 `# @capture var = $.data.token`）。
///
/// 支持 `$`、点号属性 `$.a.b`、数组下标 `$.items[0].id`、引号属性 `$['x-id']` 与 `$["a.b"]`。
#[must_use]
pub fn eval_jsonpath<'a>(root: &'a JsonValue, expr: &str) -> Option<&'a JsonValue> {
    let expr = expr.trim();
    let rest = expr.strip_prefix('$')?;
    if rest.is_empty() {
        return Some(root);
    }
    let mut current = root;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                let key = &rest[start..i];
                if key.is_empty() {
                    return None;
                }
                current = current.get(key)?;
            }
            b'[' => {
                i += 1;
                let start = i;
                let quote = if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"') {
                    Some(bytes[i])
                } else {
                    None
                };
                if let Some(q) = quote {
                    i += 1;
                    let key_start = i;
                    while i < bytes.len() && bytes[i] != q {
                        i += 1;
                    }
                    if i >= bytes.len() {
                        return None;
                    }
                    let key = &rest[key_start..i];
                    i += 1; // 跳过结束引号
                    if i >= bytes.len() || bytes[i] != b']' {
                        return None;
                    }
                    i += 1;
                    current = current.get(key)?;
                } else {
                    while i < bytes.len() && bytes[i] != b']' {
                        i += 1;
                    }
                    if i >= bytes.len() {
                        return None;
                    }
                    let inside = rest[start..i].trim();
                    i += 1;
                    let idx: usize = inside.parse().ok()?;
                    current = current.as_array()?.get(idx)?;
                }
            }
            _ => return None,
        }
    }
    Some(current)
}

fn set_segments(target: &mut JsonValue, segments: &[PathSegment], value: JsonValue) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    match first {
        PathSegment::Key(key) => {
            if !matches!(target, JsonValue::Object(_)) {
                *target = JsonValue::Object(Vec::new());
            }
            if let JsonValue::Object(entries) = target {
                if rest.is_empty() {
                    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
                        *slot = value;
                    } else {
                        entries.push((key.clone(), value));
                    }
                } else {
                    let next_default = default_for_segment(&rest[0]);
                    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
                        set_segments(slot, rest, value);
                    } else {
                        let mut child = next_default;
                        set_segments(&mut child, rest, value);
                        entries.push((key.clone(), child));
                    }
                }
            }
        }
        PathSegment::ArrayAny | PathSegment::ArrayIndex(_) => {
            let idx = match first {
                PathSegment::ArrayIndex(i) => *i,
                PathSegment::ArrayAny => 0,
                PathSegment::Key(_) => unreachable!(),
            };
            if !matches!(target, JsonValue::Array(_)) {
                *target = JsonValue::Array(Vec::new());
            }
            if let JsonValue::Array(items) = target {
                let fill = || rest.first().map_or(JsonValue::Null, default_for_segment);
                while items.len() <= idx {
                    items.push(fill());
                }
                if rest.is_empty() {
                    items[idx] = value;
                } else {
                    set_segments(&mut items[idx], rest, value);
                }
            }
        }
    }
}

fn default_for_segment(seg: &PathSegment) -> JsonValue {
    match seg {
        PathSegment::Key(_) => JsonValue::Object(Vec::new()),
        PathSegment::ArrayAny | PathSegment::ArrayIndex(_) => JsonValue::Array(Vec::new()),
    }
}

fn flatten_recursive(
    value: &JsonValue,
    prefix: &str,
    include_containers: bool,
    out: &mut Vec<FlattenedField>,
) {
    match value {
        JsonValue::Object(entries) => {
            if entries.is_empty() {
                if !prefix.is_empty() {
                    out.push(FlattenedField {
                        path: prefix.to_owned(),
                        param_type: "object".to_owned(),
                        example: "{}".to_owned(),
                        non_null: true,
                    });
                }
                return;
            }
            if include_containers && !prefix.is_empty() {
                out.push(FlattenedField {
                    path: prefix.to_owned(),
                    param_type: "object".to_owned(),
                    example: String::new(),
                    non_null: true,
                });
            }
            for (key, child) in entries {
                let child_path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_recursive(child, &child_path, include_containers, out);
            }
        }
        JsonValue::Array(items) => {
            let has_object = items.iter().any(|v| matches!(v, JsonValue::Object(_)));
            if has_object {
                if include_containers && !prefix.is_empty() {
                    out.push(FlattenedField {
                        path: prefix.to_owned(),
                        param_type: "object[]".to_owned(),
                        example: String::new(),
                        non_null: true,
                    });
                }
                let merged = merge_array_objects(items);
                let arr_prefix = if prefix.is_empty() {
                    "[]".to_owned()
                } else {
                    format!("{prefix}[]")
                };
                for (key, (sample, non_null)) in merged {
                    let child_path = format!("{arr_prefix}.{key}");
                    match &sample {
                        JsonValue::Object(_) | JsonValue::Array(_) => {
                            flatten_recursive(&sample, &child_path, include_containers, out);
                        }
                        _ => {
                            out.push(FlattenedField {
                                path: child_path,
                                param_type: sample.type_name(),
                                example: sample.to_example_cell(),
                                non_null,
                            });
                        }
                    }
                }
            } else if !prefix.is_empty() {
                out.push(FlattenedField {
                    path: prefix.to_owned(),
                    param_type: value.type_name(),
                    example: value.to_example_cell(),
                    non_null: true,
                });
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.push(FlattenedField {
                    path: prefix.to_owned(),
                    param_type: value.type_name(),
                    example: value.to_example_cell(),
                    non_null: !value.is_null(),
                });
            }
        }
    }
}

/// 合并数组中所有对象元素的键，保留首次出现的顺序；如果某键在部分元素中缺失或为 `null`，标记 `non_null = false`。
fn merge_array_objects(items: &[JsonValue]) -> Vec<(String, (JsonValue, bool))> {
    let mut keys: Vec<String> = Vec::new();
    let obj_count = items
        .iter()
        .filter(|v| matches!(v, JsonValue::Object(_)))
        .count();
    for item in items {
        if let JsonValue::Object(entries) = item {
            for (k, _) in entries {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
    }
    let mut result = Vec::with_capacity(keys.len());
    for key in keys {
        let mut sample = JsonValue::Null;
        let mut present_non_null = 0usize;
        for item in items {
            if let Some(val) = item.get(&key)
                && !val.is_null()
            {
                present_non_null += 1;
                if sample.is_null() {
                    sample = val.clone();
                }
            }
        }
        result.push((key, (sample, present_non_null == obj_count)));
    }
    result
}

fn strip_md_code(s: &str) -> &str {
    s.strip_prefix('`')
        .and_then(|inner| inner.strip_suffix('`'))
        .unwrap_or(s)
}

fn unquote_if_json_string(s: &str) -> String {
    if s.len() >= 2
        && s.starts_with('"')
        && s.ends_with('"')
        && let Ok(JsonValue::String(decoded)) = JsonValue::parse(s)
    {
        return decoded;
    }
    s.to_owned()
}

fn format_float(n: f64) -> String {
    if !n.is_finite() {
        return "null".to_owned();
    }
    let s = n.to_string();
    if s == "-0" { "0".to_owned() } else { s }
}

fn truncate_example(s: &str, max_chars: usize) -> String {
    let single_line = s.replace(['\r', '\n'], " ");
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let mut out: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        out.push('…');
        out
    }
}

fn push_indent(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

fn write_escaped_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    lenient: bool,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, lenient: bool) -> Self {
        let pos = if src.starts_with('\u{feff}') { 3 } else { 0 };
        Self {
            src,
            bytes: src.as_bytes(),
            pos,
            lenient,
        }
    }

    fn err(&self, message: impl Into<String>) -> JsonError {
        JsonError {
            offset: self.pos,
            message: message.into(),
        }
    }

    fn parse_root(&mut self) -> Result<JsonValue, JsonError> {
        self.skip_ws();
        let val = self.parse_value()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(self.err("JSON 末尾存在多余字符"));
        }
        Ok(val)
    }

    fn skip_ws(&mut self) {
        loop {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if !self.lenient {
                break;
            }
            if self.bytes[self.pos..].starts_with(b"//") {
                self.pos += 2;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if self.bytes[self.pos..].starts_with(b"/*") {
                self.pos += 2;
                while self.pos + 1 < self.bytes.len()
                    && !(self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/')
                {
                    self.pos += 1;
                }
                if self.pos + 1 < self.bytes.len() {
                    self.pos += 2;
                } else {
                    self.pos = self.bytes.len();
                }
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, JsonError> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", JsonValue::Null),
            Some(b't') => self.parse_literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", JsonValue::Bool(false)),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(self.err(format!("意外字符 `{}`", other as char))),
            None => Err(self.err("意外到达输入末尾")),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, JsonError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(self.err(format!("期望字面量 `{}`", String::from_utf8_lossy(lit))))
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        if self.peek() != Some(b'"') {
            return Err(self.err("期望字符串起始引号"));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err(self.err("字符串转义未结束"));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err(self.err("缺少 UTF-16 低代理项"));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(self.err("无效的 UTF-16 低代理项"));
                            }
                            let combined = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(combined)
                                .ok_or_else(|| self.err("无效的 Unicode 码点"))?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| self.err("无效的 Unicode 码点"))?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(self.err(format!("不支持的转义 `\\{}`", esc as char))),
                }
            } else if b < 0x20 {
                return Err(self.err("字符串中出现未转义的控制字符"));
            } else {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                    && self.bytes[self.pos] >= 0x20
                {
                    self.pos += 1;
                }
                out.push_str(&self.src[start..self.pos]);
            }
        }
        Err(self.err("字符串缺少闭合引号"))
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(self.err("Unicode 转义长度不足 4 位"));
        }
        let slice = &self.src[self.pos..self.pos + 4];
        self.pos += 4;
        u16::from_str_radix(slice, 16).map_err(|_| self.err("无效的十六进制转义"))
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("无效的数字格式")),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("小数点后缺少数字"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("指数部分缺少数字"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let slice = &self.src[start..self.pos];
        if !is_float && let Ok(n) = slice.parse::<i64>() {
            return Ok(JsonValue::Int(n));
        }
        let f: f64 = slice.parse().map_err(|_| self.err("无法解析数字"))?;
        if !f.is_finite() {
            return Err(self.err("数字超出浮点范围"));
        }
        Ok(JsonValue::Float(f))
    }

    fn parse_array(&mut self) -> Result<JsonValue, JsonError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.lenient && self.peek() == Some(b']') {
                        self.pos += 1;
                        return Ok(JsonValue::Array(items));
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.err("数组中期望 `,` 或 `]`")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, JsonError> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("对象键后期望 `:`"));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.lenient && self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Ok(JsonValue::Object(entries));
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(self.err("对象中期望 `,` 或 `}`")),
            }
        }
    }
}
