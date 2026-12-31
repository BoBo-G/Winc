//! 真实的管道通过进程内服务端传回窗口，覆盖终端来源、并发、提前另存和取消。

use super::*;
use crate::app::terminal::TermTab;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use winc_pty::protocol::{Event, FromHelper, Size};

fn request(tab: u16, path: &std::path::Path) -> FromHelper {
    FromHelper::Event {
        tab,
        event: Event::OpenStdin(path.as_os_str().as_bytes().to_vec()),
    }
}

fn pipe(root: &std::path::Path, name: &str) -> PathBuf {
    let dir = root.join(format!("winc.{name}"));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("stdin");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    path
}

fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < end, "等待标准输入超时");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn writer(path: &std::path::Path) -> std::fs::File {
    let file = wait(|| {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => Some(file),
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => None,
            Err(e) => panic!("{e}"),
        }
    });
    // 与 shell 一样，打开成功即解除管道名，应用不能依赖文件继续存在。
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
    file
}

fn drain(app: &mut App, id: DocumentId) {
    wait(|| {
        app.poll_stdin(id);
        (!app.reading_stdin(id)).then_some(())
    });
}

#[test]
fn remote_stdin_is_independent_editable_and_saved_only_at_the_chosen_path() {
    let _connections = remote_test();
    let target = loopback("app-remote-stdin");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("空 格; '$");
    std::fs::create_dir(&root).unwrap();
    let mut app = blank_app(false);
    let mut tab = TermTab::new(2, Size::default());
    tab.set_remote_target(Some(target.clone()));
    app.terminal.tabs.push(TermTab::new(1, Size::default()));
    app.terminal.tabs.push(tab);
    let a = pipe(&root, "0123456789");
    let b = pipe(&root, "abcdefghij");
    let count = app.editor.tab_count();
    for invalid in [
        request(1, &a),
        request(3, &a),
        request(2, &root.join("stdin")),
    ] {
        app.terminal_message(invalid);
        assert_eq!(app.editor.tab_count(), count);
    }
    app.terminal_message(request(2, &a));
    let first = app.editor.active().unwrap().id;
    let mut a_writer = writer(&a);
    a_writer.write_all("第一行\n".as_bytes()).unwrap();
    wait(|| {
        app.poll_stdin(first);
        let doc = app.editor.document(first).unwrap();
        (doc.text().end_pos() == 4).then_some(())
    });
    assert!(app.reading_stdin(first));
    let destination =
        winc_backend::virtual_path(&target, root.join("untouched").as_os_str().as_bytes());
    let session = remote::Session::for_path(&destination).unwrap();
    assert!(!app.save_to_remote(first, destination, session, None, Default::default()));
    assert!(app.editor.document(first).unwrap().path.is_none());

    app.terminal_message(request(2, &b));
    let second = app.editor.active().unwrap().id;
    assert_ne!(first, second);
    writer(&b).write_all("另一份🙂".as_bytes()).unwrap();
    drain(&mut app, second);
    let doc = app.editor.document(second).unwrap();
    assert!(doc.path.is_none() && doc.unwritable_reason().is_none());
    assert_eq!(doc.text_range(0, doc.text().end_pos()).unwrap(), "另一份🙂");
    assert!(app.reading_stdin(first));
    a_writer.write_all(b"tail").unwrap();
    drop(a_writer);
    drain(&mut app, first);
    let doc = app.editor.document(first).unwrap();
    assert!(doc.path.is_none() && doc.unwritable_reason().is_none() && !doc.is_dirty());
    let save = root.join("chosen.txt");
    assert!(app.save_picked(first, save.clone()));
    assert_eq!(std::fs::read_to_string(save).unwrap(), "第一行\ntail");
    assert!(!a.exists() && !b.exists());
    remote::disconnect(&target);
}

#[test]
fn remote_stdin_rejects_files_and_releases_the_reader_on_close_or_save() {
    let _connections = remote_test();
    let target = loopback("app-remote-stdin-cancel");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut app = blank_app(false);
    let regular = root.join("winc.0000000000/stdin");
    std::fs::create_dir(regular.parent().unwrap()).unwrap();
    std::fs::write(&regular, "keep").unwrap();
    app.open_remote_stdin(
        remote::Session::capture(&target).unwrap(),
        regular.as_os_str().as_bytes(),
    );
    let id = app.editor.active().unwrap().id;
    drain(&mut app, id);
    assert!(app.notices.take_text().is_some());
    assert_eq!(app.editor.document(id).unwrap().text().end_pos(), 0);
    assert_eq!(std::fs::read_to_string(regular).unwrap(), "keep");
    for save in [false, true] {
        let path = pipe(&root, "Ab01Cd23Ef");
        app.open_remote_stdin(
            remote::Session::capture(&target).unwrap(),
            path.as_os_str().as_bytes(),
        );
        let id = app.editor.active().unwrap().id;
        let mut input = writer(&path);
        if save {
            assert!(app.save_picked(id, root.join("early.txt")));
        } else {
            app.discard_tab(id);
        }
        assert!(!app.reading_stdin(id));
        wait(|| match input.write(b"x") {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Some(()),
            _ => None,
        });
        app.poll_stdin(id);
    }
    assert_eq!(std::fs::read(root.join("early.txt")).unwrap(), b"");
    remote::disconnect(&target);
}

#[test]
fn remote_open_wait_blocks_until_tab_closes_and_rejects_directories() {
    use std::io::{BufRead, BufReader, Read};
    use std::time::Duration;

    let _connections = remote_test();
    let target = loopback("app-remote-wait");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let msg = root.join("COMMIT_EDITMSG");
    std::fs::write(&msg, "initial").unwrap();

    let mut app = blank_app(false);
    let mut tab = TermTab::new(7, Size::default());
    tab.set_remote_target(Some(target.clone()));
    app.terminal.tabs.push(tab);

    // 创建一个 `winc.XXXXXXXXXX/wait` FIFO，模拟 `winc-editor.sh` 等待端。
    let fifo_dir = root.join("winc.Wait012345");
    std::fs::create_dir(&fifo_dir).unwrap();
    let fifo = fifo_dir.join("wait");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let fifo_reader_path = fifo.clone();
    std::thread::spawn(move || {
        let file = std::fs::File::open(&fifo_reader_path).unwrap();
        let _ = std::fs::remove_file(&fifo_reader_path);
        let _ = std::fs::remove_dir(fifo_reader_path.parent().unwrap());
        let mut reader = BufReader::new(file);
        let mut ack = String::new();
        reader.read_line(&mut ack).unwrap();
        let _ = ready_tx.send(ack);
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
        let _ = done_tx.send(rest);
    });

    app.terminal_message(FromHelper::Event {
        tab: 7,
        event: Event::OpenWait {
            fifo: fifo.as_os_str().as_bytes().to_vec(),
            files: vec![(msg.as_os_str().as_bytes().to_vec(), 1, 1)],
        },
    });
    // 标签仍打开时仅收到确认行 `.\n`，不会提前结束等待。
    assert_eq!(
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ".\n"
    );
    assert!(done_rx.try_recv().is_err());

    let doc_id = app.editor.active().unwrap().id;
    app.discard_tab(doc_id);
    app.check_waiting();
    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        "ok\n"
    );

    // 传入目录时 `winc-editor.sh` 应直接以非零退出。
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../winc-pty/shell/winc-editor.sh");
    let status = std::process::Command::new("sh")
        .arg(&script)
        .arg(&root)
        .env("WINC_EDITOR_NONCE", "0123456789abcdef")
        .status()
        .unwrap();
    assert!(!status.success());

    remote::disconnect(&target);
}
