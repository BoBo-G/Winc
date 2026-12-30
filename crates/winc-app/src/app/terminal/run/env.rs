//! 运行配置的环境变量。先为整个计划读取环境文件快照，再询问用户，启动时只用同一份快照。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use winc_backend::fs::{FileAccess, lexical_normalize, path_inside};

use super::{Env, RunEntry, ShellKind, t};

/// 设置环境变量，替换已有的同名变量。Windows 上变量名不区分大小写。
pub(super) fn set_env(env: &mut Env, key: Vec<u8>, value: Vec<u8>, windows: bool) {
    env.retain(|(old, _)| {
        if windows {
            !old.eq_ignore_ascii_case(&key)
        } else {
            *old != key
        }
    });
    env.push((key, value));
}

/// 在 `WSLENV` 中列出 `names`，使 `wsl.exe` 把这些变量传入发行版。`env` 中没有 `WSLENV` 时沿用
/// 本进程的值。
pub(super) fn share_with_wsl(env: &mut Env, names: &[&str]) {
    let at = (env.iter()).position(|(key, _)| key.eq_ignore_ascii_case(b"WSLENV"));
    let mut list = match at {
        Some(at) => env.remove(at).1,
        None => std::env::var("WSLENV").unwrap_or_default().into_bytes(),
    };
    for name in names {
        if !list.is_empty() {
            list.push(b':');
        }
        list.extend_from_slice(name.as_bytes());
        // `u`：只在从 Windows 进入发行版时传递。
        list.extend_from_slice(b"/u");
    }
    env.push((b"WSLENV".to_vec(), list));
}

/// 文件值只用于设置子进程环境。审批记录、终端标题和命令行都不含这些值。
#[derive(PartialEq)]
pub(in crate::app) struct FileEnv {
    pairs: BTreeMap<String, (String, String)>,
    pub(super) approval: String,
}

impl std::fmt::Debug for FileEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileEnv")
    }
}

impl FileEnv {
    pub(super) fn load(entry: &RunEntry, path: &str) -> Result<Self, String> {
        let cwd = entry.working_directory();
        // SSH 的运行配置是整行命令，不能把文件里的值拼进远端命令或交给本机 ssh。
        if winc_backend::is_remote(&entry.folder) || winc_backend::is_remote(&cwd) {
            return Err(t!("terminal-run-env-file-remote", path = path));
        }
        let file = lexical_normalize(&cwd.join(path));
        if !path_inside(&file, &entry.folder) {
            return Err(t!("terminal-run-env-file-outside", path = path));
        }
        // FileAccess 还会验证链接目标和打开的文件身份，避免越过所属项目的边界。
        let access = FileAccess {
            root: Some(&entry.folder),
            limit: 128 * 1024,
            session: None,
            deadline: Instant::now() + Duration::from_secs(5),
            cancelled: &|| false,
        };
        let bytes = access.transfer(&file, None).map_err(|error| {
            t!(
                "terminal-run-env-file-read",
                path = path,
                error = error.to_string()
            )
        })?;
        let source = std::str::from_utf8(&bytes)
            .map_err(|_| t!("terminal-run-env-file-encoding", path = path))?;
        let mut pairs = parse(source).map_err(|line| {
            t!(
                "terminal-run-env-file-invalid",
                path = path,
                line = line.to_string()
            )
        })?;
        // 显式 env 由原有的启动路径传递；文件中被覆盖的项不再传递或展示。
        for (key, _) in &entry.config.env {
            pairs.remove(variable_key(key).as_ref());
        }
        let mut hash = Sha256::new();
        hash.update(entry.config.approval());
        hash.update([0]);
        hash.update(bytes);
        Ok(Self {
            pairs,
            approval: format!("envFile:{:x}", hash.finalize()),
        })
    }

    pub(super) fn summary(&self, path: &str) -> String {
        let mut text = t!("terminal-run-confirm-env-file", path = path);
        if !self.pairs.is_empty() {
            let keys = self.pairs.values().take(6).map(|(key, _)| key.as_str());
            text.push_str(" (");
            text.push_str(&keys.collect::<Vec<_>>().join(", "));
            if self.pairs.len() > 6 {
                text.push_str(", …");
            }
            text.push(')');
        }
        text
    }

    pub(super) fn apply(&self, env: &mut Env, shell: ShellKind) {
        // 文件可能有数千行，按键一次过滤继承的环境，避免逐项扫描反复增长的列表。
        env.retain(|(key, _)| {
            !std::str::from_utf8(key)
                .is_ok_and(|name| self.pairs.contains_key(variable_key(name).as_ref()))
        });
        env.extend(
            self.pairs
                .values()
                .map(|(key, value)| (key.as_bytes().to_vec(), value.as_bytes().to_vec())),
        );
        if shell == ShellKind::Wsl && !self.pairs.is_empty() {
            let names: Vec<_> = self.pairs.values().map(|(key, _)| key.as_str()).collect();
            share_with_wsl(env, &names);
        }
    }
}

fn variable_key(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(name.to_ascii_uppercase())
    } else {
        Cow::Borrowed(name)
    }
}

/// dotenv 只解析单行赋值，不做变量替换和命令展开。错误只报告行号，避免泄露原文。
fn parse(source: &str) -> Result<BTreeMap<String, (String, String)>, usize> {
    let mut pairs = BTreeMap::new();
    for (index, line) in source.trim_start_matches('\u{feff}').lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .unwrap_or(line);
        let (key, value) = line.split_once('=').ok_or(number)?;
        let key = key.trim();
        if key.is_empty()
            || key.as_bytes()[0].is_ascii_digit()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.contains('\0')
        {
            return Err(number);
        }
        let value = parse_value(value.trim()).ok_or(number)?;
        pairs.insert(variable_key(key).into_owned(), (key.to_owned(), value));
    }
    Ok(pairs)
}

fn parse_value(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let Some(quote @ ('\'' | '"')) = chars.next() else {
        let comment = text
            .match_indices('#')
            .find(|(i, _)| *i == 0 || text[..*i].ends_with(char::is_whitespace));
        return Some(
            comment
                .map_or(text, |(i, _)| &text[..i])
                .trim_end()
                .to_owned(),
        );
    };
    let mut value = String::new();
    while let Some(c) = chars.next() {
        if c == quote {
            let rest = chars.as_str().trim_start();
            return (rest.is_empty() || rest.starts_with('#')).then_some(value);
        }
        if c == '\\' && quote == '"' {
            let escaped = match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                escaped @ ('"' | '\\') => escaped,
                other => {
                    value.push('\\');
                    other
                }
            };
            value.push(escaped);
        } else {
            value.push(c);
        }
    }
    None
}
