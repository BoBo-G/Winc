//! 十六进制视图的测试：从二进制文件的占位页进入，点选、拖选、键盘移动、复制、转到偏移，文件
//! 变化后重新读取，以及从编码菜单切回文本。

use super::*;

/// 有未保存修改的文档切到十六进制之前要确认：没有窗口（测试中）时只在状态栏说明，修改留着。
#[test]
fn a_dirty_document_is_not_switched_to_hex_silently() {
    let dir = sample_folder("hex-dirty");
    let mut app = app_with(&dir.join("short.rs"), false);
    app.run(winc_editor::Command::Insert("x".into()));
    app.show_hex();
    let doc = app.editor.active().unwrap();
    assert!(doc.hex.is_none() && doc.is_dirty());
    assert_eq!(
        app.status.message.as_deref(),
        Some(winc_i18n::t!("workspace-reopen-dirty"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 选区的一部分已经读不到时，不能用空字符串或残缺内容替换剪贴板。
#[test]
fn truncated_hex_selection_keeps_clipboard() {
    let dir = sample_folder("hex-truncate");
    let path = dir.join("short.rs");
    let mut app = app_with(&path, false);
    app.show_hex();
    assert!(app.hex_active());
    app.select_all_hex();
    app.clipboard.set_text("previous".into(), false);
    std::fs::write(&path, b"x").unwrap();
    app.copy_hex(true);
    assert_eq!(app.clipboard.copied.as_deref(), Some("previous"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// 超限页提供只读按需查看，重连后从错误页重试仍是同一标签的十六进制视图。
#[cfg(unix)]
#[test]
fn oversized_remote_hex_can_jump_to_the_end_and_retry_after_reconnect() {
    use std::os::unix::{ffi::OsStrExt, fs::FileExt};
    use winit::keyboard::{Key, NamedKey};

    let _connections = remote::remote_test();
    let dir = sample_folder("hex-large-remote");
    let path = dir.join("large.bin");
    let last = 1u64 << 32;
    let file = std::fs::File::create(&path).unwrap();
    file.write_all_at(b"A", 0).unwrap();
    file.write_all_at(b"B", last).unwrap();
    drop(file);
    let target = remote::loopback("app-hex-large");
    let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
    let mut app = blank_app(false);
    winc_backend::remote::allow_blocking(|| app.editor.open(&far));
    let id = app.editor.active().unwrap().id;
    let open = |app: &mut App| {
        paint(app);
        let action = app
            .hits
            .placeholder
            .iter()
            .find(|(_, a)| *a == PlaceholderAction::ShowHex)
            .unwrap()
            .1;
        app.run_placeholder_action(action);
        let doc = app.editor.active().unwrap();
        assert_eq!(doc.id, id);
        assert!(doc.readonly && doc.hex.as_ref().unwrap().failure().is_none());
    };
    open(&mut app);
    app.hex_key(&Key::Named(NamedKey::End), true);
    assert_eq!(
        app.editor.active().unwrap().hex.as_ref().unwrap().head,
        last
    );
    assert_eq!(app.hex_parts().digits, 9);
    app.copy_hex(true);
    assert_eq!(app.clipboard.copied.as_deref(), Some("B"));
    // 同一目标的新连接不能接手旧视图的复制。
    let view = app.editor.active().unwrap().hex.as_deref().unwrap();
    let copy = view.fetch_bytes(view.selection()).unwrap();
    let writes = std::sync::Arc::default();
    let mut other = blank_app(false);
    app.clipboard.share_writes(std::sync::Arc::clone(&writes));
    other.clipboard.share_writes(writes);
    app.clipboard.set_text("previous".into(), false);
    let prepare = |app: &mut App| {
        let view = app.editor.active().unwrap().hex.as_deref().unwrap();
        app.hex_copy
            .prepare(&mut app.clipboard, view, true)
            .unwrap()
    };
    let earlier = prepare(&mut app);
    let later = prepare(&mut app);
    winc_backend::remote::allow_blocking(later);
    winc_backend::remote::allow_blocking(earlier);
    other.clipboard.set_text("newer".into(), false);
    app.poll_hex_copy();
    assert_eq!(app.clipboard.copied.as_deref(), Some("previous"));
    winc_backend::remote::allow_blocking(prepare(&mut app));
    remote::loopback("app-hex-large");
    app.poll_hex_copy();
    assert_eq!(app.clipboard.copied.as_deref(), Some("previous"));
    let before = winc_backend::remote::requests(&target);
    assert!(winc_backend::remote::allow_blocking(copy).is_err());
    assert_eq!(winc_backend::remote::requests(&target), before);
    open(&mut app);
    app.hex_key(&Key::Named(NamedKey::Home), true);
    app.copy_hex(true);
    assert_eq!(app.clipboard.copied.as_deref(), Some("A"));
    winc_backend::remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}

/// 真实超限入口、换页、只读保护、按偏移跳转和重连重试，切回十六进制仍定位到原字节。
#[cfg(unix)]
#[test]
fn remote_text_pages_stay_read_only_and_keep_the_offset_on_retry() {
    use PlaceholderAction::*;
    use std::os::unix::{ffi::OsStrExt, fs::FileExt};
    use std::time::Duration;
    let _connections = remote::remote_test();
    let dir = sample_folder("remote-text-pages");
    let path = dir.join("large.log");
    let file = std::fs::File::create(&path).unwrap();
    file.write_all_at(&[b'x'; 8192], 0).unwrap();
    file.write_all_at(b"first\r\n", 0).unwrap();
    file.write_all_at(b"second\n", 4096).unwrap();
    file.write_all_at(b"tail", 1 << 32).unwrap();
    drop(file);
    let target = remote::loopback("app-text-pages");
    let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
    let mut app = blank_app(false);
    winc_backend::remote::allow_blocking(|| app.editor.open(&far));
    let id = app.editor.active().unwrap().id;
    let click = |app: &mut App, action| {
        paint(app);
        assert!(app.hits.placeholder.iter().any(|&(_, a)| a == action));
        app.run_placeholder_action(action);
    };
    let read = |app: &mut App, text| {
        let doc = app.editor.active_mut().unwrap();
        assert_eq!(doc.id, id);
        assert!(doc.readonly && doc.save().is_err());
        let view = doc.hex.as_deref_mut().unwrap();
        let (sent, wakes) = std::sync::mpsc::channel();
        view.set_wake(move || {
            let _ = sent.send(());
        });
        while view.page().is_none() {
            view.prepare_page(80);
            assert!(view.failure().is_none());
            if view.page().is_none() {
                wakes.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }
        paint(app);
        app.copy_hex(false);
        assert_eq!(app.clipboard.copied.as_deref(), Some(text));
    };
    click(&mut app, BrowseText);
    read(&mut app, "first\r\n");
    app.run(winc_editor::Command::Insert("blocked".into()));
    assert!(!app.editor.active().unwrap().is_dirty());
    click(&mut app, NextPage);
    read(&mut app, "second\n");
    click(&mut app, PreviousPage);
    read(&mut app, "first\r\n");
    app.go_to_offset("0x100000001");
    read(&mut app, "tail");
    remote::loopback("app-text-pages");
    click(&mut app, BrowseText);
    read(&mut app, "tail");
    click(&mut app, ShowHex);
    let view = app.editor.active().unwrap().hex.as_deref().unwrap();
    assert!(!view.paged());
    assert_eq!(view.head, (1 << 32) + 1);
    winc_backend::remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}

/// 文件树直接进入分页查看。计入所有服务端响应，首屏仍只传一块和少量元数据。
#[cfg(unix)]
#[test]
fn remote_tree_browses_text_without_downloading_or_discarding_edits() {
    use std::io::Read;
    use std::os::unix::{ffi::OsStrExt, fs::FileExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use winc_backend::remote::{Connection, allow_blocking, register, serve};

    struct Counted(std::io::PipeReader, Arc<AtomicUsize>);
    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.fetch_add(n, Ordering::Relaxed);
            Ok(n)
        }
    }

    let _connections = remote::remote_test();
    let (requests, to_server) = std::io::pipe().unwrap();
    let (replies, from_server) = std::io::pipe().unwrap();
    std::thread::spawn(move || {
        let _ = serve(requests, from_server);
    });
    let bytes = Arc::new(AtomicUsize::new(0));
    let reader = Counted(replies, Arc::clone(&bytes));
    let target = winc_backend::Target::new("tree-text-pages").unwrap();
    register(target.clone(), Connection::over(reader, to_server).unwrap());
    let dir = sample_folder("remote-tree-pages");
    let file = std::fs::File::create(dir.join("large.log")).unwrap();
    file.set_len(26 << 20).unwrap();
    file.write_all_at(&[b'a'; 4096], 0).unwrap();
    file.write_all_at(b"first\n", 0).unwrap();
    drop(file);
    let root = winc_backend::virtual_path(&target, dir.as_os_str().as_bytes());
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    allow_blocking(|| app.editor.open_folder(&root)).unwrap();
    let path = root.join("large.log");
    let command = MenuCommand::BrowseRemoteText;
    app.open_context_menu(MenuTarget::Tree(Some(path.clone())), (20.0, 20.0));
    assert!(menu_commands(&app).contains(&(command, true)));
    app.overlays.context_menu = None;
    let before = bytes.load(Ordering::Relaxed);
    app.run_tree_command(command, Some(path));
    let view = app.editor.active_mut().unwrap().hex.as_deref_mut().unwrap();
    let (sent, wakes) = std::sync::mpsc::channel();
    view.set_wake(move || {
        let _ = sent.send(());
    });
    assert!(view.paged() && view.prepare_page(80).is_none());
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(view.prepare_page(80).is_some());
    assert_eq!(view.selected_page_text(), Some("first\n"));
    let traffic = bytes.load(Ordering::Relaxed) - before;
    assert!((65536..131072).contains(&traffic), "{traffic}");
    let short = root.join("short.rs");
    app.open_text_path(&short);
    app.run(winc_editor::Command::Insert("unsaved".into()));
    let edited = text(&app);
    app.run_tree_command(command, Some(short));
    assert!(app.editor.active().unwrap().is_dirty());
    assert_eq!(text(&app), edited);
    // 同一连接上先发出的文本读取即使晚到，也不能覆盖后来选择的字节视图。
    let index = app.editor.open_tab(&root.join("a.txt"));
    let job = app.editor.begin_load(index).unwrap();
    let id = job.id();
    let ticket = app.disk.loads.tickets.issue(id);
    let stale = allow_blocking(|| job.run());
    app.show_hex_now(id);
    app.disk.loads.results.0.send((id, ticket, stale)).unwrap();
    app.poll_loads();
    assert!(app.editor.active().unwrap().hex.is_some());
    winc_backend::remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}
