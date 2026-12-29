//! 状态栏路径段的收缩：优先保留文件名和直接父目录。

use super::*;

/// 状态栏上显示的一段路径。
pub(super) struct Shown<'a> {
    /// 在各段中的下标；折叠若干段后的「…」为 `None`。
    pub(super) index: Option<usize>,
    /// 显示的文字。
    pub(super) name: Cow<'a, str>,
}

/// 把各段的名字 `names` 排进 `max`（逻辑像素）宽以内。
///
/// 只有一段时，`path` 为真表示它是完整路径，按 [`shorten_path`] 截短。
pub(super) fn fit<'a>(
    frame: &mut Frame<'_>,
    names: &'a [impl AsRef<str>],
    path: bool,
    size: f32,
    max: f32,
) -> Vec<Shown<'a>> {
    let font = Font::ui(size);
    let ellipsis = frame.measure(font, "…");
    if max < ellipsis {
        return Vec::new();
    }
    let name = |index: usize| names[index].as_ref();
    let whole = |index: usize| Shown {
        index: Some(index),
        name: Cow::Borrowed(name(index)),
    };
    let Some(last) = names.len().checked_sub(1) else {
        return Vec::new();
    };
    if last == 0 {
        let name = match path {
            true => shorten_path(frame, name(0), size, max),
            false => ellipsize(frame, name(0), size, max),
        };
        return vec![Shown {
            index: Some(0),
            name,
        }];
    }
    let parent = last - 1;
    let file_w = frame.measure(font, name(last));
    let parent_w = frame.measure(font, name(parent));
    let room = max - file_w - CRUMB_GAP - parent_w;
    if room < 0.0 {
        // 最后两段也放不下时，先截短父目录。两段无法同时辨认时只留文件名。
        let available = max - CRUMB_GAP;
        let min_parent = parent_w.min(MIN_TEXT);
        if available < min_parent + file_w.min(MIN_TEXT) {
            return vec![Shown {
                name: ellipsize(frame, name(last), size, max),
                ..whole(last)
            }];
        }
        let space = (available - file_w).max(min_parent);
        return vec![
            Shown {
                name: ellipsize(frame, name(parent), size, space),
                ..whole(parent)
            },
            Shown {
                name: ellipsize(frame, name(last), size, available - space),
                ..whole(last)
            },
        ];
    }

    // 从末尾向前量到放不下的第一段，避免每折叠一级就重新测量整条路径。
    let mut start = parent;
    let mut left = room;
    while start > 0 {
        let width = frame.measure(font, name(start - 1)) + CRUMB_GAP;
        if width > left {
            break;
        }
        start -= 1;
        left -= width;
    }
    let mut shown = Vec::new();
    if start > 0 {
        let mark = ellipsis + CRUMB_GAP;
        let root = frame.measure(font, name(0)) + CRUMB_GAP;
        let mut need = mark;
        if room >= mark + root {
            shown.push(whole(0));
            need += root;
        }
        if room >= mark {
            while start < parent && left < need {
                left += frame.measure(font, name(start)) + CRUMB_GAP;
                start += 1;
            }
            shown.push(Shown {
                index: None,
                name: Cow::Borrowed("…"),
            });
        }
    }
    shown.extend((start..=last).map(whole));
    shown
}
