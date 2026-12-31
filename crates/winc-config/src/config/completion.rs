//! 按解析表和光标所在的对象生成补全，并定位设置搜索结果对应的配置项。

use super::MarkdownView;
use super::fields::{self, PROJECT_SECTIONS, SECTIONS, TOP_LEVEL, hosts, servers};
use crate::plugin::authoring::{
    Completion, CompletionItem,
    complete::{Parent, cursor},
    snippet_literal, tree,
};
use crate::{Json, run};
use winc_i18n::t;

/// 配置文档的种类。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConfigFile {
    /// 用户配置。
    User,
    /// 项目配置。
    Project,
    /// 运行配置。
    Run,
}

#[derive(Clone, Copy)]
pub(super) enum Hint {
    Bool,
    String,
    Number,
    Array,
    Object,
}

impl Hint {
    fn label(self) -> &'static str {
        match self {
            Self::Bool => t!("config-plugin-expect-bool"),
            Self::Number => t!("config-plugin-expect-number"),
            Self::String => t!("config-plugin-expect-string"),
            Self::Array => t!("config-plugin-expect-array"),
            Self::Object => t!("config-plugin-expect-object"),
        }
    }

    fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Bool => &["true", "false"],
            Self::Number => &["0"],
            Self::String => &["\"\""],
            Self::Array => &["[]"],
            Self::Object => &["{}"],
        }
    }
}

fn quote(name: &str) -> String {
    snippet_literal(&Json::String(name.to_owned()).compact())
}

fn literal(choice: &str) -> CompletionItem {
    let insert = match choice {
        "{}" => "{$0}",
        "[]" => "[$0]",
        "\"\"" => "\"$0\"",
        "0" => "${1:0}",
        _ => choice,
    };
    CompletionItem {
        label: choice.into(),
        insert: insert.into(),
        detail: String::new(),
        value: true,
    }
}

fn command_hint(name: &str) -> Hint {
    match name {
        "args" => Hint::Array,
        "env" => Hint::Object,
        _ => Hint::String,
    }
}

impl ConfigFile {
    fn sections(self) -> &'static [(&'static str, &'static [fields::Field])] {
        match self {
            Self::User => SECTIONS,
            Self::Project => PROJECT_SECTIONS,
            Self::Run => &[],
        }
    }

    /// 返回 JSONC 原文中设置项（如 `vim.keys` 或 `theme`）的键名（含引号）的字节范围。
    ///
    /// 未设置时返回所属对象内的空范围，有合适的示例时一同返回。非空文档有语法错误或该节
    /// 不是对象时不定位。耗时随文本长度增长，应在后台线程调用。
    pub fn setting_location(
        self,
        text: &str,
        key: &str,
    ) -> Option<(std::ops::Range<usize>, Option<String>)> {
        let (section, field) = match key.split_once('.') {
            Some((section, name)) => {
                let fields = self.sections().iter().find(|s| s.0 == section)?.1;
                (Some(section), fields::find(fields, name)?)
            }
            None if self == Self::User => (None, fields::find(TOP_LEVEL, key)?),
            None => return None,
        };

        let empty = text.trim().is_empty();
        let (at, inside, comma) = if empty {
            (0, false, false)
        } else {
            // 定位树容许未完成的输入。先检查完整语法，以免在未闭合的对象中提示添加重复键。
            Json::parse_jsonc(text)?;
            let root = tree::parse(text)?;
            let entry = section.map_or(Some(&root), |name| root.get(name));
            let object = entry.unwrap_or(&root);
            let tree::Value::Object(members, true) = &object.value else {
                return None;
            };
            if let Some(member) = entry.and_then(|s| s.member(field.key)) {
                return Some((member.key_start..member.key_end, None));
            }
            (object.start + 1, entry.is_some(), !members.is_empty())
        };

        // 模块未开启时，搜索也可能从配置文件打开普通设置。没有适当的示例时只提示键名。
        let value = match field.hint {
            Hint::Object => "{}",
            Hint::Array => "[]",
            Hint::String if key == "window.color" => r##""#3366cc""##,
            _ => return Some((at..at, None)),
        };
        let mut example = format!(r#""{}": {value}"#, field.key);
        if let Some(section) = section.filter(|_| !inside) {
            example = format!(r#""{section}": {{{example}}}"#);
        }
        if empty {
            example = format!("{{{example}}}");
        } else if comma {
            example.push(',');
        }
        Some((at..at, Some(example)))
    }

    /// 可在设置中搜索的完整配置键。与读写和补全共用字段表，不展开用户定义的名称。
    /// 运行配置另有文档结构，不属于设置。
    pub fn setting_keys(self) -> &'static [String] {
        use std::sync::OnceLock;
        static USER: OnceLock<Vec<String>> = OnceLock::new();
        static PROJECT: OnceLock<Vec<String>> = OnceLock::new();
        let cache = match self {
            Self::User => &USER,
            Self::Project => &PROJECT,
            Self::Run => return &[],
        };
        cache.get_or_init(|| {
            let mut keys = Vec::new();
            for &(section, fields) in self.sections() {
                keys.extend(
                    fields
                        .iter()
                        .map(|field| format!("{section}.{}", field.key)),
                );
            }
            if self == Self::User {
                keys.extend(TOP_LEVEL.iter().map(|field| field.key.to_owned()));
            }
            keys
        })
    }

    /// 按字节偏移返回补全，语言服务器的名称取自 `servers`。
    pub fn complete<'a>(
        self,
        text: &str,
        offset: usize,
        servers: impl Iterator<Item = &'a str>,
    ) -> Option<Completion> {
        let root = tree::parse(text)?;
        let cursor = cursor(&root, text, offset)?;
        let path: Vec<_> = cursor
            .path
            .iter()
            .map(|part| match part {
                Parent::Array => "[]",
                Parent::Member(_, m, _) => m.key.as_str(),
            })
            .collect();
        let path = path.as_slice();
        let sections = self.sections();
        let top = if self == Self::User { TOP_LEVEL } else { &[] };
        let section = |name: &str| sections.iter().find(|(s, _)| *s == name).map(|s| s.1);
        let run = self == Self::Run;
        let project = self == Self::Project;
        if project && path.first().is_some_and(|s| section(s).is_none()) {
            return None;
        }
        let server_fields = if project {
            servers::PROJECT
        } else {
            servers::USER
        };
        let languages = || winc_syntax::languages().iter().map(|l| l.id);
        let command = match path {
            ["remote", "hosts", _, "lspCommands", rest @ ..] | ["lsp", "commands", rest @ ..]
                if self == Self::User =>
            {
                Some(rest)
            }
            _ => None,
        };
        let argument = match command {
            Some([_, "[]", rest @ ..] | [_, rest @ ..]) => Some(rest),
            _ => None,
        };
        let range = cursor.range;
        if let Some((members, skip, colon)) = cursor.object {
            let own = match path {
                ["lsp", "servers", program, "settings"] => servers::section(program),
                _ => None,
            };
            let mut options = Vec::new();
            let keys = match path {
                [] if run => &[run::CONFIGURATIONS, run::DEBUG][..],
                [run::CONFIGURATIONS, "[]"] if run => {
                    options.extend(run::FIELDS.iter().map(|&k| (k, Some(command_hint(k)))));
                    &[]
                }
                [run::DEBUG, "[]"] if run => {
                    let fields = run::DEBUG_FIELDS.iter();
                    options.extend(fields.map(|&k| (k, Some(command_hint(k)))));
                    &[]
                }
                _ if run => return None,
                [] => {
                    options.extend(sections.iter().map(|s| (s.0, Some(Hint::Object))));
                    options.extend(top.iter().map(|f| (f.key, Some(f.hint))));
                    &[]
                }
                [s] => {
                    options.extend(section(s)?.iter().map(|f| (f.key, Some(f.hint))));
                    &[]
                }
                ["lsp", "servers"] => {
                    options.extend(servers.map(|s| (s, Some(Hint::Object))));
                    &[]
                }
                ["lsp", "servers", _] => server_fields,
                ["lsp", "servers", _, "settings"] => {
                    options.push((own.as_deref()?, Some(Hint::Object)));
                    &[]
                }
                _ if command == Some(&[]) => {
                    options.extend(languages().map(|s| (s, None)));
                    &[]
                }
                _ if argument == Some(&[]) => {
                    options.extend(
                        run::SERVER_FIELDS
                            .iter()
                            .map(|&k| (k, Some(command_hint(k)))),
                    );
                    &[]
                }
                ["format", "commands" | "fixCommands"]
                | ["debug", "languages"]
                | ["remote", "hosts", _, "formatCommands"] => {
                    options.extend(languages().map(|s| (s, None)));
                    &[]
                }
                ["remote", "hosts", _] if !project => hosts::FIELDS,
                ["remote", "hosts", _, "forwardPorts", "[]"] if !project => hosts::PORT_FIELDS,
                _ => return None,
            };
            options.extend(keys.iter().map(|&k| (k, None)));
            let items: Vec<_> = options
                .into_iter()
                .filter(|(key, _)| {
                    !members
                        .iter()
                        .enumerate()
                        .any(|(i, m)| Some(i) != skip && m.key == *key)
                })
                .map(|(key, hint)| {
                    let quoted = quote(key);
                    CompletionItem {
                        label: key.into(),
                        detail: hint.map_or("", Hint::label).into(),
                        insert: if colon {
                            quoted
                        } else {
                            format!("{quoted}: $0")
                        },
                        value: false,
                    }
                })
                .collect();
            return (!items.is_empty()).then_some(Completion { range, items });
        }
        let choices: &[&str] = match path {
            [run::CONFIGURATIONS] if run => Hint::Array.choices(),
            [run::CONFIGURATIONS, "[]"] if run => Hint::Object.choices(),
            [run::CONFIGURATIONS, "[]", name] if run && run::FIELDS.contains(name) => {
                command_hint(name).choices()
            }
            [run::CONFIGURATIONS, "[]", "args" | "env", _] if run => Hint::String.choices(),
            _ if run => return None,
            [s] if section(s).is_some() => Hint::Object.choices(),
            [name] => fields::find(top, name)?.hint.choices(),
            ["editor", "defaultLanguage"] => return strings(range, languages()),
            ["markdown", "defaultView"] => {
                return strings(
                    range,
                    MarkdownView::ALL.into_iter().map(MarkdownView::as_str),
                );
            }
            [s, key] => fields::find(section(s)?, key)?.hint.choices(),
            ["lsp", "servers", _] | ["remote", "hosts", _] => Hint::Object.choices(),
            ["remote", "hosts", _, field] if hosts::FIELDS.contains(field) => match *field {
                "forwardPorts" => Hint::Array.choices(),
                "shell" | "serverDir" => Hint::String.choices(),
                "compression" | "watch" => Hint::Bool.choices(),
                _ => Hint::Object.choices(),
            },
            ["remote", "hosts", _, "env", _] | ["terminal", "shells", _] => Hint::String.choices(),
            ["remote", "hosts", _, "forwardPorts", "[]"] => &["{}", "\"\"", "0"],
            ["remote", "hosts", _, "forwardPorts", "[]", "local"] => Hint::Number.choices(),
            ["remote", "hosts", _, "forwardPorts", "[]", "remote"] => &["\"\"", "0"],
            ["lsp", "servers", _, "initializationOptions"] => {
                &["{}", "[]", "\"\"", "true", "false", "0", "null"]
            }
            ["lsp", "servers", _, "commandsOnSave"] if !project => Hint::Array.choices(),
            ["lsp", "servers", _, "env", _] | ["lsp", "servers", _, "commandsOnSave", "[]"]
                if !project =>
            {
                Hint::String.choices()
            }
            ["lsp", "servers", _, key] if server_fields.contains(key) => Hint::Object.choices(),
            ["editor", "extensionLanguages", _] | ["format", "onSaveExclude", "[]"] => {
                return strings(range, languages());
            }
            ["format", "commands" | "fixCommands", _]
            | ["remote", "hosts", _, "formatCommands", _] => &["\"\"", "false"],
            ["debug", "adapters", _] => Hint::String.choices(),
            ["debug", "languages", _] => {
                let adapters = root
                    .get("debug")?
                    .get("adapters")
                    .and_then(tree::Node::members);
                let mut items = Vec::new();
                for entry in adapters.unwrap_or_default() {
                    if super::Config::valid_debug_adapter(&entry.key) {
                        items.push(string(&entry.key));
                    }
                }
                items.extend([literal("\"\""), literal("false")]);
                return Some(Completion { range, items });
            }
            ["plugins", "active", _] => Hint::Bool.choices(),
            _ => match argument? {
                [] if matches!(command, Some([_])) => &["{}", "\"\"", "[]", "false"],
                [] => &["{}", "\"\""],
                ["command"] => return strings(range, servers),
                [name] if run::SERVER_FIELDS.contains(name) => command_hint(name).choices(),
                ["args" | "env", _] => Hint::String.choices(),
                _ => return None,
            },
        };
        Some(Completion {
            range,
            items: choices.iter().map(|s| literal(s)).collect(),
        })
    }
}

fn string(value: &str) -> CompletionItem {
    CompletionItem {
        label: value.into(),
        insert: quote(value),
        detail: String::new(),
        value: true,
    }
}

fn strings<'a>(
    range: std::ops::Range<usize>,
    values: impl Iterator<Item = &'a str>,
) -> Option<Completion> {
    let items: Vec<_> = values.map(string).collect();
    (!items.is_empty()).then_some(Completion { range, items })
}
