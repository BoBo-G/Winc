//! Helix 键位的移动：求出每个选区新的光标，普通模式下选中经过的词，选择模式下延伸选区。

use winc_core::{Lines, Selection, movement as grapheme};

use super::{Word, cursor, line_start, put};
use crate::command::{Mode, Motion};
use crate::host::Host;
use crate::motion::{self, Env, Find, MAX_STEPS, Moved, Want, WantUpdate};
use crate::parser::Movement;
use crate::text;
use crate::vim::Vim;

/// 是否为换行符的一部分。
fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r')
}

/// 相邻的字符 `before` 与 `after`（按移动的方向排列）之间是否为按词移动的目标。
fn reached(word: Word, big: bool, before: char, after: char) -> bool {
    // 换行符自成一类。
    let class = |c: char| (!is_break(c)).then(|| text::class(Some(c), big));
    if class(before) == class(after) {
        return false;
    }
    let blank = |c: char| class(c).is_none_or(|class| class == 0);
    match word {
        Word::NextStart => is_break(after) || !blank(after),
        Word::NextEnd | Word::PreviousStart => is_break(after) || !blank(before),
    }
}

/// 从 `origin` 起移动一个词，返回经过的选区。
fn next_word(text: &impl Lines, word: Word, big: bool, origin: Selection) -> Selection {
    let forward = word != Word::PreviousStart;
    let before = |pos: usize| pos.checked_sub(1).and_then(|pos| text.char_at(pos));
    let ahead = |pos: usize| {
        if forward {
            text.char_at(pos)
        } else {
            before(pos)
        }
    };
    let advance = |pos: usize| if forward { pos + 1 } else { pos - 1 };
    let Selection {
        mut anchor,
        mut head,
    } = origin;
    let mut last = if forward {
        before(head)
    } else {
        text.char_at(head)
    };
    while let Some(c) = ahead(head).filter(|c| is_break(*c)) {
        last = Some(c);
        head = advance(head);
    }
    if last.is_some_and(is_break) {
        anchor = head;
    }
    let start = head;
    while let Some(c) = ahead(head) {
        if last.is_none_or(|last| reached(word, big, last, c)) {
            if head != start {
                break;
            }
            anchor = head;
        }
        last = Some(c);
        head = advance(head);
    }
    Selection::new(anchor, head)
}

/// 从选区 `s` 起移动 `count` 个词。
fn words(text: &impl Lines, s: Selection, word: Word, big: bool, count: usize) -> Selection {
    let forward = word != Word::PreviousStart;
    if s.head == if forward { text.end_pos() } else { 0 } {
        return s;
    }
    let at = cursor(text, s);
    let next = grapheme::next_grapheme(text, at);
    let mut s = if forward {
        Selection::new(at, next)
    } else {
        Selection::new(next, at)
    };
    for _ in 0..count {
        let moved = next_word(text, word, big, s);
        if moved == s {
            break;
        }
        s = moved;
    }
    s
}

/// 从选区 `s` 起移动 `count` 个段落。`extend` 为真时保留起点。
fn paragraphs(
    text: &impl Lines,
    s: Selection,
    forward: bool,
    count: usize,
    extend: bool,
) -> Selection {
    let lines = text.line_count();
    let empty = |line: usize| line < lines && text.line_len(line) == 0;
    let at = cursor(text, s);
    let mut line = text.line_of(at);
    let (head, anchor) = if forward {
        let leaves = empty(line)
            && !empty(line + 1)
            && grapheme::next_grapheme(text, at) == line_start(text, line + 1);
        line += usize::from(leaves);
        for _ in 0..count {
            let before = line;
            while line < lines && !empty(line) {
                line += 1;
            }
            while empty(line) {
                line += 1;
            }
            if line == before {
                break;
            }
        }
        (line_start(text, line), if leaves { s.head } else { at })
    } else {
        let enters = line > 0 && empty(line - 1) && !empty(line);
        let first = text.line_start(line) == at;
        line += usize::from(enters && !first);
        for _ in 0..count {
            let before = line;
            while line > 0 && empty(line - 1) {
                line -= 1;
            }
            while line > 0 && !empty(line - 1) {
                line -= 1;
            }
            if line == before {
                break;
            }
        }
        let anchor = if enters && first { at } else { s.head };
        (line_start(text, line), anchor)
    };
    if extend {
        Selection::new(put(text, s, head, true).anchor, head)
    } else {
        Selection::new(anchor, head)
    }
}

/// 从 `from` 起执行 Vim 键位的动作 `motion`。
fn evaluate(
    host: &impl Host,
    motion: Motion,
    from: usize,
    want: Want,
    count: Option<u32>,
) -> Option<Moved> {
    let env = Env {
        host,
        from,
        want,
        count,
        operator: None,
        visual: true,
    };
    motion::evaluate(&env, Movement { motion, arg: None }, &mut None)
}

impl Vim {
    /// 是否在选择模式下：移动时延伸选区。
    pub(super) fn extends(&self) -> bool {
        self.mode == Mode::Visual
    }

    /// 把每个选区的光标移到 `target` 给出的位置。返回 `None` 的选区不变，都不变时命令失败。
    fn move_to<H: Host>(
        &mut self,
        host: &mut H,
        mut target: impl FnMut(&H, Selection) -> Option<usize>,
    ) {
        let extend = self.extends();
        let (mut ranges, primary) = self.ranges(host);
        let mut moved = false;
        for range in &mut ranges {
            if let Some(pos) = target(&*host, *range) {
                *range = put(host.text(), *range, pos, extend);
                moved = true;
            }
        }
        self.failed |= !moved;
        self.set_ranges(host, ranges, primary);
    }

    /// 左右移动 `count` 个字符。
    pub(super) fn move_chars(&mut self, host: &mut impl Host, right: bool, count: usize) {
        self.move_to(host, |host, s| {
            let text = host.text();
            let mut pos = cursor(text, s);
            for _ in 0..count {
                let next = if right {
                    grapheme::next_grapheme(text, pos)
                } else {
                    grapheme::prev_grapheme(text, pos)
                };
                if next == pos {
                    break;
                }
                pos = next;
            }
            Some(pos)
        });
    }

    /// 上下移动 `count` 行，保持期望列。`display` 为真时按显示行。
    pub(super) fn move_lines(
        &mut self,
        host: &mut impl Host,
        down: bool,
        display: bool,
        count: usize,
    ) {
        let motion = match (down, display) {
            (true, true) => Motion::DisplayDown,
            (false, true) => Motion::DisplayUp,
            (true, false) => Motion::Down,
            (false, false) => Motion::Up,
        };
        let extend = self.extends();
        let (mut ranges, primary) = self.ranges(host);
        let mut wants = Vec::with_capacity(ranges.len());
        for (index, range) in ranges.iter_mut().enumerate() {
            let text = host.text();
            let from = cursor(text, *range);
            let want = match self.helix.wants.get(index) {
                Some(want) => *want,
                None => Want::Cell(text::want_cell(text, from, host.tab_width())),
            };
            let go = |count: usize| {
                let count = u32::try_from(count).unwrap_or(u32::MAX);
                evaluate(&*host, motion, from, want, Some(count))
            };
            // 次数超过剩余的行数时移到第一行或最后一行。
            let line = text::line_of(text, from);
            let rest = if down {
                text::last_line(text) - line
            } else {
                line
            };
            let moved = go(count).or_else(|| (rest > 0).then(|| go(rest)).flatten());
            let Some(moved) = moved else {
                wants.push(want);
                continue;
            };
            *range = put(text, *range, moved.pos, extend);
            wants.push(match moved.want {
                WantUpdate::Set(want) => want,
                _ => want,
            });
        }
        let count = ranges.len();
        self.set_ranges(host, ranges, primary);
        if host.selections().len() == count {
            self.helix.wants = wants;
        }
    }

    /// 按词移动。
    pub(super) fn move_words(&mut self, host: &mut impl Host, word: Word, big: bool, count: usize) {
        let extend = self.extends();
        self.each_range(host, |text, s| {
            let moved = words(text, s, word, big, count);
            if extend {
                put(text, s, cursor(text, moved), true)
            } else {
                moved
            }
        });
    }

    /// 执行字符查找 `find`，跨行进行，普通模式下选中光标到目标之间的文本。
    pub(super) fn find_char(&mut self, host: &mut impl Host, find: Find, count: usize) {
        let extend = self.extends();
        // 各选区合计最多检查 `MAX_STEPS` 行。
        let lines = (MAX_STEPS / host.selections().len().max(1)).max(1);
        let mut found = false;
        self.each_range(host, |text, s| {
            let at = cursor(text, s);
            let Some(pos) = find.target(text, at, count, true, lines) else {
                return s;
            };
            found = true;
            let from = if extend { s } else { Selection::point(at) };
            put(text, from, pos, true)
        });
        self.failed |= !found;
    }

    /// 移到行内的位置。`count` 是显示列。
    pub(super) fn move_in_line(&mut self, host: &mut impl Host, motion: Motion, count: usize) {
        self.move_to(host, |host, s| {
            let text = host.text();
            let line = text.line_of(cursor(text, s));
            Some(match motion {
                Motion::LineStart => text.line_start(line),
                Motion::LineEnd => text::last_char(text, line),
                Motion::FirstNonBlank => text::first_non_blank(text, line),
                _ => text::pos_at_cell(text, line, count - 1, host.tab_width()),
            })
        });
    }

    /// 移到窗口中的行。
    pub(super) fn move_in_window(
        &mut self,
        host: &mut impl Host,
        motion: Motion,
        count: Option<u32>,
    ) {
        match evaluate(&*host, motion, self.caret(host), self.want, count) {
            Some(moved) => self.goto_line(host, host.text().line_of(moved.pos)),
            None => self.failed = true,
        }
    }

    /// 记下当前位置之后把各选区的光标移到 `pos`。
    pub(super) fn goto_pos(&mut self, host: &mut impl Host, pos: usize) {
        self.set_context(host, self.caret(host));
        self.move_to(host, |_, _| Some(pos));
    }

    /// 移到第 `line` 行（从 0 起）的行首，超出文本时移到最后一行。
    pub(super) fn goto_line(&mut self, host: &mut impl Host, line: usize) {
        let text = host.text();
        let pos = text.line_start(line.min(text::last_line(text)));
        self.goto_pos(host, pos);
    }

    /// 按段落移动。
    pub(super) fn move_paragraphs(&mut self, host: &mut impl Host, forward: bool, count: usize) {
        let extend = self.extends();
        self.each_range(host, |text, s| paragraphs(text, s, forward, count, extend));
    }

    /// 光标在括号上时移到与之成对的括号。
    pub(super) fn match_pair(&mut self, host: &mut impl Host) {
        self.move_to(host, |host, s| {
            let text = host.text();
            let at = cursor(text, s);
            let bracket = matches!(text.char_at(at)?, '(' | ')' | '[' | ']' | '{' | '}');
            bracket.then(|| motion::pair::matching(text, at)).flatten()
        });
    }
}
