//! 按右键点击位置确定菜单目标，并更新选区。

use super::*;

impl App {
    /// 处理右键点击（macOS 上也包括 `⌃` 单击）：点在标签上弹出标签菜单，点在文件树里弹出
    /// 文件树菜单，点在编辑区里弹出编辑区菜单。
    ///
    /// 文件树中点中的那一行先被选中，点在空白处表示根目录。其他位置没有菜单。对话框、设置浮层或
    /// 快速打开面板打开时不处理，点在卡片、补全列表等遮挡下方的部件上时也不处理。
    pub(in crate::app) fn context_click(&mut self, x: f32, y: f32) {
        // 审阅三栏：右键在哪一栏，菜单里就只给那一栏的「逐行追溯」；其他位置一律清掉。
        self.git.merge.menu_part = self.merge_review_part_at(x, y);
        if self.overlays.has_dialog() {
            return;
        }
        if self.settings.open
            && let Some(SettingsPart::KeyRow(row)) = self.key_menu_part_at(x, y)
        {
            self.cancel_key_edit();
            self.open_context_menu(MenuTarget::Shortcut(row), (x, y));
            return;
        }
        // 仅用户主题提供文件管理菜单。
        if self.settings.open
            && let Some(SettingsPart::NamedTheme(dark, index)) = self.settings_part_at(x, y)
            && self.theme_file(dark, index).is_some()
        {
            self.open_context_menu(MenuTarget::ThemeFile(dark, index), (x, y));
            return;
        }
        if !self.settings.open
            && let Some(target) = self.recent_context_target(x, y)
        {
            self.open_context_menu(target, (x, y));
            return;
        }
        if self.settings.open || self.overlays.picker.open || self.blocks_context_menu(x, y) {
            return;
        }

        // 正在输入名字时点击了右键：先提交名字，与点击其他位置时相同。
        if self.panels.name_input.is_some()
            && !self.name_input_rect().is_some_and(|r| r.contains(x, y))
        {
            self.submit_name_input();
        }

        // 应用绘制标题栏时，顶栏空白处的右键弹出系统的窗口菜单；窗口系统不支持时没有菜单。
        if self.window.controls && self.over_title_bar(x, y) {
            if let Some(window) = &self.window.handle {
                let zoom = f64::from(self.zoom());
                let at = winit::dpi::LogicalPosition::new(f64::from(x) * zoom, f64::from(y) * zoom);
                window.show_window_menu(at);
            }
            // 系统的窗口菜单可能收走这次按下的松开：它保持的布局到此结束；另一个键的保持不变。
            // 只有应用绘制标题栏时才到这里，macOS 上从不如此，因此这次按下是右键。
            self.end_pane_hold_of(winit::event::MouseButton::Right);
            return;
        }

        // 完整引用弹窗打开时优先响应弹窗内右键（否则先关闭弹窗）。
        if let Some(target) = self.log_ref_context_target(x, y) {
            self.open_context_menu(target, (x, y));
            return;
        }
        self.close_log_refs_popover();

        // Git 面板最大化时盖在侧栏、编辑区和终端上面：面板中只有日志的菜单。
        if self.in_git_panel(x, y) {
            let target = if let Some((i, path)) = self.log_file_context_target(x, y) {
                MenuTarget::LogFile(i, path)
            } else if let Some(index) = self.log_branch_context_target(x, y) {
                MenuTarget::BranchOps(index)
            } else if let Some(oids) = self.log_range_context_target(x, y) {
                MenuTarget::LogCommits(oids)
            } else if let Some(oid) = self.log_context_target(x, y) {
                MenuTarget::LogCommit(oid)
            } else if let Some(target) = self.log_text_context_target(x, y) {
                target
            } else {
                return;
            };
            self.open_context_menu(target, (x, y));
            return;
        }

        let tab = self
            .tab_at(x, y)
            .and_then(|(index, _)| self.editor.tabs().get(index));
        let target = if let Some(doc) = tab {
            MenuTarget::Tab(doc.id)
        } else if self.plugins.is_some()
            && let Some(doc) = self.page_at(x, y).or_else(|| self.docked_page_at(x, y))
            && let Some(target) = self
                .page_image_context_target(doc, x, y)
                .or_else(|| self.page_copy_target(doc))
        {
            target
        } else if self.tabs.new_tab.contains(x, y) {
            MenuTarget::NewTabContext
        } else if self.panels.sidebar.visible
            && self.panels.sidebar.view == SidebarView::Files
            && (self.layout.tree.contains(x, y) || self.in_tree_overflow(x, y))
            && self.editor.workspace.is_some()
        {
            let row = self.tree_row_at(y);
            let segment = row.and_then(|i| self.tree_segment_at(i, x));
            let Some(ws) = &mut self.editor.workspace else {
                return;
            };
            // 点在选区里的一行上时菜单作用于选中的各项，否则只选这一行。
            if !row.is_some_and(|i| ws.is_selected(i)) {
                ws.select(row);
            }
            // 点在合并显示的一行上时，菜单作用于点中的那一级目录。
            if let Some(i) = row.filter(|_| !ws.multi_selected()) {
                ws.select_segment(i, segment.as_deref());
            }
            let path = row.map(|i| segment.unwrap_or_else(|| ws.rows()[i].path.clone()));
            self.set_focus(Focus::Tree);
            MenuTarget::Tree(path)
        } else if let Some((path, m)) = self.search_context_target(x, y) {
            MenuTarget::SearchResult(path, m)
        } else if let Some(index) = self.search_dock_context_target(x, y) {
            MenuTarget::SearchDock(index)
        } else if let Some(value) = self.debug_variable_at(x, y) {
            MenuTarget::DebugVariable(value)
        } else if let Some(i) = self.stash_context_target(x, y) {
            MenuTarget::StashRow(i)
        } else if let Some(oid) = self.history_context_target(x, y) {
            MenuTarget::HistoryCommit(oid)
        } else if let Some(root) = self.commit_repository_target(x, y) {
            MenuTarget::Repository(root)
        } else if let Some((root, group)) = self.commit_group_target(x, y) {
            MenuTarget::CommitGroup(root, group)
        } else if let Some(path) = self.commit_context_target(x, y) {
            let Some(root) = self.commit_selection_root() else {
                return;
            };
            let paths = if self.commit_multi_selected() {
                self.commit_selection()
            } else {
                vec![path]
            };
            MenuTarget::CommitFile(root.to_owned(), paths)
        } else if self.in_commit_overflow(x, y) {
            // 改动行伸出侧栏的一段遮挡下方；其中的按钮没有菜单，右键点击不传给下方。
            return;
        } else if let Some((i, path)) = self.log_file_context_target(x, y) {
            MenuTarget::LogFile(i, path)
        } else if let Some(index) = self.log_branch_context_target(x, y) {
            MenuTarget::BranchOps(index)
        } else if let Some(oids) = self.log_range_context_target(x, y) {
            MenuTarget::LogCommits(oids)
        } else if let Some(oid) = self.log_context_target(x, y) {
            MenuTarget::LogCommit(oid)
        } else if let Some(target) = self.log_text_context_target(x, y) {
            target
        } else if let Some(line) = self.blamed_line_at(x, y) {
            MenuTarget::Blame(Box::new(line))
        } else if let Some(id) = self.diff_gutter_at(x, y) {
            MenuTarget::DiffGutter(id)
        } else if let Some((id, right)) = self.diff_context_target(x, y) {
            MenuTarget::Diff(id, right)
        } else if let Some(tab) = self.aux_tab_context_target(x, y) {
            MenuTarget::AuxTab(tab)
        } else if self.outline_header_context_target(x, y) {
            MenuTarget::OutlineHeader
        } else if self.section_header_at(x, y).is_some() {
            MenuTarget::SectionHeader
        } else if self.layout.open_editors.contains(x, y)
            && let Some(target) = winc_layout::hit(&self.hits.open_editors, x, y)
        {
            match target {
                crate::app::OpenEditorTarget::Header => MenuTarget::OpenEditorsHeader,
                crate::app::OpenEditorTarget::Row(id) | crate::app::OpenEditorTarget::Close(id) => {
                    MenuTarget::Tab(id)
                }
            }
        } else if self.terminal_new_context_target(x, y) {
            MenuTarget::TerminalShells
        } else if let Some((id, pane)) = self.terminal_tab_context_target(x, y) {
            MenuTarget::TerminalTab(id, pane)
        } else if let Some((id, block)) = self.terminal_context_target(x, y) {
            if self.terminal_right_click_edits() {
                return self.terminal_right_click();
            }
            let link = self.terminal_link_at(x, y, false).map(|link| link.target);
            MenuTarget::Terminal(id, block, link)
        } else if self.picture_context_target(x, y) {
            MenuTarget::Picture
        } else if self.markdown_context_target(x, y) {
            let Some(target) = MenuTarget::markdown(self, MarkdownMenuLink::at(self, x, y)) else {
                return;
            };
            target
        } else if self.combined_active() && self.layout.editor.contains(x, y) {
            // 「未提交的更改」中段头、工具栏上没有菜单；差异上的菜单由那一段弹出。
            return;
        } else if self.in_merge_pane(x, y) {
            // 三栏合并的两侧不在 `layout.editor` 里（那里只是结果一栏），右键同样弹编辑区的菜单。
            let Some(id) = self.editor.active().map(|d| d.id) else {
                return;
            };
            MenuTarget::Editor(id)
        } else if let Some(id) = self.editor_context_target(x, y) {
            // 分栏中右键点回源码后，命令面板也应使用文档选区。
            self.preview.markdown.focused = false;
            MenuTarget::Editor(id)
        } else {
            return;
        };

        self.open_context_menu(target, (x, y));
    }
}
