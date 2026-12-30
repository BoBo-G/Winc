//! 共享连接的多窗口测试。窗口由 Winc 分配和接管，绘制使用离屏渲染器。

use super::*;
use crate::winc::{Request, Winc, WindowKey};
use std::sync::mpsc;
use std::time::Duration;

fn window(winc: &mut Winc) -> WindowKey {
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    winc.add_detached(app)
}

/// 确认后续缺块在正确窗口的队列里读取，收到通知后按原偏移取到正文。
fn page(winc: &mut Winc, key: WindowKey, offset: u64, expected: &[u8]) {
    let app = winc.app(key);
    app.go_to_offset(&offset.to_string());
    let view = app.editor.active_mut().unwrap().hex.as_deref_mut().unwrap();
    let (sent, wakes) = mpsc::channel();
    view.set_wake(move || {
        let _ = sent.send(remote::read_window());
    });
    assert!(view.paged() && view.prepare_page(80).is_none());
    let owner = wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(owner, Some(key.number()));
    assert!(view.prepare_page(80).is_some(), "{:?}", view.failure());
    assert_eq!(view.bytes(offset, expected.len() as u64), expected);
}

fn move_page(winc: &mut Winc, from: WindowKey, to: WindowKey) {
    let app = winc.app(from);
    let id = app.editor.active().unwrap().id;
    remote::allow_blocking(|| app.move_tabs_into(to, vec![id]));
    let (mut requests, _) = winc.settle_for_test();
    let Some(Request::MoveTabs(source, destination, tabs)) = requests.pop() else {
        panic!("{requests:?}");
    };
    assert_eq!((source, destination), (from, to));
    winc.move_tabs(from, to, tabs);
    assert!(winc.app(from).editor.document(id).is_none());
}

#[test]
fn a_moved_page_keeps_its_cache_but_new_requests_follow_the_destination() {
    let _connections = remote_test();
    let dir = tempfile::tempdir().unwrap();
    let path = winc_config::files::canonicalize(dir.path())
        .unwrap()
        .join("page.txt");
    let text = "1234567\n".repeat(1 << 15);
    std::fs::write(&path, text).unwrap();
    let target = loopback("moved-page");
    let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
    let mut winc = Winc::new(None, None);
    let (a, b) = (window(&mut winc), window(&mut winc));
    winc.app(a).open_remote_pages(&far);
    page(&mut winc, a, 4096, b"1234567\n");
    move_page(&mut winc, a, b);
    let view = winc.app(b).editor.active().unwrap().hex.as_deref().unwrap();
    let before = remote::requests(&target);
    assert_eq!(view.selected_page_text(), Some("1234567\n"));
    assert_eq!(view.bytes(4096, 8), b"1234567\n");
    assert_eq!(remote::requests(&target), before);
    page(&mut winc, b, 65536 + 4096, b"1234567\n");
    remote::disconnect(&target);
}
