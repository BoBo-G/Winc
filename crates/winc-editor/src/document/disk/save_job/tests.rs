//! 以小样本和真实协议回环覆盖大文件及远端保存时的版本冲突和并发编辑。

use super::*;
use crate::Command;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use winc_backend::remote;

fn open_large(path: &Path) -> Document {
    let mut doc = Document::open(DocumentId(1), path.to_path_buf()).unwrap();
    let opened = winc_backend::fs::open(path, 0).unwrap();
    let (text, _) = read_large(path, opened, None, false, None).unwrap();
    doc.text = Content::Large(Box::new(text));
    doc
}

/// 新文件没有旧版本可比对，重连后不能在同名主机上创建，也不能把旧回执认作新会话的保存。
#[cfg(unix)]
#[test]
fn a_queued_remote_save_cannot_cross_a_reconnect() {
    let name = "queued-remote-save";
    let dir = crate::test_util::scratch(name);
    let local = dir.join("new.txt");
    let target = crate::test_util::loopback(name);
    let mut doc = Document::empty(DocumentId(1));
    doc.set_path(winc_backend::virtual_path(
        &target,
        local.as_os_str().as_bytes(),
    ));
    doc.execute(Command::Insert("draft".into()), 10, 4);
    let queued = doc.begin_save().unwrap().unwrap();
    let destination = doc.path.clone().unwrap();
    let copy = doc.copy_job(destination.clone()).unwrap();
    let session = Session::for_path(&destination).unwrap();
    let mut assigned = Document::from_text(DocumentId(2), "input");
    assigned.assign_path(destination.clone(), None, Default::default());
    crate::test_util::loopback(name);
    let before = remote::requests(&target);
    assert!(copy().is_err());
    assert!(session.create_empty_file(&destination).is_err());
    let deferred = assigned.begin_save_in(Some(session)).unwrap().unwrap();
    assert!(assigned.finish_save(deferred.run()).is_err());
    assert!(assigned.is_dirty() && !assigned.can_save_quietly());
    let failed = queued.run();
    assert!(failed.needs_verification());
    assert!(doc.finish_save(failed).is_err());
    assert_eq!(remote::requests(&target), before);
    assert!(doc.is_dirty() && !local.exists());
    assert!(!doc.can_save_quietly() && doc.begin_save().is_err());

    doc.keep_mine();
    let saved = doc.begin_save().unwrap().unwrap().run();
    assert_eq!(std::fs::read_to_string(&local).unwrap(), "draft");
    crate::test_util::loopback(name);
    assert!(saved.needs_verification());
    assert!(doc.finish_save(saved).is_err());
    assert!(doc.is_dirty() && doc.in_conflict());
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn remote_mirror_refresh_preserves_concurrent_edits_and_undo() {
    let dir = crate::test_util::scratch("remote-confirmed");
    let target = crate::test_util::loopback("remote-confirmed");
    let local = dir.join("notes.txt");
    let path = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    std::fs::write(&local, "\u{feff}old").unwrap();
    let mut doc = open_large(&path);
    doc.execute(Command::Insert("saved ".into()), 10, 4);
    let result = doc.begin_save().unwrap().unwrap().run();
    doc.execute(Command::Insert("later ".into()), 10, 4);
    doc.finish_save(result).unwrap();
    assert_eq!(
        std::fs::read_to_string(&local).unwrap(),
        "\u{feff}saved old"
    );
    assert!(doc.is_dirty() && !doc.in_conflict());
    assert_eq!(doc.text_range(0, 100).unwrap(), "saved later old");
    doc.execute(Command::Undo, 10, 4);
    assert!(!doc.is_dirty());
    assert_eq!(doc.text_range(0, 100).unwrap(), "saved old");
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_large_auto_save_cannot_replace_another_file_or_recreate_a_deleted_one() {
    let dir = crate::test_util::scratch("local-queued-save");
    let path = dir.join("notes.txt");
    std::fs::write(&path, "old").unwrap();
    let mut doc = open_large(&path);
    doc.execute(Command::Insert("saved ".into()), 10, 4);
    let mut job = doc.begin_save().unwrap().unwrap();
    job.keep_deleted();
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::rename(&path, dir.join("previous")).unwrap();
    std::fs::write(&path, "new").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert!(doc.finish_save(job.run()).is_err());
    assert!(doc.in_conflict() && doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");

    // 确认前又被替换。同步保存同样只能认可上次冲突时见过的文件。
    std::fs::rename(&path, dir.join("second")).unwrap();
    std::fs::write(&path, "two").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    doc.keep_mine();
    assert!(doc.save().is_err());
    assert!(doc.in_conflict() && doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");

    doc.keep_mine();
    let mut job = doc.begin_save().unwrap().unwrap();
    job.keep_deleted();
    doc.finish_save(job.run()).unwrap();
    assert!(!doc.is_dirty() && doc.can_save_quietly());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "saved old");

    doc.execute(Command::Insert("again ".into()), 10, 4);
    let mut job = doc.begin_save().unwrap().unwrap();
    job.keep_deleted();
    std::fs::remove_file(&path).unwrap();
    assert!(doc.finish_save(job.run()).is_err());
    assert!(doc.deleted_on_disk() && doc.is_dirty());
    assert!(!path.exists());

    let manual = doc.begin_save().unwrap().unwrap();
    doc.finish_save(manual.run()).unwrap();
    assert!(!doc.is_dirty() && doc.can_save_quietly());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "saved again old");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_large_save_rechecks_the_target_before_publishing() {
    let dir = crate::test_util::scratch("local-replaced-during-save");
    let path = dir.join("notes.txt");
    for exists in [false, true] {
        if exists {
            std::fs::write(&path, "old").unwrap();
        }
        let result = write_atomic(&path, false, false, |out| {
            out.write_all(b"editor")?;
            let other = dir.join("replacement");
            std::fs::write(&other, "external")?;
            std::fs::rename(other, &path)
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            t!("editor-original-changed")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "external");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn remote_keep_mine_only_accepts_the_reported_file_version() {
    let dir = crate::test_util::scratch("remote-keep-mine");
    let target = crate::test_util::loopback("remote-keep-mine");
    let local = dir.join("notes.txt");
    let path = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    for large in [false, true] {
        std::fs::write(&local, "old").unwrap();
        let mut doc = if large {
            open_large(&path)
        } else {
            Document::open(DocumentId(1), path.clone()).unwrap()
        };
        doc.execute(Command::Insert("saved ".into()), 10, 4);
        let stamp = std::fs::metadata(&local).unwrap().modified().unwrap();
        let replace = |value: &str| {
            let other = dir.join(value);
            std::fs::write(&other, value).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&other)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
            std::fs::rename(other, &local).unwrap();
        };
        let job = doc.begin_save().unwrap().unwrap();
        replace("one");
        assert!(doc.finish_save(job.run()).is_err());
        assert!(doc.in_conflict() && doc.is_dirty());
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "one");
        assert!(doc.begin_save().is_err());

        // 用户看到的冲突是 one。选择保留修改之前，文件又被换成了 two。
        replace("two");
        let before = remote::requests(&target);
        doc.keep_mine();
        assert_eq!(remote::requests(&target), before);
        assert!(doc.save().is_err());
        assert!(doc.in_conflict() && doc.is_dirty());
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "two");

        doc.keep_mine();
        doc.save().unwrap();
        assert!(!doc.in_conflict() && !doc.is_dirty());
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "saved old");
    }
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_rotated_remote_log_with_unchanged_head_and_tail_requires_full_reload() {
    let dir = crate::test_util::scratch("remote-rotated");
    let target = crate::test_util::loopback("remote-rotated");
    let local = dir.join("events.log");
    let path = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    let mut data = "a\n".repeat(1 << 20).into_bytes();
    std::fs::write(&local, &data).unwrap();
    let mut doc = Document::open(DocumentId(1), path).unwrap();
    std::fs::rename(&local, dir.join("old")).unwrap();
    data[1 << 20] = b'z';
    data.extend_from_slice(b"tail\n");
    std::fs::write(&local, &data).unwrap();
    assert_eq!(doc.sync_with_disk().unwrap(), DiskChange::Reloaded);
    assert_eq!(doc.text_range(1 << 20, (1 << 20) + 1).unwrap(), "z");
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}
