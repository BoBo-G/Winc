//! 序列解析辅助函数的测试：base64 解码、`file://` 地址取路径、256 色表的颜色值。

use super::*;

#[test]
fn malformed_or_unsigned_open_requests_are_ignored() {
    let mut terminal = crate::Terminal::new(80, 24, 0);
    let send = |terminal: &mut crate::Terminal, request: &str| {
        terminal.feed(format!("\x1b]777;winc-open;{request}\x07").as_bytes());
        assert!(terminal.take_events().is_empty(), "{request}");
    };
    send(&mut terminal, "nonce=secret;file;0;0;/a.rs");
    terminal.set_nonce(String::new());
    send(&mut terminal, "nonce=;file;0;0;/a.rs");
    terminal.set_nonce("secret".into());
    for request in [
        "nonce=wrong;file;0;0;/a.rs",
        "file;0;0;/a.rs",
        "nonce=secret;file;0;0;/a.rs;extra",
        "nonce=secret;other;0;0;/a.rs",
        "nonce=secret;file;0;0;a.rs",
        "nonce=secret;file;0;0;",
        "nonce=secret;file;0;0;/a%00.rs",
        "nonce=secret;file;0;0;/a%0A.rs",
        "nonce=secret;file;0;0;/a%7F.rs",
        "nonce=secret;file;0;0;/a%C2%85.rs",
        "nonce=secret;file;0;0;/a/%2e%2e/b.rs",
        "nonce=secret;dir;1;0;/src",
        "nonce=secret;dir;0;1;/src",
        "nonce=secret;file;0;1;/a.rs",
        "nonce=secret;file;+1;0;/a.rs",
        "nonce=secret;file;18446744073709551616;0;/a.rs",
        "nonce=wrong;stdin;0;0;/tmp/winc.aB09xz67Yt/stdin",
        "nonce=secret;stdin;0;0;/tmp/%2E%2e/winc.aB09xz67Yt/stdin",
        "nonce=secret;stdin;0;0;/tmp/%2G/winc.aB09xz67Yt/stdin",
        "nonce=secret;stdin;0;0;/tmp/winc.aB09xz67Yt/other",
        "nonce=secret;stdin;1;0;/tmp/winc.aB09xz67Yt/stdin",
    ] {
        send(&mut terminal, request);
    }
    send(
        &mut terminal,
        &format!("nonce=secret;file;0;0;/{}", "x".repeat(MAX_OPEN)),
    );
}

#[test]
fn remote_open_url_validates_browser_nonce_and_scheme() {
    let mut terminal = crate::Terminal::new(80, 24, 0);
    let send = |terminal: &mut crate::Terminal, request: &str| {
        terminal.feed(format!("\x1b]777;winc-open-url;{request}\x07").as_bytes());
        terminal.take_events()
    };
    terminal.set_nonce("main-secret".into());
    // 未设置 browser_nonce 或使用主 nonce 时拒绝。
    assert!(send(&mut terminal, "nonce=main-secret;http://localhost:5000").is_empty());
    terminal.set_browser_nonce(String::new());
    assert!(send(&mut terminal, "nonce=;http://localhost:5000").is_empty());
    terminal.set_browser_nonce("browser-secret".into());

    for bad in [
        "nonce=main-secret;http://localhost:5000",
        "nonce=wrong;http://localhost:5000",
        "http://localhost:5000",
        "nonce=browser-secret;http://localhost:5000;extra",
        "nonce=browser-secret;file:///etc/passwd",
        "nonce=browser-secret;javascript:alert(1)",
        "nonce=browser-secret;http://localhost:5000/%0A",
        "nonce=browser-secret;http://localhost:5000/a%20b",
        "nonce=browser-secret;http://localhost:5000/%22",
        "nonce=browser-secret;http://",
        &format!("nonce=browser-secret;http://localhost/{}", "a".repeat(2048)),
    ] {
        assert!(send(&mut terminal, bad).is_empty(), "{bad}");
    }

    assert_eq!(
        send(
            &mut terminal,
            "nonce=browser-secret;https://example.com/a%2520b%3Bc=1?x=1%26y=2"
        ),
        [Event::OpenUrl(
            "https://example.com/a%20b;c=1?x=1&y=2".into()
        )]
    );
}

#[test]
fn remote_edit_validates_nonce_and_wait_fifo_path() {
    let mut terminal = crate::Terminal::new(80, 24, 0);
    let send = |terminal: &mut crate::Terminal, request: &str| {
        terminal.feed(format!("\x1b]777;winc-edit;{request}\x07").as_bytes());
        terminal.take_events()
    };
    terminal.set_nonce("main-secret".into());
    terminal.set_browser_nonce("browser-secret".into());
    terminal.set_editor_nonce("editor-secret".into());

    let fifo = "%2Ftmp%2Fwinc.aB09xz67Yt%2Fwait";
    // 禁止使用 browser_nonce 或非 wait FIFO 路径。
    for bad in [
        format!("nonce=browser-secret;{fifo};0:0:%2Ftmp%2Fa.txt"),
        format!("nonce=wrong;{fifo};0:0:%2Ftmp%2Fa.txt"),
        "nonce=editor-secret;%2Ftmp%2Fwinc.aB09xz67Yt%2Fstdin;0:0:%2Ftmp%2Fa.txt".to_owned(),
        format!("nonce=editor-secret;{fifo};0:2:%2Ftmp%2Fa.txt"),
        format!("nonce=editor-secret;{fifo};0:0:relative.txt"),
    ] {
        assert!(send(&mut terminal, &bad).is_empty(), "{bad}");
    }

    let ok_editor = send(
        &mut terminal,
        &format!("nonce=editor-secret;{fifo};12:4:%2Frepo%2Fmain.rs,0:0:%2Frepo%2FCOMMIT_EDITMSG"),
    );
    assert_eq!(
        ok_editor,
        [Event::OpenWait {
            fifo: b"/tmp/winc.aB09xz67Yt/wait".to_vec(),
            files: vec![
                (b"/repo/main.rs".to_vec(), 12, 4),
                (b"/repo/COMMIT_EDITMSG".to_vec(), 0, 0),
            ],
        }]
    );
    // `winc --wait` 在未启用 gitEditor 时退回主随机数。
    let ok_main = send(
        &mut terminal,
        &format!("nonce=main-secret;{fifo};0:0:%2Frepo%2Fnote.txt"),
    );
    assert_eq!(
        ok_main,
        [Event::OpenWait {
            fifo: b"/tmp/winc.aB09xz67Yt/wait".to_vec(),
            files: vec![(b"/repo/note.txt".to_vec(), 0, 0)],
        }]
    );
}
