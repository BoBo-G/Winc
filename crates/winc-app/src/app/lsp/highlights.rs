//! 光标处符号的语义引用高亮：光标停稳在标识符上时向语言服务器查询
//! `textDocument/documentHighlight`，区分读写访问并标注概览标尺；无结果或无支持时回退到纯文本
//! `Occurrences`。

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winc_lsp::{DocumentHighlight, HighlightKind, InteractiveRequest, PositionEncoding, Request};

use super::features::{Feature, Lane};
use super::*;

/// 光标停稳后请求文档高亮的防抖时长（毫秒，200）。
const HIGHLIGHT_DELAY: Duration = Duration::from_millis(200);

/// 一处经字符偏移换算的语义引用高亮。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HighlightMark {
    /// 引用在文档中的字符范围。
    pub(crate) range: Range<usize>,
    /// 访问种类（读、写或普通）。
    pub(crate) kind: HighlightKind,
}

/// 某文档某一版本上缓存的语义引用高亮及概览标尺行号。
pub(crate) struct HighlightCache {
    /// 所属文档。
    doc: DocumentId,
    /// 文本版本。
    revision: u64,
    /// 按 `(start, end)` 排序的引用范围。
    pub(crate) marks: Vec<HighlightMark>,
    /// 含普通或读取引用的行号（去重、升序）。
    pub(crate) read_lines: Arc<[usize]>,
    /// 含写入引用的行号（去重、升序）。
    pub(crate) write_lines: Arc<[usize]>,
}

impl HighlightCache {
    /// 光标位置 `head` 是否落在任一已缓存的引用范围内。
    fn contains(&self, head: usize) -> bool {
        self.marks
            .iter()
            .any(|m| m.range.start <= head && head <= m.range.end)
    }
}

/// 光标语义引用高亮的调度状态与缓存。
#[derive(Default)]
pub(super) struct DocumentHighlights {
    /// 最近观察到的 `(文档, 版本, 光标偏移)`。
    target: Option<(DocumentId, u64, usize)>,
    /// 下一次请求发送时刻。
    due: Option<Instant>,
    /// 当前有效的语义高亮缓存。
    cache: Option<HighlightCache>,
    /// 服务器明确返回空结果的位置（该位置允许回退到纯文本同名高亮）。
    empty: Option<(DocumentId, u64, usize)>,
}

impl App {
    /// 文档 `doc` 当前是否满足语义引用高亮的适用条件（活动非差异/非合并文档且无选区）。
    fn highlight_eligible(&self, doc: &Document) -> bool {
        doc.diff.is_none()
            && !self.combined_active()
            && doc.selection.is_empty()
            && self.editor.active().is_some_and(|a| a.id == doc.id)
    }

    /// 光标停留或移动时更新语义引用高亮请求的防抖计时。
    pub(super) fn lsp_highlight_tick(&mut self, now: Instant) -> Option<Instant> {
        let Some(doc) = self
            .editor
            .active()
            .filter(|doc| self.highlight_eligible(doc))
        else {
            self.clear_document_highlights();
            return None;
        };
        if !highlight_word_at_caret(doc) {
            self.clear_document_highlights();
            return None;
        }
        let head = doc.selection.head;
        let anchor = (doc.id, doc.revision, head);
        if self
            .lsp
            .highlights
            .cache
            .as_ref()
            .is_some_and(|c| c.doc == doc.id && c.revision == doc.revision && c.contains(head))
        {
            self.lsp.highlights.target = Some(anchor);
            self.lsp.highlights.due = None;
            self.lsp.highlights.empty = None;
            self.cancel_lsp(Lane::DocumentHighlight);
            return None;
        }
        if self.lsp.highlights.empty == Some(anchor) {
            return None;
        }
        if self.lsp.highlights.target != Some(anchor) {
            let had_cache = self.lsp.highlights.cache.take().is_some();
            self.lsp.highlights.target = Some(anchor);
            self.lsp.highlights.due = Some(now + HIGHLIGHT_DELAY);
            self.lsp.highlights.empty = None;
            self.cancel_lsp(Lane::DocumentHighlight);
            if had_cache {
                self.request_redraw();
            }
        }
        if self.lsp.highlights.due.is_some_and(|due| now >= due) {
            self.lsp.highlights.due = None;
            let requested = self.request_lsp(Feature::DocumentHighlight, move |doc, caps| {
                if !caps.interactive.highlights || !doc.selection.is_empty() {
                    return None;
                }
                let position = caps.encoding.position(doc.text().rope()?, head)?;
                Some(Request::Interactive(InteractiveRequest::Highlights(
                    position,
                )))
            });
            if !requested {
                self.lsp.highlights.empty = Some(anchor);
                self.request_redraw();
            }
        }
        self.lsp.highlights.due
    }

    /// 接收服务器返回的文档高亮结果，按读写种类去重并触发重绘。
    pub(super) fn lsp_document_highlights_result(
        &mut self,
        pending: &features::Pending,
        encoding: PositionEncoding,
        items: Vec<DocumentHighlight>,
    ) {
        let Some(doc) = self.editor.active().filter(|doc| {
            self.highlight_eligible(doc)
                && doc.id == pending.doc
                && doc.revision == pending.revision
                && doc.selection.head == pending.selection.head
        }) else {
            return;
        };
        let Some(rope) = doc.text().rope() else {
            return;
        };
        let mut marks: Vec<HighlightMark> = items
            .into_iter()
            .filter_map(|item| {
                let range = encoding.char_range(rope, item.range)?;
                (!range.is_empty()).then_some(HighlightMark {
                    range,
                    kind: item.kind,
                })
            })
            .collect();
        marks.sort_by_key(|m| (m.range.start, m.range.end));
        marks.dedup_by(|later, earlier| {
            if earlier.range == later.range {
                if later.kind == HighlightKind::Write {
                    earlier.kind = HighlightKind::Write;
                }
                true
            } else {
                false
            }
        });
        let anchor = (doc.id, doc.revision, doc.selection.head);
        if marks.is_empty() {
            self.lsp.highlights.cache = None;
            self.lsp.highlights.empty = Some(anchor);
            self.request_redraw();
            return;
        }
        let mut read_lines = Vec::new();
        let mut write_lines = Vec::new();
        for mark in &marks {
            let first = rope.char_to_line(mark.range.start);
            let last = rope.char_to_line(mark.range.end - 1);
            let target = if mark.kind == HighlightKind::Write {
                &mut write_lines
            } else {
                &mut read_lines
            };
            target.extend(first..=last);
        }
        read_lines.sort_unstable();
        read_lines.dedup();
        write_lines.sort_unstable();
        write_lines.dedup();
        self.lsp.highlights.cache = Some(HighlightCache {
            doc: doc.id,
            revision: doc.revision,
            marks,
            read_lines: read_lines.into(),
            write_lines: write_lines.into(),
        });
        self.lsp.highlights.empty = None;
        self.request_redraw();
    }

    /// 返回文档 `doc` 当前有效的语义引用高亮缓存。
    pub(crate) fn lsp_document_highlights(&self, doc: &Document) -> Option<&HighlightCache> {
        let cache = self.lsp.highlights.cache.as_ref()?;
        let head = doc.selection.head;
        (self.highlight_eligible(doc)
            && cache.doc == doc.id
            && cache.revision == doc.revision
            && (cache.contains(head)
                || self.lsp.highlights.target == Some((doc.id, doc.revision, head))))
        .then_some(cache)
    }

    /// 当前光标位于标识符上且服务器支持 `documentHighlight`、但尚未确认返回空结果时，抑制纯文本
    /// 同名高亮以避免等待期间闪烁。
    pub(crate) fn lsp_highlights_suppress_textual(&self, doc: &Document) -> bool {
        if !self.highlight_eligible(doc) || !highlight_word_at_caret(doc) {
            return false;
        }
        let anchor = (doc.id, doc.revision, doc.selection.head);
        if self.lsp.highlights.empty == Some(anchor) {
            return false;
        }
        self.lsp_find_in(doc.id, |_, caps| caps.interactive.highlights.then_some(()))
            .is_some()
    }

    /// 清空光标语义引用高亮缓存与待发计时。
    pub(super) fn clear_document_highlights(&mut self) {
        let had = self.lsp.highlights.cache.take().is_some();
        self.lsp.highlights.target = None;
        self.lsp.highlights.due = None;
        self.lsp.highlights.empty = None;
        self.cancel_lsp(Lane::DocumentHighlight);
        if had {
            self.request_redraw();
        }
    }
}

/// 文档 `doc` 光标处是否紧邻非纯数字的标识符字符。
fn highlight_word_at_caret(doc: &Document) -> bool {
    let Some(rope) = doc.text().rope() else {
        return false;
    };
    let head = doc.selection.head.min(rope.len_chars());
    let is_word = |c: &char| c.is_alphanumeric() || *c == '_';
    let left = rope
        .chars_at(head)
        .reversed()
        .take(64)
        .take_while(is_word)
        .count();
    let right = rope.chars_at(head).take(64).take_while(is_word).count();
    left + right > 0
        && !rope
            .slice(head - left..head + right)
            .chars()
            .all(|c| c.is_ascii_digit())
}
