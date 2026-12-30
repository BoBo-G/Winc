//! 超过 [`EDIT_LIMIT`] 的编辑：不把删去的文字读进撤销记录，改为保存编辑前整个文本的快照。
//!
//! 大文件的文本是对磁盘原文和新增文字的片段表，快照只复制这张表，不读出文字；普通文档的
//! `Rope` 共用未改动的部分，复制也很便宜。撤销历史中记一个整体替换（[`EditKind::Replaced`]），
//! 撤销、重做到它时把快照与当前文本互换：撤销能回到编辑之前，未保存的标记照常。
//!
//! 选区编辑中，键入、粘贴、删除和换行无需读出原文，可以这样执行。整篇流式转换也复用这套机制。

use std::ops::Range;

use winc_core::edit::{Change, Transaction};
use winc_core::text::EditBuffer;

use super::*;
use crate::Command;

mod positions;
pub(crate) use positions::SearchMap;

/// 整体替换的另一侧，按事务版本在撤销和重做时取回。
pub(super) struct Snapshot {
    version: u64,
    text: Content,
    kind: Replacement,
}

enum Replacement {
    Selection,
    /// 流式转换可能改变格式，保留检测结果以免每次撤销时重新读取缩进样本。
    Format {
        ending: LineEnding,
        indent: Option<Indent>,
    },
    /// 全部替换后新加的书签、断点和 Vim 标记，撤销和重做时还需要跟随原文。
    Search(SearchMap),
}

impl Document {
    /// 有位置需要随每一处替换移动时保留普通事务，换行中的文档也沿用原来的增量排版。
    pub(crate) fn can_swap_search_text(&self) -> bool {
        self.text.rope().is_some()
            && self.parked.is_empty()
            && self.bookmarks.is_empty()
            && self.whole.lines.is_empty()
            && self.marks.is_empty()
            && self.folds.is_empty()
            && !self.is_wrapping()
            && !self.wrap_pending()
            && self.inlays.is_empty()
            && self.run.is_none()
            && self.linked.is_none()
            && self.snippet_edits.is_none()
            && !self.in_provisional()
            && !self.history.is_grouped()
    }

    /// 后台已经完成全文构造。只交换文本和快照，不在界面线程逐处插入、删除或复制正文。
    pub(crate) fn swap_search_text(&mut self, text: Rope, first: usize, positions: SearchMap) {
        let held =
            self.text.rope().unwrap().len_bytes().max(text.len_bytes()) + positions.held_bytes();
        let after = Selection::point(first);
        let mut transaction = Transaction::replaced(self.selection, after, held);
        transaction.extra_before = self.all_selections().skip(1).collect();
        self.history.push(transaction);
        self.remember_replaced(Content::Rope(text), Replacement::Search(positions));
        self.swap_replaced(self.history.version());
        self.after_change(first);
        self.selection = after;
        self.restore_extra(Vec::new());
        self.goal_cell = None;
    }

    /// 应用流式格式化或转换的结果。版本变化、只读限制或临时编辑期间丢弃结果。
    pub fn apply_formatted_large(
        &mut self,
        expected_revision: u64,
        formatted: LargeText,
        line_ending: LineEnding,
    ) -> bool {
        if self.revision != expected_revision
            || self.in_provisional()
            || !self.can_format_large()
            || !formatted.is_utf8()
        {
            return false;
        }
        let Content::Large(current) = &self.text else {
            return false;
        };
        if !current.snapshot_intact() {
            return false;
        }
        let after = Selection::point(0);
        let held = current.held_bytes().max(formatted.held_bytes());
        let mut transaction = Transaction::replaced(self.selection, after, held);
        transaction.extra_before = self.all_selections().skip(1).collect();
        let previous = Replacement::Format {
            ending: self.line_ending,
            indent: self.detected_indent,
        };
        self.readonly = formatted.has_overlong_lines();
        let saved = self.replace_text(Content::Large(Box::new(formatted)), line_ending);
        self.history.push(transaction);
        self.history.seal();
        // 每次转换都可能产生一份独立的磁盘文件，内存预算无法限制其数量。
        // 只保留最近一次转换和上次转换之后的编辑。
        if let Some(old) = self
            .replaced
            .iter()
            .find(|s| matches!(s.kind, Replacement::Format { .. }))
        {
            self.history.discard_through(old.version);
        }
        self.remember_replaced(saved, previous);
        self.selection = after;
        self.restore_extra(Vec::new());
        self.goal_cell = None;
        self.after_change(0);
        true
    }

    fn remember_replaced(&mut self, text: Content, kind: Replacement) {
        self.replaced.push(Snapshot {
            version: self.history.version(),
            text,
            kind,
        });
        self.forget_replaced();
    }

    /// 替换一段文字并记入独立的撤销单元，完成后将主选区定位到 `after`。
    ///
    /// 文档只读或无法为大文件保留撤销快照时返回 `false`。
    pub fn replace_text_range(
        &mut self,
        range: Range<usize>,
        inserted: String,
        after: Selection,
    ) -> bool {
        if self.readonly_reason().is_some()
            || self.in_provisional()
            || range.start > range.end
            || range.end > self.text.end_pos()
        {
            return false;
        }
        let before = self.selection;
        let size = self.text.byte_len(range.start, range.end);
        let extra = self.all_selections().skip(1).collect();
        if size <= EDIT_LIMIT {
            let removed = self.text.substring(range.start, range.end);
            if removed == inserted {
                self.selection = after.clamped(self.text.end_pos());
                return true;
            }
            let change = Change {
                start: range.start,
                removed,
                inserted,
            };
            let mut transaction = Transaction::new(vec![change], before, after, EditKind::Other);
            transaction.extra_before = extra;
            self.history.seal();
            self.apply(transaction);
            self.history.seal();
            return true;
        }
        let Some(saved) = self.text.snapshot() else {
            return false;
        };
        self.tracked(EditKind::Replaced, false)
            .0
            .replace(range.start, range.len(), &inserted);

        let held = match &saved {
            Content::Large(large) => large.held_bytes(),
            Content::Rope(_) => size as usize,
        };
        let mut transaction = Transaction::replaced(before, after, held);
        transaction.extra_before = extra;
        self.history.push(transaction);
        self.history.seal();
        self.remember_replaced(saved, Replacement::Selection);
        self.after_change(range.start);
        self.selection = after.clamped(self.text.end_pos());
        true
    }

    /// 选区合计超过 [`EDIT_LIMIT`] 时不能执行 `command` 的原因；可以按整体替换执行，或没有
    /// 超过上限时返回 `None`。
    pub(super) fn oversized_blocked(&self, command: &Command) -> Option<&'static str> {
        // 多光标时每个选区都会被改写，按全部选区的总和计算；光标（空选区）不占字节。
        let mut total = 0;
        for selection in self.all_selections().filter(|s| !s.is_empty()) {
            total += self.text.byte_len(selection.from(), selection.to());
            if total > EDIT_LIMIT {
                return match self.replacement(command) {
                    Some(_) if !self.history.in_provisional() => None,
                    _ => Some(t!("editor-selection-too-large-to-edit")),
                };
            }
        }
        None
    }

    /// 选区超过 [`EDIT_LIMIT`] 时按整体替换执行 `command`（见本模块的说明）；返回是否这样
    /// 执行了。没有超过上限或命令不能这样执行时什么也不做，返回 `false`。
    pub(crate) fn replace_oversized(&mut self, command: &Command) -> bool {
        let selections: Vec<Selection> = self.all_selections().collect();
        let size: u64 = (selections.iter())
            .map(|s| self.text.byte_len(s.from(), s.to()))
            .sum();
        let Some(inserted) = self.replacement(command).filter(|_| size > EDIT_LIMIT) else {
            return false;
        };
        let Some(snapshot) = self.text.snapshot() else {
            return false;
        };
        self.keep_provisional_for_command();
        // 各选区从后往前替换，前面的位置不受影响；替换后的位置按前面各处长度的变化推算。
        let mut ranges: Vec<(usize, usize)> =
            selections.iter().map(|s| (s.from(), s.to())).collect();
        ranges.sort_unstable();
        let (mut text, _) = self.tracked(EditKind::Replaced, false);
        for &(from, to) in ranges.iter().rev() {
            text.replace(from, to - from, &inserted);
        }
        drop(text);
        let added = inserted.chars().count();
        let moved = |from: usize| {
            let shift: isize = (ranges.iter())
                .take_while(|&&(start, _)| start < from)
                .map(|&(start, end)| added as isize - (end - start) as isize)
                .sum();
            Selection::point(from.saturating_add_signed(shift) + added)
        };
        let after = moved(self.selection.from());
        let extra_after: Vec<Selection> = selections[1..].iter().map(|s| moved(s.from())).collect();
        // 快照占用的内存：大文件是新增缓冲和片段表；普通文档与当前文本共用未改动的部分，多占的是
        // 被替换掉的内容。
        let held = match &snapshot {
            Content::Large(large) => large.held_bytes(),
            Content::Rope(_) => size as usize,
        };
        let mut transaction = Transaction::replaced(selections[0], after, held);
        transaction.extra_before = selections[1..].to_vec();
        transaction.extra_after = extra_after.clone();
        self.history.push(transaction);
        self.remember_replaced(snapshot, Replacement::Selection);
        self.after_change(ranges[0].0);
        self.redetect_line_ending();
        self.selection = after;
        self.restore_extra(extra_after);
        true
    }

    /// 在移动历史记录之前检查底稿，不能用已经失效的索引恢复文档。
    pub(super) fn history_blocked(&self, command: &Command) -> Option<&'static str> {
        let Some(version) = self
            .history_transaction(command)
            .and_then(Transaction::replaced_version)
        else {
            return self.readonly_reason();
        };
        let Some(saved) = self.replaced.iter().find(|s| s.version == version) else {
            return Some(t!("editor-large-original-truncated"));
        };
        // 只有整篇转换允许通过快照恢复超长行，用户锁定等限制始终有效。
        if let Some(reason) = self.readonly_reason()
            && !(matches!(saved.kind, Replacement::Format { .. }) && self.is_overlong_large_only())
        {
            return Some(reason);
        }
        if let Content::Large(large) = &saved.text
            && !large.snapshot_intact()
        {
            return Some(t!("editor-original-changed"));
        }
        None
    }

    /// 撤销或重做到版本 `version` 的整体替换：把为它保存的文本与当前文本互换，与重新读入文件
    /// 一样重置随文本记录的状态。
    pub(crate) fn swap_replaced(&mut self, version: u64) {
        let Some(saved) = self.replaced.iter_mut().find(|s| s.version == version) else {
            return;
        };
        self.parked.replace_text(&self.text, &saved.text);
        if let Replacement::Search(positions) = &mut saved.kind {
            positions.swap(
                &self.text,
                &saved.text,
                &mut self.bookmarks,
                &mut self.marks,
            );
        }
        std::mem::swap(&mut self.text, &mut saved.text);
        if let Replacement::Format { ending, indent } = &mut saved.kind {
            std::mem::swap(&mut self.line_ending, ending);
            std::mem::swap(&mut self.detected_indent, indent);
            self.readonly =
                matches!(&self.text, Content::Large(large) if large.has_overlong_lines());
        }
        self.reset_text_state();
    }

    /// 丢掉撤销历史中已经没有的整体替换保存的文本：被丢弃、清空或因新的修改不能再重做的。
    pub(crate) fn forget_replaced(&mut self) {
        let history = &self.history;
        self.replaced.retain(|s| history.holds(s.version));
    }

    /// 命令 `command` 把各选区替换成的文字：与选中的内容无关时才有。
    fn replacement(&self, command: &Command) -> Option<String> {
        let line_ending = self.line_ending.as_str();
        Some(match command {
            Command::Insert(s) | Command::Paste(s) => {
                crate::editing::command::normalize_newlines(s, line_ending).into_owned()
            }
            Command::Backspace { .. } | Command::Delete { .. } => String::new(),
            Command::Newline => line_ending.to_owned(),
            _ => return None,
        })
    }
}
