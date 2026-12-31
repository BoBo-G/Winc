//! 语义标记的按需查询、后台换算和行内着色叠加。

use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ropey::Rope;
use winc_core::text::MAX_LINE_CHARS;
use winc_editor::ByteEdit;
use winc_editor::diff_view::{DiffView, RIGHT, SideRow};
use winc_lsp::{
    InteractiveRequest, Position, PositionEncoding, Request, SemanticOptions, SemanticTokens,
};
use winc_syntax::{Token, TokenKind};

use super::features::{Feature, Lane};
use super::*;

/// 等待可见范围稳定的时间（毫秒，70）。刚显示的文档不等待。
///
/// 滚动期间合并范围变化，让屏幕上新出现的文字尽快着色。
const RANGE_DELAY: Duration = Duration::from_millis(70);

/// 编辑后等待请求全文语义标记的时长（毫秒，180）。刚显示的文档不等待。
///
/// 避免连续键入时反复重新分析全文，等待期间可先请求可见范围。
const FULL_DELAY: Duration = Duration::from_millis(180);

/// 全文请求被服务器拒绝或超时后，同一文档版本最多重试的次数。
///
/// 服务器加载项目或文本刚修改时会以错误（如 `ContentModified`）拒绝请求。第 n 次重试等待
/// `FULL_DELAY` 的 2ⁿ 倍，4 次共约 5.4 s；加载更久时由服务器加载完成后的刷新请求补上。
const FULL_RETRIES: u32 = 4;

/// 换算为行号和字符列的一条语义标记。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct LineToken {
    /// 标记所在的行。
    pub(in crate::app) line: usize,
    /// 供词法绘制使用的行内范围和种类。
    pub(in crate::app) token: Token,
}

/// 一份已经换算好的语义标记。
#[derive(Debug)]
struct Cache {
    /// 标记对应的文本版本。
    revision: u64,
    /// 该版本文本的行数，用于换算其后修改增减的行。
    lines: usize,
    /// 供下一次增量请求使用的标识。
    result_id: Option<String>,
    /// 供增量合并使用的紧凑整数表示，仅在全文结果可作为增量基准时保留。
    raw: Option<Arc<Vec<u32>>>,
    /// 按行和列排序的标记。
    tokens: Vec<LineToken>,
}

/// 一次换算的结果，键为标记的版本和文档的版本。
type ShiftMemo = ((u64, u64), Option<LineShift>);

/// 单行未换行修改的字符级信息，供当前行在等待新语义标记期间就地调整范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InlineShift {
    /// 编辑在行内的起始字符列。
    start: usize,
    /// 编辑前在行内的结束字符列。
    old_end: usize,
    /// 编辑后在行内的结束字符列。
    new_end: usize,
    /// 新插入的字符是否全部为标识符字符（字母、数字或下划线）。
    word_insert: bool,
}

/// 语义缓存换算结果：在通用行级 [`Shift`] 之外保留单行行内编辑信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineShift {
    shift: Shift,
    inline: Option<InlineShift>,
}

/// 文档上独立保存的全文和可见范围结果。
#[derive(Default)]
struct DocumentTokens {
    /// 最新的全文标记。版本落后时按其后的修改平移使用，并作为增量的基准。
    full: Option<Cache>,
    /// 全文到达前使用的可见标记。
    range: Option<Cache>,
    /// 最近一次换算的修改。绘制每行时复用，不重复查询改动日志。
    shift: Cell<Option<ShiftMemo>>,
    /// 服务器要求刷新后尚未收到新的标记；期间仍显示旧标记。
    stale: bool,
    /// 文本版本不变时，区分服务器要求刷新前后的标记。
    refresh: u64,
}

impl DocumentTokens {
    /// 是否已有对应版本的全文标记。
    fn has_full(&self, revision: u64) -> bool {
        self.full
            .as_ref()
            .is_some_and(|cache| cache.revision == revision)
    }

    /// 返回与文档版本 `revision` 一致的标记，没有时返回较新的旧版本标记。
    fn latest(&self, revision: u64) -> Option<&Cache> {
        let caches = [&self.full, &self.range].into_iter().flatten();
        caches
            .clone()
            .find(|cache| cache.revision == revision)
            .or_else(|| {
                caches
                    .filter(|cache| cache.revision < revision)
                    .max_by_key(|cache| cache.revision)
            })
    }

    /// 返回 `cache` 的版本之后文档经过的修改，多处修改取覆盖各处的范围；改动日志不足以换算时
    /// 返回 `None`。
    fn shift(&self, cache: &Cache, doc: &Document) -> Option<LineShift> {
        let key = (cache.revision, doc.revision);
        if let Some((seen, shift)) = self.shift.get()
            && seen == key
        {
            return shift;
        }
        let shift = (|| {
            let rope = doc.text().rope()?;
            let edit = doc.byte_span_since(cache.revision)?;
            let shift = Shift::new(rope, &edit, cache.lines)?;
            let inline = (shift.first == shift.last && shift.delta == 0)
                .then(|| inline_shift(rope, shift.first, doc.char_span_since(cache.revision)?))
                .flatten();
            Some(LineShift { shift, inline })
        })();
        self.shift.set(Some((key, shift)));
        shift
    }
}

/// 标记的版本之后，文档上一处合并的修改按行换算的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct Shift {
    /// 修改开始的行（从 0 起）。此前的行未变。
    first: usize,
    /// `first` 行中修改之前未变的字符数。
    col: usize,
    /// 修改结束的行（当前文本中的行号，不小于 `first`）。
    last: usize,
    /// 修改之后的行相对标记版本移动的行数，可为负。
    delta: isize,
}

impl Shift {
    /// 由合并的字节修改 `edit`、当前文本和标记版本的行数 `lines` 换算。
    pub(in crate::app) fn new(now: &Rope, edit: &ByteEdit, lines: usize) -> Option<Self> {
        let first = now.try_byte_to_line(edit.new.start).ok()?;
        let col = now.try_byte_to_char(edit.new.start).ok()? - now.line_to_char(first);
        let mut last = now.try_byte_to_line(edit.new.end).ok()?;
        // 在行首插入以换行结尾的内容时，结束处的一行整行来自原文，不属于修改。
        if edit.old.is_empty() && col == 0 && last > first && now.line_to_byte(last) == edit.new.end
        {
            last -= 1;
        }
        let delta = now.len_lines() as isize - lines as isize;
        Some(Self {
            first,
            col,
            last,
            delta,
        })
    }

    /// 返回当前第 `line` 行对应的标记行，以及该行中仍可用的标记的列上限（字符，不含）。
    ///
    /// 修改覆盖的行返回 `None`；修改开始的行只保留修改之前的部分。
    pub(in crate::app) fn map(&self, line: usize) -> Option<(usize, usize)> {
        if line < self.first {
            Some((line, usize::MAX))
        } else if line == self.first {
            Some((line, self.col))
        } else if line <= self.last {
            None
        } else {
            Some((line.checked_add_signed(-self.delta)?, usize::MAX))
        }
    }

    /// 修改覆盖的行（当前文本中的行号）。
    pub(in crate::app) fn edited(&self) -> std::ops::Range<usize> {
        self.first..self.last + 1
    }

    /// 返回标记行 `line` 在当前文本中的行，以及该行中仍可用的标记的列上限（字符，不含），与
    /// [`Shift::map`] 方向相反。整行移到修改之后的行不设上限，修改覆盖的行返回 `None`。
    pub(in crate::app) fn forward(&self, line: usize) -> Option<(usize, usize)> {
        if line < self.first {
            return Some((line, usize::MAX));
        }
        match line.checked_add_signed(self.delta) {
            Some(moved) if moved > self.last => Some((moved, usize::MAX)),
            _ if line == self.first => Some((line, self.col)),
            _ => None,
        }
    }
}

/// 当前视口的语义查询和各文档的缓存。
#[derive(Default)]
pub(super) struct Semantic {
    /// 最新观察到的文档与版本。
    source: Option<(DocumentId, u64)>,
    /// 下一次全文请求的时间。
    full_due: Option<Instant>,
    /// 当前文档版本已失败的全文请求数，不超过 [`FULL_RETRIES`]。
    full_failures: u32,
    /// 当前要求覆盖的可见行范围。
    visible: Range<usize>,
    /// 下一次范围请求的时间。
    range_due: Option<Instant>,
    /// 各文档的语义标记和刷新状态。
    entries: HashMap<DocumentId, DocumentTokens>,
}

/// 后台线程已解码并换算列单位的标记。
#[derive(Debug)]
pub(crate) struct SemanticResult {
    /// 响应来自哪一次服务器运行。
    wake: u64,
    /// 标记所属文档。
    doc: DocumentId,
    /// 发出请求时的文本版本。
    revision: u64,
    /// 开始换算时的刷新序号。
    refresh: u64,
    /// 可见范围请求所覆盖的行。全文请求为 `None`。
    range: Option<Range<usize>>,
    /// 校验通过的标记。
    cache: Option<Cache>,
    /// 是否需要在增量无效时重新请求全文。
    delta: bool,
}

/// 当前应调度语义标记的目标服务器、能力、文档版本和可见行范围。
struct SemanticTarget {
    key: ServerKey,
    full: bool,
    range: bool,
    delta: bool,
    source: (DocumentId, u64),
    visible: Range<usize>,
}

impl App {
    /// 从差异候选 `(view, side, pos, area)` 中选出首个需要全文请求的语义标记目标；都已有最新
    /// 全文时回退到首个可用候选。
    fn pick_diff_semantic_target<'a>(
        &self,
        candidates: impl IntoIterator<Item = (&'a DiffView, usize, f64, cpui_render::Rect)>,
    ) -> Option<SemanticTarget> {
        let needs_full = |id: DocumentId, rev: u64| {
            self.lsp
                .semantic
                .entries
                .get(&id)
                .is_none_or(|e| !e.has_full(rev) || e.stale)
        };
        let mut fallback = None;
        let mut chosen = None;
        for (view, side, pos, area) in candidates {
            let Some(doc) = self.diff_shown_document(view, side) else {
                continue;
            };
            let Some((key, caps)) = self.semantic_server_for(doc.id) else {
                continue;
            };
            let pick = (view, side, pos, area, doc.id, doc.revision, key, caps);
            if needs_full(doc.id, doc.revision) {
                chosen = Some(pick);
                break;
            }
            if fallback.is_none() {
                fallback = Some(pick);
            }
        }
        let (view, side, pos, area, id, revision, key, (full, range, delta)) =
            chosen.or(fallback)?;
        let visible_rows =
            f64::from(crate::app::diff::diff_body_height(area, view) / self.fonts.line_height)
                .max(1.0);
        let visible = diff_visible_lines(view, side, pos.max(0.0), visible_rows);
        Some(SemanticTarget {
            key,
            full,
            range,
            delta,
            source: (id, revision),
            visible,
        })
    }

    /// 语义标记只取第一个支持的服务器：各服务器的标记类型表不同，增量依赖同一服务器的结果。
    fn semantic_server_for(&self, id: DocumentId) -> Option<(ServerKey, (bool, bool, bool))> {
        self.lsp_find_in(id, |key, caps| {
            let options = caps.interactive.semantic.as_ref()?;
            Some((key.clone(), (options.full, options.range, options.delta)))
        })
    }

    /// 解析当前应调度语义标记的目标服务器、能力、文档版本和可见行范围。
    fn semantic_target(&self) -> Option<SemanticTarget> {
        let active = self.editor.active()?;
        if let Some(view) = active.diff.as_deref() {
            let sides = if view.file_pair.is_some() {
                let primary = view
                    .editing
                    .or_else(|| view.read_caret().map(|(s, _)| s))
                    .unwrap_or(RIGHT);
                [Some(primary), Some(1 - primary)]
            } else {
                [Some(RIGHT), None]
            };
            return self.pick_diff_semantic_target(
                sides
                    .into_iter()
                    .flatten()
                    .map(|side| (view, side, active.scroll_line, self.layout.editor)),
            );
        }
        if self.combined_active() {
            let tab = self.combined_tab()?;
            let starts = self.combined_starts();
            let len = tab.sections.len();
            let order = tab
                .current
                .into_iter()
                .filter(|&i| i < len)
                .chain((0..len).filter(|&i| Some(i) != tab.current));
            let candidates = order.filter_map(|i| {
                let crate::app::git::combined::Body::Ready(view) = &tab.sections[i].body else {
                    return None;
                };
                let (area, pos, true) = self.section_frame_in(&starts, i)? else {
                    return None;
                };
                Some((view.as_ref(), RIGHT, pos, area))
            });
            return self.pick_diff_semantic_target(candidates);
        }
        let (key, (full, range, delta)) = self.semantic_server_for(active.id)?;
        let first = active.scroll_line.max(0.0).floor() as usize;
        let top = active.line_of_row(first);
        let bottom = active.line_of_row(first + self.visible_lines()).max(top);
        Some(SemanticTarget {
            key,
            full,
            range,
            delta,
            source: (active.id, active.revision),
            visible: top..bottom + 1,
        })
    }

    /// `id` 对应的文档当前是否显示在任一窗格的活动标签中（含普通差异和「未提交的更改」）。
    pub(in crate::app) fn document_displayed(&self, id: DocumentId) -> bool {
        self.editor
            .active()
            .map(|doc| doc.id)
            .into_iter()
            .chain(
                self.editor
                    .panes
                    .others
                    .iter()
                    .filter_map(|pane| pane.active),
            )
            .any(|tab_id| self.tab_displayed_document(tab_id, id).is_some())
    }

    /// 编辑时更新全文请求的计时，滚动时仅请求新的可见范围。
    pub(super) fn lsp_semantic_tick(&mut self, now: Instant) -> Option<Instant> {
        let SemanticTarget {
            key,
            full,
            range: supports_range,
            delta,
            source,
            visible,
        } = self.semantic_target()?;
        let state = &mut self.lsp.semantic;
        let changed = state.source != Some(source);
        if changed || state.visible != visible {
            // 首次请求尚未返回时也可能收到刷新通知，提前记录文档以合并连续的刷新请求。
            let entry = state.entries.entry(source.0).or_default();
            let has_full = entry.has_full(source.1);
            let shown = !entry.stale && state.source.is_none_or(|(id, _)| id != source.0);
            let after = |delay| if shown { now } else { now + delay };
            state.visible = visible.clone();
            state.range_due = (supports_range && !has_full).then_some(after(RANGE_DELAY));
            if changed {
                state.source = Some(source);
                state.full_failures = 0;
                state.full_due = (full && (!has_full || entry.stale)).then_some(after(FULL_DELAY));
                self.cancel_lsp(Lane::SemanticFull);
            }
            self.cancel_lsp(Lane::SemanticRange);
        }
        if self.lsp.semantic.range_due.is_some_and(|due| now >= due) {
            self.lsp.semantic.range_due = None;
            let feature = Feature::SemanticRange(visible.clone());
            self.request_lsp_to(source.0, key.clone(), feature, move |doc, caps| {
                let rope = doc.text().rope()?;
                let start = Position {
                    line: visible.start,
                    character: 0,
                };
                let end = caps.encoding.position(
                    rope,
                    rope.try_line_to_char(visible.end)
                        .unwrap_or(rope.len_chars()),
                )?;
                Some(Request::Interactive(InteractiveRequest::SemanticRange(
                    winc_lsp::Range { start, end },
                )))
            });
        }
        if self.lsp.semantic.full_due.is_some_and(|due| now >= due) {
            self.lsp.semantic.full_due = None;
            let previous = delta
                .then(|| {
                    self.lsp
                        .semantic
                        .entries
                        .get(&source.0)?
                        .full
                        .as_ref()?
                        .result_id
                        .clone()
                })
                .flatten();
            self.request_lsp_to(source.0, key, Feature::SemanticFull, move |_, _| {
                Some(Request::Interactive(InteractiveRequest::SemanticFull(
                    previous.clone(),
                )))
            });
        }
        self.lsp
            .semantic
            .range_due
            .into_iter()
            .chain(self.lsp.semantic.full_due)
            .min()
    }

    /// 在后台把服务器的整数数组换算成按行查找的字符范围。
    pub(super) fn lsp_semantic_result(
        &mut self,
        wake: u64,
        pending: &features::Pending,
        tokens: SemanticTokens,
        range: Option<Range<usize>>,
    ) {
        let state = &self.lsp.semantic;
        // 同一批消息中可能既有刷新通知又有旧请求的响应。
        if state.source != Some((pending.doc, pending.revision)) {
            return;
        }
        let Some(entry) = state.entries.get(&pending.doc) else {
            return;
        };
        let refresh = entry.refresh;
        let Some(rope) = self
            .editor
            .document(pending.doc)
            .and_then(|doc| doc.text().rope())
            .cloned()
        else {
            return;
        };
        let hub = self.lsp_hub();
        let options = (hub.borrow().servers())
            .find(|(_, server)| server.wake == wake)
            .and_then(|(_, server)| server.caps.as_ref()?.interactive.semantic.clone());
        let Some(options) = options else {
            return;
        };
        let previous = entry
            .full
            .as_ref()
            .filter(|_| range.is_none())
            .and_then(|cache| cache.raw.clone());
        let (doc, revision, encoding) = (pending.doc, pending.revision, pending.encoding);
        let work = move || {
            let delta = matches!(tokens, SemanticTokens::Delta { .. });
            let keep_raw = range.is_none() && options.delta;
            let cache = decode(
                tokens,
                previous.as_deref().map(Vec::as_slice),
                &options,
                &rope,
                encoding,
                revision,
                keep_raw,
            );
            SemanticResult {
                wake,
                doc,
                revision,
                refresh,
                range,
                cache,
                delta,
            }
        };
        if let Some(proxy) = self.link.proxy.clone() {
            winc_editor::background::spawn(move || {
                let _ =
                    proxy.send_event(UserEvent::LspTask(Box::new(Background::Semantic(work()))));
            });
        } else {
            self.accept_lsp_semantic(work());
        }
    }

    /// 仅在文档及服务器版本仍匹配时接收标记。
    pub(super) fn accept_lsp_semantic(&mut self, result: SemanticResult) {
        if !self
            .editor
            .document(result.doc)
            .is_some_and(|doc| doc.revision == result.revision && doc.lsp_attached())
            || !(self.link.shared.lsp.borrow().find(result.wake)).is_some_and(|(key, _)| {
                (self.lsp.sessions.get(key)).is_some_and(|s| s.documents.contains_key(&result.doc))
            })
        {
            return;
        }
        let state = &mut self.lsp.semantic;
        let Some(entry) = state.entries.get_mut(&result.doc) else {
            return;
        };
        let current = state.source == Some((result.doc, result.revision));
        // 后台换算期间即使文档版本未变，服务器也可能已要求重新刷新。
        if entry.refresh != result.refresh {
            return;
        }
        let Some(cache) = result.cache else {
            if result.delta {
                entry.full = None;
                if current {
                    state.full_due = Some(Instant::now());
                }
            }
            return;
        };
        if let Some(range) = &result.range {
            if !current || *range != state.visible || entry.has_full(result.revision) {
                return;
            }
            entry.range = Some(cache);
        } else {
            entry.full = Some(cache);
            entry.range = None;
        }
        entry.stale = false;
        if current && result.range.is_none() {
            state.range_due = None;
            self.cancel_lsp(Lane::SemanticRange);
        }

        if self.document_displayed(result.doc) {
            self.request_redraw();
        }
    }

    /// 全文请求被服务器拒绝或超时后，按倍增的间隔重新请求，同一文档版本至多 [`FULL_RETRIES`] 次。
    pub(super) fn lsp_semantic_failed(&mut self, pending: &features::Pending) {
        let state = &mut self.lsp.semantic;
        if state.source != Some((pending.doc, pending.revision))
            || state.full_due.is_some()
            || state.full_failures >= FULL_RETRIES
        {
            return;
        }
        state.full_failures += 1;
        state.full_due = Some(Instant::now() + FULL_DELAY * (1 << state.full_failures));
    }

    /// 把 `docs` 的标记记为过期并重新请求当前文档的语义标记；新标记到达前仍显示旧标记。
    pub(super) fn refresh_semantic(&mut self, docs: &[DocumentId]) {
        let state = &mut self.lsp.semantic;
        for doc in docs {
            if let Some(entry) = state.entries.get_mut(doc) {
                entry.stale = true;
                entry.refresh = entry.refresh.wrapping_add(1);
            }
            // 清除记录的来源后，下一次计时按文档已切换处理，取消进行中的请求并重新排定。
            if state.source.is_some_and(|(id, _)| id == *doc) {
                state.source = None;
            }
        }
    }

    /// 在词法着色 `tokens` 上按顺序叠加语言服务器的语义标记和插件颜色。
    pub(crate) fn overlay_highlight_line(
        &self,
        doc: &Document,
        line: usize,
        from: usize,
        len: usize,
        tokens: &mut Vec<Token>,
        merged: &mut Vec<Token>,
    ) {
        if doc.lsp_attached() {
            self.lsp_highlight_line(doc, line, from, len, tokens, merged);
        }
        self.plugin_highlight_line(doc, line, (from, len), tokens, merged);
    }

    /// 只查询一条可见行，并覆盖该行词法结果中对应的范围。
    pub(crate) fn lsp_highlight_line(
        &self,
        doc: &Document,
        line: usize,
        from: usize,
        len: usize,
        tokens: &mut Vec<Token>,
        merged: &mut Vec<Token>,
    ) {
        let Some(entry) = self.lsp.semantic.entries.get(&doc.id) else {
            return;
        };
        let Some(cache) = entry.latest(doc.revision) else {
            return;
        };
        // 新结果到达之前，旧标记按其后的修改平移；单行修改按字符调整当前行标记。
        let (mapped_line, limit, inline) = if cache.revision == doc.revision {
            (line, usize::MAX, None)
        } else {
            let Some(shifted) = entry.shift(cache, doc) else {
                return;
            };
            if line == shifted.shift.first
                && let Some(inline) = shifted.inline
            {
                (line, usize::MAX, Some(inline))
            } else {
                let Some((mapped_line, limit)) = shifted.shift.map(line) else {
                    return;
                };
                (mapped_line, limit, None)
            }
        };
        let start = cache
            .tokens
            .partition_point(|token| token.line < mapped_line);
        let end = cache
            .tokens
            .partition_point(|token| token.line <= mapped_line);
        let row = &cache.tokens[start..end];
        if let Some(inline) = inline {
            let mut adjusted = Vec::with_capacity(row.len());
            adjust_inline_tokens(row, inline, &mut adjusted);
            overlay(tokens, merged, &adjusted, from, len);
        } else {
            let row = &row[..row.partition_point(|token| token.token.end <= limit)];
            overlay(tokens, merged, row, from, len);
        }
    }

    /// 文档分离时丢弃该文档的标记和增量标识。
    pub(super) fn forget_semantic(&mut self, doc: DocumentId) {
        self.lsp.semantic.entries.remove(&doc);
        if self
            .lsp
            .semantic
            .source
            .is_some_and(|source| source.0 == doc)
        {
            self.lsp.semantic.source = None;
        }
    }
}

/// 返回差异 `view` 第 `side` 侧当前视口覆盖的文本行范围（半开区间）。
fn diff_visible_lines(view: &DiffView, side: usize, pos: f64, visible_rows: f64) -> Range<usize> {
    let rows = &view.rows[side];
    if rows.is_empty() {
        return 0..1;
    }
    let last_idx = rows.len() - 1;
    let start = view.row_under(side, pos, visible_rows, 0.0).min(last_idx);
    let end = view
        .row_under(side, pos, visible_rows, visible_rows)
        .min(last_idx)
        .max(start);
    let slice = &rows[start..=end];
    let line_of = |row: &SideRow| match *row {
        SideRow::Line { line, .. } => Some(line),
        SideRow::Fold { .. } => None,
    };
    if let (Some(first), Some(last)) = (
        slice.iter().find_map(line_of),
        slice.iter().rev().find_map(line_of),
    ) {
        return first..last + 1;
    }
    match &rows[start] {
        SideRow::Fold { lines, .. } => lines.start..lines.start + 1,
        SideRow::Line { line, .. } => *line..*line + 1,
    }
}

/// 由单行字符级修改范围构造 [`InlineShift`]。
fn inline_shift(rope: &Rope, line: usize, chars: ByteEdit) -> Option<InlineShift> {
    let base = rope.try_line_to_char(line).ok()?;
    let start = chars.old.start.checked_sub(base)?;
    let old_end = chars.old.end.checked_sub(base)?;
    let new_end = chars.new.end.checked_sub(base)?;
    let word_insert = chars.new.start < chars.new.end
        && chars.new.end <= rope.len_chars()
        && rope
            .slice(chars.new.start..chars.new.end)
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_');
    Some(InlineShift {
        start,
        old_end,
        new_end,
        word_insert,
    })
}

/// 按单行行内编辑 `inline` 调整该行已有的语义标记：受影响标识符就地伸缩，后续未改动标记
/// 按字符差值平移，非标识符字符插入时不向其染出语义颜色。
fn adjust_inline_tokens(row: &[LineToken], inline: InlineShift, out: &mut Vec<LineToken>) {
    out.clear();
    let col_delta = inline.new_end as isize - inline.old_end as isize;
    let pure_insert = inline.old_end == inline.start && inline.new_end > inline.start;
    let pure_delete = inline.new_end == inline.start;
    for &item in row {
        let mut t = item.token;
        if t.end <= inline.start {
            if t.end == inline.start && pure_insert && inline.word_insert {
                t.end = inline.new_end;
            }
            out.push(LineToken { token: t, ..item });
        } else if t.start >= inline.old_end {
            let (Some(start), Some(end)) = (
                t.start.checked_add_signed(col_delta),
                t.end.checked_add_signed(col_delta),
            ) else {
                continue;
            };
            t.start = start;
            t.end = end;
            out.push(LineToken { token: t, ..item });
        } else if pure_delete || inline.word_insert {
            let new_start = if inline.start <= t.start {
                inline.new_end
            } else {
                t.start
            };
            let new_end = if inline.old_end <= t.end {
                let Some(end) = t.end.checked_add_signed(col_delta) else {
                    continue;
                };
                end
            } else {
                inline.start
            };
            if new_start < new_end {
                t.start = new_start;
                t.end = new_end;
                out.push(LineToken { token: t, ..item });
            }
        } else if t.start < inline.start {
            t.end = inline.start;
            out.push(LineToken { token: t, ..item });
        }
    }
}

/// 校验增量的界限后在原数组上合并。多个编辑的位置均以原数组为准。
fn delta_data(previous: &[u32], mut edits: Vec<winc_lsp::SemanticEdit>) -> Option<Vec<u32>> {
    edits.sort_by_key(|edit| edit.start);
    let mut check = 0_usize;
    let mut deleted = 0_usize;
    let mut inserted = 0_usize;
    for edit in &edits {
        if edit.start < check {
            return None;
        }
        check = edit.start.checked_add(edit.delete)?;
        if check > previous.len() {
            return None;
        }
        deleted += edit.delete;
        inserted = inserted.checked_add(edit.data.len())?;
    }
    let len = (previous.len() - deleted).checked_add(inserted)?;
    let mut data = Vec::with_capacity(len);
    let mut from = 0;
    for edit in edits {
        data.extend_from_slice(&previous[from..edit.start]);
        from = edit.start + edit.delete;
        data.extend(edit.data);
    }
    data.extend_from_slice(&previous[from..]);
    Some(data)
}

/// 将压缩的相对位置解码成行内字符范围，忽略无法映射样式的类别。
fn decode(
    tokens: SemanticTokens,
    previous: Option<&[u32]>,
    options: &SemanticOptions,
    rope: &Rope,
    encoding: PositionEncoding,
    revision: u64,
    keep_raw: bool,
) -> Option<Cache> {
    let (result_id, mut raw) = match tokens {
        SemanticTokens::Full { id, data } => (id, data),
        SemanticTokens::Delta { id, edits } => (id, delta_data(previous?, edits)?),
    };
    if !raw.len().is_multiple_of(5) {
        return None;
    }
    let kinds: Vec<_> = options.types.iter().map(|name| token_kind(name)).collect();
    let bit = |name| {
        options
            .modifiers
            .iter()
            .position(|item| item == name)
            .and_then(|n| 1_u32.checked_shl(n as u32))
            .unwrap_or(0)
    };
    let builtin = bit("defaultLibrary");
    let readonly = bit("readonly");
    let inactive = bit("inactive");
    let mut line = 0_usize;
    let mut col = 0_usize;
    let mut out: Vec<LineToken> = Vec::with_capacity(raw.len() / 5);
    for [down, offset, len, kind, bits] in raw.as_chunks::<5>().0 {
        line = line.checked_add(*down as usize)?;
        // 标记按行排列：行号超出当前文本（结果已经过时）时其后的也都超出。`offset` 此时取文末，
        // 不能据此判断。
        if line >= rope.len_lines() {
            break;
        }
        col = if *down == 0 {
            col.checked_add(*offset as usize)?
        } else {
            *offset as usize
        };
        // 条件编译中未启用的代码按注释着色，不论类别是否认识。标准库来源不改变函数、命名空间等
        // 类别。
        let mut kind = match kinds.get(*kind as usize) {
            Some(_) if bits & inactive != 0 => TokenKind::Comment,
            Some(Some(kind)) => *kind,
            _ => continue,
        };
        if bits & readonly != 0 && matches!(kind, TokenKind::Variable | TokenKind::Property) {
            kind = TokenKind::Constant;
        } else if bits & builtin != 0 && matches!(kind, TokenKind::Type | TokenKind::Variable) {
            kind = TokenKind::Builtin;
        }
        let Some(start) = encoding.offset(
            rope,
            Position {
                line,
                character: col,
            },
        ) else {
            continue;
        };
        let Some(end) = encoding.offset(
            rope,
            Position {
                line,
                character: col.checked_add(*len as usize)?,
            },
        ) else {
            continue;
        };
        let line_start = rope.line_to_char(line);
        let (start, end) = (start - line_start, end - line_start);
        if start < end
            && !out
                .last()
                .is_some_and(|last| last.line == line && last.token.end > start)
        {
            out.push(LineToken {
                line,
                token: Token { start, end, kind },
            });
        }
    }
    out.shrink_to_fit();
    let (result_id, raw) = if keep_raw && result_id.is_some() {
        raw.shrink_to_fit();
        (result_id, Some(Arc::new(raw)))
    } else {
        (None, None)
    };
    Some(Cache {
        revision,
        lines: rope.len_lines(),
        result_id,
        raw,
        tokens: out,
    })
}

/// 将服务器的标记类别映射到主题槽位，包括标准类别和常用扩展类别中含义明确的几种。
///
/// 类型别名、联合和概念按类型着色；内置类型归内建槽位；其余无固定含义的扩展类别保留词法着色。
pub(in crate::app) fn token_kind(name: &str) -> Option<TokenKind> {
    use TokenKind as K;
    Some(match name {
        "namespace" | "module" => K::Namespace,
        "type" | "class" | "enum" | "interface" | "struct" | "typeParameter" | "typeAlias"
        | "typedef" | "union" | "concept" => K::Type,
        "builtinType" | "primitive" => K::Builtin,
        "parameter" | "templateParameter" | "macroParameter" => K::Parameter,
        "variable" => K::Variable,
        "property" | "event" | "field" => K::Property,
        "enumMember" => K::Variant,
        "function" | "method" | "member" => K::Function,
        "macro" => K::Macro,
        "keyword" | "modifier" | "selfParameter" | "clsParameter" => K::Keyword,
        "comment" => K::Comment,
        "string" | "regexp" | "character" | "header" | "formatSpecifier" => K::String,
        "escape" => K::Escape,
        "number" => K::Number,
        "operator" => K::Operator,
        "decorator" | "directive" => K::Decorator,
        "attribute" => K::Attribute,
        "label" => K::Tag,
        _ => return None,
    })
}

/// 把一行中与显示范围 `from..from + len`（字符，相对行首）相交的标记叠加到词法结果上。
///
/// 范围截止于 [`MAX_LINE_CHARS`]，与词法着色的上限相同；按二分查找定位，只遍历范围内的标记。
pub(in crate::app) fn overlay(
    tokens: &mut Vec<Token>,
    merged: &mut Vec<Token>,
    row: &[LineToken],
    from: usize,
    len: usize,
) {
    let to = from.saturating_add(len).min(MAX_LINE_CHARS);
    if to <= from {
        return;
    }
    // 同一行的标记按起点排列且互不重叠，终点同样有序。
    let start = row.partition_point(|token| token.token.end <= from);
    let end = row
        .partition_point(|token| token.token.start < to)
        .max(start);
    if start < end {
        merge(tokens, merged, &row[start..end], from, to - from);
    }
}

/// 线性合并两组有序标记，保留语义范围之间的词法颜色。
fn merge(
    tokens: &mut Vec<Token>,
    merged: &mut Vec<Token>,
    semantic: &[LineToken],
    from: usize,
    len: usize,
) {
    merged.clear();
    let mut lexer = tokens.drain(..).peekable();
    for item in semantic {
        let mut item = item.token;
        item.start = item.start.saturating_sub(from);
        item.end = item.end.saturating_sub(from).min(len);
        if item.start >= item.end {
            continue;
        }
        while let Some(token) = lexer.peek_mut().filter(|token| token.start < item.end) {
            if token.start < item.start {
                merged.push(Token {
                    end: token.end.min(item.start),
                    ..*token
                });
            }
            if token.end > item.end {
                token.start = item.end;
                break;
            }
            lexer.next();
        }
        merged.push(item);
    }
    merged.extend(lexer);
    std::mem::swap(tokens, merged);
}

/// 回归：行号超出当前文本的标记（结果已经过时）略去，此前的照常解码，不因行号越界而崩溃。
#[cfg(test)]
#[test]
fn tokens_beyond_the_text_are_dropped() {
    let options = SemanticOptions {
        types: vec!["function".into()],
        modifiers: vec![],
        full: true,
        delta: false,
        range: false,
    };
    let rope = Rope::from_str("fn alpha() {}");
    let tokens = SemanticTokens::Full {
        id: None,
        data: vec![0, 3, 5, 0, 0, 39, 0, 4, 0, 0],
    };
    let cache = decode(
        tokens,
        None,
        &options,
        &rope,
        PositionEncoding::Utf16,
        1,
        false,
    )
    .unwrap();
    assert_eq!(cache.tokens.len(), 1);
    assert_eq!(cache.tokens[0].line, 0);
}

/// 检查范围缓存释放原始数组、全文增量基准保留并收缩缓冲区，且后续增量仍可合并。
#[cfg(test)]
#[test]
fn range_cache_drops_raw_data_while_full_delta_base_applies_edits() {
    let options = SemanticOptions {
        types: vec!["function".into(), "variable".into(), "unknown".into()],
        modifiers: vec![],
        full: true,
        delta: true,
        range: true,
    };
    let rope = Rope::from_str("fn alpha(beta) {}\n");
    let mut padded = Vec::with_capacity(64);
    padded.extend_from_slice(&[
        0, 3, 5, 0, 0, // alpha，对应 Function
        0, 6, 4, 1, 0, // beta，对应 Variable
        0, 5, 1, 2, 0, // 未映射类别，解码时跳过
    ]);

    // 范围缓存不作为增量基准，解码后释放原始数组并收缩标记缓冲。
    let range = decode(
        SemanticTokens::Full {
            id: Some("range-1".into()),
            data: padded.clone(),
        },
        None,
        &options,
        &rope,
        PositionEncoding::Utf32,
        1,
        false,
    )
    .unwrap();
    assert!(range.raw.is_none());
    assert!(range.result_id.is_none());
    assert_eq!(range.tokens.len(), 2);
    assert_eq!(range.tokens.capacity(), range.tokens.len());
    assert_eq!(
        range.tokens[0].token,
        Token {
            start: 3,
            end: 8,
            kind: TokenKind::Function,
        }
    );
    assert_eq!(
        range.tokens[1].token,
        Token {
            start: 9,
            end: 13,
            kind: TokenKind::Variable,
        }
    );

    // 缺少标识的全文结果同样无法用于增量，不保留原始数组。
    let full_without_id = decode(
        SemanticTokens::Full {
            id: None,
            data: padded.clone(),
        },
        None,
        &options,
        &rope,
        PositionEncoding::Utf32,
        1,
        true,
    )
    .unwrap();
    assert!(full_without_id.raw.is_none());
    assert!(full_without_id.result_id.is_none());
    assert_eq!(full_without_id.tokens.len(), 2);
    assert_eq!(
        full_without_id.tokens.capacity(),
        full_without_id.tokens.len()
    );

    // 带标识的全文结果保留紧凑原始数组，并收缩到实际长度。
    let full = decode(
        SemanticTokens::Full {
            id: Some("v1".into()),
            data: padded,
        },
        None,
        &options,
        &rope,
        PositionEncoding::Utf32,
        1,
        true,
    )
    .unwrap();
    assert_eq!(full.result_id.as_deref(), Some("v1"));
    let raw = full.raw.as_ref().unwrap();
    assert_eq!(raw.len(), 15);
    assert_eq!(raw.capacity(), raw.len());
    assert_eq!(full.tokens.len(), 2);
    assert_eq!(full.tokens.capacity(), full.tokens.len());

    // 基于全文原始数组应用增量，把 beta 改为 Function 并新增标记。
    let updated_rope = Rope::from_str("fn alpha(beta) { gamma }\n");
    let delta = decode(
        SemanticTokens::Delta {
            id: Some("v2".into()),
            edits: vec![
                winc_lsp::SemanticEdit {
                    start: 8,
                    delete: 1,
                    data: vec![0],
                },
                winc_lsp::SemanticEdit {
                    start: 15,
                    delete: 0,
                    data: vec![0, 3, 5, 1, 0],
                },
            ],
        },
        Some(raw.as_slice()),
        &options,
        &updated_rope,
        PositionEncoding::Utf32,
        2,
        true,
    )
    .unwrap();
    assert_eq!(delta.result_id.as_deref(), Some("v2"));
    let delta_raw = delta.raw.as_ref().unwrap();
    assert_eq!(delta_raw.len(), 20);
    assert_eq!(delta_raw.capacity(), delta_raw.len());
    assert_eq!(delta.tokens.len(), 3);
    assert_eq!(delta.tokens.capacity(), delta.tokens.len());
    assert_eq!(delta.tokens[1].token.kind, TokenKind::Function);
    assert_eq!(
        delta.tokens[2].token,
        Token {
            start: 17,
            end: 22,
            kind: TokenKind::Variable,
        }
    );

    // 越界或重叠的增量编辑会被拒绝。
    assert!(
        decode(
            SemanticTokens::Delta {
                id: Some("v3".into()),
                edits: vec![
                    winc_lsp::SemanticEdit {
                        start: 0,
                        delete: 10,
                        data: vec![],
                    },
                    winc_lsp::SemanticEdit {
                        start: 5,
                        delete: 5,
                        data: vec![],
                    },
                ],
            },
            Some(delta_raw.as_slice()),
            &options,
            &updated_rope,
            PositionEncoding::Utf32,
            3,
            true,
        )
        .is_none()
    );
}

#[cfg(test)]
#[test]
fn inline_semantic_shift_preserves_and_translates_same_line_tokens() {
    let tok = |start, end, kind| LineToken {
        line: 0,
        token: Token { start, end, kind },
    };
    // `<AppEmptyState v-if="loadError" />`
    let row = [
        tok(1, 14, TokenKind::Type),      // AppEmptyState
        tok(21, 30, TokenKind::Variable), // loadError
    ];
    let mut out = Vec::new();

    // 在标识符末尾输入两个标识符字符 `11`：组件名延伸，后续 loadError 右移 2 列。
    adjust_inline_tokens(
        &row,
        InlineShift {
            start: 14,
            old_end: 14,
            new_end: 16,
            word_insert: true,
        },
        &mut out,
    );
    assert_eq!(
        out,
        [
            tok(1, 16, TokenKind::Type),
            tok(23, 32, TokenKind::Variable)
        ]
    );

    // 删除标识符末尾 1 个字符：组件名缩短，后续 loadError 左移 1 列且保持语义色。
    adjust_inline_tokens(
        &row,
        InlineShift {
            start: 13,
            old_end: 14,
            new_end: 13,
            word_insert: false,
        },
        &mut out,
    );
    assert_eq!(
        out,
        [
            tok(1, 13, TokenKind::Type),
            tok(20, 29, TokenKind::Variable)
        ]
    );

    // 在标识符末尾插入非标识符字符（空格）：不向空格染出组件名颜色，后续标记右移 1 列。
    adjust_inline_tokens(
        &row,
        InlineShift {
            start: 14,
            old_end: 14,
            new_end: 15,
            word_insert: false,
        },
        &mut out,
    );
    assert_eq!(
        out,
        [
            tok(1, 14, TokenKind::Type),
            tok(22, 31, TokenKind::Variable)
        ]
    );

    // 删除前置中文字符（1 字符）后，按字符列左移后续语义标记。
    let cjk_row = [tok(3, 12, TokenKind::Variable)];
    adjust_inline_tokens(
        &cjk_row,
        InlineShift {
            start: 0,
            old_end: 1,
            new_end: 0,
            word_insert: false,
        },
        &mut out,
    );
    assert_eq!(out, [tok(2, 11, TokenKind::Variable)]);
}
