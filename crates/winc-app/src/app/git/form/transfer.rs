//! 推送和拉取对话框的初始目标与提交预览。切换远程或目标分支时，只接收当前目标的读取结果。

use std::sync::{Arc, PoisonError};

use winc_editor::git::TransferPreview;
use winc_layout::DialogPart;

use super::{Direction, FormKind, PushSource, TransferForm, invalid_revision, split_upstream};
use crate::app::editor::find::ref_name_field;
use crate::app::git::commit::{PUSH_PREVIEW, PushIntent};
use crate::app::git::{PushPreview, PushRepoEntry};
use crate::app::{App, UserEvent};

/// 每个提交标题一行，未列出的提交另占一行，读取中或没有提交时保留一行说明。
fn preview_rows(commits: Option<&TransferPreview>) -> usize {
    let Some(commits) = commits else { return 1 };
    let shown = commits.subjects.len();
    (shown + usize::from(commits.total > shown)).max(1)
}

impl App {
    /// 打开推送对话框，列出 `preview` 中会送出的提交。
    ///
    /// 发布时默认推到同名分支。其余推送未能确定目标时（如 `push.default=nothing`）须手动
    /// 填写分支，以免误推到上游。
    pub(in crate::app) fn open_push_dialog(&mut self, preview: PushPreview) {
        if self.overlays.form_dialog.is_some() {
            return;
        }
        let PushPreview {
            intent,
            source,
            commits,
            destination,
            repos,
        } = preview;
        let (branch, tracked) = match &source {
            PushSource::Current(name) | PushSource::Branch(name) => self.tracking(Some(name)),
            PushSource::Head | PushSource::Commit(_) => self.tracking(None),
        };
        let (remote, target) = match (&intent, destination, tracked) {
            (_, Some(destination), _) => destination,
            (PushIntent::Publish(remote), None, _) => (remote.clone(), branch.clone()),
            (_, None, tracked) => (
                tracked.map_or_else(String::new, |(remote, _)| remote),
                String::new(),
            ),
        };
        let direction = Direction::Push(intent);
        self.show_transfer_dialog(
            direction,
            source,
            branch,
            (remote, target),
            Some(commits),
            repos,
        );
    }

    /// 打开拉取对话框：远程和分支先填上游，没有上游时是发布用的远程和同名分支；提交列表随后
    /// 在后台读出。
    pub(in crate::app) fn open_pull_dialog(&mut self) {
        if self.overlays.form_dialog.is_some() {
            return;
        }
        let (branch, tracked) = self.tracking(None);
        let fallback = || {
            let origin = self.git.remotes.iter().find(|r| *r == "origin");
            let remote = (self.git.publish_remote.clone())
                .or_else(|| origin.or(self.git.remotes.first()).cloned());
            (remote.unwrap_or_default(), branch.clone())
        };
        let target = tracked.unwrap_or_else(fallback);
        self.show_transfer_dialog(
            Direction::Pull,
            PushSource::Head,
            branch,
            target,
            None,
            Vec::new(),
        );
        // 「变基」默认按设置的拉取方式勾选，跟随 Git 配置时按仓库的配置。
        let rebase = self.pulls_with_rebase();
        if let Some(dialog) = &mut self.overlays.form_dialog {
            dialog.copy = rebase;
        }
        self.refresh_transfer_list();
    }

    /// 返回本地分支 `name`（`None` 时是当前分支，游离时为 `HEAD`）的名字和它的上游（远程、
    /// 分支）。
    fn tracking(&self, name: Option<&str>) -> (String, Option<(String, String)>) {
        let found = (self.git.branches.iter())
            .find(|b| !b.remote && name.map_or(b.current, |name| b.name == name));
        let branch = found.map_or(name.unwrap_or("HEAD"), |b| b.name.as_str());
        let branch = branch.to_owned();
        let tracked = found
            .and_then(|b| b.upstream.as_deref())
            .and_then(|u| split_upstream(u, &self.git.remotes))
            .map(|(r, b)| (r.to_owned(), b.to_owned()));
        (branch, tracked)
    }

    /// 显示推送或拉取对话框：从 `source` 推送，默认的目标是 `(remote, target)`，`commits` 是
    /// 已按它读到的提交（标题、总数），`None` 时尚未读；键盘焦点在主按钮上，回车即执行。
    fn show_transfer_dialog(
        &mut self,
        direction: Direction,
        source: PushSource,
        branch: String,
        (remote, target): (String, String),
        commits: Option<TransferPreview>,
        repos: Vec<PushRepoEntry>,
    ) {
        self.git.transfer_commits = Arc::default();
        let read_for = match commits {
            Some(_) => (remote.clone(), target.clone()),
            None => Default::default(),
        };
        let mut name = ref_name_field();
        name.set_text(&target);
        name.set_caret(target.len(), false);
        let form = TransferForm {
            direction,
            branch,
            remote: remote.clone(),
            rows: preview_rows(commits.as_ref()),
            commits,
            read_for,
            source,
            repos,
            scroll: 0.0,
            edited: false,
            suggestions: None,
        };
        self.show_form_dialog(
            FormKind::Transfer(Box::new(form)),
            name,
            DialogPart::Confirm,
        );
        if let Some(dialog) = &mut self.overlays.form_dialog {
            dialog.base = Some(remote);
            dialog.copy = false;
            dialog.track = false;
        }
    }

    /// 推送或拉取对话框的目标（远程、分支）改了以后，在后台重读会送出或带来的提交，读到时由
    /// [`App::take_transfer_commits`] 换上；目标没变或分支名无效时不读。
    pub(in crate::app) fn refresh_transfer_list(&mut self) {
        let Some(dialog) = &mut self.overlays.form_dialog else {
            return;
        };
        if dialog.review_target() {
            dialog.track = false;
            dialog.new_window = false;
        }
        let FormKind::Transfer(form) = &mut dialog.kind else {
            return;
        };
        let remote = dialog.base.as_deref().unwrap_or(&form.remote);
        let branch = dialog.name.text().trim();
        if branch.is_empty() || invalid_revision(branch) || form.preview_requested(remote, branch) {
            return;
        }
        let Some(root) = self.git.root.clone() else {
            return;
        };
        let wanted = (remote.to_owned(), branch.to_owned());
        // 每次只接收当前预览，较慢的旧请求不能覆盖新结果。
        form.commits = None;
        self.git.transfer_commits = Arc::default();
        form.read_for = wanted.clone();
        let direction = form.direction.clone();
        let head = form.source.rev();
        let slot = Arc::clone(&self.git.transfer_commits);
        self.spawn_git(UserEvent::GitStatus, move |tool| {
            let (remote, branch) = &wanted;
            let read = tool.ok().map(|git| match &direction {
                Direction::Push(intent) => {
                    let target = PushPreview::outgoing(intent, Some(&wanted));
                    git.outgoing(&root, target, &head, PUSH_PREVIEW)
                }
                Direction::Pull => git.incoming(&root, remote, branch, PUSH_PREVIEW),
            });
            let read = Some(read.and_then(Result::ok).unwrap_or_default());
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = read;
        });
        // 没有事件循环（测试中）时后台的工作已经就地做完：直接取用。
        self.take_transfer_commits();
    }

    /// 收下 [`App::refresh_transfer_list`] 读到的提交；读的不是对话框现在的目标时不用。
    pub(in crate::app) fn take_transfer_commits(&mut self) {
        let read = (self.git.transfer_commits.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(commits) = read else {
            return;
        };
        let dialog = self.overlays.form_dialog.as_mut();
        let Some(FormKind::Transfer(form)) = dialog.map(|d| &mut d.kind) else {
            return;
        };
        form.rows = form.rows.max(preview_rows(Some(&commits)));
        form.commits = Some(commits);
        self.request_redraw();
    }

    /// 推送、拉取对话框的远程菜单里第 `i` 个远程是不是现在选的。
    pub(in crate::app) fn form_remote_chosen(&self, i: usize) -> bool {
        let chosen = (self.overlays.form_dialog.as_ref()).and_then(|d| d.base.as_deref());
        chosen.is_some() && chosen == self.git.remotes.get(i).map(String::as_str)
    }
}
