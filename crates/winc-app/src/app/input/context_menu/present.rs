//! 弹出菜单：按右键位置选择菜单、各项的文字和勾选、交给系统菜单显示。

mod click;

use winc_editor::git::Ref;
use winc_i18n::t;

use crate::app::preview::images::is_picture_file;

#[cfg(target_os = "macos")]
use super::prepare::Prepared;
use super::*;

impl App {
    /// 为 `target` 生成菜单项，并在窗口坐标 `at`（逻辑像素）处弹出菜单。
    ///
    /// 目标文档已不存在时不弹出。
    pub(in crate::app) fn open_context_menu(&mut self, target: MenuTarget, at: (f32, f32)) {
        self.dismiss_tooltip();
        let above = self.overlays.menu_above.take();
        // 提交菜单里的操作都在日志所在的仓库里做：先换到这个仓库，菜单按它的分支列出。
        if matches!(target, MenuTarget::LogCommit(_) | MenuTarget::LogCommits(_))
            && !self.follow_log_root()
        {
            return;
        }
        if let MenuTarget::Terminal(id, ..) | MenuTarget::TerminalTab(id, _) = &target
            && self.activate_terminal_menu_target(*id).is_none()
        {
            return;
        }
        let mut menu_paths = Vec::new();
        let entries = match &target {
            MenuTarget::PageCopy(_, _, items) => {
                let mut entries = vec![MenuEntry::Item(MenuCommand::Copy, true)];
                entries.extend(targets::page_options(items.len()));
                entries
            }
            MenuTarget::PageImage(..) => vec![MenuEntry::Item(MenuCommand::CopyImage, true)],
            MenuTarget::PreviewProviders(_, options, _) => targets::page_options(options.len()),
            MenuTarget::PageSelect(_, _, options, groups, ..) => {
                targets::page_grouped_options(options.len(), groups.as_deref())
            }
            MenuTarget::PluginNotes(menu) => menu.entries(),
            &MenuTarget::AddLanguage(task) => self.tool_language_menu(task),
            MenuTarget::AddDebugLanguage => self.debug_language_menu(),
            MenuTarget::DebugLanguage(id) => self.debugger_menu(id),
            MenuTarget::InstallPlugin => install_plugin_menu_entries(),
            MenuTarget::Plugin(path) => self.plugin_menu_entries(path),
            MenuTarget::CommunityPlugin(index) => self.community_plugin_menu_entries(*index),
            MenuTarget::PluginChoice(_)
            | MenuTarget::PluginInputChoice(_)
            | MenuTarget::PluginOverflow
            | MenuTarget::PluginCategory
            | MenuTarget::Snippet(_) => self.plugin_choice_menu_entries(&target),
            MenuTarget::ImportTheme => import_theme_menu(&self.settings.theme_sources),
            MenuTarget::SkipOnSave => {
                skip_menu(self.editor.languages(), &self.settings.listed.format)
            }
            MenuTarget::Locale => locale_menu(self.locale_choices().len()),
            MenuTarget::NamedTheme(dark) => (0..self.appearance.themes.list(*dark).len())
                .map(|i| MenuEntry::Item(MenuCommand::NamedTheme(*dark, i), true))
                .collect(),
            MenuTarget::Whitespace => whitespace_menu(),
            MenuTarget::BracketGuides(setting) => bracket_guides_menu(*setting),
            MenuTarget::VimClipboard => vim_clipboard_menu(),
            MenuTarget::VimKey(_) => [true, false]
                .map(|vim| MenuEntry::Item(MenuCommand::VimKeyOwner(vim), true))
                .to_vec(),
            MenuTarget::OpenWorktree => open_worktree_menu(),
            // 终端模块关闭时没有「新建终端」。
            MenuTarget::StartupView => (winc_config::StartupView::ALL.iter().enumerate())
                .filter(|(_, view)| {
                    **view != winc_config::StartupView::Terminal || self.terminal_enabled()
                })
                .map(|(i, _)| MenuEntry::Item(MenuCommand::StartupView(i), true))
                .collect(),
            MenuTarget::ToolMode(_) => [None, Some(true), Some(false)]
                .into_iter()
                .map(|mode| MenuEntry::Item(MenuCommand::ToolMode(mode), true))
                .collect(),
            MenuTarget::PullMode => (0..winc_config::PullMode::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::PullMode(i), true))
                .collect(),
            MenuTarget::AiProtocol => (0..winc_config::AiProtocol::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::AiProtocol(i), true))
                .collect(),
            MenuTarget::LogPlacement => (0..winc_config::LogPlacement::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::LogPlacement(i), true))
                .collect(),
            MenuTarget::SearchStyle => (0..winc_config::SearchStyle::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::SearchStyle(i), true))
                .collect(),
            MenuTarget::OpenFolderIn => (0..winc_layout::OPEN_FOLDER_CHOICES.len())
                .map(|i| MenuEntry::Item(MenuCommand::OpenFolderIn(i), true))
                .collect(),
            MenuTarget::DropFolder => (0..winc_config::FolderDrop::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::DropFolder(i), true))
                .collect(),
            MenuTarget::TreeSortOrder => (0..winc_config::TreeSortOrder::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::TreeSortOrder(i), true))
                .collect(),
            MenuTarget::AutoSave => (0..winc_config::AutoSave::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::AutoSave(i), true))
                .collect(),
            MenuTarget::PathSeparator(_) => (0..winc_config::PathSeparator::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::PathSeparator(i), true))
                .collect(),
            MenuTarget::CursorStyle(_) => (0..winc_config::CursorStyle::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::CursorStyle(i), true))
                .collect(),
            MenuTarget::SmoothCaret => (0..winc_config::SmoothCaret::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::SmoothCaret(i), true))
                .collect(),
            MenuTarget::DefaultShell => default_shell_menu(self.local_shells().len()),
            MenuTarget::HostShell => default_shell_menu(self.host_shells().len()),
            MenuTarget::Proxy => ProxyMode::LISTED
                .iter()
                .map(|&mode| MenuEntry::Item(MenuCommand::ProxyMode(mode), true))
                .collect(),
            MenuTarget::Zoom => zoom_menu(),
            MenuTarget::BackgroundImage => background_menu(),
            MenuTarget::CommitPrompt => commit_prompt_menu(self.settings.custom_commit_prompt),
            MenuTarget::BackgroundFit => background_fit_menu(),
            MenuTarget::MarkdownDefaultView => markdown_default_view_menu(),
            MenuTarget::TextWidth => text_width_menu(),
            MenuTarget::SplitPreviewPosition => (winc_config::SplitPosition::ALL.into_iter())
                .map(|position| MenuEntry::Item(MenuCommand::SplitPreviewPosition(position), true))
                .collect(),
            MenuTarget::OutlinePosition => (winc_config::OutlinePosition::ALL.into_iter())
                .map(|position| MenuEntry::Item(MenuCommand::OutlinePosition(position), true))
                .collect(),
            MenuTarget::OpenEditorsPosition => (winc_config::OutlinePosition::ALL.into_iter())
                .map(|position| MenuEntry::Item(MenuCommand::OpenEditorsPosition(position), true))
                .collect(),
            MenuTarget::FilesEncoding => winc_editor::encoding::CHOICES
                .iter()
                .enumerate()
                .filter(|(_, (enc, _))| {
                    !matches!(enc, winc_editor::Encoding::UnicodeEscapes { .. })
                })
                .map(|(i, _)| MenuEntry::Item(MenuCommand::FilesEncoding(i), true))
                .collect(),
            MenuTarget::DefaultLanguage => {
                document_language_menu(self.editor.languages(), false, &[], false)
            }
            MenuTarget::TerminalPosition => terminal_position_menu(),
            MenuTarget::TerminalTabPosition => terminal_tab_position_menu(),
            MenuTarget::OptionAsMeta => option_as_meta_menu(),
            MenuTarget::RightClick => (0..winc_config::TerminalRightClick::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::RightClick(i), true))
                .collect(),
            MenuTarget::TerminalTheme => (0..winc_config::ThemeChoice::ALL.len())
                .map(|i| MenuEntry::Item(MenuCommand::TerminalTheme(i), true))
                .collect(),
            MenuTarget::FileOutline => {
                const MAX_OUTLINE_ITEMS: usize = 300;
                let count = self.panels.outline.items.len().min(MAX_OUTLINE_ITEMS);
                if count == 0 {
                    vec![MenuEntry::Item(MenuCommand::OutlineEmpty, false)]
                } else {
                    (0..count)
                        .map(|i| MenuEntry::Item(MenuCommand::OutlineItem(i), true))
                        .collect()
                }
            }
            &MenuTarget::Font(setting) => font_menu(setting, self.font_value(setting).as_deref()),
            &MenuTarget::LspServer(id, slot) => self.lsp_server_menu(id, slot),
            &MenuTarget::Tool(task, id) => {
                let row = self.settings.tool_row(tool_setting(task, id));
                let install = row.is_some_and(|r| !r.install.is_empty());
                let removal = row.and_then(|r| r.removal);
                // 主机上去掉这一项即改用全局的命令，全局写了命令时选不到自动选择，不列出「自动」。
                let host = self.settings.listed.remote_host.is_some() && task == Task::Format;
                let auto = !host || !self.config.format_commands.contains_key(id);
                let global = host && self.host_overrides(false, id);
                tool_menu(task, id, auto, global, install, removal)
            }
            MenuTarget::Project => {
                menu_paths = self
                    .state
                    .recent
                    .iter()
                    .take(winc_config::RECENT_IN_MENU)
                    .cloned()
                    .collect();
                let root = self.session_path();
                let current = root.and_then(|r| self.state.recent.iter().position(|p| p == r));
                let mut menu: Vec<MenuEntry> = Vec::new();
                menu.extend(project_menu(
                    self.state.recent.len(),
                    current,
                    root.is_some(),
                    crate::system::wsl_distributions().len(),
                    // 每次打开菜单重新读取：用户可能刚修改了 `ssh` 配置。
                    (self.remote_enabled()).then(crate::app::remote::refresh_hosts),
                    self.editor.root().is_some_and(winc_backend::is_remote),
                ));
                self.add_folder_entries(&mut menu);
                menu
            }
            MenuTarget::Recent(path, folder) => {
                use MenuCommand::*;
                let mut entries = vec![
                    MenuEntry::Item(OpenRecentEntry(false), true),
                    MenuEntry::Item(OpenRecentEntry(true), true),
                    MenuEntry::Separator,
                ];
                if *folder {
                    let pinned = self.state.recent_pinned(path);
                    entries.push(MenuEntry::Item(PinRecent(!pinned), true));
                    entries.push(MenuEntry::Item(RenameRecent, true));
                }
                if crate::app::recent_host(path).is_none() {
                    entries.push(MenuEntry::Item(Reveal, true));
                }
                entries.push(MenuEntry::Item(CopyPath, true));
                entries.push(MenuEntry::Separator);
                entries.push(MenuEntry::Item(RemoveRecentEntry, true));
                entries
            }
            MenuTarget::Tree(Some(_))
                if self
                    .editor
                    .workspace
                    .as_ref()
                    .is_some_and(|w| w.multi_selected()) =>
            {
                menu_paths = self.tree_targets();
                let remote =
                    !menu_paths.is_empty() && menu_paths.iter().all(|p| winc_backend::is_remote(p));
                let mut menu = tree_selection_menu(self.tree_selected_files().len(), remote);
                if let Some(root) = self.single_repo_of(&menu_paths) {
                    let git_items = self.git_change_items_for(&root, &menu_paths);
                    if !git_items.is_empty() {
                        menu.push(MenuEntry::Separator);
                        menu.push(MenuEntry::Submenu(t!("menu-git").into(), git_items));
                    }
                }
                menu
            }
            MenuTarget::Tree(path) => {
                // 目录自己的一行和空白处一样：不能改名、剪切、删除。
                let folder = path.as_deref().filter(|p| {
                    (self.editor.workspace.as_ref()).is_some_and(|ws| ws.is_folder_row(p))
                });
                let kind = path.as_ref().filter(|_| folder.is_none()).and_then(|p| {
                    let ws = self.editor.workspace.as_ref()?;
                    ws.row_of(p).map(|i| ws.rows()[i].kind)
                });
                let can_paste = self.can_paste_into_tree();
                let remote = path.as_deref().is_some_and(winc_backend::is_remote);
                let image = path.as_deref().is_some_and(is_picture_file);
                let mut menu = tree_menu(kind, can_paste, remote, image);
                if kind.is_none() {
                    menu.extend(self.folder_items(folder));
                }
                // 脚本文件：「在终端中打开」之后加「在终端中运行」。
                let opens = |entry: &MenuEntry| {
                    matches!(entry, MenuEntry::Item(MenuCommand::OpenInTerminal, _))
                };
                if let Some(path) = path.as_deref()
                    && kind == Some(EntryKind::File)
                    && self.can_run_script(path)
                    && let Some(at) = menu.iter().position(opens)
                {
                    menu.insert(at + 1, MenuEntry::Item(MenuCommand::RunScript, true));
                }
                // Git 模块开着、项位于某个仓库（主仓或子仓）内：收进「Git」子菜单，提供拉取、
                // 获取、推送、显示 Git 日志与分支比较，文件另含历史、暂存/回滚与忽略规则。
                let file_in_repo = (path.as_deref())
                    .filter(|path| kind == Some(EntryKind::File) && self.in_repo(path));
                let containing_repo = self.tree_repository(path.as_deref()).is_some();
                let change_items = self
                    .tree_git_repo_and_targets(path.as_deref())
                    .map_or_else(Vec::new, |(root, targets)| {
                        self.git_change_items_for(&root, &targets)
                    });
                let ignore = (path.as_deref()).map_or_else(Vec::new, |p| self.ignore_kinds(p));
                if containing_repo
                    || file_in_repo.is_some()
                    || !change_items.is_empty()
                    || !ignore.is_empty()
                {
                    let mut git_items = Vec::new();
                    if containing_repo {
                        git_items.extend([
                            MenuEntry::Item(MenuCommand::GitPull, true),
                            MenuEntry::Item(MenuCommand::GitFetch, true),
                            MenuEntry::Item(MenuCommand::GitPush, true),
                            MenuEntry::Separator,
                            MenuEntry::Item(MenuCommand::GitAction(Action::GitShowLog), true),
                        ]);
                        if file_in_repo.is_none() {
                            git_items.push(MenuEntry::Item(MenuCommand::CompareWithBranch, true));
                        }
                    }
                    if file_in_repo.is_some() {
                        if !git_items.is_empty() {
                            git_items.push(MenuEntry::Separator);
                        }
                        git_items.extend([
                            MenuEntry::Item(MenuCommand::FileHistory, true),
                            MenuEntry::Item(MenuCommand::CompareWithPrevious, true),
                            MenuEntry::Item(MenuCommand::CompareWithBranch, true),
                        ]);
                    }
                    if !change_items.is_empty() {
                        if !git_items.is_empty() && file_in_repo.is_none() {
                            git_items.push(MenuEntry::Separator);
                        }
                        git_items.extend(change_items);
                    }
                    if !ignore.is_empty() {
                        if !git_items.is_empty() {
                            git_items.push(MenuEntry::Separator);
                        }
                        git_items.extend(ignore_menus(&ignore));
                    }
                    menu.push(MenuEntry::Separator);
                    menu.push(MenuEntry::Submenu(t!("menu-git").into(), git_items));
                }
                menu
            }
            MenuTarget::Picture => vec![MenuEntry::Item(MenuCommand::CopyImage, true)],
            MenuTarget::Editor(id) => 'editor: {
                let Some(doc) = self.editor.document(*id) else {
                    return;
                };
                if let Some(view) = doc.hex.as_deref() {
                    break 'editor hex_menu(view.size() > 0, view.paged());
                }
                // 三栏合并/审阅的左右只读栏：只给「复制」和该栏的「逐行追溯」，不混入编辑区命令。
                if let Some(part) = self
                    .git
                    .merge
                    .menu_part
                    .filter(|&p| p != 1 && self.merge_panes_for(*id).is_some())
                {
                    break 'editor self.merge_side_menu(*id, part);
                }
                let bookmarked = doc
                    .bookmarks()
                    .lines()
                    .contains(&doc.text().line_of(doc.selection.head));
                let markdown = doc.preview_kind() == Some(winc_editor::PreviewKind::Markdown);
                let in_repo = doc.path.as_deref().is_some_and(|p| self.in_repo(p));
                let editable = doc.readonly_reason().is_none();
                let active = self.editor.active().is_some_and(|doc| doc.id == *id);
                let mut menu = editor_menu(
                    (editable, editable || doc.can_format_large()),
                    !doc.selection.is_empty(),
                    bookmarked,
                    markdown,
                    doc.path.is_some(),
                    in_repo,
                    self.editor_navigation(active),
                );
                let list = MenuEntry::Item(MenuCommand::ListBookmarks, true);
                if active
                    && self.takes_breakpoints()
                    && let Some(at) = menu.iter().position(|entry| *entry == list)
                {
                    let toggle = MenuEntry::Item(MenuCommand::ToggleBreakpoint, true);
                    menu.insert(at + 1, toggle);
                }
                if let Some(link) = self.link_at_caret() {
                    let path = link
                        .url
                        .as_deref()
                        .and_then(|url| self.resolve_link_path(url));
                    menu.splice(0..0, self.open_link_menu(path.as_deref(), false));
                }
                let lsp = self.lsp_menu(*id, false);
                if !lsp.is_empty() {
                    menu.push(MenuEntry::Separator);
                    menu.extend(lsp);
                    menu.extend(self.lsp_editor_commands(*id));
                }
                // 三栏合并/审阅：右键落在支持独立追溯的栏时，给出该栏的「逐行追溯」开关。
                let merge_blame = self
                    .git
                    .merge
                    .menu_part
                    .filter(|_| self.merge_panes_for(*id).is_some());
                if let Some(part) = merge_blame {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::MergeBlame(part), true),
                    ]);
                }
                // Git 模块开着、文件在仓库里：最后是所选代码的历史和「逐行追溯」开关；
                // 单文件窗口中的本地仓库文件同样提供文件历史和所选代码历史。
                let standalone_history =
                    !in_repo && self.has_standalone_file_history(doc.path.as_deref());
                if in_repo || standalone_history {
                    let history = Action::GitSelectionHistory;
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::GitAction(Action::GitFileHistory), true),
                        MenuEntry::Item(MenuCommand::GitAction(history), true),
                    ]);
                    if in_repo && merge_blame.is_none() {
                        menu.push(MenuEntry::Item(MenuCommand::ToggleBlame, true));
                    }
                }
                menu
            }
            // 可编辑的预览：选区即文档的选区，剪切、复制、粘贴按编辑区的方式处理。
            MenuTarget::Markdown {
                link,
                live: Some(selection),
                reference,
                ..
            } => {
                let selected = !selection.is_empty();
                let mut menu = self.markdown_link_menu_for(link.as_ref());
                menu.extend([
                    MenuEntry::Item(MenuCommand::Cut, selected),
                    MenuEntry::Item(MenuCommand::Copy, selected),
                ]);
                if reference.is_some() {
                    menu.push(MenuEntry::Item(MenuCommand::CopyReference, true));
                }
                menu.extend([
                    MenuEntry::Item(MenuCommand::Paste, true),
                    MenuEntry::Item(MenuCommand::PastePlain, true),
                    MenuEntry::Separator,
                    MenuEntry::Item(MenuCommand::SelectAll, true),
                ]);
                if selected {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::FindInFiles, true),
                    ]);
                }
                // 右键点击图片时提供「在新标签中打开图片」和「图片大小」，两项同在一组。
                let (picture, image) = (
                    self.preview.markdown.menu_picture.is_some(),
                    self.preview.markdown.menu_image.is_some(),
                );
                if picture || image {
                    menu.push(MenuEntry::Separator);
                }
                if picture {
                    menu.push(MenuEntry::Item(MenuCommand::OpenImage, true));
                    menu.push(MenuEntry::Item(MenuCommand::CopyImage, true));
                }
                if image {
                    use crate::app::preview::markdown::resize::PRESETS;
                    let sizes = PRESETS.map(|p| MenuEntry::Item(MenuCommand::ImageWidth(p), true));
                    menu.push(MenuEntry::Submenu(
                        t!("menu-image-size").into(),
                        sizes.into(),
                    ));
                }
                // 光标位于表格中时提供「表格」子菜单，集中列出行、列的编辑操作。
                if let Some(table) = self.live_table_menu() {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Submenu(t!("menu-table").into(), table),
                    ]);
                }
                menu.extend([
                    MenuEntry::Separator,
                    MenuEntry::Submenu(t!("menu-text-width").into(), text_width_menu()),
                    MenuEntry::Item(MenuCommand::MarkdownLineNumbers, true),
                    MenuEntry::Separator,
                    MenuEntry::Item(
                        MenuCommand::RevealSource,
                        self.preview.markdown.menu_source.is_some(),
                    ),
                ]);
                menu
            }
            MenuTarget::Markdown {
                link, reference, ..
            } => {
                let mut menu = self.markdown_link_menu_for(link.as_ref());
                let has_selection = self.markdown_selected_range().is_some();
                menu.push(MenuEntry::Item(MenuCommand::Copy, has_selection));
                if self.markdown_selected_source().is_some() {
                    menu.push(MenuEntry::Item(MenuCommand::CopyMarkdown, true));
                }
                if reference.is_some() {
                    menu.push(MenuEntry::Item(MenuCommand::CopyReference, true));
                }
                menu.push(MenuEntry::Item(MenuCommand::SelectAll, true));
                if has_selection {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::FindInFiles, true),
                    ]);
                }
                if let Some(path) = &self.preview.markdown.menu_picture {
                    menu.push(MenuEntry::Separator);
                    // 文档包中的图片在磁盘上没有文件，只能复制。
                    if self.preview.markdown.embedded_image(path).is_none() {
                        menu.push(MenuEntry::Item(MenuCommand::OpenImage, true));
                    }
                    menu.push(MenuEntry::Item(MenuCommand::CopyImage, true));
                }
                // docx、EPUB 的阅读视图由转换得到，阅读标签只有排版后的内容：都没有可以显示的
                // 源代码。
                let has_source = self
                    .editor
                    .active()
                    .is_some_and(|d| d.unsupported.is_none() && d.reading.is_none());
                menu.extend([
                    MenuEntry::Separator,
                    MenuEntry::Submenu(t!("menu-text-width").into(), text_width_menu()),
                    MenuEntry::Item(MenuCommand::MarkdownLineNumbers, true),
                ]);
                if has_source {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(
                            MenuCommand::RevealSource,
                            self.preview.markdown.menu_source.is_some(),
                        ),
                    ]);
                }
                menu
            }
            MenuTarget::AuxTab(tab) => {
                let mut menu = vec![MenuEntry::Item(
                    MenuCommand::MoveAuxTabs(!self.aux_tab_right(*tab)),
                    true,
                )];
                if *tab == crate::app::AuxTab::Outline {
                    let sidebar = winc_config::OutlinePosition::Sidebar;
                    menu.push(MenuEntry::Item(MenuCommand::MoveOutline(sidebar), true));
                }
                if *tab == crate::app::AuxTab::OpenEditors {
                    let sidebar = winc_config::OutlinePosition::Sidebar;
                    menu.push(MenuEntry::Item(MenuCommand::MoveOpenEditors(sidebar), true));
                }
                menu
            }
            MenuTarget::OutlineHeader => {
                sidebar_header_menu(MenuCommand::MoveOutline, MenuCommand::ToggleOutline)
            }
            MenuTarget::OpenEditorsHeader => {
                sidebar_header_menu(MenuCommand::MoveOpenEditors, MenuCommand::ToggleOpenEditors)
            }
            MenuTarget::SectionHeader => vec![MenuEntry::Item(MenuCommand::ToggleOutline, true)],
            // 块把手菜单：作用在被点击把手的那个单元上。
            MenuTarget::MarkdownBlock(element, _) => block_menu(self, *element),
            MenuTarget::TerminalTab(id, _) => [
                MenuEntry::Item(MenuCommand::RenameTerminal, true),
                MenuEntry::Item(
                    MenuCommand::SplitTerminal(None),
                    self.terminal_splittable(*id),
                ),
                MenuEntry::Item(
                    MenuCommand::SplitTerminal(Some(Axis::Row)),
                    self.terminal_splittable(*id),
                ),
                MenuEntry::Item(
                    MenuCommand::SplitTerminal(Some(Axis::Column)),
                    self.terminal_splittable(*id),
                ),
                MenuEntry::Item(
                    move_group_command(self.terminal_group_right()),
                    self.terminal_movable_to_group(),
                ),
                MenuEntry::Item(
                    MenuCommand::MoveTerminalToDock(!self.terminal_group_right()),
                    true,
                ),
                MenuEntry::Item(MenuCommand::MoveTerminalToEditor, true),
                MenuEntry::Separator,
            ]
            .into_iter()
            .chain(self.terminal_keeps_running(*id).map(keep_terminal_entry))
            .chain([
                MenuEntry::Item(MenuCommand::CloseTerminal, true),
                MenuEntry::Item(
                    MenuCommand::CloseOtherTerminals,
                    self.terminal.tabs.len() > 1,
                ),
            ])
            .collect(),
            MenuTarget::Terminal(_, block, link) => {
                let Some(tab) = self.terminal.tab() else {
                    return;
                };
                let running = tab.ended.is_none() && !self.terminal.crashed;
                let block = block.and_then(|id| {
                    let b = tab.blocks.iter().find(|b| b.id == id)?;
                    Some((!b.text.is_empty(), self.terminal_can_rerun(id)))
                });
                let group = (
                    self.terminal_group_right(),
                    self.terminal_movable_to_group(),
                );
                let mut menu =
                    terminal_menu(tab.selection_range().is_some(), running, block, group);
                if self.terminal.editor_at(self.terminal.group_at).is_some() {
                    menu.retain(|entry| {
                        !matches!(
                            entry,
                            MenuEntry::Item(
                                MenuCommand::TerminalMaximize | MenuCommand::TerminalDock,
                                _
                            )
                        )
                    });
                    menu.dedup_by(|a, b| {
                        matches!((a, b), (MenuEntry::Separator, MenuEntry::Separator))
                    });
                    for entry in &mut menu {
                        if let MenuEntry::Item(MenuCommand::MoveTerminalToEditor, _) = entry {
                            *entry = MenuEntry::Item(MenuCommand::MoveTerminalToPanel, true);
                        }
                    }
                } else {
                    // 两侧面板都在用时只移动单个终端，不再提供整个面板换位置。
                    if self.terminal.other_dock_in_use() {
                        menu.retain(|entry| {
                            !matches!(entry, MenuEntry::Item(MenuCommand::TerminalDock, _))
                        });
                    }
                    if let Some(at) = menu.iter().position(|entry| {
                        matches!(entry, MenuEntry::Item(MenuCommand::MoveTerminalToEditor, _))
                    }) {
                        menu.insert(
                            at,
                            MenuEntry::Item(MenuCommand::MoveTerminalToDock(!group.0), true),
                        );
                    }
                }
                if let Some(link) = link {
                    let path = self.terminal_link_path(link);
                    menu.splice(0..0, self.open_link_menu(path.as_deref(), true));
                }
                menu
            }
            &MenuTarget::Diff(id, right) => {
                if self.editor.active().map(|d| d.id) != Some(id) {
                    return;
                }
                let blame = self.diff_blamable();
                if self.file_pair_active() {
                    let on_hunk = self.file_pair_hunk().is_some();
                    vec![
                        MenuEntry::Item(MenuCommand::Copy, true),
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::DiffCopyToLeft, on_hunk),
                        MenuEntry::Item(MenuCommand::DiffCopyToRight, on_hunk),
                    ]
                } else {
                    diff_menu(right, self.diff_caret_hunk().is_some(), blame)
                }
            }
            MenuTarget::Blame(_) => self.blamed_line_menu(),
            &MenuTarget::DiffGutter(id) => {
                if self.editor.active().map(|d| d.id) != Some(id) || !self.diff_blamable() {
                    return;
                }
                vec![MenuEntry::Item(MenuCommand::ToggleBlame, true)]
            }
            MenuTarget::CompareTabs(_, others) => App::other_tab_entries(others.iter().copied()),
            MenuTarget::Tab(id) => {
                let Some(index) = self.tab_index(*id) else {
                    return;
                };
                let docs = self.editor.tabs();
                let doc = &docs[index];
                let path = doc.path.as_deref();
                let targets: Vec<_> = self.tab_targets(index).collect();
                let selected = || targets.iter().map(|&i| &docs[i]);
                let movable = selected().all(crate::app::workspace::tab_windows::movable);
                let savable = |doc: &winc_editor::Document| {
                    !doc.terminal
                        && (self.editable_page(doc.id)
                            || self.reading_stdin(doc.id)
                            || (doc.title.is_none() && doc.unwritable_reason().is_none()))
                };
                // 差异标签没有自己的路径，复制和定位的是它所比较的文件。
                let file = self.document_file_target(*id);
                let mut menu = tab_menu(
                    docs,
                    &targets,
                    TabFileActions {
                        save: selected().any(savable),
                        save_as: savable(doc),
                        opened: path.is_some(),
                        copy: file.is_some(),
                        relative: file.is_some_and(|p| self.relative_path(p).is_some()),
                        rename: targets.len() == 1 && App::can_rename_tab(doc),
                        reveal: self.document_reveal_path(*id).is_some(),
                    },
                    movable,
                    self.link.shared.others(),
                    doc.is_pinned(),
                );
                menu.extend(self.compare_tab_entries(doc, &targets));
                if path.is_some_and(|path| self.can_run_script(path)) {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::RunScript, true),
                    ]);
                }
                if doc.terminal {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::RenameTerminal, true),
                        MenuEntry::Item(MenuCommand::MoveTerminalToPanel, true),
                    ]);
                    menu.extend(
                        (self.editor_terminal_keeps_running(doc.id)).map(keep_terminal_entry),
                    );
                }
                if doc.can_lock() && doc.shows_text() {
                    let command = MenuCommand::ReadOnly(!doc.is_locked());
                    menu.extend([MenuEntry::Separator, MenuEntry::Item(command, true)]);
                }
                if let Some(path) = path.filter(|p| self.in_repo(p)) {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::CompareWithPrevious, true),
                        MenuEntry::Item(MenuCommand::CompareWithBranch, true),
                        MenuEntry::Item(MenuCommand::FileHistory, true),
                    ]);
                    menu.extend(self.git_change_items(path));
                    menu.extend(ignore_menus(&self.ignore_kinds(path)));
                } else if self.has_standalone_file_history(path) {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::FileHistory, true),
                    ]);
                }
                menu
            }
            MenuTarget::Indent(id) => {
                let Some(doc) = self.editor.document(*id) else {
                    return;
                };
                let editable = doc.readonly_reason().is_none();
                indent_menu(indent_size_title(doc.indent()), editable)
            }
            MenuTarget::LineEnding(id) => {
                let Some(doc) = self.editor.document(*id) else {
                    return;
                };
                let editable = doc.readonly_reason().is_none();
                line_ending_menu(doc.line_ending, editable)
            }
            MenuTarget::Encoding(id) => {
                let Some(doc) = self.editor.document(*id) else {
                    return;
                };
                encoding_menu(doc)
            }
            MenuTarget::Language(id) => {
                let Some(doc) = self.editor.document(*id) else {
                    return;
                };
                document_language_menu(
                    self.editor.languages(),
                    doc.path.is_some(),
                    &self.state.recent_languages,
                    true,
                )
            }
            // 代码块没有文件名，不列「按文件名识别」。
            MenuTarget::CodeLanguage(_) => document_language_menu(
                self.editor.languages(),
                false,
                &self.state.recent_languages,
                false,
            ),
            MenuTarget::ReadOnly(id) => {
                let own = self.editor.document(*id).is_some_and(|doc| {
                    if doc.preview_lockable() {
                        doc.is_preview_locked()
                    } else {
                        doc.is_locked()
                    }
                });
                read_only_menu(own, self.editor.all_locked())
            }
            MenuTarget::Keymap => {
                let customized = self.customized_shortcut_count() > 0;
                keymap_menu(self.settings.import_sources.len(), customized)
            }
            MenuTarget::ThemeFile(..) => vec![
                MenuEntry::Item(MenuCommand::EditTheme, true),
                MenuEntry::Item(MenuCommand::Reveal, true),
                MenuEntry::Item(MenuCommand::DeleteTheme, true),
            ],
            &MenuTarget::Shortcut(row) => {
                let has_keys = !self.row_keys(row).is_empty();
                shortcut_menu(has_keys, self.row_customized(row))
            }
            MenuTarget::CommitGroup(root, group) => {
                use MenuCommand::*;
                use MenuEntry::{Item, Separator};
                let mut menu = vec![Item(CommitChangelistNew, true)];
                if self.git.commit.has_custom_changelists(root) {
                    let is_active = self.git.commit.is_active_group(root, *group);
                    menu.push(Item(CommitChangelistSetActive, !is_active));
                }
                if matches!(group, crate::app::CommitGroup::Custom(_)) {
                    menu.push(Item(CommitChangelistRename, true));
                    menu.push(Item(CommitChangelistDelete, true));
                }
                let has_files = if self.git.root.as_deref() == Some(root.as_path()) {
                    self.git.status.as_ref().is_some_and(|s| {
                        s.entries
                            .iter()
                            .any(|e| self.git.commit.group_holds(Some(root), *group, e))
                    })
                } else {
                    false
                };
                if has_files {
                    menu.extend([
                        Separator,
                        Item(CommitCheck(true), true),
                        Item(CommitCheck(false), true),
                    ]);
                }
                menu
            }
            MenuTarget::CommitFile(root, paths) => {
                let Some(path) = paths.first() else { return };
                let multi = paths.len() > 1;
                let all_conflicted = self.all_commit_paths_conflicted(root, paths);
                let mut menu = if multi {
                    commit_selection_menu(paths.iter().any(|p| self.may_exist(p)), all_conflicted)
                } else {
                    commit_file_menu(
                        self.may_exist(path),
                        self.relative_path(path).is_some(),
                        self.local_entry_type(path).is_some(),
                        &self.ignore_kinds(path),
                    )
                };
                if let Some(at) = menu
                    .iter()
                    .position(|e| matches!(e, MenuEntry::Item(MenuCommand::GitRollbackFile, _)))
                {
                    if all_conflicted {
                        let mut items = self.conflict_menu_items(root, paths);
                        items.push(MenuEntry::Separator);
                        items.push(MenuEntry::Item(MenuCommand::GitRollbackFile, true));
                        menu.splice(at..=at, items);
                    } else if !self.git.commit.staging() {
                        let has_untracked = !self.untracked_in(root, paths).is_empty();
                        menu.insert(at, self.changelist_move_submenu(root));
                        if has_untracked {
                            menu.insert(at, MenuEntry::Item(MenuCommand::GitAddFile, true));
                        }
                    } else if !multi {
                        let stage = self
                            .status_in(root, |s| {
                                s.entries
                                    .iter()
                                    .find(|e| e.path == *path)
                                    .map(|e| self.change_items(e))
                            })
                            .flatten()
                            .unwrap_or_default();
                        menu.splice(at..=at, stage);
                    }
                }
                menu
            }
            MenuTarget::Repository(root) => repository_menu(self.relative_path(root).is_some()),
            MenuTarget::SearchResult(path, m) => {
                let g = &self.panels.global;
                let dir = m.is_none() && !g.engine.results.iter().any(|f| &f.path == path);
                let named = winc_editor::untitled_id(path).is_none();
                let inside = self.relative_path(path).is_some();
                search_result_menu((m.is_none(), dir, named, inside), g.replace_open)
            }
            MenuTarget::SearchDock(index) => {
                let place = self
                    .search_dialog
                    .places
                    .as_ref()
                    .and_then(|p| p.items.get(*index));
                let path = place.map(|p| p.path.as_path());
                let named = path.is_some_and(|p| {
                    !p.as_os_str().is_empty() && winc_editor::untitled_id(p).is_none()
                });
                let inside = path.is_some_and(|p| self.relative_path(p).is_some());
                docked_search_menu(named, inside)
            }
            MenuTarget::CommitMore => self.commit_more_menu(),
            MenuTarget::StashRow(i) => {
                crate::app::git::branch::stash_ops(*i, self.git.branch.running.is_some())
            }
            MenuTarget::StashList => {
                let busy = self.git.branch.running.is_some();
                crate::app::git::branch::stash_menu(&self.git.stashes, busy)
            }
            MenuTarget::CommitButton => self.commit_button_menu(),
            MenuTarget::LastCommit => self.last_commit_menu(),
            MenuTarget::SearchTools => {
                let parts = self.panel_parts();
                let shown = parts
                    .tools
                    .iter()
                    .take_while(|(_, tool)| *tool != winc_layout::PanelTool::More)
                    .count();
                winc_layout::PanelTool::ALL[shown..]
                    .iter()
                    .map(|&tool| {
                        MenuEntry::Item(
                            MenuCommand::SearchTool(tool),
                            self.panel_tool_enabled(tool),
                        )
                    })
                    .collect()
            }
            MenuTarget::TreeTools => self.tree_tools_menu(),
            MenuTarget::TabList => (0..self.editor.tab_count())
                .map(|i| MenuEntry::Item(MenuCommand::ShowTab(i), true))
                .collect(),
            MenuTarget::TableSheets => (0..self.table_sheet_count())
                .map(|i| MenuEntry::Item(MenuCommand::ShowTableSheet(i), true))
                .collect(),
            MenuTarget::Lsp(id) => self.lsp_menu(*id, true),
            MenuTarget::LspProblems => self.lsp_problem_menu(),
            MenuTarget::LspActions => self.lsp_action_menu(),
            MenuTarget::LatexProblems => {
                let rc = [
                    MenuEntry::Separator,
                    MenuEntry::Item(MenuCommand::LatexRunRc, true),
                ];
                (0..self.latex_problem_count())
                    .map(|i| MenuEntry::Item(MenuCommand::LatexProblem(i), true))
                    .chain(rc.into_iter().filter(|_| self.latex_rc_skipped()))
                    .collect()
            }
            MenuTarget::DebugConfigs => {
                let choices = self.debug_choices();
                let folder = self.debug_config_folder().is_some();
                let mut entries: Vec<_> = (0..choices.len())
                    .map(|i| MenuEntry::Item(MenuCommand::DebugSelect(i), true))
                    .collect();
                if !entries.is_empty() {
                    entries.push(MenuEntry::Separator);
                }
                entries.push(MenuEntry::Item(MenuCommand::RunEdit, folder));
                entries
            }
            MenuTarget::DebugVariable(value) => {
                vec![MenuEntry::Item(MenuCommand::Copy, !value.is_empty())]
            }
            MenuTarget::RunConfigs => self.run_config_menu_entries(MenuCommand::RunEdit),
            MenuTarget::SearchHistory(_, queries) => {
                if queries.is_empty() {
                    vec![MenuEntry::Item(MenuCommand::EmptySearchHistory, false)]
                } else {
                    let mut entries: Vec<MenuEntry> = (0..queries.len())
                        .map(|i| MenuEntry::Item(MenuCommand::PickSearchHistory(i), true))
                        .collect();
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Item(MenuCommand::ClearSearchHistory, true));
                    entries
                }
            }
            MenuTarget::NewTabContext => {
                let mut entries = vec![
                    MenuEntry::Item(MenuCommand::NewUntitled, true),
                    MenuEntry::Item(MenuCommand::OpenFile, true),
                    MenuEntry::Item(MenuCommand::OpenFolder, true),
                ];
                if self.terminal_enabled() {
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Item(MenuCommand::NewEditorTerminal, true));
                }
                let recent = self
                    .state
                    .recent_files
                    .len()
                    .min(winc_config::RECENT_IN_MENU);
                if recent > 0 {
                    entries.push(MenuEntry::Separator);
                    let items = (0..recent)
                        .map(|i| MenuEntry::Item(MenuCommand::OpenRecentFile(i), true))
                        .collect();
                    entries.push(MenuEntry::Submenu(
                        t!("workspace-jump-list-recent-files").into(),
                        items,
                    ));
                }
                entries
            }
            MenuTarget::NewTab => {
                let mut entries = vec![
                    MenuEntry::Item(MenuCommand::NewUntitled, true),
                    MenuEntry::Item(MenuCommand::NewEditorTerminal, true),
                ];
                // 能选的 shell 不止一个时在下面列出，选一个用它新建终端。
                let shells = self.terminal_shell_list().len();
                if shells > 1 {
                    entries.push(MenuEntry::Separator);
                    let each = (0..shells).map(MenuCommand::NewEditorTerminalShell);
                    entries.extend(each.map(|command| MenuEntry::Item(command, true)));
                }
                entries
            }
            MenuTarget::TerminalShells => self.terminal_shell_menu_entries(),
            MenuTarget::TerminalMore(dock, shown_aux) => {
                if let Some(tab) = *shown_aux {
                    let mut entries = vec![MenuEntry::Item(
                        MenuCommand::MoveAuxTabs(!self.aux_tab_right(tab)),
                        true,
                    )];
                    if tab == crate::app::AuxTab::Outline {
                        entries.push(MenuEntry::Item(
                            MenuCommand::MoveOutline(winc_config::OutlinePosition::Sidebar),
                            true,
                        ));
                    }
                    if tab == crate::app::AuxTab::OpenEditors {
                        entries.push(MenuEntry::Item(
                            MenuCommand::MoveOpenEditors(winc_config::OutlinePosition::Sidebar),
                            true,
                        ));
                    }
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Item(MenuCommand::TerminalMaximize, true));
                    entries
                } else {
                    let mut entries = Vec::new();
                    if self.terminal_menu_shown() {
                        let shells = self.terminal_shell_menu_entries();
                        if !shells.is_empty() {
                            entries.push(MenuEntry::Submenu(
                                t!("terminal-shell-select").into(),
                                shells,
                            ));
                            entries.push(MenuEntry::Separator);
                        }
                    }
                    if self.editor.root().is_some() {
                        let edit_cmd = if self.run.has_explicit() {
                            MenuCommand::RunEdit
                        } else {
                            MenuCommand::RunInit
                        };
                        if self.run.list.is_empty() {
                            entries.push(MenuEntry::Item(edit_cmd, true));
                        } else {
                            entries.push(MenuEntry::Submenu(
                                t!("terminal-run-menu").into(),
                                self.run_config_menu_entries(edit_cmd),
                            ));
                        }
                        entries.push(MenuEntry::Separator);
                    }
                    if !self.terminal.other_dock_in_use() {
                        entries.push(MenuEntry::Item(MenuCommand::TerminalPosition(false), true));
                        entries.push(MenuEntry::Item(MenuCommand::TerminalPosition(true), true));
                        entries.push(MenuEntry::Separator);
                    }
                    entries.push(MenuEntry::Item(
                        MenuCommand::TerminalTabPosition(false),
                        true,
                    ));
                    entries.push(MenuEntry::Item(
                        MenuCommand::TerminalTabPosition(true),
                        true,
                    ));
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Item(MenuCommand::TerminalMaximize, true));
                    if self.terminal.tab().is_some() {
                        if !self
                            .hits
                            .terminal
                            .iter()
                            .any(|(_, hit)| *hit == crate::app::terminal::HeaderHit::Split)
                        {
                            entries.push(MenuEntry::Item(MenuCommand::SplitTerminal(None), true));
                        }
                        if self.terminal.other_dock_in_use() {
                            entries.push(MenuEntry::Item(
                                MenuCommand::MoveTerminalToDock(!self.dock_right(*dock)),
                                true,
                            ));
                        }
                        entries.push(MenuEntry::Item(MenuCommand::MoveTerminalToEditor, true));
                        entries.push(MenuEntry::Item(MenuCommand::RenameTerminal, true));
                        entries.push(MenuEntry::Item(MenuCommand::TerminalClear, true));
                        entries.push(MenuEntry::Item(MenuCommand::TerminalFind, true));
                    }
                    entries
                }
            }
            MenuTarget::TerminalPicker => {
                let mut entries = Vec::new();
                for (i, tab) in self.terminal.tabs.iter().enumerate() {
                    if i > 0 && (tab.pane_count() > 1 || self.terminal.tabs[i - 1].pane_count() > 1)
                    {
                        entries.push(MenuEntry::Separator);
                    }
                    let count = tab.pane_count();
                    if count <= 1 {
                        entries.push(MenuEntry::Item(MenuCommand::PickTerminal(i, None), true));
                    } else {
                        for at in 0..count {
                            entries.push(MenuEntry::Item(
                                MenuCommand::PickTerminal(i, Some(at)),
                                true,
                            ));
                        }
                    }
                }
                entries
            }
            MenuTarget::StatusPlaces(_) => self.location_menu(),
            MenuTarget::Ports(_, forwards, pending) => App::ports_menu(forwards, pending),
            MenuTarget::RebaseAction(_) => (crate::app::git::rebase::REBASE_ACTIONS.iter())
                .map(|&action| MenuEntry::Item(MenuCommand::RebaseAction(action), true))
                .collect(),
            // 以 `-` 开头的远程名不能推送，不列出。
            MenuTarget::FormRemote => (self.git.remotes.iter().enumerate())
                .filter(|(_, remote)| !remote.starts_with('-'))
                .map(|(i, _)| MenuEntry::Item(MenuCommand::FormRemote(i), true))
                .collect(),
            MenuTarget::LogFile(i, path) => {
                let in_worktree = self
                    .log_view()
                    .and_then(|v| v.compare.as_ref())
                    .is_some_and(|c| c.worktree);
                let restorable = self.log_file(*i).is_some_and(|f| {
                    if in_worktree {
                        f.change != winc_editor::git::Change::Added
                    } else {
                        f.change != winc_editor::git::Change::Deleted
                    }
                }) && self.log_file_revision(path).is_some();
                log_file_menu(
                    self.may_exist(path),
                    self.relative_path(path).is_some(),
                    self.can_reveal_file(path),
                    !in_worktree,
                    restorable,
                )
            }
            MenuTarget::LogCommits(oids) => {
                let enabled = self.log_commits_rewritable(oids);
                let pickable = self.log_commits_pickable(oids);
                let mut menu = vec![
                    MenuEntry::Item(MenuCommand::LogCherryPick, pickable),
                    MenuEntry::Item(MenuCommand::LogSquashCommits, enabled),
                    MenuEntry::Item(MenuCommand::LogDropCommit, enabled),
                ];
                if oids.len() == 2 {
                    menu.extend([
                        MenuEntry::Separator,
                        MenuEntry::Item(MenuCommand::LogCompareCommits, true),
                    ]);
                }
                menu
            }
            MenuTarget::CommitText { link, copy } => {
                let mut menu = Vec::new();
                if link.is_some() {
                    menu.push(MenuEntry::Item(MenuCommand::OpenLink, true));
                    menu.push(MenuEntry::Item(MenuCommand::CopyLinkUrl, true));
                }
                if link.is_some() && copy.is_some() {
                    menu.push(MenuEntry::Separator);
                }
                if copy.is_some() {
                    menu.push(MenuEntry::Item(MenuCommand::Copy, true));
                }
                menu
            }
            MenuTarget::LogCommit(oid) | MenuTarget::HistoryCommit(oid) => {
                let in_log = matches!(target, MenuTarget::LogCommit(_));
                let commit = self.log_commit(oid, in_log);
                let tags: Vec<&str> = (commit.iter().flat_map(|c| &c.refs))
                    .filter_map(crate::app::git::log::menus::tag_name)
                    .collect();
                // 指向这个提交的分支，各自的操作与分支面板中相同；分支列表属于提交视图所在的
                // 仓库，还没换过去（日志没有仓库）时不列出；提交历史就在该仓库中。
                let (held, stale) = (self.git.held_branches(), self.git.stale_branches());
                let all = &self.git.branches;
                let same = !in_log || self.active_log_root() == self.git.root.as_deref();
                let web = self.web_repo(None).is_some();
                let branches = (commit.iter().filter(|_| same).flat_map(|c| &c.refs))
                    .filter_map(|r| match r {
                        Ref::Head(name) | Ref::Branch(name) => {
                            all.iter().position(|b| !b.remote && b.name == *name)
                        }
                        Ref::Remote(name) => all.iter().position(|b| b.remote && b.name == *name),
                        _ => None,
                    })
                    .map(|i| {
                        let running = self.git.branch.running.is_some();
                        let ops = crate::app::git::branch::branch_ops(
                            i,
                            all,
                            &held,
                            &stale,
                            running,
                            !self.git.remotes.is_empty(),
                            web,
                        );
                        (all[i].name.clone(), ops)
                    })
                    .collect();
                let actions = self.log_commit_actions(oid, in_log);
                let branch = if same {
                    self.current_branch_label()
                } else {
                    "HEAD".to_owned()
                };
                log_commit_menu(actions, &branch, branches, &tags)
            }
            MenuTarget::LogColumns => self.log_columns_menu(),
            MenuTarget::LogDate => Self::log_date_menu(),
            // 目录菜单不经过这里（`App::open_crumb_menu`）。
            MenuTarget::Folder => return,
            MenuTarget::Location(path, worktree) => self.location_row_menu(path, *worktree),
            MenuTarget::BranchOps(index) => crate::app::git::branch::branch_ops(
                *index,
                &self.git.branches,
                &self.git.held_branches(),
                &self.git.stale_branches(),
                self.git.branch.running.is_some(),
                !self.git.remotes.is_empty(),
                self.web_repo(None).is_some(),
            ),
            MenuTarget::TagOps(index) => {
                crate::app::git::branch::tag_ops(*index, self.git.branch.running.is_some())
            }
        };

        // 菜单所指的文件在远端主机上：不列出只能在本机执行的项。
        let place = match &target {
            MenuTarget::Tree(path) => path.as_deref().or(self.editor.root()),
            MenuTarget::Tab(id) => self.document_file_target(*id),
            MenuTarget::CommitFile(_, paths) => paths.first().map(PathBuf::as_path),
            MenuTarget::LogFile(_, path) | MenuTarget::Repository(path) => Some(path.as_path()),
            _ => None,
        };
        let mut entries = match place {
            Some(path) if winc_backend::is_remote(path) => {
                let mounted = self.local_folder(path).is_some();
                without_local_only(entries, self.terminal_enabled(), mounted)
            }
            _ => entries,
        };

        let providers = self.add_open_with_menu(&target, &mut entries);
        self.add_plugin_menu(&target, &mut entries);

        // 菜单上显示的快捷键按菜单弹出的位置取：文件树中取文件树的键位，编辑区中取编辑区的键位，
        // 编辑 Markdown 时取 Markdown 的键位（「粘贴为纯文本」只在这里有键）。
        let context = match &target {
            MenuTarget::Tree(_) => Context::Tree,
            // 块把手菜单在可编辑的预览里弹出，键位按 Markdown 的算，写作命令的快捷键被关掉时
            // （分栏模式下 `markdown.shortcuts = false`）这些键不生效，菜单右侧也就不显示它们。
            MenuTarget::MarkdownBlock(..) if self.markdown_keys() => Context::Markdown,
            MenuTarget::Editor(_) | MenuTarget::Markdown { .. } if self.markdown_keys() => {
                Context::Markdown
            }
            MenuTarget::Editor(_)
            | MenuTarget::PageCopy(..)
            | MenuTarget::Diff(..)
            | MenuTarget::DiffGutter(..)
            | MenuTarget::Markdown { .. }
            | MenuTarget::MarkdownBlock(..)
            | MenuTarget::LogCommit(_)
            | MenuTarget::LogCommits(_) => Context::Editor,
            MenuTarget::Terminal(..)
            | MenuTarget::TerminalTab(..)
            | MenuTarget::TerminalMore(_, None) => Context::Terminal,
            MenuTarget::SearchResult(..) | MenuTarget::SearchDock(_) => Context::Panel,
            MenuTarget::CommitFile(..)
            | MenuTarget::CommitGroup(..)
            | MenuTarget::Repository(_) => Context::Changes,
            _ => Context::Other,
        };
        // 状态栏的菜单行为类似弹出式按钮：系统菜单把当前选中的项显示在被点击的位置上（可以超出
        // 窗口）；窗口内的菜单附在状态栏上方（见 `App::open_status_menu`）。
        #[cfg(target_os = "macos")]
        let at_checked = matches!(target, MenuTarget::Indent(_) | MenuTarget::LineEnding(_));
        // 拆分按钮的菜单：`at` 是菜单的右上角，菜单往左展开。
        let right_aligned = matches!(
            target,
            MenuTarget::CommitButton
                | MenuTarget::TabList
                | MenuTarget::TerminalMore(..)
                | MenuTarget::LatexProblems
                | MenuTarget::Locale
                | MenuTarget::NamedTheme(_)
                | MenuTarget::Whitespace
                | MenuTarget::BracketGuides(_)
                | MenuTarget::VimClipboard
                | MenuTarget::VimKey(_)
                | MenuTarget::OpenWorktree
                | MenuTarget::DebugLanguage(_)
                | MenuTarget::ToolMode(_)
                | MenuTarget::PullMode
                | MenuTarget::StartupView
                | MenuTarget::AiProtocol
                | MenuTarget::Proxy
                | MenuTarget::LogPlacement
                | MenuTarget::OpenFolderIn
                | MenuTarget::DropFolder
                | MenuTarget::TreeSortOrder
                | MenuTarget::SearchStyle
                | MenuTarget::AutoSave
                | MenuTarget::CursorStyle(_)
                | MenuTarget::PathSeparator(_)
                | MenuTarget::SmoothCaret
                | MenuTarget::Zoom
                | MenuTarget::BackgroundImage
                | MenuTarget::CommitPrompt
                | MenuTarget::BackgroundFit
                | MenuTarget::MarkdownDefaultView
                | MenuTarget::TextWidth
                | MenuTarget::SplitPreviewPosition
                | MenuTarget::OutlinePosition
                | MenuTarget::OpenEditorsPosition
                | MenuTarget::FilesEncoding
                | MenuTarget::DefaultLanguage
                | MenuTarget::TerminalPosition
                | MenuTarget::TerminalTabPosition
                | MenuTarget::OptionAsMeta
                | MenuTarget::RightClick
                | MenuTarget::TerminalTheme
                | MenuTarget::Font(_)
                | MenuTarget::LspServer(..)
                | MenuTarget::Tool(..)
        );
        // 设置中语言、字体等选项的菜单不窄于弹出它的控件。
        let control = match target {
            MenuTarget::DebugLanguage(id) => Some(Setting::DebugLanguage(id)),
            MenuTarget::Locale => Some(Setting::Language),
            MenuTarget::Whitespace => Some(Setting::RenderWhitespace),
            MenuTarget::BracketGuides(setting) | MenuTarget::ToolMode(setting) => Some(setting),
            MenuTarget::VimClipboard => Some(Setting::VimClipboard),
            MenuTarget::VimKey(c) => Some(Setting::VimKey(c)),
            MenuTarget::OpenWorktree => Some(Setting::GitOpenWorktree),
            MenuTarget::PullMode => Some(Setting::GitPullMode),
            MenuTarget::StartupView => Some(Setting::StartupView),
            MenuTarget::AiProtocol => Some(Setting::AiProtocol),
            MenuTarget::Proxy => Some(Setting::Proxy),
            MenuTarget::LogPlacement => Some(Setting::GitLogPlacement),
            MenuTarget::OpenFolderIn => Some(Setting::OpenFolderInNewWindow),
            MenuTarget::DropFolder => Some(Setting::DropFolder),
            MenuTarget::TreeSortOrder => Some(Setting::TreeSortOrder),
            MenuTarget::SearchStyle => Some(Setting::FindInFiles),
            MenuTarget::AutoSave => Some(Setting::AutoSave),
            MenuTarget::CursorStyle(setting) => Some(setting),
            MenuTarget::PathSeparator(setting) => Some(setting),
            MenuTarget::SmoothCaret => Some(Setting::SmoothCaret),
            MenuTarget::Zoom => Some(Setting::Zoom),
            MenuTarget::BackgroundImage => Some(Setting::BackgroundImage),
            MenuTarget::BackgroundFit => Some(Setting::BackgroundFit),
            MenuTarget::MarkdownDefaultView => Some(Setting::MarkdownDefaultView),
            MenuTarget::TextWidth => Some(Setting::TextWidth),
            MenuTarget::SplitPreviewPosition => Some(Setting::SplitPreviewPosition),
            MenuTarget::OutlinePosition => Some(Setting::OutlinePosition),
            MenuTarget::OpenEditorsPosition => Some(Setting::OpenEditorsPosition),
            MenuTarget::FilesEncoding => Some(Setting::FilesEncoding),
            MenuTarget::DefaultLanguage => Some(Setting::DefaultLanguage),
            MenuTarget::TerminalPosition => Some(Setting::TerminalPosition),
            MenuTarget::TerminalTabPosition => Some(Setting::TerminalTabPosition),
            MenuTarget::OptionAsMeta => Some(Setting::TerminalOptionAsMeta),
            MenuTarget::RightClick => Some(Setting::TerminalRightClick),
            MenuTarget::TerminalTheme => Some(Setting::TerminalTheme),
            MenuTarget::Font(setting) => Some(setting),
            _ => None,
        };
        let min_width = control
            .and_then(|setting| self.settings_layout().row(setting).map(|row| row.control.w))
            .unwrap_or(0.0);

        // 菜单项是否打勾、显示什么取决于目标，因此先记录目标，再准备菜单项。
        let (branches, stashes) = match target {
            MenuTarget::BranchOps(_) | MenuTarget::CommitMore => {
                (self.git.branches.to_vec(), self.git.stashes.clone())
            }
            MenuTarget::LogCommit(_) | MenuTarget::HistoryCommit(_) => {
                (self.git.branches.to_vec(), Vec::new())
            }
            MenuTarget::StashRow(_) | MenuTarget::StashList => {
                (Vec::new(), self.git.stashes.clone())
            }
            _ => Default::default(),
        };
        let tags = if matches!(target, MenuTarget::TagOps(_)) {
            self.git.tags.clone()
        } else {
            Vec::new()
        };
        let log_root = match target {
            MenuTarget::LogCommit(_) | MenuTarget::LogCommits(_) | MenuTarget::LogFile(..) => {
                self.active_log_root().map(Path::to_owned)
            }
            _ => None,
        };
        // 日期菜单和其余日志筛选面板一样在窗口内绘制。系统菜单不能预先选中一项，代码操作因此也在
        // 窗口内绘制。
        let in_window = matches!(
            target,
            MenuTarget::MarkdownBlock(..) | MenuTarget::LogDate | MenuTarget::LspActions
        );
        // 右键不一定移动焦点，菜单关闭后不能继续等待之前组合键的第二段。
        self.cancel_chord();
        self.overlays.context_menu = Some(ContextMenu {
            providers,
            log_root,
            target,
            entries: entries.clone(),
            branches,
            stashes,
            tags,
            paths: menu_paths,
            popup: None,
        });
        self.set_hover(Hover::None);

        if in_window
            || !cfg!(target_os = "macos")
            || self.window.handle.is_none()
            || self.discovering()
        {
            let rows = self.popup_rows(&entries, context, &mut 0);
            if let Some(menu) = &mut self.overlays.context_menu {
                let mut popup = PopupMenu::new(rows, at, right_aligned);
                popup.min_width = min_width;
                popup.above = above;
                if matches!(menu.target, MenuTarget::LspActions) {
                    popup.select_first();
                }
                menu.popup = Some(popup);
            }
            self.update_cursor_icon();
            self.request_redraw();
            return;
        }

        #[cfg(target_os = "macos")]
        let prepared = self.prepare_menu(&entries, context, &mut 0);

        // 菜单打开期间系统在跟踪菜单事件，窗口不会重绘，因此先把选中的行同步绘制一次，
        // 再弹出菜单。
        self.paint_now();

        #[cfg(target_os = "macos")]
        if let Some(window) = self.window.handle.clone() {
            let items: Vec<_> = prepared
                .iter()
                .map(|p| p.as_ref().map(Prepared::item))
                .collect();
            // 界面的逻辑像素乘以界面缩放倍数得到 `AppKit` 的点。
            let zoom = f64::from(self.zoom());
            let at = (f64::from(at.0) * zoom, f64::from(at.1) * zoom);
            let place = crate::macos::MenuPlace {
                at,
                at_checked,
                right_aligned,
                min_width: f64::from(min_width) * zoom,
                above: above.map(|edge| f64::from(edge + MENU_TOP_PADDING) * zoom),
            };
            let id = self.overlays.begin_native_menu();
            let proxy = self.link.proxy.clone();
            let shown = crate::macos::popup_menu(&window, &items, place, move || {
                if let Some(proxy) = &proxy {
                    let _ = proxy.send_event(UserEvent::NativeMenuClosed(id));
                }
            });
            if !shown && self.overlays.end_native_menu(id) {
                self.end_pane_hold_after_press();
            }
        }
    }
}

/// 终端标签菜单中切换关闭工作区后是否保持运行的一项，`on` 是当前的设置。
fn keep_terminal_entry(on: bool) -> MenuEntry {
    MenuEntry::Item(MenuCommand::KeepTerminal(!on), true)
}
