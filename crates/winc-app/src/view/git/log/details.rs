//! 详情栏：选中提交的说明、比较，以及可以选中的文字。
//!
//! [`draw_details`] 上方绘制改动的文件列表，下方绘制可折叠、可调高的「提交信息」抽屉（说明、
//! 引用徽章、作者与时间、提交号与父子提交、所在分支）；选中与取回不同步时（`held_details`）
//! 先继续显示上一个提交。可选中复制的文字记进 `runs`，由 `App::log_text_at` 反查。

use std::ops::Range;
use std::rc::Rc;

use winc_i18n::t;

use super::*;
use crate::app::git::log::{
    AUTHOR_BLOCK, INFO_DRAWER_CLOSED, INFO_DRAWER_HEADER, INFO_DRAWER_TOP, LOG_LIST_PAD, Wrapped,
};

/// 说明 `message` 按宽度 `width`（逻辑像素）折好的行；与上次的结果相同时直接复用缓存。
fn wrapped(app: &App, frame: &mut Frame<'_>, message: &str, width: f32) -> Rc<Wrapped> {
    let (ui, small) = (app.fonts.ui, app.fonts.ui_small);
    let key = (width.to_bits(), ui.to_bits(), small.to_bits());
    let mut cache = app.git.log.wrapped.borrow_mut();
    if let Some(w) = cache.as_ref()
        && w.key.0 == message
        && (w.key.1, w.key.2, w.key.3) == key
    {
        return Rc::clone(w);
    }
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    let (subject, body) = (subject.trim(), body.trim());
    let ranges = |base: &str, lines: Vec<&str>| -> Vec<Range<usize>> {
        let at = |s: &str| s.as_ptr() as usize - base.as_ptr() as usize;
        lines.into_iter().map(|l| at(l)..at(l) + l.len()).collect()
    };
    let wrapped = Rc::new(Wrapped {
        key: (message.to_owned(), key.0, key.1, key.2),
        subject: ranges(subject, wrap(frame, ui, subject, width)),
        body: if body.is_empty() {
            Vec::new()
        } else {
            (body.lines())
                .map(|paragraph| ranges(paragraph, wrap(frame, small, paragraph, width)))
                .collect()
        },
    });
    *cache = Some(Rc::clone(&wrapped));
    wrapped
}

/// 提交说明正文折叠时显示的行数；只多出一行时直接写全。
const BODY_LINES: usize = 6;

/// 在提交号后标明仓库，返回文字右端。单仓库日志只在日志本身记录根目录。
fn draw_repository(
    app: &App,
    frame: &mut Frame<'_>,
    view: &LogView,
    commit: &Commit,
    (mut x, row): (f32, Rect),
    clip: Rect,
) -> f32 {
    // 新选中的提交还在加载时，详情可能仍显示另一个仓库的提交。
    let Some(root) = commit.repository.as_deref().or(view.root.as_ref()) else {
        return x;
    };
    if commit.repository.is_some() {
        repository_dot(app, frame, root, x + 3.0, row, clip);
        x += 12.0;
    }
    let width = clip.right().min(row.right()) - x;
    if width <= 0.0 {
        return x;
    }
    let name = app.log_repository_name(root);
    let text = ellipsize(frame, &name, app.fonts.ui_small, width);
    ui_text_small(frame, app, x, row, &text, app.palette.text_dim, clip)
}

/// 返回多选、版本比较或分支比较模式的标题文字。
fn compare_title(compare: &winc_editor::git::log::Compare) -> String {
    if compare.branches.is_some() {
        t!("git-compare-branches-title").to_owned()
    } else if let Some(count) = compare.commits {
        t!("git-compare-range-title", count = count)
    } else {
        t!("git-compare-title").to_owned()
    }
}

/// 在 `header` 内绘制多选/比较模式的标题与右端关闭（`×`）按钮。
///
/// 并排显示时画在 `parts.details_header` 中，上下排列时复用在详情区顶部。关闭按钮与文件列表
/// 标题行的视图切换按钮垂直对齐。
fn draw_compare_header(
    app: &App,
    frame: &mut Frame<'_>,
    compare: &winc_editor::git::log::Compare,
    header: Rect,
    clip: Rect,
    hits: &mut Vec<(Rect, LogTarget)>,
) {
    if header.w < 24.0 {
        return;
    }
    let p = &*app.palette;
    let close = Rect::new(
        header.right() - PAD - 20.0,
        header.y + (header.h - 24.0) / 2.0,
        24.0,
        24.0,
    );
    let hovered = app.pointer.hover == Hover::Log(LogTarget::CloseCompare);
    draw_button(frame, p, close, clip, hovered, false);
    let ink = if hovered { p.text } else { p.text_muted };
    icons::close(frame, center(close), 7.0, ink, clip);
    let hit = close.intersect(clip);
    if hit.w > 0.0 && hit.h > 0.0 {
        hits.push((hit, LogTarget::CloseCompare));
    }
    let title_room = (close.x - 8.0 - (header.x + PAD)).max(0.0);
    if title_room > 0.0 {
        let title_clip = Rect::new(header.x + PAD, header.y, title_room, header.h).intersect(clip);
        let title = compare_title(compare);
        let shown = ellipsize(frame, &title, app.fonts.ui_small, title_room);
        ui_text_small(
            frame,
            app,
            header.x + PAD,
            header,
            &shown,
            p.text,
            title_clip,
        );
    }
}

/// 绘制详情标题栏：单提交时显示提交号、复制按钮与仓库名；多选或比较模式时显示模式标题与
/// 右端关闭按钮。
///
/// 上下排列（`parts.details_header.w == 0`）时不画，由 [`draw_details`] / [`draw_compare`] 在
/// 正文顶部绘制。
pub(super) fn draw_details_header(
    app: &App,
    frame: &mut Frame<'_>,
    view: &LogView,
    parts: &LogParts,
    hits: &mut Vec<(Rect, LogTarget)>,
) {
    let header = parts.details_header;
    if header.w <= 0.0 || view.commits.is_empty() {
        return;
    }
    if let Some(compare) = &view.compare {
        draw_compare_header(app, frame, compare, header, header, hits);
        return;
    }
    let Some(selected) = view.selected.and_then(|i| view.commits.get(i)) else {
        return;
    };
    let held = held_details(app, view, selected);
    let (commit, interactive) = match held {
        Some((commit, _)) => (commit, false),
        None => (selected, true),
    };
    let clip = Rect::new(header.x, header.y, (header.w - 8.0).max(0.0), header.h);
    if clip.w <= 0.0 {
        return;
    }
    let p = &*app.palette;
    let label_end = ui_text_small(
        frame,
        app,
        header.x + PAD,
        header,
        t!("git-log-details-commit"),
        p.text_dim,
        clip,
    );
    let oid = short(&commit.oid);
    let size = app.fonts.ui_small;
    let oid_w = frame.measure(Font::mono(size), oid);
    let pill_h = 22.0;
    let pill = Rect::new(
        label_end + 4.0,
        header.y + (header.h - pill_h) / 2.0,
        6.0 + oid_w + 8.0 + 14.0 + 4.0,
        pill_h,
    );
    let hovered = interactive && app.pointer.hover == Hover::Log(LogTarget::CopyOid);
    if hovered {
        frame.rect_clipped(pill, RADIUS_ROW, p.hover, clip);
    }
    let baseline = ui_baseline(app, header, size);
    frame.text(
        Font::mono(size),
        (pill.x + 6.0, baseline),
        oid,
        link(p, hovered),
        clip,
    );
    let icon_ink = if hovered { p.accent } else { p.text_dim };
    icons::copy(
        frame,
        (pill.x + 6.0 + oid_w + 8.0 + 7.0, header.y + header.h / 2.0),
        icon_ink,
        clip,
    );
    draw_repository(
        app,
        frame,
        view,
        commit,
        (pill.right() + 10.0, header),
        clip,
    );
    if interactive {
        let hit = pill.intersect(clip);
        if hit.w > 0.0 && hit.h > 0.0 {
            hits.push((hit, LogTarget::CopyOid));
        }
    }
}

type DetailsHits<'a> = (
    &'a mut Vec<(Rect, LogTarget)>,
    &'a mut Vec<usize>,
    &'a mut Vec<TextRun>,
    &'a mut Vec<(Rect, String)>,
);

/// 绘制详情一栏：上方为改动的文件列表，下方为与提交视图抽屉同款的可折叠、可调高的「提交信息」
/// 抽屉（标题、正文、引用徽章、作者与时间、提交号与父子提交、所在分支）。
///
/// 返回 `(文件区内容底部, 提交信息内容底部)`（逻辑像素）。
pub(super) fn draw_details(
    app: &App,
    frame: &mut Frame<'_>,
    view: &LogView,
    parts: &LogParts,
    (hits, long_files, runs, log_links): DetailsHits<'_>,
) -> (f32, f32) {
    let p = &*app.palette;
    let area = parts.details;
    if area.w <= 0.0 || area.h <= 0.0 {
        return (area.y, area.y);
    }
    // 内容的上沿（随滚动往上走）：没有内容时返回它，内容高度就是 0。
    let top = area.y - drawn_scroll(view.details_scroll);
    // 列表空着（筛完没有、还在读、出错）：提示在 `draw_list` 里整个标签居中写，这里不画。
    if view.commits.is_empty() {
        return (top, area.y);
    }
    if let Some(compare) = &view.compare {
        let in_header = parts.details_header.w > 0.0;
        return (
            draw_compare(
                app,
                frame,
                view,
                compare,
                area,
                in_header,
                (hits, long_files),
            ),
            area.y,
        );
    }
    // 上方是文件列表，下方是可折叠、可调高的「提交信息」抽屉。
    let (files_area, drawer_area, info_content) = app.log_details_split(area);
    let Some(selected) = view.selected.and_then(|i| view.commits.get(i)) else {
        draw_empty_state(
            app,
            frame,
            (area, area),
            t!("git-log-no-selection"),
            Some(t!("git-log-no-selection-detail")),
        );
        return (top, area.y);
    };

    let oid_in_header = parts.details_header.w > 0.0;
    let info_open = app.log_commit_info_open();
    let x = area.x + PAD;
    let width = (area.w - 2.0 * PAD).max(0.0);

    // 抽屉上沿分隔线与拖动命中条（与提交视图底部抽屉同款）。
    if drawer_area.h > 0.0 {
        let active_divider = app.log_commit_info_dividing()
            || app.pointer.hover == Hover::Log(LogTarget::CommitInfoDivider);
        frame.rect_clipped(
            Rect::new(
                drawer_area.x,
                if active_divider {
                    drawer_area.y - 0.5
                } else {
                    drawer_area.y
                },
                drawer_area.w,
                if active_divider { 2.0 } else { 1.0 },
            ),
            0.0,
            if active_divider {
                p.accent
            } else {
                p.separator
            },
            area,
        );
        if info_open
            && app.git.log.commit_info_motion.is_none()
            && drawer_area.h > INFO_DRAWER_CLOSED
        {
            let divider_hit = Rect::new(drawer_area.x, drawer_area.y - 3.0, drawer_area.w, 6.0);
            hits.insert(0, (divider_hit, LogTarget::CommitInfoDivider));
        }
    }

    // 抽屉标题行：左侧小号淡色「提交信息」+ 旋转 chevron（与「提交历史 / 大纲」一致）。
    let head = Rect::new(
        drawer_area.x + 8.0,
        drawer_area.y + INFO_DRAWER_TOP,
        (drawer_area.w - 16.0).max(0.0),
        INFO_DRAWER_HEADER,
    );
    let hovered_toggle = app.pointer.hover == Hover::Log(LogTarget::ToggleCommitInfo);
    if drawer_area.h >= INFO_DRAWER_HEADER && head.w > 0.0 {
        let shade = Rect::new(head.x, head.y + 1.0, head.w, head.h - 2.0);
        if hovered_toggle {
            frame.rect_clipped(shade, RADIUS_ROW, p.hover, drawer_area);
        }
        let turned = app.log_commit_info_shown() * std::f32::consts::FRAC_PI_2;
        let chevron_ink = if hovered_toggle {
            p.text_muted
        } else {
            p.text_dim
        };
        icons::chevron_turned(
            frame,
            (head.x + 10.0, head.y + head.h / 2.0),
            6.0,
            turned,
            chevron_ink,
            drawer_area,
        );
        let title_end = ui_text_small(
            frame,
            app,
            head.x + 22.0,
            head,
            t!("git-log-commit-info"),
            p.text_muted,
            drawer_area,
        );
        let hit = head.intersect(drawer_area);
        if hit.w > 0.0 && hit.h > 0.0 {
            hits.push((hit, LogTarget::ToggleCommitInfo));
        }
        // 收起时在标题右侧轻声提示当前提交标题。
        if !info_open && app.git.log.commit_info_motion.is_none() {
            let preview_room = (head.right() - 8.0 - (title_end + 8.0)).max(0.0);
            if preview_room > 24.0 {
                let preview = ellipsize(frame, &selected.subject, app.fonts.ui_small, preview_room);
                ui_text_small(
                    frame,
                    app,
                    title_end + 8.0,
                    head,
                    &preview,
                    p.text_dim,
                    drawer_area,
                );
            }
        }
    }

    // 新选的提交的详情还没取齐、又刚开始取：继续显示上一个提交的详情（`previous`），取回来
    // 一次换掉。画着的提交与选中的提交不同时，它的文件、提交号点击无效，命中范围先收集到
    // 一边再丢弃。
    let current = view.details.as_ref().filter(|d| d.matches(selected));
    let held = held_details(app, view, selected);
    let mut ignored = Vec::new();
    let (commit, details, hits) = match held {
        Some((commit, d)) => (commit, Some(d), &mut ignored),
        None => (selected, current, hits),
    };

    // 上方区域：改动的文件列表（默认可见，无需滚动）。
    let files_bottom = if files_area.h > 0.0 {
        let mut fy = files_area.y + LOG_LIST_PAD - drawn_scroll(view.details_scroll);
        match details {
            None => fy,
            Some(details) => {
                if let Some(error) = &details.error {
                    let row = Rect::new(x, fy, width, 22.0);
                    ui_text_small(frame, app, x, row, error, p.warning, files_area);
                    fy += 26.0;
                }
                match &details.files {
                    None => {
                        if !app.log_quiet() {
                            let row = Rect::new(x, fy, width, 22.0);
                            let text = t!("git-log-details-loading-files");
                            ui_text_small(frame, app, x, row, text, p.text_dim, files_area);
                        }
                        fy + 22.0
                    }
                    Some(files) => draw_files(
                        app,
                        frame,
                        files,
                        (x, fy, width),
                        files_area,
                        (hits, long_files),
                        app.log_details_shown_file(view),
                    ),
                }
            }
        }
    } else {
        files_area.y
    };

    // 下方抽屉正文：完整的提交信息，严格左对齐，独立滚动。
    if info_content.h <= 0.0 {
        return (files_bottom, info_content.y);
    }
    let area = info_content;
    let mut y = info_content.y + 2.0 - drawn_scroll(app.git.log.commit_info_scroll);
    let message = details
        .and_then(|d| d.message.as_deref())
        .unwrap_or(&commit.subject);
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    let (subject, body) = (subject.trim(), body.trim());
    let wrapped = wrapped(app, frame, message, width);
    let subject_urls = crate::system::find_http_urls(subject);
    let subject_links_start = log_links.len();
    // 说明、作者、邮箱、时间都可以用鼠标选中、⌘C 复制（`selectable`）。
    for (i, line) in wrapped.subject.iter().enumerate() {
        let row = Rect::new(x, y, width, 24.0);
        let style = (app.fonts.ui, p.text, i > 0, None);
        let start = subject[..line.start].chars().count();
        let text = (&subject[line.clone()], 0, start);
        selectable(
            app,
            frame,
            runs,
            (x, row),
            text,
            style,
            Some((subject, line.clone(), &subject_urls, log_links)),
            area,
        );
        y += 24.0;
    }
    underline_hovered_link(
        frame,
        app,
        app.fonts.ui,
        area,
        &log_links[subject_links_start..],
    );
    if !body.is_empty() {
        y += 4.0;
        // 长说明先折叠，改动的文件才不会被挤到屏幕之外；展开后写全，可以再收起。
        let total: usize = wrapped.body.iter().map(Vec::len).sum();
        let foldable = total > BODY_LINES + 1;
        let expanded = app.git.log.expanded.as_deref() == Some(commit.oid.as_str());
        let shown = match foldable && !expanded {
            true => BODY_LINES,
            false => total,
        };
        let body_urls: Vec<Vec<std::ops::Range<usize>>> =
            body.lines().map(crate::system::find_http_urls).collect();
        let body_links_start = log_links.len();
        let paragraphs = body.lines().zip(&wrapped.body).zip(&body_urls).enumerate();
        let lines = paragraphs.flat_map(|(at, ((paragraph, lines), urls))| {
            lines.iter().enumerate().map(move |(i, line)| {
                let start = paragraph[..line.start].chars().count();
                (
                    (&paragraph[line.clone()], at + 1, start),
                    i > 0,
                    paragraph,
                    line.clone(),
                    urls,
                )
            })
        });
        for (text, soft, paragraph, slice, urls) in lines.take(shown) {
            let row = Rect::new(x, y, width, 20.0);
            let style = (app.fonts.ui_small, p.text_muted, soft, None);
            selectable(
                app,
                frame,
                runs,
                (x, row),
                text,
                style,
                Some((paragraph, slice, urls.as_slice(), log_links)),
                area,
            );
            y += 20.0;
        }
        underline_hovered_link(
            frame,
            app,
            app.fonts.ui_small,
            area,
            &log_links[body_links_start..],
        );
        if foldable {
            let row = Rect::new(x, y, width, 20.0);
            let label = match expanded {
                true => t!("git-log-details-collapse").into(),
                false => t!("git-log-details-expand", count = total - shown),
            };
            let hovered = app.pointer.hover == Hover::Log(LogTarget::ToggleMessage);
            let color = link(p, hovered);
            let end = ui_text_small(frame, app, x, row, &label, color, area);
            let hit = Rect::new(x, y, end - x, 20.0).intersect(area);
            hits.push((hit, LogTarget::ToggleMessage));
            y += 20.0;
        }
    }

    // 指向这个提交的分支、标签：列表里放不下时截短、收成「+N」，这里写全名，放不下换行；
    // 点击复制名称。
    let refs = badges(p, commit, false);
    if !refs.is_empty() {
        y += 6.0;
        let mut bx = x;
        for (i, (badge, (r, _))) in refs.iter().zip(commit.labels()).enumerate() {
            let size = app.fonts.ui_small;
            let w = badge.total_width(frame, size);
            if bx > x && bx + w > x + width {
                bx = x;
                y += 22.0;
            }
            let row = Rect::new(x, y, width, 22.0);
            let avail = (width - badge.pad()).max(0.0);
            let badge = if badge.total_width(frame, size) > width {
                let full = match &badge.prefix {
                    Some(pfx) => format!("{pfx}{}", badge.text),
                    None => badge.text.clone(),
                };
                Badge {
                    prefix: None,
                    text: ellipsize(frame, &full, size, avail).into_owned(),
                    truncated: true,
                    ..badge.clone()
                }
            } else {
                badge.clone()
            };
            let end = draw_badge(app, frame, (bx, row), &badge, area).right();
            if r.name().is_some() {
                let rect = Rect::new(bx, y + 3.0, end - bx, 16.0);
                // 以徽章自身的字色叠加，在实色和淡色的底上都能看出悬停。
                if app.pointer.hover == Hover::Log(LogTarget::CopyRef(i)) {
                    frame.rect_clipped(rect, 4.0, badge.ink.alpha(badge.ink.a * 0.16), area);
                }
                hits.push((rect.intersect(area), LogTarget::CopyRef(i)));
            }
            bx = end + 6.0;
        }
        y += 22.0;
    }

    // 作者与邮箱一行，时间单独一行（附相对时间提示）。
    y += 10.0;
    let size = app.fonts.ui_small;
    let row = Rect::new(x, y, width, 22.0);
    draw_avatar(app, frame, commit, (x + 7.0, y + 11.0), area);
    let style = (size, p.text, false, None);
    let text = (commit.author.as_str(), AUTHOR_BLOCK, 0);
    let author_end = selectable(app, frame, runs, (x + 22.0, row), text, style, None, area);
    // 邮箱很长（自动生成的长地址）时从末尾截短，不伸出详情一栏。
    let email_room = (x + width - author_end - 6.0).max(0.0);
    if email_room >= 24.0 && !commit.email.is_empty() {
        let email = truncate_end(frame, &commit.email, size, email_room);
        let full = (email != commit.email).then_some(commit.email.as_str());
        let style = (size, p.text_dim, false, full);
        let text = (&*email, AUTHOR_BLOCK + 1, 0);
        selectable(
            app,
            frame,
            runs,
            (author_end + 6.0, row),
            text,
            style,
            None,
            area,
        );
    }
    y += 22.0;
    let row = Rect::new(x, y, width, 22.0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let time_style = (size, p.text_muted, false, None);
    let time_text = (commit.local.as_str(), AUTHOR_BLOCK + 2, 0);
    let mut end = selectable(
        app,
        frame,
        runs,
        (x, row),
        time_text,
        time_style,
        None,
        area,
    );
    // 「今天」「昨天」「N 分钟前」比日期多给出信息时才写；只有日期就不重复。
    if is_relative_time(commit, now) {
        let relative = display_time(commit, now);
        end = ui_text_small(frame, app, end + 8.0, row, &relative, p.text_dim, area);
    }
    // 上面是作者时间，提交者时间与它不同（拣选、变基或修改过的提交）时另外注明。
    if let Some(time) = &commit.committed_local {
        let committed = t!("git-log-details-committed", time = time.as_str());
        ui_text_small(frame, app, end + 8.0, row, &committed, p.text_dim, area);
    }
    y += 22.0;

    // 提交号（仅上下排列时写在这里；并排时已在详情标题栏左端）、父提交、子提交与所在分支：
    // 左侧标签统一按最长标签对齐，让各行首个内容从同一横坐标开始。
    let children = app.log_child_oids(view, commit);
    let branches_failed = details.is_some_and(|d| d.branches_failed);
    let parents_label = (!commit.parents.is_empty())
        .then(|| t!("git-log-details-parents", count = commit.parents.len()));
    let children_label =
        (!children.is_empty()).then(|| t!("git-log-details-children", count = children.len()));
    let mut label_w = 0.0_f32;
    for label in [
        (!oid_in_header).then(|| t!("git-log-details-commit")),
        parents_label.as_deref(),
        children_label.as_deref(),
        (!branches_failed).then(|| t!("git-log-details-branches")),
    ]
    .into_iter()
    .flatten()
    {
        label_w = label_w.max(frame.measure(Font::ui(size), label));
    }
    let value_x = x + label_w + 10.0;

    let has_oid_row = !oid_in_header || parents_label.is_some() || children_label.is_some();
    if has_oid_row {
        let mut px = x;
        if !oid_in_header {
            let row = Rect::new(x, y, width, 22.0);
            ui_text_small(
                frame,
                app,
                px,
                row,
                t!("git-log-details-commit"),
                p.text_dim,
                area,
            );
            let hovered = app.pointer.hover == Hover::Log(LogTarget::CopyOid);
            let oid_end = mono(
                app,
                frame,
                (value_x, row),
                short(&commit.oid),
                link(p, hovered),
                area,
            );
            hits.push((
                Rect::new(value_x - 2.0, y, oid_end - value_x + 4.0, 22.0).intersect(area),
                LogTarget::CopyOid,
            ));
            // 上下排列时详情可能窄到只放得下提交号，仓库名移到下一行。
            let at = if row.right() - oid_end - 10.0 < BADGE_MIN {
                y += row.h;
                (x, Rect::new(x, y, width, row.h))
            } else {
                (oid_end + 10.0, row)
            };
            px = draw_repository(app, frame, view, commit, at, area) + 14.0;
        }
        if let Some(label) = &parents_label {
            draw_oid_group(
                app,
                frame,
                (label, &commit.parents, LogTarget::Parent),
                (x, value_x, &mut px, &mut y, width),
                (area, hits),
            );
        }
        if let Some(label) = &children_label {
            draw_oid_group(
                app,
                frame,
                (label, &children, LogTarget::Child),
                (x, value_x, &mut px, &mut y, width),
                (area, hits),
            );
        }
        y += 22.0;
    }
    if !branches_failed {
        y = draw_branches(app, frame, details, (x, value_x, y, width), area, hits);
    }
    (files_bottom, y)
}

/// 绘制一组带标签的提交号（父提交或子提交）：在行首时值从 `value_x` 对齐开始，同行跟在
/// 前一组后面时紧接标签画；放不下自动换行，并将 `px` 推进到下一组可开始的横坐标。
fn draw_oid_group(
    app: &App,
    frame: &mut Frame<'_>,
    (label, oids, target): (&str, &[String], impl Fn(usize) -> LogTarget),
    (x, value_x, px, y, width): (f32, f32, &mut f32, &mut f32, f32),
    (area, hits): (Rect, &mut Vec<(Rect, LogTarget)>),
) {
    let p = &*app.palette;
    let size = app.fonts.ui_small;
    let label_w = frame.measure(Font::ui(size), label);
    let first_w = frame.measure(Font::mono(size), short(&oids[0]));
    if *px > x && *px + label_w + 8.0 + first_w > x + width {
        *px = x;
        *y += 20.0;
    }
    let row = Rect::new(x, *y, width, 22.0);
    let label_end = ui_text_small(frame, app, *px, row, label, p.text_dim, area);
    let start = if *px == x { value_x } else { label_end + 8.0 };
    let mut cx = start;
    for (i, oid) in oids.iter().enumerate() {
        let text = short(oid);
        let w = frame.measure(Font::mono(size), text);
        if cx > start && cx + w > x + width {
            cx = start;
            *y += 20.0;
        }
        let row = Rect::new(x, *y, width, 22.0);
        let t = target(i);
        let hovered = app.pointer.hover == Hover::Log(t);
        let end = mono(app, frame, (cx, row), text, link(p, hovered), area);
        hits.push((
            Rect::new(cx - 2.0, *y, end - cx + 4.0, 22.0).intersect(area),
            t,
        ));
        cx = end + 8.0;
    }
    *px = cx + 6.0;
}

/// 详情里「所在分支」一项最多写几行，其余的收成「+N」。
const BRANCH_LINES: usize = 3;

/// 在 (`x`, `y`) 画包含这个提交的分支：标签「所在分支」，值从 `value_x` 开始依次写分支名，本地
/// 分支用正文色、远程分支用淡色，放不下换行，最多 [`BRANCH_LINES`] 行。还在查时写「正在查找…」，
/// 占着同样的一行，查到以后下面的文件列表不跳。返回下一行的位置。
fn draw_branches(
    app: &App,
    frame: &mut Frame<'_>,
    details: Option<&winc_editor::git::log::Details>,
    (x, value_x, mut y, width): (f32, f32, f32, f32),
    area: Rect,
    hits: &mut Vec<(Rect, LogTarget)>,
) -> f32 {
    let p = &*app.palette;
    let size = app.fonts.ui_small;
    let row = Rect::new(x, y, width, 22.0);
    let label = t!("git-log-details-branches");
    ui_text_small(frame, app, x, row, label, p.text_dim, area);
    let start = value_x;
    let Some(branches) = details.and_then(|d| d.branches.as_ref()) else {
        let text = t!("git-log-details-branches-loading");
        ui_text_small(frame, app, start, row, text, p.text_dim, area);
        return y + 22.0;
    };
    if branches.is_empty() {
        let text = t!("git-log-details-branches-none");
        ui_text_small(frame, app, start, row, text, p.text_muted, area);
        return y + 22.0;
    }
    let expanded =
        details.is_some_and(|d| app.git.log.branches_expanded.as_deref() == Some(d.oid.as_str()));
    let local = |name: &str| (app.git.branches.iter()).any(|b| !b.remote && b.name == name);
    let gap = frame.measure(Font::ui(size), "  ");
    let (mut bx, mut line) = (start, 1);
    let mut overflowed = false;
    for (i, name) in branches.iter().enumerate() {
        let w = frame.measure(Font::ui(size), name);
        if bx > start && bx + w > x + width {
            // 未展开且最后一行放不下：剩下的收成可点击的「等另外 N 个」。
            if !expanded && line == BRANCH_LINES {
                let more = t!("git-log-details-branches-more", count = branches.len() - i);
                let row = Rect::new(x, y, width, 22.0);
                let hovered = app.pointer.hover == Hover::Log(LogTarget::ToggleBranches);
                let end = ui_text_small(frame, app, bx, row, &more, link(p, hovered), area);
                let hit = Rect::new(bx, y, end - bx, 22.0).intersect(area);
                hits.push((hit, LogTarget::ToggleBranches));
                overflowed = true;
                break;
            }
            (bx, line) = (start, line + 1);
            y += 20.0;
        }
        let row = Rect::new(x, y, width, 22.0);
        let ink = if local(name) {
            p.text_muted
        } else {
            p.text_dim
        };
        let shown = truncate_end(frame, name, size, x + width - bx);
        bx = ui_text_small(frame, app, bx, row, &shown, ink, area) + gap;
    }
    if expanded && line > BRANCH_LINES && !overflowed {
        let collapse = t!("git-log-details-collapse");
        let w = frame.measure(Font::ui(size), collapse);
        if bx > start && bx + w > x + width {
            bx = start;
            y += 20.0;
        }
        let row = Rect::new(x, y, width, 22.0);
        let hovered = app.pointer.hover == Hover::Log(LogTarget::ToggleBranches);
        let end = ui_text_small(frame, app, bx, row, collapse, link(p, hovered), area);
        let hit = Rect::new(bx, y, end - bx, 22.0).intersect(area);
        hits.push((hit, LogTarget::ToggleBranches));
    }
    y + 22.0
}

/// 绘制比较两个版本时旧、新两行（提交号或分支名，后面是说明），返回其下的位置。
fn draw_compare_versions(
    app: &App,
    frame: &mut Frame<'_>,
    view: &LogView,
    compare: &winc_editor::git::log::Compare,
    (x, mut y, width): (f32, f32, f32),
    area: Rect,
) -> f32 {
    let p = &*app.palette;
    let sides = [
        (t!("git-compare-old"), &compare.from, &compare.from_name),
        (t!("git-compare-new"), &compare.to, &compare.to_name),
    ];
    for (label, rev, name) in sides {
        let row = Rect::new(x, y, width, 22.0);
        let end = ui_text_small(frame, app, x, row, label, p.text_dim, area) + 10.0;
        let commit = view.commits.iter().find(|c| rev_matches(c, rev));
        // 输入的分支名或标签名代替解析出的提交号显示。
        let shown = name.as_deref().unwrap_or(rev);
        let is_oid = matches!(shown.len(), 40 | 64) && shown.bytes().all(|b| b.is_ascii_hexdigit());
        let end = if is_oid {
            mono(app, frame, (end, row), short(shown), p.accent, area)
        } else {
            let badge = Badge {
                prefix: None,
                text: shown.to_owned(),
                fill: p.accent.alpha(p.accent.a * 0.16),
                ink: p.accent,
                prefix_ink: p.accent,
                mark: None,
                label_index: None,
                truncated: false,
            };
            draw_badge(app, frame, (end, row), &badge, area).right()
        };
        if let Some(commit) = commit {
            // 放不下的从末尾截短，不把半个字切在栏的右边缘。
            let clip = Rect::new(x, y, width, 22.0).intersect(area);
            let room = (x + width - end - 8.0).max(0.0);
            let subject = truncate_end(frame, &commit.subject, app.fonts.ui_small, room);
            ui_text_small(frame, app, end + 8.0, row, &subject, p.text_muted, clip);
        }
        y += 24.0;
    }
    y
}

/// 绘制分支比较的「甲 相对 乙」和右端的「交换两方」，返回其下的位置。看的是甲自分叉以来的
/// 改动；另一方的名称可以点击更换。
///
/// 名称写全：一行放不下时「相对 乙」换到下一行，单个名称仍放不下时在徽章内折行。
fn draw_branch_sides(
    app: &App,
    frame: &mut Frame<'_>,
    sides: &winc_editor::git::log::BranchSides,
    (x, y, width): (f32, f32, f32),
    area: Rect,
    hits: &mut Vec<(Rect, LogTarget)>,
) -> f32 {
    /// 徽章中一行文字的高度（逻辑像素）。
    const LINE: f32 = 18.0;
    let p = &*app.palette;
    let font = app.fonts.ui_small;
    let swap = Rect::new(x + width - 22.0, y, 22.0, 22.0);
    let against = t!("git-compare-against");
    // 另一方的徽章另有下拉箭头的位置。
    let named = [sides.reversed, !sides.reversed].map(|other| {
        let name = if other { &sides.label } else { &sides.current };
        (name, other, if other { 28.0 } else { 12.0 })
    });
    let names: f32 = (named.iter())
        .map(|(name, _, pad)| frame.measure(Font::ui(font), name) + pad)
        .sum();
    let one_line = names + frame.measure(Font::ui(font), against) + 16.0 <= swap.x - 8.0 - x;
    let (mut at, mut top, mut bottom) = (x, y, y);
    for (i, (name, other, pad)) in named.into_iter().enumerate() {
        if i == 1 {
            if !one_line {
                (at, top) = (x, bottom + 2.0);
            }
            let row = Rect::new(x, top, width, 22.0);
            at = ui_text_small(frame, app, at, row, against, p.text_dim, area) + 8.0;
        }
        // 与「交换两方」同一行时止于它的左侧。
        let right = if top == y { swap.x - 8.0 } else { x + width };
        let lines = wrap(frame, font, name, (right - at - pad).max(0.0));
        let widest = (lines.iter())
            .map(|line| frame.measure(Font::ui(font), line))
            .fold(0.0, f32::max);
        let pill = Rect::new(at, top + 2.0, widest + pad, LINE * lines.len() as f32);
        let hovered = other && app.pointer.hover == Hover::Log(LogTarget::CompareTarget);
        let fill = p
            .accent
            .alpha(p.accent.a * if hovered { 0.28 } else { 0.16 });
        frame.rect_clipped(pill, 4.0, fill, area);
        for (n, line) in lines.iter().enumerate() {
            let row = Rect::new(at, pill.y + LINE * n as f32, pill.w, LINE);
            ui_text_small(frame, app, at + 6.0, row, line, p.accent, area);
        }
        if other {
            let chevron = (pill.right() - 10.0, pill.y + pill.h / 2.0);
            icons::chevron(frame, chevron, 6.0, Direction::Down, p.accent, area);
            hits.push((pill.intersect(area), LogTarget::CompareTarget));
        }
        (at, bottom) = (pill.right() + 8.0, pill.bottom());
    }
    let hovered = app.pointer.hover == Hover::Log(LogTarget::CompareSwap);
    draw_button(frame, p, swap, area, hovered, false);
    icons::swap(frame, center(swap), p.text_muted, area);
    hits.push((swap.intersect(area), LogTarget::CompareSwap));
    bottom + 4.0
}

/// 绘制比较时的详情：比较两个版本时是旧、新两边，分支比较时是两方和分叉点；下面是改了的文件。
///
/// 返回内容底部的位置（逻辑像素）。
fn draw_compare(
    app: &App,
    frame: &mut Frame<'_>,
    view: &LogView,
    compare: &winc_editor::git::log::Compare,
    area: Rect,
    in_header: bool,
    (hits, long_files): (&mut Vec<(Rect, LogTarget)>, &mut Vec<usize>),
) -> f32 {
    let p = &*app.palette;
    let x = area.x + PAD;
    let width = area.w - 2.0 * PAD;
    let mut y = area.y + LOG_LIST_PAD - drawn_scroll(view.details_scroll);
    if !in_header {
        draw_compare_header(
            app,
            frame,
            compare,
            Rect::new(area.x, y, area.w, 24.0),
            area,
            hits,
        );
        y += 28.0;
    }
    match &compare.branches {
        Some(sides) => {
            y = draw_branch_sides(app, frame, sides, (x, y, width), area, hits);
            let row = Rect::new(x, y, width, 22.0);
            let forked = t!("git-compare-forked", commit = short(&compare.from));
            ui_text_small(frame, app, x, row, &forked, p.text_dim, area);
            y += 22.0;
            y += 6.0;
            frame.rect_clipped(Rect::new(x, y, width, 1.0), 0.0, p.separator, area);
            y += 10.0;
        }
        None if compare.commits.is_some() => {}
        None => {
            y = draw_compare_versions(app, frame, view, compare, (x, y, width), area);
            y += 6.0;
            frame.rect_clipped(Rect::new(x, y, width, 1.0), 0.0, p.separator, area);
            y += 10.0;
        }
    }
    if let Some(error) = &compare.error {
        let row = Rect::new(x, y, width, 22.0);
        ui_text_small(frame, app, x, row, error, p.warning, area);
        return y + 22.0;
    }
    match &compare.files {
        Some(files) if files.is_empty() => {
            let row = Rect::new(x, y, width, 22.0);
            // 分支比较只看一方的改动：它没有改动时两个版本仍可以不同。
            let note = match compare.branches {
                Some(_) => t!("git-compare-branches-unchanged"),
                None => t!("git-compare-no-differences"),
            };
            ui_text_small(frame, app, x, row, note, p.text_dim, area);
            y + 22.0
        }
        Some(files) => draw_files(
            app,
            frame,
            files,
            (x, y, width),
            area,
            (hits, long_files),
            app.log_details_shown_file(view),
        ),
        None if app.log_quiet() => y,
        None => {
            let row = Rect::new(x, y, width, 22.0);
            ui_text_small(
                frame,
                app,
                x,
                row,
                t!("git-compare-comparing"),
                p.text_dim,
                area,
            );
            y + 22.0
        }
    }
}

/// 新选的提交的详情还没取齐、又刚开始取（`log_quiet`）时继续显示上一个提交和它的详情。
fn held_details<'a>(
    app: &App,
    view: &'a LogView,
    selected: &Commit,
) -> Option<(&'a Commit, &'a winc_editor::git::log::Details)> {
    let current = view.details.as_ref().filter(|d| d.matches(selected));
    let ready = current.is_some_and(|d| d.files.is_some() || d.error.is_some());
    view.previous
        .as_ref()
        .filter(|_| !ready && app.log_quiet())
        .and_then(|d| Some((view.commits.iter().find(|c| d.matches(c))?, d)))
}

/// 详情一栏这一帧画的是哪个提交：比较两个版本时、没选中时为 `None`。
///
/// 返回值与上一帧不同时，详情内容淡入。
pub(super) fn shown_oid(app: &App, view: &LogView) -> Option<String> {
    if view.compare.is_some() {
        return None;
    }
    let selected = view.selected.and_then(|i| view.commits.get(i))?;
    let commit = held_details(app, view, selected).map_or(selected, |(c, _)| c);
    Some(commit.oid.clone())
}

/// 在详情里画一行可以选中复制的字，记进 `runs`（`App::log_text_at` 按它找字）。
///
/// 这一行有选中的部分时先铺上选区的底色（与编辑区的选区同一个颜色）。坐标是逻辑像素，
/// 返回字的右端 x。`text` 是（这一行的字，段号，段内起点，见 [`TextRun`]），`style` 是
/// （字号，颜色，是不是上一行折下来的，截短时完整的原文）。
type LinkSpan<'a> = (
    &'a str,
    std::ops::Range<usize>,
    &'a [std::ops::Range<usize>],
    &'a mut Vec<(Rect, String)>,
);

#[allow(clippy::too_many_arguments)]
fn selectable(
    app: &App,
    frame: &mut Frame<'_>,
    runs: &mut Vec<TextRun>,
    (x, row): (f32, Rect),
    (text, block, start): (&str, usize, usize),
    (size, color, soft, full): (f32, Color, bool, Option<&str>),
    link: Option<LinkSpan<'_>>,
    clip: Rect,
) -> f32 {
    let mut edges = Vec::with_capacity(text.len());
    let (mut right, mut buf) = (x, [0u8; 4]);
    for c in text.chars() {
        right += frame.measure(Font::ui(size), c.encode_utf8(&mut buf));
        edges.push(right);
    }
    let run = TextRun {
        row,
        x,
        text: text.to_owned(),
        edges,
        full: full.map(str::to_owned),
        soft,
        block,
        start,
    };
    if let Some((from, to)) = app.log_selected_chars(&run) {
        let left = if from == 0 { x } else { run.edges[from - 1] };
        let band = Rect::new(left, row.y + 1.0, run.edges[to - 1] - left, row.h - 2.0);
        frame.rect_clipped(band, 2.0, app.palette.selection, clip);
    }
    runs.push(run);
    if let Some((paragraph, slice, urls, out)) = link
        && !urls.is_empty()
    {
        return draw_text_with_links(
            frame, app, size, x, row, clip, paragraph, slice, urls, color, out,
        );
    }
    if size == app.fonts.ui {
        ui_text(frame, app, x, row, text, color, clip)
    } else {
        ui_text_small(frame, app, x, row, text, color, clip)
    }
}

/// 提交 `commit` 是不是版本 `rev`：提交号相同，或者 `rev` 是指着它的分支、标签、`HEAD`。
pub(super) fn rev_matches(commit: &Commit, rev: &str) -> bool {
    commit.oid == rev
        || commit.refs.iter().any(|r| match r {
            Ref::Head(name) | Ref::Branch(name) | Ref::Remote(name) | Ref::Tag(name) => name == rev,
            Ref::Detached => rev == "HEAD",
        })
        || (rev == "HEAD" && commit.refs.iter().any(|r| matches!(r, Ref::Head(_))))
}
