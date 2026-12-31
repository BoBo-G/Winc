//! `` ```mermaid `` 代码块的解析：源码转成图的结构，布局和绘制由 `winc-app` 的预览完成。
//!
//! 支持的图：流程图（`graph`、`flowchart`，含 `subgraph`）、状态图（`stateDiagram`）、时序图
//! （`sequenceDiagram`）、饼图（`pie`）、类图（`classDiagram`）、实体关系图（`erDiagram`）、
//! 思维导图（`mindmap`）、Git 提交图（`gitGraph`）、甘特图（`gantt`）和架构图（`architecture-beta`）。
//! 流程图可指定节点和连线样式。忽略点击事件，已识别但尚不支持的图返回 [`Diagram::Unsupported`]。

use std::collections::HashMap;

pub mod architecture;
mod class;
mod er;
mod gantt;
mod git;
mod mindmap;
mod sequence;

pub use class::{Class, ClassBox, End, Relation};
pub use er::{Attribute, Card, Entity, Er, Link};
pub use gantt::{Gantt, Task, format_time, month_start};
pub use git::{Commit, CommitKind, Git};
pub use mindmap::{MindNode, MindShape, Mindmap};
pub use sequence::{Actor, Arrow, Event, Sequence, Side};

/// 一个 mermaid 图的结构。
#[derive(Debug, Clone, PartialEq)]
pub enum Diagram {
    /// 流程图、状态图。
    Flow(Flow),
    /// 时序图。
    Sequence(Sequence),
    /// 饼图。
    Pie(Pie),
    /// 类图。
    Class(Class),
    /// 实体关系图。
    Er(Er),
    /// 思维导图。
    Mindmap(Mindmap),
    /// Git 提交图。
    Git(Git),
    /// 甘特图。
    Gantt(Gantt),
    /// 架构图。
    Architecture(architecture::Architecture),
    /// 识别出种类但尚未支持绘制的图，内容为种类名（如 `radar-beta`）。
    Unsupported(String),
}

/// 流程图从起点向终点绘制时的方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// 从上往下（`TD`、`TB`）。
    Down,
    /// 从下往上。
    Up,
    /// 从左往右。
    Right,
    /// 从右往左。
    Left,
}

/// 节点的形状，由源码中文字两侧的括号决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// `[文字]`：矩形。
    Rect,
    /// `(文字)`：圆角矩形。
    Round,
    /// `([文字])`：两头是半圆。
    Stadium,
    /// `[[文字]]`：两边多一道竖线。
    Subroutine,
    /// `[(文字)]`：圆柱（数据库）。
    Cylinder,
    /// `((文字))`：圆形。
    Circle,
    /// `(((文字)))`：双层圆形。
    DoubleCircle,
    /// `>文字]`：左边是个缺口的旗子。
    Asym,
    /// `{文字}`：菱形（判断）。
    Diamond,
    /// `{{文字}}`：六边形。
    Hexagon,
    /// `[/文字/]`：平行四边形。
    Lean,
    /// `[\文字\]`。
    LeanLeft,
    /// `[/文字\]`：梯形。
    Trapezoid,
    /// `[\文字/]`：倒梯形。
    TrapezoidDown,
    /// 状态图的开始 `[*]`：实心圆点。
    Start,
    /// 状态图的结束 `[*]`：圆圈里一个实心点。
    End,
    /// 状态图的 `<<fork>>`、`<<join>>`：一道粗横条。
    Bar,
}

/// 流程图节点的自定义样式（来自 `classDef`、`class`、`:::` 和 `style`）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NodeStyle {
    /// 填充颜色（非预乘 RGBA）。
    pub fill: Option<[u8; 4]>,
    /// 边框颜色（非预乘 RGBA）。
    pub stroke: Option<[u8; 4]>,
    /// 边框宽度（逻辑像素）。
    pub stroke_width: Option<f32>,
    /// 节点文字颜色（非预乘 RGBA）。
    pub color: Option<[u8; 4]>,
}

impl NodeStyle {
    fn merge(&mut self, other: Self) {
        if other.fill.is_some() {
            self.fill = other.fill;
        }
        if other.stroke.is_some() {
            self.stroke = other.stroke;
        }
        if other.stroke_width.is_some() {
            self.stroke_width = other.stroke_width;
        }
        if other.color.is_some() {
            self.color = other.color;
        }
    }
}

/// 流程图连线的自定义样式（来自 `linkStyle`）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeStyle {
    /// 连线及箭头颜色（非预乘 RGBA）。
    pub stroke: Option<[u8; 4]>,
    /// 连线宽度（逻辑像素）。
    pub stroke_width: Option<f32>,
}

impl EdgeStyle {
    fn merge(&mut self, other: Self) {
        if other.stroke.is_some() {
            self.stroke = other.stroke;
        }
        if other.stroke_width.is_some() {
            self.stroke_width = other.stroke_width;
        }
    }
}

/// 流程图的一个节点。
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// 源码中写的节点名。
    pub id: String,
    /// 显示的文字，`\n` 表示换行。
    pub label: String,
    /// 形状。
    pub shape: Shape,
    /// 自定义节点样式。
    pub style: NodeStyle,
}

/// 连线的线型样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// `---`。
    Solid,
    /// `-.-`。
    Dotted,
    /// `===`。
    Thick,
    /// `~~~`：不绘制，只影响布局。
    Hidden,
}

/// 连线端点的线头形状。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head {
    /// 没有线头。
    None,
    /// 实心三角箭头。
    Arrow,
    /// `o`：圆圈。
    Circle,
    /// `x`：叉。
    Cross,
}

/// 流程图中连线指向的实体。子图的连线止于外框，不产生同名节点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Endpoint {
    /// 节点在 [`Flow::nodes`] 中的序号。
    Node(usize),
    /// 子图在 [`Flow::groups`] 中的序号。
    Group(usize),
}

/// 流程图的一条连线。
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// 连线起点。
    pub from: Endpoint,
    /// 连线终点。
    pub to: Endpoint,
    /// 连线上的文字，可以为空。
    pub label: String,
    /// 线型样式。
    pub line: Line,
    /// 终点的线头。
    pub head: Head,
    /// 起点的线头。
    pub tail: Head,
    /// 连线至少跨越的层数：连字符每多一个增加一层（`--->` 为 2，`-->` 为 1）。
    pub span: usize,
    /// 自定义连线样式。
    pub style: EdgeStyle,
}

/// `subgraph` 声明的一组节点及其外框。
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// 外框上的标题。
    pub title: String,
    /// 直接或间接属于该框的节点（[`Flow::nodes`] 的序号）。
    pub members: Vec<usize>,
    /// 子图内部声明的局部绘制方向（`direction TB/BT/LR/RL`），未声明时为 `None`。
    pub dir: Option<Dir>,
}

/// 按节点与连线排布的流程图，状态图也排成这种结构。
#[derive(Debug, Clone, PartialEq)]
pub struct Flow {
    /// 绘制方向。
    pub dir: Dir,
    /// 节点，按第一次出现的先后排列。
    pub nodes: Vec<Node>,
    /// 连线，按源码中出现的先后排列。
    pub edges: Vec<Edge>,
    /// `subgraph` 的外框。
    pub groups: Vec<Group>,
}

impl Flow {
    /// 端点 `end` 是否位于子图 `g` 内部。成员完全相同时，先声明的子图在外层。
    pub fn group_contains(&self, g: usize, end: Endpoint) -> bool {
        let outer = &self.groups[g].members;
        let has = |n| outer.binary_search(&n).is_ok();
        match end {
            Endpoint::Node(n) => has(n),
            Endpoint::Group(i) => {
                let inner = &self.groups[i].members;
                (outer.len() > inner.len() || (outer.len() == inner.len() && g < i))
                    && inner.iter().copied().all(has)
            }
        }
    }
}

/// 饼图的结构。
#[derive(Debug, Clone, PartialEq)]
pub struct Pie {
    /// 图的标题，源码没有给出时为 `None`。
    pub title: Option<String>,
    /// 各扇区的名字和数值，单位为源码中数值本身的单位。
    pub slices: Vec<(String, f64)>,
    /// 是否在图例中同时显示数值（`showData`）。
    pub show_data: bool,
}

/// 把整个 mermaid 文件包成 `mermaid` 代码块，按代码块的方式排版成图。
///
/// 围栏比源码中最长的一串反引号多一个，源码中的反引号不会提前结束代码块。
pub fn to_markdown(source: &str) -> String {
    let longest = source.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!(
        "{fence}mermaid\n{}\n{fence}\n",
        source.trim_end_matches(['\r', '\n'])
    )
}

/// 解析一段 mermaid 源码，源码中第一个非空、非注释的行决定图的种类。
///
/// 无法识别的图或超过规模上限的图返回 `None`。
pub fn parse(source: &str) -> Option<Diagram> {
    // 保留行首空白：思维导图按缩进确定层级，其余种类的图使用去掉首尾空白的行。
    let raw: Vec<&str> = source
        .lines()
        .map(strip_comment)
        .filter(|l| !l.trim().is_empty())
        .collect();
    // 开头的 `---` 之间是 front matter，可设置图的标题，内容不参与后续解析。
    let mut at = 0;
    let mut title = None;
    if raw.first()?.trim() == "---" {
        at = 1;
        while let Some(line) = raw.get(at).map(|l| l.trim()) {
            at += 1;
            if line == "---" {
                break;
            }
            if let Some(t) = line.strip_prefix("title:") {
                title = Some(unquote(t.trim()).to_owned());
            }
        }
    }
    let first = raw.get(at)?.trim();
    let raw = &raw[at + 1..];
    let rest: Vec<&str> = raw.iter().map(|l| l.trim()).collect();
    let (kind, args) = first.split_once(char::is_whitespace).unwrap_or((first, ""));
    Some(match kind {
        "gitGraph" | "gitGraph:" => Diagram::Git(git::parse(args, &rest)?),
        "graph" | "flowchart" | "flowchart-elk" => {
            let trimmed = args.trim();
            let (head, inline) = trimmed.split_once(';').unwrap_or((trimmed, ""));
            let mut body = Vec::with_capacity(rest.len() + usize::from(!inline.is_empty()));
            if !inline.trim().is_empty() {
                body.push(inline.trim());
            }
            body.extend_from_slice(&rest);
            Diagram::Flow(flowchart(direction(head.trim()), &body)?)
        }
        "stateDiagram" | "stateDiagram-v2" => Diagram::Flow(state(&rest)?),
        "sequenceDiagram" => {
            let mut seq = sequence::parse(&rest);
            seq.title = seq.title.or(title);
            Diagram::Sequence(seq)
        }
        "pie" => {
            let mut pie = pie(args, &rest);
            pie.title = pie.title.or(title);
            Diagram::Pie(pie)
        }
        "classDiagram" | "classDiagram-v2" => Diagram::Class(class::parse(&rest)?),
        "erDiagram" => Diagram::Er(er::parse(&rest)?),
        "mindmap" => Diagram::Mindmap(mindmap::parse(raw)?),
        "gantt" => {
            let mut gantt = gantt::parse(&rest)?;
            gantt.title = gantt.title.or(title);
            Diagram::Gantt(gantt)
        }
        "architecture-beta" | "architecture" => {
            Diagram::Architecture(architecture::parse(args, &rest)?)
        }
        "journey" | "timeline" | "quadrantChart" | "requirementDiagram" | "C4Context"
        | "sankey-beta" | "xychart-beta" | "block-beta" | "packet-beta" | "kanban"
        | "radar-beta" => Diagram::Unsupported(kind.to_owned()),
        _ => return None,
    })
}

/// 返回去掉开头 `%%` 注释后的行内容。
fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with("%%") {
        ""
    } else {
        line
    }
}

/// 返回去掉首尾一对双引号后的字符串。
fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

/// 从 `start` 开始找未转义的引号或 `$$`。`\$$$` 中的后两个美元符号仍可结束公式。
fn marker(text: &str, start: usize, mark: &str) -> Option<usize> {
    text[start..]
        .match_indices(&mark[..1])
        .map(|(i, _)| start + i)
        .find(|&i| text[i..].starts_with(mark) && !super::syntax::escaped(&text[..i]))
}

/// 双引号或 `$$` 在 `at` 处成对出现时，返回结束标记之后的字节偏移。
fn span_end(text: &str, at: usize) -> Option<usize> {
    let mark = match text.as_bytes()[at] {
        b'"' => "\"",
        b'$' if text[at..].starts_with("$$") => "$$",
        _ => return None,
    };
    if super::syntax::escaped(&text[..at]) {
        return None;
    }
    marker(text, at + mark.len(), mark).map(|i| i + mark.len())
}

/// 未加引号的公式不能跨过标签边界。`\sqrt[3]{x}` 中成对的括号属于公式，
/// `A[$$x] --> B[$$y$$]` 中的第一个 `]` 则结束 A 的标签。
fn graph_span_end(text: &str, at: usize) -> Option<usize> {
    let end = span_end(text, at)?;
    if text.as_bytes()[at] == b'"' {
        return Some(end);
    }
    let tex = &text[at + 2..end - 2];
    let mut depth = 0_usize;
    for (i, ch) in tex.match_indices(['(', ')', '[', ']', '{', '}', '|', '>']) {
        if super::syntax::escaped(&tex[..i]) {
            continue;
        }
        match ch {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.checked_sub(1)?,
            // 两条连线之间也可能没有节点括号，如 `A -->|$$x| B -->|$$y$$| C`。
            "|" | ">" if depth == 0 && (ch == "|" || tex[..i].ends_with(['-', '='])) => {
                let node = tex[i + 1..].trim_start();
                let n = id_end(node);
                let rest = node[n..].trim_start();
                if n > 0 && (rest.starts_with(';') || edge_body_len(rest).is_some()) {
                    return None;
                }
            }
            _ => {}
        }
    }
    // 边上的单个竖线也可能是公式符号；后面还出现未闭合的节点括号才是跨标签。
    if depth > 0
        && ["|", "--", "==", ".-"]
            .into_iter()
            .any(|mark| tex.contains(mark))
    {
        return None;
    }
    Some(end)
}

/// 依次给出标签中的文字和公式。缺失右侧 `$$` 时保留余下的原文，避免把 `\neq` 转成换行。
fn label_parts(text: &str, mut visit: impl FnMut(&str, bool)) {
    let mut start = 0;
    while let Some(at) = marker(text, start, "$$") {
        if at > start {
            visit(&text[start..at], false);
        }
        let end = marker(text, at + 2, "$$").map_or(text.len(), |i| i + 2);
        visit(&text[at..end], true);
        start = end;
    }
    if start < text.len() {
        visit(&text[start..], false);
    }
}

/// 将标签分成正文和公式，无法排版的公式保留原文和标记。
pub fn label_inline(text: &str) -> super::Inline {
    use super::{Inline, Run, Style};

    let mut end = 0;
    let mut runs = Vec::new();
    label_parts(text, |part, math| {
        // 相邻两段公式各自排版，不合并同样式的段。
        end += part.len();
        runs.push(Run {
            end,
            style: Style {
                flags: if math { Style::MATH_LABEL } else { 0 },
                ..Style::default()
            },
        });
    });
    Inline {
        text: text.to_owned(),
        runs,
        ..Inline::default()
    }
}

/// 去掉引号和 Markdown 字符串的反引号。公式中的 `\neq`、`*` 等保留给 TeX 解析。
fn label(raw: &str) -> String {
    let plain = unquote(raw.trim());
    let marked = plain.strip_prefix('`').and_then(|s| s.strip_suffix('`'));
    let s = marked.unwrap_or(plain);
    let mut out = String::with_capacity(s.len());
    label_parts(s, |part, math| {
        if math {
            out.push_str(part);
        } else {
            out.push_str(&label_text(part, marked.is_some()));
        }
    });
    out.trim().to_owned()
}

/// 将公式以外的换行和实体转成显示文字。
fn label_text(s: &str, marked: bool) -> String {
    let mut out = s
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n")
        .replace("\\n", "\n");
    for (entity, c) in [
        ("#quot;", "\""),
        ("#amp;", "&"),
        ("#lt;", "<"),
        ("#gt;", ">"),
    ] {
        out = out.replace(entity, c);
    }
    // 去掉了首尾反引号的 Markdown 字符串里，粗体和斜体记号不参与显示。
    if marked {
        out.retain(|c| c != '*');
    }
    out
}

fn direction(s: &str) -> Dir {
    match s.split_whitespace().next().unwrap_or("") {
        "LR" => Dir::Right,
        "RL" => Dir::Left,
        "BT" => Dir::Up,
        _ => Dir::Down,
    }
}

/// 一张图允许的最大连线数（条），超过时不绘制，按代码块显示原文。
///
/// 依据 mermaid 的 `maxEdges` 默认值。`A & B --> C & D` 会生成两组节点数之积条连线，
/// 数百个节点即可产生数万条，而排版在界面线程上进行。
const MAX_EDGES: usize = 500;
const MAX_NODES: usize = 500;
const MAX_GROUPS: usize = 64;
const MAX_NESTING: usize = 32;
const MAX_GROUP_MEMBERS: usize = 4096;

/// 解析流程图的正文，画不出时返回 `None`（见 [`FlowBuilder::finish`]）。
fn flowchart(dir: Dir, lines: &[&str]) -> Option<Flow> {
    let mut b = FlowBuilder::new(dir);
    // 边可以写在子图声明之前。先收集所有子图名，使解析边时即可区分节点与子图。
    let declarations = lines
        .iter()
        .filter(|l| l.contains("subgraph"))
        .flat_map(|line| split_statements(line))
        .filter_map(|s| subgraph(s.trim()));
    for (g, (id, _)) in declarations.enumerate() {
        if g >= MAX_GROUPS {
            return None;
        }
        if !id.is_empty() && id_end(id) == id.len() {
            // 同名子图可以并列显示，但不能凭名字决定连到哪一个。
            b.subgraphs
                .entry(id.to_owned())
                .and_modify(|g| *g = None)
                .or_insert(Some(g));
        }
    }
    for line in lines {
        for statement in split_statements(line) {
            if b.invalid {
                return None;
            }
            b.statement(statement.trim());
        }
    }
    b.finish()
}

/// 按顶层 `;` 拆分流程图单行中的多条语句：忽略引号、节点括号、边标签 `|...|` 以及 Mermaid
/// 实体（如 `#lt;`）内部的分号。
fn split_statements(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_pipe = false;
    let mut round = 0_usize;
    let mut square = 0_usize;
    let mut curly = 0_usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(end) = graph_span_end(line, i) {
            i = end;
            continue;
        }
        match b {
            b'|' if round == 0 && square == 0 && curly == 0 => in_pipe = !in_pipe,
            b'(' if !in_pipe => round += 1,
            b')' if !in_pipe => round = round.saturating_sub(1),
            b'[' if !in_pipe => square += 1,
            b']' if !in_pipe => square = square.saturating_sub(1),
            b'{' if !in_pipe => curly += 1,
            b'}' if !in_pipe => curly = curly.saturating_sub(1),
            b';' if !in_pipe
                && round == 0
                && square == 0
                && curly == 0
                && !closes_entity(&line[start..i]) =>
            {
                parts.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&line[start..]);
    parts
}

/// `before` 末尾是否紧接 Mermaid 实体前缀（`#lt`、`#amp`、`#123` 等），使随后的 `;` 属于实体。
fn closes_entity(before: &str) -> bool {
    let Some(hash) = before.rfind('#') else {
        return false;
    };
    let tail = &before[hash + 1..];
    !tail.is_empty() && tail.len() <= 10 && tail.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `subgraph id [标题]`、`subgraph id["标题"]`、`subgraph 标题`。
fn subgraph(s: &str) -> Option<(&str, &str)> {
    if s.split_whitespace().next()? != "subgraph" {
        return None;
    }
    let rest = s["subgraph".len()..].trim();
    Some(match rest.find('[') {
        Some(i) if rest.ends_with(']') => (rest[..i].trim(), &rest[i + 1..rest.len() - 1]),
        _ => (rest, rest),
    })
}

struct FlowBuilder {
    flow: Flow,
    /// 尚未遇到 `end` 的 `subgraph`，内容为 [`Flow::groups`] 的序号，用于确定嵌套层级。
    open: Vec<usize>,
    /// 节点名到 [`Flow::nodes`] 中序号的对应关系。
    ids: HashMap<String, usize>,
    /// `subgraph` 名到 [`Flow::groups`] 中序号的对应关系。
    subgraphs: HashMap<String, Option<usize>>,
    /// `classDef` 定义的样式表。
    class_defs: HashMap<String, NodeStyle>,
    /// 节点应用的类名（按声明顺序应用）。
    node_classes: Vec<(String, String)>,
    /// `style` 直接指定的节点样式（按声明顺序覆盖类样式）。
    direct_styles: Vec<(String, NodeStyle)>,
    /// `linkStyle` 定义的连线样式；`None` 表示 `default`。
    link_styles: Vec<(Option<Vec<usize>>, EdgeStyle)>,
    members: usize,
    invalid: bool,
}

impl FlowBuilder {
    fn new(dir: Dir) -> Self {
        Self {
            flow: Flow {
                dir,
                nodes: Vec::new(),
                edges: Vec::new(),
                groups: Vec::new(),
            },
            open: Vec::new(),
            ids: HashMap::new(),
            subgraphs: HashMap::new(),
            class_defs: HashMap::new(),
            node_classes: Vec::new(),
            direct_styles: Vec::new(),
            link_styles: Vec::new(),
            members: 0,
            invalid: false,
        }
    }

    /// 整理子图成员并按优先级应用样式。空子图没有可供连线的外框。
    fn finish(mut self) -> Option<Flow> {
        if self.invalid || self.flow.edges.len() > MAX_EDGES {
            return None;
        }
        // 先应用类样式，再用直接 `style` 覆盖。
        for (id, class) in self.node_classes {
            if let (Some(&idx), Some(&style)) = (self.ids.get(&id), self.class_defs.get(&class)) {
                self.flow.nodes[idx].style.merge(style);
            }
        }
        for (id, style) in self.direct_styles {
            if let Some(&idx) = self.ids.get(&id) {
                self.flow.nodes[idx].style.merge(style);
            }
        }
        // 先应用 `linkStyle default`，再按声明顺序应用指定索引的样式。
        for (targets, style) in &self.link_styles {
            if targets.is_none() {
                for edge in &mut self.flow.edges {
                    edge.style.merge(*style);
                }
            }
        }
        for (targets, style) in self.link_styles {
            if let Some(indices) = targets {
                for idx in indices {
                    if let Some(edge) = self.flow.edges.get_mut(idx) {
                        edge.style.merge(style);
                    }
                }
            }
        }
        // 删除空框后更新子图序号。成员在读取节点时已计入它的所有外层子图。
        let mut kept = 0;
        let mut remap = Vec::with_capacity(self.flow.groups.len());
        self.flow.groups.retain_mut(|g| {
            let keep = !g.members.is_empty();
            remap.push(keep.then_some(kept));
            kept += usize::from(keep);
            g.members.sort_unstable();
            g.members.dedup();
            keep
        });
        let mut linked = false;
        for edge in &mut self.flow.edges {
            for end in [&mut edge.from, &mut edge.to] {
                if let Endpoint::Group(i) = end {
                    *i = remap[*i]?;
                    linked = true;
                }
            }
        }
        if !linked {
            return Some(self.flow);
        }
        // 框与自身成员间没有层间空隙，按外部连线排版会穿过框内节点。
        let internal = |a, b| matches!(a, Endpoint::Group(g) if self.flow.group_contains(g, b));
        if self
            .flow
            .edges
            .iter()
            .any(|e| internal(e.from, e.to) || internal(e.to, e.from))
        {
            return None;
        }
        // 连线需要确定的外框。由大到小分配节点，同一子图的成员应当有相同的外层。
        // 若两个框只共享部分成员，拆出局部方向的子图时可能让另一个框失去全部成员。
        let mut groups: Vec<_> = self.flow.groups.iter().collect();
        groups.sort_unstable_by_key(|g| std::cmp::Reverse(g.members.len()));
        let mut owner = vec![None; self.flow.nodes.len()];
        for (i, group) in groups.into_iter().enumerate() {
            let parent = owner[group.members[0]];
            for &m in &group.members {
                if owner[m].replace(i) != parent {
                    return None;
                }
            }
        }
        Some(self.flow)
    }

    /// 名字是 `id` 的节点，没有时新建一个（形状、文字先按名字）。
    fn node(&mut self, id: &str) -> usize {
        let i = match self.ids.get(id) {
            Some(&i) => i,
            None => {
                if self.flow.nodes.len() >= MAX_NODES {
                    self.invalid = true;
                    return 0;
                }
                self.flow.nodes.push(Node {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    shape: Shape::Rect,
                    style: NodeStyle::default(),
                });
                let i = self.flow.nodes.len() - 1;
                self.ids.insert(id.to_owned(), i);
                i
            }
        };
        if self.members.saturating_add(self.open.len()) > MAX_GROUP_MEMBERS {
            self.invalid = true;
            return i;
        }
        for &g in &self.open {
            self.flow.groups[g].members.push(i);
        }
        self.members += self.open.len();
        i
    }

    fn statement(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Some((_, title)) = subgraph(s) {
            if self.open.len() >= MAX_NESTING {
                self.invalid = true;
                return;
            }
            self.flow.groups.push(Group {
                title: label(title),
                members: Vec::new(),
                dir: None,
            });
            self.open.push(self.flow.groups.len() - 1);
            return;
        }
        match s.split_whitespace().next().unwrap_or("") {
            "end" => {
                self.open.pop();
                return;
            }
            "direction" => {
                if let Some(&g) = self.open.last() {
                    let rest = s["direction".len()..].trim();
                    if !rest.is_empty() {
                        self.flow.groups[g].dir = Some(direction(rest));
                    }
                }
                return;
            }
            "classDef" => {
                let rest = s["classDef".len()..].trim();
                if let Some((names, spec)) = split_first_token(rest) {
                    let style = parse_node_style(spec);
                    for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                        self.class_defs
                            .entry(name.to_owned())
                            .or_default()
                            .merge(style);
                    }
                }
                return;
            }
            "class" => {
                let rest = s["class".len()..].trim();
                if let Some((nodes, classes)) = split_first_token(rest) {
                    for node_id in nodes.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                        for cls in classes.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                            self.node_classes.push((node_id.to_owned(), cls.to_owned()));
                        }
                    }
                }
                return;
            }
            "style" => {
                let rest = s["style".len()..].trim();
                if let Some((node_id, spec)) = split_first_token(rest) {
                    self.direct_styles
                        .push((node_id.to_owned(), parse_node_style(spec)));
                }
                return;
            }
            "linkStyle" => {
                let rest = s["linkStyle".len()..].trim();
                if let Some((target, mut spec)) = split_first_token(rest) {
                    if let Some(after) = spec.strip_prefix("interpolate")
                        && after.starts_with(char::is_whitespace)
                    {
                        spec = split_first_token(after.trim_start()).map_or("", |(_, tail)| tail);
                    }
                    let style = parse_edge_style(spec);
                    let targets = if target.eq_ignore_ascii_case("default") {
                        None
                    } else {
                        Some(
                            target
                                .split(',')
                                .filter_map(|i| i.trim().parse::<usize>().ok())
                                .collect(),
                        )
                    };
                    self.link_styles.push((targets, style));
                }
                return;
            }
            "click" | "accTitle" | "accDescr" => {
                return;
            }
            _ => {}
        }
        // 一串：节点组 (连线 节点组)*。
        let mut rest = s;
        let Some((mut prev, after)) = self.nodes(rest) else {
            return;
        };
        rest = after;
        while let Some((spec, after)) = edge(rest) {
            let Some((next, after)) = self.nodes(after) else {
                break;
            };
            for &from in &prev {
                for &to in &next {
                    // 已经超过上限，整张图不画（见 [`FlowBuilder::finish`]），不必再生成。
                    if self.flow.edges.len() > MAX_EDGES {
                        self.invalid = true;
                        return;
                    }
                    self.flow.edges.push(Edge {
                        from,
                        to,
                        ..spec.clone()
                    });
                }
            }
            prev = next;
            rest = after;
        }
    }

    /// `A & B[文字] & C` 这样的一组节点，返回序号和后面剩下的。
    fn nodes<'s>(&mut self, s: &'s str) -> Option<(Vec<Endpoint>, &'s str)> {
        let mut out = Vec::new();
        let mut rest = s.trim_start();
        loop {
            let (i, after) = self.one_node(rest)?;
            out.push(i);
            rest = after.trim_start();
            match rest.strip_prefix('&') {
                Some(after) => rest = after.trim_start(),
                None => return Some((out, rest)),
            }
        }
    }

    /// 一个节点：名字，后面可以跟形状括号和文字、`:::类名`。
    fn one_node<'s>(&mut self, s: &'s str) -> Option<(Endpoint, &'s str)> {
        let end = id_end(s);
        if end == 0 {
            return None;
        }
        let id = &s[..end];
        let mut rest = &s[end..];
        let endpoint = if let Some(&g) = self.subgraphs.get(id) {
            // 连线目标必须唯一，显式声明的节点也不能和子图同名。
            let Some(g) = g.filter(|_| shape(rest).is_none()) else {
                self.invalid = true;
                return None;
            };
            Endpoint::Group(g)
        } else {
            let i = self.node(id);
            if let Some((shape, text, after)) = shape(rest) {
                let node = &mut self.flow.nodes[i];
                node.shape = shape;
                node.label = label(text);
                rest = after;
            }
            Endpoint::Node(i)
        };
        if let Some(after) = rest.strip_prefix(":::") {
            let class_end = id_end(after);
            let class_name = &after[..class_end];
            if matches!(endpoint, Endpoint::Node(_)) && !class_name.is_empty() {
                self.node_classes
                    .push((id.to_owned(), class_name.to_owned()));
            }
            rest = &after[class_end..];
        }
        Some((endpoint, rest))
    }
}

/// 按首个空白分隔 `s` 为 `(首词, 剩余文本)`。
fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let at = s.find(char::is_whitespace)?;
    Some((&s[..at], s[at..].trim_start()))
}

/// 在括号深度为 0 的 `,` 或 `;` 处切分 CSS 属性列表（保留 `rgb(...)` 等函数内的逗号）。
fn split_css_props(spec: &str) -> impl Iterator<Item = &str> {
    let mut rest = spec;
    std::iter::from_fn(move || {
        loop {
            if rest.is_empty() {
                return None;
            }
            let mut depth = 0_usize;
            let mut split = None;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    ',' | ';' if depth == 0 => {
                        split = Some((i, ch.len_utf8()));
                        break;
                    }
                    _ => {}
                }
            }
            let item = match split {
                Some((i, len)) => {
                    let head = rest[..i].trim();
                    rest = &rest[i + len..];
                    head
                }
                None => {
                    let head = rest.trim();
                    rest = "";
                    head
                }
            };
            if !item.is_empty() {
                return Some(item);
            }
        }
    })
}

fn parse_css_color(value: &str) -> Option<[u8; 4]> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some([0, 0, 0, 0]);
    }
    crate::svg::syntax::color(trimmed)
}

fn parse_stroke_width(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    let num = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed)
        .trim();
    let width: f32 = num.parse().ok()?;
    (width.is_finite() && (0.0..=20.0).contains(&width)).then_some(width)
}

fn parse_node_style(spec: &str) -> NodeStyle {
    let mut style = NodeStyle::default();
    for prop in split_css_props(spec) {
        let Some((key, val)) = prop.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("fill") {
            if let Some(color) = parse_css_color(val) {
                style.fill = Some(color);
            }
        } else if key.eq_ignore_ascii_case("stroke") {
            if let Some(color) = parse_css_color(val) {
                style.stroke = Some(color);
            }
        } else if key.eq_ignore_ascii_case("stroke-width") {
            if let Some(width) = parse_stroke_width(val) {
                style.stroke_width = Some(width);
            }
        } else if key.eq_ignore_ascii_case("color")
            && let Some(color) = parse_css_color(val)
        {
            style.color = Some(color);
        }
    }
    style
}

fn parse_edge_style(spec: &str) -> EdgeStyle {
    let s = parse_node_style(spec);
    EdgeStyle {
        stroke: s.stroke,
        stroke_width: s.stroke_width,
    }
}

/// 节点名字到哪里为止：字母、数字、`_`、非 ASCII 的字；`-` 后面接字母数字时也算（`my-node`），
/// 接 `-`、`.`、`>` 是连线。
fn id_end(s: &str) -> usize {
    let mut end = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|&(_, n)| n);
        let ok = c.is_alphanumeric()
            || c == '_'
            || (c == '-' && i > 0 && next.is_some_and(|n| n.is_alphanumeric() || n == '_'))
            || (c == '.' && i > 0 && next.is_some_and(char::is_alphanumeric));
        if !ok {
            break;
        }
        end = i + c.len_utf8();
    }
    end
}

/// 节点和边标签的结束标记。跳过引号和公式中的同名标记。
fn label_end(text: &str, close: &str) -> Option<usize> {
    let mut i = text.len() - text.trim_start().len();
    if text[i..].starts_with('"') {
        i = span_end(text, i)?;
    }
    while i < text.len() {
        if text.as_bytes()[i] == b'$'
            && let Some(end) = graph_span_end(text, i)
        {
            i = end;
        } else if text.as_bytes()[i..].starts_with(close.as_bytes()) {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// 节点名字后面的形状括号：形状、里面的文字、后面剩下的。
fn shape(s: &str) -> Option<(Shape, &str, &str)> {
    // 长的开头先认。
    const SHAPES: &[(&str, &str, Shape)] = &[
        ("(((", ")))", Shape::DoubleCircle),
        ("((", "))", Shape::Circle),
        ("([", "])", Shape::Stadium),
        ("[[", "]]", Shape::Subroutine),
        ("[(", ")]", Shape::Cylinder),
        ("{{", "}}", Shape::Hexagon),
        ("[/", "/]", Shape::Lean),
        ("[/", "\\]", Shape::Trapezoid),
        ("[\\", "\\]", Shape::LeanLeft),
        ("[\\", "/]", Shape::TrapezoidDown),
        ("{", "}", Shape::Diamond),
        ("(", ")", Shape::Round),
        ("[", "]", Shape::Rect),
        (">", "]", Shape::Asym),
    ];
    for &(open, close, shape) in SHAPES {
        let Some(after) = s.strip_prefix(open) else {
            continue;
        };
        let Some(i) = label_end(after, close) else {
            continue;
        };
        // `[/文字/]` 和 `[/文字\]` 开头一样：找到的收尾里面不能再有另一种收尾。
        if open == "[/" || open == "[\\" {
            let other = if close.starts_with('/') { "\\]" } else { "/]" };
            if label_end(&after[..i], other).is_some() {
                continue;
            }
        }
        return Some((shape, &after[..i], &after[i + close.len()..]));
    }
    None
}

/// 连线开头的线身长度，不含两端的箭头。
fn edge_body_len(s: &str) -> Option<usize> {
    let len = s
        .find(|c: char| !matches!(c, '-' | '=' | '.' | '~'))
        .unwrap_or(s.len());
    (len >= 2).then_some(len)
}

/// 一条连线（及上面的文字）：样子和后面剩下的。
fn edge(s: &str) -> Option<(Edge, &str)> {
    let s = s.trim_start();
    let mut rest = s;
    let mut tail = Head::None;
    for (mark, head) in [('<', Head::Arrow), ('o', Head::Circle), ('x', Head::Cross)] {
        if let Some(after) = rest.strip_prefix(mark)
            && after.starts_with(['-', '=', '.'])
        {
            tail = head;
            rest = after;
            break;
        }
    }
    let body_len = edge_body_len(rest)?;
    let mut body = rest[..body_len].to_owned();
    rest = &rest[body_len..];
    let mut head = arrow_head(&mut rest);
    let mut text = String::new();
    // `-- 文字 -->`、`== 文字 ==>`、`-. 文字 .->`（文字两侧空白可省）：开头没有箭头，
    // 后面跟文字与收尾线身。
    let inline_open = matches!(body.as_str(), "--" | "==")
        || body
            .strip_prefix("-.")
            .is_some_and(|s| s.bytes().all(|b| b == b'.'));
    if head == Head::None
        && inline_open
        && let Some((at, close_len)) = closing(rest, &body)
    {
        text = label(&rest[..at]);
        body.push_str(&rest[at..at + close_len]);
        rest = &rest[at + close_len..];
        head = arrow_head(&mut rest);
    }
    // `-->|文字|`。
    let trimmed = rest.trim_start();
    if let Some(after) = trimmed.strip_prefix('|')
        && let Some(end) = label_end(after, "|")
    {
        text = label(&after[..end]);
        rest = &after[end + 1..];
    }
    let line = if body.contains('~') {
        Line::Hidden
    } else if body.contains('.') {
        Line::Dotted
    } else if body.contains('=') {
        Line::Thick
    } else {
        Line::Solid
    };
    let dashes = body.chars().filter(|&c| c == '-' || c == '=').count();
    Some((
        Edge {
            from: Endpoint::Node(0),
            to: Endpoint::Node(0),
            label: text,
            line,
            head,
            tail,
            span: dashes.saturating_sub(2).clamp(1, 16),
            style: EdgeStyle::default(),
        },
        rest,
    ))
}

/// 连线末尾的线头：`>`、`o`、`x`（后面是空白或节点时才算）。
fn arrow_head(rest: &mut &str) -> Head {
    if let Some(after) = rest.strip_prefix('>') {
        *rest = after;
        return Head::Arrow;
    }
    for (mark, head) in [('o', Head::Circle), ('x', Head::Cross)] {
        if let Some(after) = rest.strip_prefix(mark)
            && after.starts_with(char::is_whitespace)
        {
            *rest = after;
            return head;
        }
    }
    Head::None
}

/// 查找内联文字连线（`-- 文字 -->`、`== 文字 ==>`、`-. 文字 .->`）的收尾线身，返回
/// （文字结束字节偏移，收尾线身的字节长度）。
///
/// 收尾线身须与开头 `open` 同类（`--` 配 `--`，`==` 配 `==`，`-.` 配 `.` 后接 `-`，点前可以再有
/// 一个 `-`），使文字中的单个 `-`、`=` 或小数点不会被误判为收尾；成对双引号内的字符整段跳过。
fn closing(s: &str, open: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if let Some(end) = graph_span_end(s, i) {
            i = end;
            continue;
        }
        let len = match open {
            "--" if bytes[i] == b'-' && bytes[i + 1] == b'-' => {
                s[i..].find(|c: char| c != '-').unwrap_or(s.len() - i)
            }
            "==" if bytes[i] == b'=' && bytes[i + 1] == b'=' => {
                s[i..].find(|c: char| c != '=').unwrap_or(s.len() - i)
            }
            _ if open.starts_with("-.") && bytes[i] == b'.' => {
                let dots = s[i..].find(|c: char| c != '.').unwrap_or(s.len() - i);
                if bytes.get(i + dots) == Some(&b'-') {
                    let dashes = s[i + dots..]
                        .find(|c: char| c != '-')
                        .unwrap_or(s.len() - i - dots);
                    let leading = usize::from(i > 0 && bytes[i - 1] == b'-');
                    i -= leading;
                    leading + dots + dashes
                } else {
                    0
                }
            }
            _ => 0,
        };
        if len > 0 {
            return (!s[..i].trim().is_empty()).then_some((i, len));
        }
        i += 1;
    }
    None
}

/// 解析状态图的正文，排成流程图：状态是圆角框，`[*]` 是开始、结束的圆点，`state X { … }`
/// 是外面的框；连线超过 [`MAX_EDGES`] 条时返回 `None`。
fn state(lines: &[&str]) -> Option<Flow> {
    let mut b = FlowBuilder::new(Dir::Down);
    // `[*]` 在每层框里各是一对开始、结束。
    let mut scope = String::new();
    let state_node = |b: &mut FlowBuilder, name: &str, scope: &str, start: bool| -> usize {
        if name == "[*]" {
            let id = format!("[*]{}{scope}", if start { "start" } else { "end" });
            let i = b.node(&id);
            let node = &mut b.flow.nodes[i];
            node.shape = if start { Shape::Start } else { Shape::End };
            node.label = String::new();
            i
        } else {
            let i = b.node(name);
            let node = &mut b.flow.nodes[i];
            if node.shape == Shape::Rect {
                node.shape = Shape::Round;
            }
            i
        }
    };
    let mut scopes: Vec<String> = Vec::new();
    for line in lines {
        if b.invalid || b.flow.edges.len() > MAX_EDGES {
            return None;
        }
        let line = line.trim();
        if let Some(dir) = line.strip_prefix("direction ") {
            if scopes.is_empty() {
                b.flow.dir = direction(dir);
            }
            continue;
        }
        if line == "}" {
            b.open.pop();
            scope = scopes.pop().unwrap_or_default();
            continue;
        }
        if line == "--"
            || line.starts_with("note ")
            || line.starts_with("classDef ")
            || line.starts_with("class ")
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix("state ") {
            let rest = rest.trim();
            // `state "说明" as S`、`state S <<choice>>`、`state S {`。
            if let Some(name) = rest.strip_suffix('{') {
                if b.flow.groups.len() >= MAX_GROUPS || b.open.len() >= MAX_NESTING {
                    return None;
                }
                let name = name.trim();
                let (title, id) = match name.split_once(" as ") {
                    Some((t, id)) => (label(t), id.trim().to_owned()),
                    None => (label(name), name.to_owned()),
                };
                let i = state_node(&mut b, &id, &scope, false);
                b.flow.groups.push(Group {
                    title,
                    members: vec![i],
                    dir: None,
                });
                b.open.push(b.flow.groups.len() - 1);
                scopes.push(std::mem::replace(&mut scope, format!("@{id}")));
                continue;
            }
            if let Some((t, id)) = rest.split_once(" as ") {
                let i = state_node(&mut b, id.trim(), &scope, false);
                b.flow.nodes[i].label = label(t);
                continue;
            }
            let (id, kind) = rest.split_once("<<").unwrap_or((rest, ""));
            let i = state_node(&mut b, id.trim(), &scope, false);
            let node = &mut b.flow.nodes[i];
            if kind.starts_with("choice") {
                node.shape = Shape::Diamond;
                node.label = String::new();
            } else if kind.starts_with("fork") || kind.starts_with("join") {
                node.shape = Shape::Bar;
                node.label = String::new();
            }
            continue;
        }
        // `A --> B : 文字`。
        if let Some((from, rest)) = line.split_once("-->") {
            let (to, text) = rest.split_once(':').unwrap_or((rest, ""));
            let from = state_node(&mut b, from.trim(), &scope, true);
            let to = state_node(&mut b, to.trim(), &scope, false);
            b.flow.edges.push(Edge {
                from: Endpoint::Node(from),
                to: Endpoint::Node(to),
                label: label(text),
                line: Line::Solid,
                head: Head::Arrow,
                tail: Head::None,
                span: 1,
                style: EdgeStyle::default(),
            });
            continue;
        }
        // `S : 说明`：说明另起一行接在名字后面。
        if let Some((id, text)) = line.split_once(':') {
            let i = state_node(&mut b, id.trim(), &scope, false);
            let node = &mut b.flow.nodes[i];
            let text = label(text);
            if node.label == node.id {
                node.label = text;
            } else {
                node.label = format!("{}\n{text}", node.label);
            }
            continue;
        }
        if id_end(line) == line.len() {
            state_node(&mut b, line, &scope, false);
        }
    }
    b.finish()
}

/// 解析饼图：`pie showData`、`title …`、`"名字" : 数`。
fn pie(args: &str, lines: &[&str]) -> Pie {
    let mut pie = Pie {
        title: None,
        slices: Vec::new(),
        show_data: args.contains("showData"),
    };
    if let Some(t) = args
        .trim()
        .strip_prefix("showData")
        .unwrap_or(args)
        .trim()
        .strip_prefix("title")
    {
        pie.title = Some(label(t));
    }
    for line in lines {
        if let Some(t) = line.strip_prefix("title") {
            pie.title = Some(label(t));
            continue;
        }
        if *line == "showData" {
            pie.show_data = true;
            continue;
        }
        if let Some((name, value)) = line.rsplit_once(':')
            && let Ok(value) = value.trim().parse::<f64>()
            && value >= 0.0
        {
            pie.slices.push((label(name), value));
        }
    }
    pie
}

#[cfg(test)]
mod tests;
