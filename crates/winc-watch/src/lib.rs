//! 在文件所在的机器上监视目录，把变化经标准输出报告给 winc。
//!
//! 用于 winc 自己监视不到的目录：Windows 通过文件共享访问 WSL 发行版中的目录，变化通知不一定
//! 送达；远端主机上的目录则根本不在本机。在发行版内由程序 `winc-watch <目录>` 运行，在远端
//! 主机上由服务进程运行（见 [`run`]）。用 inotify 递归监视目录，不写任何文件。
//!
//! 消息以 NUL 结尾，第一个字节是类型，路径按原样的字节传输：
//!
//! ```text
//! 标准输出：  S            开始监视
//!            P<路径>       路径发生变化，同一批中的消息不重复，先后顺序不定
//!            C<路径>       同上，并且是新建或改名到这里
//!            R            通知丢失或监视出错，需要重新扫描；两次之间至少间隔 `RESCAN_INTERVAL`
//!            E            超出系统允许的监视数量：在 `S` 之前时随后退出，否则继续监视已有的目录
//!            I            监视数量不足，没有监视被忽略的目录，见 [`watch_large_tree`]
//! 标准输入：  W<路径>       另外监视该目录
//!            U<路径>       不再监视该目录
//! ```

use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use notify::event::{CreateKind, EventKind, ModifyKind, RenameMode};
use notify::{ErrorKind, RecommendedWatcher, RecursiveMode, Watcher as _};

/// 两次要求重新扫描之间的最短间隔（秒）。
///
/// 重新扫描要经文件共享遍历整个目录，持续出错时不能连续进行。未经实测，取值只决定通知丢失后界面最迟
/// 多久更新。
const RESCAN_INTERVAL: Duration = Duration::from_secs(5);

/// 收到第一条变化之后到发送这一批之前的等待时间（毫秒）：连续写入时每条通知都带着同样的路径，
/// 合并后只发送一次。取值小于 winc 收到变化后等待的时间。
const BATCH: Duration = Duration::from_millis(50);

/// 等待发送的变化最多有多少条（条）。放满后送通知的线程等待，输出停滞时不会占用更多内存。
const QUEUE: usize = 4096;

/// 一次通知要做的事。
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// 发送这些消息（可以为空）。
    Send(Vec<Vec<u8>>),
    /// 要求重新扫描。
    Rescan,
    /// 超出系统允许的监视数量。
    Limit,
}

/// 重新扫描请求的限流状态。
#[derive(Default)]
struct Throttle {
    /// 上一次发送的时刻。
    last: Option<Instant>,
    /// 是否已安排延迟发送。
    scheduled: bool,
}

/// 监视 `root` 及其子目录并把变化写到标准输出。
///
/// 从标准输入读取命令，标准输入结束时返回（winc 退出或不再需要监视时随之退出）。
///
/// # Errors
///
/// 无法创建监视器或无法监视 `root` 时返回 `notify::Error`；超出系统允许的监视数量时先报告
/// `E` 再返回错误。
pub fn run(root: &Path) -> notify::Result<()> {
    run_with(root, true)
}

/// 仅监视 `root` 这一层（不递归子目录），其余同 [`run`]。
///
/// 用于监视工作区外单个已打开文件所在的父目录，不占用整个目录树的监视名额。
///
/// # Errors
///
/// 无法创建监视器或无法监视 `root` 时返回 `notify::Error`；超出系统允许的监视数量时先报告
/// `E` 再返回错误。
pub fn run_shallow(root: &Path) -> notify::Result<()> {
    run_with(root, false)
}

fn run_with(root: &Path, recursive: bool) -> notify::Result<()> {
    let throttle = Arc::new(Mutex::new(Throttle::default()));
    let (changes, queued) = mpsc::sync_channel::<Vec<u8>>(QUEUE);
    std::thread::spawn(move || {
        while let Ok(first) = queued.recv() {
            std::thread::sleep(BATCH);
            let batch: HashSet<Vec<u8>> = (std::iter::once(first))
                .chain(queued.try_iter().take(QUEUE))
                .collect();
            send(&batch.into_iter().collect::<Vec<_>>().concat());
        }
    });
    // `root` 是符号链接（如远端 `/tmp` → `/private/tmp`）时在 Unix 上监视真实路径，并把报告的
    // 路径换回链接路径，避免与调用方记录的路径失配。
    #[allow(
        clippy::disallowed_methods,
        reason = "仅在 Unix 上解析符号链接目录，不涉及 Windows \\\\?\\\\ 前缀且不增加 winc-watch 依赖"
    )]
    let real = cfg!(unix)
        .then(|| std::fs::canonicalize(root).ok())
        .flatten()
        .filter(|real| real != root);
    let watched = real.clone().unwrap_or_else(|| root.to_path_buf());
    let base = root.to_path_buf();
    // 不跟随符号链接：文件树不展开链接到的目录，监视它们只会多占监视名额。
    let config = notify::Config::default().with_follow_symlinks(false);
    let watching = Arc::new(AtomicBool::new(false));
    let started = Arc::clone(&watching);
    // 是否已报告过超出监视数量。
    let mut limited = false;
    let folders = NewFolders::default();
    let created = folders.clone();
    let handler = move |event: notify::Result<notify::Event>| {
        if created.record(&event) {
            return;
        }
        match classify_mapped(&event, &base, real.as_deref()) {
            Outcome::Send(messages) => {
                for message in messages {
                    let _ = changes.send(message);
                }
            }
            Outcome::Rescan => request_rescan(&throttle),
            // 新建的目录监视不了，已有的监视仍然有效，只报告一次。
            Outcome::Limit if started.load(Ordering::Relaxed) => {
                if !std::mem::replace(&mut limited, true) {
                    send(b"R\0E\0");
                }
            }
            // 还在等待发送的变化不再送出，由重新扫描弥补。
            Outcome::Limit => {
                send(b"R\0E\0");
                std::process::exit(1);
            }
        }
    };
    let watcher = Arc::new(Mutex::new(RecommendedWatcher::new(handler, config)?));
    // 启动期间新建的目录可能在补登线程里触发限额。S 发出前不能把这次错误当作启动失败。
    let startup = Arc::new(Mutex::new(()));
    let starting = lock(&startup);
    let result = if recursive {
        let ready = Arc::clone(&startup);
        watch_large_tree(&watcher, &watched, root, &folders, move |ok| {
            let _ready = lock(&ready);
            send(if ok { b"I\0R\0" } else { b"E\0R\0" });
        })
    } else {
        let mode = RecursiveMode::NonRecursive;
        lock(&watcher).watch(&watched, mode).map(|()| false)
    };
    match result {
        Ok(partial) => send(if partial { b"S\0I\0" } else { b"S\0" }),
        Err(error) => {
            if matches!(error.kind, ErrorKind::MaxFilesWatch) {
                send(b"E\0");
            }
            return Err(error);
        }
    }
    watching.store(true, Ordering::Relaxed);
    drop(starting);

    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(0, &mut line) {
            Ok(0) | Err(_) => return Ok(()),
            Ok(_) => {}
        }
        // 没有结尾 NUL 的是被截断的命令。
        let Some((kind, path)) = line.strip_suffix(&[0]).and_then(<[u8]>::split_first) else {
            continue;
        };
        let Some(path) = path_from_bytes(path) else {
            continue;
        };
        // 附加目录是可选的：监视失败时打开的目录仍然有效。
        let _ = match kind {
            b'W' => watch_tree(&mut *lock(&watcher), &path),
            b'U' => lock(&watcher).unwatch(&path),
            _ => Ok(()),
        };
    }
}

/// 用 `watcher` 监视目录 `dir` 及其所有子目录，跳过其中无法监视的子目录。
///
/// inotify 逐个登记子目录，有一个登记失败（没有读取权限、登记期间被删除）时 `notify` 不再登记
/// 其余的子目录，此时改为分别监视 `dir` 中的各个子目录。
///
/// # Errors
///
/// 无法监视 `dir` 本身，或超出系统允许的监视数量时返回 `notify::Error`。后一种情况下撤销已经
/// 登记的监视，不占用其他程序的名额。
pub fn watch_tree(watcher: &mut impl notify::Watcher, dir: &Path) -> notify::Result<()> {
    watch_subtree(watcher, dir, cfg!(target_os = "linux"))
}

fn watch_subtree(
    watcher: &mut impl notify::Watcher,
    dir: &Path,
    split_on_child_error: bool,
) -> notify::Result<()> {
    let Err(error) = watcher.watch(dir, RecursiveMode::Recursive) else {
        return Ok(());
    };
    let limited = |error: &notify::Error| matches!(error.kind, ErrorKind::MaxFilesWatch);
    if limited(&error) {
        let _ = watcher.unwatch(dir);
        return Err(error);
    }
    // 只有明确指出 `dir` 下的子目录出错时才改为分别监视其余子目录，空路径或 `dir` 本身直接报错。
    let failed = error.paths.first().map(PathBuf::as_path);
    if !split_on_child_error || !failed.is_some_and(|path| path != dir && path.starts_with(dir)) {
        return Err(error);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Err(error);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if Some(path.as_path()) == failed {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && let Err(error) = watch_subtree(watcher, &path, split_on_child_error)
            && limited(&error)
        {
            let _ = watcher.unwatch(dir);
            return Err(error);
        }
    }
    Ok(())
}

/// Linux 上整棵监视超出名额后，由一个后台线程补充监视新建的目录。
#[derive(Clone, Default)]
pub struct NewFolders(Arc<OnceLock<Tree>>);

struct Tree {
    root: PathBuf,
    opened: PathBuf,
    watcher: Weak<Mutex<RecommendedWatcher>>,
    changed: Box<dyn Fn(bool) + Send + Sync>,
    queue: OnceLock<Queue>,
}

/// 通知线程不能等待登记监视的线程，后者须等通知线程应答。
struct Queue {
    paths: Mutex<HashSet<PathBuf>>,
    wake: mpsc::SyncSender<()>,
}

impl NewFolders {
    /// 记录新建目录或改名的目标。运行中达到监视上限时切换一次，返回是否接手了这次错误。
    pub fn record(&self, event: &notify::Result<notify::Event>) -> bool {
        let Some(tree) = self.0.get() else {
            return false;
        };
        match event {
            Err(error)
                if matches!(error.kind, ErrorKind::MaxFilesWatch)
                    && error.paths.iter().any(|p| p.starts_with(&tree.root)) =>
            {
                self.start(tree, false).is_ok()
            }
            Err(_) => false,
            Ok(event) => {
                let Some(queue) = tree.queue.get() else {
                    return false;
                };
                if event.need_rescan() {
                    queue.add(&tree.root, &tree.root);
                } else if !matches!(event.kind, EventKind::Create(CreateKind::File)) {
                    for (index, path) in event.paths.iter().enumerate() {
                        if arrived(&event.kind, index) && path.starts_with(&tree.root) {
                            queue.add(path, &tree.root);
                        }
                    }
                }
                false
            }
        }
    }

    fn start(&self, tree: &Tree, initial: bool) -> notify::Result<()> {
        let (wake, ready) = mpsc::sync_channel(1);
        let queue = Queue {
            paths: Mutex::default(),
            wake,
        };
        if tree.queue.set(queue).is_err() {
            return Ok(());
        }
        // 先接收新建的目录再遍历，遍历期间新建的不会遗漏。
        if initial {
            watch_unignored(
                &tree.watcher,
                &tree.root,
                &tree.opened,
                Registration::Initial,
            )?;
        }
        let weak = Arc::downgrade(&self.0);
        std::thread::spawn(move || {
            let mut switching = !initial;
            let mut limited = false;
            while switching || ready.recv().is_ok() {
                let Some(state) = weak.upgrade() else { break };
                let Some(tree) = state.get() else { break };
                let registration = if switching {
                    Registration::Switch
                } else {
                    let Some(queue) = tree.queue.get() else { break };
                    Registration::Added(queue.take())
                };
                let ok =
                    watch_unignored(&tree.watcher, &tree.root, &tree.opened, registration).is_ok();
                if tree.watcher.strong_count() == 0 {
                    break;
                }
                if switching || !ok && !limited {
                    (tree.changed)(ok);
                    limited |= !ok;
                }
                switching = false;
            }
        });
        Ok(())
    }
}

impl Queue {
    fn add(&self, path: &Path, root: &Path) {
        let mut paths = lock(&self.paths);
        if paths.contains(root) {
            return;
        }
        let wake = paths.is_empty();
        if paths.len() == QUEUE || path == root {
            paths.clear();
            paths.insert(root.to_path_buf());
        } else {
            paths.insert(path.to_path_buf());
        }
        if wake {
            let _ = self.wake.try_send(());
        }
    }

    /// 父目录与子目录都在这一批时，遍历父目录就能覆盖子目录。
    fn take(&self) -> Vec<PathBuf> {
        let paths = std::mem::take(&mut *lock(&self.paths));
        paths
            .iter()
            .filter(|p| !p.ancestors().skip(1).any(|a| paths.contains(a)))
            .cloned()
            .collect()
    }
}

/// 同 [`watch_tree`]，在 Linux 上超出系统允许的数量时改为只监视未被忽略的目录，返回是否如此。
/// `dir` 是实际监视的目录，`opened` 是打开时的路径，排除规则按后者登记。
///
/// 监视器的通知处理函数须先调用 [`NewFolders::record`]。启动后才切换时由 `changed` 通知重新扫描，
/// 参数为真表示未被忽略的目录已全部登记，为假表示名额仍然不足。
///
/// # Errors
///
/// 同 [`watch_tree`]，启动时未被忽略的目录仍然超出监视数量时撤销已经登记的监视。
pub fn watch_large_tree(
    watcher: &Arc<Mutex<RecommendedWatcher>>,
    dir: &Path,
    opened: &Path,
    folders: &NewFolders,
    changed: impl Fn(bool) + Send + Sync + 'static,
) -> notify::Result<bool> {
    if !cfg!(target_os = "linux") {
        return watch_tree(&mut *lock(watcher), dir).map(|()| false);
    }
    let tree = folders.0.get_or_init(|| Tree {
        root: dir.to_path_buf(),
        opened: opened.to_path_buf(),
        watcher: Arc::downgrade(watcher),
        changed: Box::new(changed),
        queue: OnceLock::new(),
    });
    let watched = watch_tree(&mut *lock(watcher), dir);
    match watched {
        Err(error) if matches!(error.kind, ErrorKind::MaxFilesWatch) => {
            folders.start(tree, true)?;
            Ok(true)
        }
        watched => watched.map(|()| false),
    }
}

/// 启动失败后重新登记、运行中从递归监视切换，或补充新增的目录。
enum Registration {
    Initial,
    Switch,
    Added(Vec<PathBuf>),
}

/// 首次登记时遍历整棵树，之后只遍历新增的子树。按工作区根目录匹配各级忽略规则，保留 Git
/// 状态监视，跳过对象库。应在后台线程调用。
fn watch_unignored(
    watcher: &Weak<Mutex<impl notify::Watcher>>,
    root: &Path,
    opened: &Path,
    registration: Registration,
) -> notify::Result<()> {
    let initial = matches!(registration, Registration::Initial);
    let switching = matches!(registration, Registration::Switch);
    let (base, rules) = winc_search::rules_for(opened);
    let excluded = |relative: &Path| {
        if base == opened {
            rules.excludes(relative, true)
        } else {
            rules.excludes(&opened.join(relative), true)
        }
    };
    let mut pending = match registration {
        Registration::Added(mut paths) => {
            // 改名通知不区分文件和目录。切换期间还可能收到即将撤销的监视发来的子目录。
            paths.retain(|path| {
                let Ok(relative) = path.strip_prefix(root) else {
                    return false;
                };
                path.symlink_metadata().is_ok_and(|m| m.is_dir())
                    && relative.ancestors().skip(1).all(|p| {
                        p.as_os_str().is_empty() || git_directory(p).unwrap_or_else(|| !excluded(p))
                    })
            });
            if paths.is_empty() {
                return Ok(());
            }
            paths
        }
        _ => vec![root.to_path_buf()],
    };
    let fresh = || winc_search::walker(root).build_matchers().pop();
    let mut matcher = fresh();
    let mut watched: Vec<PathBuf> = Vec::new();
    let mut retry = Vec::new();
    let mut listed = 0usize;
    while let Some(path) = pending.pop() {
        // 每次只为一个目录持有监视器。切换工作区时不再继续为旧目录占用名额。
        let Some(watcher) = watcher.upgrade() else {
            return Ok(());
        };
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let watch = relative.as_os_str().is_empty()
            || git_directory(relative).unwrap_or_else(|| {
                !excluded(relative)
                    && !matcher
                        .as_mut()
                        .is_some_and(|m| m.matched(relative, true).is_ignore())
            });
        if !watch {
            // 只释放被忽略的子树。先撤掉整棵树会让新增目录抢走原有目录的名额。
            if switching {
                let _ = lock(&watcher).unwatch(&path);
            }
            continue;
        }
        let result = lock(&watcher).watch(&path, RecursiveMode::NonRecursive);
        if let Err(error) = result {
            if switching && path != root && matches!(error.kind, ErrorKind::MaxFilesWatch) {
                // 先继续遍历，等其余被忽略的目录释放名额再补登。
                retry.push(path);
                continue;
            }
            if path == root || matches!(error.kind, ErrorKind::MaxFilesWatch) {
                // 运行期间可能重复登记已有目录，只有首次启动失败时才整批撤销。
                for path in watched {
                    let _ = lock(&watcher).unwatch(&path);
                }
                return Err(error);
            }
            continue;
        }
        listed += 1;
        if listed.is_multiple_of(winc_search::MATCHER_DIRS) {
            matcher = fresh();
        }
        drop(watcher);
        if let Ok(entries) = std::fs::read_dir(&path) {
            pending.extend(
                entries
                    .flatten()
                    .filter_map(|entry| entry.file_type().ok()?.is_dir().then(|| entry.path())),
            );
        }
        if initial {
            watched.push(path);
        }
    }
    if retry.is_empty() {
        Ok(())
    } else {
        watch_unignored(watcher, root, opened, Registration::Added(retry))
    }
}

/// Git 元数据单独判断。保留 `.git` 本身、引用和各工作树的状态文件所在目录，
/// 即使项目排除了整个 `.git`。普通目录返回 `None`。
fn git_directory(relative: &Path) -> Option<bool> {
    let mut parts = relative.iter();
    parts.find(|&part| part == ".git")?;
    Some(match parts.next() {
        None => true,
        Some(name) if name == "refs" => true,
        Some(name) if name == "worktrees" => parts.nth(1).is_none(),
        _ => false,
    })
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 系统通知中的第 `index` 条路径（从 0 起）是否为新建或改名的目标。
///
/// 一条通知同时包含改名前后的路径时，第二条才是目标。系统未区分方向时沿用新建标记，
/// 接收端按路径是否仍然存在判断删除。
pub fn arrived(kind: &EventKind, index: usize) -> bool {
    match kind {
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => false,
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => index == 1,
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_)) => true,
        _ => false,
    }
}

/// 判断一次通知要做的事；打开、读取文件不算变化，没有消息要发送。
#[cfg(test)]
fn classify(event: &notify::Result<notify::Event>) -> Outcome {
    classify_mapped(event, Path::new(""), None)
}

fn classify_mapped(
    event: &notify::Result<notify::Event>,
    base: &Path,
    real: Option<&Path>,
) -> Outcome {
    match event {
        Ok(event) if event.need_rescan() => Outcome::Rescan,
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => Outcome::Send(Vec::new()),
        Ok(event) => Outcome::Send(
            event
                .paths
                .iter()
                .enumerate()
                .map(|(index, path)| {
                    let mapped = real
                        .and_then(|real| path.strip_prefix(real).ok())
                        .filter(|_| !path.starts_with(base))
                        .map(|rest| base.join(rest));
                    let path = mapped.as_deref().unwrap_or(path);
                    let tag = if arrived(&event.kind, index) {
                        b'C'
                    } else {
                        b'P'
                    };
                    let mut message = vec![tag];
                    message.extend_from_slice(&path_bytes(path));
                    message.push(0);
                    message
                })
                .collect(),
        ),
        Err(error) if matches!(error.kind, ErrorKind::MaxFilesWatch) => Outcome::Limit,
        Err(_) => Outcome::Rescan,
    }
}

/// 距离下一次可以要求重新扫描还要等多久；上一次在 `last`，现在是 `now`。
fn rescan_delay(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |last| {
        RESCAN_INTERVAL.saturating_sub(now.saturating_duration_since(last))
    })
}

/// 要求重新扫描：距上一次足够久时立即发送，否则安排在间隔结束时发送一次。
fn request_rescan(throttle: &Arc<Mutex<Throttle>>) {
    let mark = |throttle: &Mutex<Throttle>| {
        let mut state = lock(throttle);
        state.last = Some(Instant::now());
        state.scheduled = false;
    };
    let delay = {
        let mut state = lock(throttle);
        if state.scheduled {
            return;
        }
        let delay = rescan_delay(state.last, Instant::now());
        state.scheduled = !delay.is_zero();
        delay
    };
    if delay.is_zero() {
        mark(throttle);
        send(b"R\0");
        return;
    }
    let throttle = Arc::clone(throttle);
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        mark(&throttle);
        send(b"R\0");
    });
}

/// 发送消息；winc 已退出、管道已关闭时结束进程。
fn send(message: &[u8]) {
    if message.is_empty() {
        return;
    }
    let mut output = io::stdout().lock();
    if output
        .write_all(message)
        .and_then(|()| output.flush())
        .is_err()
    {
        std::process::exit(0);
    }
}

/// 返回路径在消息中的字节，写法见 `winc_backend::host_path`：Unix 上按原样传输（文件名不一定
/// 是 UTF-8），Windows 上盘符作为第一段。
fn path_bytes(path: &Path) -> Vec<u8> {
    winc_backend::host_path::wire(path)
}

/// 把消息中的字节换成路径；不是绝对路径或无法换算时返回 `None`。
fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    winc_backend::host_path::native(bytes).ok()
}

#[cfg(test)]
mod tests;
