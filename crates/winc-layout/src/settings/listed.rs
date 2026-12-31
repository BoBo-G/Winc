//! 设置页中随状态列出的行。

use super::*;

/// 设置页中随状态列出的行：格式化页的各语言，Vim 分组下与快捷键冲突的键。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listed {
    /// 窗口可由合成器的帧回调驱动平滑滚动。
    pub frame_callback: bool,
    /// 决定各组是否展开的设置值，搜索时也列出收起的子项。
    pub details: SettingDetails,
    /// 「格式化工具」一组列出的语言 id。
    pub format: Vec<&'static str>,
    /// Some 表示有待导入的主题，值表示已有同名用户主题。
    pub theme_import: Option<bool>,
    /// 「修复工具」一组列出的语言 id。
    pub fix: Vec<&'static str>,
    /// 「服务器」一组列出的各行：（语言 id，该语言的第几个服务器）。语言包括配置了命令的、已安装的
    /// 插件提供服务器的，以及在设置中加入的。
    pub lsp: Vec<(&'static str, usize)>,
    /// 插件或用户为其选择了调试器的语言，以及刚由「添加语言」选中的语言。
    pub debug_languages: Vec<&'static str>,
    /// 「调试适配器」一组列出的适配器的类型。
    pub debug_adapters: Vec<&'static str>,
    /// 插件为各语言提供的服务器：（语言 id，服务器名称），搜索设置时按名称查找。
    pub lsp_names: Vec<(&'static str, String)>,
    /// 已安装的插件行数。
    pub plugins: usize,
    /// 各插件行的说明。
    pub plugin_details: Vec<String>,
    /// 各插件声明的设置项列表。
    pub plugin_values: Vec<Vec<PluginValueRow>>,
    /// 各插件记住的运行时输入展示数据。
    pub plugin_inputs: Vec<PluginInputsListed>,
    /// 当前展开详情的插件序号。
    pub plugin_page: Option<usize>,
    /// 各插件详情页的头部与状态展示数据。
    pub plugin_details_page: Vec<PluginPageRow>,
    /// 当前项目名称（用于插件输入作用域说明）。
    pub plugin_project: Option<String>,
    /// 各插件的详细说明段落。
    pub plugin_detail_text: Vec<String>,
    /// 各插件设置页「提供」一组列出的贡献。
    pub plugin_provides: Vec<Vec<ProvidesLine>>,
    /// 各插件设置页「后台命令」一组的内容。
    pub plugin_runs: Vec<PluginRunsListed>,
    /// 打开着的插件设置页「按钮与命令」一组的各行。
    pub plugin_shown: Vec<PluginShownLine>,
    /// 打开着的插件未开启时「按钮与命令」一组标题下方的说明。
    pub plugin_shown_note: Option<String>,
    /// 打开着的插件设置页「打开文件」一组的各行。
    pub plugin_file_pages: Vec<PluginFilePageLine>,
    /// 插件页当前搜索词（已转小写）。
    pub plugin_filter: String,
    /// 插件页当前筛选的分类，`None` 时不按分类筛选。
    pub plugin_category: Option<winc_config::plugin::Category>,
    /// 插件页当前主标签（已安装 / 市场）。
    pub plugin_tab: PluginTab,
    /// 「市场」右侧详情区的当前子标签（详情 / 包含插件）。
    pub market_detail_tab: MarketDetailTab,
    /// 「已安装」右侧详情区的当前子标签（概览 / 设置 / 快捷键 / 运行记录）。
    pub installed_detail_tab: InstalledDetailTab,
    /// 「市场」分栏中当前选中的社区插件序号。
    pub selected_community: usize,
    /// 「已安装」分栏中当前选中的已安装插件序号。
    pub selected_installed: usize,
    /// 符合搜索词和分类的已安装插件序号。
    pub installed_matches: Vec<usize>,
    /// 已安装插件行的显示顺序：开启的插件在前，其余在后，各组内保持插件目录中的顺序。
    pub installed_order: Vec<usize>,
    /// 符合搜索词和分类的市场插件序号。
    pub community_matches: Vec<usize>,
    /// 市场插件列表当前加载状态。
    pub community: CommunityView,
    /// 各插件设置页中「快捷键」一组列出的行。
    pub plugin_keys: Vec<PluginKeysListed>,
    /// 插件设置页「需要的程序」一组列出的行，在后台查找后更新查找结果。
    pub plugin_required: Option<RequiredListed>,
    /// 「快捷键冲突」一组列出的键：与 `Ctrl` 组合、Vim 有命令、编辑区也有快捷键的字符。Vim
    /// 模式关闭时为空，不列出这一组。
    pub vim_keys: Vec<char>,
    /// 「生成提交信息」开关是否开启：关闭时隐藏提交信息提示词、AI 接口与请求头设置。
    pub ai_commit_enabled: bool,
    /// 「请求头」一组列出的请求头名称，即 `ai.headers` 中的各项，按名称排列。
    pub ai_headers: Vec<&'static str>,
    /// 插件为某些语言开启了保存时格式化时「保存时格式化」一行的说明。
    pub format_on_save_note: Option<String>,
    /// 打开的目录所在的远端主机（连接时输入的写法），在本机时为 `None`。为 `Some` 时远程页列出
    /// 这台主机的设置，格式化页和语言服务器页编辑这台主机的命令。
    pub remote_host: Option<&'static str>,
    /// 「默认环境变量」一组列出的变量名，即 `remote.env` 中的各项，按名称排列。
    pub remote_env: Vec<&'static str>,
    /// 「环境变量」一组列出的变量名，即 `remote_host` 的 `env` 中的各项，按名称排列。
    pub host_env: Vec<&'static str>,
    /// 已信任的 Git 仓库列表：（目录名，完整路径），用于 Git 设置页撤销单个或清除全部。
    pub git_trusted_repos: Vec<(String, String)>,
}

/// 主项的状态由应用层一次性读出，布局与键盘导航使用同一份值。
const PARENTS: [Setting; 7] = [
    Setting::VimMode,
    Setting::VimIgnoreCase,
    Setting::BackgroundImage,
    Setting::Outline,
    Setting::OpenEditors,
    Setting::GitInlineBlame,
    Setting::TerminalRestoreSession,
];

/// 设置页中控制子项显隐的状态。只影响普通浏览，收起不改变子项的值。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SettingDetails([bool; PARENTS.len()]);

impl SettingDetails {
    /// 按当前配置读取各主项的展开状态。
    pub fn read(enabled: impl FnMut(Setting) -> bool) -> Self {
        Self(PARENTS.map(enabled))
    }

    /// 只有当前页的子项发生变化时才需要调整滚动位置。
    pub fn changed_on(self, previous: Self, page: SettingsPage) -> bool {
        PARENTS
            .iter()
            .enumerate()
            .any(|(i, parent)| self.0[i] != previous.0[i] && parent.page() == page)
    }

    fn expanded(self, parent: Setting) -> Option<bool> {
        PARENTS.iter().position(|p| *p == parent).map(|i| self.0[i])
    }

    /// 子项已收起时改为选中主项。
    pub fn visible_target(self, setting: Setting) -> Setting {
        setting
            .inline_parent()
            .filter(|&parent| self.expanded(parent) == Some(false))
            .unwrap_or(setting)
    }
}

impl Setting {
    /// 与主项在同一组内、缩进一级的子项。
    pub(super) fn inline_parent(self) -> Option<Self> {
        use Setting as S;
        Some(match self {
            S::VimHelix
            | S::VimClipboard
            | S::VimFindBar
            | S::VimRelativeNumber
            | S::VimYankHighlight => S::VimMode,
            S::VimSmartCase => S::VimIgnoreCase,
            S::BackgroundFit | S::BackgroundOpacity => S::BackgroundImage,
            S::OutlinePosition => S::Outline,
            S::OpenEditorsPosition => S::OpenEditors,
            S::GitInlineBlameHoverDelay => S::GitInlineBlame,
            S::TerminalRestoreOutput => S::TerminalRestoreSession,
            _ => return None,
        })
    }

    /// 还包括跨组的冲突键、提交信息和接口设置。
    pub(super) fn fold_parent(self) -> Option<Self> {
        match self {
            Self::VimKey(_) => Some(Self::VimMode),
            _ if self.is_ai_detail() => Some(Self::GitGenerateCommitMessage),
            _ => self.inline_parent(),
        }
    }
}

/// 设置项和组标题只保存 `&'static str`，[`kept`] 交出的文字记在这里，同一文字只保留一份。
static KEPT: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// 返回与 `text` 相同、在程序运行期间一直有效的文字。用于随配置变化的名称（请求头、环境变量、
/// 主机），数量以用户填写过的文字为限。
pub fn kept(text: &str) -> &'static str {
    let mut known = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&found) = known.iter().find(|&&found| found == text) {
        return found;
    }
    let found: &'static str = text.to_owned().leak();
    known.push(found);
    found
}

impl Listed {
    /// 普通浏览时的目标行。Vim 快捷键冲突也可能因切换模式或键位方案而消失。
    pub fn visible_target(&self, setting: Setting) -> Setting {
        match setting {
            _ if !self.ai_commit_enabled && setting.is_ai_detail() => {
                Setting::GitGenerateCommitMessage
            }
            Setting::ConfigKey(_) => Setting::OpenConfig,
            Setting::ProjectConfigKey(_) => Setting::OpenProjectConfig,
            Setting::VimKey(c) if !self.vim_keys.contains(&c) => Setting::VimMode,
            _ => self.details.visible_target(setting),
        }
    }

    /// 可展开的主项返回其当前状态，其他行返回 `None`。
    pub fn expanded(&self, parent: Setting) -> Option<bool> {
        if parent == Setting::GitGenerateCommitMessage {
            Some(self.ai_commit_enabled)
        } else {
            self.details.expanded(parent)
        }
    }

    /// 优先选中配置键完全相符的项。首行只是为子项补列的主项时，回车应操作子项。
    pub fn search_target(&self, items: &[Setting], query: &str) -> Option<Setting> {
        let query = query.trim();
        if let Some(&exact) = items.iter().find(|s| s.matches_key(query)) {
            return Some(exact);
        }
        let first = *items.first()?;
        // Git 关闭时，API 密钥前同时列出模块和生成提交信息两个开关。
        let parent = if first == Setting::GitModule
            && items.get(1) == Some(&Setting::GitGenerateCommitMessage)
        {
            Setting::GitGenerateCommitMessage
        } else {
            first
        };
        if self.expanded(parent).is_some() {
            let query = query.to_lowercase();
            if let Some(matched) = items
                .iter()
                .copied()
                .find(|&s| (s == parent || s.fold_parent() == Some(parent)) && s.matches(&query))
            {
                return Some(matched);
            }
        }
        Some(first)
    }

    /// 语言服务器的一行 `setting` 的语言是否有名称含有 `query`（小写）的服务器。
    pub(super) fn names_server(&self, setting: Setting, query: &str) -> bool {
        matches!(setting, Setting::LspCommand(id, _) if (self.lsp_names.iter())
            .any(|(language, name)| *language == id && name.to_lowercase().contains(query)))
    }

    /// 返回设置项的说明，含插件提供的说明、保存时格式化的提示和已信任仓库的路径。
    pub fn description(&self, setting: Setting) -> Option<Cow<'_, str>> {
        match (setting, &self.format_on_save_note) {
            (Setting::PluginValue(..), _) => self
                .plugin_value(setting)
                .map(|value| Cow::Borrowed(value.description.as_str())),
            (Setting::FormatOnSave, Some(note)) => Some(Cow::Borrowed(note)),
            (Setting::GitTrustedRepo(i), _) => self
                .git_trusted_repos
                .get(i)
                .map(|(_, path)| Cow::Borrowed(path.as_str())),
            _ => setting.description(),
        }
    }
}
