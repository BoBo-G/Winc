//! `winc-watch` 的测试：判断通知要做的事，以及重新扫描请求的间隔。

use super::*;

use notify::event::Flag;
use notify::{Error, Event};

#[test]
fn lost_notifications_and_errors_ask_for_a_rescan() {
    let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    assert_eq!(classify(&Ok(lost)), Outcome::Rescan);
    assert_eq!(classify(&Err(Error::generic("x"))), Outcome::Rescan);
}

#[cfg(not(windows))]
type FailFn = Box<dyn FnMut(&Path) -> Option<Error> + Send>;
/// 记下监视和取消监视的路径，`fail` 决定监视哪些路径时出错。
#[cfg(not(windows))]
struct MockWatcher {
    watched: Vec<PathBuf>,
    unwatched: Vec<PathBuf>,
    fail: FailFn,
}

#[cfg(not(windows))]
impl notify::Watcher for MockWatcher {
    fn new<F: notify::EventHandler>(
        _event_handler: F,
        _config: notify::Config,
    ) -> notify::Result<Self> {
        unimplemented!()
    }

    fn watch(&mut self, path: &Path, _recursive_mode: RecursiveMode) -> notify::Result<()> {
        self.watched.push(path.to_path_buf());
        if let Some(error) = (self.fail)(path) {
            return Err(error);
        }
        Ok(())
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.unwatched.push(path.to_path_buf());
        Ok(())
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

#[cfg(not(windows))]
#[test]
fn watch_subtree_validates_failed_paths_and_skips_failed_direct_child() {
    let dir = std::env::temp_dir().join(format!("winc-watch-subtree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let secret = dir.join("secret");
    let ok = dir.join("ok");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::create_dir_all(&ok).unwrap();

    // 空路径与 `dir` 本身出错时直接返回错误，不降级遍历子目录。
    let mut empty = MockWatcher {
        watched: Vec::new(),
        unwatched: Vec::new(),
        fail: Box::new(|_| Some(Error::generic("boom"))),
    };
    assert!(watch_subtree(&mut empty, &dir, true).is_err());
    assert_eq!(empty.watched, vec![dir.clone()]);

    let root = dir.clone();
    let mut self_fail = MockWatcher {
        watched: Vec::new(),
        unwatched: Vec::new(),
        fail: Box::new(move |_| Some(Error::generic("root").add_path(root.clone()))),
    };
    assert!(watch_subtree(&mut self_fail, &dir, true).is_err());
    assert_eq!(self_fail.watched, vec![dir.clone()]);

    // 直接子目录 `secret` 失败时跳过它，只监视其余子目录 `ok`。
    let root = dir.clone();
    let failed = secret.clone();
    let mut skip = MockWatcher {
        watched: Vec::new(),
        unwatched: Vec::new(),
        fail: Box::new(move |path| {
            (path == root).then(|| Error::generic("denied").add_path(failed.clone()))
        }),
    };
    assert!(watch_subtree(&mut skip, &dir, true).is_ok());
    assert_eq!(skip.watched, vec![dir.clone(), ok.clone()]);

    // 兄弟子目录触发 `MaxFilesWatch` 时撤销 `dir` 的监视并返回错误。
    let root = dir.clone();
    let failed = secret.clone();
    let limited_dir = ok.clone();
    let mut limit = MockWatcher {
        watched: Vec::new(),
        unwatched: Vec::new(),
        fail: Box::new(move |path| {
            if path == root {
                Some(Error::generic("denied").add_path(failed.clone()))
            } else if path == limited_dir {
                Some(Error::new(ErrorKind::MaxFilesWatch))
            } else {
                None
            }
        }),
    };
    let error = watch_subtree(&mut limit, &dir, true).unwrap_err();
    assert!(matches!(error.kind, ErrorKind::MaxFilesWatch));
    assert_eq!(limit.unwatched, vec![ok, dir.clone()]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(windows))]
#[test]
fn only_folders_that_are_not_ignored_are_watched_one_by_one() {
    let dir = std::env::temp_dir().join(format!("winc-watch-ignored-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for folder in [
        ".git/objects/ab",
        ".git/refs/heads",
        ".git/worktrees/other",
        "a/node_modules/x",
        "a/src",
        "vendor/cache",
    ] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    std::fs::write(dir.join(".gitignore"), ".git/\nnode_modules\n").unwrap();
    // 打开的是目录链接：排除规则登记在链接下，监视的是它指向的真实目录。
    let opened = dir.with_extension("link");
    winc_search::set_exclude(&opened, Some(&[".git/**".into(), "/vendor".into()]));
    let watched = |dirs| {
        let watcher = Arc::new(Mutex::new(MockWatcher {
            watched: Vec::new(),
            unwatched: Vec::new(),
            fail: Box::new(|_| None),
        }));
        watch_unignored(&Arc::downgrade(&watcher), &dir, &opened, dirs).unwrap();
        let mut watched = std::mem::take(&mut lock(&watcher).watched);
        watched.sort();
        watched
    };
    let all = [
        "",
        ".git",
        ".git/refs",
        ".git/refs/heads",
        ".git/worktrees",
        ".git/worktrees/other",
        "a",
        "a/src",
    ]
    .map(|folder| dir.join(folder));
    assert_eq!(watched(Registration::Initial), all);
    // 之后新建的目录同样按上级目录的忽略规则判断。
    let added = [
        "a/src",
        "a/node_modules",
        "vendor/cache",
        ".git/refs/heads",
        ".git/objects/ab",
    ]
    .map(|path| dir.join(path));
    assert_eq!(
        watched(Registration::Added(added.into())),
        [dir.join(".git/refs/heads"), dir.join("a/src")]
    );
    winc_search::set_exclude(&opened, None);
    let _ = std::fs::remove_dir_all(&dir);
}
