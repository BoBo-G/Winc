//! 远端文件的只读 UTF-8 分页。页号按字节计算，只解析当前页，不从头扫描行号。
//! 分界落在一个字符或 CRLF 中间时，把整个字符或换行交给后一页。

use super::*;
use winc_core::text::char_cells;

/// 每页约 4 KiB，前后各多看至多三个字节，最多用到两个已校验的缓存块。
pub(super) const PAGE: u64 = 4096;
const OVERLAP: u64 = 3;

pub(super) struct Pager {
    base: u64,
    content: Option<Result<TextPage, String>>,
}

/// 一个完整解码的分页，保留原换行和字节偏移。
pub struct TextPage {
    start: u64,
    text: String,
    columns: usize,
    rows: Vec<usize>,
}

impl HexView {
    /// 正在分页浏览文本，包括等待取回和读取失败的页面。
    pub fn paged(&self) -> bool {
        self.pager.is_some()
    }

    /// 按文件内的字节偏移定位。加载前先清除上一页，保留经过版本核对的原始字节缓存。
    pub fn show_page(&mut self, offset: u64) {
        self.move_to(offset, false);
        self.pager = Some(Pager {
            base: self.head / PAGE * PAGE,
            content: None,
        });
    }

    /// 切回十六进制，保留当前偏移。
    pub fn show_bytes(&mut self) {
        self.pager = None;
        self.anchor = self.head;
    }

    /// 上一页或下一页的定位偏移。
    pub fn adjacent_page(&self, next: bool) -> Option<u64> {
        let base = self.pager.as_ref()?.base;
        if next {
            base.checked_add(PAGE).filter(|&at| at < self.size)
        } else {
            base.checked_sub(PAGE)
        }
    }

    /// 已经可供展示的当前页。
    pub fn page(&self) -> Option<&TextPage> {
        self.pager.as_ref()?.content.as_ref()?.as_ref().ok()
    }

    pub(super) fn page_error(&self) -> Option<String> {
        self.pager
            .as_ref()?
            .content
            .as_ref()?
            .as_ref()
            .err()
            .cloned()
    }

    /// 从缓存准备这一页。缺块时由原有后台队列取回，完成或重新折行时返回需滚到的显示行。
    pub fn prepare_page(&mut self, columns: usize) -> Option<usize> {
        let pager = self.pager.as_ref()?;
        if pager.content.is_none() {
            let base = pager.base;
            let start = base.saturating_sub(OVERLAP);
            let end = base.saturating_add(PAGE + OVERLAP).min(self.size);
            let bytes = self.bytes(start, end - start);
            if bytes.len() as u64 != end - start {
                return None;
            }
            let page = TextPage::decode(&bytes, start, base);
            let pager = self.pager.as_mut()?;
            // 跳转落在跨页字符的前几个字节时，真正包含这个字符的是下一页。
            if page
                .as_ref()
                .is_ok_and(|page| self.head >= page.end() && page.end() < self.size)
            {
                pager.base += PAGE;
                return self.prepare_page(columns);
            }
            pager.content = Some(page);
        }
        let page = self.pager.as_mut()?.content.as_mut()?.as_mut().ok()?;
        let columns = columns.max(1);
        if page.columns == columns {
            return None;
        }
        page.wrap(columns);
        Some(page.row_at(self.head))
    }

    /// 只复制当前页选中的完整显示行，保留原来的换行，折行处不插入换行。
    pub fn selected_page_text(&self) -> Option<&str> {
        if self.failure().is_some() {
            return None;
        }
        let page = self.page()?;
        page.text.get(page.selected_rows(self.anchor, self.head)?)
    }
}

impl TextPage {
    fn decode(bytes: &[u8], start: u64, base: u64) -> Result<Self, String> {
        let invalid = || t!("hex-page-invalid").to_owned();
        let edge = |at: u64| -> Result<usize, String> {
            let i = ((at - start) as usize).min(bytes.len());
            if i == 0 || i == bytes.len() {
                return Ok(i);
            }
            if bytes[i] == b'\n' && bytes[i - 1] == b'\r' {
                return Ok(i - 1);
            }
            let continuation = |byte: u8| byte & 0xc0 == 0x80;
            if !continuation(bytes[i]) {
                return Ok(i);
            }
            let mut left = i;
            while left > 0 && continuation(bytes[left]) {
                left -= 1;
            }
            let right = bytes[i..]
                .iter()
                .position(|&b| !continuation(b))
                .map_or(bytes.len(), |n| i + n);
            std::str::from_utf8(&bytes[left..right]).map_err(|_| invalid())?;
            Ok(left)
        };
        let from = edge(base)?;
        let to = edge(base.saturating_add(PAGE))?;
        let text = std::str::from_utf8(&bytes[from..to]).map_err(|_| invalid())?;
        if text.contains('\0') {
            return Err(invalid());
        }
        Ok(Self {
            start: start + from as u64,
            text: text.to_owned(),
            columns: 0,
            rows: Vec::new(),
        })
    }

    /// 页的起始字节。
    pub fn start(&self) -> u64 {
        self.start
    }

    /// 页末之后的字节。
    pub fn end(&self) -> u64 {
        self.start + self.text.len() as u64
    }

    /// 显示行数。
    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    /// 字节所在的显示行。
    pub fn row_at(&self, at: u64) -> usize {
        self.rows
            .partition_point(|&n| self.start + n as u64 <= at)
            .saturating_sub(1)
    }

    /// 显示行的首字节，越界时取页末。
    pub fn offset(&self, row: usize) -> u64 {
        self.start + self.row_start(row) as u64
    }

    fn row_start(&self, row: usize) -> usize {
        self.rows.get(row).copied().unwrap_or(self.text.len())
    }

    /// 显示行的文字，不包括换行符。
    pub fn row(&self, row: usize) -> &str {
        let start = self.row_start(row);
        let end = self.row_start(row.saturating_add(1));
        let line = self.text[start..end].trim_end_matches(['\r', '\n']);
        if self.start == 0 && row == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        }
    }

    /// 页外的端点不能映射为本页的首行或末行。复制直接使用页内字节坐标。
    fn selected_rows(&self, a: u64, b: u64) -> Option<Range<usize>> {
        let page = self.start..self.end();
        if !page.contains(&a) || !page.contains(&b) {
            return None;
        }
        Some(self.row_start(self.row_at(a.min(b)))..self.row_start(self.row_at(a.max(b)) + 1))
    }

    pub(super) fn selection(&self, a: u64, b: u64) -> Range<u64> {
        self.selected_rows(a, b)
            .map_or(self.start..self.start, |range| {
                self.start + range.start as u64..self.start + range.end as u64
            })
    }

    fn wrap(&mut self, columns: usize) {
        self.columns = columns;
        self.rows.clear();
        self.rows.push(0);
        let mut col = 0;
        let mut chars = self.text.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if matches!(c, '\r' | '\n') {
                if c == '\r' && chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                }
                if let Some(&(next, _)) = chars.peek() {
                    self.rows.push(next);
                }
                col = 0;
                continue;
            }
            let width = if c == '\t' { 4 } else { char_cells(c, col, 4) };
            if col > 0 && col + width > columns {
                self.rows.push(i);
                col = 0;
            }
            col += width;
        }
    }
}
