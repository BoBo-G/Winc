//! 设置的分类：各页的标题、每页分组列出的设置项，以及每个设置项所在的页。

use std::sync::OnceLock;

use super::*;

mod sections;

static SHELL_TYPES_AVAILABLE: OnceLock<fn() -> bool> = OnceLock::new();

/// 注册判断 Windows「关联文件类型」设置项是否可用的回调。
pub fn set_shell_types_available(check: fn() -> bool) {
    let _ = SHELL_TYPES_AVAILABLE.set(check);
}

fn shell_types_available() -> bool {
    SHELL_TYPES_AVAILABLE.get().is_some_and(|check| check())
}

/// 设置的一个分类，对应左侧分类栏中的一项和右侧的一页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPage {
    /// 通用：界面语言、启动、窗口、保存、最近打开、网络代理、系统集成和设置文件。
    #[default]
    General,
    /// 外观：主题、界面字体与布局、滚动与缩放、背景图片。
    Appearance,
    /// 编辑器：编辑区的字体、文本、显示、括号、光标、自动配对和 Vim 模式。
    Editor,
    /// 文件：新建文件、标签页、文件树、文件操作、查找和侧栏列表。
    Files,
    /// Markdown：预览的版式、渲染和侧边辅助，写作辅助、粘贴图片和 LaTeX 程序。
    Markdown,
    /// 格式化：保存时的格式化和修复，以及各语言的工具命令。
    Format,
    /// 语言服务器：自动启动，以及各语言使用的服务器和检查结果。
    LanguageServices,
    /// 插件：已安装的插件及其权限。
    Plugins,
    /// Git：Git 模块的选项，以及生成提交信息所用的模型服务，模块关闭时不列出。
    Git,
    /// 终端：默认 shell、面板位置、字体、字号、字重和终端行为。
    Terminal,
    /// 调试：各调试适配器在本机的命令；模块关闭时不列出。
    Debug,
    /// 远程：SSH 远程的选项；模块关闭时不列出。
    Remote,
    /// 模块：可选模块的开关。
    Modules,
    /// 快捷键：只列出键位，不含设置项，整页由 [`KeysLayout`] 单独布局。
    Keys,
    /// 高级：编辑、显示、文件、终端和开发工具的细节选项。
    Advanced,
    /// 关于：版本、更新和相关链接。
    About,
}

/// 各模块的实际启用状态（分类、搜索、键盘导航），或动画中的显示比例（分类栏）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modules<T = bool> {
    /// Git 模块。
    pub git: T,
    /// 终端模块。
    pub terminal: T,
    /// 远程模块。
    pub remote: T,
    /// 插件模块。
    pub plugins: T,
    /// 语言服务器，自动模式下随可用的服务器变化。
    pub lsp: T,
    /// 调试，已计入终端模块的开关与自动模式下可用的调试适配器。
    pub debug: T,
}

impl<T> Modules<T> {
    /// 返回分类页对应的模块值；始终显示的页取 `always`。
    pub fn for_page(self, page: SettingsPage, always: T) -> T {
        match page {
            SettingsPage::Git => self.git,
            SettingsPage::Terminal => self.terminal,
            SettingsPage::Debug => self.debug,
            SettingsPage::LanguageServices => self.lsp,
            SettingsPage::Remote => self.remote,
            SettingsPage::Plugins => self.plugins,
            _ => always,
        }
    }
}

impl SettingsPage {
    /// 全部分类，顺序与分类栏从上到下的顺序一致。
    pub const ALL: [SettingsPage; 16] = [
        SettingsPage::General,
        SettingsPage::Appearance,
        SettingsPage::Editor,
        SettingsPage::Files,
        SettingsPage::Markdown,
        SettingsPage::Format,
        SettingsPage::LanguageServices,
        SettingsPage::Git,
        SettingsPage::Terminal,
        SettingsPage::Debug,
        SettingsPage::Remote,
        SettingsPage::Plugins,
        SettingsPage::Modules,
        SettingsPage::Keys,
        SettingsPage::Advanced,
        SettingsPage::About,
    ];

    /// 返回分类栏列出的分类，顺序同 [`Self::ALL`]，不含已关闭的模块的页。
    pub fn listed(modules: Modules) -> impl Iterator<Item = SettingsPage> {
        Self::ALL
            .into_iter()
            .filter(move |&page| modules.for_page(page, true))
    }

    /// 返回分类的稳定持久化键名，用于记住上次停留的分类页。
    pub fn key(self) -> &'static str {
        match self {
            SettingsPage::General => "general",
            SettingsPage::Appearance => "appearance",
            SettingsPage::Editor => "editor",
            SettingsPage::Files => "files",
            SettingsPage::Markdown => "markdown",
            SettingsPage::Format => "format",
            SettingsPage::LanguageServices => "languageServices",
            SettingsPage::Git => "git",
            SettingsPage::Terminal => "terminal",
            SettingsPage::Debug => "debug",
            SettingsPage::Remote => "remote",
            SettingsPage::Plugins => "plugins",
            SettingsPage::Modules => "modules",
            SettingsPage::Keys => "keys",
            SettingsPage::Advanced => "advanced",
            SettingsPage::About => "about",
        }
    }

    /// 按 [`Self::key`] 还原分类页；未知键名返回 `None`。
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.key() == key)
    }

    /// 返回分类的标题。
    pub fn title(self) -> &'static str {
        match self {
            SettingsPage::General => t!("settings-page-general"),
            SettingsPage::Appearance => t!("settings-page-appearance"),
            SettingsPage::Editor => t!("settings-page-editor"),
            SettingsPage::Files => t!("settings-page-files"),
            SettingsPage::Markdown => t!("settings-page-markdown"),
            SettingsPage::Format => t!("settings-page-format"),
            SettingsPage::LanguageServices => t!("settings-page-language-services"),
            SettingsPage::Plugins => t!("settings-page-plugins"),
            SettingsPage::Git => t!("settings-page-git"),
            SettingsPage::Terminal => t!("settings-page-terminal"),
            SettingsPage::Debug => t!("settings-page-debug"),
            SettingsPage::Remote => t!("settings-page-remote"),
            SettingsPage::Modules => t!("settings-page-modules"),
            SettingsPage::Keys => t!("settings-page-keys"),
            SettingsPage::Advanced => t!("settings-page-advanced"),
            SettingsPage::About => t!("settings-page-about"),
        }
    }

    /// 返回这一页的各组设置项，组内的项从上到下排列。
    ///
    /// 格式化页中每种语言占一行，Vim 分组下每个冲突的键占一行，由 `listed` 给出。
    pub fn sections(self, listed: &Listed) -> Vec<Section> {
        self.sections_with_fold(listed, None)
    }

    /// 收起时继续列出正在过渡的子项，其余各组仍从最新数据生成。
    pub(super) fn sections_with_fold(
        self,
        listed: &Listed,
        fold: Option<SettingsFold<'_>>,
    ) -> Vec<Section> {
        let parent = fold.map(|s| s.parent);
        let mut sections = match self {
            Self::Git => sections::git(
                listed,
                listed.ai_commit_enabled || parent == Some(Setting::GitGenerateCommitMessage),
            ),
            Self::Editor => {
                sections::editor(fold.map_or(listed.vim_keys.as_slice(), |f| f.vim_keys))
            }
            _ => self.all_sections(listed),
        };
        for section in &mut sections {
            section.items.retain(|&s| {
                let target = listed.details.visible_target(s);
                target == s || parent == Some(target)
            });
        }
        sections
    }

    /// 返回这一页的第一项；切换到这一页时选中第一项。
    pub fn first(self, listed: &Listed) -> Setting {
        match self {
            SettingsPage::Keys => Setting::KeySearch,
            SettingsPage::Plugins => Setting::PluginSearch,
            page => page.sections(listed)[0].items[0],
        }
    }
}

impl Setting {
    /// 返回该设置项所在的页。
    pub fn page(self) -> SettingsPage {
        use Setting as S;
        match self {
            S::Language
            | S::RestoreFolder
            | S::StartupView
            | S::RestoreWindow
            | S::OpenFolderInNewWindow
            | S::OpenFilesInNewWindow
            | S::RecordRecentFolders
            | S::RecordRecentFiles => SettingsPage::General,
            S::AutoSave
            | S::HotExit
            | S::CloseWithoutSaving
            | S::ConfirmClose
            | S::CloseWhenEmpty
            | S::QuitOnLastWindowClose => SettingsPage::General,
            S::Proxy | S::ProxyGit | S::ProxyAi => SettingsPage::General,
            S::CheckUpdates | S::Telemetry => SettingsPage::About,
            S::Theme | S::LightTheme | S::DarkTheme | S::UiFont | S::UiSize | S::FontWeight => {
                SettingsPage::Appearance
            }
            S::Zoom | S::StatusBar | S::Animations | S::SmoothScrolling | S::SystemTitleBar => {
                SettingsPage::Appearance
            }
            S::WheelZoom
            | S::MouseWheelSpeed
            | S::BackgroundImage
            | S::BackgroundFit
            | S::BackgroundOpacity
            | S::NewTheme(_)
            | S::ImportTheme
            | S::ThemePreview
            | S::SaveTheme
            | S::ReplaceTheme
            | S::CancelTheme => SettingsPage::Appearance,
            S::EditorFont
            | S::EditorSize
            | S::EditorLineHeight
            | S::EditorFontWeight
            | S::TabWidth
            | S::InsertSpaces
            | S::EditorLigatures
            | S::ItalicComments
            | S::LineNumbers
            | S::WordWrap
            | S::EditorRulers
            | S::Minimap
            | S::StickyScroll
            | S::RenderWhitespace
            | S::BracketColorization
            | S::IndentGuides
            | S::BracketGuides
            | S::UnsavedChanges
            | S::InlineDiagnostics
            | S::ColorDecorators
            | S::PreviewImagesOnHover
            | S::CursorStyle
            | S::SmoothCaret
            | S::CursorBlinking
            | S::AutoPair(_)
            | S::VimMode
            | S::VimClipboard
            | S::VimHelix
            | S::VimFindBar
            | S::VimRelativeNumber
            | S::VimYankHighlight
            | S::VimKey(_) => SettingsPage::Editor,
            S::DefaultLanguage
            | S::FilesEncoding
            | S::FullTabNames
            | S::TabBarNavigation
            | S::TabActionCloseVisibility
            | S::MaxTabs
            | S::PreviewOnClick
            | S::DropFolder
            | S::TreeSortOrder
            | S::TreeGitStatus
            | S::TreeStickyScroll
            | S::FilesExclude
            | S::CompactFolders
            | S::ConfirmDragAndDrop
            | S::ConfirmDelete
            | S::Outline
            | S::OutlinePosition
            | S::OpenEditors
            | S::OpenEditorsPosition
            | S::AutoReveal
            | S::FindInFiles => SettingsPage::Files,
            S::DragAndDrop
            | S::DetectLanguageOnPaste
            | S::WordSeparators
            | S::WholeLines
            | S::AlignColumns
            | S::RenderLineEndings
            | S::RenderControlCharacters
            | S::BracketGuidesHorizontal
            | S::HighlightActiveBracketPair
            | S::ScrollBeyondLastLine
            | S::ScrollbarWidth
            | S::HoverAbove
            | S::CloseTabOnDoubleClick
            | S::RenameOnTabClick
            | S::NewFileOnDoubleClick
            | S::SplitPreviewPosition
            | S::OpenPlacesBeside
            | S::HttpResponseBeside
            | S::TreeDetails
            | S::ExpandLongNames
            | S::TreeIndentGuides
            | S::CopyPathSeparator
            | S::CopyRelativePathSeparator
            | S::FilesFallbackEncodings
            | S::EditorFontFeatures
            | S::VimIgnoreCase
            | S::VimSmartCase
            | S::VimScrollOff
            | S::VimTimeoutLen
            | S::VimLeader
            | S::TerminalFontFeatures
            | S::TerminalScrollback
            | S::TerminalMinimumContrast
            | S::TerminalBoldIsBright
            | S::ExternalTerminal
            | S::GitWorktreeRoot
            | S::LspEnabled
            | S::DebugEnabled => SettingsPage::Advanced,
            S::ConfigKey(_) | S::ProjectConfigKey(_) => SettingsPage::General,
            S::MarkdownFont
            | S::MarkdownSize
            | S::MarkdownDefaultView
            | S::TextWidth
            | S::MarkdownFitTables
            | S::MarkdownAutoSpacing
            | S::MarkdownLineNumbers
            | S::MarkdownStrictBreaks
            | S::MarkdownFrontVertical
            | S::MarkdownOutline
            | S::MarkdownNumberHeadings
            | S::MarkdownDrag => SettingsPage::Markdown,
            S::RemoteImages | S::MarkdownShortcuts | S::MarkdownFocus | S::MarkdownTypewriter => {
                SettingsPage::Markdown
            }
            S::MarkdownSelectionToolbar | S::LatexPath | S::LatexFocus => SettingsPage::Markdown,
            S::MarkdownImageFolder | S::MarkdownImageName => SettingsPage::Markdown,
            S::TrimTrailingWhitespace | S::InsertFinalNewline => SettingsPage::Format,
            S::FormatOnSave | S::FixOnSave | S::SkipOnSave | S::FormatCommand(_) => {
                SettingsPage::Format
            }
            S::OrganizeImportsOnSave => SettingsPage::Format,
            S::FixCommand(_) | S::AddLanguage | S::AddFixLanguage => SettingsPage::Format,
            S::LspAutoStart
            | S::LspInlayHints
            | S::LspProblems
            | S::LspInitializeTimeout
            | S::LspCommand(..) => SettingsPage::LanguageServices,
            S::PluginValue(_, _, _, page) => page,
            S::TerminalShell | S::TerminalPosition | S::TerminalTabPosition | S::TerminalFont => {
                SettingsPage::Terminal
            }
            S::TerminalSize
            | S::TerminalLineHeight
            | S::TerminalFontWeight
            | S::TerminalCopyOnSelect => SettingsPage::Terminal,
            S::TerminalRightClick
            | S::TerminalTheme
            | S::TerminalCursorStyle
            | S::TerminalCursorBlinking => SettingsPage::Terminal,
            S::TerminalConfirmClose
            | S::TerminalStartFolder
            | S::TerminalPrompt
            | S::TerminalShellIntegration
            | S::TerminalMarkErrors
            | S::TerminalGitEditor => SettingsPage::Terminal,
            S::TerminalRestoreSession
            | S::TerminalRestoreOutput
            | S::TerminalApplicationPriority
            | S::TerminalOptionAsMeta => SettingsPage::Terminal,
            S::GitPath
            | S::GitOpenWorktree
            | S::GitLogPlacement
            | S::GitStagingArea
            | S::GitConfirmCommitAll
            | S::GitTree
            | S::DiffInline
            | S::DiffAlign
            | S::DiffCollapse
            | S::DiffIndentHeuristic => SettingsPage::Git,
            S::GitCombinedDiff | S::GitScanDepth => SettingsPage::Git,
            S::GitInlineBlame
            | S::GitInlineBlameHoverDelay
            | S::GitPullMode
            | S::GitConfirmPush
            | S::GitAutoFetch
            | S::GitLogAllBranches => SettingsPage::Git,
            S::GitCommitHistory | S::GitLineCounts => SettingsPage::Git,
            S::GitRememberCredentials
            | S::GitTrustAllRepositories
            | S::GitTrustedRepo(_)
            | S::GitClearTrustedRepos => SettingsPage::Git,
            S::GitGenerateCommitMessage
            | S::AiBaseUrl
            | S::AiApiKey
            | S::AiProtocol
            | S::AiModel
            | S::AiReasoningEffort
            | S::AiCommitPrompt
            | S::AiTimeout
            | S::AiVerifyCertificate
            | S::AiHeader(_)
            | S::AddAiHeader => SettingsPage::Git,
            S::ExplorerMenu | S::FileAssociations | S::DefaultApps => SettingsPage::General,
            S::OpenConfig | S::OpenProjectConfig | S::ExportSettings | S::ImportSettings => {
                SettingsPage::General
            }
            S::InstallPlugin
            | S::PluginSearch
            | S::PluginCategory
            | S::PluginUpdateAll
            | S::PluginCheckUpdates
            | S::GithubToken
            | S::Plugin(_)
            | S::PluginHeader(_)
            | S::PluginActions(_)
            | S::PluginBreadcrumb
            | S::PluginReset(..)
            | S::PluginResetAll(_)
            | S::PluginGlobalScope
            | S::PluginOwnSettings(_)
            | S::PluginProject
            | S::PluginProblem(..)
            | S::PluginRequired(..)
            | S::PluginDetails(_)
            | S::PluginProvides(_)
            | S::PluginRun(..)
            | S::PluginLog(_)
            | S::PluginShown(..)
            | S::PluginFilePage(..)
            | S::PluginRememberedEmpty(_)
            | S::PluginRememberedValue(..)
            | S::PluginEditInputs(_)
            | S::PluginForgetInputs(_)
            | S::PluginKeysNote(_)
            | S::PluginShownNote
            | S::PluginKey(..)
            | S::PluginsEmpty
            | S::PluginStarter
            | S::CommunityLoad
            | S::CommunityRefresh
            | S::CommunityStatus
            | S::CommunityRetry
            | S::CommunityPlugin(_) => SettingsPage::Plugins,
            S::GitModule | S::TerminalModule | S::RemoteModule | S::PluginsModule => {
                SettingsPage::Modules
            }
            S::DebugLanguage(_) | S::AddDebugLanguage | S::DebugAdapter(_) | S::AddDebugAdapter => {
                SettingsPage::Debug
            }
            S::RemoteRememberPasswords | S::RemoteGitIdentity => SettingsPage::Remote,
            S::RemoteServerDir
            | S::RemoteEnv(_)
            | S::AddRemoteEnv
            | S::HostShell
            | S::HostServerDir
            | S::HostEnv(_)
            | S::AddHostEnv => SettingsPage::Remote,
            S::Version | S::Updates | S::ReleaseNotes | S::Website | S::Repository => {
                SettingsPage::About
            }
            S::Community | S::Discord | S::Sponsor | S::License => SettingsPage::About,
            S::Keymap | S::KeyMatches | S::KeySearch => SettingsPage::Keys,
        }
    }
}

/// 返回搜索 `query` 时正文列出的各组：每页中名称、配置键或说明含有 `query` 的设置项
/// （[`Setting::matches`]）合为一组，以页名为标题，页名或组标题含有 `query` 时是该页或该组的
/// 全部设置项。命中收起的子项时一并列出控制它的主项。
pub fn search_sections(query: &str, listed: &Listed, modules: Modules) -> Vec<Section> {
    let query = query.trim().to_lowercase();
    let query = query.as_str();
    let named = move |title: &str| title.to_lowercase().contains(query);
    // 模型密钥应通过系统凭据控件填写。即使 Git 尚未开启，也能按键名找到模型设置。
    let include_ai =
        query.starts_with("ai.") || Setting::AiApiKey.label().eq_ignore_ascii_case(query);
    let pages = SettingsPage::listed(Modules {
        git: modules.git || include_ai,
        ..modules
    });
    let found = pages.map(|page| {
        let whole = named(page.title());
        let items: Vec<Setting> = if page == SettingsPage::Keys {
            let keymap = (whole || Setting::Keymap.matches(query)).then_some(Setting::Keymap);
            let commands = (winc_keymap::count_matches(query) > 0).then_some(Setting::KeyMatches);
            keymap.into_iter().chain(commands).collect()
        } else if page == SettingsPage::Plugins {
            listed.search_plugins(whole, named)
        } else {
            let items = page.all_sections(listed).into_iter().flat_map(|section| {
                let whole = whole || section.title.is_some_and(named);
                (section.items.into_iter())
                    .filter(|s| s.control() != SettingControl::Action)
                    // 插件模块开启时，插件的设置在插件页的结果中列出。
                    .filter(move |s| !(modules.plugins && matches!(s, Setting::PluginValue(..))))
                    .filter(move |s| {
                        let value = listed.plugin_value(*s);
                        whole
                            || s.matches(query)
                            || listed.names_server(*s, query)
                            || value.is_some_and(|v| named(&v.title) || named(&v.description))
                    })
            });
            // 主项位于子项之前。始终带上主项，切换开关时搜索结果不会移位。
            let mut rows = Vec::new();
            for item in items {
                if page == SettingsPage::Git && !modules.git && rows.is_empty() {
                    rows.push(Setting::GitModule);
                }
                if let Some(parent) = item.fold_parent()
                    && !rows.contains(&parent)
                {
                    rows.push(parent);
                }
                rows.push(item);
            }
            rows
        };
        Section {
            title: Some(page.title()),
            items,
        }
    });
    let mut groups = found.filter(|s| !s.items.is_empty()).collect();
    config_links::append(&mut groups, query);
    groups
}
