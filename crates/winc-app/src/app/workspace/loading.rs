//! 在后台读取刚打开的文件。
//!
//! 打开文件时标签立即出现（尚未读取，见 `Document::is_pending`），读取、解码、建立行索引都在后台
//! 进行，读好后换入标签；界面线程不等待磁盘，耗时再长窗口仍然响应。
//!
//! 当前标签正在读取时，已建立行索引的开头可以先显示，符合条件的本机文本还可以临时编辑。
//! 没有首段时超过 [`HOLD`] 才绘制读取进度，
//! 因为多数文件在两帧以内读完，界面上没有可见的停顿。之后要执行的动作先记下来，读好后由
//! [`App::when_loaded`] 执行。

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use winc_editor::{LoadedFile, ReadProgress};

use super::*;
use crate::app::lsp::LspSource;
use crate::app::tickets::Tickets;

mod draft;

/// 当前标签正在读取时，最多保留上一帧不绘制多久。
///
/// 取 100 ms：RAIL 模型把 100 ms 以内的响应视为即时；超过该时长仍未读好时先绘制「正在读取」，
/// 让用户知道读取正在进行、可以切走。
const HOLD: Duration = Duration::from_millis(100);

/// 显示「正在读取」期间查看读取进度的间隔，进度条用同样的时长匀速移到新读到的位置。
const PROGRESS_STEP: Duration = Duration::from_millis(100);

/// 文件读好之后要执行的回调。
type Then = Box<dyn FnOnce(&mut App)>;

/// 后台读取完成的结果：标签、读取代号、文件内容。
type LoadBack = (DocumentId, u64, LoadedFile);

/// 恢复完成后才启动本机文件读取。交接时事件循环可能还没有建立，不能让工作线程等窗口。
pub(crate) struct LaunchRead {
    id: DocumentId,
    path: PathBuf,
    progress: ReadProgress,
    slot: Arc<Mutex<LaunchSlot>>,
    ordinary: bool,
}

#[derive(Default)]
enum LaunchSlot {
    #[default]
    Waiting,
    Ready(Box<LoadedFile>),
    Attached(Box<dyn FnOnce(LoadedFile) + Send>),
}

impl LaunchSlot {
    /// 先到的一方放下结果或接收函数，后到的一方取走。在锁外发事件，不依赖下一次窗口重绘。
    fn put(slot: &Mutex<Self>, value: Self) {
        let previous = {
            let mut state = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*state, Self::Waiting) {
                *state = value;
                return;
            }
            std::mem::take(&mut *state)
        };
        match (previous, value) {
            (Self::Ready(file), Self::Attached(send))
            | (Self::Attached(send), Self::Ready(file)) => send(*file),
            _ => unreachable!("每次启动读取只发出和接收一次"),
        }
    }
}

/// 在后台读取的、刚打开的文件。
pub(crate) struct Loads {
    /// 各标签在等待的那一次读取；同一个标签同时只读取一次。
    pub(in crate::app) tickets: Tickets<DocumentId>,
    /// 后台读取结果的通道：发送端交给工作线程，接收端由界面线程轮询。
    pub(in crate::app) results: (mpsc::Sender<LoadBack>, mpsc::Receiver<LoadBack>),
    /// 各标签读好之后要执行的动作。
    pub(in crate::app) then: Vec<(DocumentId, Then)>,
    /// 当前标签开始读取的时刻：到 [`HOLD`] 之前不绘制新的一帧。
    pub(in crate::app) since: Option<(DocumentId, Instant)>,
    /// 是否因正在读取而跳过了一帧：读取完成或到达 [`HOLD`] 时重绘。
    pub(in crate::app) held: bool,
    /// 前台窗格本帧实际绘制的只读开头。窗口还未显示或呈现失败时不计入测量。
    pub(in crate::app) drew_prefix: Option<DocumentId>,
    /// macOS 启动时允许合并同一首段的重复呈现，用户开始操作后立即停止合并。
    pub(in crate::app) launch_prefix: Option<DocumentId>,
    /// 各标签正在进行的读取的进度。
    pub(in crate::app) progress: HashMap<DocumentId, ReadProgress>,
    /// 只在用户操作已显示的首段后创建。不能当成原文件保存。
    drafts: HashMap<DocumentId, draft::Draft>,
    /// 「正在读取」的进度条。
    pub(in crate::app) bar: Option<ReadingBar>,
}

/// 「正在读取」的进度条：从 `from` 匀速移到 `to`；没有时钟（关闭了动画效果）时停在 `to`。
#[derive(Clone, Copy)]
pub(in crate::app) struct ReadingBar {
    id: DocumentId,
    from: f32,
    to: f32,
    pub(in crate::app) clock: Option<Clock>,
    /// 只读首段已显示的进度在此时刻之前不再单独请求重绘。
    prefix_until: Option<Instant>,
}

impl ReadingBar {
    /// 进度条此刻的位置（0 到 1）。
    fn value(&self) -> f32 {
        match self.clock {
            Some(clock) => self.from + (self.to - self.from) * clock.linear(),
            None => self.to,
        }
    }

    /// 移动结束后停在终点。
    pub(in crate::app) fn settle(&mut self) {
        if self.clock.is_some_and(|c| c.done()) {
            (self.from, self.clock) = (self.to, None);
        }
    }
}

impl Default for Loads {
    fn default() -> Self {
        Self {
            tickets: Tickets::default(),
            results: mpsc::channel(),
            then: Vec::new(),
            since: None,
            held: false,
            drew_prefix: None,
            launch_prefix: None,
            progress: HashMap::new(),
            drafts: HashMap::new(),
            bar: None,
        }
    }
}

impl Loads {
    fn finish(&mut self, id: DocumentId) -> Option<ReadProgress> {
        self.launch_prefix.take_if(|key| *key == id);
        self.bar.take_if(|bar| bar.id == id);
        self.since.take_if(|(key, _)| *key == id);
        self.progress.remove(&id)
    }
}

impl LaunchRead {
    /// 普通文件已读完时，可在创建应用前换入。大文件和增量恢复始终走完整的交接流程。
    pub(crate) fn finish_if_ready(self, editor: &mut Editor) -> Option<Self> {
        if !self.ordinary {
            return Some(self);
        }
        let ready = {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *slot)
        };
        if let LaunchSlot::Ready(file) = ready {
            editor.finish_load(*file);
            None
        } else {
            Some(self)
        }
    }
}

impl App {
    /// 只预读当前标签。开始时尚未创建事件循环，工作线程先把结果交给启动槽。
    pub(crate) fn start_launch_read(editor: &Editor, bench: &Bench) -> Option<LaunchRead> {
        let doc = editor.active().filter(|d| d.is_pending())?;
        let path = doc.path.as_deref()?;
        if winc_backend::is_remote(path) {
            // 远端读取由 load_at_launch 分派给后台，主线程不能发出请求。
            return None;
        }
        let job = editor.begin_load(editor.active?)?;
        let ordinary = !doc.recovery_pending() && !winc_editor::opens_as_large(path);
        let read = LaunchRead {
            id: job.id(),
            path: path.to_owned(),
            progress: job.progress(),
            slot: Arc::default(),
            ordinary,
        };
        let slot = Arc::clone(&read.slot);
        let trace = bench.startup_trace();
        trace("launch_read");
        let run = move || {
            trace("worker_start");
            let file = job.run();
            trace("worker_ready");
            LaunchSlot::put(&slot, LaunchSlot::Ready(Box::new(file)));
        };
        if ordinary {
            // 此限制对线程永久生效，不可传给共用线程池。无法建线程时由窗口照常排队。
            std::thread::Builder::new()
                .name("winc-launch-read".into())
                .spawn(move || {
                    winc_backend::remote::forbid_blocking();
                    run();
                })
                .ok()?;
        } else {
            winc_editor::background::spawn(run);
        }
        Some(read)
    }

    fn attach_launch_read(&mut self, read: LaunchRead) {
        let id = read.id;
        let loads = &mut self.disk.loads;
        if loads.tickets.is_waiting(&id)
            || !self.editor.active().is_some_and(|doc| {
                doc.id == id && doc.is_pending() && doc.path.as_ref() == Some(&read.path)
            })
        {
            read.progress.cancel();
            return;
        }
        let ticket = loads.tickets.issue(id);
        if cfg!(target_os = "macos") {
            loads.launch_prefix = Some(id);
        }
        // 与普通打开使用相同的界面等待时间。窗口建立前的预读不能提前触发进度页。
        loads.since = Some((id, Instant::now()));
        loads.progress.insert(id, read.progress);
        let sender = loads.results.0.clone();
        let proxy = self.link.proxy.clone();
        let send = move |loaded| {
            if sender.send((id, ticket, loaded)).is_ok()
                && let Some(proxy) = proxy
            {
                let _ = proxy.send_event(UserEvent::Loaded);
            }
        };
        LaunchSlot::put(&read.slot, LaunchSlot::Attached(Box::new(send)));
    }

    /// 启动时没有读取的当前标签交给后台读取；`jumps` 中的文档读好以后跳到指定位置。
    pub(crate) fn load_at_launch(
        &mut self,
        jumps: Vec<(DocumentId, winc_editor::goto::TargetPos)>,
        initial: Option<LaunchRead>,
    ) {
        self.frame.bench.startup_trace()("app_ready");
        if let Some(read) = initial {
            self.attach_launch_read(read);
        }
        for index in 0..self.editor.documents.len() {
            let doc = &self.editor.documents[index];
            if !doc.is_pending() {
                self.config_opened(doc.id);
            }
        }
        for (id, pos) in jumps {
            let then: Then = Box::new(move |app| app.jump_to_target(pos));
            self.disk.loads.then.push((id, then));
        }
        self.load_active_in_background();
        self.watch_document_dirs();
    }

    /// 初始化窗口时，重绘可能先于排队的 Loaded 事件。首帧和首次显示前先收取已完成
    /// 的结果，避免先显示进度页再等待下一帧。只试收，不等待工作线程。
    pub(in crate::app) fn load_before_frame(&mut self) {
        if self.frame.presented < 2 && self.disk.loads.since.is_some() {
            self.poll_loads();
        }
        self.load_active_in_background();
    }

    /// 当前标签尚未读取、也没有正在进行的读取时，交给后台读取。
    pub(in crate::app) fn load_active_in_background(&mut self) {
        if let Some(index) = self.editor.active {
            self.load_in_background(index);
        }
    }

    /// 第 `index` 个文档尚未读取时在后台读取；正在读取时不重复。
    pub(in crate::app) fn load_in_background(&mut self, index: usize) {
        if self
            .editor
            .documents
            .get(index)
            .is_some_and(|doc| self.disk.loads.tickets.is_waiting(&doc.id))
        {
            return;
        }
        let Some(job) = self.editor.begin_load(index) else {
            return;
        };
        let id = job.id();
        let ticket = self.disk.loads.tickets.issue(id);
        if self.editor.active == Some(index) {
            self.disk.loads.since = Some((id, Instant::now()));
        }
        self.disk.loads.progress.insert(id, job.progress());
        let sender = self.disk.loads.results.0.clone();
        let read = move || {
            let _ = sender.send((id, ticket, job.run()));
        };
        // 本机工作区也可以打开独立的远端标签。网络等待不能占住本机索引线程池。
        if self.editor.documents[index]
            .path
            .as_deref()
            .is_some_and(winc_backend::is_remote)
        {
            self.spawn_blocking_then(UserEvent::Loaded, read);
        } else {
            self.spawn_then(UserEvent::Loaded, read);
        }
    }

    /// 关闭标签或换视图时一并作废结果和跳转。相同标识、相同路径也可能已换了读取模式。
    pub(in crate::app) fn cancel_load(&mut self, id: DocumentId) {
        self.finish_prefix(id, None);
        let loads = &mut self.disk.loads;
        loads.tickets.cancel(&id);
        loads.then.retain(|(key, _)| *key != id);
        if let Some(progress) = loads.finish(id) {
            progress.cancel();
        }
    }

    /// 收取后台读取完成的文件（见 [`Loads`]）并换入标签；结果属于当前标签时执行记录的动作。
    pub(in crate::app) fn poll_loads(&mut self) {
        while let Ok((id, ticket, loaded)) = self.disk.loads.results.1.try_recv() {
            if !self.disk.loads.tickets.redeem(&id, ticket) {
                continue;
            }
            self.disk.loads.finish(id);
            self.accept_loaded_file(id, loaded);
        }
        // 已关闭的标签不再等待读取结果。
        let editor = &self.editor;
        self.disk
            .loads
            .then
            .retain(|(id, _)| editor.index_of(*id).is_some());
    }

    pub(super) fn accept_loaded_file(&mut self, id: DocumentId, loaded: LoadedFile) {
        // 已不存在的文件不再留在最近打开的文件中：快速打开里点开的可能是别处删掉的文件。
        if let Some(path) = loaded.missing() {
            let path = path.to_path_buf();
            self.forget_recent(&[path]);
        }
        let created = loaded.new_file();
        let Some(mut index) = self.editor.finish_load(loaded) else {
            self.finish_prefix(id, None);
            // 工作区恢复标签时可能已有普通读取在途，过时结果不能跳过增量核对。
            if let Some(at) = self.editor.index_of(id)
                && self.editor.documents[at].recovery_pending()
            {
                self.load_in_background(at);
            }
            return;
        };
        let merged = self.finish_prefix(id, Some(index));
        if self.editor.documents[index].id != id {
            // 保留为未命名文档时，后台窗格的标签序号可能已改变。
            index = self.editor.index_of(id).unwrap();
        }
        let recovered = self.finish_incremental_recovery(id);
        self.wake_hex(index);
        // 先回到上次的位置，为它记录的跳转（`run_when_loaded`）在后，以跳转为准。
        if !recovered {
            self.restore_text_place(index);
        }
        self.lsp_opened(id);
        self.run_problems_opened(index);
        self.decide_manifest(id);
        self.apply_plugin_problems_to_document(id);
        // 未读取的标签不参与磁盘同步，读取期间文件可能再次被修改：读完后按路径同步一次元数据。
        if let Some(path) = self.editor.documents[index].path.clone() {
            self.sync_documents(|p| p == path);
        }
        self.diff_source_loaded(index);
        // 不是当前标签时记录的动作保留，再次切到该标签时由 `run_when_loaded` 执行。
        if self.editor.active == Some(index) {
            self.loaded_active();
            if merged || recovered {
                let doc = &self.editor.documents[index];
                let (line, col) = doc.text().pos_to_line_col(doc.selection.head);
                if col >= doc.line_limit(line) {
                    self.show_whole_line(line);
                }
                self.reveal_position(None);
            }
            self.run_when_loaded();
            self.frame.bench.startup_trace()("accepted");
            if created {
                self.announce_new_file();
            }
        } else if self
            .editor
            .panes
            .others
            .iter()
            .any(|p| p.active == Some(id))
        {
            // 另一窗格仍显示这个文件，换入全文后也要刷新，但不切换焦点或执行跳转。
            self.request_redraw();
        }
    }

    /// 当前标签刚读取完成：重新布局、提示只读的原因并请求重绘，保留刚恢复的视口。
    fn loaded_active(&mut self) {
        self.caches.sticky_cache.clear();
        self.relayout();
        self.announce_readonly();
        self.clamp_scroll();
        self.request_redraw();
    }

    /// 在不切换当前标签的情况下打开 `path`，用后台已读好的 `opened` 建立文档，返回文档标识。
    ///
    /// `path` 对应的文件不存在时，文档成为只在保存时才写入磁盘的新文件。
    pub(in crate::app) fn open_in_background(
        &mut self,
        path: &Path,
        opened: winc_editor::Opened,
    ) -> DocumentId {
        let active = self.editor.active().map(|doc| doc.id);
        let index = self.editor.open_tab_or_new(path);
        let id = self.editor.documents[index].id;
        self.editor.active = active.and_then(|id| self.editor.index_of(id));
        if self.editor.documents[index].recovery_pending() {
            self.load_in_background(index);
        } else if let Some(job) = self.editor.begin_load(index) {
            self.accept_loaded_file(id, job.with_opened(opened));
        }
        self.relayout();
        self.request_redraw();
        id
    }

    /// 当前标签读取完成后执行 `then`；当前标签已经读好时立即执行，此前为它记录的动作先执行。
    ///
    /// 跳转、选中都针对当前标签：读取完成时已切到其他标签的（例如命令行一次打开多个带行号的
    /// 文件），留到再次切到该标签时执行；标签已关闭的不执行。
    pub(in crate::app) fn when_loaded(&mut self, then: impl FnOnce(&mut App) + 'static) {
        match self
            .editor
            .active()
            .filter(|d| d.is_pending())
            .map(|d| d.id)
        {
            Some(id) => self.disk.loads.then.push((id, Box::new(then))),
            None => {
                self.run_when_loaded();
                then(self);
            }
        }
    }

    /// 当前标签已经读好时，执行为它记录的、尚未执行的动作（见 [`App::when_loaded`]）。
    ///
    /// 读好时切走了的标签，动作在这里补上：切换标签的路径很多，因此在每帧绘制之前调用。
    pub(in crate::app) fn run_when_loaded(&mut self) {
        let Some(id) = self
            .editor
            .active()
            .filter(|d| !d.is_pending())
            .map(|d| d.id)
        else {
            return;
        };
        for (_, then) in extract(&mut self.disk.loads.then, |(i, _)| *i == id) {
            then(self);
        }
    }

    /// 在文本编辑器中打开文件 `path`，读好以后执行 `then`（见 [`App::when_loaded`]）。
    ///
    /// 换了标签时，`then` 中的跳转直接到位，不做平滑滚动：平滑滚动用于在同一文档内保持位置感，
    /// 刚换来的文档没有可保持的位置，动画只会推迟目标行出现。
    pub(in crate::app) fn open_path_then(
        &mut self,
        path: &Path,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        self.open_then(path, false, None, then);
    }

    /// 同 [`Self::open_path_then`]，启用预览标签时在预览标签中打开（见 [`App::preview_path`]）。
    pub(in crate::app) fn preview_path_then(
        &mut self,
        path: &Path,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        self.open_then(path, self.preview_on_click(), None, then);
    }

    /// 打开诊断或导航结果，读取前记录提供位置的服务器。
    pub(in crate::app) fn open_lsp_path_then(
        &mut self,
        path: &Path,
        source: Option<LspSource>,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        self.open_then(path, false, source.map(super::files::OpenOrigin::Lsp), then);
    }

    /// 打开调试器栈帧指向的文件，不记入最近打开的文件列表。
    pub(in crate::app) fn open_debug_path_then(
        &mut self,
        path: &Path,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        self.open_then(path, false, Some(super::files::OpenOrigin::Debug), then);
    }

    fn open_then(
        &mut self,
        path: &Path,
        preview: bool,
        origin: Option<super::files::OpenOrigin>,
        then: impl FnOnce(&mut App) + 'static,
    ) {
        let from = self.editor.active().map(|d| d.id);
        // 要跳到文件中的位置，总在文本编辑器中打开。
        self.open_file_text(path, preview, false, None, origin);
        let switched = self.editor.active().map(|d| d.id) != from;
        self.when_loaded(move |app| {
            then(app);
            if switched {
                app.scroll.glide = None;
            }
        });
    }

    /// 标签 `id` 正在读取时读了多少（0 到 1）；不在读或还不知道文件大小时为 `None`。
    pub(crate) fn reading_progress(&self, id: DocumentId) -> Option<f32> {
        self.disk.loads.progress.get(&id)?.fraction()
    }

    /// 只显示本次读取已确认的开头。恢复历史视口或等待读完跳转时不能先闪到文件头。
    pub(crate) fn reading_lines(&self) -> Option<impl Iterator<Item = &str>> {
        let doc = self.editor.active().filter(|doc| doc.is_pending())?;
        let path = doc.path.as_deref()?;
        let loads = &self.disk.loads;
        let lines = loads.progress.get(&doc.id)?.first_lines(path)?;
        if doc.scroll_line != 0.0
            || !loads.tickets.is_waiting(&doc.id)
            || loads.then.iter().any(|(id, _)| *id == doc.id)
            || self
                .state
                .place_of(path)
                .and_then(|place| place.text)
                .is_some_and(|(_, _, top)| top != 0)
        {
            return None;
        }
        Some(lines)
    }

    pub(crate) fn drew_reading_lines(&mut self, id: DocumentId) {
        if self.panes.drawing_background {
            return;
        }
        self.disk.loads.drew_prefix = Some(id);
        // 每次事件循环都会查看进度。记下刚画过的值和下一次刷新时刻，避免读取期间
        // 连续重画相同的行，挤占全文就绪时需要的呈现缓冲。
        let to = self.reading_progress(id).unwrap_or_default();
        self.disk.loads.bar = Some(ReadingBar {
            id,
            from: to,
            to,
            clock: None,
            prefix_until: Some(Instant::now() + PROGRESS_STEP),
        });
    }

    /// 标签 `id` 的「正在读取」上进度条的位置；还没有开始显示进度时在起点。
    pub(crate) fn reading_bar(&self, id: DocumentId) -> Option<f32> {
        self.reading_progress(id)?;
        let bar = self.disk.loads.bar.filter(|b| b.id == id);
        Some(bar.map_or(0.0, |b| b.value()))
    }

    /// 当前标签显示着「正在读取」时，读到了新的位置就让进度条移过去；返回下次查看的时刻。
    pub(in crate::app) fn reading_tick(&mut self, now: Instant) -> Option<Instant> {
        let id = self.editor.active().filter(|d| d.is_pending())?.id;
        if let Some(until) = self.holding_frame(now) {
            return Some(until);
        }
        let to = self.reading_progress(id)?;
        let bar = self.disk.loads.bar.filter(|b| b.id == id);
        let prefix = self.reading_lines().is_some();
        let until = bar.and_then(|b| b.prefix_until);
        if prefix
            && let Some(next) = until
            && now < next
        {
            return Some(next);
        }
        if (!prefix && until.is_some()) || bar.is_none_or(|b| (to - b.to).abs() >= 0.001) {
            let from = bar.map_or(0.0, |b| b.value());
            // 展示首段时只在进度变化时重画，不为进度条动画持续重排整屏文字。
            let clock = if prefix {
                None
            } else {
                self.clock(PROGRESS_STEP)
            };
            self.disk.loads.bar = Some(ReadingBar {
                id,
                from,
                to,
                clock,
                prefix_until: None,
            });
            self.request_redraw();
        }
        Some(now + PROGRESS_STEP)
    }

    /// 尚无可显示的行时保留上一帧。下一帧复查一次，仍无内容才等到原来的进度页时限。
    pub(in crate::app) fn holding_frame(&self, now: Instant) -> Option<Instant> {
        let (id, since) = self.disk.loads.since?;
        let active = self.editor.active()?;
        let until = since + HOLD;
        if active.id != id || !active.is_pending() {
            return None;
        }
        if self.reading_lines().is_some() {
            // macOS 在显示窗口后可能连续多次请求绘制。首段已经上屏时，重复提交会占用
            // 全文所需的缓冲。只合并到下一次进度更新，全文完成和窗口输入都能提前结束。
            let loads = &self.disk.loads;
            if self.frame.presented != 2
                || loads.launch_prefix != Some(id)
                || loads.drew_prefix != Some(id)
                || self.frame.after_paint.is_some()
            {
                return None;
            }
            return loads
                .bar
                .filter(|b| b.id == id)?
                .prefix_until
                .filter(|next| now < *next);
        }
        if now >= until {
            return None;
        }
        let next = since + Duration::from_millis(16);
        Some(if now < next { next } else { until })
    }
}

/// 从 `items` 中取出 `take` 返回 `true` 的元素，按原来的顺序返回。
fn extract<T>(items: &mut Vec<T>, mut take: impl FnMut(&T) -> bool) -> Vec<T> {
    let (taken, kept) = std::mem::take(items).into_iter().partition(|t| take(t));
    *items = kept;
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_hands_off_once_whether_the_file_or_the_window_is_ready_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lines.txt");
        std::fs::write(&path, "甲\n乙\n丙").unwrap();
        for (ordinary, ready_first) in [(true, true), (true, false), (false, true)] {
            let mut editor = Editor::default();
            let index = editor.open_tab(&path);
            let job = editor.begin_load(index).unwrap();
            let id = job.id();
            let slot = Arc::default();
            let read = LaunchRead {
                id,
                path: editor.active().unwrap().path.clone().unwrap(),
                progress: job.progress(),
                slot: Arc::clone(&slot),
                ordinary,
            };
            let mut file = Some(job.run());
            let mut complete =
                || LaunchSlot::put(&slot, LaunchSlot::Ready(Box::new(file.take().unwrap())));
            if ready_first {
                complete();
            }
            let initial = read.finish_if_ready(&mut editor);
            assert_eq!(initial.is_none(), ordinary && ready_first);
            let mut app = App::for_test(editor, winc_config::Config::default());
            app.load_at_launch(vec![(id, winc_editor::goto::TargetPos::line(3))], initial);
            if !ready_first {
                app.load_before_frame();
                assert!(app.editor.active().unwrap().is_pending());
                complete();
            }
            app.load_before_frame();
            app.run_when_loaded();
            let doc = app.editor.active().unwrap();
            assert_eq!(doc.text_range(0, usize::MAX).unwrap(), "甲\n乙\n丙");
            assert_eq!(doc.selection.head, 4);
            app.editor.active_mut().unwrap().selection = winc_core::Selection::point(0);
            app.poll_loads();
            assert_eq!(app.editor.active().unwrap().selection.head, 0);
            assert!(app.disk.loads.then.is_empty());
        }
    }

    #[test]
    fn another_active_tab_cancels_early_read_without_consuming_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first.txt");
        std::fs::write(&path, "do not install me").unwrap();
        let mut app = App::for_test(Editor::default(), winc_config::Config::default());
        let index = app.editor.open_tab(&path);
        let early = App::start_launch_read(&app.editor, &Bench::off()).unwrap();
        let id = early.id;
        let progress = early.progress.clone();
        app.new_file_with_text("keep".into(), None);
        app.load_at_launch(Vec::new(), Some(early));
        app.poll_loads();
        assert!(progress.is_cancelled());
        assert!(!app.disk.loads.tickets.is_waiting(&id));
        assert!(app.editor.documents[index].is_pending());
        assert_eq!(
            app.editor.active().unwrap().text_range(0, 4).unwrap(),
            "keep"
        );
    }
}
