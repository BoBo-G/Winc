//! 文件操作：本机路径的结果与 `std::fs` 一致，虚拟路径被拒绝。

use super::*;
use crate::{Target, virtual_path};

#[test]
fn virtual_paths_need_a_connection_and_never_touch_the_local_file_system() {
    let file = virtual_path(&Target::new("unconnected-fs").unwrap(), b"/etc/hosts");
    let unconnected = |result: io::Result<()>| {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotConnected);
    };
    unconnected(metadata(&file).map(drop));
    unconnected(symlink_metadata(&file).map(drop));
    unconnected(read(&file).map(drop));
    unconnected(read_to_string(&file).map(drop));
    unconnected(read_link(&file).map(drop));
    // 取不到信息时各项判断为否：无法确定不等于存在。
    assert!(!exists(&file) && !is_file(&file) && !is_dir(&file) && !is_symlink(&file));
    for result in metadata_many(&[&file]) {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotConnected);
    }
}

/// 局部保存按原文件的范围读取，按目标的范围写入。文件已被改动或改动越界时不替换。
#[test]
fn patched_save_replaces_ranges_and_refuses_changed_files() {
    let base = std::env::temp_dir().join(format!("winc-patched-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let file = base.join("file");
    std::fs::write(&file, b"0123456789").unwrap();
    let access = FileAccess {
        root: Some(&base),
        limit: 64,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        session: None,
        cancelled: &|| false,
    };
    let patch = |offset, length, data: &[u8]| Patch {
        offset,
        length,
        data: data.to_vec(),
    };
    let (data, seen) = access.read_range(&file, 3, 4).unwrap();
    assert_eq!(data, b"3456");
    let source = (file.as_path(), seen, &access);
    let mut version = Some(seen);
    let save = |patches: &[Patch], version: &mut _| {
        access.patch_checked(&file, source, patches, version, &[])
    };
    assert!(save(&[patch(8, 3, b"x")], &mut version).is_err());
    let patches = [patch(0, 1, b"AB"), patch(4, 2, b""), patch(10, 0, b"Z")];
    let project = base.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let copy = project.join("copy");
    let destination = FileAccess {
        root: Some(&project),
        ..access
    };
    destination
        .patch_checked(&copy, source, &patches, &mut None, &[])
        .unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"AB1236789Z");
    assert_eq!(std::fs::read(&file).unwrap(), b"0123456789");
    save(&patches, &mut version).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"AB1236789Z");
    assert!(save(&patches, &mut version).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"AB1236789Z");
    // 没有需要复制的原文件片段，也不能跳过另存前的源版本核对。
    let stale = project.join("stale");
    let replace = [patch(0, seen.len, b"replacement")];
    let error = destination
        .patch_checked(&stale, source, &replace, &mut None, &[])
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(!stale.exists());
    std::fs::remove_dir_all(base).unwrap();
}
