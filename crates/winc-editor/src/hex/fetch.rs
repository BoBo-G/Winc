//! 远端文件的十六进制视图按块在后台取回：界面线程不能等待远端的应答
//! （`winc_backend::remote::forbid_blocking`）。
//!
//! 绘制时缺的块排进队列，由一个后台线程逐块读取，最近要的先读；取回的块放进收件箱并唤醒界面
//! 线程重绘，下次读取时移进视图的缓存。文件变化后代数加一，之前发出的读取取回的块作废。

use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use winc_backend::fs::Metadata;
use winc_backend::remote::Session;
use winc_i18n::t;

use super::{BLOCK, COPY_LIMIT};

/// 排队等待读取的块数上限。
///
/// 一屏的字节不超过两块（每块 4096 行）；排队超过两块时，较早的是滚动经过、已不在屏幕上的块，
/// 不再读取。
const WANTED: usize = 2;

/// 块取回或读取失败后唤醒界面线程的回调。
pub(super) type Wake = Arc<dyn Fn() + Send + Sync>;

/// 复制读完到界面收取之间，关闭、重连或刷新都使原来的内容失效。
pub struct CopyVersion {
    shared: std::sync::Weak<Shared>,
    generation: u64,
}

impl CopyVersion {
    /// 只有仍在使用原连接、原版本的视图可以交付复制结果。
    /// 如果另一块读取失败，仍可报告本次复制的错误，但不能交付已失效的字节。
    pub fn accepts(&self, result: &io::Result<Vec<u8>>) -> bool {
        self.shared.upgrade().is_some_and(|shared| {
            if !shared.session.current() {
                return false;
            }
            let state = shared.lock();
            state.generation == self.generation && (result.is_err() || state.error.is_none())
        })
    }
}

/// 远端文件的按块读取：排队的块、取回的块和读取它们的后台线程。
pub(super) struct Fetcher {
    shared: Arc<Shared>,
}

/// 界面线程与后台线程共用的部分。
struct Shared {
    session: Session,
    path: PathBuf,
    state: Mutex<State>,
}

/// 读取的进展；文件变化后清空，代数加一。
struct State {
    /// 翻页使用当前持有视图的窗口的队列。标签可以移动到其他窗口。
    window: Option<u32>,
    /// 代数：文件变化一次加一，读取开始时的代数与此不同的结果作废。
    generation: u64,
    /// 视图里所有块应当属于的文件版本。
    version: Metadata,
    /// 排队等待读取的块，最近要的在后。
    wanted: Vec<u64>,
    /// 已经要了、尚未取回的块：排队的和正在读的。
    pending: HashSet<u64>,
    /// 已取回、尚未移进视图缓存的块：（块号，内容）。
    arrived: Vec<(u64, Vec<u8>)>,
    /// 一块失败后暂停整个视图，直到刷新或显式重新打开。
    error: Option<String>,
    /// 是否有后台线程在读取。
    running: bool,
    wake: Option<Wake>,
}

impl Fetcher {
    /// 固定在打开时的连接上。每次读取都核对原路径，符号链接改指时也能发现版本变化。
    pub(super) fn new(session: Session, path: PathBuf, version: Metadata) -> Self {
        let state = State {
            window: winc_backend::remote::read_window(),
            generation: 0,
            version,
            wanted: Vec::new(),
            pending: HashSet::new(),
            arrived: Vec::new(),
            error: None,
            running: false,
            wake: None,
        };
        Self {
            shared: Arc::new(Shared {
                session,
                path,
                state: Mutex::new(state),
            }),
        }
    }

    /// 块取回或读取失败后调用 `wake`。
    pub(super) fn set_wake(&self, wake: Wake) {
        self.shared.lock().wake = Some(wake);
    }

    pub(super) fn move_to_window(&self, window: u32) {
        let mut state = self.shared.lock();
        state.window = Some(window);
        state.wake = None;
    }

    /// 文件版本变了，排队的、取回的和失败的块都作废，正在读的结果不再采用。
    pub(super) fn reset(&self, version: Metadata) {
        let mut state = self.shared.lock();
        state.generation += 1;
        state.version = version;
        state.wanted.clear();
        state.pending.clear();
        state.arrived.clear();
        state.error = None;
    }

    pub(super) fn outdated(&self, metadata: &Metadata) -> bool {
        self.shared.lock().version != *metadata
    }

    pub(super) fn error(&self) -> Option<String> {
        if !self.shared.session.current() {
            return Some(t!("hex-session-changed").to_owned());
        }
        self.shared.lock().error.clone()
    }

    /// 取走已取回的块。当前版本读取失败时也停用缓存。
    pub(super) fn take_arrived(&self) -> Option<Vec<(u64, Vec<u8>)>> {
        if !self.shared.session.current() {
            return None;
        }
        let mut state = self.shared.lock();
        state
            .error
            .is_none()
            .then(|| std::mem::take(&mut state.arrived))
    }

    /// 要第 `index` 块：不在读取中、也没有失败过时排进队列，没有后台线程在读取时启动一个。
    pub(super) fn want(&self, index: u64) {
        let mut state = self.shared.lock();
        if state.pending.contains(&index) || state.error.is_some() {
            return;
        }
        state.pending.insert(index);
        state.wanted.push(index);
        if state.wanted.len() > WANTED {
            let stale = state.wanted.remove(0);
            state.pending.remove(&stale);
        }
        if !state.running {
            state.running = true;
            drop(state); // 创建线程失败时可能在当前线程执行，不能带锁提交。
            let shared = Arc::clone(&self.shared);
            crate::background::spawn_blocking(move || shared.run());
        }
    }

    pub(super) fn copy_version(&self) -> CopyVersion {
        CopyVersion {
            shared: Arc::downgrade(&self.shared),
            generation: self.shared.lock().generation,
        }
    }

    /// 在后台完整读取选区。复制期间换了版本或关闭了视图时丢弃结果。
    pub(super) fn copy(
        &self,
        range: Range<u64>,
    ) -> impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static + use<> {
        let shared = Arc::clone(&self.shared);
        let generation = shared.lock().generation;
        move || {
            let len = range
                .end
                .checked_sub(range.start)
                .ok_or(io::ErrorKind::InvalidInput)?;
            if len > COPY_LIMIT {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            let version = {
                let state = shared.lock();
                if state.generation != generation
                    || state.error.is_some()
                    || range.end > state.version.len
                {
                    return Err(io::Error::other(t!("editor-original-changed")));
                }
                state.version
            };
            let data = shared.read(range.start, len, &version);
            let mut state = shared.lock();
            if state.generation != generation || state.error.is_some() {
                return Err(io::Error::other(t!("editor-original-changed")));
            }
            if let Err(error) = &data {
                state.fail(error);
            }
            data
        }
    }
}

impl Drop for Fetcher {
    /// 视图关闭后排队的块不再读取，后台线程读完手上的一块即结束。
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.generation += 1;
        state.wanted.clear();
    }
}

impl State {
    fn fail(&mut self, error: &io::Error) {
        self.error = Some(error.to_string());
        self.wanted.clear();
        self.pending.clear();
        self.arrived.clear();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self, start: u64, len: u64, version: &Metadata) -> io::Result<Vec<u8>> {
        if version.modified.is_none() {
            return Err(io::Error::other(t!("hex-version-unknown")));
        }
        let mut data = vec![0; len as usize];
        self.session
            .read_exact_at_checked(&self.path, start, &mut data, version)
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists | io::ErrorKind::UnexpectedEof => {
                    io::Error::other(t!("editor-original-changed"))
                }
                _ => error,
            })?;
        Ok(data)
    }

    /// 后台线程：逐块读取队列中最近要的块，队列空了即结束。
    fn run(&self) {
        loop {
            let (index, generation, version, window) = {
                let mut state = self.lock();
                let Some(index) = state.wanted.pop() else {
                    state.running = false;
                    return;
                };
                (index, state.generation, state.version, state.window)
            };
            // 已在读取的块继续取回，尚未发出的块随标签转到新窗口的队列。
            winc_backend::remote::with_read_window(window, || {
                self.fetch(index, generation, &version)
            });
        }
    }

    fn fetch(&self, index: u64, generation: u64, version: &Metadata) {
        let start = index * BLOCK;
        let read = self.read(start, BLOCK.min(version.len.saturating_sub(start)), version);
        let mut state = self.lock();
        if state.generation != generation || state.error.is_some() {
            return;
        }
        state.pending.remove(&index);
        match read {
            Ok(data) => state.arrived.push((index, data)),
            Err(error) => state.fail(&error),
        }
        let wake = state.wake.clone();
        drop(state);
        if let Some(wake) = wake {
            wake();
        }
    }
}
