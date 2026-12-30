//! 插件读取和改写提交信息框的请求：`winc/getCommitMessage` 与 `winc/setCommitMessage`。

use super::messages::{Reason, Request};
use super::*;

/// `winc/setCommitMessage` 的文字的字节数上限（64 KiB）。
pub(super) const MAX_MESSAGE: usize = 64 << 10;

const GET: &str = "winc/getCommitMessage";
const SET: &str = "winc/setCommitMessage";

/// 读取 `winc/getCommitMessage` 的参数。
pub(super) fn get(_: &Json) -> Result<Request, Reason> {
    Ok(Request::CommitMessage(None))
}

/// 读取 `winc/setCommitMessage` 的参数。
pub(super) fn set(params: &Json) -> Result<Request, Reason> {
    let message = (params.get("message").and_then(Json::as_str))
        .filter(|message| message.len() <= MAX_MESSAGE)
        .ok_or(Reason::BadParams {
            method: SET,
            field: "message",
        })?;
    Ok(Request::CommitMessage(Some(message.to_owned())))
}

impl App {
    /// 处理插件 `plugin` 的请求：`message` 为 `None` 时读取提交信息框，否则换掉其中的文字（可以
    /// 撤销），并显示提交视图。
    ///
    /// 两者都只在用户操作插件之后的短时间内有效，读取不用掉这次操作，可以接着改写。没有打开
    /// 仓库时读到 `null`。没有仓库、有对话框或用户正在用输入法时不改写。
    pub(super) fn code_commit_message(
        &mut self,
        plugin: &str,
        message: Option<String>,
        received: Instant,
    ) -> Result<Json, (i32, String)> {
        let repository = self.git.root.is_some();
        let Some(message) = message else {
            let recent = self
                .code_process_mut(plugin)
                .is_some_and(|process| process.has_interaction(received));
            if !recent {
                return Err(editor::no_interaction(GET));
            }
            let text = self.git.commit.message.text();
            let text = repository.then(|| Json::String(text.to_owned()));
            return Ok(Json::object([("message", text.unwrap_or(Json::Null))]));
        };
        let applied = repository
            && !self.page_covered()
            && !self.code_prompt_open()
            && !self.ime_awaiting_commit();
        if applied {
            self.code_require_interaction(plugin, SET, received)?;
            self.git.commit.message.set_text(&message);
            self.git.commit.message.move_to_edge(true, false);
            self.show_commit();
        }
        Ok(Json::object([("applied", Json::Bool(applied))]))
    }
}
