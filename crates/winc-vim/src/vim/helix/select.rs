//! Helix 键位的选区命令：按行、按文本对象选择，拆分、合并、轮换与复制选区。

use winc_core::{Lines, Selection, movement as grapheme};

use super::{Cmd, cursor, directed, line_start, lines_of, put, widened};
use crate::command::{Shape, TextObject};
use crate::host::{Host, Message, Symbols};
use crate::motion::MAX_STEPS;
use crate::object::{self, At};
use crate::text;
use crate::vim::surround::Pair;
use crate::vim::{MAX_OUTPUT, Vim};

/// 选中整行。已是整行时向下延伸 `count` 行。
fn extend_line(text: &impl Lines, s: Selection, count: usize) -> Selection {
    let (first, last) = lines_of(text, s);
    let start = text.line_start(first);
    let whole = s.from() == start && s.to() == line_start(text, last + 1);
    let end = last
        .saturating_add(count)
        .saturating_add(usize::from(whole));
    Selection::new(start, line_start(text, end))
}

/// 把选区缩小到其中完整的行。只有一行时不变。
fn shrink_to_lines(text: &impl Lines, s: Selection) -> Selection {
    let (first, last) = lines_of(text, s);
    if first == last {
        return s;
    }
    let mut start = text.line_start(first);
    let mut end = line_start(text, last + 1);
    if start != s.from() {
        start = line_start(text, first + 1);
    }
    if end != s.to() {
        end = line_start(text, last);
    }
    directed(start, end.max(start), s)
}

/// 去掉选区两端的空白。全是空白时返回 `None`。
fn trimmed(text: &impl Lines, s: Selection) -> Option<Selection> {
    let blank = |pos: usize| text.char_at(pos).is_none_or(char::is_whitespace);
    let (mut from, mut to) = (s.from(), s.to());
    while from < to && blank(from) {
        from += 1;
    }
    while to > from && blank(to - 1) {
        to -= 1;
    }
    (from < to).then(|| directed(from, to, s))
}

/// 按行拆分选区，不含换行符，加入 `out`。总数达到 `limit` 时停止。
fn split_lines(text: &impl Lines, s: Selection, limit: usize, out: &mut Vec<Selection>) {
    let (first, last) = lines_of(text, s);
    for line in first..=last {
        if out.len() >= limit {
            return;
        }
        let from = text.line_start(line).max(s.from());
        let to = text.line_end(line).min(s.to()).max(from);
        out.push(directed(from, to, s));
    }
}

impl Vim {
    /// 执行只改变选区的命令 `cmd`。
    pub(super) fn reselect_ranges(&mut self, host: &mut impl Host, cmd: &Cmd, count: usize) {
        let limit = host.max_selections();
        let (ranges, mut primary) = self.ranges(host);
        let text = host.text();
        let each = |f: &dyn Fn(Selection) -> Selection| ranges.iter().map(|s| f(*s)).collect();
        let bounds =
            ranges.first().map_or(0, Selection::from)..ranges.last().map_or(0, Selection::to);
        let changed: Vec<Selection> = match *cmd {
            Cmd::SelectAll => vec![Selection::new(0, text.end_pos())],
            Cmd::ExtendLine => each(&|s| extend_line(text, s, count)),
            Cmd::GrowToLines => each(&|s| {
                let (first, last) = lines_of(text, s);
                directed(text.line_start(first), line_start(text, last + 1), s)
            }),
            Cmd::ShrinkToLines => each(&|s| shrink_to_lines(text, s)),
            Cmd::Collapse => each(&|s| Selection::point(cursor(text, s))),
            Cmd::Flip => each(&|s| Selection::new(s.head, s.anchor)),
            Cmd::Forward => each(&|s| Selection::new(s.from(), s.to())),
            Cmd::KeepPrimary => vec![ranges[primary]],
            Cmd::RemovePrimary if ranges.len() > 1 => {
                let mut left = ranges;
                left.remove(primary);
                left
            }
            Cmd::Rotate(next) => {
                let len = ranges.len();
                let by = count % len;
                primary = (primary + if next { by } else { len - by }) % len;
                ranges
            }
            Cmd::SplitLines => {
                let mut split = Vec::new();
                let mut index = 0;
                for (at, range) in ranges.iter().enumerate() {
                    if at == primary {
                        index = split.len();
                    }
                    split_lines(text, *range, limit, &mut split);
                }
                primary = index.min(split.len().saturating_sub(1));
                split
            }
            Cmd::MergeAll => vec![Selection::new(bounds.start, bounds.end)],
            Cmd::MergeAdjacent => {
                let mut merged: Vec<Selection> = Vec::new();
                let mut index = 0;
                for (at, range) in ranges.iter().enumerate() {
                    match merged.last_mut() {
                        Some(last) if last.to() == range.from() => {
                            *last = directed(last.from(), range.to(), *last);
                        }
                        _ => merged.push(*range),
                    }
                    if at == primary {
                        index = merged.len() - 1;
                    }
                }
                primary = index;
                merged
            }
            Cmd::Trim => {
                let kept: Vec<(usize, Selection)> = (ranges.iter().enumerate())
                    .filter_map(|(at, s)| Some((at, trimmed(text, *s)?)))
                    .collect();
                if kept.is_empty() {
                    let only = Selection::point(cursor(text, ranges[primary]));
                    primary = 0;
                    vec![only]
                } else {
                    primary = kept.iter().rposition(|(at, _)| *at <= primary).unwrap_or(0);
                    kept.into_iter().map(|(_, s)| s).collect()
                }
            }
            _ => {
                self.failed = true;
                return;
            }
        };
        let primary = primary.min(changed.len() - 1);
        if matches!(cmd, Cmd::Collapse | Cmd::Trim | Cmd::SplitLines) {
            self.set_ranges(host, changed, primary);
        } else {
            self.show_ranges(host, changed, primary);
        }
    }

    /// 把各选区复制到下方（`down` 为真）或上方相邻的行，列不变，跳过不够长的行。
    pub(super) fn copy_to_lines(&mut self, host: &mut impl Host, down: bool, count: usize) {
        let limit = host.max_selections();
        let tab_width = host.tab_width();
        let (ranges, primary) = self.ranges(host);
        let text = host.text();
        let mut all = Vec::with_capacity(ranges.len());
        let mut index = 0;
        let place = |pos: usize| {
            let (line, col) = text.pos_to_line_col(pos);
            (line, text::cell_of(text, line, col, tab_width))
        };
        for (at, range) in ranges.iter().enumerate() {
            // 两端所在的字符。
            let anchor = if range.head >= range.anchor {
                range.anchor
            } else {
                grapheme::prev_grapheme(text, range.anchor)
            };
            let (anchor, head) = (place(anchor), place(cursor(text, *range)));
            let height = anchor.0.abs_diff(head.0) + 1;
            if at == primary {
                index = all.len();
            }
            all.push(*range);
            let mut left = count;
            for step in 1..=MAX_STEPS {
                if left == 0 || all.len() >= limit {
                    break;
                }
                let by = step * height;
                let moved = |line: usize| {
                    if down {
                        Some(line + by).filter(|line| *line <= text::last_line(text))
                    } else {
                        line.checked_sub(by)
                    }
                };
                let (Some(low), Some(high)) = (moved(anchor.0), moved(head.0)) else {
                    break;
                };
                let from = text::pos_at_cell(text, low, anchor.1, tab_width);
                let to = text::pos_at_cell(text, high, head.1, tab_width);
                if place(from) == (low, anchor.1) && place(to) == (high, head.1) {
                    if at == primary {
                        index = all.len();
                    }
                    all.push(if range.is_empty() {
                        Selection::point(from)
                    } else {
                        put(text, Selection::point(from), to, true)
                    });
                    left -= 1;
                }
            }
        }
        self.show_ranges(host, all, index);
    }

    /// 选中光标处的文本对象 `name`。没有该对象的选区不变。
    pub(super) fn select_objects(
        &mut self,
        host: &mut impl Host,
        name: char,
        around: bool,
        count: usize,
    ) {
        let kind = match name {
            'f' => Some(Symbols::Function),
            't' => Some(Symbols::Type),
            _ => None,
        };
        let symbols = kind.map(|kind| host.symbols(kind));
        if symbols == Some(None) {
            self.error(host, Message::NoSymbols);
            return;
        }
        let symbols = symbols.flatten();
        let shape = match name {
            'w' => Some(Shape::Word),
            'W' => Some(Shape::BigWord),
            'p' => Some(Shape::Paragraph),
            _ => None,
        };
        let (mut ranges, primary) = self.ranges(host);
        let mut found = false;
        for range in &mut ranges {
            let text = host.text();
            let at = cursor(text, *range);
            let selected = match shape {
                _ if let Some(symbols) = &symbols => (symbols.iter())
                    .filter(|(from, to)| (*from..*to).contains(&at))
                    .min_by_key(|(from, to)| to - from)
                    .and_then(|&(from, to)| {
                        if around {
                            return Some((from, to));
                        }
                        // 主体是末尾的大括号及其中的文本。
                        let end = grapheme::prev_grapheme(text, to);
                        let body = (text.char_at(end) == Some('}'))
                            .then(|| self.helix_pair(host, end, '}'))?;
                        body.map(|pair| (pair.open.0, pair.close.1))
                            .filter(|body| body.0 >= from)
                    }),
                Some(shape) => {
                    let at = At {
                        cursor: at,
                        anchor: None,
                        linewise: false,
                        count: count.min(MAX_STEPS),
                        tab_width: host.tab_width(),
                    };
                    object::select(text, TextObject { shape, around }, at).map(|selected| {
                        if selected.linewise {
                            let last = text.line_of(selected.end);
                            let first = text.line_of(selected.start);
                            (text.line_start(first), line_start(text, last + 1))
                        } else if selected.inclusive {
                            let end = grapheme::next_grapheme(text, selected.end);
                            (selected.start, end)
                        } else {
                            (selected.start, selected.end)
                        }
                    })
                }
                None => self.helix_pair(host, at, name).map(|pair| {
                    if around {
                        (pair.open.0, pair.close.1)
                    } else {
                        (pair.open.1, pair.close.0)
                    }
                }),
            };
            if let Some((from, to)) = selected {
                *range = directed(from, to, *range);
                found = true;
            }
        }
        self.failed |= !found;
        self.show_ranges(host, ranges, primary);
    }

    /// 移到之后（`forward` 为真）或之前的第 `count` 个 `kind` 并选中，选择模式下扩大选区。
    pub(super) fn goto_symbol(
        &mut self,
        host: &mut impl Host,
        kind: Symbols,
        forward: bool,
        count: usize,
    ) {
        let Some(mut all) = host.symbols(kind) else {
            self.error(host, Message::NoSymbols);
            return;
        };
        // 起点或终点相同时外层的在先。
        all.sort_unstable_by_key(|&(from, to)| {
            if forward {
                (from, usize::MAX - to)
            } else {
                (to, usize::MAX - from)
            }
        });
        let extend = self.extends();
        let mut found = false;
        self.each_range(host, |text, s| {
            let mut at = cursor(text, s);
            let mut target = None;
            for _ in 0..count.min(all.len()) {
                let next = if forward {
                    all.get(all.partition_point(|symbol| symbol.0 <= at))
                } else {
                    all[..all.partition_point(|symbol| symbol.1 < at)].last()
                };
                let Some(&(from, to)) = next else {
                    break;
                };
                at = grapheme::prev_grapheme(text, to);
                target = Some(if forward { (from, to) } else { (to, from) });
            }
            let Some((anchor, head)) = target else {
                return s;
            };
            found = true;
            Selection::new(if extend { s.anchor } else { anchor }, head)
        });
        self.failed |= !found;
    }

    /// 返回位置 `at` 两侧成对的符号 `name`。`m` 表示最近的一对。
    pub(super) fn helix_pair(&self, host: &impl Host, at: usize, name: char) -> Option<Pair> {
        if name == 'm' {
            return ['(', '[', '{', '<', '"', '\'', '`']
                .into_iter()
                .filter_map(|name| self.helix_pair(host, at, name))
                .filter(|pair| pair.open.0 <= at && at < pair.close.1)
                .max_by_key(|pair| pair.open.0);
        }
        // 右括号的写法不含括号之内的空白。
        let name = match name {
            '(' => ')',
            '[' => ']',
            '{' => '}',
            name if name.is_alphanumeric() => return None,
            name => name,
        };
        self.pair_at(host, at, name)
    }

    /// 轮换各选区的文本。
    pub(super) fn rotate_text(&mut self, host: &mut impl Host, next: bool, count: usize) {
        let (ranges, primary) = self.ranges(host);
        if ranges.len() < 2 {
            self.failed = true;
            return;
        }
        let Some(mut texts) = self.texts(host, &ranges) else {
            return;
        };
        let by = count % texts.len();
        if next {
            texts.rotate_right(by);
        } else {
            texts.rotate_left(by);
        }
        let len = ranges.len();
        let primary = (primary + if next { by } else { len - by }) % len;
        self.rewrite(host, &ranges, texts, primary);
    }

    /// 在选区之前插入空格，使同一列的选区对齐。跨行的选区不能对齐。
    pub(super) fn align(&mut self, host: &mut impl Host) {
        let (ranges, primary) = self.ranges(host);
        let tab_width = host.tab_width();
        let text = host.text();
        // 每行的第几个选区就是第几列：各列记录插入的位置、所在的行与光标的显示列。
        let mut columns: Vec<Vec<(usize, usize, usize)>> = Vec::new();
        let mut row = (usize::MAX, 0);
        for range in &ranges {
            let (first, last) = lines_of(text, *range);
            if first != last {
                self.failed = true;
                return;
            }
            row = if row.0 == first {
                (first, row.1 + 1)
            } else {
                (first, 0)
            };
            let (_, col) = text.pos_to_line_col(cursor(text, *range));
            let cell = text::cell_of(text, first, col, tab_width);
            if columns.len() <= row.1 {
                columns.push(Vec::new());
            }
            columns[row.1].push((range.from(), first, cell));
        }
        let mut shifted = std::collections::HashMap::new();
        let mut edits = Vec::new();
        for column in columns {
            let at = |line: usize, cell: usize, shifted: &std::collections::HashMap<_, _>| {
                cell + shifted.get(&line).copied().unwrap_or(0)
            };
            let widest = (column.iter())
                .map(|(_, line, cell)| at(*line, *cell, &shifted))
                .max()
                .unwrap_or(0);
            for (pos, line, cell) in column {
                let by = widest - at(line, cell, &shifted);
                if by > 0 {
                    *shifted.entry(line).or_insert(0) += by;
                    edits.push((pos, by));
                }
            }
        }
        if edits.iter().map(|(_, by)| by).sum::<usize>() > MAX_OUTPUT {
            return self.error(host, Message::TooLarge);
        }
        edits.sort_by_key(|edit| edit.0);
        let edits = edits
            .into_iter()
            .map(|(pos, by)| (pos, pos, " ".repeat(by)))
            .collect();
        self.apply_mapped(host, edits, ranges, primary);
    }

    /// 返回各选区的文本。超过可以修改的大小时提示并返回 `None`。
    pub(super) fn texts(
        &mut self,
        host: &mut impl Host,
        ranges: &[Selection],
    ) -> Option<Vec<String>> {
        if !ranges.iter().all(|s| host.fits(s.from(), s.to())) {
            self.error(host, crate::host::Message::TooLarge);
            return None;
        }
        let text = host.text();
        let texts = ranges.iter().map(|s| text.substring(s.from(), s.to()));
        Some(texts.collect())
    }
}

/// 返回选区 `s` 是否恰好覆盖若干整行。
pub(super) fn is_linewise(text: &impl Lines, s: Selection) -> bool {
    let s = widened(text, s);
    let (first, last) = lines_of(text, s);
    s.from() == text.line_start(first)
        && s.to() == line_start(text, last + 1)
        && s.to() > text.line_end(last)
}
