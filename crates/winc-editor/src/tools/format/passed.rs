//! 把 `{file}` 当成要处理的文件交给工具的命令（`gofmt {file}`、`prettier --write {file}`）。
//!
//! 本机的文件交给这类命令内容相同的临时副本（[`Snapshot`]），原文件不被触碰。工具改写了副本时
//! 结果取自副本，否则取自标准输出；与原内容无关的标准输出是工具打印的处理情况（[`keeps_words`]）。

use std::borrow::Cow;

use super::*;

/// 拆分后的命令 `args` 是否把 `{file}` 当成要处理的文件，见 [`Plan::reads_file_from_disk`]。
pub(super) fn passes_file(args: &[String]) -> bool {
    (1..args.len()).any(|at| is_passed_file(args, at))
}

/// 声明了原地改写的命令只能以副本为准。标准输出可能包含任意长度的进度报告。
pub(super) fn writes_in_place(args: &[String]) -> bool {
    args.iter()
        .enumerate()
        .skip(1)
        .take_while(|(_, arg)| arg.as_str() != "--")
        .any(|(at, arg)| match arg.as_str() {
            "--write" | "--in-place" | "--fix" => true,
            // -w 80 和 -i 2 也常表示宽度或缩进，不能因此丢弃工具的正文输出。
            "-w" | "-i" => args
                .get(at + 1)
                .is_none_or(|next| next == command::FILE || next.starts_with('-')),
            _ => false,
        })
}

/// 第 `at` 个参数（从 1 起）是否为要处理的文件 `{file}`。
pub(super) fn is_passed_file(args: &[String], at: usize) -> bool {
    if args[at] != command::FILE {
        return false;
    }
    let prev = args[at - 1].as_str();
    if !prev.starts_with('-') || prev.contains('=') || args[1..at].iter().any(|arg| arg == "--") {
        return true;
    }
    // 写入开关可能和文件名隔着别的选项。预设中传给标准输入的路径提示仍须保留真名。
    if matches!(
        prev,
        "--stdin-filename"
            | "--stdin-filepath"
            | "--stdin-file-path"
            | "--assume-filename"
            | "--stdinpath"
            | "-filename"
    ) {
        return false;
    }
    // gofmt 和 gofumpt 没有以文件名为值的选项。
    writes_in_place(args)
        || Path::new(&args[0])
            .file_stem()
            .is_some_and(|name| name == "gofmt" || name == "gofumpt")
}

/// 命令处理的临时副本，丢弃时删除。
pub(super) struct Snapshot {
    file: temp::TempFile,
    /// 写进副本的内容。
    before: String,
}

impl Snapshot {
    /// 为 `plan` 创建内容为 `text` 的副本；命令不读磁盘文件，或文件在远端主机上时返回 `None`。
    ///
    /// # Errors
    ///
    /// 临时文件写不进去时返回原因。
    pub fn create(plan: &Plan, text: &str) -> Result<Option<Snapshot>, FormatError> {
        if !passes_file(&plan.args) || winc_backend::is_remote(&plan.file) {
            return Ok(None);
        }
        let file = temp::TempFile::create(plan, text).map_err(|e| temp_file_failed(&e))?;
        let before = text.to_owned();
        Ok(Some(Snapshot { file, before }))
    }

    /// 副本的路径。
    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// 把工具提示 `message` 中副本的文件名换回原文件 `original` 的文件名。
    pub fn restore_name<'a>(&self, message: Cow<'a, str>, original: &Path) -> Cow<'a, str> {
        let names = self.path().file_name().zip(original.file_name());
        match names {
            Some((copy, real)) => message
                .replace(&*copy.to_string_lossy(), &real.to_string_lossy())
                .into(),
            None => message,
        }
    }

    /// 返回工具改写后的副本内容；没有改写时返回 `None`。
    ///
    /// # Errors
    ///
    /// 副本读不出来时返回原因。
    pub fn rewritten(&self, tool: &str) -> Result<Option<Vec<u8>>, FormatError> {
        let after = self.file.read(tool)?;
        Ok((after != self.before.as_bytes()).then_some(after))
    }
}
