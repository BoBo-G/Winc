//! Git 日志中的按钮和条目提示。按钮优先于普通提示，条目让链接等更具体的目标先命中。

use cpui_render::Rect;
use winc_i18n::t;
use winc_keymap::Action;

use crate::app::git::log::{
    BranchRow, LogBranchRow, LogFileRow, LogPill, LogTarget, dirs_open, short,
};
use crate::app::{App, Hover};
use crate::view::git::log::pill_value;

/// 只使用当前布局中仍然可见的目标。
fn hit_rect(app: &App, target: LogTarget) -> Option<Rect> {
    app.hits.log.iter().find(|(_, t)| *t == target).map(|h| h.0)
}

/// 日志工具栏按钮的说明和快捷键。
pub(super) fn button_tip(app: &App, target: LogTarget) -> Option<(Rect, String)> {
    let label = match target {
        LogTarget::Refresh => t!("git-log-refresh"),
        LogTarget::Fetch => t!("menu-git-fetch"),
        LogTarget::CompareWorktree => t!("menu-log-compare-worktree"),
        LogTarget::CherryPick => t!("menu-log-cherry-pick"),
        LogTarget::LocateHead => t!("git-log-locate-head"),
        LogTarget::BranchesToggle => {
            if app.state.log_branches.unwrap_or(true) {
                t!("git-log-hide-branches")
            } else {
                t!("git-log-show-branches")
            }
        }
        LogTarget::DetailsToggle => {
            if app.state.log_details.unwrap_or(true) {
                t!("git-log-hide-details")
            } else {
                t!("git-log-show-details")
            }
        }
        LogTarget::ToggleCommitInfo => {
            if app.log_commit_info_open() {
                t!("git-log-hide-commit-info")
            } else {
                t!("git-log-show-commit-info")
            }
        }
        LogTarget::Columns => t!("git-log-view-options"),
        LogTarget::BranchesExpandAll => t!("git-log-expand-branches"),
        LogTarget::BranchesCollapseAll => t!("git-log-collapse-branches"),
        _ => return None,
    };
    let action = (target == LogTarget::Refresh).then_some(Action::GitRefreshLog);
    Some((hit_rect(app, target)?, winc_layout::with_key(label, action)))
}

/// 筛选项有多个值时逐行列出，超过五项时沿用按钮上的摘要。
fn filter_tip(app: &App, pill: LogPill) -> Option<String> {
    let view = app.log_view()?;
    let values: &[String] = match pill {
        LogPill::Branch => &view.query.branches,
        LogPill::Author => &view.query.authors,
        LogPill::Path => &view.query.paths,
        _ => &[],
    };
    let text = if pill == LogPill::Branch && (1..=5).contains(&view.query.repository_branches.len())
    {
        view.query
            .repository_branches
            .iter()
            .map(|(root, reference)| format!("{reference} · {}", app.log_repository_title(root)))
            .collect::<Vec<_>>()
            .join("\n")
    } else if (2..=5).contains(&values.len()) {
        values
            .iter()
            .map(|s| pill.label(s))
            .collect::<Vec<_>>()
            .join("\n")
    } else if pill == LogPill::Repo && (2..=5).contains(&view.repositories.len()) {
        view.repositories
            .iter()
            .map(|r| app.log_repository_title(r))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        pill_value(app, view, pill)
    };
    Some(text)
}

/// 日志列表、分支面板和提交详情中，鼠标所在条目的完整文字。
pub(super) fn entry_tip(app: &App) -> Option<(Rect, String)> {
    let Hover::Log(target) = app.pointer.hover else {
        return None;
    };
    let commit_at = |i: usize| app.log_view()?.commits.get(i);
    let label = match target {
        LogTarget::Filter(pill) => filter_tip(app, pill)?,
        LogTarget::Avatar(i) => {
            let commit = commit_at(i)?;
            format!("{} <{}>", commit.author, commit.email)
        }
        LogTarget::RefBadge(i, idx) if app.git.log.truncated_badges.contains(&(i, idx)) => {
            let commit = commit_at(i)?;
            let (reference, remote) = *commit.labels().get(idx)?;
            reference.label(remote)
        }
        // 收起的「+N」引用：弹窗未打开时提示全部名称。
        LogTarget::RefsMore(i) => {
            let commit = commit_at(i)?;
            if app
                .git
                .log
                .refs_popover
                .as_ref()
                .is_some_and(|p| p.key.matches(commit))
            {
                return None;
            }
            commit
                .labels()
                .into_iter()
                .map(|(r, remote)| r.label(remote))
                .collect::<Vec<_>>()
                .join("\n")
        }
        LogTarget::StarBranch(i) => {
            let rows = app.log_branch_rows();
            let tip = if app.log_branch_starred(rows.get(i)?) {
                t!("git-branch-unfavorite")
            } else {
                t!("git-branch-favorite")
            };
            tip.to_owned()
        }
        LogTarget::Line(row, line) => {
            let commit = app.log_line_target(row, line).and_then(commit_at);
            match commit {
                Some(c) => t!(
                    "workspace-tip-log-go-to",
                    commit = short(&c.oid),
                    subject = c.subject.as_str()
                ),
                None => t!("workspace-tip-log-target-not-loaded").to_owned(),
            }
        }
        LogTarget::BranchRow(i) if app.git.log.long_branches.contains(&i) => {
            let rows = app.log_branch_rows();
            let row = rows.get(i)?;
            match row {
                LogBranchRow::Repository { root, error, .. } => {
                    error.clone().unwrap_or_else(|| root.display().to_string())
                }
                LogBranchRow::Item { row: item, .. } => match item {
                    BranchRow::Branch { .. } => app.log_branch(row)?.name.clone(),
                    BranchRow::Tag(index) => app.log_refs(row.root()).1.get(*index)?.clone(),
                    BranchRow::Folder { path, .. } => path.clone(),
                    _ => return None,
                },
            }
        }
        LogTarget::File(i) if app.git.log.long_files.contains(&i) => app.log_file_tip(i)?,
        LogTarget::CompareSwap => t!("git-compare-swap").to_owned(),
        LogTarget::CloseCompare => {
            let multi = app
                .log_view()
                .and_then(|v| v.compare.as_ref())
                .is_some_and(|c| c.commits.is_some());
            let label = if multi {
                t!("git-log-hint-exit-multi")
            } else {
                t!("git-log-hint-exit-compare")
            };
            label.to_owned()
        }
        LogTarget::FilesFoldAll => fold_all_tip(&app.log_file_layout()),
        LogTarget::Row(i) => {
            let commit = commit_at(i)?;
            match &commit.repository {
                Some(root) => format!("{}\n{}", commit.subject, root.display()),
                None if app.git.log.clipped == Some(i) => commit.subject.clone(),
                None => return None,
            }
        }
        _ => return None,
    };
    let mut rect = hit_rect(app, target)?;
    if matches!(target, LogTarget::Line(..)) {
        // 线段的命中框很小，提示放在鼠标下方，不按命中框居中。
        let (mx, my) = app.mouse();
        rect = Rect::new(mx, my + 6.0, 0.0, 0.0);
    }
    Some((rect, label))
}

/// 文件列表标题行上「全部折叠」「全部展开」的提示，与按钮当前的作用一致（见
/// [`crate::app::git::log::dirs_open`]）。
pub(in crate::view) fn fold_all_tip(rows: &[LogFileRow]) -> String {
    match dirs_open(rows) {
        Some(true) => t!("menu-commit-collapse-all").to_owned(),
        _ => t!("menu-commit-expand-all").to_owned(),
    }
}
