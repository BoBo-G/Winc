//! 不是文档的文字：Vim 层在其副本上执行命令，再把结果写回原处。
//!
//! 差异视图中只读的一侧使用只读副本，选区写回差异视图。修改类命令因副本只读而被拒绝，右侧是
//! 工作区中的文件时改在该文件的文档中重新执行：此时才打开文件。插件页面中的代码框见
//! [`super::field`]。

use crate::app::scroll::set_scroll_line;
use ropey::Rope;
use winc_core::{Lines, Selection};
use winc_editor::diff_view::{DiffView, ReadSelection};
use winc_editor::{Document, DocumentId};

use super::host::{View, visible_lines};
use super::{CaretShape, VimState};
use crate::app::{App, Focus, PromptKind};
use winc_i18n::t;
use winc_vim::{Key, Message, Mode};

/// 副本对应的文字。
#[derive(Debug, Clone)]
pub(super) enum Source {
    /// 差异中只读的一侧，以及创建副本时该侧的文本，用于发现差异视图换了文本。
    Diff(usize, Rope),
    /// 插件页面中的代码框，以标识区分。
    Field(u64),
}

impl Source {
    /// 两者是否为同一处文字。
    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Diff(side, text), Self::Diff(other, now)) => {
                side == other && text.is_instance(now)
            }
            (Self::Field(field), Self::Field(other)) => field == other,
            _ => false,
        }
    }
}

/// 差异中只读一侧或插件页面中代码框的副本。
pub(super) struct Side {
    /// 差异所在的标签，或代码框所在的页面。
    pub(super) tab: DocumentId,
    /// 副本对应的文字。
    pub(super) source: Source,
    /// 文字的副本，其选区即原处的选区。
    pub(super) doc: Document,
    /// 副本与代码框上一次一致时的状态，差异中不使用。
    pub(super) synced: Option<super::field::Synced>,
    /// Vim 层上一次空闲（普通模式、没有未完成的按键与输入条）之后在该侧按下的键，以及各键是否
    /// 经过用户的映射。
    keys: Vec<(Key, bool)>,
    /// 按下 `keys` 中第一个键之前副本的选区。
    start: Selection,
}

impl Side {
    /// 同一标签同一侧且文本没有换过，或同一个代码框时，沿用原来的副本和标记。
    fn matches(&self, tab: DocumentId, source: &Source) -> bool {
        self.tab == tab && self.source.is(source)
    }

    /// 是否为插件页面中代码框的副本。
    pub(super) fn in_field(&self) -> bool {
        matches!(self.source, Source::Field(_))
    }

    /// 记下按下的键 `key` 及其是否经过映射，之前没有记下的键时同时记下此刻的选区。
    pub(super) fn record(&mut self, key: Key, remap: bool) {
        if self.keys.is_empty() {
            self.start = self.doc.selection;
        }
        self.keys.push((key, remap));
    }
}

/// 离开之后保留的副本数上限。
const MAX_PARKED: usize = 32;

impl std::fmt::Debug for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Side")
            .field("tab", &self.tab)
            .field("in_field", &self.in_field())
            .finish_non_exhaustive()
    }
}

impl App {
    /// 只读光标所在的标签、侧和文本。切换标签期间活动文档可能已不存在。
    pub(super) fn vim_side(&self) -> Option<(DocumentId, usize, &Rope)> {
        let tab = self.editor.active()?;
        let view = tab.diff.as_deref()?;
        let (side, _) = view.read_caret().filter(|_| view.editing.is_none())?;
        Some((tab.id, side, &view.side(side).text))
    }

    /// 光标在差异中只读的一侧时由 Vim 层执行应用的复制，可视模式随之结束；返回是否已执行。
    pub(in crate::app) fn vim_side_copy(&mut self) -> bool {
        let state = self.vim.as_ref();
        if self.focus != Focus::Editor || !state.is_some_and(|state| state.side.is_some()) {
            return false;
        }
        let keys = self.vim_equivalent(winc_keymap::Action::Copy);
        keys.is_some_and(|keys| {
            self.vim_feed(keys);
            true
        })
    }

    /// 焦点所在的代码框，或差异中只读光标所在的一侧。
    fn vim_source(&self) -> Option<(DocumentId, Source)> {
        if let Some((doc, input)) = self.focused_code_box() {
            return Some((doc, Source::Field(input.instance)));
        }
        let (tab, side, text) = self.vim_side()?;
        Some((tab, Source::Diff(side, text.clone())))
    }

    /// Vim 的副本是否仍与当前视图一致。在输入条中输入期间，代码框的副本保留到输入结束。
    pub(super) fn vim_side_holds(&self, held: Option<&Side>) -> bool {
        if self.vim_prompt_open()
            && self.focus == Focus::Prompt
            && let Some(held) = held.filter(|held| held.in_field())
        {
            return self.vim_side_exists(held);
        }
        match (held, self.vim_source()) {
            (None, None) => true,
            (Some(held), Some((tab, source))) => held.matches(tab, &source),
            _ => false,
        }
    }

    /// 副本 `held` 对应的标签或代码框是否仍然存在。
    fn vim_side_exists(&self, held: &Side) -> bool {
        match held.source {
            Source::Diff(..) => self.editor.index_of(held.tab).is_some(),
            Source::Field(instance) => self.code_box(held.tab, instance).is_some(),
        }
    }

    /// 换成焦点所在的代码框或只读光标所在一侧的副本，两者都没有时不留副本。
    ///
    /// 离开的副本留在 `state.parked` 中，回到原处时沿用，其中的标记和撤销记录得以保留。所属的
    /// 标签或代码框已经关闭时丢弃，最多保留 [`MAX_PARKED`] 份。
    pub(super) fn vim_side_switch(&self, state: &mut VimState) {
        let left = state.side.take();
        if let Some((tab, source)) = self.vim_source() {
            let at = state.parked.iter().position(|h| h.matches(tab, &source));
            state.side = Some(match at {
                Some(at) => Box::new(state.parked.remove(at)),
                None => Box::new(Side {
                    tab,
                    doc: match &source {
                        Source::Diff(_, text) => Document::snapshot(tab, text.clone()),
                        Source::Field(instance) => self.vim_field_copy(tab, *instance),
                    },
                    source,
                    synced: None,
                    keys: Vec::new(),
                    start: Selection::default(),
                }),
            });
        }
        state.parked.extend(left.map(|held| *held));
        state.parked.retain(|held| self.vim_side_exists(held));
        let excess = state.parked.len().saturating_sub(MAX_PARKED);
        state.parked.drain(..excess);
    }

    /// 把差异视图中只读一侧的选区取到副本上。鼠标改动选区之后两者不同。代码框的改动见
    /// [`Self::vim_field_pull`]。
    pub(super) fn vim_side_pull(&mut self, state: &mut VimState) {
        let Some(held) = &mut state.side else {
            return;
        };
        if let Source::Field(instance) = held.source {
            return self.vim_field_pull(state, instance);
        }
        let view = self
            .editor
            .document(held.tab)
            .and_then(|doc| doc.diff.as_deref());
        let Some(read) = view.and_then(|view| view.read_selection) else {
            return;
        };
        let end = held.doc.text().end_pos();
        let selection = Selection::new(read.range.0.min(end), read.range.1.min(end));
        if held.doc.selection != selection {
            held.doc.collapse_selections();
            held.doc.selection = selection;
            held.keys.clear();
        }
    }

    /// Vim 层处理按键之后调用，`messages` 是期间的提示。修改类命令在可编辑的右侧被拒绝时取出
    /// 记下的键及开始时的选区，交给 [`Self::vim_side_edit`]。Vim 层空闲时清空记下的键。
    pub(super) fn vim_side_refused(
        &self,
        state: &mut VimState,
        messages: &[Message],
    ) -> Option<(Selection, Vec<(Key, bool)>)> {
        let held = state.side.as_deref_mut()?;
        let view = (self.editor.document(held.tab)).and_then(|tab| tab.diff.as_deref());
        let editable = match held.source {
            Source::Diff(side, _) => view.is_some_and(|view| view.editable_path(side).is_some()),
            Source::Field(_) => false,
        };
        if editable && messages.contains(&Message::ReadOnly) {
            return Some((held.start, std::mem::take(&mut held.keys)));
        }
        let vim = &state.vim;
        if vim.mode() == Mode::Normal && vim.pending().is_empty() && vim.prompt().is_none() {
            held.keys.clear();
        }
        None
    }

    /// 打开差异右侧的文件，光标或选区放在 `start` 处，再在文件的文档中依次按下 `keys`。`submit`
    /// 是之后提交给输入条的文字（命令行的命令被拒绝时）。文件读好之前（远端文件）提示只读。
    pub(super) fn vim_side_edit(
        &mut self,
        start: Selection,
        keys: &[(Key, bool)],
        submit: Option<&str>,
    ) {
        let view = self.editor.active_mut().and_then(|d| d.diff.as_deref_mut());
        if let Some(view) = view
            && let Some(read) = &mut view.read_selection
        {
            read.range = (start.anchor, start.head);
        }
        self.edit_at_read_caret();
        if self.vim_side().is_some() || self.vim_target().is_none() {
            self.flash(t!("editor-vim-diff-read-only"));
            return;
        }
        for &(key, remap) in keys {
            self.vim_press_as(key, remap);
        }
        let Some(text) = submit else {
            return;
        };
        // 重新按下的键再次打开了输入条：收起它，直接提交原来的文字。
        if self.vim_prompt_open() {
            self.bars.goto_input = None;
            self.bars.prompt_kind = PromptKind::GoTo;
        }
        if self.bars.find.vim.is_some() {
            self.close_search();
        }
        self.set_focus(Focus::Editor);
        self.vim_prompt_submit(text);
    }

    /// 把副本的滚动位置设为窗口顶部的行，返回该位置。Vim 层的滚动命令在其上增减。`view` 改为
    /// 副本所在处的视图参数。
    pub(super) fn vim_side_top(&self, held: &mut Side, view: &mut View) -> f64 {
        let top = match held.source {
            Source::Diff(side, _) => {
                let index = self.editor.index_of(held.tab);
                index.map_or(0, |index| self.diff_top_line(index, side)) as f64
            }
            Source::Field(instance) => self.vim_field_view(held.tab, instance, view),
        };
        set_scroll_line(&mut held.doc, top);
        view.visible = visible_lines(&held.doc, view.rows);
        top
    }

    /// Vim 层处理之后把副本的选区写回差异视图，或把文字、选区与滚动位置写回代码框。返回差异视图
    /// 尚需滚动的行数。
    pub(super) fn vim_side_push(&mut self, held: &mut Side, top: f64) -> f64 {
        let side = match held.source {
            Source::Diff(side, _) => side,
            Source::Field(instance) => {
                let lines = (held.doc.scroll_line - top) as f32;
                self.vim_field_push(held, instance, lines);
                return 0.0;
            }
        };
        let view = self
            .editor
            .document_mut(held.tab)
            .and_then(|doc| doc.diff.as_deref_mut());
        if let Some(view) = view.filter(|view| view.editing.is_none()) {
            let selection = held.doc.selection;
            view.read_selection = Some(ReadSelection {
                side,
                range: (selection.anchor, selection.head),
            });
        }
        held.doc.scroll_line - top
    }

    /// 返回差异 `view` 中 Vim 模式的光标：所在侧、位置与形状；使用竖线光标时（关闭、插入
    /// 模式、没有光标）返回 `None`。
    ///
    /// 绘制期间差异视图不在标签中，因此由调用方给出。
    pub(crate) fn vim_diff_caret(&self, view: &DiffView) -> Option<(usize, usize, CaretShape)> {
        let state = self.vim.as_ref()?;
        if let Some(side) = view.editing {
            let doc = self.diff_editing_doc(view)?;
            let own = state.doc == Some(doc.id) && state.side.is_none();
            let (pos, shape) = self.vim_caret_in(state, doc).filter(|_| own)?;
            return Some((side, pos, shape));
        }
        let held = state.side.as_deref()?;
        let (side, _) = view.read_caret()?;
        let fits = Some(held.tab) == self.editor.active().map(|tab| tab.id)
            && (held.source).is(&Source::Diff(side, view.side(side).text.clone()));
        let (pos, shape) = self.vim_caret_in(state, &held.doc).filter(|_| fits)?;
        Some((side, pos, shape))
    }
}
