//! Markdown 源码的中西文间距。文档只记录需要留白的字符边界，宽度和跨行处理由排版决定。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, mpsc};

use ropey::Rope;
use winc_core::Lines;
use winc_core::movement::{WordClass, graphemes, word_class};
use winc_core::text::{MAX_LINE_CHARS, is_rtl_char, line_slice};

use super::{ByteEdit, Document, PreviewKind, changed_lines};
use crate::editing::folding::PREVIEW_LINES;

/// 超过此大小的文档在后台解析，避免在编辑线程上拼接长文本。
const INLINE_BYTES: usize = 64 * 1024;

/// 正文的字符列与源文件版本对应。与断行任务共享，只在有间距的行保存列号。
#[derive(Debug, Clone)]
pub(crate) struct Spacing {
    revision: u64,
    /// 与行号对应的原文。改动日志未覆盖的整体替换也能复用未动的首尾。
    rope: Rope,
    /// 按行号排列。后台断行持有旧快照时，各行的列号仍可共享。
    rows: Vec<(usize, Arc<[u16]>)>,
    /// 行号已随编辑移动，尚需解析跨行语法。
    dirty: bool,
    /// 只有一段普通正文的行，记录正文起始字节。标题、列表等前缀不变时也能只更新这一行。
    plain: Vec<Option<u16>>,
}

/// 只在直接相邻的汉字和西文字母、数字之间留白。按字素读取，位置仍按源码字符计。
fn boundaries(text: &str, spans: &[Range<usize>], start: usize) -> Vec<u16> {
    let mut columns = Vec::new();
    if spans.is_empty()
        || text.is_ascii()
        || !text.bytes().any(|b| b.is_ascii_alphanumeric())
        || text.chars().any(is_rtl_char)
    {
        return columns;
    }
    let mut spans = spans.iter().peekable();
    let mut byte = start;
    let mut col = 0;
    let mut previous = None;
    for cluster in graphemes(text) {
        while spans.peek().is_some_and(|range| range.end <= byte) {
            spans.next();
            previous = None;
        }
        let Some(span) = spans.peek() else { break };
        let base = cluster.chars().next().unwrap();
        let current = if byte < span.start || byte + cluster.len() > span.end {
            None
        } else if base.is_ascii_alphanumeric() && !cluster.contains('\u{20e3}') {
            Some(false)
        } else if word_class(base) == WordClass::Han {
            Some(true)
        } else {
            None
        };
        if previous.zip(current).is_some_and(|(a, b)| a != b) {
            columns.push(col as u16);
        }
        previous = current;
        byte += cluster.len();
        col += cluster.chars().count();
    }
    columns
}

/// 空行、缩进、列表序号、网址和行内标记可能改变正文范围，交回 Markdown 解析器处理。
fn plain_line(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(char::is_whitespace)
        && !text
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .starts_with('.')
        && !text.contains("www.")
        && text
            .bytes()
            .all(|b| !b.is_ascii() || b.is_ascii_alphanumeric() || b" ,.;:!?%".contains(&b))
}

impl Spacing {
    fn collect(rope: &Rope, revision: u64) -> Self {
        let text: Cow<'_, str> = rope.into();
        let ranges = winc_preview::markdown::prose_ranges(&text);
        let mut remaining = ranges.as_slice();
        let mut rows = Vec::new();
        let mut link = false;
        let mut plain = vec![None; rope.len_lines()];
        let mut start = 0;
        for (line, slice) in rope.lines().enumerate() {
            let end = start + slice.len_bytes();
            let content = text[start..end].trim_end_matches(['\r', '\n']);
            while remaining.first().is_some_and(|span| span.end <= start) {
                remaining = &remaining[1..];
            }
            if remaining.is_empty() {
                break;
            }
            // 链接目标和引用定义可以续到下一行。这样的段落必须由解析器判断正文边界。
            link = !content.trim().is_empty() && (link || content.contains('['));
            let ending = slice.len_bytes() - content.len();
            if !content.is_empty() && slice.len_chars() - ending <= MAX_LINE_CHARS {
                let to = remaining
                    .iter()
                    .take_while(|span| span.start < start + content.len())
                    .count();
                let spans = &remaining[..to];
                if !link
                    && let [span] = spans
                    && span.end >= start + content.trim_end_matches(' ').len()
                {
                    let from = span.start.saturating_sub(start);
                    if (from == 0 || content[..from].ends_with([' ', '\t']))
                        && plain_line(&content[from..])
                    {
                        plain[line] = Some(from as u16);
                    }
                }
                let columns = boundaries(content, spans, start);
                if !columns.is_empty() {
                    rows.push((line, columns.into()));
                }
            }
            start = end;
        }
        Self {
            revision,
            rope: rope.clone(),
            rows,
            dirty: false,
            plain,
        }
    }

    pub(crate) fn columns(&self, line: usize) -> Option<&[u16]> {
        let i = self.rows.binary_search_by_key(&line, |row| row.0).ok()?;
        Some(&self.rows[i].1)
    }

    /// 普通输入只更新所在行。标题和列表的标记必须仍在原位。
    fn plain_columns(&self, rope: &Rope, line: usize, at: usize) -> Option<Vec<u16>> {
        let from = usize::from(self.plain[line]?);
        let content = line_slice(rope, line);
        if content.len_chars() > MAX_LINE_CHARS
            || rope.char_to_byte(at) < rope.line_to_byte(line) + from
        {
            return None;
        }
        let text: Cow<'_, str> = content.into();
        let range = from..text.len();
        plain_line(&text[range.clone()]).then(|| boundaries(&text, std::slice::from_ref(&range), 0))
    }

    /// 改动处的文字不能沿用旧列号。只保留两侧字素都没被替换的边界，后半行随原文移动。
    fn retained(&self, rope: &Rope, edit: &ByteEdit) -> Vec<(usize, Arc<[u16]>)> {
        let (first, left) = self.rope.pos_to_line_col(edit.old.start);
        let (last, right) = self.rope.pos_to_line_col(edit.old.end);
        let (line, col) = rope.pos_to_line_col(edit.new.end);
        let mut rows = Vec::new();
        let mut columns = Vec::new();
        if let Some(old) = self.columns(first) {
            columns.extend(old.iter().copied().take_while(|&at| usize::from(at) < left));
        }
        let mut keep = |at, cols: Vec<u16>| {
            if !cols.is_empty()
                && rope.line_len(at) <= MAX_LINE_CHARS
                && !line_slice(rope, at).chars().any(is_rtl_char)
            {
                rows.push((at, Arc::from(cols)));
            }
        };
        if first != line {
            keep(first, std::mem::take(&mut columns));
        }
        if let Some(old) = self.columns(last)
            && rope.line_len(line) <= MAX_LINE_CHARS
        {
            columns.extend(
                old.iter()
                    .copied()
                    .map(usize::from)
                    .filter(|&at| at > right)
                    .map(|at| (col + at - right) as u16),
            );
        }
        keep(line, columns);
        rows
    }

    /// 先让未修改的文字保持原来的间距。返回已按旧列号断过、需要局部重排的行。
    fn edit(&mut self, rope: &Rope, revision: u64, edit: Option<ByteEdit>) -> Vec<usize> {
        // CR 和 LF 在编辑边界合并或拆开时，改动结束处可能落到相邻行。此时按相同首尾划分。
        let span = edit.and_then(|e| {
            let old_end = self.rope.line_of(e.old.end) + 1;
            let new_end = rope.line_of(e.new.end) + 1;
            (self.rope.len_lines() - old_end == rope.len_lines() - new_end)
                .then(|| (self.rope.line_of(e.old.start), old_end, new_end, Some(e)))
        });
        let (first, old_end, new_end, edit) = span.unwrap_or_else(|| {
            let (head, old, new) = changed_lines(&self.rope, rope);
            (head, old, new, None)
        });
        let from = self.rows.partition_point(|row| row.0 < first);
        let to = self.rows.partition_point(|row| row.0 < old_end);
        let mut fresh = Vec::new();
        if old_end == first + 1
            && new_end == old_end
            && let Some(e) = &edit
            && let Some(cols) = self.plain_columns(rope, first, e.new.start)
        {
            if !cols.is_empty() {
                fresh.push((first, cols.into()));
            }
        } else {
            self.dirty = true;
            self.plain
                .splice(first..old_end, std::iter::repeat_n(None, new_end - first));
            if let Some(e) = &edit {
                fresh = self.retained(rope, e);
            }
        }
        self.rope = rope.clone();
        self.revision = revision;
        if new_end == old_end && self.rows[from..to] == fresh {
            return Vec::new();
        }
        // 编辑器按改动前的间距断开了新行。只更新这部分，后续行的断点已经随行号平移。
        let changed = self.rows[from..]
            .iter()
            .take_while(|row| row.0 < new_end)
            .chain(&fresh)
            .map(|row| row.0)
            .take(PREVIEW_LINES + 1)
            .collect();
        if new_end != old_end {
            for row in &mut self.rows[to..] {
                row.0 = row.0 - old_end + new_end;
            }
        }
        self.rows.splice(from..to, fresh);
        changed
    }
}

impl Document {
    /// 在断行前更新源码间距。大文档返回一个后台任务，完成后再次排版收下同版本的结果。
    pub fn sync_markdown_spacing(&mut self, enabled: bool) -> Option<impl FnOnce() + Send + use<>> {
        if !enabled
            || self.preview_kind() != Some(PreviewKind::Markdown)
            || !self.has_non_ascii_text()
        {
            self.spacing_pending = None;
            if self.inlays.spacing.is_some() {
                self.replace_spacing(None);
            }
            return None;
        }
        let revision = self.revision;
        if let Some(pending) = &self.spacing_pending {
            match pending.try_recv() {
                Ok(index) if index.revision == revision => {
                    self.spacing_pending = None;
                    self.replace_spacing(Some(index));
                    return None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => self.spacing_pending = None,
            }
        }
        if let Some(index) = &mut self.inlays.spacing
            && index.revision != revision
        {
            let edit = self.edits.chars_span_since(index.revision, revision);
            let changed = Arc::make_mut(index).edit(self.text.rope()?, revision, edit);
            self.spacing_changed(changed);
        }
        if self.spacing_pending.is_some() || self.inlays.spacing.as_ref().is_some_and(|s| !s.dirty)
        {
            return None;
        }
        let rope = self.text.rope()?;
        if rope.len_bytes() <= INLINE_BYTES {
            self.replace_spacing(Some(Spacing::collect(rope, revision)));
            return None;
        }
        let rope = rope.clone();
        let (send, receive) = mpsc::channel();
        self.spacing_pending = Some(receive);
        Some(move || {
            let _ = send.send(Spacing::collect(&rope, revision));
        })
    }

    fn replace_spacing(&mut self, fresh: Option<Spacing>) {
        let old = std::mem::replace(&mut self.inlays.spacing, fresh.map(Arc::new));
        let before = old.as_ref().map_or(&[][..], |s| s.rows.as_slice());
        let after = self
            .inlays
            .spacing
            .as_ref()
            .map_or(&[][..], |s| s.rows.as_slice());
        let lines: Vec<_> = super::changed::changed_items(before, after)
            .map(|row| row.0)
            .take(PREVIEW_LINES + 1)
            .collect();
        self.spacing_changed(lines);
    }

    /// 重新解析通常只影响几行。围栏等大范围变化才交给全文断行，避免阻塞界面。
    fn spacing_changed(&mut self, lines: Vec<usize>) {
        if lines.is_empty() {
            return;
        }
        self.clear_horizontal_goals();
        if lines.len() <= PREVIEW_LINES {
            self.inlays_changed(lines);
            return;
        }
        self.inlay_epoch += 1;
        self.wrap_epoch += 1;
        self.parked.clear_wrap_wanted();
    }
}
