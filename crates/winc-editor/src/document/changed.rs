//! 文本和行内标记的差异：去掉相同的首尾，找出改动涉及的行。

/// 依次返回两份有序标记去掉相同首尾后的部分，包括消失的旧标记和新增的标记。
pub(super) fn changed_items<'a, T: PartialEq>(
    old: &'a [T],
    new: &'a [T],
) -> impl Iterator<Item = &'a T> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = (old.iter().rev().zip(new.iter().rev()))
        .take_while(|(a, b)| a == b)
        .count();
    old[..old.len() - tail]
        .iter()
        .chain(&new[..new.len() - tail])
}

/// 返回 `old` 改为 `new` 时涉及的行 `(head, old_end, new_end)`。
///
/// `old` 的 `head..old_end` 行替换为 `new` 的 `head..new_end` 行，其余行不变。从两端逐块比较
/// 相同的字节，不逐行比较。
pub(super) fn changed_lines(old: &ropey::Rope, new: &ropey::Rope) -> (usize, usize, usize) {
    let same = |a: ropey::iter::Chunks<'_>, b: ropey::iter::Chunks<'_>, back: bool| {
        let (mut a, mut b) = (a.map(str::as_bytes), b.map(str::as_bytes));
        let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
        let mut same = 0;
        loop {
            if x.is_empty() {
                match a.next() {
                    Some(c) => x = c,
                    None => return same,
                }
            }
            if y.is_empty() {
                match b.next() {
                    Some(c) => y = c,
                    None => return same,
                }
            }
            let n = x.len().min(y.len());
            let (p, q) = if back {
                (&x[x.len() - n..], &y[y.len() - n..])
            } else {
                (&x[..n], &y[..n])
            };
            if p != q {
                let pairs = p.iter().zip(q);
                return same
                    + if back {
                        pairs.rev().take_while(|(u, v)| u == v).count()
                    } else {
                        pairs.take_while(|(u, v)| u == v).count()
                    };
            }
            same += n;
            (x, y) = if back {
                (&x[..x.len() - n], &y[..y.len() - n])
            } else {
                (&x[n..], &y[n..])
            };
        }
    };
    let prefix = same(old.chunks(), new.chunks(), false);
    let head = old.byte_to_line(prefix).min(new.byte_to_line(prefix));
    fn tail_of(text: &ropey::Rope) -> ropey::iter::Chunks<'_> {
        text.chunks_at_byte(text.len_bytes()).0.reversed()
    }
    let suffix = same(tail_of(old), tail_of(new), true);
    // 完全落在相同结尾部分内的行数。
    let full = |text: &ropey::Rope| {
        let at = text.len_bytes() - suffix.min(text.len_bytes());
        let line = text.byte_to_line(at);
        let first = if text.line_to_byte(line) == at {
            line
        } else {
            line + 1
        };
        text.len_lines() - first.min(text.len_lines())
    };
    let (old_n, new_n) = (old.len_lines(), new.len_lines());
    let tail = full(old).min(full(new)).min(old_n - head).min(new_n - head);
    (head, old_n - tail, new_n - tail)
}
