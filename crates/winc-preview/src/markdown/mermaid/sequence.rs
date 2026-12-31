//! 时序图（`sequenceDiagram`）的解析：参与者按首次出现的顺序编号，事件按源码顺序排列。

use super::{label, split_first_token};

const MAX_ACTORS: usize = 64;
const MAX_EVENTS: usize = 500;

/// 时序图的参与者。
#[derive(Debug, Clone, PartialEq)]
pub struct Actor {
    /// 源码中写的参与者名。
    pub id: String,
    /// 显示的名字（`participant A as 张三`）。
    pub label: String,
    /// 由 `actor` 声明：绘制成人形图案，而不是方框。
    pub person: bool,
}

/// 时序图消息线端点的箭头样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrow {
    /// `->>`：实心箭头。
    Filled,
    /// `->`：没有箭头。
    Plain,
    /// `-x`：叉形。
    Cross,
    /// `-)`：开口箭头，用于异步消息。
    Open,
}

/// 注释相对参与者的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// `left of`。
    Left,
    /// `right of`。
    Right,
    /// `over`：覆盖在一个参与者或两个参与者之间。
    Over,
}

/// 时序图中按从上往下顺序排列的事件。
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// 消息：发送方与接收方（[`Sequence::actors`] 的序号）、文字、线型、箭头，以及 `+`、`-`
    /// 标记的激活状态变化。
    Message {
        /// 发送方在 [`Sequence::actors`] 中的序号。
        from: usize,
        /// 接收方在 [`Sequence::actors`] 中的序号。
        to: usize,
        /// 消息的文字。
        text: String,
        /// 是否为虚线（`-->>`，通常表示回复）。
        dotted: bool,
        /// 箭头样式。
        arrow: Arrow,
        /// 是否两端都有箭头（`<<->>`）。
        both: bool,
        /// 激活状态变化：`+` 为 `Some(true)`（激活接收方），`-` 为 `Some(false)`
        /// （取消激活发送方）。
        activate: Option<bool>,
    },
    /// 注释：位置、关联的参与者、文字。
    Note {
        /// 注释位于参与者的哪一侧。
        side: Side,
        /// 关联的两个参与者（[`Sequence::actors`] 的序号），`over` 只写一个时两项相同。
        actors: (usize, usize),
        /// 注释的文字。
        text: String,
    },
    /// 分组框的开始：关键字（`loop`、`alt` 等）和框上的说明。
    Begin(String, String),
    /// 分组框内相邻两段之间的分隔：关键字（`else`、`and`、`option`）和下一段的说明。
    Divide(String),
    /// 分组框的结束关键字 `end`。
    End,
    /// 单独激活或取消激活参与者：序号，`true` 为 `activate`。
    Activate(usize, bool),
}

/// 时序图。
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    /// 参与者，按从左到右的顺序排列。
    pub actors: Vec<Actor>,
    /// 事件，按从上到下的顺序排列。
    pub events: Vec<Event>,
    /// 是否为消息显示序号（`autonumber`）。
    pub numbered: bool,
    /// 图的标题，源码没有给出时为 `None`。
    pub title: Option<String>,
}

/// 返回参与者的序号，首次出现时先用标识符作为显示名。
fn actor(seq: &mut Sequence, id: &str) -> usize {
    let id = id.trim();
    match seq.actors.iter().position(|a| a.id == id) {
        Some(i) => i,
        None => {
            seq.actors.push(Actor {
                id: id.to_owned(),
                label: id.to_owned(),
                person: false,
            });
            seq.actors.len() - 1
        }
    }
}

/// 解析时序图的正文。
pub(super) fn parse(lines: &[&str]) -> Sequence {
    let mut seq = Sequence {
        actors: Vec::new(),
        events: Vec::new(),
        numbered: false,
        title: None,
    };
    for &line in lines {
        if seq.actors.len() > MAX_ACTORS || seq.events.len() >= MAX_EVENTS {
            break;
        }
        let (word, rest) = split_first_token(line).unwrap_or((line, ""));
        match word {
            "participant" | "actor" => {
                let (id, name) = rest.split_once(" as ").unwrap_or((rest, rest));
                let i = actor(&mut seq, id);
                seq.actors[i].label = label(name);
                seq.actors[i].person = word == "actor";
                continue;
            }
            "autonumber" => {
                seq.numbered = true;
                continue;
            }
            "title" => {
                seq.title = Some(label(rest.trim_start_matches(':')));
                continue;
            }
            "activate" | "deactivate" => {
                let i = actor(&mut seq, rest);
                seq.events.push(Event::Activate(i, word == "activate"));
                continue;
            }
            "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" => {
                seq.events.push(Event::Begin(word.to_owned(), label(rest)));
                continue;
            }
            "else" | "and" | "option" => {
                seq.events.push(Event::Divide(label(rest)));
                continue;
            }
            "end" => {
                seq.events.push(Event::End);
                continue;
            }
            "box" | "create" | "destroy" | "links" | "link" | "properties" | "details" => continue,
            _ => {}
        }
        if word.eq_ignore_ascii_case("note") {
            let (place, text) = rest.split_once(':').unwrap_or((rest, ""));
            let place = place.trim();
            // 方位关键字不区分大小写，参与者的名字保持原样。
            let after = |prefix: &str| {
                place
                    .get(..prefix.len())
                    .filter(|p| p.eq_ignore_ascii_case(prefix))
                    .map(|_| &place[prefix.len()..])
            };
            let (side, who) = if let Some(w) = after("left of") {
                (Side::Left, w)
            } else if let Some(w) = after("right of") {
                (Side::Right, w)
            } else {
                (Side::Over, after("over").unwrap_or(place))
            };
            let (a, b) = who.split_once(',').unwrap_or((who, who));
            let a = actor(&mut seq, a);
            let b = actor(&mut seq, b);
            seq.events.push(Event::Note {
                side,
                actors: (a, b),
                text: label(text),
            });
            continue;
        }
        if let Some(event) = message(&mut seq, line) {
            seq.events.push(event);
        }
    }
    seq
}

/// 一条消息 `A->>+B: 文字`。
fn message(seq: &mut Sequence, line: &str) -> Option<Event> {
    // 长的箭头先认。
    const ARROWS: &[(&str, bool, Arrow, bool)] = &[
        ("<<-->>", true, Arrow::Filled, true),
        ("<<->>", false, Arrow::Filled, true),
        ("-->>", true, Arrow::Filled, false),
        ("->>", false, Arrow::Filled, false),
        ("--x", true, Arrow::Cross, false),
        ("-x", false, Arrow::Cross, false),
        ("--)", true, Arrow::Open, false),
        ("-)", false, Arrow::Open, false),
        ("-->", true, Arrow::Plain, false),
        ("->", false, Arrow::Plain, false),
    ];
    let (head, text) = line.split_once(':').unwrap_or((line, ""));
    let (at, &(mark, dotted, arrow, both)) = ARROWS
        .iter()
        .filter_map(|a| head.find(a.0).map(|i| (i, a)))
        .min_by_key(|&(i, a)| (i, std::cmp::Reverse(a.0.len())))?;
    let from = head[..at].trim();
    let mut to = head[at + mark.len()..].trim();
    let mut activate = None;
    if let Some(t) = to.strip_prefix('+') {
        activate = Some(true);
        to = t.trim();
    } else if let Some(t) = to.strip_prefix('-') {
        activate = Some(false);
        to = t.trim();
    }
    if from.is_empty() || to.is_empty() {
        return None;
    }
    let from = actor(seq, from);
    let to = actor(seq, to);
    Some(Event::Message {
        from,
        to,
        text: label(text),
        dotted,
        arrow,
        both,
        activate,
    })
}
