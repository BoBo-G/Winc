//! 直接启动程序的请求共用的参数读取和权限核对：`winc/run` 与 `winc/openTerminal`。

use std::path::Path;

use winc_config::Json;
use winc_config::plugin::{Permission, permits_direct};

use super::host::MAX_ARGS;
use super::messages::Reason;

/// 权限中代表插件所在目录的变量。
const PLUGIN_DIR: &str = "${plugin:dir}";

/// 读取 `params` 中的程序和参数 `argv`：1 到 [`MAX_ARGS`] 个字符串，程序名不为空。
pub(super) fn read(params: &Json, method: &'static str) -> Result<Vec<String>, Reason> {
    let bad = || Reason::BadParams {
        method,
        field: "argv",
    };
    let argv = (params.get("argv").and_then(Json::as_array))
        .filter(|argv| (1..=MAX_ARGS).contains(&argv.len()))
        .ok_or_else(bad)?;
    (argv.iter())
        .map(|arg| arg.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .filter(|argv| !argv[0].is_empty())
        .ok_or_else(bad)
}

/// 已批准的权限 `grants` 是否允许不经 shell 直接启动 `argv`。
///
/// `folder` 为插件所在的目录，权限中的 `${plugin:dir}` 按它展开后逐项比较。程序在远端主机上运行时
/// 为 `None`，含目录变量的权限不授权远端的请求。
pub(super) fn permitted(
    grants: &[Permission],
    argv: &[String],
    windows: bool,
    folder: Option<&Path>,
) -> bool {
    grants.iter().any(|grant| match grant {
        Permission::Invocation { command, args }
            if std::iter::once(command)
                .chain(args)
                .any(|word| word.contains(PLUGIN_DIR)) =>
        {
            folder.is_some_and(|folder| {
                let real = winc_config::files::canonicalize(folder).ok();
                std::iter::once(folder)
                    .chain(real.as_deref())
                    .any(|folder| starts_plugin_file(command, args, argv, windows, folder))
            })
        }
        _ => permits_direct(std::slice::from_ref(grant), &argv[0], &argv[1..], windows),
    })
}

/// `argv` 是否以程序 `command` 和参数 `args` 开头，其中的 `${plugin:dir}` 展开为 `folder`。含目录
/// 变量的项在 Windows 上不区分两种路径分隔符。
fn starts_plugin_file(
    command: &str,
    args: &[String],
    argv: &[String],
    windows: bool,
    folder: &Path,
) -> bool {
    let same = |word: &str, given: &str| {
        if !word.contains(PLUGIN_DIR) {
            return word == given;
        }
        let word = word.replace(PLUGIN_DIR, &folder.to_string_lossy());
        if windows {
            word.replace('/', "\\") == given.replace('/', "\\")
        } else {
            word == given
        }
    };
    let program = if command.contains(PLUGIN_DIR) {
        same(command, &argv[0])
    } else {
        let program = Permission::Program(command.to_owned());
        permits_direct(&[program], &argv[0], &[], windows)
    };
    program
        && argv.len() > args.len()
        && args
            .iter()
            .zip(&argv[1..])
            .all(|(word, given)| same(word, given))
}

/// 含插件目录的权限只授权本机上该目录中的同一文件和相同的开头参数。
#[cfg(test)]
#[test]
fn plugin_folder_grants_cover_only_that_file() {
    let grants = [Permission::Invocation {
        command: "${plugin:dir}/bin/tool".to_owned(),
        args: vec!["serve".to_owned()],
    }];
    let folder = Path::new("/plugins/acme");
    let allowed = |words: &[&str], folder| {
        let argv: Vec<_> = words.iter().map(|&word| word.to_owned()).collect();
        permitted(&grants, &argv, false, folder)
    };
    assert!(allowed(
        &["/plugins/acme/bin/tool", "serve", "-v"],
        Some(folder)
    ));
    for words in [
        &["/plugins/acme/bin/tool"][..],
        &["/plugins/acme/bin/tool", "other"],
        &["/plugins/acme/bin/../../evil/tool", "serve"],
        &["/plugins/evil/bin/tool", "serve"],
        &["tool", "serve"],
    ] {
        assert!(!allowed(words, Some(folder)), "{words:?}");
    }
    assert!(!allowed(&["/plugins/acme/bin/tool", "serve"], None));
}
