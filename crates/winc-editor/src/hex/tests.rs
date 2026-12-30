//! 十六进制视图的测试：跨块读取、文件变化后重新打开、选区与复制的写法。

use super::*;
use crate::test_util::scratch;

#[test]
fn bytes_are_read_across_blocks_and_files_reload() {
    let dir = scratch("hex-read");
    let path = dir.join("data.bin");
    let data: Vec<u8> = (0..BLOCK * 2 + 10).map(|i| (i % 251) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let mut view = HexView::open(&path);
    assert_eq!(view.size(), data.len() as u64);
    assert_eq!(view.rows(), data.len().div_ceil(ROW as usize));
    let from = BLOCK - 3;
    assert_eq!(view.bytes(from, 8), data[from as usize..from as usize + 8]);
    // 读到文件末尾为止。
    let tail = data.len() as u64 - 4;
    assert_eq!(view.bytes(tail, 100), data[tail as usize..]);
    assert!(view.bytes(data.len() as u64, 4).is_empty());

    view.move_to(tail + 2, false);
    std::fs::write(&path, b"MZ\x90\x00").unwrap();
    let metadata = winc_backend::fs::metadata(&path).unwrap();
    assert!(view.outdated(&metadata));
    view.refresh(&metadata);
    assert_eq!((view.size(), view.rows()), (4, 1));
    assert_eq!(view.bytes(0, 16), b"MZ\x90\x00");
    assert_eq!(view.selection(), 3..4);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 超过文本上限的远端文件仍能只读查看首尾。每个新块只往返一次，回到缓存块不发请求。
/// 同大小、同修改时间的文件替换也不能拼到旧块上。失败后只重试十六进制，不重新加载文本。
#[cfg(unix)]
#[test]
fn remote_hex_replacement_stops_reads_until_retry() {
    use std::os::unix::ffi::OsStrExt;
    use std::time::Duration;

    let dir = scratch("hex-replaced");
    let path = dir.join("data.bin");
    let next = dir.join("next");
    let len = BLOCK as usize + 4;
    std::fs::write(&path, vec![1; len]).unwrap();
    std::fs::write(&next, vec![2; len]).unwrap();
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::File::open(&next)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let target = crate::test_util::loopback("hex-replaced");
    let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
    let mut editor = crate::Editor::default();
    let index = editor.open_pending(&far);
    assert!(editor.show_hex(index) && editor.load(index));
    assert!(!editor.show_hex(index));
    let view = editor.documents[index].hex.as_deref().unwrap();
    let (sent, wakes) = std::sync::mpsc::channel();
    view.set_wake(move || sent.send(()).unwrap());
    assert!(view.bytes(0, 4).is_empty());
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(view.bytes(0, 4), [1; 4]);
    let copy = view.fetch_bytes(BLOCK - 4..BLOCK + 4).unwrap();
    let version = view.copy_version().unwrap();
    let completed = view.fetch_bytes(0..4).unwrap()();
    assert!(completed.is_ok() && version.accepts(&completed));
    std::fs::rename(next, &path).unwrap();
    let metadata = winc_backend::fs::metadata(&far).unwrap();
    assert_eq!(view.mtime, metadata.modified);
    assert!(view.outdated(&metadata));
    assert!(view.bytes(BLOCK, 4).is_empty());
    wakes.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(view.failure().is_some());
    let requests = winc_backend::remote::requests(&target);
    assert!(view.bytes(0, 4).is_empty());
    assert!(view.bytes(BLOCK, 4).is_empty());
    assert!(!version.accepts(&completed));
    assert!(copy().is_err());
    assert_eq!(winc_backend::remote::requests(&target), requests);

    assert!(editor.show_hex(index) && editor.load(index));
    let view = editor.documents[index].hex.as_deref().unwrap();
    assert!(view.failure().is_none());
    let copy = view.fetch_bytes(BLOCK - 4..BLOCK + 4).unwrap();
    assert_eq!(copy().unwrap(), [2; 8]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// 逐页拼回含跨页 UTF-8 和 CRLF 的原文，核对跨块跳转、未缓存的远端尾页和无效编码。
#[cfg(unix)]
#[test]
fn remote_hex_text_pages_keep_boundaries_and_fetch_only_missing_blocks() {
    use std::os::unix::{ffi::OsStrExt, fs::FileExt};
    use std::time::Duration;
    use winc_backend::remote;

    let dir = scratch("text-pages");
    let path = dir.join("data.log");
    let mut bytes = vec![b'a'; BLOCK as usize * 2];
    let n = page::PAGE as usize;
    bytes[n - 1..n + 3].copy_from_slice("🌊".as_bytes());
    bytes[2 * n - 1..2 * n + 1].copy_from_slice(b"\r\n");
    bytes[3 * n + 1] = 0xff;
    bytes[BLOCK as usize - 2..BLOCK as usize + 1].copy_from_slice("文".as_bytes());
    let file = std::fs::File::create(&path).unwrap();
    file.write_all_at(&bytes, 0).unwrap();
    let tail = 1u64 << 32;
    file.write_all_at(b"tail", tail).unwrap();
    drop(file);
    let target = crate::test_util::loopback("text-pages");
    let far = winc_backend::virtual_path(&target, path.as_os_str().as_bytes());
    let mut view = HexView::open(&far);
    let (sent, wakes) = std::sync::mpsc::channel();
    view.set_wake(move || sent.send(()).unwrap());
    remote::forbid_blocking();
    let load = |view: &mut HexView, at, requests| {
        let before = remote::requests(&target);
        view.show_page(at);
        assert!(view.page().is_none());
        for _ in 0..requests {
            assert!(view.prepare_page(50).is_none());
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert!(view.prepare_page(50).is_some());
        assert_eq!(remote::requests(&target) - before, requests);
        view.select_all();
        view.selected_page_text().unwrap().to_owned()
    };
    let mut text = load(&mut view, 0, 1);
    assert_eq!(text.len(), n - 1);
    let middle = load(&mut view, n as u64, 0);
    assert!(middle.starts_with('🌊') && !middle.ends_with('\r'));
    text.push_str(&middle);
    let end = load(&mut view, 2 * n as u64, 0);
    assert!(end.starts_with("\r\n"));
    text.push_str(&end);
    assert_eq!(text.as_bytes(), &bytes[..3 * n]);
    assert_eq!(load(&mut view, (n - 1) as u64, 0), middle);
    assert!(load(&mut view, BLOCK, 1).starts_with('文'));
    assert_eq!(load(&mut view, tail + 1, 2), "tail");
    assert!(view.adjacent_page(true).is_none());
    // 旧的定位或选区端点不能被夹到当前页，导致误复制尾页内容。
    view.move_to(0, true);
    assert!(view.selection().is_empty());
    assert!(view.selected_page_text().is_none());
    view.show_page((3 * n) as u64);
    assert!(view.prepare_page(50).is_none());
    assert!(view.failure().is_some() && view.selected_page_text().is_none());
    view.show_bytes();
    assert!(view.failure().is_none());
    assert_eq!(view.bytes((3 * n + 1) as u64, 1), [0xff]);
    remote::disconnect(&target);
    std::fs::remove_dir_all(dir).unwrap();
}
