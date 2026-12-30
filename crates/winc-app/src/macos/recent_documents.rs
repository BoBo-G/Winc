//! 系统的最近文档列表：程序坞菜单顶部和「最近使用的项目」中列出的最近打开的目录和文件。
//!
//! 列表由 `NSDocumentController` 保存，winc 未运行时同样可用；选中其中一项时系统经
//! `application:openURLs:` 把目录交回（见 `on_open_files`）。列表不能单独移除某一项，
//! 最近列表变化时清空后按顺序重新记入。

use std::time::Duration;

use super::*;

/// 从列表变化到写入系统的时间，其间的多次变化只写一次。
///
/// 应用刚启动时系统异步清空列表，紧接着记入的条目会一并丢失，写入因此要等启动完成。
const DELAY: Duration = Duration::from_millis(800);

/// 要记入系统的目录和文件。
type Entries = (Vec<PathBuf>, Vec<PathBuf>);

/// 最近一次要记入系统的目录和文件，与这次要记入的相同时不重写。
static NOTED: Mutex<Option<Entries>> = Mutex::new(None);

/// 整个进程最多一个计时器或一次后台检查。挂载盘很慢时只留下最后一次请求。
#[derive(Default)]
struct Queue {
    version: u64,
    active: bool,
    next: Option<Entries>,
}

impl Queue {
    /// 返回是否需要启动计时器。
    fn submit(&mut self, entries: Entries) -> bool {
        self.version = self.version.wrapping_add(1);
        self.next = Some(entries);
        !std::mem::replace(&mut self.active, true)
    }

    fn take(&mut self) -> Option<(u64, Entries)> {
        self.active = self.next.is_some();
        self.next.take().map(|entries| (self.version, entries))
    }
}

static PENDING: std::sync::LazyLock<Mutex<Queue>> = std::sync::LazyLock::new(Mutex::default);

/// 整合各窗口的变动后再在后台检查路径。原窗口关闭时由当前窗口代收结果。
pub fn sync_recent_documents(
    folders: Vec<PathBuf>,
    documents: Vec<PathBuf>,
    proxy: crate::winc::WindowProxy,
) {
    let Ok(mut pending) = PENDING.lock() else {
        return;
    };
    if !pending.submit((folders, documents)) {
        return;
    }
    drop(pending);
    let write = RcBlock::new(move |_timer: *mut AnyObject| {
        let proxy = proxy.clone();
        winc_editor::background::spawn_blocking(move || {
            loop {
                let entries = PENDING.lock().ok().and_then(|mut pending| pending.take());
                let Some((version, (folders, documents))) = entries else {
                    break;
                };
                let (folders, files) = crate::recents::dock_entries(&folders, &documents, |path| {
                    winc_backend::fs::exists(path)
                });
                let _ =
                    proxy.send_event(crate::app::UserEvent::DockChecked(version, folders, files));
            }
        });
    });
    // SAFETY: `scheduledTimerWithTimeInterval:repeats:block:` 是公开 API，在主线程调用，计时器在
    // 主线程的运行循环中触发一次，运行循环在此之前持有计时器和复制的 `write`。
    unsafe {
        let _: *mut AnyObject = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: DELAY.as_secs_f64(),
            repeats: false,
            block: &*write
        ];
    }
}

/// 后台检查期间发生了新的变动时，不能让慢盘上的旧结果覆盖更新的列表。
pub fn apply_recent_documents(version: u64, folders: Vec<PathBuf>, files: Vec<PathBuf>) {
    if !PENDING
        .lock()
        .is_ok_and(|pending| pending.version == version)
    {
        return;
    }
    let Ok(mut noted) = NOTED.lock() else { return };
    let wanted = (folders, files);
    if noted.as_ref() == Some(&wanted) {
        return;
    }
    let (folders, files) = noted.insert(wanted).clone();
    drop(noted);
    note_recent_documents(&folders, &files);
}

/// 清空系统的最近文档列表，再记入 `folders` 和 `documents`。只能在主线程调用。
fn note_recent_documents(folders: &[PathBuf], documents: &[PathBuf]) {
    // SAFETY: `NSDocumentController` 的 `sharedDocumentController`、`clearRecentDocuments:`、
    // `noteNewRecentDocumentURL:` 是公开 API，调用方保证在主线程调用；控制器判空后使用，传入的
    // `NSURL` 在调用期间由 `Retained` 持有。
    unsafe {
        let controller: *mut AnyObject =
            msg_send![class!(NSDocumentController), sharedDocumentController];
        let Some(controller) = controller.as_ref() else {
            return;
        };
        let () = msg_send![controller, clearRecentDocuments: std::ptr::null_mut::<AnyObject>()];
        // 后记入的排在前面：从最早的开始记入，最近的最后记入。
        let entries = (documents.iter().rev().map(|f| (f, false)))
            .chain(folders.iter().rev().map(|f| (f, true)));
        for (path, folder) in entries {
            if let Some(url) = files::file_url(path, folder) {
                let () = msg_send![controller, noteNewRecentDocumentURL: &*url];
            }
        }
    }
}
