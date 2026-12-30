//! 读取进度：后台读文件时累计已读的字节数，界面线程据此显示读了多少；界面线程不再需要结果时
//! （关闭了标签）取消读取。

use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use winc_core::text::LineEnding;

/// 首屏预读的字节上限，远端直接取自已经收到的首块。
pub(super) const PREVIEW_BYTES: usize = 64 << 10;

/// 一次读取的进度，克隆后与读取的线程共享。
#[derive(Debug, Clone, Default)]
pub struct ReadProgress(Arc<Counts>);

#[derive(Debug, Default)]
struct Counts {
    read: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    opening: OnceLock<Box<Opening>>,
}

/// 先发布第一块内的行索引。它只属于这次读取，不参与文档的行数、选择或保存。
#[derive(Debug)]
struct Opening {
    path: Box<Path>,
    prefix: OnceLock<Prefix>,
    invalid: AtomicBool,
}

#[derive(Debug)]
struct Prefix {
    text: Box<str>,
    /// 只允许编辑完整行的正文，最后一个换行符与尚未读取的后文始终留在原文中。
    editable: Option<(usize, LineEnding)>,
}

impl Prefix {
    /// 只保留屏幕开头的有限行。最后一行可以是不完整的长行，不能切开字符或 CRLF。
    fn index(bytes: &[u8]) -> Option<Self> {
        const ROWS: usize = 256;
        let bytes = &bytes[..bytes.len().min(PREVIEW_BYTES)];
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) if e.error_len().is_none() => {
                std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()?
            }
            Err(_) => return None,
        };
        if text.is_empty() || text.contains('\0') {
            return None;
        }
        // 只展示完整行，超长首行仍可只读预览。
        let end = memchr::memchr_iter(b'\n', text.as_bytes())
            .take(ROWS)
            .last()
            .map_or(text.len(), |i| i + 1);
        let text = &text[..end];
        let editable = text.strip_suffix('\n').and_then(|body| {
            let ending = if text.split_once('\n')?.0.ends_with('\r') {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            };
            let body = body.strip_suffix('\r').unwrap_or(body);
            // 行索引只以 LF 分行，Rope 还可能把孤立 CR 和其他分隔符当成换行。
            // 两者的行列映射不一致时只预览。
            (!body.contains(['\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'])
                && memchr::memchr_iter(b'\r', body.as_bytes())
                    .all(|i| body.as_bytes().get(i + 1) == Some(&b'\n')))
            .then_some((body.len(), ending))
        });
        Some(Self {
            text: text.into(),
            editable,
        })
    }
}

impl ReadProgress {
    /// 仅自动识别的普通大文本可以先展示文件头。绑定路径以免标签改名后显示旧内容。
    pub(super) fn enable_prefix(&self, path: &Path) {
        self.0.opening.get_or_init(|| {
            Box::new(Opening {
                path: path.into(),
                prefix: OnceLock::new(),
                invalid: AtomicBool::new(false),
            })
        });
    }

    /// 复用本机索引预读或远端打开时已有的首段，均不含 BOM。
    pub(super) fn index_prefix(&self, bytes: &[u8]) {
        if let Some(opening) = self.0.opening.get()
            && !self.is_cancelled()
            && let Some(prefix) = Prefix::index(bytes)
        {
            let _ = opening.prefix.set(prefix);
        }
    }

    /// 任一分段排除 UTF-8 后，不再展示按它解读的首段，包括随后重新转码的期间。
    pub(super) fn invalidate_prefix(&self) {
        if let Some(opening) = self.0.opening.get() {
            opening.invalid.store(true, Ordering::Relaxed);
        }
    }

    fn prefix(&self, path: &Path) -> Option<&Prefix> {
        let opening = self.0.opening.get()?;
        if opening.path.as_ref() != path
            || self.is_cancelled()
            || opening.invalid.load(Ordering::Relaxed)
        {
            return None;
        }
        opening.prefix.get()
    }

    /// 本次读取中可用于临时编辑的完整行与原始行尾。合入前须再检查有效性和全文对应内容。
    pub fn complete_prefix(&self, path: &Path) -> Option<(&str, LineEnding)> {
        let prefix = self.prefix(path)?;
        let (end, ending) = prefix.editable?;
        Some((&prefix.text[..end], ending))
    }

    /// 全文就绪后逐字符核对原始片段及其后的整段行尾，避免将草稿接到已变化的后文。
    pub fn verified_prefix(&self, doc: &super::Document) -> Option<&str> {
        let path = doc.path.as_deref()?;
        let prefix = self.prefix(path)?;
        let super::Content::Large(large) = doc.text() else {
            return None;
        };
        // 索引完成到事件被接收之间，首段以外的内容也可能已被原地改写或截短。
        if !large.accepts_prefix(path) {
            return None;
        }
        let (end, _) = prefix.editable?;
        let raw = prefix.text.as_ref();
        (doc.text_range(0, raw.chars().count())? == raw).then_some(&raw[..end])
    }

    /// 返回后台已建立行索引的只读开头。最后一行可能未完，不能用于全文操作。
    pub fn first_lines(&self, path: &Path) -> Option<impl Iterator<Item = &str>> {
        let prefix = self.prefix(path)?;
        Some(
            prefix
                .text
                .split_terminator('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line)),
        )
    }

    /// 已读的比例（0 到 1）；还不知道文件大小时为 `None`。
    pub fn fraction(&self) -> Option<f32> {
        let total = self.0.total.load(Ordering::Relaxed);
        let read = self.0.read.load(Ordering::Relaxed);
        (total > 0).then(|| (read as f64 / total as f64).min(1.0) as f32)
    }

    /// 开始读一个 `total` 字节的文件。
    pub fn begin(&self, total: u64) {
        self.0.read.store(0, Ordering::Relaxed);
        self.0.total.store(total, Ordering::Relaxed);
    }

    /// 又读了 `bytes` 个字节。
    pub fn add(&self, bytes: u64) {
        self.0.read.fetch_add(bytes, Ordering::Relaxed);
    }

    /// 取消读取：正在进行的读取随即以错误结束。
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    /// 读取是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }
}

/// 返回读取被取消时的错误。
///
/// 不用 [`io::ErrorKind::Interrupted`]：标准库的读取循环遇到它会重试，读取不会停止。
pub(crate) fn cancelled() -> io::Error {
    io::Error::other("read cancelled")
}

/// 把读到的字节数计入 `progress` 的读取器。
pub(crate) struct Counted<'a, R> {
    pub inner: R,
    pub progress: Option<&'a ReadProgress>,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.is_some_and(ReadProgress::is_cancelled) {
            return Err(cancelled());
        }
        let n = self.inner.read(buf)?;
        if let Some(progress) = self.progress {
            progress.add(n as u64);
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opening(bytes: &[u8]) -> ReadProgress {
        let progress = ReadProgress::default();
        progress.enable_prefix(Path::new("large.txt"));
        progress.index_prefix(bytes);
        progress
    }

    #[test]
    fn editable_prefix_excludes_the_last_line_ending_and_incomplete_tail() {
        let path = Path::new("large.txt");
        let progress = opening("甲\r\n乙\n末行未完".as_bytes());
        assert_eq!(
            progress.first_lines(path).unwrap().collect::<Vec<_>>(),
            ["甲", "乙"]
        );
        let (body, ending) = progress.complete_prefix(path).unwrap();
        assert_eq!(body, "甲\r\n乙");
        assert_eq!(ending.as_str(), "\r\n");
        for text in ["单独的长行", "a\rb\n", "a\u{2028}b\n"] {
            assert!(opening(text.as_bytes()).complete_prefix(path).is_none());
        }
        progress.invalidate_prefix();
        assert!(progress.complete_prefix(path).is_none());
    }

    #[test]
    fn counts_bytes_read_through_it_until_cancelled() {
        let progress = ReadProgress::default();
        assert_eq!(progress.fraction(), None);
        progress.begin(8);
        let mut reader = Counted {
            inner: &b"abcdefgh"[..],
            progress: Some(&progress),
        };
        let mut buf = [0; 6];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(progress.fraction(), Some(0.75));
        let _ = reader.read(&mut buf).unwrap();
        assert_eq!(progress.fraction(), Some(1.0));
        // 取消后的读取报错，不再读下去。
        progress.cancel();
        assert!(reader.read(&mut buf).is_err());
    }
}
