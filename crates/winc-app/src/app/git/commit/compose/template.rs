//! 提交信息模板（`commit.template`）：提交信息框为空时填入模板，未改动的模板不作为提交信息或草稿。

use super::*;

/// 当前仓库的提交信息模板，以及这一轮提交是否已经填过。
#[derive(Debug, Default)]
pub(in crate::app) struct Template {
    /// 模板的内容（见 [`Git::commit_template`]），没有配置、尚未读到时为 `None`。
    text: Option<String>,
    /// 这一轮提交已经填过模板：用户清空以后不再填，提交成功或换仓库后重新开始。
    shown: bool,
}

impl CommitState {
    /// 记下读到的提交信息模板 `text`。
    pub(in crate::app) fn set_template(&mut self, text: Option<String>) {
        self.template.text = text;
    }

    /// 提交成功：下一次提交信息框为空时重新填入模板。
    pub(in crate::app) fn template_used(&mut self) {
        self.template.shown = false;
    }

    /// 返回要提交的信息，去掉首尾空白。
    pub(in crate::app) fn commit_message(&self) -> &str {
        self.message.text().trim()
    }

    /// 提交信息是否等于没写：只有空白，或者没有改动过模板。
    pub(in crate::app) fn message_unwritten(&self) -> bool {
        self.unwritten_text(self.message.text())
    }

    /// 比较模板时忽略空行和行尾空白。
    pub(in crate::app) fn unwritten_text(&self, text: &str) -> bool {
        text.trim().is_empty()
            || self
                .template
                .text
                .as_deref()
                .is_some_and(|template| content_lines(text).eq(content_lines(template)))
    }
}

impl App {
    /// 提交信息框为空时填入提交信息模板，光标放在开头。
    ///
    /// 这一轮提交填过一次后不再填，用户清空的信息不会被换回模板。修改上一次提交、并入历史提交、
    /// 正在提交，以及合并、变基等操作进行中时不填：这些情况的提交信息另有来源。
    pub(in crate::app::git) fn prefill_commit_template(&mut self) {
        let commit = &mut self.git.commit;
        let Some(text) = commit.template.text.as_deref() else {
            return;
        };
        let operation = self.git.status.as_ref().and_then(|s| s.operation);
        let held = commit.amend || commit.into.is_some() || commit.busy || operation.is_some();
        if held || commit.template.shown || !commit.message.text().trim().is_empty() {
            return;
        }
        commit.template.shown = true;
        commit.message.set_text(text);
        commit.message.set_caret(0, false);
        self.request_redraw();
    }
}

/// 返回非空行，去掉行尾空白。
fn content_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
}
