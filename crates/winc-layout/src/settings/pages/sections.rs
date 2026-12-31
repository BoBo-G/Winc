//! 设置页内的分组。组内顺序同时决定绘制和键盘遍历的顺序。

use super::*;
use Setting as S;

fn plain(items: Vec<Setting>) -> Section {
    Section { title: None, items }
}

fn group(title: &'static str, items: Vec<Setting>) -> Section {
    Section {
        title: Some(title),
        items,
    }
}

impl SettingsPage {
    /// 搜索和判断能否恢复默认值时也要遍历收起的子项。
    pub(in crate::settings) fn all_sections(self, listed: &Listed) -> Vec<Section> {
        match self {
            SettingsPage::Plugins => listed.plugin_sections(),
            SettingsPage::General => general(),
            SettingsPage::Appearance => appearance(listed),
            SettingsPage::Editor => editor(&listed.vim_keys),
            SettingsPage::Files => files(),
            SettingsPage::Markdown => markdown(),
            SettingsPage::Terminal => terminal(),
            SettingsPage::Git => git(listed, true),
            SettingsPage::Remote => remote(listed),
            SettingsPage::Debug => vec![
                group(
                    t!("settings-group-debug-languages"),
                    tools(
                        &listed.debug_languages,
                        S::DebugLanguage,
                        S::AddDebugLanguage,
                    ),
                ),
                group(
                    t!("settings-group-debug-adapters"),
                    tools(&listed.debug_adapters, S::DebugAdapter, S::AddDebugAdapter),
                ),
            ],
            SettingsPage::Modules => vec![plain(vec![
                S::GitModule,
                S::TerminalModule,
                S::RemoteModule,
                S::PluginsModule,
            ])],
            SettingsPage::Format => formatting(listed),
            SettingsPage::LanguageServices => language_services(listed),
            SettingsPage::Keys => Vec::new(),
            SettingsPage::Advanced => advanced(),
            SettingsPage::About => vec![
                plain(vec![S::Version]),
                group(
                    t!("settings-group-updates"),
                    vec![S::CheckUpdates, S::Updates],
                ),
                group(t!("settings-group-privacy"), vec![S::Telemetry]),
                group(
                    t!("settings-group-links"),
                    vec![
                        S::ReleaseNotes,
                        S::Website,
                        S::Repository,
                        S::Community,
                        S::Discord,
                        S::Sponsor,
                        S::License,
                    ],
                ),
            ],
        }
    }
}

fn general() -> Vec<Section> {
    // 「随最后一个窗口退出」只在 macOS 上列出：其他平台上关闭最后一个窗口总是退出。
    let mut closing = vec![S::ConfirmClose, S::CloseWhenEmpty];
    if cfg!(target_os = "macos") {
        closing.push(S::QuitOnLastWindowClose);
    }
    let mut sections = vec![
        group(t!("settings-group-language"), vec![S::Language]),
        group(
            t!("settings-group-launch"),
            vec![S::RestoreFolder, S::StartupView],
        ),
        group(
            t!("settings-group-window"),
            vec![
                S::RestoreWindow,
                S::OpenFolderInNewWindow,
                S::OpenFilesInNewWindow,
            ],
        ),
        group(t!("settings-group-closing"), closing),
        group(
            t!("settings-group-saving"),
            vec![S::AutoSave, S::HotExit, S::CloseWithoutSaving],
        ),
        group(
            t!("settings-group-recent"),
            vec![S::RecordRecentFolders, S::RecordRecentFiles],
        ),
        group(
            t!("settings-group-network"),
            vec![S::Proxy, S::ProxyGit, S::ProxyAi],
        ),
    ];
    // 只在 Windows 上列出；各文件类型的登记由安装程序写在当前用户之下时才能改。
    if cfg!(windows) {
        let mut items = vec![S::ExplorerMenu];
        if shell_types_available() {
            items.push(S::FileAssociations);
        }
        items.push(S::DefaultApps);
        sections.push(group(t!("settings-group-integration"), items));
    }
    sections.push(group(
        t!("settings-group-settings-file"),
        vec![
            S::OpenConfig,
            S::OpenProjectConfig,
            S::ExportSettings,
            S::ImportSettings,
        ],
    ));
    sections
}

fn appearance(listed: &Listed) -> Vec<Section> {
    let mut interface = vec![S::Zoom, S::StatusBar, S::Animations];
    let mut scrolling = vec![S::WheelZoom, S::MouseWheelSpeed];
    if cfg!(any(windows, target_os = "macos")) || listed.frame_callback {
        scrolling.push(S::SmoothScrolling);
    }
    if !cfg!(target_os = "macos") {
        interface.push(S::SystemTitleBar);
    }
    vec![
        group(t!("settings-group-theme"), {
            let mut rows = vec![S::Theme, S::ImportTheme];
            if let Some(replace) = listed.theme_import {
                rows.extend([S::ThemePreview, S::SaveTheme]);
                if replace {
                    rows.push(S::ReplaceTheme);
                }
                rows.push(S::CancelTheme);
            }
            rows
        }),
        // 两组下面各有「新建主题」，以该组选中的主题为起点。
        group(
            t!("settings-light-theme"),
            vec![S::LightTheme, S::NewTheme(false)],
        ),
        group(
            t!("settings-dark-theme"),
            vec![S::DarkTheme, S::NewTheme(true)],
        ),
        group(
            t!("settings-group-font"),
            vec![S::UiFont, S::UiSize, S::FontWeight],
        ),
        group(t!("settings-group-interface"), interface),
        group(t!("settings-group-scrolling"), scrolling),
        group(
            t!("settings-group-background"),
            vec![S::BackgroundImage, S::BackgroundFit, S::BackgroundOpacity],
        ),
    ]
}

pub(super) fn editor(vim_keys: &[char]) -> Vec<Section> {
    let mut groups = vec![
        group(
            t!("settings-group-font"),
            vec![
                S::EditorFont,
                S::EditorSize,
                S::EditorLineHeight,
                S::EditorFontWeight,
                S::EditorLigatures,
                S::ItalicComments,
            ],
        ),
        group(
            t!("settings-group-text"),
            vec![S::TabWidth, S::InsertSpaces, S::WordWrap],
        ),
        group(
            t!("settings-group-display"),
            vec![
                S::LineNumbers,
                S::Minimap,
                S::StickyScroll,
                S::UnsavedChanges,
                S::RenderWhitespace,
                S::EditorRulers,
            ],
        ),
        group(
            t!("settings-group-brackets"),
            vec![S::IndentGuides, S::BracketColorization, S::BracketGuides],
        ),
        group(
            t!("settings-group-cursor"),
            vec![S::CursorStyle, S::CursorBlinking, S::SmoothCaret],
        ),
        group(
            t!("settings-group-auto-pair"),
            AutoPair::ALL.into_iter().map(S::AutoPair).collect(),
        ),
        group(
            t!("settings-group-diagnostics"),
            vec![
                S::InlineDiagnostics,
                S::ColorDecorators,
                S::PreviewImagesOnHover,
            ],
        ),
        group(
            t!("settings-group-vim"),
            vec![
                S::VimMode,
                S::VimHelix,
                S::VimClipboard,
                S::VimFindBar,
                S::VimRelativeNumber,
                S::VimYankHighlight,
            ],
        ),
    ];
    if !vim_keys.is_empty() {
        groups.push(group(
            t!("settings-group-vim-keys"),
            vim_keys.iter().copied().map(S::VimKey).collect(),
        ));
    }
    groups
}

fn files() -> Vec<Section> {
    vec![
        group(
            t!("settings-group-new-files"),
            vec![S::DefaultLanguage, S::FilesEncoding],
        ),
        group(
            t!("settings-group-tabs"),
            vec![
                S::PreviewOnClick,
                S::FullTabNames,
                S::TabBarNavigation,
                S::TabActionCloseVisibility,
                S::MaxTabs,
            ],
        ),
        group(
            t!("settings-group-tree"),
            vec![
                S::TreeSortOrder,
                S::CompactFolders,
                S::AutoReveal,
                S::TreeStickyScroll,
                S::TreeGitStatus,
            ],
        ),
        group(
            t!("settings-group-file-actions"),
            vec![S::DropFolder, S::ConfirmDragAndDrop, S::ConfirmDelete],
        ),
        group(
            t!("settings-group-find"),
            vec![S::FindInFiles, S::FilesExclude],
        ),
        group(
            t!("settings-group-open-editors"),
            vec![S::OpenEditors, S::OpenEditorsPosition],
        ),
        group(
            t!("settings-group-outline"),
            vec![S::Outline, S::OutlinePosition],
        ),
    ]
}

fn markdown() -> Vec<Section> {
    vec![
        group(
            t!("settings-group-font"),
            vec![S::MarkdownFont, S::MarkdownSize],
        ),
        group(
            t!("settings-group-layout"),
            vec![
                S::MarkdownDefaultView,
                S::TextWidth,
                S::MarkdownFitTables,
                S::MarkdownAutoSpacing,
            ],
        ),
        group(
            t!("settings-group-writing"),
            vec![
                S::MarkdownShortcuts,
                S::MarkdownFocus,
                S::MarkdownTypewriter,
                S::MarkdownSelectionToolbar,
            ],
        ),
        group(
            t!("settings-group-rendering"),
            vec![
                S::MarkdownStrictBreaks,
                S::MarkdownFrontVertical,
                S::MarkdownNumberHeadings,
                S::RemoteImages,
            ],
        ),
        group(
            t!("settings-group-side-aids"),
            vec![S::MarkdownLineNumbers, S::MarkdownOutline, S::MarkdownDrag],
        ),
        group(
            t!("settings-group-images"),
            vec![S::MarkdownImageFolder, S::MarkdownImageName],
        ),
        group(
            t!("settings-group-latex"),
            vec![S::LatexPath, S::LatexFocus],
        ),
    ]
}

fn terminal() -> Vec<Section> {
    let mut input = vec![
        S::TerminalCopyOnSelect,
        S::TerminalRightClick,
        S::TerminalApplicationPriority,
    ];
    // 其他平台的 Alt 一律视为 Meta，不列出该项。
    if cfg!(target_os = "macos") {
        input.push(S::TerminalOptionAsMeta);
    }
    vec![
        group(
            t!("settings-group-shell"),
            vec![S::TerminalShell, S::TerminalStartFolder],
        ),
        group(
            t!("settings-group-session"),
            vec![
                S::TerminalConfirmClose,
                S::TerminalRestoreSession,
                S::TerminalRestoreOutput,
            ],
        ),
        group(
            t!("settings-group-panel"),
            vec![
                S::TerminalPosition,
                S::TerminalTabPosition,
                S::TerminalTheme,
            ],
        ),
        group(
            t!("settings-group-font"),
            vec![
                S::TerminalFont,
                S::TerminalSize,
                S::TerminalLineHeight,
                S::TerminalFontWeight,
            ],
        ),
        group(
            t!("settings-group-cursor"),
            vec![S::TerminalCursorStyle, S::TerminalCursorBlinking],
        ),
        group(t!("settings-group-behavior"), input),
        group(
            t!("settings-group-terminal-integration"),
            vec![
                S::TerminalPrompt,
                S::TerminalShellIntegration,
                S::TerminalMarkErrors,
                S::TerminalGitEditor,
            ],
        ),
    ]
}

pub(super) fn git(listed: &Listed, show_ai: bool) -> Vec<Section> {
    let mut groups = vec![
        group(
            t!("settings-group-git-basics"),
            vec![
                S::GitPath,
                S::GitScanDepth,
                S::GitOpenWorktree,
                S::GitTrustAllRepositories,
            ],
        ),
        group(
            t!("settings-group-git-changes"),
            vec![
                S::GitStagingArea,
                S::GitConfirmCommitAll,
                S::GitTree,
                S::GitLineCounts,
            ],
        ),
        group(
            t!("settings-group-git-history"),
            vec![
                S::GitCommitHistory,
                S::GitLogPlacement,
                S::GitLogAllBranches,
            ],
        ),
        group(
            t!("settings-group-diff"),
            vec![
                S::GitCombinedDiff,
                S::DiffInline,
                S::DiffAlign,
                S::DiffCollapse,
                S::DiffIndentHeuristic,
            ],
        ),
        group(
            t!("settings-group-blame"),
            vec![S::GitInlineBlame, S::GitInlineBlameHoverDelay],
        ),
        group(
            t!("settings-group-remote"),
            vec![
                S::GitPullMode,
                S::GitConfirmPush,
                S::GitRememberCredentials,
                S::GitAutoFetch,
            ],
        ),
    ];
    // 模型只用于生成提交信息，开启后再展开下方相关设置。
    let mut ai_rows = vec![S::GitGenerateCommitMessage];
    if show_ai {
        ai_rows.push(S::AiCommitPrompt);
    }
    groups.push(group(t!("settings-group-ai-commit"), ai_rows));
    if show_ai {
        let headers = listed.ai_headers.iter().map(|&name| S::AiHeader(name));
        groups.extend([
            group(
                t!("settings-group-ai-api"),
                vec![
                    S::AiBaseUrl,
                    S::AiApiKey,
                    S::AiProtocol,
                    S::AiModel,
                    S::AiReasoningEffort,
                    S::AiTimeout,
                    S::AiVerifyCertificate,
                ],
            ),
            // 与语言服务器页相同：没有请求头时只有「添加请求头…」。
            group(
                t!("settings-group-ai-headers"),
                headers.chain([S::AddAiHeader]).collect(),
            ),
        ]);
    }
    // 仓库列表可能很长，始终放在页尾，批量操作放在列表之前。
    let count = listed.git_trusted_repos.len();
    if count > 0 {
        let mut rows = Vec::new();
        if count >= 2 {
            rows.push(S::GitClearTrustedRepos);
        }
        rows.extend((0..count).map(S::GitTrustedRepo));
        groups.push(group(t!("settings-group-git-trusted"), rows));
    }
    groups
}

fn remote(listed: &Listed) -> Vec<Section> {
    let remote_env = listed.remote_env.iter().map(|&name| S::RemoteEnv(name));
    let mut sections = vec![
        group(
            t!("settings-group-sign-in"),
            vec![S::RemoteRememberPasswords],
        ),
        group(t!("settings-group-git"), vec![S::RemoteGitIdentity]),
        group(
            t!("settings-group-remote-defaults"),
            vec![S::RemoteServerDir],
        ),
        group(
            t!("settings-group-remote-env"),
            remote_env.chain([S::AddRemoteEnv]).collect(),
        ),
    ];
    // 打开的目录在远端主机上时列出这台主机的设置，标题中写明主机。
    if let Some(host) = listed.remote_host {
        let title = kept(&t!("settings-group-host", host = host));
        let env = listed.host_env.iter().map(|&name| S::HostEnv(name));
        sections.extend([
            group(title, vec![S::HostShell, S::HostServerDir]),
            group(
                t!("settings-group-host-env"),
                env.chain([S::AddHostEnv]).collect(),
            ),
        ]);
    }
    sections
}

fn tools(ids: &[&'static str], make: fn(&'static str) -> Setting, add: Setting) -> Vec<Setting> {
    ids.iter().map(|&id| make(id)).chain([add]).collect()
}

fn formatting(listed: &Listed) -> Vec<Section> {
    // 打开的目录在远端主机上时，格式化命令按主机编辑，组标题写明主机。修复命令只有
    // 全局的设置。
    let format_title = match listed.remote_host {
        Some(host) => kept(&t!("settings-section-format-tools-host", host = host)),
        None => t!("settings-section-format-tools"),
    };
    vec![
        group(
            t!("settings-group-on-save"),
            vec![
                S::TrimTrailingWhitespace,
                S::InsertFinalNewline,
                S::FormatOnSave,
                S::FixOnSave,
                S::OrganizeImportsOnSave,
                S::SkipOnSave,
            ],
        ),
        // 没有列出的语言时只有「添加语言…」，直接跟在组标题下面。
        group(
            format_title,
            tools(&listed.format, S::FormatCommand, S::AddLanguage),
        ),
        group(
            t!("settings-section-fix-tools"),
            tools(&listed.fix, S::FixCommand, S::AddFixLanguage),
        ),
    ]
}

fn language_services(listed: &Listed) -> Vec<Section> {
    let servers = listed.lsp.iter().map(|&(id, slot)| S::LspCommand(id, slot));
    // 与格式化页相同：远端主机上按主机编辑，组标题写明主机。
    let servers_title = match listed.remote_host {
        Some(host) => kept(&t!("settings-section-lsp-servers-host", host = host)),
        None => t!("settings-section-lsp-servers"),
    };
    let mut sections = vec![
        plain(vec![
            S::LspAutoStart,
            S::LspInlayHints,
            S::LspProblems,
            S::LspInitializeTimeout,
        ]),
        group(servers_title, servers.collect()),
    ];
    sections.retain(|section| !section.items.is_empty());
    sections.extend(listed.plugin_lsp_sections());
    sections
}

fn advanced() -> Vec<Section> {
    vec![
        group(
            t!("settings-group-editing"),
            vec![S::DragAndDrop, S::DetectLanguageOnPaste, S::WordSeparators],
        ),
        group(
            t!("settings-group-text-display"),
            vec![
                S::EditorFontFeatures,
                S::WholeLines,
                S::AlignColumns,
                S::RenderLineEndings,
                S::RenderControlCharacters,
            ],
        ),
        group(
            t!("settings-group-bracket-guides"),
            vec![S::BracketGuidesHorizontal, S::HighlightActiveBracketPair],
        ),
        group(
            t!("settings-group-scroll-hover"),
            vec![S::ScrollBeyondLastLine, S::ScrollbarWidth, S::HoverAbove],
        ),
        group(
            t!("settings-group-tab-actions"),
            vec![
                S::CloseTabOnDoubleClick,
                S::RenameOnTabClick,
                S::NewFileOnDoubleClick,
            ],
        ),
        group(
            t!("settings-group-panes"),
            vec![
                S::SplitPreviewPosition,
                S::OpenPlacesBeside,
                S::HttpResponseBeside,
            ],
        ),
        group(
            t!("settings-group-tree"),
            vec![S::TreeDetails, S::ExpandLongNames, S::TreeIndentGuides],
        ),
        group(
            t!("settings-group-paths"),
            vec![
                S::CopyPathSeparator,
                S::CopyRelativePathSeparator,
                S::FilesFallbackEncodings,
            ],
        ),
        group(
            t!("settings-group-vim"),
            vec![
                S::VimIgnoreCase,
                S::VimSmartCase,
                S::VimScrollOff,
                S::VimTimeoutLen,
                S::VimLeader,
            ],
        ),
        group(
            t!("settings-page-terminal"),
            vec![
                S::TerminalScrollback,
                S::TerminalMinimumContrast,
                S::TerminalBoldIsBright,
                S::TerminalFontFeatures,
                S::ExternalTerminal,
            ],
        ),
        group(
            t!("settings-group-dev-tools"),
            vec![S::GitWorktreeRoot, S::LspEnabled, S::DebugEnabled],
        ),
    ]
}
