//! 扩大选区：优先按语言服务器给出的语法结构（`textDocument/selectionRange`），否则按文本。

use std::time::{Duration, Instant};

use winc_core::Selection;
use winc_editor::Command;
use winc_lsp::{InteractiveRequest, InteractiveResponse, PositionEncoding, Request, Response};

use super::features::{Feature, Lane};
use super::*;
use crate::app::Focus;

/// 等待服务器应答的时长（毫秒，200），超过后按文本扩大。
const WAIT: Duration = Duration::from_millis(200);

/// 等待应答的扩大操作。
pub(super) struct Expanding {
    /// 改按文本扩大的时间。
    due: Instant,
    /// 发出请求时的文档、版本和主选区。
    source: (DocumentId, u64, Selection),
    /// 服务器按请求顺序返回各处的语法范围，副选区改变后对应关系也会改变。
    extra: Vec<Selection>,
}

impl App {
    /// 扩大当前文档的各个选区（见 [`Command::ExpandSelection`]）。
    pub(in crate::app) fn expand_selection(&mut self) {
        // 上一次还在等待应答：先按文本完成它，连续触发时每次都有变化。
        if self.lsp.expanding.is_some() {
            self.cancel_lsp(Lane::Expand);
            self.finish_expanding(&[]);
        }
        if self.editor.active().is_none() {
            return;
        }
        self.set_focus(Focus::Editor);
        if self.lsp_renaming() || self.preview_has_focus() {
            self.run(Command::ExpandSelection);
            return;
        }
        let sent = self.diff_navigation_doc().is_none()
            && self.request_lsp(Feature::ExpandSelection, |doc, caps| {
                if !caps.interactive.selection_ranges {
                    return None;
                }
                let rope = doc.text().rope()?;
                let positions = (doc.selections().0.iter())
                    .map(|s| caps.encoding.position(rope, s.from()))
                    .collect::<Option<_>>()?;
                let request = InteractiveRequest::SelectionRanges(positions);
                Some(Request::Interactive(request))
            });
        if sent {
            self.lsp.expanding = self.editor.active().map(|doc| Expanding {
                due: Instant::now() + WAIT,
                source: (doc.id, doc.revision, doc.selection),
                extra: doc.extra_selections().to_vec(),
            });
        } else {
            self.grow_selections(&[]);
        }
    }

    /// 应答超过 [`WAIT`] 未到时按文本扩大，返回下一次检查的时间。
    pub(super) fn lsp_expand_tick(&mut self, now: Instant) -> Option<Instant> {
        let due = self.lsp.expanding.as_ref()?.due;
        if now < due {
            return Some(due);
        }
        self.cancel_lsp(Lane::Expand);
        self.finish_expanding(&[]);
        None
    }

    /// 按服务器的应答扩大选区，没有可用的结果时按文本扩大。
    pub(super) fn lsp_expand_result(
        &mut self,
        encoding: PositionEncoding,
        result: Result<Response, RequestError>,
    ) {
        let chains = match result {
            Ok(Response::Interactive(InteractiveResponse::SelectionRanges(chains))) => chains,
            _ => Vec::new(),
        };
        let rope = self.editor.active().and_then(|doc| doc.text().rope());
        let ranges: Vec<Vec<_>> = rope.map_or_else(Vec::new, |rope| {
            let place = |range: &winc_lsp::Range| {
                let start = encoding.offset(rope, range.start)?;
                Some((start, encoding.offset(rope, range.end)?))
            };
            (chains.iter())
                .map(|chain| chain.iter().filter_map(place).collect())
                .collect()
        });
        self.finish_expanding(&ranges);
    }

    /// 结束等待。文档、版本或选区已经改变时不再扩大。
    fn finish_expanding(&mut self, ranges: &[Vec<(usize, usize)>]) {
        let Some(expanding) = self.lsp.expanding.take() else {
            return;
        };
        if let Some(doc) = self.editor.active()
            && (doc.id, doc.revision, doc.selection) == expanding.source
            && expanding.extra == doc.extra_selections()
        {
            self.grow_selections(ranges);
        }
    }

    /// 扩大各个选区。`ranges` 是各选区处由内到外的语法结构（字符偏移）。
    fn grow_selections(&mut self, ranges: &[Vec<(usize, usize)>]) {
        let block = self.vim_helix_commands();
        let Some(doc) = self.editor.active_mut().filter(|doc| doc.edits_text()) else {
            return;
        };
        doc.expand_selections(ranges, block);
        self.ensure_caret_visible();
        self.reset_blink();
        self.request_redraw();
    }
}
