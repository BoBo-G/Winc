//! 合并配置文件中未修改的内容，保留未知设置，按最终内容选择写入权限。

use super::*;
use crate::files::{write_atomic, write_private};
use crate::json;

impl Config {
    /// 序列化为缩进 2 个空格的 JSON，只写出有值的项。
    ///
    /// 各节和各项按固定顺序写出，按严格 JSON 编码，不写注释。
    pub fn to_json(&self) -> String {
        self.render(None, None)
    }

    /// 序列化为缩进 2 个空格的 JSON：各节和各项按 [`SECTIONS`]、[`TOP_LEVEL`] 的顺序写出，只写出
    /// 有值的项。
    ///
    /// `original` 是磁盘上原有配置的顶层对象和上次读入或写出该文件时的 `base`。给出时：
    ///
    /// - 相对 `base` 修改过的项写 `self` 中的值，`self` 中没有值的项不写出。
    /// - 没有修改的项和节按原文件写出，包括读入时报告并忽略的值（例如超出范围的值）。
    /// - 不认识的键原样保留：节内的键写在该节已知的项之后，顶层的键写在最后。
    fn render(
        &self,
        original: Option<(&BTreeMap<String, Json>, &Config)>,
        mut servers: Option<BTreeMap<String, Json>>,
    ) -> String {
        /// 顶层的一项：按固定顺序写出的一节，或单个值。
        enum Entry<'a> {
            Section(&'a str, Vec<(&'a str, Json)>),
            Value(Json),
        }

        let changed = |field: &Field| {
            original.is_none_or(|(_, base)| (field.write)(self) != (field.write)(base))
        };
        // 一项要写出的值：修改过的项取 `self` 中的值，没有修改的项取原文件同一对象（`old`）中的值。
        let value = |field: &Field, old: Option<&BTreeMap<String, Json>>| {
            if changed(field) {
                (field.write)(self)
            } else {
                old?.get(field.key).cloned()
            }
        };
        let root = original.map(|(root, _)| root);
        let mut entries = Vec::new();
        for &(name, fields) in SECTIONS {
            let old = root.and_then(|root| root.get(name));
            if let Some(old) = old.filter(|old| old.as_object().is_none())
                && !fields.iter().any(changed)
            {
                // 原文件中这一节不是对象（读入时已报告并忽略），节内的项也没有修改：原样保留。
                entries.push((name, Entry::Value(old.clone())));
                continue;
            }
            let old = old.and_then(Json::as_object);
            // 没有修改、新位置上也没有的项按从旧位置读入的值写出。
            let moved = |field: &Field| {
                let old = moved_from(root?, name, field.key)?;
                if changed(field) {
                    return None;
                }
                let mut disk = Config::default();
                (field.read)(
                    &mut disk,
                    old,
                    field.key,
                    &mut problem::Pending::default().root(),
                );
                Some((field.write)(&disk).unwrap_or_else(|| old.clone()))
            };
            let mut items: Vec<(&str, Json)> = fields
                .iter()
                .filter_map(|field| {
                    let current = if name == "lsp"
                        && field.key == "servers"
                        && let Some(servers) = servers.take()
                    {
                        (!servers.is_empty()).then_some(Json::Object(servers))
                    } else if name == "plugins" && changed(field) {
                        original.map_or_else(
                            || (field.write)(self),
                            |(_, base)| {
                                plugins::merge(
                                    field,
                                    self,
                                    base,
                                    old.and_then(|old| old.get(field.key)),
                                )
                            },
                        )
                    } else {
                        value(field, old)
                    };
                    Some((field.key, current.or_else(|| moved(field))?))
                })
                .collect();
            if let Some(old) = old {
                let unknown = old
                    .iter()
                    .filter(|(key, _)| find(fields, key).is_none() && !is_moved(name, key));
                items.extend(unknown.map(|(key, value)| (key.as_str(), value.clone())));
            }
            if !items.is_empty() {
                entries.push((name, Entry::Section(name, items)));
            }
        }
        for field in TOP_LEVEL {
            if let Some(value) = value(field, root) {
                entries.push((field.key, Entry::Value(value)));
            }
        }
        if let Some(original) = root {
            let unknown = original.iter().filter(|(key, _)| !is_known(key));
            entries.extend(unknown.map(|(key, value)| (key.as_str(), Entry::Value(value.clone()))));
        }

        let mut out = String::new();
        json::write_object(&mut out, 0, entries, |out, entry, indent| match entry {
            Entry::Section(section, items) => {
                let pairs = items.iter().map(|(key, value)| (*key, (*key, value)));
                json::write_object(out, indent, pairs, |out, (key, v), indent| {
                    edit::write_field(out, section, key, v, indent)
                });
            }
            Entry::Value(value) => value.write_into(out, indent),
        });
        out.push('\n');
        out
    }

    /// 是否写有凭据或可能含凭据的进程环境与服务器选项。
    fn has_credentials(&self) -> bool {
        let command_env = |commands: &BTreeMap<String, Vec<crate::LspCommand>>| {
            commands
                .values()
                .flatten()
                .any(|command| !command.env.is_empty())
        };
        self.ai_api_key.is_some()
            || !self.ai_headers.is_empty()
            || self.network_proxy.is_some()
            || !self.remote_env.is_empty()
            || command_env(&self.lsp_commands)
            || self.lsp_servers.values().any(|server| {
                !server.env.is_empty()
                    || server.settings.is_some()
                    || server.initialization_options.is_some()
            })
            || self
                .remote_hosts
                .values()
                .any(|host| !host.env.is_empty() || command_env(&host.lsp_commands))
    }

    /// 把相对 `base`（上次读入或写出该文件时的配置）修改过的项写入指定文件，目录不存在时先创建。
    ///
    /// 单独修改服务器命令或调试适配器时优先编辑对应的条目，保留注释。需要整份写出且原文件无法解析
    /// 或含有注释时，先原样另存为同目录下的 `config.json.bak`。
    /// Unix 上的备份使用私有权限；最终配置可能含凭据时也采用私有权限。
    ///
    /// # Errors
    ///
    /// 原文件无法读取、命令编辑与磁盘上的修改冲突、备份失败、目录创建失败或写入失败时返回错误。
    /// 命令编辑的冲突可由 [`CommandConflict::of`] 取出。
    pub fn save_to(&self, path: &Path, base: &Config) -> std::io::Result<Saved> {
        let old = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let original_text = std::str::from_utf8(&old)
            .ok()
            .map(|s| if s.trim().is_empty() { "{}\n" } else { s });
        let debug = if let Some(text) = original_text {
            edit::prepare_debug_save(self, base, text)
                .map_err(|e| edit::CommandConflict::wrap(&e, text))?
        } else {
            None
        };
        let (source, base) = match &debug {
            Some((text, updated)) => (Some(text.as_str()), updated),
            None => (original_text, base),
        };
        let root = source.and_then(Json::parse_jsonc);
        let original = root.as_ref().and_then(|(root, _)| root.as_object());
        let comments = root.as_ref().is_some_and(|&(_, comments)| comments);

        let (edited, servers) = if let (Some(root), Some(source), Some(original_text)) =
            (original, source, original_text)
        {
            let edited = if debug.is_some() && base == self {
                Some(source.to_owned())
            } else {
                edit::prepare_command_save(self, base, root, source)
                    .map_err(|e| edit::CommandConflict::wrap(&e, original_text))?
            };
            let servers = if edited.is_none() {
                edit::merge_lsp_server_settings(self, base, root)?
            } else {
                None
            };
            (edited, servers)
        } else {
            (None, None)
        };
        let mut backup = None;
        if edited.is_none() && (original.is_none() || comments) {
            let path = path.with_extension("json.bak");
            write_private(&path, old)?;
            backup = Some(Backup { path, comments });
        }
        let text =
            edited.unwrap_or_else(|| self.render(original.map(|root| (root, base)), servers));
        let config = Config::parse(&text).0;
        if config.has_credentials() {
            write_private(path, text)?;
        } else {
            write_atomic(path, &text)?;
        }
        Ok(Saved { config, backup })
    }
}
