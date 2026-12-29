//! 行内高亮和词内上下标。去掉成对标记时同步修剪样式和原文对照，供预览选区和编辑使用。

use std::ops::Range;

use super::{Inline, Run, SourceMap, Style, syntax};

/// 解析器不识别高亮和单词内部的上下标（如 H~2~O）。展示与编辑使用相同的定界符。
const MARKERS: [(&str, u16); 3] = [("==", Style::MARK), ("~", Style::SUB), ("^", Style::SUP)];

/// 给成对标记内的文字加上对应的样式，去掉标记本身。
pub(super) fn apply(
    inline: &mut Inline,
    source: &str,
    mut elements: Option<&mut Vec<Range<usize>>>,
) {
    for (marker, flag) in MARKERS {
        if inline.text.contains(marker) {
            let removed = pairs(inline, source, marker, elements.as_deref_mut());
            if !removed.is_empty() {
                strip(inline, &removed, marker.len(), flag);
            }
        }
    }
}

/// 返回成对标记在显示文字中的范围。编辑时同时记录每一对在原文中的范围。
fn pairs(
    inline: &Inline,
    source: &str,
    marker: &str,
    mut elements: Option<&mut Vec<Range<usize>>>,
) -> Vec<Range<usize>> {
    let text = &inline.text;
    let mut out = Vec::new();
    let mut open: Option<(Range<usize>, usize)> = None;
    let byte = marker.as_bytes()[0];
    for (range, style) in inline.runs() {
        if style.has(Style::CODE) || style.has(Style::MATH) {
            continue;
        }
        // 自动链接的文字是网址的一部分，去掉标记会使显示的地址与实际地址不同。
        let run = &text[range.clone()];
        let url = (style.link as usize)
            .checked_sub(1)
            .and_then(|k| inline.links.get(k));
        if url.is_some_and(|url| url.contains(run)) {
            continue;
        }
        for (offset, _) in run.match_indices(marker) {
            let start = range.start + offset;
            let end = start + marker.len();
            let Some(at) = inline.map.char_source(start) else {
                continue;
            };
            // 连续的同类标记、转义和实体生成的字符均按文字处理。
            if text.as_bytes()[..start].last() == Some(&byte)
                || text.as_bytes().get(end) == Some(&byte)
                || !source
                    .get(at..)
                    .is_some_and(|tail| tail.starts_with(marker))
                || syntax::escaped(&source[..at])
            {
                continue;
            }
            if let Some((left, from)) = open.take() {
                let content = &text[left.end..start];
                if !content.is_empty()
                    && !content.starts_with(char::is_whitespace)
                    && !content.ends_with(char::is_whitespace)
                    && (marker == "==" || !content.contains(char::is_whitespace))
                {
                    out.extend([left, start..end]);
                    if let Some(ranges) = &mut elements {
                        ranges.push(from..at + marker.len());
                    }
                    continue;
                }
            }
            open = Some((start..end, at));
        }
    }
    out
}

/// 去掉同一种标记，按保留下来的文字范围同步调整样式和原文对照。
fn strip(inline: &mut Inline, removed: &[Range<usize>], width: usize, flag: u16) {
    // 保留段从标记外开始，奇数段在标记内。首尾为空也保留，避免丢失段序号。
    let mut keep = Vec::with_capacity(removed.len() + 1);
    let mut at = 0;
    for range in removed {
        keep.push(at..range.start);
        at = range.end;
    }
    keep.push(at..inline.text.len());

    let (text, runs) = styled_text(inline, &keep, width, flag);

    // 第 i 段之前恰好去掉了 i 个等长的标记。落在标记中的零宽锚点收至标记起点。
    let mut map = SourceMap::default();
    for anchor in &inline.map.0 {
        let (from, to) = (
            anchor.text as usize,
            anchor.text as usize + anchor.len as usize,
        );
        let first = removed.partition_point(|range| range.end <= from);
        if from == to {
            let at = from.min(keep[first].end) - first * width;
            map.push(at, anchor.source as usize, 0);
            continue;
        }
        for (i, piece) in keep.iter().enumerate().skip(first) {
            if piece.start >= to {
                break;
            }
            let (start, end) = (from.max(piece.start), to.min(piece.end));
            if start >= end {
                continue;
            }
            map.push(
                start - i * width,
                anchor.source as usize + (start - from),
                end - start,
            );
        }
    }

    inline.text = text;
    inline.runs = runs;
    inline.map = map;
}

/// 按顺序同时遍历样式段和保留段，避免反复扫描整段文字。
fn styled_text(
    inline: &Inline,
    keep: &[Range<usize>],
    width: usize,
    flag: u16,
) -> (String, Vec<Run>) {
    let mut text = String::with_capacity(inline.text.len() - (keep.len() - 1) * width);
    let mut runs = Vec::with_capacity(inline.runs.len());
    let mut styles = inline.runs().peekable();
    for (i, piece) in keep.iter().enumerate() {
        while let Some((range, style)) = styles.peek() {
            if range.start >= piece.end {
                break;
            }
            let start = piece.start.max(range.start);
            let end = piece.end.min(range.end);
            if start < end {
                text.push_str(&inline.text[start..end]);
                let mut style = *style;
                if i % 2 == 1 {
                    style.flags |= flag;
                }
                super::push_run(&mut runs, text.len(), style);
            }
            if range.end > piece.end {
                break;
            }
            styles.next();
        }
    }
    (text, runs)
}
