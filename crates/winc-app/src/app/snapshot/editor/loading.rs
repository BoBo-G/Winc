//! 分开模拟索引首段就绪和全文结果到达。读取任务在测试线程执行，交接时机不依赖机器快慢。

use super::*;
use std::io::Write;

fn first_block(head: &str) -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opening.txt");
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(head.as_bytes()).unwrap();
    let block = format!("{}\n", "a".repeat(127)).repeat(512);
    for _ in 0..257 {
        file.write_all(block.as_bytes()).unwrap();
    }
    file.write_all(b"beyond-prefix\n").unwrap();
    drop(file);
    let mut app = blank_app(false);
    let index = app.editor.open_tab(&path);
    queue_read(&mut app, index);
    (dir, app)
}

fn queue_read(app: &mut App, index: usize) {
    let job = app.editor.begin_load(index).unwrap();
    let id = job.id();
    let ticket = app.disk.loads.tickets.issue(id);
    app.disk.loads.since = Some((id, std::time::Instant::now()));
    app.disk.loads.progress.insert(id, job.progress());
    app.disk
        .loads
        .results
        .0
        .send((id, ticket, job.run()))
        .unwrap();
}

#[test]
fn prefix_edits_merge_once_keep_crlf_and_bom_and_never_save_the_partial_file() {
    let (dir, mut app) = first_block("\u{feff}甲\r\n乙\r\n丙\r\n");
    let path = dir.path().join("opening.txt");
    let original = std::fs::read(&path).unwrap();
    assert!(app.prefix_editable());
    app.run(Command::Insert("not shown".into()));
    assert!(app.prefix_draft().is_none());
    paint_once(&mut app);
    app.editor.set_all_locked(true);
    app.run(Command::Insert("blocked".into()));
    assert!(app.prefix_draft().is_none());
    app.editor.set_all_locked(false);
    app.place_prefix_caret(1, 1);
    app.insert_typed_text("💡".into());
    app.run(Command::Newline);
    app.run(Command::Paste("🙂\nx".into()));
    app.run(Command::Backspace { word: false });
    app.run(Command::Undo);
    app.run(Command::Redo);
    let after = "甲\r\n乙💡\r\n🙂\r\n";
    let head = after.chars().count();
    let draft = app.prefix_draft().unwrap();
    assert_eq!(draft.selection, Selection::point(head));
    assert_eq!(draft.text_range(0, head).as_deref(), Some(after));
    assert!(app.asks_before_quit());
    let pending = app.editor.active_mut().unwrap();
    assert!(pending.is_pending() && !pending.is_dirty());
    assert!(pending.save().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    paint_once(&mut app);
    app.poll_loads();
    app.poll_loads();
    let doc = app.editor.active().unwrap();
    assert!(doc.is_large() && doc.is_dirty());
    assert_eq!(doc.selection, Selection::point(head));
    assert_eq!(
        doc.text_range(0, head + 3).unwrap(),
        format!("{after}\r\n丙")
    );
    assert_eq!(
        doc.text_range(doc.text().end_pos() - 14, doc.text().end_pos())
            .unwrap(),
        "beyond-prefix\n"
    );
    app.run(Command::Undo);
    let doc = app.editor.active().unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.text_range(0, 7).unwrap(), "甲\r\n乙\r\n丙");
    app.run(Command::Redo);
    let target = dir.path().join("result.txt");
    app.editor
        .active_mut()
        .unwrap()
        .save_as(target.clone())
        .unwrap();
    let mut expected = format!("\u{feff}{after}").into_bytes();
    expected.extend_from_slice(&original["\u{feff}甲\r\n乙".len()..]);
    assert_eq!(std::fs::read(target).unwrap(), expected);
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[test]
fn prefix_recovery_never_writes_to_a_changed_source() {
    for scenario in ["rename", "truncate", "replace"] {
        let (dir, mut app) = first_block("start\n");
        paint_once(&mut app);
        app.run(Command::Insert("recover ".into()));
        let id = app.editor.active().unwrap().id;
        assert!(app.unsaved_on_quit().iter().any(|(i, _)| *i == id));
        match scenario {
            "rename" => {
                app.editor.active_mut().unwrap().path = Some(dir.path().join("another.txt"))
            }
            "truncate" => std::fs::OpenOptions::new()
                .write(true)
                .open(dir.path().join("opening.txt"))
                .unwrap()
                .set_len(1 << 20)
                .unwrap(),
            "replace" => {
                let path = dir.path().join("opening.txt");
                std::fs::rename(&path, dir.path().join("moved.txt")).unwrap();
                std::fs::write(path, "start\nreplacement\n").unwrap();
            }
            _ => unreachable!(),
        }
        app.poll_loads();
        let saved: Vec<_> = app
            .editor
            .documents
            .iter()
            .filter(|d| d.is_dirty())
            .collect();
        assert_eq!(saved.len(), 1, "{scenario}");
        assert!(saved[0].path.is_none());
        assert_eq!(saved[0].text_range(0, 13).unwrap(), "recover start");
        assert!(
            std::fs::read(dir.path().join("opening.txt"))
                .unwrap()
                .starts_with(b"start\n")
        );
        assert!(!dir.path().join("another.txt").exists());
    }
}

#[test]
fn prefix_switching_tabs_keeps_edits_with_the_original_load_and_respects_undo() {
    for undo in [false, true] {
        let (_dir, mut app) = first_block("start\n");
        let id = app.editor.active().unwrap().id;
        paint_once(&mut app);
        app.run(Command::Insert("before ".into()));
        if undo {
            app.run(Command::Undo);
        }
        app.new_file_with_text("current".into(), None);
        app.poll_loads();
        assert_eq!(
            app.editor.active().unwrap().text_range(0, 7).unwrap(),
            "current"
        );
        let loaded = app.editor.document(id).unwrap();
        assert_eq!(loaded.is_dirty(), !undo);
        assert_eq!(
            loaded.text_range(0, 5).unwrap(),
            if undo { "start" } else { "befor" }
        );
    }
}

#[test]
fn prefix_ime_composition_never_enters_the_file_until_commit_and_hands_off_once() {
    use winit::event::Ime;
    for finish_before_commit in [false, true] {
        let (_dir, mut app) = first_block("before\n");
        app.focus = Focus::Editor;
        paint_once(&mut app);
        app.place_prefix_caret(0, 2);
        app.on_ime(Ime::Preedit("zhong".into(), Some((5, 5))));
        paint_once(&mut app);
        assert!(!app.prefix_draft().unwrap().is_dirty());
        assert!(app.ime.cursor.is_some());
        if finish_before_commit {
            app.poll_loads();
        }
        app.on_ime(Ime::Preedit(String::new(), None));
        app.on_ime(Ime::Commit("中".into()));
        app.poll_loads();
        assert_eq!(
            app.editor.active().unwrap().text_range(0, 8).unwrap(),
            "be中fore\n"
        );
        app.run(Command::Undo);
        assert!(!app.editor.active().unwrap().is_dirty());
    }
}

fn backed_prefix() -> (tempfile::TempDir, App, winc_editor::backup::Backups) {
    let (dir, mut app) = first_block("\u{feff}甲\r\n乙\r\n");
    let root = dir.path().join("backups");
    let backups = winc_editor::backup::Backups::new(&root, app.editor.root());
    app.backup.root = Some(root);
    paint_once(&mut app);
    (dir, app, backups)
}

#[test]
fn prefix_crash_recovers_one_untitled_fragment_even_when_hot_exit_is_off() {
    let (dir, mut app, backups) = backed_prefix();
    app.config.hot_exit = Some(false);
    let path = dir.path().join("opening.txt");
    let bytes = std::fs::read(&path).unwrap();
    app.place_prefix_caret(1, 1);
    assert_eq!(app.backup_tick(Instant::now()), None);
    assert!(app.backup.job.is_none());
    app.run(Command::Insert("💡".into()));
    assert!(app.backup.job.is_none(), "按键只安排备份");
    assert_eq!(app.backup_tick(Instant::now()), None);
    app.collect_backups(true);
    let first = backups.read_all().pop().unwrap();
    assert!(first.path.is_none());
    assert!(first.text().unwrap().starts_with("甲\r\n乙💡"));
    assert!(std::fs::metadata(&first.file).unwrap().len() < 128 << 10);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&first.file).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    app.run(Command::Newline);
    let due = app.backup_tick(Instant::now()).unwrap();
    app.run(Command::Insert("末".into()));
    assert_eq!(app.backup_tick(due - Duration::from_millis(1)), Some(due));
    app.backup_tick(due);
    app.collect_backups(true);
    assert_eq!(backups.read_all()[0].file, first.file);
    let selection = app.prefix_draft().unwrap().selection;
    // 不调用退出、保存或会话记录，直接销毁窗口，随后沿用正常启动恢复过程。
    drop(app);
    let mut editor = Editor::default();
    editor.open_tab(&path);
    let root = dir.path().join("backups");
    let restored = crate::app::restore_at_launch(&mut editor, None, Some(&root));
    assert_eq!(editor.documents.len(), 2);
    let recovered = editor.documents.iter().find(|d| d.is_dirty()).unwrap();
    assert!(recovered.path.is_none());
    assert_eq!(recovered.selection, selection);
    assert_eq!(recovered.line_ending.as_str(), "\r\n");
    assert!(
        recovered
            .text()
            .rope()
            .unwrap()
            .to_string()
            .starts_with("甲\r\n乙💡\r\n末")
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    drop(restored);
}

#[test]
fn prefix_backup_keeps_its_identity_across_cancel_close_and_inflight_handoff() {
    for reason in ["cancel", "close", "lock", "merge"] {
        let (_dir, mut app, backups) = backed_prefix();
        let id = app.editor.active().unwrap().id;
        app.run(Command::Insert("A".into()));
        let draft = app.prefix_draft().unwrap().id;
        assert_ne!(id, draft);
        app.backup_tick(Instant::now());
        // 离屏窗口同步写入，用通道延迟完成通知，合入或转标签后必须覆盖同一份快照。
        let (send, receive) = std::sync::mpsc::channel();
        app.backup.job = Some(receive);
        app.run(Command::Insert("B".into()));
        assert_eq!(
            app.backup_tick(Instant::now() + Duration::from_secs(2)),
            None
        );
        assert!(app.backup.job.is_some());
        send.send(Vec::new()).unwrap();
        match reason {
            "cancel" => app.cancel_load(id),
            "close" => app.close_tab(app.editor.active.unwrap()),
            "lock" => app.editor.set_all_locked(true),
            _ => {}
        }
        app.poll_loads();
        app.collect_backups(true);
        let first = backups.read_all().pop().unwrap();
        app.backup_tick(Instant::now());
        app.collect_backups(true);
        let saved = backups.read_all();
        assert_eq!(saved.len(), 1, "{reason}");
        assert_eq!(saved[0].file, first.file);
        if reason == "merge" {
            assert!(saved[0].is_incremental());
            assert_eq!(saved[0].path, app.editor.document(id).unwrap().path);
            assert!(app.editor.document(draft).is_none());
            assert!(app.editor.document(id).unwrap().is_dirty());
            assert!(app.asks_before_quit());
        } else {
            assert!(saved[0].path.is_none());
            assert!(saved[0].text().unwrap().starts_with("AB甲"), "{reason}");
            assert!(app.editor.document(draft).unwrap().path.is_none());
        }
    }
}

#[test]
fn prefix_backup_follows_undo_handoff_and_confirmed_discard() {
    let (_dir, mut app, backups) = backed_prefix();
    app.run(Command::Insert("A".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert_eq!(backups.read_all().len(), 1);
    app.run(Command::Undo);
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert!(backups.read_all().is_empty());

    app.run(Command::Redo);
    app.poll_loads();
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert_eq!(backups.read_all().len(), 1);
    app.run(Command::Insert("after".into()));
    if let Some(due) = app.backup_tick(Instant::now()) {
        app.backup_tick(due);
    }
    app.collect_backups(true);
    let saved = backups.read_all();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].is_incremental());
    assert_eq!(saved[0].selection, app.editor.active().unwrap().selection);

    app.request_quit();
    app.answer_save_prompt(SaveChoice::Cancel);
    assert_eq!(backups.read_all().len(), 1);
    app.request_quit();
    app.answer_save_prompt(SaveChoice::Discard);
    assert!(app.closing.quit_requested);
    app.prepare_exit();
    assert!(backups.read_all().is_empty());
}

#[test]
fn prefix_backup_obeys_the_folder_lock_and_does_not_accelerate_other_documents() {
    let (_dir, mut app, backups) = backed_prefix();
    let lock = backups.lock().unwrap();
    app.run(Command::Insert("A".into()));
    let now = Instant::now() + Duration::from_secs(3600);
    let due = app.backup_tick(now).unwrap();
    assert!(app.backup.job.is_none());
    assert!(backups.read_all().is_empty());
    drop(lock);
    let id = app.editor.active().unwrap().id;
    app.new_file_with_text("unrelated".into(), None);
    app.run(Command::Insert("unsaved".into()));
    app.activate_tab(app.editor.index_of(id).unwrap());
    paint_once(&mut app);
    app.run(Command::Insert("B".into()));
    assert!(now < due);
    app.backup_tick(now);
    app.collect_backups(true);
    let saved = backups.read_all();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].text().unwrap().starts_with("AB甲"));
    assert_eq!(app.backup_tick(now), Some(due));
    app.backup_tick(due);
    app.collect_backups(true);
    assert_eq!(backups.read_all().len(), 2);
}

#[test]
fn prefix_failed_rewrite_keeps_old_snapshot_only_until_undo() {
    let (_dir, mut app, backups) = backed_prefix();
    app.run(Command::Insert("A".into()));
    app.backup_tick(Instant::now());
    let id = app.prefix_draft().unwrap().id;
    app.run(Command::Insert("B".into()));
    let (send, receive) = std::sync::mpsc::channel();
    app.backup.job = Some(receive);
    send.send(vec![(id, "write failed".to_owned())]).unwrap();
    app.collect_backups(true);
    assert_eq!(backups.read_all().len(), 1);
    app.run(Command::Undo);
    app.run(Command::Undo);
    assert!(!app.prefix_draft().unwrap().is_dirty());
    app.backup_tick(Instant::now());
    assert!(backups.read_all().is_empty());
}

#[test]
fn prefix_discard_waits_for_the_last_write_when_closing_a_folderless_window() {
    let (_dir, mut app, backups) = backed_prefix();
    app.run(Command::Insert("A".into()));
    app.backup_tick(Instant::now());
    let file = backups.read_all().pop().unwrap().file;
    app.run(Command::Insert("B".into()));
    let snapshot = backups
        .snapshot(
            app.prefix_draft().unwrap(),
            file.file_name().unwrap().to_str().unwrap(),
            0,
        )
        .unwrap();
    app.request_close(CloseRequest::CloseWindow { discard: false });
    assert!(app.closing.prompt.is_some());
    let (send, receive) = std::sync::mpsc::channel();
    app.backup.job = Some(receive);
    let writer = std::thread::spawn(move || {
        // 模拟已排队、在确认放弃后才落盘的备份。
        std::thread::sleep(Duration::from_millis(20));
        snapshot.write().unwrap();
        send.send(Vec::new()).unwrap();
    });
    app.answer_save_prompt(SaveChoice::Discard);
    writer.join().unwrap();
    assert!(app.backup.job.is_none());
    assert!(!file.exists());
}

fn restart_pending(root: &Path) -> App {
    let mut app = blank_app(false);
    app.backup.root = Some(root.to_owned());
    let restored = crate::app::restore_at_launch(&mut app.editor, None, Some(root));
    app.adopt_restored(restored);
    assert_eq!(app.editor.documents.len(), 1);
    let doc = app.editor.active().unwrap();
    assert!(doc.is_pending() && doc.recovery_pending());
    assert!(app.backup_tick(Instant::now()).is_none());
    app
}

fn check_pending_target(app: &mut App) {
    let original = app.editor.active().unwrap();
    let id = original.id;
    let path = original.path.clone().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(original.is_pending() && !original.is_dirty());
    // 延迟到达的“以十六进制打开”同样不能抛弃尚未交接的输入或待恢复增量。
    app.show_hex_now(id);
    assert!(app.pending_edits(app.editor.active().unwrap()));
    app.new_file();
    app.run(Command::Insert("other draft".into()));
    let other = app.editor.active().unwrap().id;
    assert_ne!(id, other);
    assert!(!app.save_document(other, Some(path.clone())));
    assert!(app.editor.document(other).unwrap().path.is_none());
    assert!(app.editor.document(id).unwrap().is_pending());
    assert!(app.notices.take_text().unwrap().contains("opening.txt"));

    // 替换结果包含磁盘上的原文。不能把有待交接输入的占位标签当成未打开的文件写回。
    app.open_global_search(true);
    app.panels.global.query.set_text("beyond-prefix");
    app.panels.global.replace.set_text("changed");
    app.run_global_search();
    app.panels.global.engine.wait();
    app.poll_global();
    assert_eq!(app.panels.global.engine.total(), 1);
    assert!(!app.panels.global.engine.is_incomplete());
    app.ask_replace_all();
    app.poll_replace_all();
    assert!(app.notices.take_text().unwrap().contains("opening.txt"));
    assert!(app.editor.document(id).unwrap().is_pending());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn pending_edits_block_save_as_and_global_replace_before_handoff() {
    let (dir, mut app, backups) = backed_prefix();
    app.run(Command::Insert("mine".into()));
    check_pending_target(&mut app);
    app.poll_loads();
    let first = &app.editor.documents[0];
    assert!(first.is_large() && first.is_dirty());
    assert_eq!(first.text_range(0, 5).unwrap(), "mine甲");
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    let snapshot = backups
        .read_all()
        .into_iter()
        .find(|b| b.is_incremental())
        .unwrap();
    let saved = std::fs::read(&snapshot.file).unwrap();
    // 只保留待恢复的大文件，另一份未命名草稿不会随测试重启。
    drop(app);
    let mut next = restart_pending(&dir.path().join("backups"));
    check_pending_target(&mut next);
    assert_eq!(std::fs::read(snapshot.file).unwrap(), saved);
    next.activate_tab(0);
    next.load_active_in_background();
    next.poll_loads();
    let doc = next.editor.active().unwrap();
    assert!(doc.is_dirty() && !doc.recovery_failed());
    assert_eq!(doc.text_range(0, 5).unwrap(), "mine甲");
}

#[test]
fn incremental_crash_restores_full_edits_and_requires_an_explicit_save() {
    let (dir, mut app, backups) = backed_prefix();
    app.config.hot_exit = Some(false);
    app.poll_loads();
    let path = dir.path().join("opening.txt");
    let root = dir.path().join("backups");
    let bytes = std::fs::read(&path).unwrap();
    assert!(app.editor.active().unwrap().is_large());
    app.run(Command::Insert("首💡".into()));
    assert!(app.backup.job.is_none(), "输入时只安排快照");
    let now = Instant::now();
    assert_eq!(app.backup_tick(now), None);
    app.collect_backups(true);
    let first = backups.read_all().pop().unwrap();
    assert!(first.is_incremental());
    assert!(std::fs::metadata(&first.file).unwrap().len() < 4096);
    assert!(app.asks_before_quit());
    let doc = app.editor.active_mut().unwrap();
    doc.selection = Selection::point(doc.text().end_pos());
    app.run(Command::Insert("尾".into()));
    let due = app.backup_tick(now).unwrap();
    assert_eq!(due - now, Duration::from_millis(250));
    app.run(Command::Insert("🙂".into()));
    assert_eq!(app.backup_tick(due - Duration::from_millis(1)), Some(due));
    app.backup_tick(due);
    app.collect_backups(true);
    let saved = backups.read_all();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].file, first.file);
    assert!(std::fs::metadata(&first.file).unwrap().len() < 4096);
    let selection = app.editor.active().unwrap().selection;
    assert_eq!(saved[0].selection, selection);
    drop(app);

    let mut next = restart_pending(&root);
    let index = next.editor.active.unwrap();
    queue_read(&mut next, index);
    assert!(next.reading_lines().is_some());
    assert!(!next.prefix_editable());
    next.poll_loads();
    let doc = next.editor.active().unwrap();
    assert!(doc.is_large() && doc.is_dirty() && !doc.recovery_failed());
    assert_eq!(doc.selection, selection);
    assert_eq!(doc.text_range(0, 5).unwrap(), "首💡甲\r\n");
    let end = doc.text().end_pos();
    assert_eq!(
        doc.text_range(end - 16, end).unwrap(),
        "beyond-prefix\n尾🙂"
    );
    assert!(next.asks_before_quit());
    assert!(!next.kept_on_quit(doc));
    assert!(!doc.can_save_quietly());
    next.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
    next.auto_save(&[doc.id]);
    next.wait_for_saves();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(next.editor.active().unwrap().is_dirty());
    next.editor.active_mut().unwrap().save().unwrap();
    assert!(next.editor.active().unwrap().can_save_quietly());
    next.backup_tick(Instant::now());
    next.collect_backups(true);
    assert!(backups.read_all().is_empty());
    let mut expected = "\u{feff}首💡".as_bytes().to_vec();
    expected.extend_from_slice(&bytes[3..]);
    expected.extend_from_slice("尾🙂".as_bytes());
    assert_eq!(std::fs::read(path).unwrap(), expected);
}

#[test]
fn incremental_recovery_requires_explicit_save_even_in_another_window() {
    let (dir, mut app, _backups) = backed_prefix();
    app.poll_loads();
    app.run(Command::Insert("x".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    drop(app);
    let path = dir.path().join("opening.txt");
    let bytes = std::fs::read(&path).unwrap();
    let mut next = restart_pending(&dir.path().join("backups"));
    assert!(!crate::app::workspace::tab_windows::movable(
        next.editor.active().unwrap()
    ));
    next.load_active_in_background();
    next.poll_loads();
    let doc = next.editor.active().unwrap();
    assert!(crate::app::workspace::tab_windows::movable(doc));
    let id = doc.id;
    let mut winc = crate::winc::Winc::new(None, None);
    let source = winc.add_detached(next);
    winc.app(source).copy_tabs_to_new_window(&[id]);
    let (requests, _) = winc.settle_for_test();
    let [crate::winc::Request::CopyToNewWindow(handoff)] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    let target = winc.add_detached(blank_app(false));
    let other = winc.app(target);
    other.new_file();
    other.adopt_documents(handoff.take());
    let doc = other.editor.active().unwrap();
    let new_id = doc.id;
    assert_ne!(new_id, id);
    assert!(doc.is_dirty() && !doc.can_save_quietly());
    other.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
    other.auto_save(&[new_id]);
    other.wait_for_saves();
    assert!(other.editor.active().unwrap().is_dirty());
    assert!(winc.app(source).editor.document(id).unwrap().is_dirty());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn moving_to_a_locked_window_rechecks_unsaved_edits_and_survives_failed_save() {
    use crate::winc::{Request, Winc};
    let (dir, mut app, backups) = backed_prefix();
    let root = dir.path().join("backups");
    app.poll_loads();
    let id = app.editor.active().unwrap().id;
    let mut winc = Winc::new(None, None);
    let source = winc.add_detached(app);
    let mut other = blank_app(false);
    other.backup.root = Some(root.clone());
    let target = winc.add_detached(other);
    winc.app(source).move_tabs_into(target, vec![id]);
    let (mut requests, _) = winc.settle_for_test();
    let Some(Request::MoveTabs(from, to, tabs)) = requests.pop() else {
        panic!("{requests:?}");
    };
    // 路径解析期间才产生修改。接收窗口和来源窗口共用备份目录，拿不到第二把锁。
    let app = winc.app(source);
    app.run(Command::Insert("late".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert!(backups.lock().is_none());
    let first = backups.read_all().pop().unwrap().file;
    let bad = dir.path().join("opening.txt").join("blocked");
    assert!(app.editor.document_mut(id).unwrap().save_as(bad).is_err());
    winc.move_tabs(from, to, tabs);
    let app = winc.app(source);
    assert!(app.notices.take_text().unwrap().contains("opening.txt"));
    assert!(app.editor.document(id).unwrap().is_dirty());
    app.backup_tick(Instant::now() + Duration::from_secs(2));
    app.collect_backups(true);
    assert!(winc.app(target).editor.documents.is_empty());
    let saved = backups.read_all();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].file, first);
    drop(winc);
    let mut restored = restart_pending(&root);
    restored.load_active_in_background();
    restored.poll_loads();
    assert_eq!(
        restored.editor.active().unwrap().text_range(0, 4).unwrap(),
        "late"
    );
}

#[test]
fn incremental_recovery_survives_closing_before_load_and_rejects_a_changed_source() {
    let (dir, mut app, backups) = backed_prefix();
    app.run(Command::Insert("A".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    let file = backups.read_all().pop().unwrap().file;
    app.poll_loads();
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert!(backups.read_all()[0].is_incremental());
    let path = dir.path().join("opening.txt");
    let root = dir.path().join("backups");
    let backup = std::fs::read(&file).unwrap();
    drop(app);

    let mut canceled = restart_pending(&root);
    canceled.close_tab(canceled.editor.active.unwrap());
    canceled.backup_tick(Instant::now());
    canceled.collect_backups(true);
    assert_eq!(std::fs::read(&file).unwrap(), backup);
    drop(canceled);

    std::fs::write(&path, "new content").unwrap();
    let mut next = restart_pending(&root);
    next.load_active_in_background();
    next.poll_loads();
    let doc = next.editor.active().unwrap();
    assert!(doc.recovery_failed() && !doc.is_dirty());
    assert_eq!(doc.text_range(0, 11).unwrap(), "new content");
    next.run(Command::Insert("live".into()));
    next.backup_tick(Instant::now() + Duration::from_secs(2));
    next.collect_backups(true);
    next.request_quit();
    assert!(next.closing.prompt.is_some());
    next.answer_save_prompt(SaveChoice::Discard);
    next.prepare_exit();
    assert_eq!(std::fs::read(file).unwrap(), backup);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new content");
}

#[test]
fn incremental_recovery_supersedes_a_previous_load_without_overwriting_live_edits() {
    let (dir, mut app, backups) = backed_prefix();
    let root = dir.path().join("backups");
    let path = dir.path().join("opening.txt");
    app.poll_loads();
    app.run(Command::Insert("old".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    let file = backups.read_all().pop().unwrap().file;
    let backup = std::fs::read(&file).unwrap();
    drop(app);
    let mut next = blank_app(false);
    let index = next.editor.open_tab(&path);
    queue_read(&mut next, index);
    next.backup.root = Some(root.clone());
    let restored = crate::app::restore_at_launch(&mut next.editor, None, Some(&root));
    next.adopt_restored(restored);
    assert!(next.editor.active().unwrap().recovery_pending());
    next.poll_loads();
    let doc = next.editor.active().unwrap();
    assert!(doc.is_dirty());
    assert_eq!(doc.text_range(0, 4).unwrap(), "old甲");
    assert!(!doc.can_save_quietly());
    drop(next);

    let mut live = blank_app(false);
    live.backup.root = Some(root.clone());
    live.editor.open(&path);
    live.run(Command::Insert("live".into()));
    let restored = crate::app::restore_at_launch(&mut live.editor, None, Some(&root));
    live.adopt_restored(restored);
    assert_eq!(live.editor.documents.len(), 1);
    let doc = live.editor.active().unwrap();
    assert_eq!(doc.text_range(0, 5).unwrap(), "live甲");
    live.backup_tick(Instant::now());
    live.collect_backups(true);
    assert_eq!(backups.read_all().len(), 2);
    assert_eq!(std::fs::read(&file).unwrap(), backup);
    live.close_tab(live.editor.active.unwrap());
    live.answer_save_prompt(SaveChoice::Discard);
    live.backup_tick(Instant::now());
    live.collect_backups(true);
    assert_eq!(backups.read_all().len(), 1);
    assert_eq!(std::fs::read(file).unwrap(), backup);
}

#[test]
fn incremental_budget_preserves_the_last_good_backup_until_undo() {
    let (_dir, mut app, backups) = backed_prefix();
    app.poll_loads();
    app.run(Command::Insert("first".into()));
    let now = Instant::now();
    app.backup_tick(now);
    app.collect_backups(true);
    let file = backups.read_all().pop().unwrap().file;
    let checkpoint = std::fs::read(&file).unwrap();
    app.notices = Default::default();
    // 追加缓冲已有 5 字节，再追加 16 MiB 即超限。使用普通短行，排除超长行的影响。
    let addition = format!("{}\n", "x".repeat(127)).repeat(1 << 17);
    let doc = app.editor.active_mut().unwrap();
    assert!(doc.replace_text_range(0..0, addition, Selection::point(0)));
    assert!(doc.is_dirty() && !winc_editor::backup::Backups::wanted(doc));
    app.backup_tick(now + Duration::from_secs(2));
    assert!(app.notices.take_text().unwrap().contains("opening.txt"));
    app.backup_tick(now + Duration::from_secs(4));
    assert!(app.notices.take_text().is_none());
    app.request_quit();
    assert!(app.closing.prompt.is_some());
    app.answer_save_prompt(SaveChoice::Cancel);
    assert_eq!(std::fs::read(&file).unwrap(), checkpoint);
    app.run(Command::Undo);
    assert_eq!(
        app.editor.active().unwrap().text_range(0, 6).unwrap(),
        "first甲"
    );
    app.run(Command::Undo);
    assert!(!app.editor.active().unwrap().is_dirty());
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    assert!(backups.read_all().is_empty());
}

#[test]
fn incremental_backup_never_rebases_concurrent_edits_on_a_different_file_version() {
    let (dir, mut app, backups) = backed_prefix();
    app.poll_loads();
    app.run(Command::Insert("saved".into()));
    app.backup_tick(Instant::now());
    app.collect_backups(true);
    let file = backups.read_all().pop().unwrap().file;
    let checkpoint = std::fs::read(&file).unwrap();
    let job = app
        .editor
        .active_mut()
        .unwrap()
        .begin_save()
        .unwrap()
        .unwrap();
    app.run(Command::Insert("later".into()));
    app.editor
        .active_mut()
        .unwrap()
        .finish_save(job.run())
        .unwrap();
    app.notices = Default::default();
    app.backup_tick(Instant::now() + Duration::from_secs(2));
    app.collect_backups(true);
    assert!(app.notices.take_text().unwrap().contains("opening.txt"));
    assert_eq!(std::fs::read(&file).unwrap(), checkpoint);
    assert!(app.asks_before_quit());
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.text_range(0, 11).unwrap(), "savedlater甲");
    let path = dir.path().join("opening.txt");
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with("\u{feff}saved甲".as_bytes()));
    app.request_quit();
    assert!(app.closing.prompt.is_some());
    app.answer_save_prompt(SaveChoice::Discard);
    app.prepare_exit();
    assert!(backups.read_all().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}
