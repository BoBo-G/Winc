//! 十六进制视图：按需从磁盘读文件的字节，每行 [`ROW`] 个；选中一段字节，复制成十六进制或文字。
//!
//! 只读，文件不读进内存：绘制时只取看得见的几行，按块读取并缓存最近用过的几块，文件多大都能
//! 滚动。文件被其他程序修改后按新的文件信息作废缓存（[`HexView::refresh`]），下次读取时重新
//! 打开文件。
//!
//! 远端的文件按块在后台取回（见 `fetch`），缺的块先空着，取回后重绘；选中的字节在后台读取后
//! 复制（[`HexView::fetch_bytes`]）。

mod fetch;
mod page;
pub use fetch::CopyVersion;
pub use page::TextPage;

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use winc_backend::fs::{Handle, Metadata, Stamp};
use winc_backend::remote::Session;
use winc_i18n::t;

/// 每行的字节数。
pub const ROW: u64 = 16;
/// 一次从磁盘读的字节数（64 KiB）。
const BLOCK: u64 = 64 << 10;
/// 缓存的块数，合计 4 MiB。
const KEPT: usize = 64;
/// 一次最多复制的字节数（16 MiB），与按文本打开的大文件的界限相同。
pub const COPY_LIMIT: u64 = crate::LARGE_FILE;

/// 一个文件的十六进制视图：文件的大小、读过的块和选中的字节。
pub struct HexView {
    path: PathBuf,
    /// 打开的本机文件；文件变化后清掉，下次读取时重新打开。
    file: RefCell<Option<Handle>>,
    /// 远端的文件：按块在后台取回，不用 `file`。本机的文件为 `None`。
    remote: Option<fetch::Fetcher>,
    pager: Option<page::Pager>,
    size: u64,
    mtime: Option<Stamp>,
    /// 读过的块：（块号，内容），最近用过的在后。
    blocks: RefCell<Vec<(u64, Vec<u8>)>>,
    /// 选区开始的字节；与 `head` 相同时只选中这一个字节。
    pub anchor: u64,
    /// 光标所在的字节。
    pub head: u64,
    /// 打开文件失败的原因。
    pub error: Option<String>,
}

impl std::fmt::Debug for HexView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HexView")
            .field("size", &self.size)
            .field("anchor", &self.anchor)
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

impl HexView {
    /// 打开文件 `path`（会访问磁盘，在后台线程上调用）；失败时视图为空，原因记在 `error` 里。
    pub fn open(path: &Path) -> HexView {
        let mut view = HexView {
            path: path.to_path_buf(),
            file: RefCell::default(),
            remote: None,
            pager: None,
            size: 0,
            mtime: None,
            blocks: RefCell::default(),
            anchor: 0,
            head: 0,
            error: None,
        };
        // 在读取文件信息前记下连接，重连后必须从新会话重新打开。
        let remote = winc_backend::locate(path).map(|at| Session::capture(&at.target));
        match winc_backend::fs::open_for_ranges(path) {
            Ok(opened) => {
                let metadata = opened.metadata;
                match remote {
                    Some(Some(session)) if session.current() => {
                        view.remote = Some(fetch::Fetcher::new(session, path.to_owned(), metadata));
                    }
                    Some(_) => {
                        view.error = Some(t!("hex-session-changed").to_owned());
                        return view;
                    }
                    None => *view.file.get_mut() = Some(opened.into_handle()),
                }
                (view.size, view.mtime) = (metadata.len, metadata.modified);
            }
            Err(e) => view.error = Some(e.to_string()),
        }
        view
    }

    /// 打开失败或后台读取停下时给出原因。
    pub fn failure(&self) -> Option<String> {
        self.error
            .clone()
            .or_else(|| self.remote.as_ref()?.error())
            .or_else(|| self.page_error())
    }

    /// 文件变成了 `metadata` 所示的样子：清空读过的块，下次读取时重新打开文件（远端的文件重新
    /// 在后台取回）；选区收到新的大小以内。不访问磁盘。
    pub fn refresh(&mut self, metadata: &Metadata) {
        // 远端打开失败时没有后台读取器，只能重试打开，不能退到界面线程按本机文件读取。
        if self.remote.is_none() && winc_backend::is_remote(&self.path) {
            return;
        }
        self.blocks.get_mut().clear();
        *self.file.get_mut() = None;
        if let Some(remote) = &self.remote {
            remote.reset(*metadata);
        }
        (self.size, self.mtime) = (metadata.len, metadata.modified);
        self.error = None;
        let last = self.size.saturating_sub(1);
        (self.anchor, self.head) = (self.anchor.min(last), self.head.min(last));
        if self.paged() {
            self.show_page(self.head);
        }
    }

    /// 文件信息是否变化。远端还要识别长度和修改时间都没变的文件替换。
    pub fn outdated(&self, metadata: &Metadata) -> bool {
        match &self.remote {
            Some(remote) => remote.outdated(metadata),
            None => {
                (self.error.is_none() || !winc_backend::is_remote(&self.path))
                    && (metadata.len != self.size || metadata.modified != self.mtime)
            }
        }
    }

    /// 文件的大小（字节）。
    pub fn size(&self) -> u64 {
        self.size
    }

    /// 行数：每行 [`ROW`] 个字节，空文件也有一行。
    pub fn rows(&self) -> usize {
        if self.paged() {
            return self.page().map_or(1, TextPage::rows);
        }
        usize::try_from(self.size.div_ceil(ROW))
            .unwrap_or(usize::MAX)
            .max(1)
    }

    /// 块取回后调用 `wake`（在后台线程上），界面线程据此重绘；只用于远端的文件。
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        if let Some(remote) = &self.remote {
            remote.set_wake(std::sync::Arc::new(wake));
        }
    }

    /// 移入窗口时保留缓存，后续请求按新窗口排队。旧重绘回调失效，接收方重新调用 [`Self::set_wake`]。
    pub fn move_to_window(&self, window: u32) {
        if let Some(remote) = &self.remote {
            remote.move_to_window(window);
        }
    }

    /// 从 `start` 起最多 `len` 个字节，到文件末尾为止；读取失败时只有已读到的部分。
    ///
    /// 远端的文件只给出已取回的部分，缺的块交给后台读取，取回后调用 [`HexView::set_wake`] 设置
    /// 的回调。
    pub fn bytes(&self, start: u64, len: u64) -> Vec<u8> {
        if let Some(remote) = &self.remote {
            let Some(arrived) = remote.take_arrived() else {
                self.blocks.borrow_mut().clear();
                return Vec::new();
            };
            for (index, data) in arrived {
                self.keep(index, data);
            }
        }
        let end = start.saturating_add(len).min(self.size);
        let len = end.saturating_sub(start);
        let capacity = if self.remote.is_some() {
            len.min(BLOCK)
        } else {
            len
        };
        let mut out = Vec::with_capacity(capacity as usize);
        let mut at = start;
        while at < end {
            let index = at / BLOCK;
            let took = self.with_block(index, |block| {
                let from = (at - index * BLOCK) as usize;
                let to = ((end - index * BLOCK) as usize).min(block.len());
                out.extend_from_slice(block.get(from..to).unwrap_or_default());
                to.saturating_sub(from)
            });
            match took {
                Some(n) if n > 0 => at += n as u64,
                _ => break,
            }
        }
        out
    }

    /// 记住远端视图的版本，在界面线程写入剪贴板前再次检查。
    pub fn copy_version(&self) -> Option<CopyVersion> {
        self.remote.as_ref().map(fetch::Fetcher::copy_version)
    }

    /// 远端文件中 `range` 的字节，在后台线程上读取：返回读取的任务。本机的文件为 `None`，直接
    /// 用 [`HexView::bytes`]。
    pub fn fetch_bytes(
        &self,
        range: Range<u64>,
    ) -> Option<impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static + use<>> {
        Some(self.remote.as_ref()?.copy(range))
    }

    /// 用第 `index` 块的内容运行 `f`：缓存里没有时从磁盘读入；读不到时返回 `None`。
    fn with_block<T>(&self, index: u64, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let mut blocks = self.blocks.borrow_mut();
        let at = blocks.iter().position(|(i, _)| *i == index);
        if let Some(at) = at {
            let entry = blocks.remove(at);
            blocks.push(entry);
        }
        drop(blocks);
        if at.is_none() {
            let data = self.read_block(index)?;
            self.keep(index, data);
        }
        self.blocks.borrow().last().map(|(_, data)| f(data))
    }

    /// 把第 `index` 块的内容 `data` 放进缓存，作为最近用过的；缓存满时去掉最久没用的一块。
    fn keep(&self, index: u64, data: Vec<u8>) {
        let mut blocks = self.blocks.borrow_mut();
        blocks.retain(|(i, _)| *i != index);
        if blocks.len() >= KEPT {
            blocks.remove(0);
        }
        blocks.push((index, data));
    }

    /// 从磁盘读第 `index` 块；文件还没有打开时先打开。远端的文件交给后台读取，这次读不到。
    fn read_block(&self, index: u64) -> Option<Vec<u8>> {
        if let Some(remote) = &self.remote {
            remote.want(index);
            return None;
        }
        let mut file = self.file.borrow_mut();
        if file.is_none() {
            *file = Some(winc_backend::fs::open(&self.path, 0).ok()?.into_handle());
        }
        let file = file.as_ref()?;
        let start = index * BLOCK;
        let mut data = vec![0; BLOCK.min(self.size.saturating_sub(start)) as usize];
        let mut filled = 0;
        while filled < data.len() {
            match file.read_at(start + filled as u64, &mut data[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        data.truncate(filled);
        Some(data)
    }

    /// 选中的字节：从选区较小的一端到较大的一端（含）；空文件为空。
    pub fn selection(&self) -> Range<u64> {
        if self.paged() {
            return self
                .page()
                .map_or(0..0, |page| page.selection(self.anchor, self.head));
        }
        if self.size == 0 {
            return 0..0;
        }
        let (start, end) = (self.anchor.min(self.head), self.anchor.max(self.head));
        start..(end + 1).min(self.size)
    }

    /// 把光标移到字节 `at`（限制在文件以内）；`extend` 时保留选区的另一端，否则只选中它。
    pub fn move_to(&mut self, at: u64, extend: bool) {
        self.head = at.min(self.size.saturating_sub(1));
        if !extend {
            self.anchor = self.head;
        }
    }

    /// 选中整个文件。
    pub fn select_all(&mut self) {
        if self.paged() {
            if let Some(page) = self.page() {
                (self.anchor, self.head) = (page.start(), page.end().saturating_sub(1));
            }
            return;
        }
        self.anchor = 0;
        self.head = self.size.saturating_sub(1);
    }
}

/// 把 `bytes` 写成十六进制：每个字节两位大写，用空格隔开（`4D 5A 90`）。
pub fn hex_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// 字节 `b` 在 ASCII 一栏里的样子：可显示的 ASCII 字符照原样，其余为 `None`。
pub fn ascii(b: u8) -> Option<char> {
    (b.is_ascii_graphic() || b == b' ').then_some(char::from(b))
}

#[cfg(test)]
mod tests;
