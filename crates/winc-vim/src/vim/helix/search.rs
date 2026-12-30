//! Helix 键位的查找与按模式改动选区：`/` `?` `n` `N` `*`、`s` `S` `K` `Alt-K`。
//!
//! 模式是正则表达式，不经过 Vim 写法的转换，含大写字母时区分大小写。

use std::ops::ControlFlow;

use winc_core::{Lines, Selection, movement};

use super::{Cmd, directed, times};
use crate::command::Mode;
use crate::host::{Host, Message, Query};
use crate::text;
use crate::vim::search::{self, MAX_MATCHES, Prompt};
use crate::vim::{Shared, Vim};

/// 按模式的匹配改动选区的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// 选中各选区之内的匹配。
    Select,
    /// 以匹配为界拆分各选区。
    Split,
    /// 保留含有匹配的选区。
    Keep,
    /// 去掉含有匹配的选区。
    Remove,
}

/// 等待输入模式期间保存的状态。
#[derive(Debug, Clone)]
pub(in crate::vim) struct Asking {
    /// 输入的种类。
    pub(in crate::vim) prompt: Prompt,
    /// 查找的次数。
    count: usize,
    /// 输入开始时的选区。
    ranges: Vec<Selection>,
    /// 其中主选区的下标。
    primary: usize,
}

/// 返回模式 `pattern` 的查询：不含大写字母时忽略大小写。
fn query(pattern: &str) -> Query {
    Query {
        regex: pattern.to_owned(),
        ignore_case: !pattern.chars().any(char::is_uppercase),
        ends_literal: false,
    }
}

impl Vim {
    /// 命令 `cmd` 需要先输入文字时进入等待输入的状态并返回真。
    pub(super) fn helix_ask(
        &mut self,
        host: &mut impl Host,
        cmd: &Cmd,
        count: Option<u32>,
    ) -> bool {
        let prompt = match *cmd {
            Cmd::Search(forward) => Prompt::Search { forward },
            Cmd::Filter(filter) => Prompt::Filter(filter),
            Cmd::CommandLine => {
                if self.sandboxed {
                    self.failed = true;
                } else {
                    self.mode = Mode::Normal;
                    self.line.clear();
                    self.cmdline = true;
                }
                return true;
            }
            _ => return false,
        };
        let (ranges, primary) = self.ranges(host);
        self.helix.asking = Some(Asking {
            prompt,
            count: times(count),
            ranges,
            primary,
        });
        true
    }

    /// 选区回到输入开始时的状态。
    pub(in crate::vim) fn helix_restore(&mut self, host: &mut impl Host, asking: &Asking) {
        self.show_ranges(host, asking.ranges.clone(), asking.primary);
    }

    /// 输入过程中调用：按 `pattern` 预览结果。没有结果时选区回到输入开始时的状态。
    pub(in crate::vim) fn helix_preview(&mut self, host: &mut impl Host, pattern: &str) {
        let Some(asking) = self.helix.asking.clone() else {
            return;
        };
        self.helix_restore(host, &asking);
        let query = query(pattern);
        if !pattern.is_empty() && host.prepare_query(&query) {
            self.answer(host, &asking, &query, true);
        }
    }

    /// 输入完成：以 `pattern` 执行等待中的命令。为空时查找沿用上一次的模式，其余命令不执行。
    pub(in crate::vim) fn helix_submit(
        &mut self,
        shared: &mut Shared,
        host: &mut impl Host,
        pattern: &str,
    ) {
        let Some(asking) = self.helix.asking.take() else {
            return;
        };
        self.helix_restore(host, &asking);
        if !pattern.is_empty() {
            shared.remember_search(pattern);
            shared.set_search_pattern(pattern.to_owned());
        } else if !matches!(asking.prompt, Prompt::Search { .. }) {
            return;
        }
        if let Some(query) = self.last_query(shared, host)
            && !self.answer(host, &asking, &query, shared.options.wrapscan)
        {
            self.error(host, Message::NotFound);
        }
    }

    /// 返回上一次的模式的查询。没有模式或模式有误时提示并返回 `None`。
    fn last_query(&mut self, shared: &Shared, host: &mut impl Host) -> Option<Query> {
        let Some(pattern) = shared.search_pattern() else {
            self.error(host, Message::NoSearch);
            return None;
        };
        let query = query(pattern);
        if !host.prepare_query(&query) {
            self.error(host, Message::BadPattern(0));
            return None;
        }
        Some(query)
    }

    /// 以查询 `query` 执行输入 `asking`，返回是否有结果。
    fn answer(&mut self, host: &mut impl Host, asking: &Asking, query: &Query, wrap: bool) -> bool {
        match asking.prompt {
            Prompt::Search { forward } => {
                let from = self.caret(host);
                let found = self.search_step(host, query, forward, asking.count, wrap);
                if found && self.helix.asking.is_none() {
                    self.set_context(host, from);
                }
                found
            }
            Prompt::Filter(filter) => self.filter(host, filter),
            Prompt::Command => false,
        }
    }

    /// 按当前查询的匹配改动各选区，返回是否有结果。没有结果时选区不变。
    fn filter(&mut self, host: &mut impl Host, filter: Filter) -> bool {
        let limit = host.max_selections();
        let (ranges, primary) = self.ranges(host);
        let mut out: Vec<Selection> = Vec::new();
        let mut index = 0;
        for (at, range) in ranges.iter().enumerate() {
            if at <= primary {
                index = out.len();
            }
            if out.len() >= limit {
                break;
            }
            let mut from = range.from();
            let scanned = host.visit_matches(range.range(), |start, end| {
                if start < from
                    || start == end
                    || movement::snap_to_grapheme(host.text(), start) != start
                {
                    return ControlFlow::Continue(());
                }
                match filter {
                    Filter::Select => out.push(directed(start, end, *range)),
                    Filter::Split if start > from => out.push(directed(from, start, *range)),
                    Filter::Keep => out.push(*range),
                    Filter::Split | Filter::Remove => {}
                }
                from = end;
                if matches!(filter, Filter::Keep | Filter::Remove) || out.len() >= limit {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            });
            if scanned.is_none() {
                return false;
            }
            if filter == Filter::Remove && from == range.from() {
                out.push(*range);
            }
            if filter == Filter::Split && from < range.to() && out.len() < limit {
                out.push(directed(from, range.to(), *range));
            }
        }
        if out.is_empty() {
            return false;
        }
        let index = index.min(out.len() - 1);
        match filter {
            Filter::Select | Filter::Split => self.set_ranges(host, out, index),
            Filter::Keep | Filter::Remove => self.show_ranges(host, out, index),
        }
        true
    }

    /// 从主选区起查找第 `count` 处匹配：普通模式下移动主选区，选择模式下新增一个选区。
    fn search_step(
        &mut self,
        host: &mut impl Host,
        query: &Query,
        forward: bool,
        count: usize,
        wrap: bool,
    ) -> bool {
        let extend = self.extends();
        let (mut ranges, mut primary) = self.ranges(host);
        let end = host.text().end_pos();
        // 向后查找从 `from` 起，向前查找时匹配的终点不超过 `from`。
        let find = |host: &mut _, from: usize| {
            search::find_where(host, query, from, forward, |_, found| {
                found.1 > found.0 && (forward || found.1 <= from)
            })
        };
        let mut any = false;
        for _ in 0..count.min(MAX_MATCHES) {
            let last = ranges[primary];
            let (from, other) = if forward {
                (last.to(), 0)
            } else {
                (last.from(), end)
            };
            let found = find(host, from).or_else(|| wrap.then(|| find(host, other)).flatten());
            let Some((start, end)) = found else {
                break;
            };
            any = true;
            let range = directed(start, end, last);
            if !extend {
                ranges[primary] = range;
            } else if ranges.len() < host.max_selections() {
                ranges.push(range);
                primary = ranges.len() - 1;
            }
        }
        if any {
            self.set_ranges(host, ranges, primary);
        }
        any
    }

    /// `n`、`N`：重复上一次查找。
    pub(super) fn search_ranges(
        &mut self,
        shared: &Shared,
        host: &mut impl Host,
        forward: bool,
        count: usize,
    ) {
        let Some(query) = self.last_query(shared, host) else {
            return;
        };
        let from = self.caret(host);
        if self.search_step(host, &query, forward, count, shared.options.wrapscan) {
            self.set_context(host, from);
        } else {
            self.error(host, Message::NotFound);
        }
    }

    /// 把各选区的文本合成查找的模式，选区不变。`whole` 为真时在词的两端加上词的边界。
    pub(super) fn search_selection(
        &mut self,
        shared: &mut Shared,
        host: &mut impl Host,
        whole: bool,
    ) {
        let (ranges, _) = self.ranges(host);
        let Some(texts) = self.texts(host, &ranges) else {
            return;
        };
        let text = host.text();
        let is_word = |pos: usize| text::class(text.char_at(pos), false) >= 2;
        // 词的一端：两侧的字符中恰有一个属于词。
        let boundary =
            |pos: usize| whole && (pos.checked_sub(1).is_some_and(is_word) != is_word(pos));
        let mut patterns: Vec<String> = Vec::new();
        for (range, text) in ranges.iter().zip(texts) {
            let mut pattern = String::new();
            if is_word(range.from()) && boundary(range.from()) {
                pattern.push_str("\\b");
            }
            for c in text.chars() {
                crate::pattern::push_literal(&mut pattern, c);
            }
            if range.to() > 0 && is_word(range.to() - 1) && boundary(range.to()) {
                pattern.push_str("\\b");
            }
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
        let pattern = patterns.join("|");
        shared.remember_search(&pattern);
        shared.set_search_pattern(pattern);
    }
}
