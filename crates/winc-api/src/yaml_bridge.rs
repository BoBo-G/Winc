//! YAML 到保序 [`JsonValue`] 的桥接转换。
//!
//! 供 `OpenAPI` YAML 文档与 Bruno `OpenCollection` `.yml` 文件共用同一套结构化遍历逻辑。

use std::fmt;

use yaml_rust2::{Yaml, YamlLoader};

use crate::json::JsonValue;

/// YAML 解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    /// 错误说明。
    pub message: String,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "YAML 解析失败：{}", self.message)
    }
}

impl std::error::Error for YamlError {}

/// 解析 YAML 文本为保序 [`JsonValue`]（取首个 YAML 文档）。
///
/// # Errors
///
/// YAML 语法错误或内容为空时返回 [`YamlError`]。
pub fn parse_yaml(input: &str) -> Result<JsonValue, YamlError> {
    let docs = YamlLoader::load_from_str(input).map_err(|e| YamlError {
        message: e.to_string(),
    })?;
    let Some(first) = docs.into_iter().next() else {
        return Err(YamlError {
            message: "YAML 文档为空".to_owned(),
        });
    };
    Ok(yaml_to_json(first))
}

/// 自动识别文本是 JSON 还是 YAML 并解析为 [`JsonValue`]。
///
/// # Errors
///
/// 两者均无法解析时返回详细错误说明。
pub fn parse_json_or_yaml(input: &str) -> Result<JsonValue, String> {
    let trimmed = input.trim_start_matches('\u{feff}').trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(v) = JsonValue::parse_lenient(trimmed)
    {
        return Ok(v);
    }
    parse_yaml(input).map_err(|e| e.to_string())
}

fn yaml_to_json(yaml: Yaml) -> JsonValue {
    match yaml {
        Yaml::Null | Yaml::BadValue => JsonValue::Null,
        Yaml::Boolean(b) => JsonValue::Bool(b),
        Yaml::Integer(n) => JsonValue::Int(n),
        Yaml::Real(s) => s
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map_or(JsonValue::String(s), JsonValue::Float),
        Yaml::String(s) => JsonValue::String(s),
        Yaml::Array(items) => JsonValue::Array(items.into_iter().map(yaml_to_json).collect()),
        Yaml::Hash(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (k, v) in map {
                let key = match k {
                    Yaml::String(s) => s,
                    Yaml::Integer(n) => n.to_string(),
                    Yaml::Boolean(b) => b.to_string(),
                    Yaml::Real(s) => s,
                    Yaml::Null => "null".to_owned(),
                    other => yaml_to_json(other).to_compact_string(),
                };
                entries.push((key, yaml_to_json(v)));
            }
            JsonValue::Object(entries)
        }
        Yaml::Alias(_) => JsonValue::Null,
    }
}
