//! 架构图：先按节点和标题的实际尺寸给容器留位置，再从服务或组边界的指定端口连线。
//! 分组、服务和连线共用流程图的主题色与文字排版，图标来自界面使用的内置图标集。

mod grid;
mod route;

use cpui_icons::IconName as Icon;
use cpui_render::Rect;
use winc_preview::markdown::mermaid::architecture::{Architecture, Edge, Kind};
use winc_preview::markdown::mermaid::{Head, Line, Shape};

use super::super::{Cx, Item, icon_strokes};
use super::{Label, Look, Point, bounds, draw_shape, group_frame, shape_size, square};

/// 服务和组标题里的图标。第三方图标包不在本地，使用通用资源图标，保留节点名。
enum Symbol {
    Icon(Icon),
    Text(Label),
    Empty,
}

/// 组标题和服务使用同一行图标与文字，宽高只计内容。
struct Caption {
    icon: Symbol,
    label: Label,
    w: f32,
    h: f32,
}

impl Cx<'_, '_> {
    /// 排架构图，返回包含路由、箭头和标签的完整边界。
    pub(super) fn architecture(
        &mut self,
        graph: &Architecture,
        s: f32,
        wrap: f32,
        look: Look,
        out: &mut Vec<Item>,
    ) -> Point {
        let icon_size = s * 1.35;
        let mut captions = Vec::with_capacity(graph.nodes.len());
        let mut rects = Vec::with_capacity(graph.nodes.len());
        for node in &graph.nodes {
            let group = node.kind == Kind::Group;
            let ink = if group { look.title } else { look.text };
            let label = self.styled_label(&node.label, s, ink, s * 11.0 * wrap, group);
            let icon = match node.icon.as_str() {
                "" => Symbol::Empty,
                "cloud" => Symbol::Icon(Icon::Cloud),
                "server" => Symbol::Icon(Icon::Server),
                "internet" => Symbol::Icon(Icon::Globe),
                "database" => Symbol::Icon(Icon::Database),
                "disk" => Symbol::Icon(Icon::HardDrive),
                text if text.starts_with('"') => Symbol::Text(self.styled_label(
                    text.trim_matches('"'),
                    s,
                    ink,
                    s * 8.0 * wrap,
                    true,
                )),
                _ => Symbol::Icon(Icon::Package),
            };
            let (iw, ih) = match &icon {
                Symbol::Icon(_) => (icon_size, icon_size),
                Symbol::Text(t) => (t.w, t.h),
                Symbol::Empty => (0.0, 0.0),
            };
            let gap = if iw > 0.0 && label.w > 0.0 {
                s * 0.5
            } else {
                0.0
            };
            let (w, h) = (iw + gap + label.w, ih.max(label.h));
            captions.push(Caption { label, icon, w, h });
            let (w, h) = match node.kind {
                Kind::Junction => (s * 0.55, s * 0.55),
                Kind::Service => shape_size(Shape::Rect, w.max(s * 4.6), h, s, false),
                Kind::Group => (w + s * 2.0, h + s * 0.9),
            };
            rects.push(Rect::new(0.0, 0.0, w, h));
        }
        let labels: Vec<_> = graph
            .edges
            .iter()
            .map(|e| self.label(&e.label, s * 0.9, look.soft_text, s * 10.0 * wrap))
            .collect();
        let (w, h) = grid::layout(graph, &mut rects, &labels, s);
        let mut obstacles = Vec::with_capacity(rects.len());
        for (i, n) in graph.nodes.iter().enumerate() {
            let mut r = rects[i];
            if n.kind == Kind::Group {
                group_frame(r, look, out);
                let caption = &captions[i];
                r.w = caption.w + s;
                r.h = caption.h + s * 0.9;
            }
            obstacles.push(r.inset(-0.35 * s, -0.35 * s));
        }

        let paths = route::paths(graph, &rects, &obstacles, s);
        let mut placed = Vec::new();
        for ((e, path), label) in graph.edges.iter().zip(paths).zip(&labels) {
            let mut line = square::rounded(&path, s * 0.35);
            let head = |arrow| if arrow { Head::Arrow } else { Head::None };
            Self::edge(
                Line::Solid,
                [head(e.from.arrow), head(e.to.arrow)],
                Default::default(),
                &mut line,
                s,
                look,
                out,
            );
            if !e.label.is_empty() {
                let occupied = obstacles
                    .iter()
                    .chain(placed.iter().map(|(_, _, _, area)| area));
                let (at, area) = place_label(e, &path, label, occupied, s);
                let bg = if graph
                    .nodes
                    .iter()
                    .zip(&rects)
                    .any(|(n, r)| n.kind == Kind::Group && r.contains(at.0, at.1))
                {
                    look.group_fill
                } else {
                    look.label_bg
                };
                placed.push((label, at, bg, area));
            }
        }
        for (label, at, bg, _) in placed {
            self.edge_label(label, at, s, bg, out);
        }

        for ((node, r), caption) in graph.nodes.iter().zip(rects).zip(captions) {
            let Caption { label, icon, w, h } = caption;
            let (x, y, color) = match node.kind {
                Kind::Junction => {
                    out.push(Item::Fill {
                        rect: r,
                        color: look.soft_text,
                        radius: r.h / 2.0,
                    });
                    continue;
                }
                Kind::Group => (r.x + s, r.y + s * 0.9 + h / 2.0, look.title),
                Kind::Service => {
                    draw_shape(Shape::Rect, r, look, Default::default(), out);
                    (r.x + (r.w - w) / 2.0, r.y + r.h / 2.0, look.soft_text)
                }
            };
            match icon {
                Symbol::Icon(name) => {
                    let center = (x + icon_size / 2.0, y);
                    let parts = name.shapes();
                    let strokes = icon_strokes(
                        parts.iter().copied(),
                        center,
                        icon_size / cpui_icons::GRID,
                        0.0,
                    );
                    out.push(Item::path(
                        strokes.collect(),
                        (icon_size / 12.0).max(1.0),
                        color,
                    ));
                }
                Symbol::Text(t) => self.put_label(&t, x + t.w / 2.0, y, out),
                Symbol::Empty => {}
            }
            self.put_label(&label, x + w - label.w / 2.0, y, out);
        }
        bounds(out, w, h)
    }
}

/// 优先放在较长的直线段中间，避开服务、组标题和先前放下的连线文字。
fn place_label<'a>(
    edge: &Edge,
    path: &[Point],
    label: &Label,
    obstacles: impl Iterator<Item = &'a Rect> + Clone,
    s: f32,
) -> (Point, Rect) {
    let (w, h) = (label.w + s * 0.8, label.h + s * 0.4);
    let area = |(x, y): Point| Rect::new(x - w / 2.0, y - h / 2.0, w, h);
    if edge.same_side_loop() {
        let (dx, dy) = grid::delta(edge.from.side);
        let (a, b) = (path[0], path[path.len() - 1]);
        let at = (
            (a.0 + b.0) / 2.0 + dx as f32 * (s * 1.3 + label.w / 2.0),
            (a.1 + b.1) / 2.0 + dy as f32 * (s * 1.3 + label.h / 2.0),
        );
        return (at, area(at));
    }
    // 扇出的多条边在中间平行，文字放在和端口同向的独立线段上，避免遮住相邻分支。
    let horizontal = grid::delta(edge.from.side).0 != 0 && grid::delta(edge.to.side).0 != 0;
    let mut candidates: Vec<_> = path
        .windows(2)
        .map(|p| {
            let ((ax, ay), (bx, by)) = (p[0], p[1]);
            let room = if ax == bx {
                (by - ay).abs() - h
            } else {
                (bx - ax).abs() - w
            };
            let preferred = horizontal && ay == by && room >= s;
            (preferred, room, ((ax + bx) / 2.0, (ay + by) / 2.0))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)));
    let clear = |at| {
        let rect = area(at);
        obstacles.clone().all(|r| {
            let hit = r.intersect(rect);
            hit.w == 0.0 || hit.h == 0.0
        })
    };
    let at = candidates
        .iter()
        .map(|&(_, _, p)| p)
        .find(|&p| clear(p))
        .unwrap_or(candidates[0].2);
    (at, area(at))
}
