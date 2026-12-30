//! 架构图（`architecture`、`architecture-beta`）：分组、服务、连接点和指定端口的连线。

use std::collections::HashMap;

use super::{
    Dir, MAX_EDGES, MAX_GROUP_MEMBERS, MAX_GROUPS, MAX_NESTING, MAX_NODES, id_end, label,
    label_end, split_statements,
};

/// 架构图。
#[derive(Debug, Clone, PartialEq)]
pub struct Architecture {
    /// 按声明顺序排列，父组总在子项前面。
    pub nodes: Vec<Node>,
    /// 按源码顺序排列的连线。
    pub edges: Vec<Edge>,
    /// 同行或同列的节点。
    pub align: Vec<Align>,
}

/// 架构图的节点种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 包含其他节点的外框。
    Group,
    /// 服务或资源。
    Service,
    /// 用于分流或汇合的连接点。
    Junction,
}

/// 架构图中的一个节点。
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// 节点种类。
    pub kind: Kind,
    /// 分组或服务的标题；连接点没有标题。
    pub label: String,
    /// 图标名（可带图标包前缀）或双引号括起的文字；未指定时为空。
    pub icon: String,
    /// 直接所属分组在 [`Architecture::nodes`] 中的序号。
    pub parent: Option<usize>,
}

/// 连线的一端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    /// 服务或连接点在 [`Architecture::nodes`] 中的序号。
    pub node: usize,
    /// 连线所在的边。
    pub side: Dir,
    /// `{group}` 让连线止于服务所属分组的边框，位置仍由该服务决定。
    pub group: bool,
    /// 这一端是否有箭头。
    pub arrow: bool,
}

/// 架构图的连线。
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// 源码中左侧的端口。
    pub from: Port,
    /// 源码中右侧的端口。
    pub to: Port,
    /// 两个端口之间的文字，可以为空。
    pub label: String,
}

impl Edge {
    /// 连线从同一节点的同一侧出发和返回。
    pub fn same_side_loop(&self) -> bool {
        self.from.node == self.to.node && self.from.side == self.to.side
    }
}

/// `align row` 或 `align column` 指定的一组节点。
#[derive(Debug, Clone, PartialEq)]
pub struct Align {
    /// 为真时同行，否则同列。
    pub row: bool,
    /// 按给定顺序排列的服务或连接点在 [`Architecture::nodes`] 中的序号。
    pub nodes: Vec<usize>,
}

/// 只引用已声明的节点。父组序号严格递减，沿父组查找时不会形成环。
pub(super) fn parse(args: &str, lines: &[&str]) -> Option<Architecture> {
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges = Vec::new();
    let mut align = Vec::new();
    let mut ids: HashMap<&str, usize> = HashMap::new();
    let mut groups = 0;
    // 每个祖先组和每条对齐指令都会在排版时用到相应的成员。
    let mut members = 0;
    let statements = std::iter::once(args)
        .chain(lines.iter().copied())
        .flat_map(split_statements);
    for line in statements.map(str::trim).filter(|s| !s.is_empty()) {
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let kind = match word {
            "group" => Kind::Group,
            "service" => Kind::Service,
            "junction" => Kind::Junction,
            "align" => {
                let mut words = rest.split_whitespace();
                let row = match words.next()? {
                    "row" => true,
                    "column" => false,
                    _ => return None,
                };
                let mut ordered = Vec::new();
                for id in words {
                    let i = *ids.get(id)?;
                    if nodes[i].kind == Kind::Group || ordered.contains(&i) {
                        return None;
                    }
                    ordered.push(i);
                }
                members += ordered.len();
                if ordered.len() < 2 || members > MAX_GROUP_MEMBERS {
                    return None;
                }
                align.push(Align {
                    row,
                    nodes: ordered,
                });
                continue;
            }
            _ => {
                if edges.len() >= MAX_EDGES {
                    return None;
                }
                edges.push(edge(line, &ids, &nodes)?);
                continue;
            }
        };
        if nodes.len() >= MAX_NODES {
            return None;
        }
        let (id, node) = declaration(kind, rest.trim_start(), &ids)?;
        if ids.insert(id, nodes.len()).is_some() {
            return None;
        }
        if let Some(i) = node.parent
            && nodes[i].kind != Kind::Group
        {
            return None;
        }
        let depth = ancestors(&nodes, node.parent).count();
        members += depth;
        if kind == Kind::Group {
            groups += 1;
            if groups > MAX_GROUPS || depth >= MAX_NESTING {
                return None;
            }
        }
        if members > MAX_GROUP_MEMBERS {
            return None;
        }
        nodes.push(node);
    }
    (!nodes.is_empty()).then_some(Architecture {
        nodes,
        edges,
        align,
    })
}

/// 从直接所属的父组开始，依次返回外层各组的序号。
fn ancestors(nodes: &[Node], parent: Option<usize>) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(parent, move |&i| nodes[i].parent)
}

/// 已读过左括号；跳过引号和公式内的右括号。
fn enclosed<'a>(s: &'a str, close: &str) -> Option<(&'a str, &'a str)> {
    let end = label_end(s, close)?;
    Some((s[..end].trim(), s[end + close.len()..].trim_start()))
}

/// `id(icon)[title] in parent`。图标、标题和父组都可省略。
fn declaration<'a>(
    kind: Kind,
    text: &'a str,
    ids: &HashMap<&str, usize>,
) -> Option<(&'a str, Node)> {
    let (id, rest) = text.split_at(id_end(text));
    if id.is_empty() {
        return None;
    }
    let mut rest = rest.trim_start();
    let mut icon = "";
    let mut title = String::new();
    if kind != Kind::Junction {
        if let Some(after) = rest.strip_prefix('(') {
            (icon, rest) = enclosed(after, ")")?;
            let valid = if icon.starts_with('"') {
                icon.len() > 2 && super::span_end(icon, 0) == Some(icon.len())
            } else {
                let name = |s: &str| !s.is_empty() && id_end(s) == s.len();
                match icon.split_once(':') {
                    Some((pack, symbol)) => name(pack) && name(symbol),
                    None => name(icon),
                }
            };
            if !valid {
                return None;
            }
        }
        if let Some(after) = rest.strip_prefix('[') {
            let (raw, tail) = enclosed(after, "]")?;
            title = label(raw);
            rest = tail;
        } else if kind == Kind::Service || icon.is_empty() {
            title = id.to_owned();
        }
    }
    let parent = if rest.is_empty() {
        None
    } else {
        let group = rest.strip_prefix("in")?.strip_prefix(char::is_whitespace)?;
        Some(*ids.get(group.trim_start())?)
    };
    Some((
        id,
        Node {
            kind,
            label: title,
            icon: icon.to_owned(),
            parent,
        },
    ))
}

/// 从两端读取端口，使中间的标签可以包含冒号，例如 `api:R -[HTTP: 443]-> L:db`。
fn edge(line: &str, ids: &HashMap<&str, usize>, nodes: &[Node]) -> Option<Edge> {
    let port = |text: &str, side, arrow| {
        let text = text.trim();
        let group = text.strip_suffix("{group}");
        let node = *ids.get(group.unwrap_or(text).trim_end())?;
        let target = &nodes[node];
        if target.kind == Kind::Group
            || group.is_some() && (target.kind != Kind::Service || target.parent.is_none())
        {
            return None;
        }
        let side = match side {
            'T' => Dir::Up,
            'B' => Dir::Down,
            'L' => Dir::Left,
            'R' => Dir::Right,
            _ => return None,
        };
        Some(Port {
            node,
            side,
            group: group.is_some(),
            arrow,
        })
    };
    let (left, rest) = line.split_once(':')?;
    let (link, right) = rest.rsplit_once(':')?;
    let mut chars = link.trim().chars();
    let (a, b) = (chars.next()?, chars.next_back()?);
    let link = chars.as_str().trim();
    let from = port(left, a, link.starts_with('<'))?;
    let to = port(right, b, link.ends_with('>'))?;
    // 指定分组边框时，另一端必须位于该组之外。
    for (end, other) in [(from, to), (to, from)] {
        if end.group
            && ancestors(nodes, nodes[other.node].parent).any(|i| Some(i) == nodes[end.node].parent)
        {
            return None;
        }
    }
    let link = link.strip_prefix('<').unwrap_or(link).trim_start();
    let link = link.strip_suffix('>').unwrap_or(link).trim_end();
    let body = link.strip_prefix('-')?.strip_suffix('-')?.trim();
    let label = if body.is_empty() {
        String::new()
    } else {
        let (raw, tail) = enclosed(body.strip_prefix('[')?, "]")?;
        if !tail.is_empty() {
            return None;
        }
        label(raw)
    };
    let edge = Edge { from, to, label };
    // 连接点每侧只有一个接点，回到原接点的线没有可见的方向。
    if edge.same_side_loop() && nodes[from.node].kind == Kind::Junction {
        return None;
    }
    Some(edge)
}
