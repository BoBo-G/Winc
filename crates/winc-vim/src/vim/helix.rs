//! Helix 键位：普通与选择模式先选择、后操作，普通光标选中所在的字符。
//!
//! 与 Vim 键位共用插入模式、寄存器、宏、命令行、滚动、跳转与文本的求值。这里只有按键表、按键的
//! 解析与命令的分发。选择模式记作 [`Mode::Visual`]，此时可视选区（[`Vim::visual_kind`]）仍为空。
//!
//! 各选区都恰好是一个字符时，交给宿主的是位于该字符的光标，宿主的其他命令因此按没有选区处理。
//! 文本对象的内部可以为空，此时保留原始端点，以免把右侧的分隔符算入选区。

mod change;
mod movement;
mod search;
mod select;

use std::sync::OnceLock;

use winc_core::selection::merge;
use winc_core::{Lines, Selection, movement as grapheme};

use super::{Shared, Vim, edit, swallowed};
use crate::command::{Focusing, Mode, Motion, Operator, Scrolling};
use crate::host::{AppCommand, Host, Input, Listing, Message, Symbols};
use crate::key::{Key, Named, notation};
use crate::motion::{Find, Want};
use crate::operator;
use crate::parser::counted;
use crate::text;

pub(super) use change::How;
pub use search::Filter;

/// 按词移动的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    /// 后一个词的开头。
    NextStart,
    /// 后一个词的末尾。
    NextEnd,
    /// 前一个词的开头。
    PreviousStart,
}

/// 进入插入模式的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    /// 选区之前。
    Before,
    /// 选区之后。
    After,
    /// 行首的第一个非空白字符之前。
    LineStart,
    /// 行尾。
    LineEnd,
    /// 在下方新开的一行。
    Below,
    /// 在上方新开的一行。
    Above,
}

/// 一条命令。
#[derive(Debug, PartialEq, Eq)]
enum Cmd {
    /// 左右移动一个字符，越过行的两端。真为向右。
    Char(bool),
    /// 上下移动一个显示行。真为向下。
    Line(bool),
    /// 上下移动一个文本行。真为向下。
    TextLine(bool),
    /// 按词移动。真为只以空白分隔。
    Word(Word, bool),
    /// 查找字符。
    Find(Motion),
    /// 重复上一次的字符查找。
    RepeatFind,
    /// 移到行内的位置。
    InLine(Motion),
    /// 移到窗口中的行。
    InWindow(Motion),
    /// 移到文本开头，有次数时移到该行。
    FileStart,
    /// 移到次数给出的行。
    GotoLine,
    /// 移到最后一行。
    FileEnd,
    /// 移到上一次修改的位置。
    LastChange,
    /// 移到段落的边界。真为向后文。
    Paragraph(bool),
    /// 移到成对的括号。
    MatchPair,
    /// 滚动。
    Scroll(Scrolling),
    /// 后续的滚动命令省去前缀，直到按下 `<Esc>`。
    Sticky,
    /// 在跳转历史中移动。真为后退。
    Jump(bool),
    /// 把当前位置记入跳转历史。
    SaveJump,

    /// 切换选择模式。
    Select,
    /// 选中整个文本。
    SelectAll,
    /// 选中整行，已是整行时延伸到下一行。
    ExtendLine,
    /// 把选区扩大到整行。
    GrowToLines,
    /// 把选区缩小到完整的行。
    ShrinkToLines,
    /// 收为光标所在的一个字符。
    Collapse,
    /// 交换选区的两端。
    Flip,
    /// 使光标位于选区的末端。
    Forward,
    /// 只保留主选区。
    KeepPrimary,
    /// 去掉主选区。
    RemovePrimary,
    /// 把选区复制到相邻的行。真为向下。
    CopyToLine(bool),
    /// 轮换主选区。真为下一个。
    Rotate(bool),
    /// 轮换各选区的文本。真为下一个。
    RotateText(bool),
    /// 按行拆分。
    SplitLines,
    /// 合并全部选区。
    MergeAll,
    /// 合并首尾相接的选区。
    MergeAdjacent,
    /// 去掉两端的空白。
    Trim,
    /// 按显示列对齐。
    Align,
    /// 输入模式，按其匹配改动选区。
    Filter(Filter),
    /// 选中文本对象。真为连同两侧。
    Object(bool),
    /// 移到函数或类型并选中。真为向后文。
    Symbol(Symbols, bool),

    /// 输入模式并查找。真为向后文。
    Search(bool),
    /// 重复上一次查找。真为向后文。
    SearchAgain(bool),
    /// 以选区的文本为模式。真为限定词的边界。
    SearchSelection(bool),

    /// 进入插入模式。
    Insert(Entry),
    /// 删除选区并进入插入模式。真为写入寄存器。
    Change(bool),
    /// 删除选区。真为写入寄存器。
    Delete(bool),
    /// 复制选区。真为只复制主选区。
    Yank(bool),
    /// 粘贴。真为在选区之后。
    Paste(bool),
    /// 以寄存器的内容替换选区。
    ReplaceWithYanked,
    /// 把各字符替换为键入的字符。
    ReplaceChar,
    /// 变换大小写。
    Recase(Operator),
    /// 改变缩进。真为增加。
    Indent(bool),
    /// 格式化。
    Format,
    /// 合并行。真为选中插入的空格。
    Join(bool),
    /// 增减数。真为增加。
    Add(bool),
    /// 切换行注释。
    Comment,
    /// 新增空行而不进入插入模式。真为在下方。
    BlankLine(bool),
    /// 加上成对的符号。
    SurroundAdd,
    /// 替换成对的符号。
    SurroundReplace,
    /// 删除成对的符号。
    SurroundDelete,
    /// 撤销。
    Undo,
    /// 重做。
    Redo,
    /// 重复上一次插入。
    RepeatInsert,

    /// 指定寄存器。
    Register,
    /// 开始记录宏。
    Record,
    /// 回放宏。
    Play,
    /// 输入命令行。
    CommandLine,
    /// 切换标签。真为下一个。
    Buffer(bool),
    /// 以系统剪贴板为寄存器执行命令。
    Clipboard(&'static Self),
    /// 交给宿主的命令。
    App(AppCommand),
    /// 按英文名执行宿主的命令。
    Run(&'static str),
}

impl Cmd {
    /// 命令之后还要键入的字符数。
    fn args(&self) -> usize {
        match self {
            Self::SurroundReplace => 2,
            Self::Find(_)
            | Self::ReplaceChar
            | Self::SurroundAdd
            | Self::SurroundDelete
            | Self::Object(_)
            | Self::Register => 1,
            _ => 0,
        }
    }
}

/// 关闭当前标签。
const CLOSE: Cmd = Cmd::App(AppCommand::Quit {
    write: false,
    force: false,
});

/// 按键表：按键记法与命令，没有一项是另一项的前缀。
#[rustfmt::skip]
static KEYS: &[(&str, Cmd)] = &[
    ("h", Cmd::Char(false)), ("<Left>", Cmd::Char(false)),
    ("l", Cmd::Char(true)), ("<Right>", Cmd::Char(true)),
    ("j", Cmd::Line(true)), ("<Down>", Cmd::Line(true)),
    ("k", Cmd::Line(false)), ("<Up>", Cmd::Line(false)),
    ("w", Cmd::Word(Word::NextStart, false)), ("W", Cmd::Word(Word::NextStart, true)),
    ("e", Cmd::Word(Word::NextEnd, false)), ("E", Cmd::Word(Word::NextEnd, true)),
    ("b", Cmd::Word(Word::PreviousStart, false)), ("B", Cmd::Word(Word::PreviousStart, true)),
    ("f", Cmd::Find(Motion::FindForward)), ("F", Cmd::Find(Motion::FindBackward)),
    ("t", Cmd::Find(Motion::TillForward)), ("T", Cmd::Find(Motion::TillBackward)),
    ("<M-.>", Cmd::RepeatFind),
    ("<Home>", Cmd::InLine(Motion::LineStart)), ("<End>", Cmd::InLine(Motion::LineEnd)),
    ("G", Cmd::GotoLine),
    ("<C-b>", Cmd::Scroll(Scrolling::PageUp)), ("<PageUp>", Cmd::Scroll(Scrolling::PageUp)),
    ("<C-f>", Cmd::Scroll(Scrolling::PageDown)), ("<PageDown>", Cmd::Scroll(Scrolling::PageDown)),
    ("<C-u>", Cmd::Scroll(Scrolling::HalfUp)), ("<C-d>", Cmd::Scroll(Scrolling::HalfDown)),
    ("<C-o>", Cmd::Jump(true)), ("<Tab>", Cmd::Jump(false)), ("<C-s>", Cmd::SaveJump),

    ("r", Cmd::ReplaceChar), ("R", Cmd::ReplaceWithYanked),
    ("~", Cmd::Recase(Operator::ToggleCase)), ("`", Cmd::Recase(Operator::Lowercase)), ("<M-`>", Cmd::Recase(Operator::Uppercase)),
    ("i", Cmd::Insert(Entry::Before)), ("a", Cmd::Insert(Entry::After)),
    ("I", Cmd::Insert(Entry::LineStart)), ("A", Cmd::Insert(Entry::LineEnd)),
    ("o", Cmd::Insert(Entry::Below)), ("O", Cmd::Insert(Entry::Above)),
    (".", Cmd::RepeatInsert), ("u", Cmd::Undo), ("U", Cmd::Redo),
    ("y", Cmd::Yank(false)), ("p", Cmd::Paste(true)), ("P", Cmd::Paste(false)), ("\"", Cmd::Register),
    (">", Cmd::Indent(true)), ("<lt>", Cmd::Indent(false)), ("=", Cmd::Format),
    ("d", Cmd::Delete(true)), ("<M-d>", Cmd::Delete(false)),
    ("c", Cmd::Change(true)), ("<M-c>", Cmd::Change(false)),
    ("<C-a>", Cmd::Add(true)), ("<C-x>", Cmd::Add(false)),
    ("Q", Cmd::Record), ("q", Cmd::Play),

    ("s", Cmd::Filter(Filter::Select)), ("S", Cmd::Filter(Filter::Split)),
    ("K", Cmd::Filter(Filter::Keep)), ("<M-K>", Cmd::Filter(Filter::Remove)),
    ("<M-s>", Cmd::SplitLines), ("<M-->", Cmd::MergeAll), ("<M-_>", Cmd::MergeAdjacent),
    ("&", Cmd::Align), ("_", Cmd::Trim), (";", Cmd::Collapse), ("<M-;>", Cmd::Flip), ("<M-:>", Cmd::Forward),
    (",", Cmd::KeepPrimary), ("<M-,>", Cmd::RemovePrimary),
    ("C", Cmd::CopyToLine(true)), ("<M-C>", Cmd::CopyToLine(false)),
    ("(", Cmd::Rotate(false)), (")", Cmd::Rotate(true)),
    ("<M-(>", Cmd::RotateText(false)), ("<M-)>", Cmd::RotateText(true)),
    ("%", Cmd::SelectAll), ("x", Cmd::ExtendLine), ("X", Cmd::GrowToLines), ("<M-x>", Cmd::ShrinkToLines),
    ("J", Cmd::Join(false)), ("<M-J>", Cmd::Join(true)), ("<C-c>", Cmd::Comment),
    ("<M-o>", Cmd::Run("Expand Selection")), ("<M-Up>", Cmd::Run("Expand Selection")),
    ("<M-i>", Cmd::Run("Shrink Selection")), ("<M-Down>", Cmd::Run("Shrink Selection")),
    ("v", Cmd::Select), (":", Cmd::CommandLine),

    ("/", Cmd::Search(true)), ("?", Cmd::Search(false)),
    ("n", Cmd::SearchAgain(true)), ("N", Cmd::SearchAgain(false)),
    ("*", Cmd::SearchSelection(true)), ("<M-*>", Cmd::SearchSelection(false)),

    ("gg", Cmd::FileStart), ("ge", Cmd::FileEnd), ("g|", Cmd::InLine(Motion::Column)),
    ("gh", Cmd::InLine(Motion::LineStart)), ("gl", Cmd::InLine(Motion::LineEnd)), ("gs", Cmd::InLine(Motion::FirstNonBlank)),
    ("gt", Cmd::InWindow(Motion::WindowTop)), ("gc", Cmd::InWindow(Motion::WindowMiddle)),
    ("gb", Cmd::InWindow(Motion::WindowBottom)),
    ("gj", Cmd::TextLine(true)), ("gk", Cmd::TextLine(false)), ("g.", Cmd::LastChange),
    ("gd", Cmd::App(AppCommand::Definition)), ("gD", Cmd::Run("Go to Declaration")),
    ("gy", Cmd::Run("Go to Type Definition")), ("gi", Cmd::Run("Go to Implementation")),
    ("gr", Cmd::Run("Find All References")), ("gf", Cmd::App(AppCommand::OpenFile)),
    ("ga", Cmd::App(AppCommand::Alternate)), ("gn", Cmd::Buffer(true)), ("gp", Cmd::Buffer(false)),

    ("mm", Cmd::MatchPair), ("ms", Cmd::SurroundAdd), ("mr", Cmd::SurroundReplace), ("md", Cmd::SurroundDelete),
    ("ma", Cmd::Object(true)), ("mi", Cmd::Object(false)),

    ("Z", Cmd::Sticky),
    ("zz", Cmd::Scroll(Scrolling::Center)), ("zc", Cmd::Scroll(Scrolling::Center)),
    ("zt", Cmd::Scroll(Scrolling::Top)), ("zb", Cmd::Scroll(Scrolling::Bottom)),
    ("zj", Cmd::Scroll(Scrolling::LineDown)), ("z<Down>", Cmd::Scroll(Scrolling::LineDown)),
    ("zk", Cmd::Scroll(Scrolling::LineUp)), ("z<Up>", Cmd::Scroll(Scrolling::LineUp)),
    ("z<C-f>", Cmd::Scroll(Scrolling::PageDown)), ("z<PageDown>", Cmd::Scroll(Scrolling::PageDown)),
    ("z<C-b>", Cmd::Scroll(Scrolling::PageUp)), ("z<PageUp>", Cmd::Scroll(Scrolling::PageUp)),
    ("z<C-d>", Cmd::Scroll(Scrolling::HalfDown)), ("z<C-u>", Cmd::Scroll(Scrolling::HalfUp)),
    ("z/", Cmd::Search(true)), ("z?", Cmd::Search(false)),
    ("zn", Cmd::SearchAgain(true)), ("zN", Cmd::SearchAgain(false)),

    ("]f", Cmd::Symbol(Symbols::Function, true)), ("[f", Cmd::Symbol(Symbols::Function, false)),
    ("]t", Cmd::Symbol(Symbols::Type, true)), ("[t", Cmd::Symbol(Symbols::Type, false)),
    ("]p", Cmd::Paragraph(true)), ("[p", Cmd::Paragraph(false)),
    ("]d", Cmd::Run("Go to Next Problem")), ("[d", Cmd::Run("Go to Previous Problem")),
    ("]g", Cmd::Run("Go to Next Difference")), ("[g", Cmd::Run("Go to Previous Difference")),
    ("]<Space>", Cmd::BlankLine(true)), ("[<Space>", Cmd::BlankLine(false)),

    ("<C-w>h", Cmd::App(AppCommand::Focus(Focusing::Left))), ("<C-w>j", Cmd::App(AppCommand::Focus(Focusing::Down))),
    ("<C-w>k", Cmd::App(AppCommand::Focus(Focusing::Up))), ("<C-w>l", Cmd::App(AppCommand::Focus(Focusing::Right))),
    ("<C-w>w", Cmd::App(AppCommand::Focus(Focusing::Next))), ("<C-w><C-w>", Cmd::App(AppCommand::Focus(Focusing::Next))),
    ("<C-w>v", Cmd::Run("Split Editor Right")), ("<C-w>s", Cmd::Run("Split Editor Down")),
    ("<C-w>q", CLOSE), ("<C-w>o", Cmd::App(AppCommand::Only)),

    ("<Space>f", Cmd::Run("Go to File")), ("<Space>b", Cmd::App(AppCommand::List(Listing::Buffers))),
    ("<Space>s", Cmd::Run("Go to Symbol in Editor")), ("<Space>d", Cmd::Run("Show or Hide Problems")),
    ("<Space>g", Cmd::Run("Git: Show Uncommitted Changes")), ("<Space>/", Cmd::App(AppCommand::SearchFiles)),
    ("<Space>?", Cmd::Run("Show All Commands")), ("<Space>k", Cmd::App(AppCommand::Hover)),
    ("<Space>r", Cmd::App(AppCommand::Rename)), ("<Space>a", Cmd::Run("Show Code Actions")),
    ("<Space>c", Cmd::Comment), ("<Space>C", Cmd::Run("Toggle Block Comment")),
    ("<Space>y", Cmd::Clipboard(&Cmd::Yank(false))), ("<Space>Y", Cmd::Clipboard(&Cmd::Yank(true))),
    ("<Space>p", Cmd::Clipboard(&Cmd::Paste(true))), ("<Space>P", Cmd::Clipboard(&Cmd::Paste(false))),
    ("<Space>R", Cmd::Clipboard(&Cmd::ReplaceWithYanked)),
    ("<Space>wh", Cmd::App(AppCommand::Focus(Focusing::Left))), ("<Space>wj", Cmd::App(AppCommand::Focus(Focusing::Down))),
    ("<Space>wk", Cmd::App(AppCommand::Focus(Focusing::Up))), ("<Space>wl", Cmd::App(AppCommand::Focus(Focusing::Right))),
    ("<Space>ww", Cmd::App(AppCommand::Focus(Focusing::Next))),
    ("<Space>wv", Cmd::Run("Split Editor Right")), ("<Space>ws", Cmd::Run("Split Editor Down")),
    ("<Space>wq", CLOSE), ("<Space>wo", Cmd::App(AppCommand::Only)),
];

/// 返回解析之后的按键表。
fn table() -> &'static [(Vec<Key>, &'static Cmd)] {
    static TABLE: OnceLock<Vec<(Vec<Key>, &Cmd)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (KEYS.iter())
            .map(|(keys, cmd)| (notation::parse(keys), cmd))
            .collect()
    })
}

/// Helix 键位是否有以 `key` 开头的命令。
pub fn helix_defines(key: Key) -> bool {
    table().iter().any(|(keys, _)| keys.first() == Some(&key))
}

/// 返回按键表中按英文名执行的宿主命令。
pub fn helix_app_commands() -> impl Iterator<Item = &'static str> {
    KEYS.iter().filter_map(|(_, cmd)| match cmd {
        Cmd::Run(name) => Some(*name),
        _ => None,
    })
}

/// Helix 键位的状态。
#[derive(Debug, Default)]
pub(super) struct Helix {
    /// 是否启用。
    pub(super) on: bool,
    /// 未完成的命令已输入的全部按键，用于显示。
    keys: Vec<Key>,
    /// 其中用于查表的按键。
    typed: Vec<Key>,
    /// 次数。
    count: Option<u32>,
    /// 寄存器。
    register: Option<char>,
    /// 等待字符的命令与已键入的字符。
    waiting: Option<(&'static Cmd, Vec<char>)>,
    /// 滚动命令是否省去前缀。
    sticky: bool,
    /// 上下移动时各选区的期望列。为空时按光标所在的列。
    wants: Vec<Want>,
    /// 选区中有空文本对象，宿主保存的是对象本身的范围。
    empty_object: bool,
    /// 上一次的字符查找。
    last_find: Option<Find>,
    /// 等待模式的输入。
    pub(super) asking: Option<search::Asking>,
    /// 插入开始时的状态。
    held: Option<change::Held>,
}

impl Helix {
    /// 是否没有未完成的命令。
    pub(super) fn is_idle(&self) -> bool {
        self.keys.is_empty() && !self.sticky
    }

    /// 返回未完成的命令已输入的按键。
    pub(super) fn pending(&self) -> &[Key] {
        &self.keys
    }

    /// 下一个按键是否为写入文本或在文本中查找的字符。
    pub(super) fn awaits_text(&self) -> bool {
        (self.waiting.as_ref())
            .is_some_and(|(cmd, _)| matches!(cmd, Cmd::Find(_) | Cmd::ReplaceChar))
    }

    /// 丢弃未完成的命令。
    pub(super) fn cancel(&mut self) {
        self.sticky = false;
        self.clear();
    }

    /// 清除已输入的按键。滚动命令省去前缀时保留前缀。
    fn clear(&mut self) {
        self.keys.clear();
        self.typed.clear();
        self.count = None;
        self.register = None;
        self.waiting = None;
        if self.sticky {
            self.keys.push(Key::char('Z'));
            self.typed.push(Key::char('z'));
        }
    }

    /// 丢弃与文档有关的状态。
    pub(super) fn detach(&mut self) {
        self.cancel();
        self.wants.clear();
        self.empty_object = false;
        self.asking = None;
        self.held = None;
    }
}

/// 返回选区 `s` 中光标所在字符的位置。
pub(super) fn cursor(text: &impl Lines, s: Selection) -> usize {
    if s.head > s.anchor {
        grapheme::prev_grapheme(text, s.head)
    } else {
        s.head
    }
}

/// 把 `s` 的两端限制在文本之内并对齐到字素边界，为空时扩大到一个字符。
fn widened(text: &impl Lines, s: Selection) -> Selection {
    let s = s.clamped(text.end_pos());
    let from = grapheme::snap_to_grapheme(text, s.from());
    if s.is_empty() {
        return Selection::new(from, grapheme::next_grapheme(text, from));
    }
    let to = match grapheme::snap_to_grapheme(text, s.to()) {
        to if to == s.to() && to > from => to,
        to => grapheme::next_grapheme(text, to.max(from)),
    };
    directed(from, to, s)
}

/// 返回 `from` 至 `to` 的选区，方向与 `like` 相同。
fn directed(from: usize, to: usize, like: Selection) -> Selection {
    if like.head < like.anchor {
        Selection::new(to, from)
    } else {
        Selection::new(from, to)
    }
}

/// 把选区 `s` 的光标移到 `pos` 处的字符：`extend` 为真时保留起点所在的字符，否则收为光标。
fn put(text: &impl Lines, s: Selection, pos: usize, extend: bool) -> Selection {
    if !extend {
        return Selection::point(pos);
    }
    let anchor = if s.head >= s.anchor && pos < s.anchor {
        grapheme::next_grapheme(text, s.anchor)
    } else if s.head < s.anchor && pos >= s.anchor {
        grapheme::prev_grapheme(text, s.anchor)
    } else {
        s.anchor
    };
    if anchor <= pos {
        Selection::new(anchor, grapheme::next_grapheme(text, pos))
    } else {
        Selection::new(anchor, pos)
    }
}

/// 返回选区 `s` 覆盖的首末行。
fn lines_of(text: &impl Lines, s: Selection) -> (usize, usize) {
    let last = if s.is_empty() {
        s.from()
    } else {
        grapheme::prev_grapheme(text, s.to()).max(s.from())
    };
    (text.line_of(s.from()), text.line_of(last))
}

/// 返回第 `line` 行行首的位置。行号超出文本时返回文本末尾。
fn line_start(text: &impl Lines, line: usize) -> usize {
    if line < text.line_count() {
        text.line_start(line)
    } else {
        text.end_pos()
    }
}

/// 返回命令的次数，未输入时为 1。
fn times(count: Option<u32>) -> usize {
    count.map_or(1, |n| usize::try_from(n).unwrap_or(usize::MAX))
}

impl Vim {
    /// 打开或关闭 Helix 键位。进行中的插入与等待的输入应当先结束。
    pub fn set_helix(&mut self, on: bool) {
        if self.helix.on != on {
            self.helix = Helix {
                on,
                ..Helix::default()
            };
            self.parser.reset();
            self.visual = None;
            self.shown = None;
            if self.mode == Mode::Visual {
                self.mode = Mode::Normal;
            }
        }
    }

    /// 是否使用 Helix 键位。
    pub fn is_helix(&self) -> bool {
        self.helix.on
    }

    /// 返回按位置排序、互不重叠的各选区与主选区的下标。
    fn ranges(&self, host: &impl Host) -> (Vec<Selection>, usize) {
        let (all, primary) = super::selections(host);
        if self.helix.empty_object {
            return (all, primary);
        }
        let text = host.text();
        merge(all.iter().map(|s| widened(text, *s)).collect(), primary)
    }

    /// 把选区设为 `ranges`，`primary` 是主选区的下标。为空的选区扩大到一个字符，重叠的合并。
    fn set_ranges(&mut self, host: &mut impl Host, ranges: Vec<Selection>, primary: usize) {
        let text = host.text();
        let ranges = ranges.into_iter().map(|s| widened(text, s)).collect();
        self.show_ranges(host, ranges, primary);
    }

    /// 提交端点已经确定的选区。空文本对象与单字符选区并存时，保留后者的两个端点以示区别。
    fn show_ranges(&mut self, host: &mut impl Host, ranges: Vec<Selection>, primary: usize) {
        let text = host.text();
        let (mut ranges, primary) = merge(ranges, primary);
        self.helix.empty_object = ranges
            .iter()
            .any(|s| s.is_empty() && s.head < text.end_pos());
        if !self.helix.empty_object
            && ranges
                .iter()
                .all(|s| s.is_empty() || grapheme::next_grapheme(text, s.from()) == s.to())
        {
            for range in &mut ranges {
                *range = Selection::point(range.from());
            }
        }
        self.helix.wants.clear();
        self.owned = false;
        host.set_selections(ranges, primary);
        self.shown = Some(host.selection());
    }

    /// 以 `f` 变换每个选区。
    fn each_range<H: Host>(
        &mut self,
        host: &mut H,
        mut f: impl FnMut(&H::Text, Selection) -> Selection,
    ) {
        let (mut ranges, primary) = self.ranges(host);
        let text = host.text();
        for range in &mut ranges {
            *range = f(text, *range);
        }
        self.set_ranges(host, ranges, primary);
    }

    /// 选区被其他操作改动之后，把各选区扩大到至少一个字符，模式不变。
    pub(super) fn helix_sync(&mut self, host: &mut impl Host) {
        if self.confirm.take().is_some() {
            host.end_group();
        }
        let (ranges, primary) = super::selections(host);
        self.set_ranges(host, ranges, primary);
    }

    /// 处理普通与选择模式下的按键，返回是否已处理。
    pub(super) fn helix_key(
        &mut self,
        shared: &mut Shared,
        host: &mut impl Host,
        key: Key,
    ) -> bool {
        if key == Key::named(Named::Esc) {
            if !self.helix.is_idle() {
                self.helix.cancel();
                return true;
            }
            if self.mode == Mode::Visual {
                self.mode = Mode::Normal;
                return true;
            }
            self.failed = true;
            // 多个选区在普通模式下保留。
            return host.selections().len() > 1;
        }
        if let Some((cmd, mut args)) = self.helix.waiting.take() {
            let typed = match key.as_char() {
                None if key == Key::named(Named::Enter) => Some('\n'),
                None if key == Key::named(Named::Tab) => Some('\t'),
                typed => typed,
            };
            let Some(typed) = typed else {
                self.helix.clear();
                self.failed = true;
                return true;
            };
            args.push(typed);
            self.helix.keys.push(key);
            self.helix_command(shared, host, cmd, args);
            return true;
        }
        let first = self.helix.typed.len() <= usize::from(self.helix.sticky);
        if first && let Some(count) = counted(self.helix.count, key) {
            self.helix.count = Some(count);
            self.helix.keys.push(key);
            return true;
        }
        let idle = self.helix.is_idle();
        self.helix.keys.push(key);
        self.helix.typed.push(key);
        let typed = &self.helix.typed;
        let mut found = table().iter().filter(|(keys, _)| keys.starts_with(typed));
        match found.next() {
            Some((keys, cmd)) if keys.len() == typed.len() => {
                self.helix_command(shared, host, cmd, Vec::new());
                true
            }
            Some(_) => true,
            None => {
                self.helix.clear();
                self.failed = true;
                !idle || swallowed(key)
            }
        }
    }

    /// 命令 `cmd` 的字符已齐时执行，否则继续等待。
    fn helix_command(
        &mut self,
        shared: &mut Shared,
        host: &mut impl Host,
        cmd: &'static Cmd,
        args: Vec<char>,
    ) {
        if args.len() < cmd.args() {
            self.helix.waiting = Some((cmd, args));
            return;
        }
        if *cmd == Cmd::Register {
            self.helix.register = args.first().copied();
            self.helix.typed.clear();
            return;
        }
        let (count, register) = (self.helix.count, self.helix.register);
        self.helix.sticky |= *cmd == Cmd::Sticky;
        self.helix.clear();
        if self.helix_ask(host, cmd, count) {
            return;
        }
        host.begin_group();
        host.note_selections(self.helix.empty_object);
        self.helix_run(shared, host, cmd, &args, count, register);
        self.check_context(host);
        if self.mode == Mode::Insert {
            self.insert_group = true;
        } else {
            host.note_selections(self.helix.empty_object);
            host.end_group();
        }
    }

    /// 执行命令 `cmd`。`args` 是命令之后键入的字符。
    fn helix_run(
        &mut self,
        shared: &mut Shared,
        host: &mut impl Host,
        cmd: &'static Cmd,
        args: &[char],
        count: Option<u32>,
        register: Option<char>,
    ) {
        let arg = args.first().copied().unwrap_or_default();
        match *cmd {
            Cmd::Char(right) => self.move_chars(host, right, times(count)),
            Cmd::Line(down) => self.move_lines(host, down, true, times(count)),
            Cmd::TextLine(down) => self.move_lines(host, down, false, times(count)),
            Cmd::Word(word, big) => self.move_words(host, word, big, times(count)),
            Cmd::Find(motion) => {
                let find = Find {
                    motion,
                    target: arg,
                };
                self.helix.last_find = Some(find);
                self.find_char(host, find, times(count));
            }
            Cmd::RepeatFind => match self.helix.last_find {
                Some(find) => self.find_char(host, find, times(count)),
                None => self.failed = true,
            },
            Cmd::InLine(place) => self.move_in_line(host, place, times(count)),
            Cmd::InWindow(place) => self.move_in_window(host, place, count),
            Cmd::FileStart => self.goto_line(host, times(count) - 1),
            Cmd::GotoLine => {
                if let Some(count) = count {
                    self.goto_line(host, times(Some(count)) - 1);
                }
            }
            Cmd::FileEnd => self.goto_line(host, usize::MAX),
            Cmd::LastChange => match host.mark('.') {
                Some(pos) => self.goto_pos(host, pos),
                None => self.failed = true,
            },
            Cmd::Symbol(kind, forward) => self.goto_symbol(host, kind, forward, times(count)),
            Cmd::Paragraph(forward) => self.move_paragraphs(host, forward, times(count)),
            Cmd::MatchPair => self.match_pair(host),
            Cmd::Scroll(scrolling) => self.scroll_helix(host, scrolling, count),
            Cmd::Sticky | Cmd::Register => {}
            Cmd::Jump(back) => self.jump(host, back, count),
            Cmd::SaveJump => host.record_jump(self.caret(host)),

            Cmd::Select => {
                self.mode = if self.mode == Mode::Visual {
                    Mode::Normal
                } else {
                    Mode::Visual
                };
            }
            Cmd::SelectAll
            | Cmd::ExtendLine
            | Cmd::GrowToLines
            | Cmd::ShrinkToLines
            | Cmd::Collapse
            | Cmd::Flip
            | Cmd::Forward
            | Cmd::KeepPrimary
            | Cmd::RemovePrimary
            | Cmd::Rotate(_)
            | Cmd::SplitLines
            | Cmd::MergeAll
            | Cmd::MergeAdjacent
            | Cmd::Trim => self.reselect_ranges(host, cmd, times(count)),
            Cmd::CopyToLine(down) => self.copy_to_lines(host, down, times(count)),
            Cmd::RotateText(next) => self.rotate_text(host, next, times(count)),
            Cmd::Align => self.align(host),
            Cmd::Object(around) => self.select_objects(host, arg, around, times(count)),

            // 由 `helix_ask` 处理。
            Cmd::Search(_) | Cmd::Filter(_) | Cmd::CommandLine => {}
            Cmd::SearchAgain(forward) => {
                self.search_ranges(shared, host, forward, times(count));
            }
            Cmd::SearchSelection(whole) => self.search_selection(shared, host, whole),

            Cmd::Insert(entry) => self.insert_beside(host, entry),
            Cmd::Change(yank) => self.change_ranges(shared, host, register, yank),
            Cmd::Delete(yank) => self.delete_ranges(shared, host, register, yank),
            Cmd::Yank(only) => self.yank_ranges(shared, host, register, only),
            Cmd::Paste(after) => self.paste_ranges(shared, host, register, after, times(count)),
            Cmd::ReplaceWithYanked => self.replace_ranges(shared, host, register, times(count)),
            Cmd::ReplaceChar => self.transform(host, |text| edit::replaced(text, arg)),
            Cmd::Recase(operator) => {
                self.transform(host, |text| operator::recased(text, operator));
            }
            Cmd::Indent(right) => self.indent_ranges(host, right, times(count)),
            Cmd::Format => {
                let (ranges, _) = self.ranges(host);
                self.failed |= !host.format_lines(self.line_groups(host, &ranges));
            }
            Cmd::Join(select) => self.join_ranges(host, select),
            Cmd::Add(up) => self.add_numbers(host, up, times(count)),
            Cmd::Comment => self.comment_ranges(host),
            Cmd::BlankLine(below) => self.blank_lines(host, below, times(count)),
            Cmd::SurroundAdd => self.surround_add(host, arg),
            Cmd::SurroundReplace => self.surround_replace(host, arg, args.get(1).copied()),
            Cmd::SurroundDelete => self.surround_replace(host, arg, None),
            Cmd::Undo | Cmd::Redo => self.undo_ranges(host, *cmd == Cmd::Undo, times(count)),
            Cmd::RepeatInsert => self.repeat_insert(shared, host, times(count)),

            Cmd::Record => self.start_recording(Some(register.unwrap_or('@'))),
            Cmd::Play => {
                self.play_register(shared, host, count, Some(register.unwrap_or('@')));
            }
            Cmd::Clipboard(cmd) => {
                self.helix_run(shared, host, cmd, args, count, Some('+'));
            }
            Cmd::Buffer(next) => {
                let step = isize::try_from(times(count)).unwrap_or(isize::MAX);
                self.hand(
                    host,
                    AppCommand::BufferStep(if next { step } else { -step }),
                );
            }
            Cmd::Run(name) => self.hand(host, AppCommand::Run(name.to_owned())),
            Cmd::App(ref command) => self.hand(host, command.clone()),
        }
    }

    /// 把命令交给宿主，宿主不接受时提示。
    fn hand(&mut self, host: &mut impl Host, command: AppCommand) {
        if !self.hand_over(host, command) {
            self.error(host, Message::Unsupported);
        }
    }

    /// 执行滚动命令：光标没有被移动时选区不变，被移动时选择模式下延伸主选区。
    fn scroll_helix(&mut self, host: &mut impl Host, scrolling: Scrolling, count: Option<u32>) {
        let (mut ranges, primary) = self.ranges(host);
        let before = self.caret(host);
        self.want = match self.helix.wants.get(primary) {
            Some(want) => *want,
            None => Want::Cell(text::want_cell(host.text(), before, host.tab_width())),
        };
        self.scroll(host, scrolling, count);
        let pos = self.caret(host);
        if pos != before {
            ranges[primary] = put(host.text(), ranges[primary], pos, self.mode == Mode::Visual);
        }
        self.set_ranges(host, ranges, primary);
    }

    /// 处理只属于 Helix 键位的插入模式按键，返回是否已处理。
    pub(super) fn helix_insert_key(&mut self, host: &mut impl Host, key: Key) -> bool {
        if key == Key::ctrl('d') {
            self.play(host, &Input::Delete { word: false });
        } else if key == Key::ctrl('x') {
            host.app(AppCommand::Run(
                "Trigger Language Server Completion".to_owned(),
            ));
        } else {
            return false;
        }
        true
    }
}
