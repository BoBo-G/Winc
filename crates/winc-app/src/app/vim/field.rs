//! 插件页面中的代码框：Vim 层在代码框文字的副本上执行命令，再把文字与选区写回代码框。
//!
//! 插入模式的键入、粘贴与输入法仍由代码框处理，改动在下一次核对时取到副本上，并记为一次输入，
//! 供次数与点重复重放。

use unicode_segmentation::UnicodeSegmentation;
use winc_config::{AutoPair, AutoPairs};
use winc_core::{Change, LineEnding, Selection};
use winc_editor::{Command, Document, DocumentId};
use winc_keymap::{Action, Group};
use winc_vim::{AppCommand, Host, Input, Listing, Mode, Place};
use winit::keyboard::{Key, NamedKey};

use super::host::{View, command_of};
use super::side::{Side, Source};
use super::{CaretShape, VimState};
use crate::app::{App, Focus};

/// 副本与代码框一致时的状态：代码框的版本号、副本的版本号，以及代码框的锚点与光标（字节偏移）。
pub(super) type Synced = (u64, u64, usize, usize);

/// 代码框中由 Vim 层决定的光标与选区，位置都是字节偏移。
#[derive(Debug, Default)]
pub(crate) struct FieldCarets {
    /// 主光标的位置与形状，使用竖线光标时为 `None`。
    pub(crate) caret: Option<(usize, CaretShape)>,
    /// 主选区之外的选区。
    pub(crate) ranges: Vec<(usize, usize)>,
    /// 主光标之外的光标。
    pub(crate) others: Vec<usize>,
}

/// 返回把 `old` 变为 `new` 的一处修改，起点不越过 `limit`（字节偏移），使重复的字符按光标所在的
/// 位置归属。
pub(in crate::app) fn difference(old: &str, new: &str, limit: usize) -> Change {
    let same = |(a, b): &(char, char)| a == b;
    let mut start = 0;
    for (c, _) in old.chars().zip(new.chars()).take_while(same) {
        if start + c.len_utf8() > limit {
            break;
        }
        start += c.len_utf8();
    }
    let (left, right) = (&old[start..], &new[start..]);
    let tail: usize = (left.chars().rev().zip(right.chars().rev()))
        .take_while(same)
        .map(|(c, _)| c.len_utf8())
        .sum();
    Change {
        start: old[..start].chars().count(),
        removed: left[..left.len() - tail].to_owned(),
        inserted: right[..right.len() - tail].to_owned(),
    }
}

/// 返回光标从 `before` 移到 `after` 的修改 `change` 对应的输入，修改不在光标处时返回 `None`。
fn inputs_of(change: &Change, before: usize, after: usize) -> Option<Vec<Input>> {
    let removed = change.removed.chars().count();
    let count = change.removed.graphemes(true).count();
    if change.start + removed == before && change.start + change.inserted.chars().count() == after {
        let mut inputs = vec![Input::Backspace { word: false }; count];
        if !change.inserted.is_empty() {
            inputs.push(Input::Text(change.inserted.clone()));
        }
        return Some(inputs);
    }
    (change.inserted.is_empty() && change.start == before && after == before)
        .then(|| vec![Input::Delete { word: false }; count])
}

impl App {
    /// 创建页面 `page` 中代码框 `instance` 的副本，语言与缩进取自代码框。
    pub(super) fn vim_field_copy(&self, page: DocumentId, instance: u64) -> Document {
        let input = self.code_box(page, instance);
        let mut doc = Document::from_text(page, input.map_or("", |input| input.field.text()));
        doc.line_ending = LineEnding::Lf;
        let language = input.and_then(|input| input.language.as_deref());
        if let Some(language) = language.and_then(winc_syntax::fence) {
            doc.choose_language(language);
        }
        doc.detect_indentation();
        doc
    }

    /// 把代码框的文字与选区取到副本上。插入模式中在光标处的改动记为输入，其余的改动作为一处
    /// 修改。
    pub(super) fn vim_field_pull(&mut self, state: &mut VimState, instance: u64) {
        let Some(held) = &mut state.side else {
            return;
        };
        let Some(input) = self.code_box(held.tab, instance) else {
            return;
        };
        let (field, doc) = (&input.field, &mut held.doc);
        let (from, to) = field.selection();
        let caret = field.caret();
        let anchor = if caret == from { to } else { from };
        let now = (input.revision, doc.revision, anchor, caret);
        if held.synced == Some(now) {
            return;
        }
        let text = field.text();
        let chars = |at: usize| text[..at].chars().count();
        let selection = Selection::new(chars(anchor), chars(caret));
        let changed = held
            .synced
            .is_none_or(|(field, copy, ..)| (field, copy) != (now.0, now.1));
        let old = changed.then(|| doc.text().rope().map(ToString::to_string));
        let old = old.flatten().filter(|old| old != text);
        let mut replay = false;
        if let Some(old) = old {
            let before = doc.selection;
            let limit = (old.char_indices().nth(before.from())).map_or(old.len(), |(at, _)| at);
            let change = difference(&old, text, limit.min(from));
            let inputs = (state.vim.mode() == Mode::Insert && before.is_empty() && from == to)
                .then(|| inputs_of(&change, before.head, selection.head))
                .flatten();
            // 有多个光标时在各光标处执行同样的输入，结果再写回代码框。
            replay = inputs.is_some() && doc.has_cursors();
            if replay {
                for input in inputs.iter().flatten() {
                    doc.execute_with_auto_pairs(command_of(input), 1, TAB, no_pairs());
                }
            } else {
                doc.apply_changes(vec![change], before.head, selection.head);
                doc.selection = selection;
            }
            if let Some(inputs) = inputs {
                for input in inputs {
                    state.vim.typed(input);
                }
                state.seen = Some((doc.selection, doc.revision));
            }
        } else if doc.selection != selection {
            doc.collapse_selections();
            doc.selection = selection;
        }
        held.synced = Some((now.0, doc.revision, anchor, caret));
        if replay {
            held.synced = None;
            self.vim_field_push(held, instance, 0.0);
        }
    }

    /// 把副本的文字与选区写回代码框，并滚动 `lines` 行。代码框不接受的文字不写入，副本撤销该次
    /// 修改。
    pub(super) fn vim_field_push(&mut self, held: &mut Side, instance: u64, lines: f32) {
        let doc = &held.doc;
        let Some(rope) = doc.text().rope() else {
            return;
        };
        let bytes = |at: usize| rope.char_to_byte(at.min(rope.len_chars()));
        let (anchor, caret) = (bytes(doc.selection.anchor), bytes(doc.selection.head));
        let text = (held.synced.is_none_or(|(_, copy, ..)| copy != doc.revision))
            .then(|| rope.to_string());
        let selection = (anchor, caret);
        let written = self.write_code_box(held.tab, instance, text.as_deref(), selection, lines);
        held.synced = written.map(|field| (field, doc.revision, anchor, caret));
        if written.is_none() {
            held.doc
                .execute_with_auto_pairs(Command::Undo, 1, TAB, no_pairs());
        }
    }

    /// 把 `view` 改为代码框的视图参数，返回代码框顶部的行。
    pub(super) fn vim_field_view(&self, page: DocumentId, instance: u64, view: &mut View) -> f64 {
        view.tab_width = TAB;
        view.auto_pairs = no_pairs();
        view.scroll_off = 0;
        let Some(input) = self.code_box(page, instance) else {
            return 0.0;
        };
        let shown = &input.field.view;
        let line = shown.line_height.max(1.0);
        view.rows = ((shown.area.h / line) as usize).max(1);
        view.page = view.rows.saturating_sub(1).max(1);
        view.max_scroll = f64::from(shown.last_row() + 1) - view.rows as f64;
        f64::from(shown.scroll / line)
    }

    /// Vim 正在操作的代码框所属的页面，输入命令期间仍以原页面为准。
    fn vim_field_page(&self) -> Option<DocumentId> {
        let held = self.vim.as_ref()?.side.as_deref()?;
        held.in_field().then_some(held.tab)
    }

    /// 只有当前标签及其预览中的代码框可以对该标签执行文件命令。
    fn vim_field_owns_tab(&self, page: DocumentId) -> bool {
        self.editor.active().is_some_and(|doc| doc.id == page) || self.preview_page() == Some(page)
    }

    /// 拒绝在代码框中对其他文档的光标、标记或文件执行命令。
    pub(super) fn vim_field_refuses(&self, command: &AppCommand) -> bool {
        let Some(page) = self.vim_field_page() else {
            return false;
        };
        match command {
            AppCommand::Quit { .. } | AppCommand::Only | AppCommand::Write { path: None, .. } => {
                !self.vim_field_owns_tab(page)
            }
            AppCommand::Write { path: Some(_), .. } => true,
            AppCommand::Definition | AppCommand::Rename | AppCommand::Hover => {
                self.code_box_document().is_none()
            }
            AppCommand::OpenFile | AppCommand::List(Listing::Marks) => true,
            _ => false,
        }
    }

    /// 命名映射中的编辑动作只交给代码框，输入框不能处理的动作不得转交给编辑区。
    pub(super) fn vim_run_named(&mut self, action: Action) -> bool {
        use Action::*;
        if let Some(page) = self.vim_field_page() {
            let allowed = match action {
                Save
                | SaveWithoutFormatting
                | SaveAs
                | ReloadFromDisk
                | CloseTab
                | CloseOtherTabs => self.vim_field_owns_tab(page),
                GitRevertChange | DiffCopyToLeft | DiffCopyToRight => false,
                _ if Self::is_code_box_action(action) => self.code_box_document().is_some(),
                _ if action.group() == Group::Edit => return self.run_field_action(action),
                _ => true,
            };
            if !allowed {
                return false;
            }
        }
        self.run_action(action)
    }

    /// 滚动代码框，使第 `line` 行位于其中的 `place`。
    pub(super) fn vim_field_reveal(&mut self, line: usize, place: Place) {
        let Some(input) = self.focused_page_field() else {
            return;
        };
        let view = &mut input.field.view;
        let above = match place {
            Place::Top => 0.0,
            Place::Center => (view.area.h - view.line_height) / 2.0,
            Place::Bottom => view.area.h - view.line_height,
        };
        view.scroll_by(line as f32 * view.line_height - above - view.scroll);
    }

    /// 焦点在代码框中时，Vim 层的状态作用于该代码框，返回是否如此。
    pub(in crate::app) fn vim_in_field(&self) -> bool {
        self.focus == Focus::PageField && self.vim_mode().is_some()
    }

    /// 代码框中不交给 Vim 层的按键：运行代码框的组合（`Shift`、`Ctrl` 或 `Command` 加回车），以及
    /// 插入模式之外移动页面焦点的制表键。运行之前先写入等待映射的字符。
    pub(super) fn vim_field_keeps(&mut self, key: &Key, mode: Mode) -> bool {
        let modifiers = self.pointer.modifiers;
        let submits = *key == Key::Named(NamedKey::Enter)
            && (modifiers.shift_key() || modifiers.control_key() || modifiers.super_key());
        if submits {
            self.vim_commit_insert_prefix();
        } else if *key != Key::Named(NamedKey::Escape) {
            self.keyboard_page_interaction();
            self.set_page_keyboard(true);
        }
        submits || *key == Key::Named(NamedKey::Tab) && mode != Mode::Insert
    }

    /// 插入模式之外，不把 Vim 未接收的文字和删除键交给代码框。
    pub(in crate::app) fn vim_blocks_field_input(&self, key: &Key, cmd: bool) -> bool {
        !cmd && self.vim_in_field()
            && self.vim_outside_insert()
            && matches!(
                key,
                Key::Character(_)
                    | Key::Named(NamedKey::Space | NamedKey::Backspace | NamedKey::Delete)
            )
    }

    /// 代码框中的编辑命令。插入模式沿用副本的撤销栈，避免输入框把 Vim 的撤销当作一次新编辑。
    pub(in crate::app) fn vim_field_action(&mut self, action: Action) -> bool {
        if !self.vim_in_field() {
            return false;
        }
        if self.vim_mode() == Some(Mode::Insert) {
            if !matches!(action, Action::Undo | Action::Redo) {
                return false;
            }
            self.vim_commit_insert_prefix();
            self.vim_sync();
            let Some(mut state) = self.vim.take() else {
                return false;
            };
            self.vim_with(&mut state, |vim, _, host| {
                let changed = if action == Action::Undo {
                    host.undo()
                } else {
                    host.redo()
                };
                if changed {
                    vim.insert_moved(host);
                }
            });
            self.vim = Some(state);
            self.request_redraw();
            return true;
        }
        let keys = self.vim_equivalent(action);
        if let Some(keys) = keys {
            self.vim_feed(keys);
        }
        keys.is_some()
    }

    /// 命令行与查找的输入条收起之后焦点回到的位置。
    pub(in crate::app) fn vim_prompt_home(&self) -> Focus {
        if self.vim_field_page().is_some() {
            Focus::PageField
        } else {
            Focus::Editor
        }
    }

    /// 返回代码框 `instance` 中由 Vim 层决定的光标与选区，Vim 层没有作用于它时返回 `None`。
    pub(crate) fn vim_field_carets(&self, instance: u64) -> Option<FieldCarets> {
        let state = self.vim.as_ref()?;
        let held = (state.side.as_deref())
            .filter(|held| matches!(held.source, Source::Field(field) if field == instance))
            .filter(|_| !self.panes.drawing_background)?;
        let doc = &held.doc;
        let rope = doc.text().rope()?;
        let bytes = |at: usize| rope.char_to_byte(at.min(rope.len_chars()));
        let extra = doc.extra_selections();
        let caret_of = |s: &Selection| match self.helix_caret(doc, *s) {
            Some(at) => Some(at),
            None => s.is_empty().then_some(s.head),
        };
        Some(FieldCarets {
            caret: (self.vim_caret_in(state, doc)).map(|(at, shape)| (bytes(at), shape)),
            ranges: (extra.iter().filter(|s| !s.is_empty()))
                .map(|s| (bytes(s.from()), bytes(s.to())))
                .collect(),
            others: extra.iter().filter_map(caret_of).map(bytes).collect(),
        })
    }
}

/// 代码框中一个制表符所占的列数。
const TAB: usize = 1;

/// 代码框不自动配对括号与引号。
fn no_pairs() -> AutoPairs {
    let mut pairs = AutoPairs::default();
    for pair in AutoPair::ALL {
        pairs.set(pair, Some(false));
    }
    pairs
}
