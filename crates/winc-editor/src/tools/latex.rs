//! 用本机或已连接远端的 TeX 编译 LaTeX 文档：找程序，判断主文件和引擎，运行编译并读出错误和进度。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::tools::shell::Shell;
use crate::tools::shell::process::{self, Cancel, RunError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 在文件开头多少行内找 `% !TEX` 指令。
pub const MAGIC_LINES: usize = 20;

/// 排版引擎。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    /// `pdflatex`。
    Pdf,
    /// `xelatex`。
    Xe,
    /// `lualatex`。
    Lua,
}

impl Engine {
    /// 引擎的程序名。
    pub fn program(self) -> &'static str {
        match self {
            Engine::Pdf => "pdflatex",
            Engine::Xe => "xelatex",
            Engine::Lua => "lualatex",
        }
    }

    /// 由程序名（`xelatex`、`XeLaTeX`）认出引擎。
    fn named(name: &str) -> Option<Engine> {
        match name.trim().to_ascii_lowercase().as_str() {
            "pdflatex" | "latex" | "pdftex" => Some(Engine::Pdf),
            "xelatex" | "xetex" => Some(Engine::Xe),
            "lualatex" | "luatex" | "lualatexmk" => Some(Engine::Lua),
            _ => None,
        }
    }
}

/// 找到的 TeX 程序。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Toolchain {
    /// `latexmk`。
    Latexmk(PathBuf),
    /// `tectonic`。
    Tectonic(PathBuf),
    /// 只有引擎，按 [`Engine`] 的顺序。
    Engines(Vec<(Engine, PathBuf)>),
}

/// 找不到 TeX 程序的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// 没有装 TeX。
    NotInstalled,
    /// 设置的程序不存在。
    NotFound(String),
}

/// 返回程序路径中的文件名，同时兼容 `/` 和 `\` 分隔符（跨平台识别远端程序）。
pub fn program_name(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    text.rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 按程序路径的文件名识别 TeX 工具链种类。
fn toolchain_from_path(path: PathBuf) -> Toolchain {
    let name = program_name(&path)
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".bat"))
        .unwrap_or(&name);
    if stem.contains("tectonic") {
        Toolchain::Tectonic(path)
    } else if let Some(engine) = Engine::named(stem) {
        Toolchain::Engines(vec![(engine, path)])
    } else {
        Toolchain::Latexmk(path)
    }
}

/// 找本机的 TeX 程序：`program` 是设置的程序名或路径，为空时自动查找。
fn find_local(shell: &Shell, program: Option<&str>) -> Result<Toolchain, Missing> {
    if let Some(text) = program.map(str::trim).filter(|t| !t.is_empty()) {
        let path = locate(shell, text).ok_or_else(|| Missing::NotFound(text.to_owned()))?;
        return Ok(toolchain_from_path(path));
    }
    if let Some(path) = shell.find("latexmk") {
        return Ok(Toolchain::Latexmk(path));
    }
    if let Some(path) = shell.find("tectonic") {
        return Ok(Toolchain::Tectonic(path));
    }
    let engines: Vec<_> = [Engine::Pdf, Engine::Xe, Engine::Lua]
        .into_iter()
        .filter_map(|e| shell.find(e.program()).map(|path| (e, path)))
        .collect();
    if engines.is_empty() {
        return Err(Missing::NotInstalled);
    }
    Ok(Toolchain::Engines(engines))
}

/// 在目录 `dir` 所在主机（本机或已连接的远端）查找 TeX 程序。
///
/// 远端暂时不可达时返回 `None`，调用方不应将它缓存为未安装。设置了含路径分隔符的本机路径时，
/// 在远端忽略它并改按自动发现查找。
pub fn find(
    shell: &Shell,
    program: Option<&str>,
    dir: Option<&Path>,
) -> Option<Result<Toolchain, Missing>> {
    let Some(at) = dir.and_then(winc_backend::locate) else {
        return Some(find_local(shell, program));
    };
    let custom = program.map(str::trim).filter(|t| !t.is_empty());
    if let Some(text) = custom.filter(|t| !t.contains(['/', '\\'])) {
        let found = crate::remote_env::find_programs(&at.target, &[text.to_owned()])?;
        return Some(
            found
                .into_iter()
                .flatten()
                .next()
                .map(toolchain_from_path)
                .ok_or_else(|| Missing::NotFound(text.to_owned())),
        );
    }
    let names = ["latexmk", "tectonic", "pdflatex", "xelatex", "lualatex"].map(str::to_owned);
    let found = crate::remote_env::find_programs(&at.target, &names)?;
    let [latexmk, tectonic, pdflatex, xelatex, lualatex] = found.as_slice() else {
        return None;
    };
    if let Some(path) = latexmk.clone() {
        return Some(Ok(Toolchain::Latexmk(path)));
    }
    if let Some(path) = tectonic.clone() {
        return Some(Ok(Toolchain::Tectonic(path)));
    }
    let engines: Vec<_> = [
        (Engine::Pdf, pdflatex),
        (Engine::Xe, xelatex),
        (Engine::Lua, lualatex),
    ]
    .into_iter()
    .filter_map(|(engine, path)| path.clone().map(|p| (engine, p)))
    .collect();
    if engines.is_empty() {
        return Some(Err(Missing::NotInstalled));
    }
    Some(Ok(Toolchain::Engines(engines)))
}

/// 查找设置的程序 `text`：路径（`~/` 指主目录）或 `PATH` 里的程序名。
fn locate(shell: &Shell, text: &str) -> Option<PathBuf> {
    if !text.contains(['/', '\\']) {
        return shell.find(text);
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let path = match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(text),
    };
    winc_backend::fs::is_file(&path).then_some(path)
}

/// 文件 `path` 是否能由本机或远端已连接的 TeX 编译（排除网络共享与本机设备路径）。
pub fn compiles_here(path: &Path) -> bool {
    match winc_backend::locate(path) {
        Some(at) => !at.path.starts_with(b"/UNC/"),
        None => !path.to_str().is_some_and(winc_backend::names_host),
    }
}

/// 返回文件开头 [`MAGIC_LINES`] 行内 `% !TEX key = 值` 的值。
pub fn magic<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().take(MAGIC_LINES).find_map(|line| {
        let rest = line.trim_start().strip_prefix('%')?.trim_start();
        let rest = rest
            .get(..4)
            .filter(|t| t.eq_ignore_ascii_case("!tex"))
            .map(|_| &rest[4..])?;
        let (name, value) = rest.split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        let name = name.strip_prefix("ts-").unwrap_or(&name);
        (name == key.to_ascii_lowercase())
            .then(|| value.trim())
            .filter(|v| !v.is_empty())
    })
}

/// 返回去掉 `%` 注释后的原文。
fn uncommented(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let bytes = line.as_bytes();
        let cut = (0..bytes.len())
            .find(|&i| {
                bytes[i] == b'%'
                    && bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 0
            })
            .unwrap_or(bytes.len());
        out.push_str(&line[..cut]);
        out.push('\n');
    }
    out
}

/// 返回 `text` 中命令 `\name` 的各个 `{…}` 参数。
fn arguments<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let needle = format!("\\{name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(&needle).map(|i| from + i) {
        let mut rest = &text[at + needle.len()..];
        from = at + needle.len();
        // `\inputenc` 不是 `\input`。
        if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        rest = rest.trim_start();
        while let Some(opt) = rest.strip_prefix('[') {
            rest = opt.split_once(']').map_or("", |(_, r)| r).trim_start();
        }
        if let Some(arg) = rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
            out.push(arg.0);
        }
    }
    out
}

/// 原文是不是一篇完整的文档（有 `\documentclass`）。
fn is_document(text: &str) -> bool {
    !arguments(&uncommented(text), "documentclass").is_empty()
}

/// 按目录 `dir` 解析相对或绝对 TeX 路径，远端路径保持在同一主机上并折叠 `.`、`..`。
fn resolve_tex_path(dir: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.strip_prefix("./").unwrap_or(raw);
    let resolved = crate::host::resolve(dir, trimmed);
    if winc_backend::is_remote(&resolved) {
        resolved
    } else {
        winc_backend::fs::lexical_normalize(&resolved)
    }
}

/// 返回编译 `file` 时的主文件：`% !TEX root`、`file` 自己，或 `candidates` 中引入它的文档。
pub fn root_of(file: &Path, text: &str, candidates: &[(PathBuf, String)]) -> Option<PathBuf> {
    let dir = file.parent().unwrap_or(Path::new(""));
    if let Some(root) = magic(text, "root") {
        let resolved = resolve_tex_path(dir, root);
        return crate::host::same_host(file, &resolved).then_some(resolved);
    }
    if is_document(text) {
        return Some(file.to_path_buf());
    }
    let target = match winc_backend::locate(file) {
        Some(at) => winc_backend::virtual_path(&at.target, &at.path),
        None => winc_backend::fs::lexical_normalize(file),
    };
    candidates
        .iter()
        .filter(|(path, text)| *path != target && is_document(text))
        .find(|(path, text)| {
            let base = path.parent().unwrap_or(Path::new(""));
            let body = uncommented(text);
            ["input", "include", "subfile"]
                .iter()
                .flat_map(|name| arguments(&body, name))
                .any(|arg| {
                    let arg = arg.trim();
                    let with_ext = match Path::new(arg).extension() {
                        Some(_) => std::borrow::Cow::Borrowed(arg),
                        None => std::borrow::Cow::Owned(format!("{arg}.tex")),
                    };
                    resolve_tex_path(base, &with_ext) == target
                })
        })
        .map(|(path, _)| path.clone())
}

/// 返回主文件原文 `text` 要用的引擎。
pub fn engine_of(text: &str) -> Engine {
    if let Some(engine) = magic(text, "program").and_then(Engine::named) {
        return engine;
    }
    let body = uncommented(text);
    let class = arguments(&body, "documentclass");
    let packages = ["usepackage", "RequirePackage"]
        .iter()
        .flat_map(|name| arguments(&body, name))
        .flat_map(|list| list.split(','))
        .map(str::trim);
    let xe = |name: &str| {
        matches!(
            name,
            "ctex" | "xeCJK" | "fontspec" | "unicode-math" | "xltxtra"
        ) || name.starts_with("ctex")
    };
    if class.iter().map(|c| c.trim()).chain(packages).any(xe) {
        Engine::Xe
    } else {
        Engine::Pdf
    }
}

/// 一次编译：运行的程序、参数、工作目录和产物的位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// 编译的主文件。
    pub root: PathBuf,
    /// 运行的程序。
    pub program: PathBuf,
    /// 参数，最后一个是主文件名。
    pub args: Vec<OsString>,
    /// 另外设置的环境变量。
    pub env: Vec<(String, String)>,
    /// 工作目录：主文件所在的目录。
    pub dir: PathBuf,
    /// 编译出的 PDF。
    pub pdf: PathBuf,
    /// 源码与 PDF 位置的对照（`.synctex.gz`）。
    pub synctex: PathBuf,
    /// 编译日志。
    pub log: PathBuf,
}

/// 主文件所在目录中的 `latexmkrc`。
///
/// 该文件是一段 Perl 程序，`latexmk` 启动时执行；它来自项目，未经用户同意不执行。
#[derive(Debug, Clone, Copy)]
pub struct ProjectRc<'a> {
    /// 文件的内容。
    pub text: &'a str,
    /// 用户是否同意过执行这份内容。
    pub run: bool,
}

/// 返回 `latexmkrc` 的内容 `rc` 中 `$pdf_mode` 指定的引擎；没有设置或是其他方式时返回 `None`。
///
/// `latexmk` 的取值：1 为 pdflatex，4 为 lualatex，5 为 xelatex。
fn pdf_mode(rc: &str) -> Option<Engine> {
    let (_, value) = rc.split_once("$pdf_mode")?;
    let value = value.trim_start().strip_prefix('=')?.trim_start();
    match value.chars().next()? {
        '1' => Some(Engine::Pdf),
        '4' => Some(Engine::Lua),
        '5' => Some(Engine::Xe),
        _ => None,
    }
}

/// 取出 `dir` 所在主机的平台类型、相关环境变量及主目录（兼容本机、Unix 远端与 Windows 远端）。
fn rc_env_and_home(dir: &Path) -> (bool, Option<String>, Option<String>, Option<PathBuf>) {
    let Some(at) = winc_backend::locate(dir) else {
        let var = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(|v| v.to_string_lossy().into_owned())
        };
        let home = var("HOME")
            .or_else(|| var("USERPROFILE"))
            .map(PathBuf::from);
        return (
            cfg!(windows),
            var("LATEXMKRCSYS"),
            var("XDG_CONFIG_HOME"),
            home,
        );
    };
    if crate::remote_env::on_windows(&at.target) {
        let env = crate::remote_env::windows_env(dir);
        let var = |key: &str| env.as_ref()?.get(key).filter(|v| !v.is_empty()).cloned();
        let home = var("USERPROFILE")
            .or_else(|| var("HOME"))
            .map(|h| crate::host::resolve(dir, &h));
        return (true, var("LATEXMKRCSYS"), var("XDG_CONFIG_HOME"), home);
    }
    let env = crate::remote_env::tool_env(dir);
    let var = |key: &str| {
        env.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let home = crate::remote_env::home_dir(dir);
    (false, var("LATEXMKRCSYS"), var("XDG_CONFIG_HOME"), home)
}

/// 使 `dir` 所在主机上的 `latexmk` 不读取项目配置，仅保留该主机系统级与用户级 `latexmkrc`。
///
/// 不读取项目配置文件（`-norc`）时这两级也不再读取，因此各取存在的第一个以 `-r` 传给 `latexmk`。
pub fn skip_project_rc(dir: &Path) -> Vec<OsString> {
    const UNIX_SYSTEM_RC_DIRS: &[&str] = &[
        "/etc",
        "/opt/local/share/latexmk",
        "/usr/local/share/latexmk",
        "/usr/local/lib/latexmk",
    ];
    const WINDOWS_SYSTEM_RC_DIRS: &[&str] = &["C:/latexmk"];

    let remote = winc_backend::is_remote(dir);
    let (windows, sys_env, xdg, home) = rc_env_and_home(dir);
    let sys_dirs = if windows {
        WINDOWS_SYSTEM_RC_DIRS
    } else {
        UNIX_SYSTEM_RC_DIRS
    };
    let resolve_file = |raw: &str| {
        if remote {
            crate::host::resolve(dir, raw)
        } else {
            PathBuf::from(raw)
        }
    };
    let system_candidates: Vec<PathBuf> = match sys_env {
        Some(file) => vec![resolve_file(&file)],
        None => ["LatexMk", "latexmkrc"]
            .iter()
            .flat_map(|name| {
                sys_dirs
                    .iter()
                    .map(move |base| resolve_file(&format!("{base}/{name}")))
            })
            .collect(),
    };
    let mut user_candidates = Vec::new();
    if let Some(xdg) = xdg {
        user_candidates.push(winc_backend::join(&resolve_file(&xdg), "latexmk/latexmkrc"));
    } else if let Some(home) = &home {
        user_candidates.push(winc_backend::join(home, ".config/latexmk/latexmkrc"));
    }
    if let Some(home) = &home {
        user_candidates.push(winc_backend::join(home, ".latexmkrc"));
    }
    let all: Vec<&Path> = system_candidates
        .iter()
        .chain(&user_candidates)
        .map(PathBuf::as_path)
        .collect();
    let metas = winc_backend::fs::metadata_many(&all);
    let (sys_metas, user_metas) = metas.split_at(system_candidates.len());
    fn first_file<'a>(
        candidates: &'a [PathBuf],
        stats: &[std::io::Result<winc_backend::fs::Metadata>],
    ) -> Option<&'a PathBuf> {
        candidates
            .iter()
            .zip(stats)
            .find(|(_, meta)| meta.as_ref().is_ok_and(|m| m.is_file()))
            .map(|(file, _)| file)
    }
    let mut args = vec!["-norc".into()];
    for file in [
        first_file(&system_candidates, sys_metas),
        first_file(&user_candidates, user_metas),
    ]
    .into_iter()
    .flatten()
    {
        let arg = if remote {
            OsString::from(crate::host::arg(dir, file))
        } else {
            file.clone().into_os_string()
        };
        args.extend(["-r".into(), arg]);
    }
    args
}

/// 返回编译主文件去扩展名后的基名；远端路径使用未转义的远端文件名。
fn source_stem(path: &Path) -> String {
    if winc_backend::is_remote(path) {
        return match crate::file_name(path) {
            Some(name) => match name.rsplit_once('.') {
                Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
                _ => name.into_owned(),
            },
            None => "main".into(),
        };
    }
    path.file_stem()
        .map_or_else(|| "main".into(), |s| s.to_string_lossy().into_owned())
}

/// 返回编译 `root` 的命令；`rc` 是主文件所在目录中的 `latexmkrc`，没有时为 `None`。
///
/// 用户同意过的 `latexmkrc` 由 `latexmk` 读取，其中设了 `$pdf_mode` 时不指定引擎。没有同意的
/// 不读取（`-norc`），只沿用其中 `$pdf_mode` 选的引擎，系统级和用户自己的配置文件另行传入。
pub fn job(
    tool: &Toolchain,
    root: &Path,
    engine: Engine,
    out: &Path,
    rc: Option<ProjectRc<'_>>,
) -> Job {
    let dir = root.parent().unwrap_or(Path::new("")).to_path_buf();
    // 写成 `./名字`：以 `-` 开头的文件名不会被当作选项。
    // 各平台都用 `/`，TeX 把 `\` 当作命令的开头。
    let name = if winc_backend::is_remote(root) {
        crate::file_name(root)
            .map(|n| OsString::from(format!("./{n}")))
            .unwrap_or_default()
    } else {
        root.file_name()
            .map(|name| {
                let mut path = OsString::from("./");
                path.push(name);
                path
            })
            .unwrap_or_default()
    };
    let stem = source_stem(root);
    let out_arg = crate::host::arg(&dir, out);
    let mut args: Vec<OsString> = Vec::new();
    let program = match tool {
        Toolchain::Latexmk(path) => {
            let chosen = rc.and_then(|rc| pdf_mode(rc.text));
            let reads_rc = rc.is_none_or(|rc| rc.run);
            if !reads_rc {
                args.extend(skip_project_rc(&dir));
            }
            if !(reads_rc && chosen.is_some()) {
                args.push(
                    match chosen.unwrap_or(engine) {
                        Engine::Pdf => "-pdf",
                        Engine::Xe => "-xelatex",
                        Engine::Lua => "-lualatex",
                    }
                    .into(),
                );
            }
            args.extend(
                ["-synctex=1", "-interaction=nonstopmode", "-file-line-error"].map(OsString::from),
            );
            args.push(format!("-outdir={out_arg}").into());
            path.clone()
        }
        Toolchain::Tectonic(path) => {
            // 出错后继续排版并写出 PDF。
            args.extend(
                [
                    "-Z",
                    "continue-on-errors",
                    "--synctex",
                    "--keep-logs",
                    "--outdir",
                ]
                .map(OsString::from),
            );
            args.push(OsString::from(&out_arg));
            path.clone()
        }
        Toolchain::Engines(engines) => {
            // 没有要用的引擎时用装了的第一个。
            let path = engines
                .iter()
                .find(|(e, _)| *e == engine)
                .or_else(|| engines.first())
                .map(|(_, path)| path.clone())
                .unwrap_or_default();
            args.extend(
                ["-synctex=1", "-interaction=nonstopmode", "-file-line-error"].map(OsString::from),
            );
            args.push(format!("-output-directory={out_arg}").into());
            path
        }
    };
    args.push(name);
    Job {
        root: root.to_path_buf(),
        program,
        args,
        env: Vec::new(),
        dir,
        pdf: winc_backend::join(out, &format!("{stem}.pdf")),
        synctex: winc_backend::join(out, &format!("{stem}.synctex.gz")),
        log: winc_backend::join(out, &format!("{stem}.log")),
    }
}

/// 返回主文件 `root` 在缓存目录 `cache` 下的产物目录。
pub fn out_dir(cache: &Path, root: &Path) -> PathBuf {
    // FNV-1a，跨版本稳定。
    let key = winc_backend::native_lossy(root);
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let stem = source_stem(root);
    let base = winc_backend::join(cache, "latex");
    winc_backend::join(&base, &format!("{stem}-{hash:016x}"))
}

/// 编译没有任何输出多久后停下。测试中取 1 秒，要明显长于机器繁忙时启动脚本的时间
/// 和测试脚本两次输出的间隔。
const STALL: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(1)
} else {
    std::time::Duration::from_secs(300)
};
/// 一次编译最长运行的时间。
const COMPILE_LIMIT: std::time::Duration = std::time::Duration::from_secs(3600);

/// 日志里最多读出的错误条数。
const MAX_PROBLEMS: usize = 100;

/// 编译日志中的一条错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// 出错的文件。
    pub file: Option<PathBuf>,
    /// 出错的行（从 1 起）。
    pub line: Option<usize>,
    /// 错误信息。
    pub message: String,
}

/// 一次编译的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// 是否有可以显示的 PDF。
    pub pdf: bool,
    /// 日志中的错误。
    pub problems: Vec<Problem>,
    /// 编译没能完成又读不出错误时的原因。
    pub failure: Option<String>,
}

/// 编译进行到哪一步，从程序的输出读出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// 正在下载宏包文件。
    Download(String),
    /// 第几遍排版。
    Pass(u32),
    /// 排到第几页。
    Page(u32),
}

/// 从编译程序的输出中读进度。
#[derive(Debug, Default)]
struct Reader {
    /// 还没有换行的半行。
    pending: String,
    pass: u32,
}

impl Reader {
    /// 读一段输出，返回其中最后一处进度。
    fn feed(&mut self, chunk: &str) -> Option<Progress> {
        let mut last = None;
        self.pending.push_str(chunk);
        while let Some(end) = self.pending.find(['\n', '\r']) {
            let line: String = self.pending.drain(..=end).collect();
            last = self.line(line.trim()).or(last);
        }
        // 页号继续印在同一行里，不等换行。
        let page = |text: &str| {
            let at = text.rfind('[')?;
            let digits: String = text[at + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok().map(Progress::Page)
        };
        page(chunk).or(last)
    }

    fn line(&mut self, line: &str) -> Option<Progress> {
        if let Some(name) = line.strip_prefix("note: downloading ") {
            return Some(Progress::Download(name.trim().to_owned()));
        }
        if let Some(rest) = line.strip_prefix("Run number ") {
            self.pass = rest.split_whitespace().next()?.parse().ok()?;
            return Some(Progress::Pass(self.pass));
        }
        if line.starts_with("note: Rerunning TeX") {
            self.pass = self.pass.max(1) + 1;
            return Some(Progress::Pass(self.pass));
        }
        None
    }
}

/// 运行编译 `job` 并读出错误，进度交给 `progress`；被 `cancel` 取消时返回 `None`。
pub fn compile(
    shell: &Shell,
    job: &Job,
    cancel: &Cancel,
    progress: impl Fn(Progress) + Send + Sync + 'static,
) -> Option<Compiled> {
    let is_remote = winc_backend::is_remote(&job.dir);
    let before = winc_backend::fs::metadata(&job.pdf).ok();
    if let Some(out) = job.pdf.parent() {
        let _ = winc_backend::fs::create_dir_all(out);
    }
    let mut command = if is_remote {
        let mut command = std::process::Command::new(&job.program);
        for (k, v) in crate::remote_env::tool_env(&job.dir) {
            command.env(k, v);
        }
        command.env("NO_COLOR", "1");
        command
    } else {
        shell.command(&job.program)
    };
    // `tectonic` 的进度和带文件名的错误在标准错误里。
    command
        .args(&job.args)
        .envs(job.env.iter().map(|(name, value)| (name, value)))
        .current_dir(&job.dir)
        .stderr(std::process::Stdio::piped());
    let reader = std::sync::Mutex::new(Reader::default());
    let heard = Arc::new(Mutex::new(std::time::Instant::now()));
    let last = Arc::clone(&heard);
    let watch: process::Watch = Arc::new(move |bytes: &[u8]| {
        if let Ok(mut at) = last.lock() {
            *at = std::time::Instant::now();
        }
        let found = (reader.lock().ok()).and_then(|mut r| r.feed(&String::from_utf8_lossy(bytes)));
        if let Some(found) = found {
            progress(found);
        }
    });
    // 没有输出太久时只停下程序，仍然报告结果。
    let (inner, stalled) = (Cancel::default(), Arc::new(AtomicBool::new(false)));
    // 程序结束时关掉通道，看守线程随即退出。
    let (finished, wake) = std::sync::mpsc::channel::<()>();
    let watchdog = {
        let (outer, inner, stalled) = (cancel.clone(), inner.clone(), Arc::clone(&stalled));
        std::thread::spawn(move || {
            let step = std::time::Duration::from_millis(200);
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = wake.recv_timeout(step) {
                // 先看调用方是否取消：看守线程醒得晚时，取消不会被当作没有输出。
                if outer.is_cancelled() {
                    inner.cancel();
                    return;
                }
                if heard.lock().is_ok_and(|at| at.elapsed() > STALL) {
                    stalled.store(true, Ordering::Relaxed);
                    inner.cancel();
                    return;
                }
            }
        })
    };
    let run = process::run_watched(&mut command, Vec::new(), COMPILE_LIMIT, &inner, Some(watch));
    drop(finished);
    let _ = watchdog.join();
    let output = match run {
        Ok(output) => output,
        // 调用方已取消时不报告结果，即使同时超过了没有输出的上限。
        Err(RunError::Cancelled) if cancel.is_cancelled() || !stalled.load(Ordering::Relaxed) => {
            return None;
        }
        Err(RunError::Cancelled) => {
            let minutes = STALL.as_secs() / 60;
            return Some(Compiled {
                pdf: false,
                problems: Vec::new(),
                failure: Some(winc_i18n::t!("editor-latex-stalled", minutes = minutes)),
            });
        }
        Err(e) => {
            return Some(Compiled {
                pdf: false,
                problems: Vec::new(),
                failure: Some(e.to_string()),
            });
        }
    };
    fn decode(bytes: &[u8], is_remote: bool) -> std::borrow::Cow<'_, str> {
        if is_remote {
            String::from_utf8_lossy(bytes)
        } else {
            winc_backend::local::decode_console_output(bytes)
        }
    }
    let log = winc_backend::fs::read(&job.log).unwrap_or_default();
    let mut problems = problems(&String::from_utf8_lossy(&log), &job.dir);
    // 日志没写文件时取标准错误里的 `error: 文件:行: 信息`。
    let stderr = decode(&output.stderr, is_remote);
    let mut named: Vec<Problem> = Vec::new();
    for found in (stderr.lines())
        .filter_map(|l| l.strip_prefix("error: "))
        .filter_map(|l| file_line_error(l, &job.dir))
    {
        if !named.contains(&found) {
            named.push(found);
        }
    }
    if !named.is_empty() && problems.iter().all(|p| p.file.is_none()) {
        problems = named;
    }
    // 还不知道文件的，是主文件的错误。
    for problem in &mut problems {
        problem.file.get_or_insert_with(|| job.root.clone());
    }
    // 用编译前后元数据对比判断产物是否更新，避免本机与远端时钟偏差误判。
    let after = winc_backend::fs::metadata(&job.pdf).ok();
    let exists = after.as_ref().is_some_and(|m| m.is_file());
    let fresh = exists && after != before;
    // `latexmk` 没有改写 PDF 时，成功即可显示。
    let pdf = exists && (output.status.success() || fresh);
    let failure = (!output.status.success() && problems.is_empty()).then(|| {
        let stdout = decode(&output.stdout, is_remote);
        let last = stderr
            .lines()
            .chain(stdout.lines())
            .rev()
            .find(|l| !l.trim().is_empty());
        last.unwrap_or_default().trim().to_owned()
    });
    Some(Compiled {
        pdf,
        problems,
        failure,
    })
}

/// 读取 `job` 由其他程序写出的产物，不编译。
pub fn read_output(job: &Job) -> Compiled {
    let log = winc_backend::fs::read(&job.log).unwrap_or_default();
    let mut problems = problems(&String::from_utf8_lossy(&log), &job.dir);
    for problem in &mut problems {
        problem.file.get_or_insert_with(|| job.root.clone());
    }
    Compiled {
        pdf: winc_backend::fs::is_file(&job.pdf),
        problems,
        failure: None,
    }
}

/// 读出编译日志 `log` 中的错误，文件按工作目录 `dir` 解析。
pub fn problems(log: &str, dir: &Path) -> Vec<Problem> {
    const WRAP: usize = 79;
    let lines: Vec<&str> = log.lines().collect();
    let joined = |i: usize| {
        let mut text = lines[i].to_owned();
        let mut k = i;
        while lines[k].chars().count() == WRAP && k + 1 < lines.len() {
            k += 1;
            text.push_str(lines[k]);
        }
        text
    };
    let mut out: Vec<Problem> = Vec::new();
    for i in 0..lines.len() {
        let line = joined(i);
        let found = if let Some(rest) = line.strip_prefix("! ") {
            let number = lines[i + 1..].iter().take(12).find_map(|l| {
                l.strip_prefix("l.")?
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse()
                    .ok()
            });
            Some(Problem {
                file: None,
                line: number,
                message: rest.trim().to_owned(),
            })
        } else {
            file_line_error(&line, dir)
        };
        if let Some(problem) = found
            && !out.contains(&problem)
        {
            out.push(problem);
            if out.len() == MAX_PROBLEMS {
                break;
            }
        }
    }
    out
}

/// 读出 `文件:行: 信息` 这样的一行。
fn file_line_error(line: &str, dir: &Path) -> Option<Problem> {
    let (file, rest) = [
        ".tex:", ".sty:", ".cls:", ".ltx:", ".dtx:", ".bib:", ".bbl:",
    ]
    .iter()
    .find_map(|ext| {
        line.find(ext)
            .map(|i| (&line[..i + ext.len() - 1], &line[i + ext.len()..]))
    })?;
    let (number, message) = rest.split_once(": ")?;
    let number: usize = number.parse().ok()?;
    let file = file.trim();
    // `(./main.tex` 是日志里打开文件的记录，不是错误。
    if file.is_empty() || file.starts_with('(') {
        return None;
    }
    Some(Problem {
        file: Some(resolve_tex_path(dir, file)),
        line: Some(number),
        message: message.trim().to_owned(),
    })
}

#[cfg(test)]
mod tests;
