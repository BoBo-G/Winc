//! 格式化命令的拆分、预设参数和占位符展开。命令不经过 shell。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub(in crate::tools) use winc_config::split_tool_command as split;
use winc_i18n::t;

use super::{FormatError, Indent, Plan, Preset, Survey, Task, ToolPlace};

/// 占位符：被格式化文件的完整路径。
pub(super) const FILE: &str = "{file}";
/// 占位符：交给工具就地改写的临时文件，工具的结果从该文件读回。
pub(super) const TEMP_FILE: &str = "{temp-file}";
/// 占位符：文件所属 crate 的 Rust 版次（`edition`）。
pub(super) const RUST_EDITION: &str = "{rust-edition}";

/// 占位符：存放 winc 的目录，见 [`winc_dir`]。
const WINC_DIR: &str = "{winc-dir}";

/// 把 `args` 中的占位符 [`WINC_DIR`] 替换为存放 winc 的目录，程序和参数都可以使用。
///
/// # Errors
///
/// 工具不在本机运行，或无法确定该目录时返回 [`FormatError::Failed`]。
pub(super) fn expand_winc_dir(args: &mut [String], place: &ToolPlace) -> Result<(), FormatError> {
    if !args.iter().any(|arg| arg.contains(WINC_DIR)) {
        return Ok(());
    }
    if *place != ToolPlace::Local {
        return Err(FormatError::Failed(
            t!("format-command-winc-dir-remote").to_owned(),
        ));
    }
    let dir = winc_dir().and_then(|dir| dir.into_os_string().into_string().ok());
    let Some(dir) = dir else {
        return Err(FormatError::Failed(
            t!("format-command-winc-dir-failed").to_owned(),
        ));
    };
    for arg in args {
        *arg = arg.replace(WINC_DIR, &dir);
    }
    Ok(())
}

/// 返回存放 winc 的目录：macOS 上是应用包所在的目录，Linux 上以 AppImage 运行时是该文件所在的
/// 目录，其他情况是可执行文件所在的目录。
///
/// 应用包和 AppImage 更新时整个替换，工具只能放在它们旁边。
fn winc_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    let exe = {
        let exe = winc_config::files::canonicalize(exe).ok()?;
        let bundle = exe.ancestors().nth(3).filter(|bundle| {
            bundle.extension().is_some_and(|e| e == "app")
                && exe
                    .parent()
                    .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
        });
        bundle.map(Path::to_path_buf).unwrap_or(exe)
    };
    #[cfg(target_os = "linux")]
    let exe = match (std::env::var_os("APPDIR"), std::env::var_os("APPIMAGE")) {
        (Some(dir), Some(image)) if exe.starts_with(&dir) => PathBuf::from(image),
        _ => exe,
    };
    exe.parent().map(Path::to_path_buf)
}

/// 展开 `arg` 中的占位符 [`FILE`]、[`TEMP_FILE`] 和 [`RUST_EDITION`]，结果仍是同一个参数。
///
/// 文件路径按 `OsStr` 原样放入（非 UTF-8 的路径也不改变），其中的空格等字符不会把参数拆开。
/// `edition` 为 `None` 时，`{rust-edition}` 展开为 `2021`；`temp` 为 `None` 时 `{temp-file}`
/// 原样保留。
pub(super) fn expand(
    arg: &str,
    file: &Path,
    temp: Option<&Path>,
    edition: Option<&str>,
) -> OsString {
    let mut out = OsString::new();
    let mut rest = arg;

    loop {
        let next = [FILE, TEMP_FILE, RUST_EDITION]
            .into_iter()
            .filter_map(|p| rest.find(p).map(|at| (at, p)))
            .min();
        let Some((at, placeholder)) = next else {
            out.push(rest);
            return out;
        };

        out.push(&rest[..at]);
        match placeholder {
            FILE => out.push(file),
            TEMP_FILE => out.push(temp.map_or(OsStr::new(TEMP_FILE), Path::as_os_str)),
            _ => out.push(edition.unwrap_or("2021")),
        }
        rest = &rest[at + placeholder.len()..];
    }
}

/// 预设向工具传递文档语言的方式。自定义命令、插件和自动修复始终使用原路径。
#[derive(Debug, Clone, Copy)]
pub(super) enum Hint {
    Original,
    BiomeJsonc,
    Extension(&'static str),
    Prettier(Option<&'static str>),
}

impl Plan {
    /// 按实际选中的预设确定参数。尚未确定工具的计划在选定后重新构建。
    pub(super) fn preset_hint(&self, preset: &Preset, survey: Option<&mut Survey>) -> Hint {
        let program = preset.program();
        if preset.task != Task::Format
            || !matches!(
                program,
                "prettier" | "biome" | "oxfmt" | "clang-format" | "fantomas"
            )
        {
            return Hint::Original;
        }
        let native = winc_backend::native_lossy(&self.file);
        let path = Path::new(native.as_ref());
        let ext = path.extension().unwrap_or_default();
        let language = self.language.id;
        let known = self.language.matches_builtin_path(&native);
        // Biome 按文件名识别 tsconfig 和 VS Code 配置。只有其余的 .json 文件需要显式启用 JSONC。
        if program == "biome" && language == "jsonc" && ext.eq_ignore_ascii_case("json") {
            let builtin = known
                && !path.ends_with(".eslintrc.json")
                && !path.parent().is_some_and(|dir| dir.ends_with(".winc"));
            let dir = self.file.parent().unwrap_or(Path::new("/"));
            return if builtin || survey.is_some_and(|s| s.biome_sets_parser(dir)) {
                Hint::Original
            } else {
                Hint::BiomeJsonc
            };
        }
        // 工具看不到编辑器内的文件类型关联，也不一定认识 Winc 内置的配置文件名。
        let needs_hint = !known
            || match language {
                "jsonc" => ext.eq_ignore_ascii_case("winc-project"),
                "json" if program == "biome" => {
                    ext.is_empty() || ext.eq_ignore_ascii_case("geojson")
                }
                "json" => path.ends_with(".eslintrc"),
                "yaml" => path.ends_with(".yamllint"),
                _ => false,
            };
        if program == "prettier" {
            let parser = match language {
                "javascript" => "babel",
                "tsx" => "typescript",
                id => id,
            };
            return Hint::Prettier(needs_hint.then_some(parser));
        }
        if !needs_hint {
            return Hint::Original;
        }
        self.language
            .extensions
            .first()
            .map_or(Hint::Original, |&ext| Hint::Extension(ext))
    }

    /// Markdown 的列表缩进由 Prettier 决定。工具待定时先保留缩进，运行时只传给 Prettier。
    pub fn uses_indent(&self) -> bool {
        self.language.id != "markdown"
            && (matches!(self.hint, Hint::Prettier(_))
                || self.guesses.iter().any(|p| p.program() == "prettier"))
    }

    /// 指定文档的一级缩进 `indent` 和一个 Tab 的宽度 `tab_width`（显示列）。
    pub fn set_indent(&mut self, indent: Indent, tab_width: usize) {
        let size = match indent {
            Indent::Spaces(size) => size,
            Indent::Tabs => tab_width,
        };
        self.indent = Some((indent, size));
    }

    /// 传给预设的解析和缩进选项。Prettier 按原路径匹配项目配置，项目设置优先。
    pub(super) fn append_preset_args(&self, args: &mut Vec<OsString>) {
        match self.hint {
            Hint::BiomeJsonc => {
                args.push("--json-parse-allow-comments=true".into());
                args.push("--json-parse-allow-trailing-commas=true".into());
            }
            Hint::Prettier(parser) => {
                let indent = self.indent.filter(|_| self.uses_indent());
                if parser.is_some() || indent.is_some() {
                    args.push("--config-precedence=file-override".into());
                }
                if let Some(parser) = parser {
                    args.push(format!("--parser={parser}").into());
                }
                if let Some((indent, size)) = indent {
                    let tabs = matches!(indent, Indent::Tabs);
                    args.push(format!("--tab-width={size}").into());
                    args.push(format!("--use-tabs={tabs}").into());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
