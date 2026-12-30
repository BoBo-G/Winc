//! 架构图按端口走直角连线。以节点外缘和端口所在的水平线、竖直线建网格，
//! 在空隙中找路。网格随节点数变化，放大图表不增加格数。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use cpui_render::Rect;
use winc_preview::markdown::mermaid::Dir;
use winc_preview::markdown::mermaid::architecture::{Architecture, Kind, Port};

use super::{Point, grid::delta};

/// 连线在节点边界上的位置和离开边界后的第一个可转弯点。
#[derive(Clone, Copy)]
struct End {
    tip: Point,
    turn: Point,
    horizontal: bool,
    /// 从同侧分出的外侧线先转弯，给靠近中心的线留出直行空间。
    spread: f32,
}

/// 同一侧的连线按对面节点的位置排开。指定分组边界时沿服务中心线投影到所属的框上。
fn ports(graph: &Architecture, rects: &[Rect], s: f32) -> Vec<[End; 2]> {
    let frame = |port: Port| {
        if port.group {
            graph.nodes[port.node].parent.unwrap()
        } else {
            port.node
        }
    };
    let mut sides = HashMap::<_, Vec<_>>::new();
    for (i, edge) in graph.edges.iter().enumerate() {
        for (k, port, other) in [(0, edge.from, edge.to), (1, edge.to, edge.from)] {
            if graph.nodes[port.node].kind == Kind::Junction {
                continue;
            }
            let across = |r: Rect| match port.side {
                Dir::Left | Dir::Right => r.y + r.h / 2.0,
                Dir::Up | Dir::Down => r.x + r.w / 2.0,
            };
            let r = rects[port.node];
            let key = (frame(port), delta(port.side), across(r).to_bits());
            // 组边界上的端口也只占用服务的投影范围，避免靠近角落时散到组框外。
            let span = match port.side {
                Dir::Left | Dir::Right => r.h,
                Dir::Up | Dir::Down => r.w,
            };
            sides
                .entry(key)
                .or_default()
                .push((across(rects[other.node]), 2 * i + k, span));
        }
    }
    let mut offsets = vec![(0.0, 0.0); graph.edges.len() * 2];
    for mut side in sides.into_values() {
        if side.len() == 1 {
            continue;
        }
        side.sort_by(|a, b| a.0.total_cmp(&b.0));
        let n = side.len() as f32;
        let span = side.iter().map(|p| p.2).fold(f32::INFINITY, f32::min);
        // 并行的两端按同样的次序排开。边缘留出箭头半宽，文字才不会挤在一起。
        let pitch = (span - s * 0.9) / (n - 1.0);
        for (j, &(_, index, _)) in side.iter().enumerate() {
            let rank = j as f32 - (n - 1.0) / 2.0;
            offsets[index] = (rank * pitch, rank.abs() / n);
        }
    }
    let end = |p: Port, (offset, spread): Point| {
        let node = rects[p.node];
        let frame = rects[frame(p)];
        let (dx, dy) = delta(p.side);
        let tip = match p.side {
            Dir::Left | Dir::Right => (
                if dx < 0 { frame.x } else { frame.right() },
                node.y + node.h / 2.0 + offset,
            ),
            Dir::Up | Dir::Down => (
                node.x + node.w / 2.0 + offset,
                if dy < 0 { frame.y } else { frame.bottom() },
            ),
        };
        let lead = s * 0.85;
        End {
            tip,
            turn: (tip.0 + lead * dx as f32, tip.1 + lead * dy as f32),
            horizontal: dx != 0,
            spread,
        }
    };
    graph
        .edges
        .iter()
        .enumerate()
        .map(|(i, e)| [end(e.from, offsets[2 * i]), end(e.to, offsets[2 * i + 1])])
        .collect()
}

/// 依次连接各边。只有遇到障碍时才构建路网，其余连线不占寻路表。
pub(super) fn paths(
    graph: &Architecture,
    rects: &[Rect],
    obstacles: &[Rect],
    s: f32,
) -> impl Iterator<Item = Vec<Point>> {
    let ends = ports(graph, rects, s);
    let mut tracks = None;
    (0..ends.len()).map(move |i| {
        direct(ends[i], obstacles).unwrap_or_else(|| {
            tracks
                .get_or_insert_with(|| Tracks::new(obstacles, &ends))
                .route(ends[i], s)
        })
    })
}

/// 平行端口走直线或两次转弯，互相垂直的端口只需转一次。
fn direct([a, b]: [End; 2], obstacles: &[Rect]) -> Option<Vec<Point>> {
    let (x, y) = a.turn;
    let (u, v) = b.turn;
    // 同向端口在较远的一端外侧折返，反向端口在两者之间分道。
    let lane = |start: f32, end: f32, from: f32, to: f32| {
        if start > from && end > to {
            start.max(end)
        } else if start < from && end < to {
            start.min(end)
        } else {
            start + (end - start) * (0.5 + b.spread - a.spread)
        }
    };
    let (p, q) = match (a.horizontal, b.horizontal) {
        (true, false) => ((u, y), (u, y)),
        (false, true) => ((x, v), (x, v)),
        (true, true) => {
            let mid = lane(x, u, a.tip.0, b.tip.0);
            ((mid, y), (mid, v))
        }
        (false, false) => {
            let mid = lane(y, v, a.tip.1, b.tip.1);
            ((x, mid), (u, mid))
        }
    };
    let forward = |e: End, (x, y): Point| {
        let (u, v) = e.turn;
        (x - u) * (u - e.tip.0) + (y - v) * (v - e.tip.1) >= 0.0
    };
    if !forward(a, p) || !forward(b, q) {
        return None;
    }
    for [p, q] in [[a.turn, p], [p, q], [q, b.turn]] {
        if p == q {
            continue;
        }
        let (left, right) = (p.0.min(q.0), p.0.max(q.0));
        let (top, bottom) = (p.1.min(q.1), p.1.max(q.1));
        if obstacles
            .iter()
            .any(|r| right > r.x && left < r.right() && bottom > r.y && top < r.bottom())
        {
            return None;
        }
    }
    Some(if p != q {
        vec![a.tip, p, q, b.tip]
    } else if a.horizontal == b.horizontal {
        vec![a.tip, b.tip]
    } else {
        vec![a.tip, p, b.tip]
    })
}

/// 每个格点记下往右、往下的线段是否穿过节点，或已被其他边占用。
const RIGHT: u8 = 1;
const DOWN: u8 = 2;
const USED: u8 = 4;

struct Tracks {
    xs: Vec<f32>,
    ys: Vec<f32>,
    links: Vec<u8>,
    /// 本次寻路从哪个相邻点进入该格。各条边复用同一张表。
    via: Vec<Option<Dir>>,
}

fn index(coords: &[f32], v: f32) -> usize {
    coords.partition_point(|&c| c < v)
}

impl Tracks {
    fn new(obstacles: &[Rect], ends: &[[End; 2]]) -> Self {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for r in obstacles {
            xs.extend([r.x, r.right()]);
            ys.extend([r.y, r.bottom()]);
        }
        for [a, b] in ends {
            xs.extend([a.turn.0, b.turn.0, (a.turn.0 + b.turn.0) / 2.0]);
            ys.extend([a.turn.1, b.turn.1, (a.turn.1 + b.turn.1) / 2.0]);
        }
        for v in [&mut xs, &mut ys] {
            v.sort_unstable_by(f32::total_cmp);
            v.dedup();
        }
        let mut links = vec![0; xs.len() * ys.len()];
        for r in obstacles {
            let (x0, x1) = (index(&xs, r.x), index(&xs, r.right()));
            let (y0, y1) = (index(&ys, r.y), index(&ys, r.bottom()));
            for y in y0..=y1 {
                let row = &mut links[y * xs.len()..];
                for (x, cell) in row.iter_mut().enumerate().take(x1 + 1).skip(x0) {
                    if y > y0 && y < y1 && x < x1 {
                        *cell |= RIGHT;
                    }
                    if x > x0 && x < x1 && y < y1 {
                        *cell |= DOWN;
                    }
                }
            }
        }
        Self {
            xs,
            ys,
            via: vec![None; links.len()],
            links,
        }
    }

    /// 以到终点的曼哈顿距离估计剩余长度。转弯和共用线段要多走一段等效距离，
    /// 让相对的端口优先直连，同侧分出的多条线尽量不重合。
    fn route(&mut self, [a, b]: [End; 2], s: f32) -> Vec<Point> {
        let cols = self.xs.len();
        let at = |(x, y): Point| index(&self.ys, y) * cols + index(&self.xs, x);
        let point = |i: usize| (self.xs[i % cols], self.ys[i / cols]);
        let distance = |(x, y): Point, (u, v): Point| {
            ((x - u).abs() + (y - v).abs()).mul_add(16.0, 0.5) as u32
        };
        let bend = (s * 16.0) as u32;
        // 相同长度时优先空闲轨道。共用代价也计入剩余距离的估计，限制大量分支时的绕行。
        let shared = |len: u32| len / 8;
        let (start, goal) = (at(a.turn), at(b.turn));
        // 按估计的总代价出队。每个格点只展开一次，回溯只需记住进入的方向。
        let steps = [
            (Dir::Left, 1_usize.wrapping_neg(), RIGHT),
            (Dir::Right, 1, RIGHT),
            (Dir::Up, cols.wrapping_neg(), DOWN),
            (Dir::Down, cols, DOWN),
        ];
        let mut touched = Vec::new();
        let mut queue = BinaryHeap::from([Reverse((0, Reverse(0), start, 0_usize))]);
        while let Some(Reverse((_, Reverse(cost), i, incoming))) = queue.pop() {
            if self.via[i].is_some() {
                continue;
            }
            self.via[i] = Some(steps[incoming].0);
            touched.push(i);
            if i == goal {
                break;
            }
            let across = if i == start {
                a.horizontal
            } else {
                steps[incoming].2 == RIGHT
            };
            for (k, &(_, offset, dir)) in steps.iter().enumerate() {
                let j = i.wrapping_add(offset);
                if j >= self.links.len()
                    || self.via[j].is_some()
                    || (dir == RIGHT && i / cols != j / cols)
                {
                    continue;
                }
                let link = self.links[i.min(j)];
                if link & dir != 0 {
                    continue;
                }
                let len = distance(point(i), point(j));
                let turn = across != (dir == RIGHT);
                let next = cost
                    + len
                    + if turn { bend } else { 0 }
                    + if link & (dir * USED) != 0 {
                        shared(len)
                    } else {
                        0
                    };
                // 转向也计入剩余代价。略偏向终点，避免长斜边把等距矩形里的格点逐一展开。
                let remaining = distance(point(j), b.turn);
                let turns = if (dir == RIGHT) != b.horizontal {
                    1
                } else if (dir == RIGHT && j / cols != goal / cols)
                    || (dir == DOWN && j % cols != goal % cols)
                {
                    2
                } else {
                    0
                };
                let estimate = next + remaining + shared(remaining) + turns * bend;
                queue.push(Reverse((estimate, Reverse(next), j, k)));
            }
        }
        let mut path = vec![b.tip];
        let mut i = goal;
        let mut horizontal = b.horizontal;
        while i != start {
            let j = match self.via[i].unwrap() {
                Dir::Left => i + 1,
                Dir::Right => i - 1,
                Dir::Up => i + cols,
                Dir::Down => i - cols,
            };
            let across = i.abs_diff(j) == 1;
            if across != horizontal {
                path.push(point(i));
                horizontal = across;
            }
            self.links[i.min(j)] |= USED * if across { RIGHT } else { DOWN };
            i = j;
        }
        if horizontal != a.horizontal {
            path.push(a.turn);
        }
        for i in touched {
            self.via[i] = None;
        }
        path.push(a.tip);
        path.reverse();
        path
    }
}

#[cfg(test)]
#[test]
fn group_ports_stay_within_their_service_projection() {
    use winc_preview::markdown::mermaid::{Diagram, parse};

    // 大组最上方的服务同时连出多条边。越出投影的端口会落进父组标题，找不到可走的路径。
    let mut source = String::from(
        "architecture-beta\ngroup api(cloud)\nservice gateway in api\njunction outside\n",
    );
    source.push_str(&"gateway{group}:L --> R:outside\n".repeat(17));
    let Some(Diagram::Architecture(graph)) = parse(&source) else {
        panic!("应当能从分组内的服务连到外部连接点");
    };
    let group = Rect::new(100.0, 0.0, 200.0, 250.0);
    let service = Rect::new(125.0, 50.0, 65.0, 25.0);
    let outside = Rect::new(0.0, 64.0, 8.0, 8.0);
    for [start, end] in ports(&graph, &[group, service, outside], 14.0) {
        assert_eq!(start.tip.0, group.x);
        assert!((service.y..=service.bottom()).contains(&start.tip.1));
        assert_eq!(end.tip.0, outside.right());
    }
}
