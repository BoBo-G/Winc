//! 调试模块：按 `.winc/run.json` 的 `debug` 列表或当前文件启动调试适配器，设置断点、单步执行，在
//! 辅助栏的面板中列出调用栈、变量和输出。模块默认关闭，关闭时不启动进程，也不显示断点。
//!
//! 适配器和被调试的程序都运行在项目所在的主机上（本机、WSL 发行版或 SSH 主机），见 `launch.rs`。
//! 适配器由插件或用户设置提供，读完插件之前开始的调试等到读完后继续。
//! 会话中适配器的事件由 `session.rs` 处理，面板的标签和输入由 `panel.rs` 处理。配置来自项目，
//! 第一次使用和内容改变后都要用户确认。

mod draft;
mod launch;
mod panel;
mod selection;
mod session;

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use winc_config::{DebugConfig, run_configs_path};
use winc_i18n::t;

use winc_lsp::dap;
use winc_pty::width::cells;

use super::*;
use crate::app::lifecycle::alert::AlertButton;

pub(crate) use draft::{Added, Draft, Drafted};
pub(crate) use launch::Adapter;
use launch::{host_platform, host_text, launch_arguments, project_root, uses};
pub(crate) use panel::{CONSOLE_PAD, DebugHit, DebugPanel, PANE_PAD, PANE_TITLE};
use selection::FileDebugger;
pub(crate) use session::{Node, Row, State};
use session::{Session, debuggee_tab};

/// 输出保留的行数上限：超出时丢弃最早的行。
const CONSOLE_LINES: usize = 5000;
/// 输出中一行的长度上限（字节），更长的在此处换行。
const CONSOLE_LINE: usize = 4096;

/// 确认框中启动参数的行数和字符数上限：更多的以省略号代替，命令和按钮留在窗口中。
const CONFIRM_LINES: usize = 20;
const CONFIRM_CHARS: usize = 1200;

/// 单步执行的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// 执行完当前行，不进入其中调用的函数。
    Over,
    /// 进入当前行调用的函数。
    Into,
    /// 执行到当前函数返回。
    Out,
}

/// 一个调试配置和它所属的目录。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DebugEntry {
    pub folder: PathBuf,
    pub config: DebugConfig,
    /// 调试当前文件的临时配置，不在配置文件中。
    pub file: bool,
    /// 开始调试时的当前文件，重新开始时仍使用它。
    pub target: Option<PathBuf>,
}

/// 输出中的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsoleLine {
    pub text: String,
    /// 来自标准错误，或说明会话出错。
    pub error: bool,
    /// 文字占的格数。
    width: usize,
    /// 以换行结束，后面的输出另起一行。
    ended: bool,
}

impl ConsoleLine {
    /// 返回每行 `columns` 格时显示成的行数。
    pub fn rows(&self, columns: usize) -> usize {
        self.width.div_ceil(columns).max(1)
    }
}

/// 等插件读好后继续的操作。
type Waiting = Box<dyn FnOnce(&mut App)>;

/// 调试开始前等待的构建或终端。保存创建时的标签名，切换界面语言后仍能找到同一终端。
struct PendingLaunch {
    entry: DebugEntry,
    name: String,
    terminal: bool,
}

/// 窗口的调试状态。
#[derive(Default)]
pub(crate) struct Debugger {
    /// 各目录配置文件中的调试配置，与运行配置一起读取。
    pub entries: Vec<DebugEntry>,
    /// 选中的配置所属的目录和名字。未选择时使用第一项，选中当前文件时名字为空。
    pub(super) selected: Option<(PathBuf, String)>,
    /// 主会话在前，其后是它的子会话，没有在调试时为空。
    sessions: Vec<Session>,
    /// 正在显示的会话的下标。
    focus: usize,
    /// 显示的位置每次改变后加一，用于忽略此前请求的跳转。
    visit: u64,
    /// 由调试器跳转到调用栈帧，或由插件打开项目外文件时新打开的标签（不写入最近打开的文件列表）。
    opened: HashSet<DocumentId>,
    building: Option<PendingLaunch>,
    /// 会话结束后重新开始的配置。
    restart: Option<DebugEntry>,
    /// 等插件读好后继续的操作，和请求时打开的目录。
    waiting: Option<(Option<PathBuf>, Waiting)>,
    console: VecDeque<ConsoleLine>,
    pub panel: DebugPanel,
}

impl Debugger {
    /// 记录由调试器或插件新打开的标签，避免标准库等外部源码进入最近文件列表。
    pub(in crate::app) fn record_opened(&mut self, id: DocumentId) {
        self.opened.insert(id);
    }

    /// 文档 `id` 是否是由调试器或插件新打开的标签。
    pub(in crate::app) fn has_opened(&self, id: DocumentId) -> bool {
        self.opened.contains(&id)
    }

    /// 标签关闭后移除其打开记录。
    pub(in crate::app) fn forget_opened(&mut self, id: DocumentId) {
        self.opened.remove(&id);
    }

    /// 返回输出的各行，最早的在前。
    pub fn console(&self) -> &VecDeque<ConsoleLine> {
        &self.console
    }

    /// 返回输出的全部文字。
    fn console_text(&self) -> String {
        let lines = self.console.iter().map(|line| line.text.as_str());
        lines.collect::<Vec<_>>().join("\n")
    }

    /// 在输出末尾添加 `text`，其中的控制序列和控制字符去掉。
    fn print(&mut self, text: &str, error: bool) {
        let text = winc_pty::strip_ansi(text).replace('\t', "    ");
        for c in text.chars().filter(|&c| c == '\n' || !c.is_control()) {
            let open = (self.console.back()).is_some_and(|last| {
                !last.ended && last.error == error && last.text.len() < CONSOLE_LINE
            });
            if !open {
                self.measure_console();
                self.console.push_back(ConsoleLine {
                    text: String::new(),
                    error,
                    width: 0,
                    ended: false,
                });
            }
            let Some(last) = self.console.back_mut() else {
                return;
            };
            if c == '\n' {
                last.ended = true;
            } else {
                last.text.push(c);
            }
        }
        self.measure_console();
        while self.console.len() > CONSOLE_LINES {
            self.console.pop_front();
        }
    }

    /// 量出最后一行占的格数，表情符号等由几个字符组成的字合起来计算。
    fn measure_console(&mut self) {
        if let Some(last) = self.console.back_mut() {
            last.width = cells(&last.text).map(|(_, width)| width).sum();
        }
    }

    /// 在输出末尾添加一行说明。
    fn note(&mut self, text: &str, error: bool) {
        if let Some(last) = self.console.back_mut() {
            last.ended = true;
        }
        self.print(text, error);
        self.print("\n", error);
    }
}

/// 记录用户同意使用配置 `entry` 时使用的键，与同名的运行配置分开。
fn trust_key(entry: &DebugEntry) -> PathBuf {
    let mut key = run_configs_path(&entry.folder).into_os_string();
    key.push(std::path::MAIN_SEPARATOR_STR);
    key.push("debug:");
    key.push(&entry.config.name);
    PathBuf::from(key)
}

impl App {
    /// 是否可以调试。被调试的程序在终端中运行，须启用终端模块。`debug.enabled` 没有写明时，插件或
    /// 用户的设置提供了调试适配器即可以调试。
    pub(crate) fn debug_enabled(&self) -> bool {
        self.debug_enabled_with(self.contributions())
    }

    /// 插件提供的内容为 `active` 时是否可以调试，见 [`App::debug_enabled`]。
    pub(in crate::app) fn debug_enabled_with(
        &self,
        active: Option<&crate::app::plugins::Contributions>,
    ) -> bool {
        self.terminal_enabled()
            && self.config.debug_enabled.unwrap_or_else(|| {
                active.is_some_and(|active| active.has_debuggers())
                    || !self.config.debug_adapters.is_empty()
                    || self
                        .config
                        .debug_languages
                        .values()
                        .any(|name| !name.is_empty())
            })
    }

    /// 能否调试改变后更新本窗口，不能时结束会话并关掉面板。
    pub(in crate::app) fn debug_module_changed(&mut self) {
        if !self.debug_enabled() {
            self.discard_debugging();
            self.debug.console.clear();
        }
        self.relayout();
        self.request_redraw();
    }

    /// 立即结束会话和被调试的程序并关掉面板，不等待适配器应答。
    pub(in crate::app) fn discard_debugging(&mut self) {
        self.debug.restart = None;
        self.debug.waiting = None;
        self.cancel_debug_build();
        self.stop_debuggee();
        self.drop_debug_session();
        self.close_debug_tab();
    }

    /// 退出应用前同步终止所有调试适配器，避免子进程在主进程退出后残留。
    pub(in crate::app) fn shutdown_debugging(&mut self) {
        self.debug.restart = None;
        self.cancel_debug_build();
        self.stop_debuggee();
        for session in &mut self.debug.sessions {
            session.shutdown();
        }
        self.debug.sessions.clear();
        self.debug.focus = 0;
        self.debug.visit += 1;
    }

    /// 是否有调试会话。
    pub(crate) fn debugging(&self) -> bool {
        !self.debug.sessions.is_empty()
    }

    /// 是否在等待构建完成或调试终端就绪。
    pub(crate) fn debug_building(&self) -> bool {
        self.debug.building.is_some()
    }

    /// 是否正在等待官方调试插件安装或加载完成后开始调试。
    pub(crate) fn debug_waiting(&self) -> bool {
        self.debug.waiting.is_some()
    }

    /// 停止启动前的构建或调试终端。
    fn cancel_debug_build(&mut self) {
        if let Some(pending) = self.debug.building.take() {
            self.stop_run_tab(&pending.entry.folder, &pending.name);
            self.request_redraw();
        }
    }

    /// 程序是否停下，可以继续或单步执行。
    pub(crate) fn debug_stopped(&self) -> bool {
        matches!(self.debug.state(), Some(State::Stopped { .. }))
    }

    /// 当前标签能否设置断点：是磁盘上的文件，并以文本显示。
    pub(crate) fn takes_breakpoints(&self) -> bool {
        let doc = self.editor.active();
        self.debug_enabled()
            && doc.is_some_and(|doc| doc.shows_text() && doc.title.is_none() && doc.path.is_some())
    }

    /// 当前标签能否设置断点，并且有调试器适用于它的语言。
    pub(crate) fn debugs_active_file(&self) -> bool {
        let Some(doc) = self.editor.active().filter(|_| self.takes_breakpoints()) else {
            return false;
        };
        let language = doc.highlighter.language().id;
        let Some(folder) = doc.path.as_deref().and_then(Path::parent) else {
            return false;
        };
        match self.file_debugger(folder, language) {
            FileDebugger::Disabled | FileDebugger::None => false,
            FileDebugger::Missing(name) => self.debugger_plugin(name, Some(language)).is_some(),
            _ => true,
        }
    }

    /// 能否开始或继续调试：程序运行途中或正在执行调试前构建时不能。
    pub(in crate::app) fn can_start_debugging(&self) -> bool {
        self.debug_stopped()
            || !self.debugging()
                && !self.debug_building()
                && (self.editor.root().is_some()
                    || self.editor.active().is_some_and(|doc| doc.path.is_some()))
    }

    /// 文件 `doc` 的语言有能直接调试文件的适配器时，返回调试它的配置。
    fn debug_file_entry(&self, doc: Option<&winc_editor::Document>) -> Option<DebugEntry> {
        let doc = doc?;
        let path = doc.path.as_deref()?;
        let language = doc.highlighter.language().id;
        let workspace = self.editor.workspace.as_ref();
        let folder = (workspace.and_then(|workspace| workspace.folder_of(path)))
            .or_else(|| path.parent())?;
        let FileDebugger::File(name, program) = self.file_debugger(folder, language) else {
            return None;
        };
        let program = winc_config::Json::String(program.to_owned());
        Some(DebugEntry {
            folder: folder.to_path_buf(),
            config: DebugConfig {
                name: winc_editor::display_name(path).into_owned(),
                adapter: name.to_owned(),
                attach: false,
                build: None,
                command: None,
                arguments: [("program".to_owned(), program)].into(),
            },
            file: true,
            target: None,
        })
    }

    /// 返回可以选择的调试配置：配置文件中的在前，其后是当前文件。
    pub(crate) fn debug_choices(&self) -> Vec<DebugEntry> {
        self.debug_choices_for(self.editor.active())
    }

    /// 同 [`App::debug_choices`]，以 `doc` 为当前文件。
    fn debug_choices_for(&self, doc: Option<&winc_editor::Document>) -> Vec<DebugEntry> {
        let mut list = self.debug.entries.clone();
        list.extend(self.debug_file_entry(doc));
        list
    }

    /// 返回配置 `entry` 显示的名字，配置来自不止一个目录时前面加上目录名。
    pub(crate) fn debug_label(&self, entry: &DebugEntry) -> String {
        let name = entry.config.name.as_str();
        if entry.file || self.debug.entries.iter().all(|e| e.folder == entry.folder) {
            return name.to_owned();
        }
        format!("{} · {name}", winc_editor::display_name(&entry.folder))
    }

    /// 返回选中的配置所属的打开的目录，没有配置时为打开的目录。
    pub(crate) fn debug_config_folder(&self) -> Option<PathBuf> {
        let choices = self.debug_choices();
        let chosen = self.debug_choice(&choices).map(|index| &choices[index]);
        let folder = chosen.map(|entry| entry.folder.as_path());
        let workspace = self.editor.workspace.as_ref()?;
        (workspace.folders().find(|open| Some(*open) == folder))
            .or_else(|| self.editor.root())
            .map(Path::to_path_buf)
    }

    /// 返回选中的配置在 [`App::debug_choices`] 中的下标，没有可用的配置时返回 `None`。
    pub(crate) fn debug_choice(&self, choices: &[DebugEntry]) -> Option<usize> {
        let Some((folder, name)) = &self.debug.selected else {
            return (!choices.is_empty()).then_some(0);
        };
        // 停用当前文件的调试器或删除项目配置后，不能回退到其他调试目标。
        choices.iter().position(|entry| {
            if name.is_empty() {
                entry.file
            } else {
                !entry.file && entry.folder == *folder && entry.config.name == *name
            }
        })
    }

    /// 选中第 `index` 个调试配置。
    pub(in crate::app) fn select_debug_entry(&mut self, index: usize) {
        if let Some(entry) = self.debug_choices().into_iter().nth(index) {
            let name = if entry.file {
                String::new()
            } else {
                entry.config.name
            };
            self.debug.selected = Some((entry.folder, name));
            self.request_redraw();
        }
    }

    /// 程序停下时继续运行，没有会话且未在构建时按选中的配置开始调试。
    pub(in crate::app) fn start_debugging(&mut self) {
        if self.debug_stopped() {
            self.resume_debugging(dap::Request::Continue);
        } else if !self.debugging() && !self.debug_building() {
            self.debug.waiting = None;
            let target = self.editor.active().and_then(|doc| doc.path.clone());
            // 当前文件可能就是配置文件，保存后再读取。
            if self.save_for_debugging(target.as_deref()) {
                self.reload_run_configs_then(|app| app.start_settled_debug(target));
            }
        }
    }

    /// 保存当前文件和 `target` 中没有保存的修改，返回是否都已保存。
    fn save_for_debugging(&mut self, target: Option<&Path>) -> bool {
        let active = self.editor.active().map(|doc| doc.id);
        let dirty: Vec<_> = (self.editor.documents.iter())
            .filter(|doc| doc.path.is_some() && doc.is_dirty())
            .filter(|doc| Some(doc.id) == active || doc.path.as_deref() == target)
            .map(|doc| doc.id)
            .collect();
        (dirty.into_iter()).all(|id| self.write_document(id, None, true))
    }

    /// 插件还没有读好时，等读好后再继续 `then`。期间换了打开的目录或停止调试时不再继续。
    fn wait_for_adapters(&mut self, then: impl FnOnce(&mut App) + 'static) {
        let root = self.editor.root().map(Path::to_path_buf);
        self.debug.waiting = Some((root, Box::new(then)));
    }

    /// 启用的插件是否都已读好，没有插件时为插件清单是否已读出。没有事件循环（测试）时视为读好。
    fn adapters_settled(&self) -> bool {
        match &self.plugins {
            Some(plugins) => plugins.settled(),
            None => self.link.proxy.is_none() || self.link.shared.official.read(),
        }
    }

    /// 插件读好或安装结束后，继续等着适配器的操作。
    pub(in crate::app) fn resume_waiting_debug(&mut self) {
        if let Some((root, then)) = self.debug.waiting.take()
            && root.as_deref() == self.editor.root()
            && self.debug_enabled()
            && !self.debugging()
            && !self.debug_building()
        {
            then(self);
        }
    }

    /// 插件读好后开始调试，见 [`App::start_loaded_debug`]。
    fn start_settled_debug(&mut self, target: Option<PathBuf>) {
        if self.adapters_settled() {
            self.start_loaded_debug(target, false);
        } else {
            self.wait_for_adapters(|app| app.start_settled_debug(target));
        }
    }

    /// 按刚读好的配置中选中的一个开始调试，`target` 是请求开始时的当前文件：第一次使用或内容变了时
    /// 先询问。文件的语言没有适配器时等待或提示安装它的官方插件，`waited` 表示已经等过安装。
    fn start_loaded_debug(&mut self, target: Option<PathBuf>, waited: bool) {
        if self.debugging() || self.debug_building() || !self.debug_enabled() {
            return;
        }
        let doc = target.as_ref().and_then(|file| {
            self.editor
                .documents
                .iter()
                .find(|doc| doc.path.as_ref() == Some(file) && doc.title.is_none())
        });
        // 等待插件安装期间用户关闭了请求调试的目标文件，不再误启动其他配置或生成配置。
        if waited && target.is_some() && doc.is_none() {
            return;
        }
        // 已选中的项目配置有自己的类型，与当前文件的语言设置无关。
        let choices = self.debug_choices_for(doc);
        let Some(mut entry) = (self.debug_choice(&choices)).map(|index| choices[index].clone())
        else {
            if self
                .debug
                .selected
                .as_ref()
                .is_some_and(|(_, name)| !name.is_empty())
            {
                // 有其他候选时必须显式重选，连按启动也不能运行第一项。列表为空时
                // 没有可选项，允许下次从当前文件重新生成配置。
                if choices.is_empty() {
                    self.debug.selected = None;
                }
                self.notify(NoticeKind::Warning, t!("debug-selection-missing"));
            } else if let (Some(doc), Some(file)) = (doc, target) {
                self.prepare_debug_file(file, doc.highlighter.language(), waited);
            } else {
                self.notify_nothing_to_debug();
            }
            return;
        };
        if entry.file
            && let Some(file) = target.as_deref()
            && self
                .editor
                .workspace
                .as_ref()
                .and_then(|ws| ws.folder_of(file))
                .is_none()
            && let Some(root) = self.debug_file_root(&entry, file)
        {
            entry.folder = root;
        }
        // 配置中的程序在它所属目录的主机上运行，不能使用其他主机上的文件。
        entry.target = target.filter(|file| winc_editor::host::same_host(file, &entry.folder));
        let config = &entry.config;
        // 没有窗口（测试）时无法询问。
        if entry.file
            || self.window.handle.is_none()
            || (self.state).command_approved(&trust_key(&entry), &config.approval())
        {
            self.begin_debugging(entry);
            return;
        }
        let message = t!("debug-confirm", name = self.debug_label(&entry));
        let mut detail = t!("debug-confirm-detail").to_owned();
        detail.push_str("\n\n");
        for command in [&config.build, &config.command].into_iter().flatten() {
            detail.push_str(command);
            detail.push('\n');
        }
        let request = if config.attach { "attach" } else { "launch" };
        detail.push_str(&format!("{} ({request})\n", config.adapter));
        let arguments = winc_config::Json::Object(config.arguments.clone());
        let arguments = arguments.write(0);
        let lines: Vec<_> = arguments.lines().take(CONFIRM_LINES).collect();
        let shown: String = lines.join("\n").chars().take(CONFIRM_CHARS).collect();
        detail.push_str(&shown);
        if shown.len() < arguments.trim_end().len() {
            detail.push('…');
        }
        let buttons = vec![
            AlertButton::new(t!("debug-confirm-action")),
            AlertButton::cancel(t!("common-cancel")),
        ];
        self.show_alert(&message, &detail, buttons, None, move |index, _| {
            (index == 0).then(|| UserEvent::DebugApproved(Box::new(entry.clone())))
        });
    }

    /// 确认框中同意使用配置 `entry`：记下来，内容不变时不再询问。
    pub(in crate::app) fn approved_debug(&mut self, entry: DebugEntry) {
        let (key, approval) = (trust_key(&entry), entry.config.approval());
        self.update_state(move |state| state.approve_command_only(&key, &approval));
        if !entry.file && !self.run_folders().contains(&entry.folder) {
            return;
        }
        self.begin_debugging(entry);
    }

    /// 保存文件后开始调试 `entry`，配置中有构建命令时先在终端中构建。
    fn begin_debugging(&mut self, entry: DebugEntry) {
        if self.debugging() || self.debug_building() || !self.debug_enabled() {
            return;
        }
        self.debug.waiting = None;
        self.cancel_debug_build();
        if !self.save_for_debugging(entry.target.as_deref()) {
            return;
        }
        match entry.config.build.clone() {
            Some(command) => {
                let name = t!("debug-build-tab", name = entry.config.name.as_str());
                let folder = entry.folder.clone();
                self.debug.building = Some(PendingLaunch {
                    entry,
                    name: name.clone(),
                    terminal: false,
                });
                self.run_debug_build(&folder, name, command);
            }
            None => self.open_debug_session(entry, false, None),
        }
    }

    /// 返回被调试的程序读写的、由 Winc 打开的终端标签的目录和名字，会话正在结束时没有。
    fn held_terminal(&self) -> Option<(PathBuf, String)> {
        let session = self.debug.sessions.first()?;
        let name = session.terminal.as_ref()?;
        (session.held && session.state != State::Ending)
            .then(|| (session.entry.folder.clone(), name.clone()))
    }

    /// 终端标签 `id` 的标题是 `title`：是为被调试的程序打开的终端给出的设备路径时开始调试。
    pub(in crate::app) fn debug_terminal_ready(&mut self, id: u16, title: &str) {
        let Some(pending) = &self.debug.building else {
            return;
        };
        if !pending.terminal || !title.starts_with("/dev/") {
            return;
        }
        let (folder, name) = (pending.entry.folder.clone(), pending.name.clone());
        if self.is_run_tab(id, &folder, &name)
            && let Some(pending) = self.debug.building.take()
        {
            self.open_debug_session(pending.entry, false, Some((title, &name)));
            // 会话没有开始时关闭终端。
            if !self.debugging() {
                self.stop_run_tab(&folder, &name);
            }
        }
    }

    /// 终端标签 `id` 中的程序以 `code` 退出：是开始调试之前的构建且成功时开始调试，是被调试的程序
    /// 读写的终端时结束调试。
    pub(in crate::app) fn debug_build_exited(&mut self, id: u16, code: i32) {
        if let Some((folder, name)) = self.held_terminal()
            && self.is_run_tab(id, &folder, &name)
        {
            return self.stop_debugging();
        }
        let Some(pending) = &self.debug.building else {
            return;
        };
        let (folder, name) = (pending.entry.folder.clone(), pending.name.clone());
        if !self.is_run_tab(id, &folder, &name) {
            return;
        }
        if let Some(pending) = self.debug.building.take()
            && code == 0
            && !pending.terminal
            && self.debug_enabled()
        {
            self.open_debug_session(pending.entry, false, None);
        }
    }

    /// 开始调试之前的构建所在的终端已关闭或断开时，不再等待它退出。被调试的程序读写的终端已关闭时
    /// 结束调试。
    pub(in crate::app) fn drop_lost_debug_build(&mut self) {
        if let Some((folder, name)) = self.held_terminal()
            && !self.run_tab_pending(&folder, &name)
        {
            self.stop_debugging();
        }
        if let Some(pending) = &self.debug.building
            && !self.run_tab_pending(&pending.entry.folder, &pending.name)
        {
            self.debug.building = None;
            self.request_redraw();
        }
    }

    /// 启动适配器，打开调试面板。没有适配器时等待或提示安装提供它的官方插件，`waited` 表示已经等过
    /// 安装。启动参数需要设备路径时先打开终端，`terminal` 是打开后得到的设备路径和标签名。
    fn open_debug_session(
        &mut self,
        entry: DebugEntry,
        waited: bool,
        terminal: Option<(&str, &str)>,
    ) {
        if self.debugging() || self.debug_building() || !self.debug_enabled() {
            return;
        }
        if waited && !entry.file && !self.run_folders().contains(&entry.folder) {
            return;
        }
        let name = entry.config.adapter.clone();
        let found = self.resolve_debug_adapter(&entry.folder, &name);
        let Some(mut adapter) = found else {
            if !self.adapters_settled() {
                self.wait_for_adapters(move |app| app.open_debug_session(entry, waited, None));
            } else if self.await_official_debugger(|debugger| debugger.name == name, waited) {
                self.wait_for_adapters(|app| app.open_debug_session(entry, true, None));
            } else {
                let active = self
                    .editor
                    .active()
                    .map(|doc| doc.highlighter.language().id);
                self.offer_debugger_plugin(&name, active);
            }
            return;
        };
        adapter.interpreter = Arc::default();
        let console = adapter
            .declared
            .terminal_on(host_platform(&entry.folder))
            .filter(|_| !entry.config.attach);
        let device = console
            .is_some_and(|console| console.values().any(|value| uses(value, &["${terminal}"])));
        // 参数不含设备路径时由适配器请求在终端中启动程序。
        let path = terminal.map(|(path, _)| path).or((!device).then_some(""));
        let used = console.zip(path);
        let Some(arguments) = launch_arguments(&adapter, &entry, used) else {
            self.notify(NoticeKind::Info, t!("debug-no-file"));
            return;
        };
        if device && terminal.is_none() {
            let name = debuggee_tab(&entry);
            if self.hold_debug_terminal(&entry.folder, name.clone()) {
                self.debug.building = Some(PendingLaunch {
                    entry,
                    name,
                    terminal: true,
                });
                return;
            }
        }
        match self.connect_debugger(&adapter, &entry) {
            Ok(client) => {
                self.debug.console.clear();
                self.set_debug_scroll(winc_layout::DebugPane::Console, 0.0);
                let plain = (used.is_some() && !device)
                    .then(|| launch_arguments(&adapter, &entry, None))
                    .flatten()
                    .filter(|plain| *plain != arguments);
                let mut session = Session::new(client, entry, adapter, arguments);
                session.plain = plain;
                session.held = terminal.is_some();
                session.terminal = terminal.map(|(_, name)| name.to_owned());
                self.debug.sessions = vec![session];
                self.show_debug_tab();
            }
            Err(error) => {
                let message = t!("debug-failed", error = error.to_string());
                self.notify(NoticeKind::Error, message);
            }
        }
    }

    /// 返回文件 `file` 所属的项目目录，由配置 `entry` 的适配器声明的标记确定。
    fn debug_file_root(&self, entry: &DebugEntry, file: &Path) -> Option<PathBuf> {
        let adapter = self.installed_debug_adapter(&entry.folder, &entry.config.adapter)?;
        project_root(&adapter.declared.root_markers, file, None)
    }

    /// 没有类型为 `name` 的适配器：由官方插件提供时提示安装，`language` 是要调试的文件的语言。
    fn offer_debugger_plugin(&mut self, name: &str, language: Option<&str>) {
        let Some(plugin) = self.debugger_plugin(name, language) else {
            self.notify(NoticeKind::Error, t!("debug-unknown-type", name = name));
            return;
        };
        self.notify_with(
            NoticeKind::Warning,
            t!("debug-no-adapter", name = name, plugin = plugin),
            NoticeAction::InstallLanguagePlugin(plugin),
        );
    }

    /// 结束调试或之前的构建：先请适配器结束程序，再次执行时不再等待。
    pub(in crate::app) fn stop_debugging(&mut self) {
        self.debug.restart = None;
        self.debug.waiting = None;
        self.cancel_debug_build();
        self.end_debugging();
    }

    /// 结束调试后以同一个配置重新开始。
    pub(in crate::app) fn restart_debugging(&mut self) {
        if self.debug_building() || self.debug.state() == Some(&State::Ending) {
            return;
        }
        self.debug.restart = (self.debug.sessions.first()).map(|session| session.entry.clone());
        self.end_debugging();
    }

    /// 返回 (`x`, `y`) 处可以点击设置断点的行：行号左侧书签所在的一格。
    pub(in crate::app) fn breakpoint_slot_at(&self, x: f32, y: f32) -> Option<usize> {
        let left = self.layout.gutter.x + self.blame_width();
        let slot = left..left + winc_theme::GUTTER_PADDING;
        if !slot.contains(&x) || !self.line_numbers_shown() || !self.takes_breakpoints() {
            return None;
        }
        self.gutter_line_at(y)
    }

    /// 切换断点：`line` 为 `None` 时是光标所在的行。会话进行中时告知适配器。
    pub(in crate::app) fn toggle_breakpoint(&mut self, line: Option<usize>) {
        if !self.takes_breakpoints() {
            return;
        }
        let Some(doc) = self.editor.active_mut() else {
            return;
        };
        let line = line.unwrap_or_else(|| doc.text().line_of(doc.selection.head));
        doc.toggle_breakpoint(line);
        let id = doc.id;
        self.send_breakpoints(id);
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests;
