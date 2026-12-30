//! 插件页面中声明了文档的代码框：同一页面中属于同一文档的代码框按顺序拼成一份不显示的文档，交给
//! 语言服务器，并在两者之间换算位置。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use cpui_render::Rect;
use winc_core::{Change, LineEnding, Lines, Selection, Transaction};
use winc_i18n::t;
use winc_keymap::{Action, Binding, Context, Lookup, Stroke};
use winc_lsp::{Diagnostic, InteractiveRequest, PositionEncoding, Request, RequestError, Response};

use super::card::CardEntry;
use super::features::Feature;
use super::hover::{HoverLine, name_range};
use super::*;
use crate::app::PromptKind;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::{
    CodeDocument, NodeKind, PageField, PageState, PluginPage, Reveal, code_length,
};
use crate::app::vim::field::difference;
use crate::field::TextField;

/// 拼成文档的代码框。
#[derive(Default)]
pub(super) struct Boxes {
    /// 各份文档。
    joined: Vec<Joined>,
    /// 各页面上次核对时的内容版本号和相对路径的起点。
    seen: HashMap<DocumentId, (u64, PathBuf)>,
}

/// 一份由代码框拼成的文档。
struct Joined {
    /// 不显示的文档。
    doc: DocumentId,
    /// 代码框所在的页面。
    page: DocumentId,
    /// 按顺序拼接的代码框，相邻两个之间隔一个换行符。
    parts: Vec<Part>,
}

/// 文档中的一个代码框。
struct Part {
    /// 代码框在页面输入框中的下标。
    slot: usize,
    /// 代码框的标识。
    id: String,
    /// 代码框的声明。
    spec: Arc<CodeDocument>,
    /// 文字的版本号，仍为初值时没有。
    revision: Option<u64>,
    /// 在文档中的起点（字符偏移）。
    start: usize,
    /// 字符数。
    len: usize,
}

impl App {
    /// 按正在显示的页面更新各份文档的文字和选区，建立新声明的文档，去掉不再需要的文档。
    pub(in crate::app) fn sync_code_boxes(&mut self) {
        let shown: Vec<_> = (self.plugins.iter())
            .flat_map(|plugins| plugins.pages.iter())
            .map(|page| page.doc)
            .filter(|&doc| self.page_visible(doc))
            .collect();
        if shown.is_empty() && self.lsp.boxes.joined.is_empty() {
            return;
        }
        let enabled = self.lsp_enabled();
        let mut boxes = std::mem::take(&mut self.lsp.boxes);
        let kept = |page| enabled && self.plugin_page(page).is_some();
        boxes.seen.retain(|&page, _| kept(page));
        let before = boxes.joined.len();
        boxes.joined.retain(|joined| kept(joined.page));
        let mut dropped = boxes.joined.len() != before;
        let mut opened = Vec::new();
        for &doc in shown.iter().filter(|_| enabled) {
            let Some(page) = (self.plugins.as_ref()).and_then(|plugins| plugins.pages.get(doc))
            else {
                continue;
            };
            dropped |= boxes.regroup(&mut self.editor, page, &mut opened);
            for joined in boxes.joined.iter_mut().filter(|joined| joined.page == doc) {
                if let Some(doc) = self.editor.document_mut(joined.doc) {
                    joined.refresh(doc, page);
                }
            }
        }
        if dropped {
            let held = |doc: &Document| boxes.joined.iter().any(|joined| joined.doc == doc.id);
            self.editor.hidden.retain(held);
        }
        self.lsp.boxes = boxes;
        if dropped {
            self.lsp_documents_changed();
        }
        for id in opened {
            self.lsp_opened(id);
        }
        self.select_in_joined();
    }

    /// 把焦点所在代码框的选区换算到所属的文档中。
    fn select_in_joined(&mut self) {
        let Some((joined, part)) = self.focused_part() else {
            return;
        };
        let Some((_, input)) = self.focused_code_box() else {
            return;
        };
        let (from, to) = input.field.selection();
        let caret = input.field.caret();
        let anchor = if caret == from { to } else { from };
        let text = input.field.text();
        let place = |at: usize| part.start + text[..at].chars().count();
        let selection = Selection::new(place(anchor), place(caret));
        let id = joined.doc;
        if let Some(doc) = self.editor.document_mut(id)
            && doc.selection != selection
        {
            doc.selection = selection;
        }
    }

    /// 焦点所在的代码框在所属文档中的位置，焦点不在这样的代码框上时返回 `None`。
    fn focused_part(&self) -> Option<(&Joined, &Part)> {
        if self.lsp.boxes.joined.is_empty() {
            return None;
        }
        let (page, input) = self.focused_code_box()?;
        self.lsp.boxes.part(page, &input.id)
    }

    /// 焦点所在的代码框所属的文档，焦点不在这样的代码框上时返回 `None`。
    pub(crate) fn code_box_document(&self) -> Option<DocumentId> {
        self.focused_part().map(|(joined, _)| joined.doc)
    }

    /// 输入时使用语言功能的文档：焦点所在的代码框所属的文档，否则为当前文档。
    pub(in crate::app) fn typed_document(&self) -> Option<&Document> {
        match self.code_box_document() {
            Some(id) => self.editor.document(id),
            None => self.editor.active(),
        }
    }

    /// 焦点是否在编辑区或属于某份文档的代码框中。
    pub(in crate::app) fn typing_code(&self) -> bool {
        self.focus == crate::app::Focus::Editor || self.code_box_document().is_some()
    }

    /// 代码框支持的语言操作，供编辑区快捷键和 Vim 命名映射共用。
    pub(in crate::app) fn is_code_box_action(action: Action) -> bool {
        use Action::{GoToDefinition, LspComplete, LspHover, LspRename};
        matches!(action, LspComplete | GoToDefinition | LspHover | LspRename)
    }

    /// 焦点在属于某份文档的代码框中时，按编辑区的键位处理语言功能的快捷键，返回是否已处理。
    pub(in crate::app) fn code_box_shortcut(&mut self, table: &[Binding], stroke: Stroke) -> bool {
        if self.code_box_document().is_none() {
            return false;
        }
        let found = winc_keymap::lookup(table, stroke, None, Context::Editor);
        let Lookup::Run(actions) = found else {
            return false;
        };
        self.suggest_shortcut(stroke, &actions)
            || actions
                .iter()
                .copied()
                .find(|&action| Self::is_code_box_action(action))
                .is_some_and(|action| self.run_action(action))
    }

    /// 输入时使用语言功能的文档是否关联了满足 `f` 的已就绪服务器。
    pub(super) fn typed_any(&self, f: impl Fn(&Capabilities) -> bool) -> bool {
        self.typed_find(|_, caps| f(caps).then_some(())).is_some()
    }

    /// 按顺序对输入时使用语言功能的文档已关联的就绪服务器调用 `f`，返回第一个非空的结果。
    pub(super) fn typed_find<R>(
        &self,
        f: impl FnMut(&ServerKey, &Capabilities) -> Option<R>,
    ) -> Option<R> {
        self.lsp_find_in(self.typed_document()?.id, f)
    }

    /// 文档 `id` 是当前文档或代码框拼成的文档时返回它。
    pub(super) fn shown_document(&self, id: DocumentId) -> Option<&Document> {
        let shown = self.editor.active().is_some_and(|doc| doc.id == id) || self.code_box_owner(id);
        self.editor.document(id).filter(|_| shown)
    }

    /// 把对拼接文档的修改分配到代码框。先核对整组修改，再改动文档或输入框。
    pub(super) fn plan_box_edits(
        &self,
        id: DocumentId,
        changes: &[Change],
        selection: Selection,
    ) -> Option<BoxEdits> {
        let index = self
            .lsp
            .boxes
            .joined
            .iter()
            .position(|joined| joined.doc == id)?;
        let joined = &self.lsp.boxes.joined[index];
        let page = self.plugin_page(joined.page)?;
        let PageState::Ready(tree) = &page.state else {
            return None;
        };
        if self.lsp.boxes.seen.get(&joined.page)?.0 != tree.revision {
            return None;
        }

        // 修改按起点降序排列。分隔换行前的插入属于前一个框，删除不能跨越分隔符。
        let mut remaining = changes;
        let mut writes = Vec::new();
        let mut shift = 0;
        for part in &joined.parts {
            if remaining.is_empty() {
                break;
            }
            let end = part.start + part.len;
            let (later, here) =
                remaining.split_at(remaining.partition_point(|edit| edit.start > end));
            if here.is_empty() {
                continue;
            }
            remaining = later;
            let input: &PageField = page.inputs.get(part.slot)?;
            // 未绘制的框首次取得编辑状态时，初始版本号就是实例标识。
            if input.disabled
                || input.id != part.id
                || input.revision != part.revision.unwrap_or(input.instance)
            {
                return None;
            }
            let old = input.field.text();
            let text = part.edited_text(old, here)?;
            if text == old {
                continue;
            }
            let len = code_length(&text)?;
            let start = part.start.saturating_add_signed(shift);
            let end = start + len;
            shift += len as isize - part.len as isize;
            let carets = if (start..=end).contains(&selection.head) {
                let byte = |at: usize| byte_at(&text, at.clamp(start, end) - start);
                (byte(selection.anchor), byte(selection.head))
            } else {
                let at = part.start + old[..input.field.caret()].chars().count();
                let moved = winc_core::edit::shift_selection(Selection::point(at), here);
                let caret = byte_at(&text, moved.head - part.start);
                (caret, caret)
            };
            writes.push(BoxWrite {
                slot: part.slot,
                text,
                carets,
            });
        }
        Some(BoxEdits {
            index,
            selection,
            writes,
        })
    }

    /// 先写入代码框，再按常规输入的规则同步文档，使新插入的行也遵循屏蔽规则。
    pub(super) fn commit_box_edits(&mut self, edits: BoxEdits) {
        let page = self.lsp.boxes.joined[edits.index].page;
        for write in edits.writes {
            self.apply_code_box(page, write.slot, Some(&write.text), write.carets, 0.0);
        }
        let joined = &mut self.lsp.boxes.joined[edits.index];
        let page = self.plugins.as_ref().unwrap().pages.get(page).unwrap();
        let doc = self.editor.document_mut(joined.doc).unwrap();
        joined.refresh(doc, page);
        doc.selection = edits.selection;
        self.request_redraw();
    }

    /// 补全和片段在写入拼接文档前，按与工作区修改相同的规则检查所涉及的代码框。
    pub(in crate::app) fn apply_typed_edit(
        &mut self,
        id: DocumentId,
        transaction: Transaction,
        amend: bool,
    ) -> Option<&Document> {
        if self.code_box_owner(id) {
            let Some(plan) = self.plan_box_edits(id, &transaction.changes, transaction.after)
            else {
                self.flash(t!("lsp-edit-failed"));
                return None;
            };
            self.commit_box_edits(plan);
            return self.editor.document(id);
        }
        let doc = self.editor.document_mut(id)?;
        if amend {
            doc.amend(transaction);
        } else {
            doc.apply(transaction);
        }
        Some(doc)
    }
}

/// 同一份拼接文档中已通过检查的修改，选区按修改后的字符位置计。
pub(super) struct BoxEdits {
    index: usize,
    selection: Selection,
    writes: Vec<BoxWrite>,
}

struct BoxWrite {
    slot: usize,
    text: String,
    carets: (usize, usize),
}

fn byte_at(text: &str, at: usize) -> usize {
    text.char_indices()
        .nth(at)
        .map_or(text.len(), |(byte, _)| byte)
}

impl Part {
    /// 只替换服务器实际编辑的范围。被屏蔽的行在文档中是空格，修改之间必须保留框内的原文。
    fn edited_text(&self, old: &str, changes: &[Change]) -> Option<String> {
        let mut text = String::with_capacity(old.len());
        let mut rest = old;
        let mut at = self.start;
        for edit in changes.iter().rev() {
            let prefix = byte_at(rest, edit.start - at);
            text.push_str(&rest[..prefix]);
            rest = rest[prefix..].strip_prefix(edit.removed.as_str())?;
            text.push_str(&edit.inserted);
            at = edit.start + edit.removed.chars().count();
        }
        text.push_str(rest);
        Some(text)
    }
}

/// 代码框中的文字与所属文档之间的位置换算。
impl App {
    /// `id` 是否为代码框拼成的文档。
    pub(crate) fn code_box_owner(&self, id: DocumentId) -> bool {
        self.lsp.boxes.joined.iter().any(|joined| joined.doc == id)
    }

    /// 文档 `id` 中字符位置 `at` 所在的代码框，返回框内的字节偏移。
    fn box_place(&self, id: DocumentId, at: usize) -> Option<(DocumentId, &PageField, usize)> {
        let joined = self
            .lsp
            .boxes
            .joined
            .iter()
            .find(|joined| joined.doc == id)?;
        let part = (joined.parts.iter())
            .find(|part| (part.start..=part.start + part.len).contains(&at))?;
        let page = self.plugin_page(joined.page)?;
        let slot = page
            .inputs
            .get(part.slot)
            .filter(|slot| slot.id == part.id)?;
        // 尚未绘制过的代码框没有位置，不为其建立编辑状态。
        slot.text().1?;
        let input: &PageField = slot;
        let text = input.field.text();
        Some((joined.page, input, byte_at(text, at - part.start)))
    }

    /// 鼠标 `(x, y)` 下的代码框所属的文档，以及所指字符在其中的位置。
    pub(super) fn code_box_under(&self, (x, y): (f32, f32)) -> Option<(DocumentId, usize)> {
        if self.lsp.boxes.joined.is_empty() {
            return None;
        }
        let crate::app::Hover::PluginPage(index) = self.pointer.hover else {
            return None;
        };
        let (clip, hit) = self.hits.plugin_page.get(index)?;
        if !matches!(hit.kind, HitKind::Field(_)) || hit.stamp != self.page_hit_stamp(hit.doc) {
            return None;
        }
        let (joined, part) = self.lsp.boxes.part(hit.doc, &hit.id)?;
        let (_, input, _) = self.box_place(joined.doc, part.start)?;
        let view = &input.field.view;
        if !clip.intersect(view.area).contains(x, y) {
            return None;
        }
        let text = input.field.text();
        let near = text.get(..view.position_at_point(x, y))?;
        let mut at = near.chars().count();
        if view.origin + view.x_of(near.len()) > x {
            at = at.saturating_sub(1);
        }
        Some((joined.doc, part.start + at))
    }

    /// 文档 `id` 中字符位置 `at` 在代码框中显示的区域，不可见时返回 `None`。
    pub(crate) fn code_box_rect(&self, id: DocumentId, at: usize) -> Option<Rect> {
        let (page, input, byte) = self.box_place(id, at)?;
        let view = &input.field.view;
        let (row, x) = view.row_and_x(byte)?;
        let next = input.field.text()[byte..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        let width = (view.row_and_x(byte + next))
            .filter(|&(below, right)| below == row && right > x)
            .map_or(self.metrics.cell, |(_, right)| right - x);
        let top = view.top + row as f32 * view.line_height;
        let rect = Rect::new(view.origin + x, top, width, view.line_height);
        let shown =
            |clip: Rect| (clip.intersect(view.area)).contains(rect.x, rect.y + rect.h / 2.0);
        (self.hits.plugin_page.iter())
            .any(|(clip, hit)| {
                hit.doc == page
                    && matches!(hit.kind, HitKind::Field(_))
                    && *hit.id == input.id
                    && shown(*clip)
            })
            .then_some(rect)
    }

    /// 页面 `page` 的代码框 `input` 中的诊断，按起点排列，范围为框内的字节偏移。
    pub(crate) fn code_box_problems(
        &self,
        page: DocumentId,
        input: &PageField,
    ) -> Vec<(Range<usize>, &Diagnostic)> {
        let Some((joined, part)) = self.lsp.boxes.part(page, &input.id) else {
            return Vec::new();
        };
        if part.len != input.chars {
            return Vec::new();
        }
        let end = part.start + part.len;
        let found: Vec<_> = (self.box_diagnostics(joined, part, part.start..end))
            .map(|(range, diagnostic)| {
                (range.start.max(part.start)..range.end.min(end), diagnostic)
            })
            .collect();
        if found.is_empty() {
            return Vec::new();
        }
        let text = input.field.text();
        let bytes: Vec<_> = text.char_indices().map(|(byte, _)| byte).collect();
        let byte = |at: usize| bytes.get(at - part.start).copied().unwrap_or(text.len());
        (found.into_iter())
            .map(|(range, diagnostic)| (byte(range.start)..byte(range.end), diagnostic))
            .collect()
    }

    /// 代码框 `part` 中与 `range` 相交、未被声明忽略的诊断，范围为文档中的字符位置。
    fn box_diagnostics<'a>(
        &'a self,
        joined: &Joined,
        part: &'a Part,
        range: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, &'a Diagnostic)> {
        let doc = self.editor.document(joined.doc);
        doc.into_iter().flat_map(move |doc| {
            // 文档不在磁盘上，提到其文件名的诊断说明的是读取文件失败，与代码无关。
            let file = (doc.path.as_deref()).and_then(|path| path.file_name()?.to_str());
            let line = |at: usize| doc.text().pos_to_line_col(at.min(doc.text().end_pos())).0;
            let range = range.clone();
            doc.lsp_diagnostics(line(range.start)..line(range.end) + 1)
                .filter(move |(found, diagnostic)| {
                    let code = diagnostic.code.as_ref().map(ToString::to_string);
                    found.start <= range.end
                        && found.end >= range.start
                        && !code.is_some_and(|code| part.spec.ignore.contains(&code))
                        && !file.is_some_and(|file| diagnostic.message.contains(file))
                })
        })
    }

    /// 文档 `id` 中字符位置 `at` 处代码框的诊断说明，以及最靠内一条诊断的范围。
    pub(super) fn code_box_notes(
        &self,
        id: DocumentId,
        at: usize,
    ) -> (Vec<HoverLine>, Option<Range<usize>>) {
        let joined = self.lsp.boxes.joined.iter().find(|joined| joined.doc == id);
        let part = joined.and_then(|joined| {
            let holds = |part: &&Part| (part.start..=part.start + part.len).contains(&at);
            Some((joined, joined.parts.iter().find(holds)?))
        });
        let Some((joined, part)) = part else {
            return Default::default();
        };
        let mut lines = Vec::new();
        let mut inner: Option<Range<usize>> = None;
        for (range, diagnostic) in self.box_diagnostics(joined, part, at..at) {
            if at >= range.end.max(range.start + 1) {
                continue;
            }
            let entry = CardEntry::new(diagnostic);
            lines.extend(
                entry
                    .shown()
                    .lines()
                    .map(|line| HoverLine::text(line.to_owned())),
            );
            lines.extend(entry.detail.map(HoverLine::text));
            if inner.as_ref().is_none_or(|old| range.len() < old.len()) {
                inner = Some(range);
            }
        }
        (lines, inner)
    }
}

impl App {
    /// 查询焦点所在代码框中光标处名字的定义，返回焦点是否在属于某份文档的代码框中。
    pub(in crate::app) fn code_box_definition(&mut self) -> bool {
        self.sync_code_boxes();
        let Some(id) = self.code_box_document() else {
            return false;
        };
        if !self.typed_any(|caps| caps.definition) {
            self.flash(t!("lsp-unavailable"));
            return true;
        }
        self.request_lsp_in(id, Feature::BoxDefinition, |doc, caps| {
            let head = doc.selection.head;
            let at = name_range(doc, head).map_or(head, |name| name.start);
            let position = caps.encoding.position(doc.text().rope()?, at)?;
            caps.definition.then_some(Request::Definition(position))
        });
        true
    }

    /// 转到文档 `id` 中名字的第一处定义，在代码框中时把光标移到那里，否则打开所在的文件。
    pub(super) fn code_box_definition_result(
        &mut self,
        id: DocumentId,
        wake: u64,
        encoding: PositionEncoding,
        result: Result<Response, RequestError>,
    ) {
        let Some(doc) = self.editor.document(id) else {
            return;
        };
        let name = name_range(doc, doc.selection.head)
            .and_then(|name| doc.text_range(name.start, name.end))
            .unwrap_or_default();
        let source = self.lsp_source(wake);
        let first = match result {
            Ok(Response::Definition(places)) => places.into_iter().next(),
            _ => None,
        };
        let place = first.and_then(|place| {
            let path = self.lsp_source_path(source.as_ref(), &place.uri)?;
            Some((place, doc.path.as_ref() == Some(&path)))
        });
        match place {
            Some((place, true)) => {
                let range =
                    (doc.text().rope()).and_then(|rope| encoding.char_range(rope, place.selection));
                if let Some(range) = range {
                    self.focus_in_box(id, range);
                }
            }
            Some((place, false)) => {
                if let Some(place) = self.lsp_place(place, source, encoding, &name) {
                    self.open_place(&place, &name);
                }
            }
            None => self.flash(t!("editor-definition-not-found", name = name)),
        }
    }

    /// 选中文档 `id` 中的 `range`（字符范围）所在代码框中的文字，并把焦点移到该代码框。Vim 模式下只
    /// 移动光标。
    fn focus_in_box(&mut self, id: DocumentId, range: Range<usize>) {
        let Some(joined) = self.lsp.boxes.joined.iter().find(|joined| joined.doc == id) else {
            return;
        };
        let holds = |part: &&Part| (part.start..=part.start + part.len).contains(&range.start);
        let Some(part) = joined.parts.iter().find(holds) else {
            return;
        };
        let (page, start, input) = (joined.page, part.start, part.id.clone());
        self.focus_page_field(page, input.clone());
        let caret_only = self.vim.is_some();
        if let Some(field) = self.focused_page_field().map(|input| &mut input.field) {
            let text = field.text();
            let byte = |at: usize| byte_at(text, at - start);
            let (from, to) = (byte(range.start), byte(range.end));
            field.set_caret(from, false);
            if !caret_only {
                field.set_caret(to, true);
            }
        }
        if let Some(page) = self.plugin_page_mut(page) {
            page.view.reveal = Some(Reveal::Node(input));
        }
        self.request_redraw();
    }

    /// 打开输入条，输入焦点所在代码框中光标处名字的新名称，返回焦点是否在属于某份文档的代码框中。
    pub(super) fn code_box_rename(&mut self) -> bool {
        self.sync_code_boxes();
        let Some(doc) = (self.code_box_document()).and_then(|id| self.editor.document(id)) else {
            return false;
        };
        let name = name_range(doc, doc.selection.head)
            .and_then(|name| Some((name.start, doc.text_range(name.start, name.end)?)))
            .filter(|_| self.typed_any(|caps| caps.interactive.rename));
        let Some((at, old)) = name else {
            self.flash(t!("lsp-rename-unavailable"));
            return true;
        };
        let mut field = TextField::default();
        field.set_text(&old);
        let doc = doc.id;
        self.open_prompt(PromptKind::RenameSymbol { doc, at, old }, field);
        true
    }

    /// 把文档 `id` 中从 `at` 起的名字 `old` 改为 `input`，由第一个支持重命名的服务器给出修改。
    pub(in crate::app) fn submit_code_box_rename(
        &mut self,
        id: DocumentId,
        at: usize,
        old: &str,
        input: &str,
    ) {
        let name = input.trim().to_owned();
        if name.is_empty() || name == old {
            return;
        }
        self.sync_code_boxes();
        let kept = (self.editor.document(id))
            .and_then(|doc| doc.text_range(at, at + old.chars().count()))
            .is_some_and(|text| text == old);
        let server = self.lsp_find_in(id, |key, caps| caps.interactive.rename.then(|| key.clone()));
        let sent = server.filter(|_| kept).is_some_and(|server| {
            let feature = Feature::BoxRename(super::rename::synced(&self.lsp.sessions, &server));
            self.request_lsp_to(id, server, feature, move |doc, caps| {
                let position = caps.encoding.position(doc.text().rope()?, at)?;
                let name = name.clone();
                let rename = InteractiveRequest::Rename { position, name };
                Some(Request::Interactive(rename))
            })
        });
        if !sent {
            self.flash(t!("lsp-rename-unavailable"));
        }
    }

    /// 文档 `id` 的代码框声明的 Python 解释器，没有声明时为 `None`。
    pub(super) fn code_box_python(&self, id: DocumentId) -> Option<&str> {
        let mut joined = self.lsp.boxes.joined.iter();
        joined.find(|joined| joined.doc == id)?.python()
    }

    /// 让查找到的各服务器改用代码框声明的 Python 解释器，与项目的解释器相同时仍共用一个进程。
    pub(super) fn use_code_box_python(&self, probe: &mut Probe) {
        let Some(python) = probe.python.as_deref() else {
            return;
        };
        let python = winc_editor::shell::lsp_native_path(Path::new(python));
        let known = self.lsp_servers();
        for key in (probe.servers.iter_mut()).filter_map(|found| found.server.as_mut().ok()) {
            if configured::reads_python(&known, key)
                && self.lsp_python_for(key).as_ref() != Some(&python)
            {
                key.python = Some(python.clone());
            }
        }
    }
}

impl Boxes {
    /// 各份文档的标识。
    pub(super) fn documents(&self) -> Vec<DocumentId> {
        self.joined.iter().map(|joined| joined.doc).collect()
    }

    /// 是否有代码框拼成的文档。
    pub(super) fn shown(&self) -> bool {
        !self.joined.is_empty()
    }

    /// 返回页面 `page` 中的代码框 `id` 所属的文档和其中的位置。
    fn part(&self, page: DocumentId, id: &str) -> Option<(&Joined, &Part)> {
        (self.joined.iter().filter(|joined| joined.page == page))
            .find_map(|joined| Some((joined, joined.parts.iter().find(|part| part.id == id)?)))
    }

    /// 页面 `page` 的内容或位置改变后重新分组，把需要查找服务器的文档记入 `opened`，返回是否有文档
    /// 不再需要。
    fn regroup(
        &mut self,
        editor: &mut winc_editor::Editor,
        page: &PluginPage,
        opened: &mut Vec<DocumentId>,
    ) -> bool {
        let PageState::Ready(tree) = &page.state else {
            return false;
        };
        let file = page.file.as_deref().and_then(Path::parent);
        let base = file.or(editor.root()).unwrap_or(Path::new(""));
        if (self.seen.get(&page.doc))
            .is_some_and(|(revision, old)| *revision == tree.revision && old == base)
        {
            return false;
        }
        let base = base.to_path_buf();
        self.seen.insert(page.doc, (tree.revision, base.clone()));
        let mut slots: HashMap<&str, usize> = HashMap::new();
        let mut groups: Vec<(PathBuf, &'static winc_syntax::Language, Vec<Part>)> = Vec::new();
        for (id, kind) in tree.inputs() {
            let NodeKind::Input {
                language: Some(language),
                document: Some(spec),
                ..
            } = kind
            else {
                continue;
            };
            if slots.is_empty() {
                let inputs = page.inputs.iter().enumerate();
                slots = inputs.map(|(i, slot)| (slot.id.as_str(), i)).collect();
            }
            let Some(&slot) = slots.get(id) else { continue };
            let path = base.join(&spec.path);
            let part = Part {
                slot,
                id: id.to_owned(),
                spec: Arc::clone(spec),
                revision: None,
                start: 0,
                len: 0,
            };
            match groups.iter_mut().find(|(other, ..)| *other == path) {
                Some((.., parts)) => parts.push(part),
                None if path.is_absolute() => {
                    let language = winc_syntax::fence(language)
                        .unwrap_or_else(|| winc_syntax::detect(&spec.path));
                    groups.push((path, language, vec![part]));
                }
                None => {}
            }
        }
        let before = self.joined.len();
        self.joined.retain(|joined| {
            let path = editor
                .document(joined.doc)
                .and_then(|doc| doc.path.as_ref());
            joined.page != page.doc || groups.iter().any(|(other, ..)| Some(other) == path)
        });
        let dropped = self.joined.len() != before;
        for (path, language, parts) in groups {
            let old = self.joined.iter_mut().find(|joined| {
                let doc = editor.document(joined.doc);
                joined.page == page.doc && doc.and_then(|doc| doc.path.as_ref()) == Some(&path)
            });
            let joined = match old {
                Some(joined) => joined,
                None => {
                    let doc = editor.allocate_id();
                    let mut hidden = Document::from_text(doc, "");
                    hidden.path = Some(path);
                    hidden.line_ending = LineEnding::Lf;
                    editor.hidden.push(hidden);
                    self.joined.push(Joined {
                        doc,
                        page: page.doc,
                        parts: Vec::new(),
                    });
                    self.joined.last_mut().expect("刚加入的文档")
                }
            };
            let python = joined.python().map(str::to_owned);
            joined.arrange(editor, page, parts);
            let mut changed = joined.python() != python.as_deref();
            if let Some(doc) = editor.document_mut(joined.doc)
                && doc.highlighter.language().id != language.id
            {
                doc.choose_language(language);
                changed = true;
            }
            if changed {
                opened.push(joined.doc);
            }
        }
        dropped
    }
}

impl Joined {
    /// 代码框声明的 Python 解释器，各代码框不同时取第一个。
    fn python(&self) -> Option<&str> {
        (self.parts.iter()).find_map(|part| part.spec.python.as_deref())
    }

    /// 改为按 `parts` 拼接。代码框和声明都没有变化时只更新下标。
    fn arrange(&mut self, editor: &mut winc_editor::Editor, page: &PluginPage, parts: Vec<Part>) {
        let same = self.parts.len() == parts.len()
            && (self.parts.iter().zip(&parts)).all(|(a, b)| a.id == b.id && a.spec == b.spec);
        if same {
            for (old, new) in self.parts.iter_mut().zip(parts) {
                old.slot = new.slot;
            }
            return;
        }
        self.parts = parts;
        let mut joined = String::new();
        let mut start = 0;
        for (i, part) in self.parts.iter_mut().enumerate() {
            if i > 0 {
                joined.push('\n');
                start += 1;
            }
            let (text, revision) = page.inputs[part.slot].text();
            let text = masked(text, &part.spec.skip);
            (part.start, part.len, part.revision) = (start, text.chars().count(), revision);
            joined.push_str(&text);
            start += part.len;
        }
        if let Some(doc) = editor.document_mut(self.doc) {
            let old = doc.text().rope().map(ToString::to_string);
            replace(doc, 0, &old.unwrap_or_default(), &joined);
        }
    }

    /// 把改过的代码框的文字写入文档，其后的代码框随之移动。
    fn refresh(&mut self, doc: &mut Document, page: &PluginPage) {
        let mut shift = 0;
        for part in &mut self.parts {
            part.start = part.start.saturating_add_signed(shift);
            let Some(slot) = page.inputs.get(part.slot).filter(|slot| slot.id == part.id) else {
                continue;
            };
            let (text, revision) = slot.text();
            if part.revision == revision {
                continue;
            }
            part.revision = revision;
            let Some(old) = (doc.text().rope())
                .and_then(|rope| rope.get_slice(part.start..part.start + part.len))
                .map(|slice| slice.to_string())
            else {
                continue;
            };
            let text = masked(text, &part.spec.skip);
            replace(doc, part.start, &old, &text);
            let len = text.chars().count();
            shift += len as isize - part.len as isize;
            part.len = len;
        }
    }
}

/// 把文档中从 `start`（字符偏移）起的文字 `old` 改为 `new`，只替换不同的部分。
fn replace(doc: &mut Document, start: usize, old: &str, new: &str) {
    if old == new {
        return;
    }
    let mut change = difference(old, new, old.len());
    change.start += start;
    let head = doc.selection.head;
    doc.apply_changes(vec![change], head, head);
    // 文字以代码框为准，撤销由代码框处理。
    doc.history = Default::default();
}

/// 把 `text` 中不计缩进以 `skip` 的任一项开头的行换成同样长的空格。
fn masked<'a>(text: &'a str, skip: &[String]) -> Cow<'a, str> {
    let skipped = |line: &str| {
        let line = line.trim_start();
        skip.iter().any(|start| line.starts_with(start.as_str()))
    };
    if skip.is_empty() || !text.lines().any(skipped) {
        return Cow::Borrowed(text);
    }
    let blank = |c| if c == '\n' { c } else { ' ' };
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if skipped(line) {
            out.extend(line.chars().map(blank));
        } else {
            out.push_str(line);
        }
    }
    Cow::Owned(out)
}
