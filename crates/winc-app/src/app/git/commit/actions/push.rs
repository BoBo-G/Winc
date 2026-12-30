//! 分支同步、推送预览和确认，以及提交后推送多个仓库。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use winc_editor::git::{Branch, Pushed, RejectedPush, Synced};

use super::*;
use crate::app::git::branch::{keep_changes, split_upstream};
use crate::app::git::{PushPreview, PushRepoEntry};

/// 分支行右端同步控件的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncState {
    /// 仓库没有配置远程。
    NoRemote,
    /// 这时不同步：不在分支上、有进行中的操作，或者在修改上一次提交。
    Hidden,
    /// 和上游一致。
    InSync,
    /// 分支还没有上游：发布到远程。
    Publish,
    /// 领先上游 `n` 个提交：推送。
    Push(u32),
    /// 落后上游 `n` 个提交：拉取。
    Pull(u32),
    /// 两边都有新提交：同步。
    Both {
        /// 领先的提交数。
        ahead: u32,
        /// 落后的提交数。
        behind: u32,
    },
}

/// 需要确认的推送（见 [`App::ask_push`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushIntent {
    /// 把还没有上游的分支发布到这个远程，推送到普通分支时设为上游。
    Publish(String),
    /// 把当前分支推送到上游。
    Push,
    /// 同步：拉取上游的新提交，再推送本地的提交。
    Sync,
}

/// 推送的源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushSource {
    /// 读取预览前的 `HEAD`，或游离的头指针。
    Head,
    /// 预览时的当前分支。切换目标后重读预览和实际推送都使用这个分支。
    Current(String),
    /// 本地分支，不必是当前分支。
    Branch(String),
    /// 推送到这个提交为止（完整的提交号），目标是当前分支的上游。
    Commit(String),
}

impl PushSource {
    /// 写在 `git push` 里的源：`HEAD`、`refs/heads/<分支>` 或提交号。
    pub(crate) fn rev(&self) -> String {
        match self {
            PushSource::Head => "HEAD".to_owned(),
            PushSource::Current(name) | PushSource::Branch(name) => format!("refs/heads/{name}"),
            PushSource::Commit(oid) => oid.clone(),
        }
    }
}

/// 推送的确认框里最多列出几个提交的标题：确认框不能滚动，一屏之内读得完；超出的写明个数，
/// 全部提交在「查看提交」打开的日志里。
pub(crate) const PUSH_PREVIEW: usize = 8;

impl App {
    /// 分支和上游的关系决定的同步控件状态。
    pub(crate) fn git_sync_state(&self) -> SyncState {
        let Some(status) = self.git.status.as_ref() else {
            return SyncState::Hidden;
        };
        if self.git.remotes.is_empty() {
            return SyncState::NoRemote;
        }
        let on_branch = matches!(status.head, Some(Head::Branch(_)));
        if !on_branch || status.operation.is_some() || self.git.commit.amend {
            return SyncState::Hidden;
        }
        // 分支列表还没读到时不知道有没有上游。
        if self.git.branches.is_empty() {
            return SyncState::Hidden;
        }
        if !self.has_upstream() {
            return SyncState::Publish;
        }
        match (status.ahead, status.behind) {
            (0, 0) => SyncState::InSync,
            (ahead, 0) => SyncState::Push(ahead),
            (0, behind) => SyncState::Pull(behind),
            (ahead, behind) => SyncState::Both { ahead, behind },
        }
    }

    /// 点击同步控件：有差异时同步，没有上游时发布，其余时候获取远程更新。
    ///
    /// 会推送的发布和同步先确认（[`App::ask_push`]）；只拉取时不确认。
    pub(in crate::app) fn git_sync(&mut self) {
        match self.git_sync_state() {
            SyncState::Publish => self.run_branch_command(MenuCommand::GitPush),
            SyncState::Push(_) | SyncState::Both { .. } => self.ask_push(PushIntent::Sync),
            SyncState::Pull(_) => self.run_git_sync(false),
            SyncState::NoRemote | SyncState::Hidden | SyncState::InSync => {
                self.run_branch_command(MenuCommand::GitFetch);
            }
        }
    }

    /// 在后台同步（[`winc_editor::git::Git::sync`]）；需要强制推送而 `force` 为假时转为询问。
    pub(in crate::app) fn run_git_sync(&mut self, force: bool) {
        self.run_git_sync_with(Vec::new(), force);
    }

    /// 同步当前分支，之后把一并提交了的其他仓库 `others` 推送出去（见 [`push_with_others`]）。
    /// 当前分支需要先确认强制推送时，`others` 不等确认，失败的原因随询问一起交回。
    pub(super) fn run_git_sync_with(&mut self, others: Vec<PathBuf>, force: bool) {
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let rebase = self.pull_mode();
        self.git_operate_declinable(
            root,
            t!("git-op-sync").into(),
            move |git, root, declined| {
                let synced = keep_changes(git, root, t!("git-op-sync"), |git| {
                    git.sync(root, force, rebase)
                });
                let (own, then) = match synced {
                    Ok((Synced::NeedsForce(count), _)) => {
                        let failed = push_others(git, &others, declined);
                        let warning = match failed.is_empty() {
                            true => String::new(),
                            false => {
                                let error = failed.join(t!("common-list-separator"));
                                t!("git-op-failed", what = t!("git-op-push"), error = error)
                            }
                        };
                        return Ok((warning, Then::ConfirmForcePush(count)));
                    }
                    Ok((Synced::Done(summary), then)) => (Ok(summary), then),
                    Err(error) => (Err(error), Then::Nothing),
                };
                match (push_with_others(git, root, own, &others, declined), then) {
                    // 未提交的更改没有恢复到工作区：与推送失败一并说明。
                    (Err(error), Then::Warn(warning)) => {
                        Ok((String::new(), Then::Warn(format!("{warning}\n{error}"))))
                    }
                    (pushed, then) => pushed.map(|summary| (summary, then)),
                }
            },
        );
    }

    /// 发布、推送或同步当前分支前确认目标。关闭 `git.confirmPush` 时直接执行。
    pub(in crate::app) fn ask_push(&mut self, intent: PushIntent) {
        if self.config.git_confirm_push == Some(false) {
            self.run_push_with(intent, Vec::new());
            return;
        }
        self.preview_push(intent, PushSource::Head);
    }

    /// 推送本地分支 `branch`：有上游时推到上游，没有时发布（见 `Git::push_branch`），确认与
    /// [`App::ask_push`] 相同。当前分支与提交视图「⋯」里的「推送」相同。
    pub(in crate::app) fn ask_push_branch(&mut self, branch: Branch) {
        if branch.current {
            self.run_branch_command(MenuCommand::GitPush);
            return;
        }
        let origin = self.git.remotes.iter().find(|r| *r == "origin");
        let Some(remote) = origin.or(self.git.remotes.first()).cloned() else {
            self.notify(NoticeKind::Warning, t!("git-push-no-remote"));
            return;
        };
        let (name, publish) = (branch.name, branch.upstream.is_none());
        if self.config.git_confirm_push == Some(false) {
            let what = t!("git-op-push-branch", name = name.as_str());
            self.git_operate_then(what, move |git, root| {
                git.push_branch(root, &name, publish)
                    .map(|summary| (summary, Then::Pushed))
            });
            return;
        }
        // 发布的远程按该分支的配置在后台选出；读不出时按 `origin` 或第一个远程确认。
        let intent = match publish {
            true => PushIntent::Publish(remote),
            false => PushIntent::Push,
        };
        self.preview_push(intent, PushSource::Branch(name));
    }

    /// 「推送到…」：不论 `git.confirmPush`，都打开推送对话框选远程和目标分支。
    pub(in crate::app) fn push_to(&mut self) {
        if let Some(intent) = self.push_intent() {
            self.preview_push(intent, PushSource::Head);
        }
    }

    /// 在后台读出 `intent` 会送出的提交，读到以后确认（[`App::take_push_preview`]）。
    ///
    /// 多仓库工作区推送当前分支时，一并读出工作区内全部可推送仓库（含当前仓库）的待推提交，
    /// 供「推送提交」对话框统一勾选与批量推送。
    fn preview_push(&mut self, intent: PushIntent, source: PushSource) {
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let all_roots: Vec<(usize, PathBuf)> = if source == PushSource::Head
            && intent != PushIntent::Sync
            && self.git.repositories.len() >= 2
        {
            self.git.repositories.iter().cloned().enumerate().collect()
        } else {
            Vec::new()
        };
        self.git.push_preview = Arc::default();
        let slot = Arc::clone(&self.git.push_preview);
        self.spawn_git(UserEvent::GitStatus, move |tool| {
            let preview = tool
                .ok()
                .map(|git| {
                    let mut preview =
                        PushPreview::read(&git, &root, intent.clone(), source.clone())
                            .unwrap_or_else(|_| PushPreview::empty(intent.clone(), source.clone()));
                    if !all_roots.is_empty() {
                        let mut repos: Vec<PushRepoEntry> = all_roots
                            .iter()
                            .filter_map(|(i, repo)| PushRepoEntry::read(&git, repo, *i))
                            .collect();
                        if repos.len() >= 2 {
                            // 有待推提交或待发布的仓库排在前面，已是最新排在后面（保持同组内原有顺序）。
                            repos.sort_by_key(|repo| !repo.checked);
                            preview.repos = repos;
                        }
                    }
                    preview
                })
                .unwrap_or_else(|| PushPreview::empty(intent, source));
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(preview);
        });
        // 没有事件循环（测试中）时后台的工作已经就地做完：直接取用。
        self.take_push_preview();
    }

    /// 推送和发布允许编辑目标，使用表单。同步使用固定的上游，提示框只列出待推送的提交。
    pub(in crate::app) fn take_push_preview(&mut self) {
        let preview = (self.git.push_preview.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(preview) = preview else {
            return;
        };
        if preview.intent != PushIntent::Sync {
            self.open_push_dialog(preview);
            return;
        }
        let (subjects, total) = (preview.commits.subjects, preview.commits.total);
        let (message, mut detail, button) = self.sync_prompt();
        for subject in &subjects {
            detail.push_str("\n· ");
            detail.push_str(subject);
        }
        if total > subjects.len() {
            let more = total - subjects.len();
            detail.push('\n');
            detail.push_str(&t!("git-push-confirm-more", count = more));
        }
        let buttons = vec![
            AlertButton::new(&button),
            AlertButton::new(t!("git-push-confirm-review")),
            AlertButton::cancel(t!("common-cancel")),
        ];
        let asked = Some((t!("common-dont-ask"), false));
        self.show_alert(
            &message,
            &detail,
            buttons,
            asked,
            |choice, never| match choice {
                0 => Some(UserEvent::GitSyncConfirmed(never)),
                1 => Some(UserEvent::GitShowLog),
                _ => None,
            },
        );
    }

    fn remember_push_confirmation(&mut self, never: bool) {
        if never {
            self.config.git_confirm_push = Some(false);
            self.save_config();
        }
    }

    /// 同步确认框的目标不可编辑，直接按原定操作执行。
    pub(in crate::app) fn sync_confirmed(&mut self, never: bool) {
        self.remember_push_confirmation(never);
        self.run_git_sync(false);
    }

    /// 按对话框中确认的远程和完整目标推送。即使仓库配置在预览后改变，也不能重新选择目标。
    /// `expected` 是本次强制推送的租约，后续推送不沿用。
    pub(in crate::app) fn submit_push(
        &mut self,
        (source, remote, target): (PushSource, String, String),
        publish: bool,
        (tags, never): (bool, bool),
        expected: Option<String>,
    ) {
        self.remember_push_confirmation(never);
        let what = match &source {
            PushSource::Branch(name) => t!("git-op-push-branch", name = name.as_str()),
            _ => t!("git-op-push").into(),
        };
        self.git_operate_then(what, move |git, root| {
            if !publish
                && expected.is_none()
                && let PushSource::Current(branch) = &source
            {
                return push_current(git, root, branch, Some((&remote, &target, tags)));
            }
            git.push_to(
                root,
                (&source.rev(), &remote, &target),
                tags,
                publish,
                expected.as_deref(),
            )
            .map(|summary| (summary, Then::Pushed))
        });
    }

    fn current_local_branch(&self) -> Option<&Branch> {
        self.git.branches.iter().find(|b| b.current && !b.remote)
    }

    /// 多仓库「推送提交」对话框按了主按钮：依次推送所有勾选的仓库，单个失败不中断其余仓库。
    pub(in crate::app) fn submit_push_repos(
        &mut self,
        repos: Vec<PushRepoEntry>,
        tags: bool,
        forced: bool,
    ) {
        if repos.is_empty() {
            return;
        }
        self.git_operate_then(t!("git-op-push").into(), move |git, _| {
            let mut failed = Vec::new();
            for repo in repos {
                let expected = forced.then_some(repo.commits.expected.as_deref()).flatten();
                if let Err(error) = git.push_to(
                    &repo.root,
                    (
                        &PushSource::Branch(repo.branch).rev(),
                        &repo.remote,
                        &repo.target,
                    ),
                    tags,
                    repo.publish,
                    expected,
                ) {
                    failed.push(format!("{}: {error}", repo.name));
                }
            }
            if !failed.is_empty() {
                let failed = failed.join(t!("common-list-separator"));
                return Err(t!("git-push-others-failed", failed = failed));
            }
            Ok((String::new(), Then::Pushed))
        });
    }

    /// 拉取对话框按了主按钮：从 `remote` 的分支 `branch` 拉取到当前分支，`rebase` 为真时变基。
    pub(in crate::app) fn submit_pull(&mut self, (remote, branch): (String, String), rebase: bool) {
        let what = match rebase {
            true => t!("git-op-pull-rebase"),
            false => t!("git-op-pull"),
        };
        self.git_operate_then(what.into(), move |git, root| {
            keep_changes(git, root, what, |git| {
                git.pull_from(root, &remote, &branch, rebase)
            })
        });
    }

    /// 同步的确认框内容：（标题，说明，确认按钮的文字）。
    fn sync_prompt(&self) -> (String, String, String) {
        let upstream = self
            .current_local_branch()
            .and_then(|b| b.upstream.as_deref())
            .unwrap_or("");
        let (ahead, behind) = (self.git.status.as_ref()).map_or((0, 0), |s| (s.ahead, s.behind));
        // 拉取的来源写远程的地址；取不到地址时写远程名。
        let remote = split_upstream(upstream, &self.git.remotes).map_or(upstream, |(r, _)| r);
        let source = (self.git.remote_list.iter())
            .find(|r| r.name == remote)
            .map_or(remote, |r| r.url.as_str());
        // 推送的去向不是上游时另外写明。
        let detail = match (self.git.push_target.as_deref()).filter(|&to| to != upstream) {
            Some(to) => t!(
                "git-push-confirm-sync-detail-to",
                ahead = ahead,
                behind = behind,
                target = source,
                destination = to
            ),
            None => t!(
                "git-push-confirm-sync-detail",
                ahead = ahead,
                behind = behind,
                target = source
            ),
        };
        (
            t!("git-push-confirm-sync", upstream = upstream),
            detail,
            t!("git-push-confirm-sync-button").to_owned(),
        )
    }

    /// 按 `intent` 推送当前分支，之后把一并提交了的其他仓库 `others` 推送出去（见
    /// [`push_with_others`]）。
    pub(super) fn run_push_with(&mut self, intent: PushIntent, others: Vec<PathBuf>) {
        let remote = match intent {
            PushIntent::Publish(remote) => Some(remote),
            PushIntent::Push => None,
            PushIntent::Sync => return self.run_git_sync_with(others, false),
        };
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let branch = self.current_local_branch().map(|b| b.name.clone());
        self.git_operate_declinable(
            root,
            t!("git-op-push").into(),
            move |git, root, declined| {
                if remote.is_none()
                    && others.is_empty()
                    && let Some(branch) = branch
                {
                    return push_current(git, root, &branch, None);
                }
                let own = match remote {
                    Some(remote) => git.publish(root, &remote),
                    None => git.push(root, true),
                };
                push_with_others(git, root, own, &others, declined)
                    .map(|summary| (summary, Then::Pushed))
            },
        );
    }

    /// 推送被拒绝后询问拉取方式。取消或无法弹窗时仍显示原来的推送错误。
    pub(in crate::app) fn choose_pull_mode(&mut self, push: Arc<RejectedPush>, error: String) {
        let buttons = vec![
            AlertButton::new(t!("git-push-rejected-rebase")),
            AlertButton::new(t!("git-push-rejected-merge")),
            AlertButton::cancel(t!("common-cancel")),
        ];
        let message = t!("git-op-failed", what = t!("git-op-push"), error = error);
        let canceled = message.clone();
        if !self.present_alert(
            &t!("git-push-rejected", count = push.behind),
            t!("git-push-rejected-detail"),
            buttons,
            None,
            move |choice, _| {
                Some(match choice {
                    0 | 1 => UserEvent::GitPullAndPush(Arc::clone(&push), choice == 0),
                    _ => UserEvent::GitPushCanceled(canceled.clone()),
                })
            },
        ) {
            self.notify_with(NoticeKind::Error, message, NoticeAction::GitOutput);
        }
    }

    /// 只重试被拒绝的推送，保留拉取时未提交的更改。
    pub(in crate::app) fn pull_and_push(&mut self, push: Arc<RejectedPush>, rebase: bool) {
        self.git_operate_then(t!("git-op-sync").into(), move |git, root| {
            keep_changes(git, root, t!("git-op-sync"), |git| {
                git.retry_push(root, &push, rebase)
            })
        });
    }

    /// 提示没有推送成功的其他仓库，`warning` 为空时不提示。
    pub(in crate::app::git) fn warn_unpushed(&mut self, warning: String) {
        if !warning.is_empty() {
            self.notify(NoticeKind::Warning, warning);
        }
    }

    /// 同步需要强制推送：用提示框询问，确认后才替换上游的 `count` 个提交。`warning` 说明没有推送
    /// 成功的其他仓库，不为空时先提示。
    pub(in crate::app) fn confirm_force_push(&mut self, count: usize, warning: String) {
        self.warn_unpushed(warning);
        let branch = self
            .current_local_branch()
            .map_or("HEAD", |b| b.name.as_str());
        let message = t!("git-force-push-confirm", branch = branch);
        let detail = t!("git-force-push-confirm-detail", count = count);
        let button = t!("git-force-push-confirm-button");
        self.show_confirm(&message, &detail, button, |ok| {
            ok.then_some(UserEvent::GitForcePush)
        });
    }
}

/// 单仓库推送当前分支时，非快进拒绝交给用户选择拉取方式。
fn push_current(
    git: &Git,
    root: &Path,
    branch: &str,
    selected: Option<(&str, &str, bool)>,
) -> Result<(String, Then), String> {
    match git.push_current(root, branch, selected)? {
        Pushed::Done(summary) => Ok((summary, Then::Pushed)),
        Pushed::Rejected(error, push) => Ok((error, Then::ChoosePull(push))),
    }
}

/// 「提交并推送」「提交并同步」时把一并提交了的其他仓库 `others` 的当前分支依次推到各自的
/// 上游，没有上游时发布。只推送、不拉取。一个仓库失败不影响其余的，返回失败的仓库及原因，由用户
/// 到那些仓库同步。
///
/// 推送以后清除取消输入的标记 `declined`：结果按仓库逐个说明，不以「已取消」代替。
pub(super) fn push_others(git: &Git, others: &[PathBuf], declined: &AtomicBool) -> Vec<String> {
    let mut failed = Vec::new();
    for other in others {
        let tracked = crate::app::git::repo_has_upstream(git, other);
        if let Err(error) = git.push(other, tracked) {
            failed.push(format!("{}: {error}", winc_editor::display_name(other)));
        }
    }
    declined.store(false, Ordering::Relaxed);
    failed
}

/// 当前仓库 `root` 的推送以 `own` 结束之后推送其他仓库（见 [`push_others`]），返回合在一起的
/// 结果：当前仓库失败时其他仓库仍然推送，说明中写明每个失败的仓库。用户在推送当前仓库时取消了
/// 输入（`declined`）则不再推送其他仓库。
fn push_with_others(
    git: &Git,
    root: &Path,
    own: Result<String, String>,
    others: &[PathBuf],
    declined: &AtomicBool,
) -> Result<String, String> {
    if others.is_empty() || (own.is_err() && declined.load(Ordering::Relaxed)) {
        return own;
    }
    let mut failed = push_others(git, others, declined);
    let separator = t!("common-list-separator");
    match own {
        Ok(summary) if failed.is_empty() => Ok(summary),
        Ok(_) => Err(t!(
            "git-push-others-failed",
            failed = failed.join(separator)
        )),
        Err(error) => {
            failed.insert(0, format!("{}: {error}", winc_editor::display_name(root)));
            Err(failed.join(separator))
        }
    }
}
