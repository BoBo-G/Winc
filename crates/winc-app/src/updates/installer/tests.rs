//! `installer` 的测试：区分安装版与便携版的标记，校验通过的安装包保留到退出时使用。

use ed25519_dalek::{Signer, SigningKey};

use super::super::tests::{file_url, has_curl};
use super::*;

/// 验证通过后安装包留在目录中，签名不对时删除整个目录。
///
/// 没有 `curl` 时（下载命令不可用）跳过这个测试。
#[test]
fn a_verified_installer_is_kept_for_exit() {
    if !has_curl() {
        return;
    }
    let root = std::env::temp_dir().join(format!("winc-installer-{}", std::process::id()));
    let dir = root.join("update");
    std::fs::create_dir_all(&root).unwrap();
    let served = root.join("served.exe");
    let bytes = b"new installer".to_vec();
    std::fs::write(&served, &bytes).unwrap();
    let key = SigningKey::from_bytes(&[7; 32]);
    let item = Item {
        version: "9.9.9".into(),
        url: file_url(&served),
        length: bytes.len() as u64,
        signature: key.sign(&bytes).to_bytes(),
    };

    let other = SigningKey::from_bytes(&[9; 32]).verifying_key();
    assert!(prepare_in(&dir, &item, &other, Kind::Nsis, &|_| {}).is_err());
    assert!(!dir.exists());

    let setup = prepare_in(&dir, &item, &key.verifying_key(), Kind::Nsis, &|_| {}).unwrap();
    assert_eq!(std::fs::read(&setup).unwrap(), bytes);
    assert_eq!(setup.extension().unwrap(), "exe");
    let setup = prepare_in(&dir, &item, &key.verifying_key(), Kind::Msi, &|_| {}).unwrap();
    assert_eq!(setup.extension().unwrap(), "msi");
    assert_eq!(std::fs::read(&setup).unwrap(), bytes);
    // 核对过的内容的摘要记了下来，安装前由更新进程再比对。
    let verified = VERIFIED.lock().unwrap().clone();
    let sha256 = "8c2c3f289557cbc430c7b0b40c01a0a0b535fa68c1abdff3cecf6d2d8eb5a7d2";
    assert_eq!(verified, Some((setup, sha256.to_owned())));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn last_install_error_is_read_once_and_cleared() {
    let dir = std::env::temp_dir().join(format!("winc-installer-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("install-error.log");
    std::fs::write(
        &log,
        "\u{feff}installer failed with 1603\r\nstack trace\r\n",
    )
    .unwrap();

    assert_eq!(
        take_last_error_in(&dir).as_deref(),
        Some("installer failed with 1603")
    );
    assert!(!log.exists());
    assert_eq!(take_last_error_in(&dir), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 第一次打开遇到独占句柄，第二次读取遇到字节范围锁。重试间隙改写安装包，验证
/// 失败的句柄已经释放，且最后必须拒绝内容不符的包。用重试回调释放锁，不依赖调度。
#[test]
fn retrying_package_locks_still_rejects_changed_contents() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let setup = dir.join("setup.exe");
    std::fs::write(&setup, b"verified").unwrap();
    let script = concat!(
        r#"
        $ErrorActionPreference = 'Stop'
        $script:retries = 0
        $script:blocker = [IO.File]::Open($env:WINC_UPDATE_SETUP, 'Open', 'Read', 'None')
        function Start-Sleep([int]$Milliseconds) {
            $script:blocker.Dispose()
            $script:retries++
            if ($script:retries -eq 1) {
                $script:blocker = [IO.File]::Open($Setup, 'Open', 'Read', 'Read')
                $script:blocker.Lock(0, 1)
            } elseif ($script:retries -eq 2) {
                [IO.File]::WriteAllText($Setup, 'changed')
            } else {
                throw 'unexpected retry after the locks were released'
            }
        }
        "#,
        include_str!("update.ps1")
    );
    let output = Command::new(system_powershell())
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env_remove("PSModulePath")
        .env("WINC_UPDATE_PARENT", i32::MAX.to_string())
        .env("WINC_UPDATE_EXE", dir.join("winc.exe"))
        .env("WINC_UPDATE_SETUP", &setup)
        .env("WINC_UPDATE_SHA256", digest(b"verified"))
        .env("WINC_UPDATE_KIND", "nsis")
        .env("WINC_UPDATE_RELAUNCH", "0")
        .output()
        .unwrap();
    let error = take_last_error_in(dir);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        error.as_deref(),
        Some("the update package changed after it was verified"),
        "{output:?}"
    );
}
