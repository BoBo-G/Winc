//! 提交和回滚：先保存要提交的文件、请用户确认回滚，在后台运行 git 并收下结果。

mod push;

use std::sync::PoisonError;

use winc_editor::git::{Change, CommitOptions, Git};
use winc_i18n::t;

use super::picks::{PartialFile, discarded_content};
use super::*;
use crate::app::NoticeKind;
use crate::app::git::branch::Then;
use crate::app::git::diffs::may_share_name;
use crate::app::lifecycle::notice::NoticeAction;
pub(crate) use push::{PUSH_PREVIEW, PushIntent, PushSource, SyncState};

/// 回滚的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RollbackTo {
    /// `HEAD`：放弃暂存区和工作区中的更改。
    Head,
    /// 暂存区：只放弃工作区中的更改。
    Index,
}

/// 提交成功后按钮显示「✓ 已提交」的时长（取自调参）。
///
/// 短于状态栏提示的显示时长，足以让用户确认提交已完成。
pub(in crate::app) const COMMITTED_SHOWN: Duration = Duration::from_millis(1600);

/// 只在当前仓库的提交状态中有效，切换仓库时与提交状态一起清空。
pub(super) struct CommitTargets {
    head: Option<Head>,
    own: bool,
    others: Vec<(PathBuf, Option<Head>)>,
    scope: Option<CommitScope>,
}

impl App {
    /// 提交并推送：可以提交时用提示框询问，写明提交多少文件、推到哪个分支；不能提交时由提交的入口
    /// 说明原因。
    pub(in crate::app) fn confirm_commit_and_push(&mut self) {
        self.confirm_commit_then(false);
    }

    /// 提交并同步：可以提交时用提示框询问，写明提交多少文件、在哪个分支上同步；不能提交时由提交的
    /// 入口说明原因。
    pub(in crate::app) fn confirm_commit_and_sync(&mut self) {
        self.confirm_commit_then(true);
    }

    /// 是否有分支操作正在进行，此时在状态栏说明。推送、同步和并入历史提交要等它结束才能开始，因此
    /// 需要这些后续操作的提交不开始。
    pub(super) fn commit_follow_up_blocked(&mut self) -> bool {
        let blocked = self.git.branch.running.is_some();
        if blocked {
            self.flash(t!("git-op-busy"));
        }
        blocked
    }

    /// 「提交并推送」（`sync` 为假）或「提交并同步」的询问。
    fn confirm_commit_then(&mut self, sync: bool) {
        if self.git.commit.pending() || self.commit_follow_up_blocked() {
            return;
        }
        let Some(status) = self.git.status.as_ref() else {
            return;
        };
        if let Some(reason) = self.commit_blocker(status) {
            if self.git.commit.message_unwritten() {
                self.set_focus(Focus::CommitMessage);
            }
            self.flash(reason);
            return;
        }
        let branch = match &status.head {
            Some(Head::Branch(name)) => Some(name.as_str()),
            _ => None,
        };
        let targets = self.commit_targets(status);
        let count = targets.scope.map(|scope| match scope {
            CommitScope::Staged(count) | CommitScope::All(count) => count,
            CommitScope::StagedIn { files, .. } => files,
            CommitScope::Nothing => 0,
        });
        // 说明里写明了要暂存全部更改时，确认以后不再另行询问。
        let stages = branch.is_some() && matches!(targets.scope, Some(CommitScope::All(_)));
        // 其他仓库只推送、不拉取。提示和实际提交核对同一组仓库。
        let others = self.other_commit_names_for(targets.others.iter().map(|(root, _)| root));
        let names = others.join(t!("common-list-separator"));
        let only_others = !targets.own;
        let sync = sync && !only_others;
        let detail = match (count, branch) {
            (Some(count), _) if only_others => {
                t!(
                    "git-commit-push-only-others",
                    count = count,
                    names = names.as_str()
                )
            }
            (Some(count), Some(branch)) => {
                let count = if others.is_empty() {
                    count
                } else {
                    self.git.commit.current_commit_count(status)
                };
                match (stages, sync) {
                    (false, false) => t!(
                        "git-commit-push-confirm-scope",
                        count = count,
                        branch = branch
                    ),
                    (false, true) => t!(
                        "git-commit-sync-confirm-scope",
                        count = count,
                        branch = branch
                    ),
                    (true, false) => t!(
                        "git-commit-push-confirm-all",
                        count = count,
                        branch = branch
                    ),
                    (true, true) => t!(
                        "git-commit-sync-confirm-all",
                        count = count,
                        branch = branch
                    ),
                }
            }
            _ if sync => t!("git-commit-sync-confirm-detail").to_owned(),
            _ => t!("git-commit-push-confirm-detail").to_owned(),
        };
        // 一并提交的其他仓库也会推送出去：写明是哪几个。
        let detail = match others.is_empty() || only_others {
            true => detail,
            false => {
                let extra = t!(
                    "git-commit-push-others",
                    count = others.len(),
                    names = names
                );
                format!("{detail}\n{extra}")
            }
        };
        let (message, button) = match sync {
            false => (
                t!("git-commit-push-confirm"),
                t!("git-commit-push-confirm-button"),
            ),
            true => (
                t!("git-commit-sync-confirm"),
                t!("git-commit-sync-confirm-button"),
            ),
        };
        let buttons = vec![
            AlertButton::new(button),
            AlertButton::cancel(t!("common-cancel")),
        ];
        if self.show_alert(message, &detail, buttons, None, |choice, _| {
            Some(UserEvent::GitCommitPushConfirmed(choice == 0))
        }) {
            let commit = &mut self.git.commit;
            commit.targets = Some(targets);
            commit.sync_after = sync;
            if stages {
                commit.stage_all = StageAll::Agreed;
            }
        }
    }

    pub(in crate::app) fn commit_push_confirmed(&mut self, ok: bool) {
        if !ok || self.commit_follow_up_blocked() {
            self.git.commit.cancel_commit_attempt();
            return;
        }
        self.git.commit.push_after = self.git.commit.into.is_none();
        self.git_commit_resumed();
    }

    fn commit_targets(&self, status: &Status) -> CommitTargets {
        let mut others = Vec::new();
        let counts = self.count_other_commits(|root, other| {
            others.push((root.to_path_buf(), other.head.clone()));
        });
        CommitTargets {
            head: status.head.clone(),
            own: others.is_empty() || self.git.commit.current_commit_count(status) > 0,
            others,
            scope: self.commit_scope_for(status, counts),
        }
    }

    /// 最终以实际要交给 Git 的仓库为准，不能在确认之后追加刚刚读到的仓库。
    pub(super) fn commit_targets_changed<'a>(
        &mut self,
        own: bool,
        others: impl Iterator<Item = &'a Path>,
    ) -> bool {
        let changed = self.git.commit.targets.take().is_none_or(|expected| {
            expected.own != own
                || !others.eq(expected.others.iter().map(|(root, _)| root.as_path()))
        });
        if changed {
            self.flash(t!("git-commit-target-changed"));
        }
        changed
    }

    /// 开始一次普通提交，不改写正在进行或等待中的提交意图。
    pub(in crate::app) fn git_commit(&mut self) {
        if self.git.commit.pending()
            || (self.git.commit.into.is_some() && self.commit_follow_up_blocked())
        {
            return;
        }
        let Some(status) = self.git.status.as_ref() else {
            return;
        };
        self.git.commit.cancel_commit_attempt();
        self.git.commit.targets = Some(self.commit_targets(status));
        self.try_commit();
    }

    /// 开始或继续进行提交（暂存写完、整理或检查做完之后），「提交以后推送」的意图保留；
    /// 提交没有开始、也没有在等待时放弃该意图。
    pub(super) fn git_commit_resumed(&mut self) {
        let (Some(targets), Some(status)) = (&self.git.commit.targets, &self.git.status) else {
            self.git.commit.cancel_commit_attempt();
            return;
        };
        // 确认或等待期间有仓库改变，须在保存、格式化或写入暂存区之前停止。
        let current = self.commit_targets(status);
        if current.own != targets.own
            || current.others != targets.others
            || (targets.own && current.head != targets.head)
            || (matches!(current.scope, Some(CommitScope::All(_)))
                && !matches!(targets.scope, Some(CommitScope::All(_))))
        {
            self.git.commit.cancel_commit_attempt();
            self.flash(t!("git-commit-target-changed"));
            return;
        }
        self.try_commit();
    }

    fn try_commit(&mut self) {
        self.commit_attempt();
        if !self.git.commit.pending() {
            self.git.commit.cancel_commit_attempt();
        }
    }

    /// [`App::git_commit`] 的一次尝试：返回时提交已在后台进行、在等暂存写完，或没有开始。
    fn commit_attempt(&mut self) {
        if self.git.commit.busy {
            return;
        }
        // 暂存的操作尚未写完：写完后再提交，提交的才是界面上显示的内容。
        if self.git.commit.staging_active() || self.git.commit.other_staging_active() {
            self.git.commit.commit_queued = true;
            return;
        }
        if self.ask_unmarked() || self.stage_all_first() {
            return;
        }
        // 提交前先格式化、再检查新增的 TODO：都在后台进行，做完再随后提交（见
        // `App::reformatted`、`App::todo_checked`）。
        if self.reformat_first() || self.check_todo_first() {
            return;
        }
        let Some(status) = self.git.status.as_ref() else {
            return;
        };
        let rebasing = status.operation == Some(Operation::Rebase);
        if self.git.commit.message_unwritten() && !rebasing {
            self.flash(t!("git-commit-message-required"));
            self.set_focus(Focus::CommitMessage);
            return;
        }
        let message = self.git.commit.commit_message().to_owned();
        if !self.git.commit.staging() {
            return self.git_commit_picked(message, rebasing);
        }
        let amend = self.git.commit.amend;
        let scope = CommitScope::of(status);
        // 修改上次提交、合并或变基暂停时只动当前仓库。
        let held = amend || status.operation.is_some();
        let others = self.other_commit_roots();
        let conflicted: Vec<PathBuf> = (status.entries.iter())
            .filter(|e| e.conflicted())
            .map(|e| e.path.clone())
            .collect();
        let own = held || !conflicted.is_empty() || matches!(scope, CommitScope::Staged(_));
        if !own && others.is_empty() {
            self.flash(t!("git-commit-nothing-staged"));
            return;
        }
        if self.commit_targets_changed(own, others.iter().map(PathBuf::as_path)) {
            return;
        }
        // 冲突的文件先保存：下面检查的是磁盘上的内容。
        if !self.save_dirty_documents(&conflicted) {
            return;
        }
        // 仍有冲突标记的文件不能提交，否则 `git add` 将其视为已解决，标记和两侧内容会一并进入
        // 提交；这里读取刚保存的本机磁盘内容，使编辑器刚移除标记、状态尚未刷新时的结果也正确。
        // 远端仓库的冲突标记改在后台线程检查（见 `picks::refuse_unresolved`）。
        let unresolved = (conflicted.iter())
            .filter(|path| {
                !winc_backend::is_remote(path) && winc_editor::git::merge::file_has_conflicts(path)
            })
            .count();
        if unresolved > 0 {
            self.flash(t!("git-commit-unresolved-conflicts", count = unresolved));
            return;
        }
        // 变基停下来时：解决了的文件标记为已解决，继续变基（git 用原来的提交信息）。
        if rebasing {
            self.git_operate(t!("git-op-continue-rebase").to_owned(), move |git, root| {
                super::picks::stage_resolved(git, root, &conflicted)?;
                git.continue_operation(root, Operation::Rebase)
            });
            return;
        }
        let others = others.into_iter().map(|root| (root, Vec::new())).collect();
        self.submit_commits(
            message,
            own.then_some(conflicted),
            others,
            |git, root, (message, options), conflicts| {
                super::picks::stage_resolved(git, root, conflicts)?;
                git.commit_with(root, message, options)
            },
        );
    }

    /// 暂存区和勾选式只在各仓库的写入方式上有区别。当前仓库优先，失败时说明已经写入的仓库。
    pub(super) fn submit_commits<T: Send + 'static>(
        &mut self,
        message: String,
        own: Option<T>,
        others: Vec<(PathBuf, T)>,
        write: impl Fn(&Git, &Path, (&str, CommitOptions), &T) -> Result<String, String>
        + Send
        + 'static,
    ) {
        let Some(current) = self.git.root.clone() else {
            return;
        };
        let committed: Vec<_> = others.iter().map(|(path, _)| path.clone()).collect();
        self.git.commit.others_left = self.others_left(&committed);
        self.git.commit.committed_with = committed;
        let shared = self.commit_shares_draft();
        let commit = &mut self.git.commit;
        let plans: Vec<_> = own
            .map(|plan| (current.clone(), plan))
            .into_iter()
            .chain(others)
            .map(|(root, plan)| {
                let options = CommitOptions {
                    amend: commit.amend && root == current,
                    sign_off: self.state.sign_off_repos.contains(&root),
                    no_verify: commit.no_verify,
                };
                (root, plan, options)
            })
            .collect();
        let sender = commit.results.0.clone();
        let pushes = commit.push_after;
        let view_id = commit.view_id;
        commit.busy = true;
        commit.stage_all = StageAll::Unasked;
        commit.unmarked_agreed.clear();
        self.run_git_job(move |git, root| {
            let result = git.and_then(|git| {
                let mut completed = Vec::new();
                let mut first = None;
                for (repo, plan, options) in &plans {
                    // 嵌套仓库被移除后 git 会沿目录向上查找，不能让父仓库接收本次写入。
                    let result = if winc_editor::git::is_repository(repo) {
                        write(git, repo, (&message, *options), plan)
                    } else {
                        Err(t!("git-not-a-repository").to_owned())
                    };
                    let oid = result.map_err(|error| {
                        let name = winc_editor::display_name(repo);
                        if completed.is_empty() {
                            return if repo == root {
                                error
                            } else {
                                format!("{name}: {error}")
                            };
                        }
                        let done = completed.join(t!("common-list-separator"));
                        t!(
                            "git-commit-partial",
                            done = done,
                            name = name,
                            error = error
                        )
                    })?;
                    first.get_or_insert_with(|| (repo.clone(), oid));
                    completed.push(winc_editor::display_name(repo).into_owned());
                }
                first.ok_or_else(|| t!("git-commit-target-changed").to_owned())
            });
            let _ = sender.send(Outcome::Committed {
                result,
                message,
                root: root.to_owned(),
                view_id,
                shared,
                pushes,
            });
        });
    }

    /// 保存 `paths` 里在编辑器中开着、还没保存的文档，返回是否全部保存成功。
    ///
    /// 有一个保存失败就停下；失败的原因保存时已经说明了。
    pub(in crate::app) fn save_dirty_documents(&mut self, paths: &[PathBuf]) -> bool {
        for path in paths {
            let dirty = self
                .open_doc_at(path)
                .filter(|d| d.is_dirty())
                .map(|d| d.id);
            if let Some(id) = dirty
                && !self.write_document(id, None, true)
            {
                return false;
            }
        }
        true
    }

    /// 确认后中止进行中的合并、变基等操作。
    ///
    /// 中止会丢弃已部分解决的冲突，因此须先确认。
    pub(super) fn confirm_abort(&mut self) {
        let Some(operation) = self.git.status.as_ref().and_then(|s| s.operation) else {
            return;
        };
        let label = operation.label();
        let message = t!("git-abort-confirm", operation = label);
        if self.window.handle.is_some() {
            let detail = t!("git-abort-confirm-detail");
            let button = t!("git-abort-confirm-button", operation = label);
            self.show_confirm(&message, detail, &button, move |ok| {
                ok.then_some(UserEvent::GitAbort)
            });
            return;
        }
        // 没有窗口（测试中）时直接中止。
        self.run_branch_command(crate::app::input::context_menu::MenuCommand::GitAbort);
    }

    /// 确认后跳过变基、拣选等操作停着的这个提交。
    ///
    /// 跳过会丢弃这个提交的更改和为它解决到一半的冲突，因此须先确认。
    pub(super) fn confirm_skip(&mut self) {
        let operation = self.git.status.as_ref().and_then(|s| s.operation);
        if operation.is_none_or(|operation| operation == Operation::Merge) {
            return;
        }
        if self.window.handle.is_some() {
            let message = t!("git-skip-confirm");
            let detail = t!("git-skip-confirm-detail");
            let button = t!("git-skip-confirm-button");
            self.show_confirm(message, detail, button, move |ok| {
                ok.then_some(UserEvent::GitSkip)
            });
            return;
        }
        // 没有窗口（测试中）时直接跳过。
        self.run_branch_command(crate::app::input::context_menu::MenuCommand::GitSkip);
    }

    /// 确认后回滚组 `group` 的全部文件（暂存区视图中回滚到暂存区，见
    /// [`App::confirm_commit_rollback`]）。
    pub(super) fn ask_rollback(&mut self, group: CommitGroup) {
        let Some(status) = self.git.status.as_ref() else {
            return;
        };
        let root = self.git.root.as_deref();
        let paths: Vec<PathBuf> = status
            .entries
            .iter()
            .filter(|e| self.git.commit.group_holds(root, group, e))
            .map(|e| e.path.clone())
            .collect();
        if !paths.is_empty() {
            self.confirm_commit_rollback(paths);
        }
    }

    /// 读取仓库 `root` 的状态：当前仓库读 `GitState::status`，其他仓库读最近一次读到的状态；
    /// 还没有读到时返回 `None`。
    pub(in crate::app) fn status_in<R>(
        &self,
        root: &Path,
        read: impl FnOnce(&Status) -> R,
    ) -> Option<R> {
        if self.git.root.as_deref() == Some(root) {
            return self.git.status.as_ref().map(read);
        }
        let summaries = (self.git.summaries.lock()).unwrap_or_else(PoisonError::into_inner);
        summaries.get(root).map(read)
    }

    /// 确认后回滚 `paths`：都在第一项所在的仓库中，可以不是当前仓库。
    ///
    /// 暂存区视图中回滚到暂存区，略过没有未暂存更改的文件；只选了冲突的文件时回滚到 `HEAD`，冲突的
    /// 文件在暂存区中没有可还原的版本。勾选式下回滚到 `HEAD`。
    pub(in crate::app) fn confirm_commit_rollback(&mut self, paths: Vec<PathBuf>) {
        if !self.git.commit.staging() {
            self.confirm_rollback(paths);
            return;
        }
        let Some((root, _)) = paths.first().and_then(|path| self.repo_of(path)) else {
            return;
        };
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        let pick = |status: &Status| {
            let paths_where = |keep: fn(&Entry) -> bool| -> Vec<PathBuf> {
                (status.entries.iter())
                    .filter(|e| keep(e) && wanted.contains(&e.path))
                    .map(|e| e.path.clone())
                    .collect()
            };
            let unstaged = paths_where(|e| e.unstaged.is_some() && !e.conflicted());
            (unstaged, paths_where(Entry::conflicted))
        };
        let (unstaged, conflicts) = self.status_in(&root, pick).unwrap_or_default();
        if unstaged.is_empty() && !conflicts.is_empty() {
            self.confirm_rollback(conflicts);
            return;
        }
        if unstaged.is_empty() {
            self.flash(t!("git-rollback-nothing-unstaged"));
            return;
        }
        self.confirm_rollback_to(unstaged, RollbackTo::Index);
    }

    /// 确认后把 `paths` 回滚到 `HEAD`。
    fn confirm_rollback(&mut self, paths: Vec<PathBuf>) {
        self.confirm_rollback_to(paths, RollbackTo::Head);
    }

    /// 确认后把 `paths` 回滚到 `to`。
    fn confirm_rollback_to(&mut self, paths: Vec<PathBuf>, to: RollbackTo) {
        let message = rollback_message(&paths);
        if self.window.handle.is_some() {
            // 远端主机上没有废纸篓：未跟踪的文件直接删除。
            let remote = paths.iter().any(|path| winc_backend::is_remote(path));
            let detail = match (to, remote) {
                (RollbackTo::Head, false) => t!("git-rollback-confirm-detail"),
                (RollbackTo::Head, true) => t!("git-rollback-confirm-detail-remote"),
                (RollbackTo::Index, false) => t!("git-rollback-confirm-detail-index"),
                (RollbackTo::Index, true) => t!("git-rollback-confirm-detail-index-remote"),
            };
            let button = t!("git-rollback-confirm-button");
            self.show_confirm(&message, detail, button, move |ok| {
                ok.then(|| UserEvent::GitRollback(paths.clone(), to))
            });
            return;
        }
        // 没有窗口（测试中）时直接回滚。
        self.git_rollback(paths, to);
    }

    /// 确认后放弃变更列表中当前仓库勾上的更改：只勾上一部分改动的文件只放弃勾上的改动。
    pub(super) fn confirm_discard_checked(&mut self) {
        let paths: Vec<PathBuf> = (self.checked_rollback_entries())
            .map(|entry| entry.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.window.handle.is_some() {
            let message = rollback_message(&paths);
            let detail = match paths.iter().any(|path| winc_backend::is_remote(path)) {
                false => t!("git-discard-checked-detail"),
                true => t!("git-discard-checked-detail-remote"),
            };
            let button = t!("git-rollback-confirm-button");
            self.show_confirm(&message, detail, button, move |ok| {
                ok.then(|| UserEvent::GitDiscardChecked(paths.clone()))
            });
            return;
        }
        // 没有窗口（测试中）时直接放弃。
        self.git_discard_checked(paths);
    }

    /// 放弃 `paths` 中仍然勾上的更改：整个勾上的文件回滚到 `HEAD`，只勾上一部分改动的文件只
    /// 放弃勾上的改动（见 [`discarded_content`]）。
    pub(in crate::app) fn git_discard_checked(&mut self, paths: Vec<PathBuf>) {
        if self.git.commit.staging() {
            return;
        }
        let paths: HashSet<PathBuf> = paths.into_iter().collect();
        let (mut whole, mut partial) = (Vec::new(), Vec::new());
        for entry in self.checked_rollback_entries() {
            if !paths.contains(&entry.path) {
                continue;
            }
            let path = entry.path.clone();
            match self.git.commit.picks.file_skips(&path).cloned() {
                None => whole.push(path),
                Some(skipped) => partial.push(PartialFile { path, skipped }),
            }
        }
        self.rollback_files(whole, partial, RollbackTo::Head);
    }

    /// 把 `paths` 回滚到 `to`，未跟踪的文件移到废纸篓。各项都在第一项所在的仓库中，可以不是
    /// 当前仓库。
    ///
    /// 回滚到 `HEAD` 时，新加入版本管理的文件从暂存区移除并移到废纸篓，只登记了路径
    /// （`git add -N`）的文件回滚到哪里都是如此。已打开的文档由目录监视重新读取。
    pub(in crate::app) fn git_rollback(&mut self, paths: Vec<PathBuf>, to: RollbackTo) {
        self.rollback_files(paths, Vec::new(), to);
    }

    /// 同 [`App::git_rollback`]，另外把 `partial` 中的文件改为放弃勾上的改动之后的内容（见
    /// [`discarded_content`]）；`partial` 与 `paths` 在同一个仓库中。这些文件留下的都是勾掉的
    /// 改动，成功后取消勾选。
    fn rollback_files(&mut self, paths: Vec<PathBuf>, partial: Vec<PartialFile>, to: RollbackTo) {
        let first = paths.first().or(partial.first().map(|file| &file.path));
        let Some((root, _)) = first.and_then(|path| self.repo_of(path)) else {
            return;
        };
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        let sort = |status: &Status| {
            let (mut restore, mut submodules, mut added, mut trash) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            // 工作区中已删除的文件，以及其中删除已经暂存、磁盘上可能仍有文件的路径。
            let (mut deleted, mut untracked) = (HashSet::new(), Vec::new());
            for entry in status.entries.iter().filter(|e| wanted.contains(&e.path)) {
                if to == RollbackTo::Index && entry.unstaged.is_none() {
                    continue;
                }
                let gone = entry.unstaged == Some(Change::Deleted);
                if (gone || entry.staged_deletion()) && !entry.is_submodule {
                    deleted.insert(&entry.path);
                    if !gone {
                        untracked.push(entry.path.clone());
                    }
                }
                if entry.untracked() {
                    trash.push(entry.path.clone());
                } else if entry.staged.is_none()
                    && matches!(entry.unstaged, Some(Change::Added | Change::Renamed))
                {
                    // 只登记了路径（`git add -N`）的文件，暂存区中没有它的内容。
                    added.push(entry.path.clone());
                    trash.push(entry.path.clone());
                    if entry.unstaged == Some(Change::Renamed) {
                        restore.extend(entry.from.clone());
                    }
                } else if to == RollbackTo::Index {
                    if entry.is_submodule {
                        submodules.push(entry.path.clone());
                    } else {
                        restore.push(entry.path.clone());
                    }
                } else if entry.staged == Some(Change::Added) {
                    added.push(entry.path.clone());
                    // 已删除的文件原处可能是一个目录，其中的文件没有选中。
                    if !gone {
                        trash.push(entry.path.clone());
                    }
                } else {
                    restore.push(entry.path.clone());
                    restore.extend(entry.from.clone());
                    if entry.is_submodule {
                        submodules.push(entry.path.clone());
                    }
                }
            }
            // 改名前的路径不在 `wanted` 中，与已删除的文件一样可能被其他文件占用。
            let targets = (restore.iter()).filter(|p| deleted.contains(p) || !wanted.contains(p));
            let occupied = occupied_by(status, &wanted, targets.map(PathBuf::as_path).collect());
            (restore, submodules, added, trash, untracked, occupied)
        };
        let Some((mut restore, submodules, added, trash, untracked, occupied)) =
            self.status_in(&root, sort)
        else {
            return;
        };
        if let Some(path) = occupied {
            let name = winc_editor::display_name(&path);
            self.notify(NoticeKind::Error, t!("git-rollback-occupied", name = name));
            return;
        }
        // 先等待正在进行的后台保存完成，避免回滚或移入废纸篓期间旧的保存晚一步把文件重新写出。
        // 远端的保存在按顺序改动远端文件的线程上，回滚经过这个线程之后才开始。
        let remote = winc_backend::is_remote(&root);
        if !remote {
            self.wait_for_saves();
        }
        let current = self.git.root.as_deref() == Some(root.as_path());
        let (count, mut whole) = (paths.len() + partial.len(), paths);
        whole.retain(|_| to == RollbackTo::Head);
        let only_trash =
            restore.is_empty() && submodules.is_empty() && added.is_empty() && partial.is_empty();
        self.git.commit.busy |= current && !only_trash;
        // 未跟踪和新加入的文件在后台移到废纸篓（和文件树的删除同一个入口），远端主机上的直接删除。
        // git 在删完之后执行：工作区里仍有文件时 `git rm --cached` 可能拒绝移除新加入的文件。
        if remote || !trash.is_empty() || !untracked.is_empty() {
            let changes = Some([trash.as_slice(), &untracked].concat());
            let (mut trash, to_trash) = (trash, self.trash);
            let remove = move || {
                trash.retain(|path| !crate::system::is_gone(path));
                // 只取消了跟踪的文件仍在磁盘上，恢复时会被覆盖，先一并移走。
                let found = winc_backend::fs::symlink_metadata_many(&untracked);
                let files = (untracked.into_iter().zip(found))
                    .filter(|(_, found)| found.as_ref().is_ok_and(|m| !m.is_dir()));
                trash.extend(files.map(|(path, _)| path));
                trash.sort();
                trash.dedup();
                crate::system::trash_many(trash, to_trash)
            };
            self.file_work_in_background(changes, remove, move |app, results| {
                let failed: Vec<_> = (results.into_iter())
                    .filter_map(|(path, result)| result.err().map(|e| (path, e)))
                    .collect();
                app.notify_delete_failed(&failed, |name, error| {
                    t!("git-rollback-file-failed", name = name, error = error)
                });
                whole.retain(|path| failed.iter().all(|(kept, _)| kept != path));
                // 没能移走的文件留在原处，不恢复会覆盖它们的文件。
                restore.retain(|path| {
                    (failed.iter())
                        .all(|(kept, _)| !kept.starts_with(path) && !path.starts_with(kept))
                });
                app.rollback_in_git(root, to, restore, submodules, added, partial, count, whole);
            });
        } else {
            self.rollback_in_git(root, to, restore, submodules, added, partial, count, whole);
        }
    }

    /// 在仓库 `root` 中把 `restore` 回滚到 `to`，把 `added` 从暂存区移除，把 `partial` 改为放弃
    /// 勾上的改动之后的内容（见 [`App::rollback_files`]）。普通文件与子模块分开处理，子模块的
    /// 工作区最后用 `git submodule update` 更新。各项都为空时只提示完成并刷新状态。
    /// `count` 是回滚的文件数，`whole` 是成功后清理勾选和变更列表的文件。
    #[allow(clippy::too_many_arguments)]
    fn rollback_in_git(
        &mut self,
        root: PathBuf,
        to: RollbackTo,
        restore: Vec<PathBuf>,
        submodules: Vec<PathBuf>,
        added: Vec<PathBuf>,
        partial: Vec<PartialFile>,
        count: usize,
        whole: Vec<PathBuf>,
    ) {
        let current = self.git.root.as_deref() == Some(root.as_path());
        if restore.is_empty() && submodules.is_empty() && added.is_empty() && partial.is_empty() {
            self.forget_rolled_back(&root, &whole, &[]);
            self.flash(t!("git-rollback-done", count = count));
            match current {
                true => self.git_refresh(),
                false => self.git_read_summaries(),
            }
            return;
        }
        let sender = self.git.commit.results.0.clone();
        let indent_heuristic = self.editor.diff_indent_heuristic;
        let unchecked: Vec<PathBuf> = partial.iter().map(|file| file.path.clone()).collect();
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            let result = tool.as_ref().map_err(unusable).and_then(|git| {
                match to {
                    RollbackTo::Head => git.rollback(&root, &restore, &added)?,
                    RollbackTo::Index => {
                        git.rollback(&root, &[], &added)?;
                        git.discard_unstaged(&root, &restore)?;
                    }
                }
                git.update_submodules(&root, &submodules)?;
                for file in &partial {
                    let content = discarded_content(git, &root, file, indent_heuristic)?;
                    // 留下的改动只在这个文件里：写入中途失败时不能只剩部分内容。
                    let options = winc_backend::fs::SaveOptions {
                        in_memory: true,
                        ..Default::default()
                    };
                    let write = |out: &mut dyn std::io::Write| out.write_all(&content);
                    winc_backend::fs::save(&file.path, &options, write)
                        .map_err(|e| format!("{}: {e}", winc_editor::display_name(&file.path)))?;
                }
                Ok(count)
            });
            let _ = sender.send(Outcome::RolledBack(result, root, whole, unchecked));
        });
    }

    /// 收下后台交回来的提交、回滚结果和上一次提交的信息。
    pub(in crate::app) fn poll_commit(&mut self) {
        while let Ok(outcome) = self.git.commit.results.1.try_recv() {
            match outcome {
                Outcome::PeekFiles(request, oid, name, files) => {
                    self.peek_files_arrived(request, oid, name, files);
                }
                Outcome::PeekDiff(request, title, view) => {
                    self.peek_diff_arrived(request, title, view);
                }
                Outcome::History(outcome) => self.history_arrived(outcome),
                Outcome::LastMessage(message, root) => {
                    // 等结果的时候用户已经关闭了「修改上一次提交」、换了仓库或改过输入框，就不填。
                    let commit = &mut self.git.commit;
                    if commit.amend
                        && self.git.root.as_deref() == Some(root.as_path())
                        && commit.draft.as_deref() == Some(commit.message.text())
                    {
                        commit.message.set_text(&message);
                        commit.message.set_caret(message.len(), false);
                    }
                }
                Outcome::Committed {
                    result,
                    message,
                    root,
                    view_id,
                    shared,
                    pushes,
                } => {
                    let same_root = self.git.root.as_ref() == Some(&root);
                    let current = same_root && self.git.commit.view_id == view_id;
                    if result.is_ok() {
                        // 单仓和共用草稿可能恰好写了相同的信息。只清掉提交时那份仍未改动的草稿。
                        let shown = shared == self.commit_shares_draft() && (shared || same_root);
                        if !shown {
                            self.git
                                .commit
                                .forget_draft((!shared).then(|| root.clone()), &message);
                        } else if (current || !self.git.commit.busy)
                            && self.git.commit.commit_message() == message
                        {
                            self.git.commit.message.remember();
                            self.git.commit.message.set_text("");
                        }
                    }
                    // 切走后即使又回到同一路径，也不能结束新提交或触发它的推送。
                    if !current {
                        match result {
                            Ok((first, oid)) => {
                                let name = winc_editor::display_name(&first);
                                if pushes {
                                    let text = t!("git-commit-not-pushed-in", name = name);
                                    self.notify(NoticeKind::Warning, text);
                                } else {
                                    self.flash(t!("git-commit-done-in", name = name, oid = oid));
                                }
                            }
                            Err(e) => {
                                let name = winc_editor::display_name(&root);
                                let message = t!("git-commit-failed-in", name = name, error = e);
                                let action = self.git_trust_action(Some(&root));
                                let action = action.unwrap_or(NoticeAction::GitOutput);
                                self.notify_with(NoticeKind::Error, message, action);
                            }
                        }
                        continue;
                    }
                    self.git.commit.busy = false;
                    match result {
                        Ok((first, oid)) => {
                            // 当前仓库参与时总是第一个提交。只提交了其他仓库时，不能推送当前分支。
                            let own = first == root;
                            // 一并提交了的其他仓库：清掉它们的勾选，重读状态。没有一并提交的勾选
                            // 留着，并说明一声。
                            let others = self.git.commit.committed_with.clone();
                            let left = std::mem::take(&mut self.git.commit.others_left);
                            if !others.is_empty() {
                                self.clear_committed_checks();
                                self.git_read_summaries();
                            }
                            self.remember_commit_message(&message);
                            self.git.commit.template_used();
                            // 拣选、还原的其余提交再次中断时，重新填入那次中断的提交信息。
                            self.git.commit.prefilled = None;
                            // 正在生成的信息针对已经提交的改动，不再填入。
                            let generating = std::mem::take(&mut self.git.commit.generating);
                            self.git.commit.generating = generating.carried();
                            let subject = message.lines().next().unwrap_or_default();
                            // 提交期间开始了别的分支操作：后续的推送、并入没有进行，最后说明。
                            let blocked = self.git.branch.running.is_some();
                            // 「提交并推送」「提交并同步」已经确认过，推送、同步不再询问。没有上游
                            // 时同步无从谈起，与推送一样发布到远程。
                            let sync = std::mem::take(&mut self.git.commit.sync_after);
                            let push_after = std::mem::take(&mut self.git.commit.push_after);
                            if push_after {
                                let intent = if own { self.push_intent() } else { None };
                                match intent {
                                    Some(PushIntent::Push) if sync => {
                                        self.run_git_sync_with(others, false)
                                    }
                                    Some(intent) => self.run_push_with(intent, others),
                                    // 当前仓库未参与或没有远程，只推送其他仓库。
                                    None if !others.is_empty() => {
                                        let dir = others[0].clone();
                                        let what = t!("git-op-push").into();
                                        let push = move |git: &Git, _: &Path, declined: &_| {
                                            let failed = push::push_others(git, &others, declined);
                                            match failed.is_empty() {
                                                true => Ok((String::new(), Then::Pushed)),
                                                false => {
                                                    Err(failed.join(t!("common-list-separator")))
                                                }
                                            }
                                        };
                                        self.git_operate_declinable(dir, what, push)
                                    }
                                    None => {}
                                }
                            }
                            // 勾上的都提交了：清理本次提交的路径，其余文件的勾选不变。
                            let committed = std::mem::take(&mut self.git.commit.committed_paths);
                            if !self.git.commit.staging() {
                                if self.git.commit.prune_changelist_paths(&root, &committed) {
                                    self.persist_changelists(&root);
                                }
                                let partial =
                                    std::mem::take(&mut self.git.commit.committed_partial);
                                self.git.commit.picks.committed(&committed, &partial);
                                if own {
                                    self.git.commit.own_head = Some(oid.clone());
                                }
                                self.git.commit.restore_other_checks();
                            } else {
                                self.git.commit.reset_checks();
                            }
                            self.git.commit.amend = false;
                            let folds = self.finish_commit_into(&message);
                            self.git.commit.no_verify = false;
                            // 恢复进入修改上一次提交、并入历史提交之前写的信息。
                            if let Some(draft) = self.git.commit.draft.take()
                                && self.git.commit.message.text().is_empty()
                                && !self.git.commit.unwritten_text(&draft)
                            {
                                self.git.commit.message.set_text(&draft);
                            }
                            if left > 0 {
                                self.notify(
                                    NoticeKind::Warning,
                                    t!("git-commit-others-left", count = left),
                                );
                            } else {
                                self.flash(t!("git-commit-done", oid = &oid, subject = subject));
                            }
                            if blocked && pushes {
                                self.notify(NoticeKind::Warning, t!("git-commit-not-pushed"));
                            } else if blocked && folds {
                                self.notify(NoticeKind::Warning, t!("git-commit-not-folded"));
                            }
                            let short: String = oid.chars().take(7).collect();
                            self.git.commit.committed =
                                Some((short, Instant::now() + COMMITTED_SHOWN));
                        }
                        Err(e) => {
                            self.git.commit.committed_paths.clear();
                            self.git.commit.cancel_commit_attempt();
                            self.git.commit.committed_with.clear();
                            self.git.commit.others_left = 0;
                            let action = self.git_trust_action(Some(&root));
                            let action = action.unwrap_or(NoticeAction::GitOutput);
                            self.notify_with(
                                NoticeKind::Error,
                                t!("git-commit-failed", error = e),
                                action,
                            );
                            // 失败前可能已经提交了其他仓库：重读它们的状态。
                            if self.commit_shows_others() {
                                self.git_read_summaries();
                            }
                        }
                    }
                    self.git_refresh();
                }
                Outcome::Staged(result, root) => self.staging_finished(result, &root),
                Outcome::OtherStaged(result) => self.other_staging_finished(result),
                Outcome::TodoChecked(count, root) => self.todo_checked(count, &root),
                Outcome::Generated(id, result) => self.generated(id, result),
                Outcome::Reformatted(count, failed, tasks, root) => {
                    self.reformatted(count, failed, &tasks, &root);
                }
                Outcome::IndexText(root, path, version, text) => {
                    self.index_text_arrived(&root, path, version, text);
                }
                Outcome::Last(last, root) => {
                    let oid = self.git.status.as_ref().and_then(|s| s.oid.as_ref());
                    if self.git.root.as_deref() == Some(root.as_path())
                        && last.as_ref().map(|l| &l.oid) == oid
                    {
                        self.git.commit.last = last;
                    }
                }
                Outcome::Undone(result, last, root) => {
                    let name = winc_editor::display_name(&root);
                    let here = self.git.root.as_deref() == Some(root.as_path());
                    let tag: String = last.oid.chars().take(7).collect();
                    match result {
                        Ok(()) if here => {
                            if self.git.commit.message_unwritten() {
                                self.git.commit.message.set_text(&last.message);
                                let end = last.message.len();
                                self.git.commit.message.set_caret(end, false);
                            }
                            self.flash(t!("git-undo-commit-done", oid = tag));
                        }
                        Ok(()) => self.flash(t!("git-undo-commit-done-in", name = name, oid = tag)),
                        Err(e) => {
                            self.git.commit.last_for = None;
                            self.notify(NoticeKind::Error, t!("git-undo-commit-failed", error = e));
                        }
                    }
                    if here {
                        self.git_refresh();
                    }
                }
                Outcome::RolledBack(result, root, whole, unchecked) => {
                    if result.is_ok() {
                        self.forget_rolled_back(&root, &whole, &unchecked);
                    }
                    if self.git.root.as_deref() != Some(root.as_path()) {
                        // 另一个仓库：重读该仓库的状态，打开着的文档由目录监视重新读取。
                        self.git_read_summaries();
                        let name = winc_editor::display_name(&root);
                        match result {
                            Ok(count) => {
                                self.flash(t!("git-rollback-done-in", name = name, count = count))
                            }
                            Err(e) => self.notify(
                                NoticeKind::Error,
                                t!("git-rollback-failed-in", name = name, error = e),
                            ),
                        }
                        continue;
                    }
                    self.git.commit.busy = false;
                    match result {
                        Ok(count) => self.flash(t!("git-rollback-done", count = count)),
                        Err(e) => {
                            self.notify(NoticeKind::Error, t!("git-rollback-failed", error = e))
                        }
                    }
                    // 重新读打开着的文档，顺带刷新仓库状态。
                    self.git.summaries_stale = true;
                    self.check_disk();
                }
            }
        }
        self.request_redraw();
    }

    /// 换了仓库：提交视图回到初始的样子（写了一半的信息、「修改上一次提交」、勾选、正在提交都是
    /// 旧仓库的）；列表的显示方式（平铺、收起的分组）保留，旧仓库尚未交回的结果仍然收下。
    pub(in crate::app::git) fn reset_commit_view(&mut self) {
        let old = std::mem::take(&mut self.git.commit);
        self.git.commit.results = old.results;
        self.git.commit.view_id = old.view_id + 1;
        // 查看储藏、提交的请求序号延续下去：此前仓库仍在进行的请求结束时按序号丢弃。
        self.git.commit.peek_request = old.peek_request;
        self.git.commit.flat = old.flat;
        self.git.commit.sort = old.sort;
        self.git.commit.compact = old.compact;
        self.git.commit.staging = old.staging;
        self.git.commit.changelists = old.changelists;
        self.git.commit.seen_tracked = old.seen_tracked;
        self.git.commit.other_checked = old.other_checked;
        self.git.commit.other_skipped = old.other_skipped;
        self.git.commit.other_kept = old.other_kept;
        self.git.commit.other_heads = old.other_heads;
        self.git.commit.other_folds = old.other_folds;
        self.git.commit.other_collapsed_dirs = old.other_collapsed_dirs;
        // 写入其他仓库暂存区的操作按仓库的路径进行，与当前是哪个仓库无关：换仓库时继续做完，
        // 界面上已经按做完的结果显示了。
        self.git.commit.other_stage_queue = old.other_stage_queue;
        self.git.commit.other_stage_running = old.other_stage_running;
        self.git.commit.collapsed = old.collapsed;
        self.git.commit.drafts = old.drafts;
        self.git.commit.generating = old.generating.carried();
        // 保留底部各组的展开状态和高度、卡片和「上一次提交」的显示比例：切换仓库后从原状态过渡。
        self.git.commit.quiet_open = old.quiet_open;
        self.git.commit.stashes = Drawer {
            motion: None,
            ..old.stashes
        };
        self.git.commit.worktrees = Drawer {
            motion: None,
            ..old.worktrees
        };
        self.git.commit.history = old.history.switched();
        self.git.commit.card = old.card;
        self.git.commit.undo = old.undo;
        self.git.commit.undo_drawn = old.undo_drawn;
        self.git.commit.sections_known = old.sections_known;
    }

    /// 在后台对打开的仓库做一件提交视图的事（提交、回滚），做完以 [`UserEvent::GitCommit`] 收
    /// 结果（[`App::spawn_git`]）；找不到 git 时 `work` 收到原因。
    pub(super) fn run_git_job(
        &mut self,
        work: impl FnOnce(Result<&Git, String>, &Path) + Send + 'static,
    ) {
        let Some(root) = self.git.root.clone() else {
            return;
        };
        self.spawn_git(UserEvent::GitCommit, move |tool| {
            work(tool.as_ref().map_err(unusable), &root);
        });
    }

    /// 过滤并返回 `paths` 中在仓库 `root` 内仍处于冲突状态的路径（保持仓库状态顺序）。
    fn filter_conflicted_paths(&self, root: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        self.status_in(root, |status| {
            status
                .entries
                .iter()
                .filter(|e| e.conflicted() && wanted.contains(&e.path))
                .map(|e| e.path.clone())
                .collect()
        })
        .unwrap_or_default()
    }

    /// `paths` 非空且在仓库 `root` 中全部处于冲突状态时返回 `true`。
    pub(in crate::app) fn all_commit_paths_conflicted(
        &self,
        root: &Path,
        paths: &[PathBuf],
    ) -> bool {
        !paths.is_empty() && self.filter_conflicted_paths(root, paths).len() == paths.len()
    }

    /// 查找编辑器中已打开的、对应磁盘路径 `path` 的文档；先以文件名快筛，每个路径至多换算一次规范路径。
    fn open_doc_at(&self, path: &Path) -> Option<&winc_editor::Document> {
        let mut canonical = None;
        self.editor.documents.iter().find(|doc| {
            doc.path.as_deref().is_some_and(|at| {
                may_share_name(path, at)
                    && *canonical.get_or_insert_with(|| self.editor.document_path(path)) == at
            })
        })
    }

    /// 返回冲突文件右键菜单中的解决操作项：采用当前版本、采用传入版本、标记为已解决。
    pub(in crate::app) fn conflict_menu_items(
        &self,
        root: &Path,
        paths: &[PathBuf],
    ) -> Vec<crate::app::input::context_menu::MenuEntry> {
        use crate::app::input::context_menu::{MenuCommand, MenuEntry};
        use winc_editor::git::ConflictSide;
        let can_mark = self.can_mark_conflicts_resolved(root, paths);
        vec![
            MenuEntry::Item(MenuCommand::GitResolveConflict(ConflictSide::Ours), true),
            MenuEntry::Item(MenuCommand::GitResolveConflict(ConflictSide::Theirs), true),
            MenuEntry::Item(MenuCommand::GitMarkResolved, can_mark),
        ]
    }

    /// `paths` 是否已不含可识别的冲突标记、可以直接标记为已解决。
    fn can_mark_conflicts_resolved(&self, root: &Path, paths: &[PathBuf]) -> bool {
        if paths.is_empty() {
            return false;
        }
        let unresolved: HashSet<PathBuf> = self
            .status_in(root, |s| s.unresolved.iter().cloned().collect())
            .unwrap_or_default();
        paths.iter().all(|path| {
            if winc_backend::is_remote(path) {
                return true;
            }
            match self.open_doc_at(path) {
                Some(doc) if doc.is_dirty() => doc.text().rope().is_none_or(|rope| {
                    !doc.shows_text() || winc_editor::git::merge::find_conflicts(rope).is_empty()
                }),
                _ => !unresolved.contains(path),
            }
        })
    }

    /// 确认后将仓库 `root` 中的冲突文件 `paths` 整份采用 `side` 一侧版本并标记为已解决。
    pub(in crate::app) fn confirm_resolve_conflicts(
        &mut self,
        root: PathBuf,
        paths: Vec<PathBuf>,
        side: winc_editor::git::ConflictSide,
    ) {
        use winc_editor::git::ConflictSide;
        let paths = self.filter_conflicted_paths(&root, &paths);
        if paths.is_empty() {
            return;
        }
        if self.window.handle.is_none() {
            self.resolve_conflicts(root, paths, side);
            return;
        }
        let message = match (&paths[..], side) {
            ([one], ConflictSide::Ours) => {
                t!(
                    "git-conflict-resolve-current-one",
                    name = winc_editor::display_name(one)
                )
            }
            (many, ConflictSide::Ours) => {
                t!("git-conflict-resolve-current-many", count = many.len())
            }
            ([one], ConflictSide::Theirs) => {
                t!(
                    "git-conflict-resolve-incoming-one",
                    name = winc_editor::display_name(one)
                )
            }
            (many, ConflictSide::Theirs) => {
                t!("git-conflict-resolve-incoming-many", count = many.len())
            }
        };
        let (rebasing, targets) = self
            .status_in(&root, |s| {
                (s.operation == Some(Operation::Rebase), s.conflict_targets())
            })
            .unwrap_or((false, [None, None]));
        let detail = if rebasing {
            let ours = targets[0].as_deref().unwrap_or("HEAD");
            let theirs = targets[1]
                .as_deref()
                .unwrap_or(t!("git-merge-side-incoming"));
            t!(
                "git-conflict-resolve-detail-rebase",
                ours = ours,
                theirs = theirs
            )
        } else {
            let chosen = match side {
                ConflictSide::Ours => targets[0].as_deref(),
                ConflictSide::Theirs => targets[1].as_deref(),
            };
            match chosen {
                Some(target) => t!("git-conflict-resolve-detail-target", target = target),
                None => t!("git-conflict-resolve-detail").to_owned(),
            }
        };
        let button = match side {
            ConflictSide::Ours => t!("git-conflict-use-current"),
            ConflictSide::Theirs => t!("git-conflict-use-incoming"),
        };
        self.show_confirm(&message, &detail, button, move |ok| {
            ok.then(|| UserEvent::GitResolveConflicts(root.clone(), paths.clone(), side))
        });
    }

    /// 在后台将 `root` 中的冲突文件 `paths` 整份采用 `side` 一侧的版本并标记为已解决。
    pub(in crate::app) fn resolve_conflicts(
        &mut self,
        root: PathBuf,
        paths: Vec<PathBuf>,
        side: winc_editor::git::ConflictSide,
    ) {
        if paths.is_empty() {
            return;
        }
        if !winc_backend::is_remote(&root) {
            self.wait_for_saves();
        }
        let what = match side {
            winc_editor::git::ConflictSide::Ours => {
                t!("git-op-accept-current", count = paths.len())
            }
            winc_editor::git::ConflictSide::Theirs => {
                t!("git-op-accept-incoming", count = paths.len())
            }
        };
        let resolved = self.conflict_documents(&paths);
        self.git_operate_in(root.clone(), what, move |git, dir| {
            let summary = git.resolve_conflicts(dir, &paths, side)?;
            Ok((
                summary,
                crate::app::git::branch::Then::ResolvedConflicts(root, resolved),
            ))
        });
    }

    /// 返回冲突文件 `paths` 中已打开的文档：标识、当前版本和路径。
    fn conflict_documents(&self, paths: &[PathBuf]) -> Vec<(DocumentId, u64, PathBuf)> {
        (paths.iter())
            .filter_map(|path| {
                let doc = self.open_doc_at(path)?;
                Some((doc.id, doc.revision, doc.path.clone()?))
            })
            .collect()
    }

    /// 冲突文件解决完成后，仅同步操作开始时已打开的标签 `docs`（收起冲突三栏、用磁盘新版本替换
    /// 已确认覆盖的未保存缓冲，或关闭/标记因采用删除侧而移除的文件），不触碰任何其他打开的文档。
    /// 操作期间编辑过的文档保留其内容。
    pub(in crate::app::git) fn sync_resolved_conflict_docs(
        &mut self,
        docs: &[(DocumentId, u64, PathBuf)],
    ) {
        let active_panes_doc = self
            .git
            .merge
            .panes
            .as_ref()
            .filter(|p| p.kind == crate::app::git::merge::PanesKind::Conflict)
            .map(|p| p.doc);
        let mut close_panes = false;
        let mut to_take = Vec::new();
        let mut to_close = Vec::new();
        let mut to_mark_deleted = Vec::new();
        for (id, revision, path) in docs {
            let Some(doc) = self.editor.document(*id) else {
                continue;
            };
            if doc.path.as_ref() != Some(path) {
                continue;
            }
            if active_panes_doc == Some(doc.id) {
                close_panes = true;
            }
            if doc.revision != *revision {
                continue;
            }
            let gone = !winc_backend::is_remote(path) && crate::system::is_gone(path);
            if gone {
                if doc.is_dirty() {
                    to_mark_deleted.push(doc.id);
                } else {
                    to_close.push(doc.id);
                }
            } else if doc.is_dirty() {
                to_take.push(doc.id);
            }
        }
        if close_panes {
            self.unfold_merge_conflicts();
            self.git.merge.panes = None;
        }
        if !to_close.is_empty() {
            self.close_documents(&to_close);
        }
        for id in to_mark_deleted {
            if let Some(doc) = self.editor.document_mut(id) {
                doc.set_deleted_on_disk(true);
            }
        }
        for id in to_take {
            self.take_disk_version(id);
        }
    }

    /// 将冲突标记已清除的文件 `paths` 保存并暂存（标记为已解决）；仍有冲突标记时提示并不暂存。
    pub(in crate::app) fn mark_conflicts_resolved(&mut self, root: PathBuf, paths: Vec<PathBuf>) {
        let paths = self.filter_conflicted_paths(&root, &paths);
        if paths.is_empty() || !self.save_dirty_documents(&paths) {
            return;
        }
        let unresolved = paths
            .iter()
            .filter(|p| {
                !winc_backend::is_remote(p) && winc_editor::git::merge::file_has_conflicts(p)
            })
            .count();
        if unresolved > 0 {
            self.flash(t!("git-commit-unresolved-conflicts", count = unresolved));
            return;
        }
        let what = match &paths[..] {
            [one] => t!(
                "git-op-mark-resolved",
                name = winc_editor::display_name(one)
            ),
            many => t!("git-op-mark-resolved-many", count = many.len()),
        };
        let resolved = self.conflict_documents(&paths);
        self.git_operate_in(root.clone(), what, move |git, dir| {
            super::picks::stage_resolved(git, dir, &paths)?;
            Ok((
                String::new(),
                crate::app::git::branch::Then::ResolvedConflicts(root, resolved),
            ))
        });
    }
}

/// 返回回滚会删除的一个未选中的文件：git 恢复 `targets` 中的文件时，直接删除占用这些路径或其上级
/// 目录的未跟踪文件。`wanted` 是选中的路径。
fn occupied_by(
    status: &Status,
    wanted: &HashSet<&PathBuf>,
    targets: HashSet<&Path>,
) -> Option<PathBuf> {
    if targets.is_empty() {
        return None;
    }
    let parents: HashSet<&Path> = (targets.iter())
        .flat_map(|path| path.ancestors().skip(1))
        .collect();
    let untracked = (status.entries.iter().filter(|e| e.untracked())).map(|e| (&e.path, !e.is_dir));
    // 被忽略的路径可能是目录，恢复其中的文件不影响其余内容。
    let others = (status.ignored.iter().chain(&status.nested)).map(|path| (path, false));
    (untracked.chain(others))
        .filter(|(path, _)| !wanted.contains(path))
        .find(|(path, file)| {
            path.ancestors().any(|at| targets.contains(at))
                || (*file && parents.contains(path.as_path()))
        })
        .map(|(path, _)| path.clone())
}

/// 回滚确认框的标题：只有一个文件时写出文件名，否则写出个数。
fn rollback_message(paths: &[PathBuf]) -> String {
    match paths {
        [one] => {
            let name = winc_editor::display_name(one);
            t!("git-rollback-confirm-one", name = name)
        }
        many => t!("git-rollback-confirm-many", count = many.len()),
    }
}

#[cfg(test)]
mod tests;
