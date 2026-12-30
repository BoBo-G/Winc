//! 临时文件：给只能就地改写文件、不会从标准输入读取的工具（Fantomas）使用。
//!
//! 编辑器里的内容写进原文件所在目录的临时文件，工具改写它，结果从该文件读回。
//! 临时文件的扩展名取自传入的路径提示，工具据此识别语言。

#![allow(
    clippy::disallowed_methods,
    reason = "只访问本机：远端主机和发行版内的文件不使用临时文件"
)]

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::{FormatError, MAX_OUTPUT, Plan, command::Hint, temp_file_failed};

/// 已创建的临时文件，丢弃时删除；运行成功、失败、超时和取消都不留下文件。
pub(super) struct TempFile {
    path: PathBuf,
}

impl TempFile {
    /// 按 `plan` 在原文件旁创建临时文件，写入 `text`。
    pub fn create(plan: &Plan, text: &str) -> io::Result<TempFile> {
        Self::create_with(plan, |f| f.write_all(text.as_bytes()))
    }

    /// 按 `plan` 在原文件旁创建临时文件，并通过 `write` 写入内容。
    pub fn create_with(
        plan: &Plan,
        write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> io::Result<TempFile> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = plan.file.parent().unwrap_or(Path::new("."));
        let extension = match plan.hint {
            Hint::Extension(ext) => Some(OsStr::new(ext)),
            _ => plan.file.extension(),
        }
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
        // 副本包含尚未保存的内容。共享目录里也不能让其他用户在写入期间读到它。
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let name = format!(
                ".winc-format-{}-{}{extension}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = dir.join(name);
            match options.open(&path) {
                Ok(mut created) => {
                    let temp = TempFile { path };
                    write(&mut created)?;
                    return Ok(temp);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// 临时文件的路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 普通文档的文件输出和标准输出共用上限。大文档另走流式读取。
    pub fn read(&self, tool: &str) -> Result<Vec<u8>, FormatError> {
        self.read_limited(MAX_OUTPUT).map_err(|e| {
            if e.kind() == io::ErrorKind::FileTooLarge {
                super::output_too_large(tool, MAX_OUTPUT as u64)
            } else {
                temp_file_failed(&e)
            }
        })
    }

    fn read_limited(&self, limit: usize) -> io::Result<Vec<u8>> {
        let mut file = self.open()?;
        let len = file.metadata()?.len();
        if len > limit as u64 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        // 查询长度后文件仍可能增长，读满时再探测一个字节，不能把前缀当成结果。
        let mut bytes = Vec::with_capacity(len as usize);
        Read::by_ref(&mut file)
            .take(limit as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() == limit && file.read(&mut [0])? != 0 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(bytes)
    }

    /// 打开临时文件以流式读取。
    pub fn open(&self) -> io::Result<fs::File> {
        fs::File::open(&self.path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn a_file_result_at_the_limit_is_complete_or_rejected() {
    let dir = crate::test_util::scratch("format-output-limit");
    let plan = Plan::new(
        winc_syntax::find("python").unwrap(),
        &dir.join("a.py"),
        Some(&dir),
        Some("./fmt"),
    )
    .unwrap();
    let file = TempFile::create(&plan, "a\nb\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = file.open().unwrap().metadata().unwrap().permissions();
        assert_eq!(permissions.mode() & 0o077, 0);
    }
    assert_eq!(file.read_limited(4).unwrap(), b"a\nb\n");
    assert_eq!(
        file.read_limited(3).unwrap_err().kind(),
        io::ErrorKind::FileTooLarge
    );
}
