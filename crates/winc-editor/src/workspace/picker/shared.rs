//! 同一连接上的多个窗口共用一次仍在进行的目录遍历。只共享不可变的文件表，
//! 不保留完成后的缓存。每个窗口的查询、选择、历史和随后收到的监视通知各自处理。

use std::sync::{Mutex, MutexGuard, PoisonError};

use winc_backend::remote;
use winc_search::host::{Exclusion, Listing};

use super::*;
use crate::workspace::listing::run_listing;

/// 远端文件表的来源。全量、增量和附加目录的结果都只能用于原连接和原排除规则。
#[derive(PartialEq, Eq)]
pub(super) struct Source {
    root: PathBuf,
    at: winc_backend::Location,
    serial: Option<u64>,
    exclude: Exclusion,
}

impl Source {
    fn capture(root: &Path) -> Option<Arc<Self>> {
        let at = winc_backend::locate(root)?;
        Some(Arc::new(Self {
            root: root.to_owned(),
            serial: serial(&at),
            at,
            exclude: Exclusion::of(root),
        }))
    }

    pub(super) fn all(root: &Path, extra: &[(String, PathBuf)]) -> Vec<Arc<Self>> {
        std::iter::once(root)
            .chain(extra.iter().map(|(_, path)| path.as_path()))
            .filter_map(Self::capture)
            .collect()
    }

    pub(super) fn current(&self) -> bool {
        // 另一个窗口修改排除规则时连接序号不变。按引用核对，避免每次键入复制全部模式。
        let (root, rules) = winc_search::rules_for(&self.root);
        self.serial == serial(&self.at)
            && self.exclude.patterns.as_deref() == rules.patterns()
            && (rules.patterns().is_none()
                || winc_backend::locate(&root).is_some_and(|at| at.path == self.exclude.root))
    }
}

struct Walk {
    source: Arc<Source>,
    cancel: AtomicBool,
}

struct Listener {
    cancel: Arc<AtomicBool>,
    sender: mpsc::Sender<Option<Patched>>,
    wake: Option<Wake>,
}

struct Pending {
    walk: Arc<Walk>,
    joinable: bool,
    listeners: Vec<Listener>,
}

fn pending() -> MutexGuard<'static, Vec<Pending>> {
    static ACTIVE: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn serial(at: &winc_backend::Location) -> Option<u64> {
    remote::connection_state(&at.target).map(|(id, _)| id)
}

/// 变化到达后，已订阅的窗口各自补上增量。后来打开的窗口没有收到这些通知，不能再加入。
pub(super) fn invalidate(root: &Path) {
    for group in pending().iter_mut().filter(|g| g.walk.source.root == root) {
        group.joinable = false;
    }
}

pub(super) struct Ticket {
    walk: Arc<Walk>,
    cancel: Arc<AtomicBool>,
}

impl Ticket {
    pub(super) fn cancel(&self) {
        if self.cancel.swap(true, Ordering::Relaxed) {
            return;
        }
        let mut all = pending();
        let Some(at) = all.iter().position(|g| Arc::ptr_eq(&g.walk, &self.walk)) else {
            return;
        };
        let group = &mut all[at];
        group
            .listeners
            .retain(|l| !Arc::ptr_eq(&l.cancel, &self.cancel));
        if group.listeners.is_empty() {
            self.walk.cancel.store(true, Ordering::Relaxed);
            all.swap_remove(at);
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) fn start(
    source: Arc<Source>,
    cancel: Arc<AtomicBool>,
    sender: mpsc::Sender<Option<Patched>>,
    wake: Option<Wake>,
) -> Ticket {
    let (ticket, first) = subscribe(
        source,
        Listener {
            cancel,
            sender,
            wake,
        },
    );
    if first {
        let walk = Arc::clone(&ticket.walk);
        background::spawn_blocking(move || walk.run());
    }
    ticket
}

fn subscribe(source: Arc<Source>, listener: Listener) -> (Ticket, bool) {
    let connected = source.serial.is_some();
    let cancel = Arc::clone(&listener.cancel);
    let mut all = pending();
    if let Some(group) = all
        .iter_mut()
        .find(|g| g.joinable && g.walk.source == source)
    {
        let walk = Arc::clone(&group.walk);
        group.listeners.push(listener);
        return (Ticket { walk, cancel }, false);
    }
    let walk = Arc::new(Walk {
        source,
        cancel: AtomicBool::new(false),
    });
    all.push(Pending {
        walk: Arc::clone(&walk),
        joinable: connected,
        listeners: vec![listener],
    });
    (Ticket { walk, cancel }, true)
}

impl Walk {
    fn run(self: &Arc<Self>) {
        let source = &self.source;
        let listing = if source.serial.is_some() && source.current() {
            let listing = Listing {
                root: source.at.path.clone(),
                paths: vec![String::new()],
                layers: None,
                limit: Some(MAX_FILES),
                exclude: source.exclude.clone(),
            };
            run_listing(&source.root, listing, &self.cancel)
        } else {
            None
        };
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let files = Arc::new(remote_table(listing, MAX_FILES, &self.cancel));
        // 不带着登记表的锁发送结果或唤醒事件循环。
        let mut all = pending();
        let Some(at) = all.iter().position(|g| Arc::ptr_eq(&g.walk, self)) else {
            return;
        };
        let group = all.swap_remove(at);
        drop(all);
        for listener in group.listeners {
            let result = Patched {
                files: Some(Arc::clone(&files)),
                missing: Vec::new(),
            };
            if !listener.cancel.load(Ordering::Relaxed)
                && listener.sender.send(Some(result)).is_ok()
                && let Some(wake) = listener.wake
            {
                wake();
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStrExt;
    use std::time::Duration;

    use super::*;

    // 先登记首个窗口，测试决定何时开始读盘，确保窗口在同一次枚举期间加入。
    fn reserve(root: &Path) -> (Ticket, bool) {
        let (sender, _) = mpsc::channel();
        subscribe(
            Source::capture(root).unwrap(),
            Listener {
                sender,
                wake: None,
                cancel: Arc::default(),
            },
        )
    }

    #[test]
    fn concurrent_windows_share_one_walk_and_patch_their_tables_independently() {
        let local = crate::test_util::scratch("shared");
        std::fs::write(local.join("a.rs"), "").unwrap();
        let target = crate::test_util::loopback("index-shared");
        let root = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
        let before = remote::requests(&target);
        let (first, leader) = reserve(&root);
        assert!(leader);
        let walk = Arc::clone(&first.walk);
        let (sender, events) = mpsc::channel();
        let window = |id| {
            let sender = sender.clone();
            FileIndex::spawn(&root, move || {
                let _ = sender.send(id);
            })
        };
        let mut second = window(2);
        let mut third = window(3);
        drop(first);
        assert!(!walk.cancel.load(Ordering::Relaxed));
        walk.run();
        let next = || events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!([next(), next()], [2, 3]);
        assert!(second.poll() && third.poll());
        assert!(Arc::ptr_eq(&second.files, &third.files));
        assert_eq!(second.len(), 1);
        assert_eq!(remote::requests(&target) - before, 1);
        std::fs::write(local.join("b.rs"), "").unwrap();
        second.apply(Changes {
            paths: vec![root.join("b.rs")],
            ..Changes::default()
        });
        assert_eq!(next(), 2);
        assert!(second.poll());
        assert_eq!((second.len(), third.len()), (2, 1));
        // 完成后不复用旧表。新窗口取得更新后的内容。
        let mut fourth = window(4);
        assert_eq!(next(), 4);
        assert!(fourth.poll());
        assert_eq!(fourth.len(), 2);
        assert_eq!(remote::requests(&target) - before, 3);
        // 另一窗口改变规则时没有断线，已建表也不能继续用。
        winc_search::set_exclude(&root, Some(&["b.rs".to_owned()]));
        assert!(!second.covers(&root, &[]) && !third.covers(&root, &[]));
        winc_search::set_exclude(&root, None);
        remote::disconnect(&target);
        let _ = std::fs::remove_dir_all(local);
    }

    #[test]
    fn reconnect_drops_old_deletions_and_does_not_patch_an_old_table() {
        let local = crate::test_util::scratch("patch-reconnect");
        std::fs::write(local.join("a.rs"), "").unwrap();
        let target = crate::test_util::loopback("index-patch-reconnect");
        let root = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
        let (sender, events) = mpsc::channel();
        let mut index = FileIndex::spawn(&root, move || {
            let _ = sender.send(());
        });
        let ready = || events.recv_timeout(Duration::from_secs(5)).unwrap();
        ready();
        assert!(index.poll() && index.len() == 1);
        std::fs::remove_file(local.join("a.rs")).unwrap();
        index.apply(Changes {
            paths: vec![root.join("a.rs")],
            ..Changes::default()
        });
        ready();
        remote::disconnect(&target);
        std::fs::write(local.join("a.rs"), "").unwrap();
        let target = crate::test_util::loopback("index-patch-reconnect");
        assert!(!index.covers(&root, &[]));
        assert!(index.poll());
        assert!(index.take_missing().is_empty());
        assert!(index.failed() && index.is_empty());

        // 只通知了 b.rs，旧连接和新连接的其他条目也可能不同。
        std::fs::write(local.join("b.rs"), "").unwrap();
        index.apply(Changes {
            paths: vec![root.join("b.rs")],
            ..Changes::default()
        });
        ready();
        assert!(index.poll() && !index.failed() && index.len() == 2);
        remote::disconnect(&target);
        let _ = std::fs::remove_dir_all(local);
    }
}
