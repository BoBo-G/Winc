//! 真实大文件的快照和后台恢复。损坏及冲突分支使用小文件片段表。
use super::*;
use crate::{Command, LARGE_FILE, ReadProgress};
use winc_core::text::Lines;

const LINE: &str = "中🌳 abcdefghijklmnopqrstuvwxyz 0123456789 abcdefghijklmnopqrstuvwxyz\r\n";

fn small_source(dir: &Path) -> (PathBuf, Document, Backups) {
    let path = dir.join("shrunk.txt");
    fs::write(&path, LINE).unwrap();
    let mut doc = Document::open(crate::DocumentId(1), path.clone()).unwrap();
    doc.text = Content::Large(Box::new(
        crate::LargeText::open(fs::File::open(&path).unwrap()).unwrap(),
    ));
    (path, doc, Backups::new(&dir.join("backups"), None))
}

#[test]
fn restores_only_live_text_and_original_ranges_through_the_load_job() {
    let dir = scratch("delta-roundtrip");
    let path = dir.join("large.txt");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(b"\xef\xbb\xbf").unwrap();
    let block = LINE.repeat(4096);
    for _ in 0..=LARGE_FILE as usize / block.len() {
        file.write_all(block.as_bytes()).unwrap();
    }
    drop(file);
    let mut editor = Editor::default();
    editor.open(&path);
    let backups = Backups::new(&dir.join("backups"), None);
    let markdown = editor.detect_language(Path::new("notes.md"));
    editor.choose_active_language(markdown);
    let doc = &mut editor.documents[0];
    assert!(Backups::incremental(doc) && !Backups::wanted(doc));
    type_into(doc, 2, "discard-me");
    doc.selection = Selection::new(2, 12);
    doc.execute(Command::Insert("🌊\r\n".into()), 10, 4);
    let mid = doc.text().end_pos() / 2;
    doc.selection = Selection::new(mid, mid + 20);
    doc.execute(Command::Insert("换行\n第二行".into()), 10, 4);
    let end = doc.text().end_pos();
    type_into(doc, end, "尾");
    doc.selection = Selection::new(mid + 3, mid);
    doc.line_ending = LineEnding::Lf;
    assert!(doc.set_save_encoding(Encoding::Utf8));
    let selection = doc.selection;
    let end = doc.text().end_pos();
    let lines = doc.text().line_count();
    let excerpts = [0, mid - 20, end - 50].map(|pos| doc.text().substring(pos, pos + 50));
    let mut snapshot = backups.snapshot(doc, "", 2).unwrap();
    snapshot.file = backups.dir().join(untitled_name());
    // 快照保留早先的编辑，后续键入和已删除的输入均不应出现在备份中。
    type_into(doc, 0, "newer");
    snapshot.write().unwrap();
    let bytes = fs::read(&snapshot.file).unwrap();
    assert!(bytes.len() < 1024, "{}", bytes.len());
    assert!(!bytes.windows(10).any(|chunk| chunk == b"discard-me"));
    let backup = backups.read_all().pop().unwrap();
    assert!(backup.is_incremental() && backup.text().is_err() && backup.read().is_err());
    assert_eq!(backup.tab, 2);

    let mut next = Editor::default();
    next.preview_defaults[crate::PreviewKind::Markdown as usize] = crate::PreviewMode::Preview;
    let index = next.open_pending(&path);
    let stale = next.begin_load(index).unwrap();
    assert_eq!(Some(index), next.restore_pending_backup(&backup));
    assert_eq!(None, next.restore_pending_backup(&backup));
    assert!(next.documents[index].recovery_pending());
    assert_eq!(next.finish_load(stale.run()), None);
    let job = next.begin_load(index).unwrap();
    assert_eq!(next.finish_load(job.run()), Some(index));
    let doc = &mut next.documents[index];
    assert!(doc.is_dirty() && !doc.in_conflict() && !doc.recovery_failed());
    assert!(!doc.recovery_pending() && doc.is_large() && Backups::wanted(doc));
    assert_eq!(doc.chosen_language().unwrap().id, markdown.id);
    // 恢复手选语言不能绕开大文件的预览限制，原文必须可编辑。
    assert_eq!(doc.preview_mode(), crate::PreviewMode::Source);
    assert_eq!(doc.selection, selection);
    assert_eq!(doc.line_ending, LineEnding::Lf);
    assert_eq!(doc.encoding, Encoding::Utf8);
    assert_eq!(doc.text().end_pos(), end);
    assert_eq!(doc.text().line_count(), lines);
    assert_eq!(
        [0, mid - 20, end - 50].map(|pos| doc.text().substring(pos, pos + 50)),
        excerpts
    );
    let first = || {
        let mut head = [0; 3];
        fs::File::open(&path)
            .unwrap()
            .read_exact(&mut head)
            .unwrap();
        head
    };
    assert_eq!(first(), [0xef, 0xbb, 0xbf]);
    type_into(doc, 0, "next");
    doc.execute(Command::Undo, 10, 4);
    assert_eq!(doc.text().substring(0, 50), excerpts[0]);
    assert!(doc.is_dirty());
    doc.save().unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(first(), *"中".as_bytes());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn refuses_replaced_or_missing_sources_even_when_the_backup_is_valid() {
    let dir = scratch("delta-source-changed");
    let (old, mut source, backups) = small_source(&dir);
    type_into(&mut source, 0, "do not apply");
    // 文件树改名不改变底稿。保留未保存的修改，仍可创建有效快照。
    let mut editor = Editor::default();
    editor.documents.push(source);
    let renamed = crate::rename_at(&dir, &old, "renamed.txt").unwrap();
    editor.moved_to(&old, &renamed);
    let path = renamed.path;
    let doc = &mut editor.documents[0];
    assert!(doc.can_save_quietly());
    let snapshot = backups.snapshot(doc, "", 0).unwrap();
    snapshot.write().unwrap();
    let backup = backups.read_all().pop().unwrap();
    let saved = fs::read(&backup.file).unwrap();
    doc.begin_provisional();
    assert!(!Backups::wanted(doc));
    doc.end_provisional();
    assert!(Backups::wanted(doc));
    // 原路径被替换。即使复制的文件长度、mtime 和首尾内容都相同，也不能信任旧片段。
    let original = dir.join("old.txt");
    fs::rename(&path, &original).unwrap();
    fs::copy(&original, &path).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(fs::metadata(&original).unwrap().modified().unwrap())
        .unwrap();
    assert!(snapshot.write().is_err());
    let mut next = Editor::default();
    let index = next.restore_pending_backup(&backup).unwrap();
    assert!(next.load(index));
    let doc = &mut next.documents[index];
    assert!(doc.recovery_failed() && !doc.is_dirty());
    assert_eq!(doc.text().substring(0, 2), "中🌳");
    type_into(doc, 0, "later");
    assert!(!Backups::wanted(doc));
    assert!(!doc.can_save_quietly());
    doc.save().unwrap();
    assert!(!doc.recovery_failed() && doc.can_save_quietly());
    assert_eq!(fs::read(&backup.file).unwrap(), saved);
    fs::remove_file(&path).unwrap();
    let mut missing = Editor::default();
    let index = missing.restore_pending_backup(&backup).unwrap();
    assert!(missing.load(index));
    assert!(missing.documents[index].recovery_failed());
    assert!(!path.exists());
    assert_eq!(fs::read(&backup.file).unwrap(), saved);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejects_invalid_incremental_records_before_publishing_any_piece() {
    let dir = scratch("delta-invalid");
    let (path, mut source, backups) = small_source(&dir);
    let doc = &mut source;
    type_into(doc, 0, "x");
    let snapshot = backups.snapshot(doc, "", 0).unwrap();
    snapshot.write().unwrap();
    let backup = backups.read_all().pop().unwrap();
    let original = fs::read(&backup.file).unwrap();
    let mut opened = Document::read_any(&path);
    let rejected = |opened: &mut Opened| {
        assert!(!opened.recover_incremental(&backup, &path, &ReadProgress::default()));
    };
    // 截断、尾部越界以及校验值不符。
    let mut corrupted = original.clone();
    corrupted.pop();
    fs::write(&backup.file, &corrupted).unwrap();
    rejected(&mut opened);
    corrupted = original.clone();
    corrupted[backup.body as usize + 32] ^= 1;
    fs::write(&backup.file, &corrupted).unwrap();
    rejected(&mut opened);
    fs::File::create(&backup.file)
        .unwrap()
        .set_len(backup.body + MAX_BODY as u64 + 1)
        .unwrap();
    rejected(&mut opened);

    // 即使校验值正确也必须验证表的语义：超出预算、溢出、交叠、无效 UTF-8 和多余记录。
    for (words, tail) in [
        (vec![u64::MAX], &[][..]),
        (vec![1, u64::MAX, 2], &[]),
        (vec![1, 1 << 40, 1], &[]),
        (vec![2, 2, 5, 1, 2], &[]),
        (vec![1, 1, 0], &[0xff]),
        (vec![1, 6, 0], b"short"),
        (vec![1, 0, 0], &[]),
        (vec![0], b"extra"),
    ] {
        let mut bytes = original[..backup.body as usize + 8].to_vec();
        for n in words {
            bytes.extend(n.to_le_bytes());
        }
        bytes.extend(tail);
        let hash = winc_core::hash::fnv(bytes.iter().copied());
        bytes.extend(hash.to_le_bytes());
        fs::write(&backup.file, bytes).unwrap();
        rejected(&mut opened);
    }
    let clean = Document::from_opened(crate::DocumentId(80), path.clone(), opened);
    assert_eq!(clean.text().substring(0, 2), "中🌳");
    assert!(!clean.is_dirty() && !clean.recovery_failed());
    fs::remove_dir_all(dir).unwrap();
}
