//! 输入框：找出有焦点的单行输入框，编辑、复制和剪切其中的文字。

use super::*;
use winc_keymap::Action;

impl App {
    /// 返回 `Focus::Prompt` 对应的输入框：文件树中正在输入名字的那一行，或跳转条；都没有时
    /// 返回 `None`。
    fn prompt_field_mut(&mut self) -> Option<&mut TextField> {
        if let Some(entry) = &mut self.panels.name_input {
            return Some(&mut entry.field);
        }

        self.bars.goto_input.as_mut()
    }

    /// 焦点在输入框中时，由输入框执行编辑命令 `action`，返回是否已处理。
    ///
    /// 从菜单栏选取命令与按快捷键的目标相同。终端的输入框沿用终端键位，复制、粘贴键对应终端的
    /// 复制、粘贴命令。
    pub(super) fn run_field_action(&mut self, action: Action) -> bool {
        use Action::*;

        let edits = matches!(
            action,
            Copy | Cut | Paste | TerminalCopy | TerminalPaste | SelectAll | Undo | Redo
        );
        if !edits || self.focused_field().is_none() {
            return false;
        }
        if self.vim_field_action(action) {
            return true;
        }
        match action {
            Copy | TerminalCopy => self.copy_field(false),
            Cut => {
                if self.focus == Focus::ApiField && self.api_editing_readonly() {
                    return true;
                }
                self.copy_field(true);
            }
            Paste | TerminalPaste => {
                if self.focus == Focus::ApiField && self.api_editing_readonly() {
                    return true;
                }
                self.paste();
            }
            SelectAll => self.edit_field(|field| {
                field.select_all();
                false
            }),
            Undo => {
                if self.focus == Focus::ApiField && self.api_editing_readonly() {
                    return true;
                }
                self.edit_field(TextField::undo);
            }
            _ => {
                if self.focus == Focus::ApiField && self.api_editing_readonly() {
                    return true;
                }
                self.edit_field(TextField::redo);
            }
        }
        true
    }

    /// 返回当前持有焦点的输入框；焦点不在输入框上时返回 `None`。
    pub(super) fn focused_field(&mut self) -> Option<&mut TextField> {
        match self.focus {
            Focus::Search => Some(&mut self.bars.find.input),
            Focus::Replace => Some(&mut self.bars.find.replace_input),
            Focus::Prompt => self.prompt_field_mut(),
            Focus::GlobalQuery => Some(&mut self.panels.global.query),
            Focus::CommitMessage => Some(&mut self.git.commit.message),
            Focus::GlobalReplace => Some(&mut self.panels.global.replace),
            Focus::GlobalInclude => Some(&mut self.panels.global.include),
            Focus::GlobalExclude => Some(&mut self.panels.global.exclude),
            Focus::Picker => Some(&mut self.overlays.picker.input),
            Focus::SearchDialog => Some(&mut self.search_dialog.query),
            Focus::SearchMask => Some(&mut self.search_dialog.mask),
            Focus::SearchExclude => Some(&mut self.search_dialog.exclude),
            Focus::Setting => self.settings.editing.as_mut().map(|(_, field)| field),
            Focus::KeySearch => Some(&mut self.settings.keys_query),
            Focus::PluginSearch => Some(&mut self.settings.plugin_query),
            Focus::SettingsSearch => Some(&mut self.settings.search),
            Focus::LogFilter => Some(&mut self.git.log.filter),
            Focus::TreeFilter => self.panels.tree.filter.as_mut(),
            Focus::LogBranchSearch => Some(&mut self.git.log.branch_filter),
            Focus::Dialog => self.overlays.form_dialog.as_mut().map(|d| match d.focus {
                winc_layout::DialogPart::Second => &mut d.second,
                winc_layout::DialogPart::Third => &mut d.third,
                _ => &mut d.name,
            }),
            Focus::PluginInput => self.overlays.plugin_input.as_mut().and_then(|d| {
                let winc_layout::PluginInputPart::Field(index) = d.focus else {
                    return None;
                };
                let field = d.fields.get_mut(index)?;
                field.is_text_input().then_some(&mut field.text)
            }),
            Focus::TerminalFind => self.terminal.find.as_mut().map(|f| &mut f.field),
            Focus::TerminalRename => self.terminal.rename.as_mut().map(|(_, field)| field),
            Focus::TabRename => self.tabs.rename.as_mut().map(|(_, field)| field),
            Focus::ApiField => self.api_focused_field(),
            Focus::PageField => self.focused_page_field().map(|input| &mut input.field),
            Focus::Editor
            | Focus::GitPanel
            | Focus::Tree
            | Focus::Results
            | Focus::SearchDock
            | Focus::Settings
            | Focus::CommitList
            | Focus::Outline
            | Focus::Terminal
            | Focus::SidebarPage
            | Focus::PanelPage
            | Focus::DockPage
            | Focus::SectionPage(_)
            | Focus::Debug => None,
        }
    }

    /// 键入、输入法上屏或粘贴。需要整段校验的输入框先检查原文，避免单行截断或过滤后误写。
    pub(super) fn insert_field_text(&mut self, text: &str) {
        match self.focus {
            Focus::PageField => self.insert_page_field_text(text),
            Focus::Setting if self.editing_stepper() => self.insert_stepper_text(text),
            _ => self.edit_field(|field| field.insert(text)),
        }
    }

    /// 修改当前输入框；`edit` 返回文字是否发生变化，变化时同步依赖该文字的状态。
    pub(super) fn edit_field(&mut self, edit: impl Fn(&mut TextField) -> bool) {
        let Some(field) = self.focused_field() else {
            return;
        };

        let (changed, deferred) = field.edit(&edit);
        if changed {
            match self.focus {
                Focus::Search => {
                    self.bars.search.query = self.bars.find.input.text().to_owned();
                    self.search_changed();
                }
                Focus::Replace => {
                    self.bars.search.replacement = self.bars.find.replace_input.text().to_owned()
                }
                Focus::GlobalQuery | Focus::GlobalInclude | Focus::GlobalExclude => {
                    self.global_changed(false);
                }
                Focus::SearchDialog | Focus::SearchMask | Focus::SearchExclude => {
                    self.search_dialog_changed(false)
                }
                Focus::Picker => self.picker_refresh(),
                Focus::Prompt
                    if self.panels.name_input.is_none()
                        && self.bars.prompt_kind == PromptKind::GoTo =>
                {
                    let input = self.bars.goto_input.as_ref();
                    let target = input.and_then(|f| winc_editor::goto::parse_position(f.text()));
                    self.preview_goto(target);
                }
                Focus::Setting => self.settings.error = None,
                Focus::LogFilter => self.log_filter_changed(),
                Focus::TreeFilter => self.tree_filter_changed(),
                Focus::LogBranchSearch => self.log_branch_search_changed(),
                Focus::TerminalFind => self.terminal_find_changed(),
                Focus::SettingsSearch => self.settings_search_changed(),
                Focus::PluginSearch => self.plugin_search_changed(),
                Focus::Dialog => {
                    if let Some(dialog) = &mut self.overlays.form_dialog {
                        dialog.error = None;
                    }
                    self.suggest_branches();
                    self.refresh_transfer_list();
                    self.refresh_clone_check();
                }
                Focus::PluginInput => self.plugin_input_field_changed(),
                Focus::ApiField => self.on_api_field_changed(),
                Focus::PageField => self.page_field_edited(),
                // 筛选后列表变短，滚动位置回到顶部。
                Focus::KeySearch => {
                    self.settings.scroll = 0.0;
                    self.settings.keys_recorded = false;
                    self.settings.key_spot = None;
                }
                _ => {}
            }
        } else if deferred {
            self.deferred_field_edited();
        }

        self.reset_blink();
        self.request_redraw();
    }

    /// 把 `text` 写入剪贴板并返回是否成功，失败时提示。
    pub(super) fn try_copy_text(&mut self, text: String) -> bool {
        self.set_clipboard_code(text, None, false)
    }

    /// 复制输入框中选中的文字；`cut` 为 `true` 时同时删除选中的文字。
    pub(super) fn copy_field(&mut self, cut: bool) {
        let Some(text) = self
            .focused_field()
            .filter(|f| !f.is_masked())
            .map(|f| f.selected_text().to_owned())
            .filter(|t| !t.is_empty())
        else {
            return;
        };

        if self.try_copy_text(text) && cut {
            self.edit_field(|f| f.delete(Unit::Char, false));
        }
    }
}
