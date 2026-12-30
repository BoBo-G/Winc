//! 插件显示自己页面的请求 `winc/showPage`。

use super::editor::Failure;
use super::messages::{Reason, Request};
use super::*;
use crate::app::Focus;
use crate::app::terminal::Dock;

const SHOW_PAGE: &str = "winc/showPage";

/// 读取 `winc/showPage` 的参数。
pub(super) fn show_page(params: &Json) -> Result<Request, Reason> {
    let page = params
        .get("page")
        .and_then(Json::as_str)
        .filter(|page| !page.is_empty())
        .ok_or(BAD_PAGE)?;
    let focus = messages::optional_bool(params, SHOW_PAGE, "focus")?.unwrap_or(false);
    Ok(Request::ShowPage {
        page: page.to_owned(),
        focus,
    })
}

/// 页面不存在，或须由文件打开。
const BAD_PAGE: Reason = Reason::BadParams {
    method: SHOW_PAGE,
    field: "page",
};

impl CodePage {
    /// 页面显示之后，原先在 `focus` 的键盘焦点是否仍在看得见的位置。
    fn leaves_visible(&self, focus: Focus) -> bool {
        match focus {
            Focus::Tree | Focus::TreeFilter | Focus::Outline | Focus::SectionPage(_) => {
                !self.sidebar
            }
            Focus::GlobalQuery
            | Focus::GlobalReplace
            | Focus::GlobalInclude
            | Focus::GlobalExclude
            | Focus::Results
            | Focus::CommitMessage
            | Focus::CommitList
            | Focus::SidebarPage => !self.sidebar && !self.section,
            Focus::PanelPage => !self.panel,
            Focus::Terminal
            | Focus::TerminalFind
            | Focus::DockPage
            | Focus::SearchDock
            | Focus::GitPanel => !self.dock,
            Focus::Editor | Focus::Search | Focus::Replace => {
                self.sidebar || self.section || self.panel || self.dock
            }
            _ => false,
        }
    }
}

impl App {
    /// 显示插件 `plugin` 自己的页面 `name`，已打开时切换过去。`focus` 为假时键盘焦点留在原处，
    /// 原处被页面换下时才交给页面。
    ///
    /// 每次用户操作只允许显示一次，显示页面不算作新的用户操作。
    pub(super) fn code_show_page(
        &mut self,
        plugin: &str,
        name: &str,
        focus: bool,
        received: Instant,
    ) -> Result<Json, (i32, String)> {
        let failed = |failure: Failure| (failure.code(), failure.text());
        let page = self
            .contributions()
            .and_then(|all| all.code.get(plugin))
            .and_then(|code| code.pages.iter().find(|page| page.id == name))
            .filter(|page| page.opens.is_empty() && page.preview.is_none())
            .cloned()
            .ok_or_else(|| failed(Failure::Params(BAD_PAGE)))?;
        if self.page_covered()
            || self.code_prompt_open()
            || page.sidebar && self.plugin_view_of(plugin, name).is_none()
        {
            return Err(failed(Failure::PageDenied));
        }
        if self.ime_awaiting_commit() {
            return Err(failed(Failure::Composing));
        }
        self.code_require_interaction(plugin, SHOW_PAGE, received)?;

        let field = (self.focus == Focus::PageField)
            .then(|| {
                let doc = self.plugins.as_ref()?.pages.typing?;
                Some((doc, self.plugin_page(doc)?.focus.clone()?))
            })
            .flatten();
        let before = match &field {
            Some((doc, _)) => self.page_home_focus(*doc),
            None => self.focus,
        };
        let grant = self
            .code_process_mut(plugin)
            .and_then(|process| process.edit_grant.take());
        if page.panel {
            self.show_plugin_panel_page(plugin, name);
        } else {
            self.open_code_page(plugin, name);
        }
        if let Some(process) = self.code_process_mut(plugin) {
            process.interaction = None;
            process.edit_grant = grant;
        }
        let open = (self.plugins.as_ref())
            .is_some_and(|p| (p.pages.iter()).any(|p| p.plugin == plugin && p.page == name));
        if !open {
            return Err(failed(Failure::Busy));
        }
        let covered = page.dock && self.terminal.dock(Dock::Primary).maximized;
        if !focus && !covered && page.leaves_visible(before) {
            match field {
                Some((doc, id)) => self.focus_page_field(doc, id),
                None => self.set_focus(before),
            }
        }
        self.request_redraw();
        Ok(Json::Null)
    }

    pub(in crate::app) fn plugin_view_of(&self, plugin: &str, page: &str) -> Option<u32> {
        self.plugins.as_ref()?.pages.view_of(plugin, page)
    }
}
