//! 架构图的分组布局。先确定格子，再根据每列最宽、每行最高的节点决定坐标。
//! 同一组内先处理显式对齐，再按端口方向拼接各块。跨组的线在最近的共同祖先处决定组的相对位置。

use std::collections::HashSet;

use cpui_render::Rect;
use winc_preview::markdown::mermaid::Dir;
use winc_preview::markdown::mermaid::architecture::{Architecture, Kind};

use super::{Label, Point};

type Cell = (i32, i32);

/// 对齐点在节点内的位置，以及在对齐线两侧分别需要的空间。
struct Slot {
    x: f32,
    y: f32,
    horizontal: Point,
    vertical: Point,
}

pub(super) fn delta(side: Dir) -> Cell {
    match side {
        Dir::Left => (-1, 0),
        Dir::Right => (1, 0),
        Dir::Up => (0, -1),
        Dir::Down => (0, 1),
    }
}

/// 将 `b` 所在的块拼到 `a` 旁边。已经拼好的块不再拆开，环路的最后一条边只影响走线。
fn join(
    cells: &mut [Cell],
    block: &mut [usize],
    parts: &mut [Vec<usize>],
    a: usize,
    b: usize,
    step: Cell,
    align: bool,
) {
    let (left, right) = (block[a], block[b]);
    if left == right {
        return;
    }
    let x = cells[a].0 + step.0 - cells[b].0;
    let y = cells[a].1 + step.1 - cells[b].1;
    // 多个节点接到同一侧时，沿与连线垂直的方向错开。每一对节点只在它们的块合并时检查一次。
    let across = if align { step.1 != 0 } else { step.0 != 0 };
    let moving = std::mem::take(&mut parts[right]);
    let mut taken = HashSet::new();
    for &i in &parts[left] {
        for &j in &moving {
            let (u, v) = cells[j];
            let (dx, dy) = (cells[i].0 - u - x, cells[i].1 - v - y);
            if across && dx == 0 {
                taken.insert(dy);
            } else if !across && dy == 0 {
                taken.insert(dx);
            }
        }
    }
    // 显式对齐需保持声明次序，冲突时沿指定轴向前找第一个空格。
    let offset = (0..)
        .find_map(|i| {
            if !taken.contains(&i) {
                Some(i)
            } else if !align && !taken.contains(&-i) {
                Some(-i)
            } else {
                None
            }
        })
        .unwrap();
    let (dx, dy) = if across {
        (x, y + offset)
    } else {
        (x + offset, y)
    };
    for &i in &moving {
        block[i] = left;
        cells[i].0 += dx;
        cells[i].1 += dy;
    }
    parts[left].extend(moving);
}

/// 排一层兄弟节点，`owner` 把每个后代映射到它在这一层的容器。
fn arrange(
    graph: &Architecture,
    children: &[usize],
    rects: &mut [Rect],
    labels: &[Label],
    s: f32,
) -> Point {
    let n = children.len();
    let mut owner = vec![None; graph.nodes.len()];
    for (i, &child) in children.iter().enumerate() {
        owner[child] = Some(i);
    }
    for (i, node) in graph.nodes.iter().enumerate() {
        if let Some(p) = node.parent
            && owner[i].is_none()
        {
            owner[i] = owner[p];
        }
    }
    let mut cells = vec![(0, 0); n];
    let mut block: Vec<_> = (0..n).collect();
    let mut parts: Vec<_> = (0..n).map(|i| vec![i]).collect();
    let mut priority = vec![0; n];
    // 跨组对齐时用指定服务在组内的坐标作为基准。组标题和不同的嵌套层数都会改变这个坐标。
    let mut anchors = vec![[None; 2]; n];
    let mut align_on = |row: bool, members: &[(usize, usize)]| {
        let axis = usize::from(row);
        let at = |(i, mut node): (usize, usize)| {
            let r = rects[node];
            let mut center = if row { r.h } else { r.w } / 2.0;
            while node != children[i] {
                center += if row { rects[node].y } else { rects[node].x };
                node = graph.nodes[node].parent.unwrap();
            }
            center
        };
        // 同一组可以同时参与多列对齐；已有基准的组给出本列相对基准的偏移。
        let offset = members
            .iter()
            .find_map(|&m| anchors[m.0][axis].map(|x| at(m) - x))
            .unwrap_or(0.0);
        for &m in members {
            anchors[m.0][axis].get_or_insert_with(|| at(m) - offset);
        }
    };
    for align in &graph.align {
        let step = if align.row { (1, 0) } else { (0, 1) };
        let mut members = Vec::new();
        for (k, &node) in align.nodes.iter().enumerate() {
            let Some(i) = owner[node] else { continue };
            priority[i] += (k * 2).abs_diff(align.nodes.len() - 1);
            if let Some(&(prev, _)) = members.last() {
                if prev == i {
                    continue;
                }
                join(&mut cells, &mut block, &mut parts, prev, i, step, true);
            }
            members.push((i, node));
        }
        if members.len() > 1 {
            align_on(align.row, &members);
        }
    }
    let mut links = Vec::new();
    for edge in &graph.edges {
        let (Some(a), Some(b)) = (owner[edge.from.node], owner[edge.to.node]) else {
            continue;
        };
        if a != b {
            links.push((a, b, edge));
        }
    }
    // 并排的多个服务接入同一节点时，先连中间的一条，使汇合点居中。
    links.sort_by_key(|&(a, b, _)| priority[a] + priority[b]);
    for (a, b, edge) in links {
        if block[a] == block[b] {
            continue;
        }
        let (ax, ay) = delta(edge.from.side);
        let (bx, by) = delta(edge.to.side);
        if ax == -bx && ay == -by {
            align_on(ax != 0, &[(a, edge.from.node), (b, edge.to.node)]);
        }
        let step = if (ax, ay) == (bx, by) {
            (ay.abs(), ax.abs())
        } else {
            ((ax - bx).signum(), (ay - by).signum())
        };
        join(&mut cells, &mut block, &mut parts, a, b, step, false);
    }

    let gap = (3.4 * s, 2.7 * s);
    let mut slots: Vec<_> = children
        .iter()
        .zip(anchors)
        .map(|(&child, [x, y])| {
            let r = rects[child];
            let (x, y) = (x.unwrap_or(r.w / 2.0), y.unwrap_or(r.h / 2.0));
            Slot {
                x,
                y,
                horizontal: (x, r.w - x),
                vertical: (y, r.h - y),
            }
        })
        .collect();
    // 只把文字所需的额外间隔留在它跨过的列或行，长标签不影响其余连线。
    for (edge, label) in graph.edges.iter().zip(labels) {
        if label.w == 0.0 {
            continue;
        }
        let (Some(a), Some(b)) = (owner[edge.from.node], owner[edge.to.node]) else {
            continue;
        };
        if a == b {
            // 同侧自环的两个端口相邻，文字放到环外，避免遮住箭头。
            if edge.from.node == children[a] && edge.same_side_loop() {
                let slot = &mut slots[a];
                let r = rects[children[a]];
                let (span, extent) = match edge.from.side {
                    Dir::Left => (&mut slot.horizontal.0, slot.x + label.w),
                    Dir::Right => (&mut slot.horizontal.1, r.w - slot.x + label.w),
                    Dir::Up => (&mut slot.vertical.0, slot.y + label.h),
                    Dir::Down => (&mut slot.vertical.1, r.h - slot.y + label.h),
                };
                *span = span.max(extent + s * 1.6);
            }
            continue;
        }
        let (x, y) = cells[a];
        let (u, v) = cells[b];
        if x != u {
            let i = if x < u { a } else { b };
            // 分支的两个拐角也要占用横向空间，标签放在分支各自的水平段上。
            let margin = if y != v && delta(edge.from.side).0 != 0 && delta(edge.to.side).0 != 0 {
                4.6
            } else {
                2.4
            };
            let room = rects[children[i]].w - slots[i].x + label.w + s * margin - gap.0;
            slots[i].horizontal.1 = slots[i].horizontal.1.max(room);
        } else if y != v {
            let i = if y < v { a } else { b };
            // 竖线两旁也要容纳完整标签，尤其是组内靠边的窄节点。
            let half = label.w / 2.0 + s * 0.3;
            slots[i].horizontal.0 = slots[i].horizontal.0.max(half);
            slots[i].horizontal.1 = slots[i].horizontal.1.max(half);
            let room = rects[children[i]].h - slots[i].y + label.h + s * 2.0 - gap.1;
            slots[i].vertical.1 = slots[i].vertical.1.max(room);
        }
    }

    // 各个不相连的块按声明顺序分行摆放，避免孤立节点排成很长的一行。
    parts.retain(|part| !part.is_empty());
    parts.sort_by_key(|part| part.iter().copied().min());
    let columns = (parts.len() as f32).sqrt().ceil() as usize;
    let (mut width, mut height) = (0.0_f32, 0.0);
    for row in parts.chunks(columns) {
        let (mut x, mut bottom) = (0.0, height);
        for part in row {
            let left = part.iter().map(|&i| cells[i].0).min().unwrap();
            let top = part.iter().map(|&i| cells[i].1).min().unwrap();
            let mut cols = Vec::<Point>::new();
            let mut rows = Vec::<Point>::new();
            let cell = |i: usize| ((cells[i].0 - left) as usize, (cells[i].1 - top) as usize);
            for &i in part {
                let (col, row) = cell(i);
                cols.resize(cols.len().max(col + 1), (0.0, 0.0));
                rows.resize(rows.len().max(row + 1), (0.0, 0.0));
                let slot = &slots[i];
                cols[col].0 = cols[col].0.max(slot.horizontal.0);
                cols[col].1 = cols[col].1.max(slot.horizontal.1);
                rows[row].0 = rows[row].0.max(slot.vertical.0);
                rows[row].1 = rows[row].1.max(slot.vertical.1);
            }
            let end = centers(&mut cols, x, gap.0);
            width = width.max(end);
            bottom = centers(&mut rows, height, gap.1).max(bottom);
            for &i in part {
                let (col, row) = cell(i);
                let r = &mut rects[children[i]];
                r.x = cols[col].0 - slots[i].x;
                r.y = rows[row].0 - slots[i].y;
            }
            x = end + gap.0;
        }
        height = bottom + gap.1;
    }
    (width, height - gap.1)
}

/// 根据对齐线前后两侧的占用宽度（或高度），原地算出对齐线坐标，返回最远边界。
fn centers(sizes: &mut [Point], mut start: f32, gap: f32) -> f32 {
    for (before, after) in sizes {
        *before += start;
        start = *before + *after + gap;
    }
    start - gap
}

/// 子节点的坐标先相对父组计算，组的尺寸定下后，从外向内加上各级偏移。
pub(super) fn layout(graph: &Architecture, rects: &mut [Rect], labels: &[Label], s: f32) -> Point {
    let original = rects.to_vec();
    // 跨组对齐时，分组内的对应行或列也按同一尺寸留位。
    for align in &graph.align {
        if align.row {
            let h = align.nodes.iter().map(|&i| rects[i].h).fold(0.0, f32::max);
            for &i in &align.nodes {
                rects[i].h = h;
            }
        } else {
            let w = align.nodes.iter().map(|&i| rects[i].w).fold(0.0, f32::max);
            for &i in &align.nodes {
                rects[i].w = w;
            }
        }
    }
    let root = graph.nodes.len();
    let mut children = vec![Vec::new(); root + 1];
    for (i, n) in graph.nodes.iter().enumerate() {
        children[n.parent.unwrap_or(root)].push(i);
    }
    for (i, node) in graph.nodes.iter().enumerate().rev() {
        if node.kind != Kind::Group {
            continue;
        }
        if children[i].is_empty() {
            rects[i].h += s * 0.9;
            continue;
        }
        let (w, h) = arrange(graph, &children[i], rects, labels, s);
        let pad = s * 1.25;
        let top = rects[i].h + pad;
        let width = rects[i].w.max(w + 2.0 * pad);
        for &child in &children[i] {
            rects[child].x += (width - w) / 2.0;
            rects[child].y += top;
        }
        rects[i].w = width;
        rects[i].h = top + h + pad;
    }
    let size = arrange(graph, &children[root], rects, labels, s);
    for (i, node) in graph.nodes.iter().enumerate() {
        if node.kind != Kind::Group {
            let r = &mut rects[i];
            *r = r.inset((r.w - original[i].w) / 2.0, (r.h - original[i].h) / 2.0);
        }
        if let Some(p) = node.parent {
            rects[i].x += rects[p].x;
            rects[i].y += rects[p].y;
        }
    }
    size
}
