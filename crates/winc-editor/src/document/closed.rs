//! 关闭文件后保留的撤销历史：同一个文件再次打开且内容没有变化时接着使用。

use super::*;

/// 撤销历史和原文快照共用的内存上限（字节），超过时先丢弃最早关闭的文件的记录。
///
/// 与单个文档的撤销历史上限相同，取自调参。
const MAX_KEPT_BYTES: usize = 64 << 20;

/// 各个已关闭文件的撤销历史，最近关闭的在后。
#[derive(Default)]
pub(crate) struct ClosedHistories(Vec<ClosedHistory>);

/// 一个已关闭文件的撤销历史，以及关闭时文件的状态，据此判断内容是否变过。
struct ClosedHistory {
    path: PathBuf,
    encoding: Encoding,
    /// 与关闭时的文档共享文本块。时间戳和文件长度相同的文件也可能有不同的内容。
    text: Rope,
    /// 关闭时一次估算快照与撤销历史的占用，淘汰记录时无需再遍历文本块。
    bytes: usize,
    history: History,
    replaced: Vec<replaced::Snapshot>,
}

impl ClosedHistories {
    fn index_of(&self, path: &Path) -> Option<usize> {
        self.0.iter().rposition(|kept| kept.path == path)
    }

    /// 留下即将关闭的 `document` 的撤销历史。
    ///
    /// 没有撤销历史、有未保存的修改、与磁盘上的文件不一致的文档，以及大文件的不保留。
    pub(crate) fn keep(&mut self, document: &mut Document) {
        let (Some(path), Some(rope)) = (&document.path, document.text.rope()) else {
            return;
        };
        if document.history.is_empty()
            || document.is_dirty()
            || document.history.in_provisional()
            || document.disk_mtime.is_none()
            || document.conflict
            || document.deleted_on_disk
        {
            return;
        }
        if let Some(at) = self.index_of(path) {
            self.0.remove(at);
        }
        let bytes = rope.capacity() + document.history.bytes();
        if bytes > MAX_KEPT_BYTES {
            return;
        }
        let mut total = bytes;
        if let Some(last) = self.0.iter().rposition(|kept| {
            total += kept.bytes;
            total > MAX_KEPT_BYTES
        }) {
            self.0.drain(..=last);
        }
        document.history.prepare_reopen();
        self.0.push(ClosedHistory {
            path: path.clone(),
            encoding: document.encoding,
            text: rope.clone(),
            bytes,
            history: std::mem::take(&mut document.history),
            replaced: std::mem::take(&mut document.replaced),
        });
    }

    /// 读取文件时一并核对的原文快照，与历史共用文本块。
    pub(crate) fn snapshot(&self, path: &Path) -> Option<Rope> {
        Some(self.0[self.index_of(path)?].text.clone())
    }

    /// 读入时已核对原文，只需确认是同一份快照。语言关联改变转义显示时再核对转换后的文本。
    pub(crate) fn restore(&mut self, document: &mut Document, read_encoding: Encoding) {
        let Some(at) = document
            .path
            .as_deref()
            .and_then(|path| self.index_of(path))
        else {
            return;
        };
        let kept = self.0.remove(at);
        if document.disk_mtime.is_some()
            && document.encoding == kept.encoding
            && let Some(text) = document.text.rope()
            && (text.is_instance(&kept.text)
                || (read_encoding != document.encoding && text == &kept.text))
        {
            document.history = kept.history;
            document.replaced = kept.replaced;
        }
    }

    /// 文件或目录改名后，移走源路径的记录并丢弃目标路径下被覆盖的旧记录。
    pub(crate) fn rename(&mut self, from: &Path, to: &Path) {
        self.0.retain_mut(|kept| {
            if let Some(path) = crate::rebase(&kept.path, from, to) {
                kept.path = path;
                true
            } else {
                !kept.path.starts_with(to)
            }
        });
    }
}
