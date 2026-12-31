//! 连接的登记与取用、界面线程的限制，以及 `ssh` 命令的组成。

use super::*;

#[test]
fn the_ssh_command_passes_the_program_as_one_quoted_word() {
    let target = Target::new("alice@devbox").unwrap();
    let command = ssh_command(
        &target,
        "/home/alice/.winc-server/it's here/winc-server",
        Ssh::default(),
    );
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(command.get_program(), "ssh");
    assert_eq!(
        args,
        [
            "-T",
            "-o",
            "RemoteCommand=none",
            "alice@devbox",
            "--",
            r"'/home/alice/.winc-server/it'\''s here/winc-server'",
        ]
    );
    // 端口由 `-p` 给出，主机参数中不含端口。
    let with_port = Target::new("alice@devbox:22022").unwrap();
    let command = ssh_command(&with_port, "server", Ssh::default());
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(args[3..], ["-p", "22022", "alice@devbox", "--", "'server'"]);
    // IPv6 地址作为主机参数时不带方括号。
    let ipv6 = Target::new("root@[2001:db8::1]:22022").unwrap();
    let command = ssh_command(&ipv6, "server", Ssh::default());
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(
        args[3..],
        ["-p", "22022", "root@2001:db8::1", "--", "'server'"]
    );
    // 不向用户提问的选项写在主机之前：主机之后的参数属于远端的命令。
    let options = Ssh {
        batch: true,
        keep_alive: true,
        connect_timeout: true,
        share: false,
    };
    let command = ssh_command(&target, "server", options);
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(
        args,
        [
            "-T",
            "-o",
            "RemoteCommand=none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=60",
            "-o",
            "ConnectTimeout=15",
            "alice@devbox",
            "--",
            "'server'"
        ]
    );
}

fn connected_session(name: &str) -> (Target, Session) {
    let target = Target::new(name).unwrap();
    let (requests, output) = io::pipe().unwrap();
    let (input, replies) = io::pipe().unwrap();
    thread::spawn(move || {
        let _ = serve(requests, replies);
    });
    register(target.clone(), Connection::over(input, output).unwrap());
    let session = Session::capture(&target).unwrap();
    (target, session)
}

/// 到达服务端时已经过期的写入不能覆盖文件，后续有效写入仍可使用同一连接。
#[cfg(unix)]
#[test]
fn expired_file_frame_cannot_replace_the_target() {
    use std::os::unix::ffi::OsStrExt;
    let (target, session) = connected_session("file-deadline");
    let connection = connection(&target).unwrap();
    let dir = std::env::temp_dir();
    let (path, file) = crate::local::create_temporary(&dir, "deadline", false).unwrap();
    drop(file);
    let native = path.as_os_str().as_bytes();
    let clock = connection.request(kind::CLOCK, &[]).unwrap();
    let payload = Writer::default()
        .bytes(native)
        .bytes(&[])
        .u64(64)
        .flag(true)
        .bytes(b"expired")
        .u64(u64::from_le_bytes(clock.try_into().unwrap()))
        .finish();
    assert!(connection.request(kind::FILE_UNTIL, &payload).is_err());
    assert!(std::fs::read(&path).unwrap().is_empty());
    let access = crate::fs::FileAccess {
        session: Some(&session),
        deadline: Instant::now() + Duration::from_secs(5),
        root: None,
        limit: 64,
        cancelled: &|| false,
    };
    access
        .transfer(&crate::virtual_path(&target, native), Some(b"current"))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"current");
    disconnect(&target);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_unix_name_stays_in_the_destination_folder_on_a_windows_host() {
    let target = Target::new("windows-copy").unwrap();
    let (input, _writer) = io::pipe().unwrap();
    let mut connection = Connection::attach(input, io::sink(), None);
    connection.host = Host::Windows(Shell::Cmd);
    register(target.clone(), connection);
    let from = crate::virtual_path(&Target::new("source").unwrap(), br"/src/..\notes.txt");
    let dir = crate::virtual_path(&target, b"/C:/project");
    let name = crate::carry_name(from.file_name().unwrap(), &from, &dir);
    let dest = crate::locate(&dir.join(name)).unwrap();
    disconnect(&target);
    assert_eq!(dest.path, b"/C:/project/..%5Cnotes.txt");
}

#[test]
fn remote_save_preserves_a_write_during_upload() {
    let (target, _session) = connected_session("save-during-upload");
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "upload", false).unwrap();
    drop(file);
    let remote = crate::virtual_path(&target, &crate::host_path::wire(&path));
    for version in [Some(crate::fs::metadata(&remote).unwrap()), None] {
        let options = crate::fs::SaveOptions {
            in_memory: true,
            expected: Some(&version),
            ..Default::default()
        };
        let result = crate::fs::save(&remote, &options, |out| {
            out.write_all(b"mine")?;
            out.flush()?;
            std::fs::write(&path, b"external edit")
        });
        assert!(
            matches!(result, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
        std::fs::remove_file(&path).unwrap();
    }
    disconnect(&target);
}

/// 原地改写后恢复 mtime，只有状态时间不同。旧页、普通保存、受限写回都必须拒绝这一版。
#[cfg(unix)]
#[test]
fn changed_stamp_protects_remote_pages_and_writes() {
    let (target, session) = connected_session("replaced-in-place");
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "same-stamp", false).unwrap();
    drop(file);
    std::fs::write(&path, b"theirs").unwrap();
    let remote = crate::virtual_path(&target, &crate::host_path::wire(&path));
    let mut stale = crate::fs::open(&remote, 0).unwrap().metadata;
    // 只改期望版本，避免依赖测试盘的 ctime 精度和调度时机。
    stale.changed.as_mut().unwrap().secs -= 1;
    let mut page = [0; 6];
    let conflict = io::ErrorKind::AlreadyExists;
    assert_eq!(
        session
            .read_exact_at_checked(&remote, 0, &mut page, &stale)
            .unwrap_err()
            .kind(),
        conflict
    );
    assert_eq!(page, [0; 6]);

    let mut expected = Some(stale);
    let options = crate::fs::SaveOptions {
        expected: Some(&expected),
        ..Default::default()
    };
    assert!(
        matches!(crate::fs::save(&remote, &options, |out| out.write_all(b"ours")),
        Err(SaveError::Io(e)) if e.kind() == conflict)
    );
    let access = crate::fs::FileAccess {
        session: Some(&session),
        deadline: Instant::now() + Duration::from_secs(5),
        root: None,
        limit: 64,
        cancelled: &|| false,
    };
    assert_eq!(
        access
            .transfer_checked(&remote, Some(b"ours"), &mut expected)
            .unwrap_err()
            .kind(),
        conflict
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
    disconnect(&target);
    std::fs::remove_file(path).unwrap();
}

/// 分段保存不能发布缺失的内容，也不能覆盖受保护或已被替换的文件。
#[cfg(unix)]
#[test]
fn checked_upload_preserves_the_destination_on_failure() {
    use std::io::Read;
    let (target, session) = connected_session("checked-upload");
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "upload", false).unwrap();
    drop(file);
    std::fs::write(&path, b"original").unwrap();
    let remote = crate::virtual_path(&target, path.as_os_str().as_encoded_bytes());
    let access = crate::fs::FileAccess {
        session: Some(&session),
        deadline: Instant::now() + Duration::from_secs(5),
        root: None,
        limit: UPLOAD_CHUNK + 1,
        cancelled: &|| false,
    };
    let mut version = None;
    access
        .read_into_checked(&remote, &mut io::sink(), &mut version)
        .unwrap();
    let save = |source: &mut dyn io::Read, len, protected: &[std::path::PathBuf]| {
        let mut expected = version;
        access
            .write_from_checked(&remote, source, len, &mut expected, protected)
            .unwrap_err()
            .kind()
    };
    assert_eq!(
        save(
            &mut io::repeat(1).take(UPLOAD_CHUNK as u64),
            UPLOAD_CHUNK + 1,
            &[]
        ),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        save(&mut &b"x"[..], 1, std::slice::from_ref(&remote)),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    std::fs::write(&path, b"changed").unwrap();
    assert_eq!(save(&mut &b"x"[..], 1, &[]), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"changed");
    disconnect(&target);
    std::fs::remove_file(path).unwrap();
}

/// 写入端被占用时仍按时返回，更换连接后旧会话不能再发起请求。
#[test]
fn queued_requests_expire_and_cannot_cross_a_reconnect() {
    let (target, session) = connected_session("limited-session");
    let connection = connection(&target).unwrap();
    connection.link.set_stalled(true);
    assert!(Session::capture(&target).is_none());
    connection.link.set_stalled(false);
    // 标准错误持续到达时，在处理下一帧前检查取消。
    let (send, receive) = mpsc::channel();
    let (token, _) = connection.link.reserve().unwrap();
    let mut stream = Running::new(
        Arc::clone(&connection),
        token,
        receive,
        &Exec::default(),
        None,
    );
    for stream in [kind::STDERR, kind::STDOUT] {
        let payload = Writer::default().u8(stream).bytes(b"x").finish();
        send.send(Frame {
            kind: kind::CHUNK,
            id: token,
            payload,
        })
        .unwrap();
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancelled);
    stream.forward_stderr(move |_| signal.store(true, Ordering::Relaxed));
    let error = stream
        .read_cancellable(&mut [0], &|| cancelled.load(Ordering::Relaxed))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    drop(stream);
    let held = connection.link.output.lock().unwrap();
    let id = connection.link.waiting.lock().unwrap().next;
    let dir = crate::virtual_path(&target, b"/");
    let deadline = Instant::now() + Duration::from_millis(50);
    let error = session
        .spawn(&dir, Exec::new("unused"), deadline, &|| false)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(
        !connection
            .link
            .waiting
            .lock()
            .unwrap()
            .replies
            .contains_key(&id)
    );
    drop(held);
    let (_, replacement) = connected_session("limited-session");
    assert!(!session.current());
    assert!(replacement.current());
    assert!(
        session
            .spawn_at_root(Exec::new("unused"), &|| false)
            .is_err()
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    assert!(
        session
            .spawn(&dir, Exec::new("unused"), deadline, &|| false)
            .is_err()
    );
    disconnect(&target);
}

/// 读取配置的命令有时限：没有结束的进程被结束，按读不到处理。
#[cfg(unix)]
#[test]
fn a_command_that_outlives_its_limit_is_stopped() {
    let sh = |script: &str| {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]).stdin(Stdio::null());
        command
    };
    let limit = Duration::from_secs(5);
    assert_eq!(output_within(&mut sh("echo hi"), limit).unwrap(), b"hi\n");
    assert_eq!(output_within(&mut sh("echo hi; exit 3"), limit), None);
    let started = Instant::now();
    let brief = Duration::from_millis(100);
    assert_eq!(output_within(&mut sh("exec sleep 30"), brief), None);
    assert!(started.elapsed() < limit);
}

/// `ssh` 使用登录 shell 环境中与本进程不同的 `SSH_AUTH_SOCK`，相同或没有时沿用本进程的。
#[test]
fn ssh_uses_the_agent_socket_of_the_login_shell() {
    let target = Target::new("alice@devbox").unwrap();
    let socket = |target: &Target| {
        let command = ssh_command(target, "server", Ssh::default());
        (command.get_envs())
            .find(|(name, _)| *name == "SSH_AUTH_SOCK")
            .and_then(|(_, value)| value.map(OsString::from))
    };
    assert_eq!(socket(&target), None);

    let agent = OsString::from("/tmp/winc-test-agent.sock");
    set_agent_socket(Some(agent.clone()));
    assert_eq!(socket(&target), Some(agent));

    if let Some(own) = std::env::var_os("SSH_AUTH_SOCK") {
        set_agent_socket(Some(own));
        assert_eq!(socket(&target), None);
    }
    set_agent_socket(None);
    assert_eq!(socket(&target), None);
}

#[cfg(unix)]
#[test]
fn command_exit_drains_a_descendant_pipe_without_changing_the_exit_code() {
    use std::io::Read;

    let (target, session) = connected_session("exit-with-open-pipe");
    let dir = crate::virtual_path(&target, b"/");
    let exec = Exec::new("/bin/sh")
        .arg("-c")
        .arg("/bin/sleep 3 & printf 'fixture\\n'; exit 7");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut running = session.spawn(&dir, exec, deadline, &|| false).unwrap();
    let mut bytes = Vec::new();
    let delivered = running.read_to_end(&mut bytes);
    let code = running.code();
    disconnect(&target);
    delivered.unwrap();
    assert_eq!(bytes, b"fixture\n");
    assert_eq!(code, Some(Some(7)));
}

#[test]
fn rejected_handshake_cannot_dispatch_a_queued_write() {
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "handshake", true).unwrap();
    drop(file);
    let mut frames = Vec::new();
    wire::write_frame(
        &mut frames,
        kind::HELLO,
        1,
        &(wire::VERSION - 1).to_le_bytes(),
    )
    .unwrap();
    let write = Writer::default()
        .bytes(&crate::host_path::wire(&path))
        .bytes(b"unexpected")
        .finish();
    wire::write_frame(&mut frames, kind::WRITE, 2, &write).unwrap();
    let (mut input, output) = io::pipe().unwrap();
    serve(frames.as_slice(), output).unwrap();
    let reply = wire::read_frame(&mut input).unwrap().unwrap();
    assert_eq!((reply.id, reply.kind), (1, kind::ERROR));
    assert!(wire::read_frame(&mut input).unwrap().is_none());
    assert!(std::fs::read(&path).unwrap().is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn compression_requires_server_confirmation_before_writing() {
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "compression", true).unwrap();
    drop(file);
    let name = crate::host_path::wire(&path);
    for supported in [false, true] {
        let (requests, output) = io::pipe().unwrap();
        let (input, replies) = io::pipe().unwrap();
        let peer = thread::spawn(move || serve_with_compression(requests, replies, supported));
        let connection = Connection::attach(input, output, None);
        connection.hello(None, true).unwrap();
        assert_eq!(
            connection.link.compression.load(Ordering::Acquire),
            supported
        );

        let bytes = vec![u8::from(supported); 8192];
        connection.write(&name, &bytes).unwrap();
        assert_eq!(connection.read(&name).unwrap(), bytes);
        connection.close();
        peer.join().unwrap().unwrap();
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn incompatible_or_silent_helpers_fail_the_handshake() {
    let (mut requests, output) = io::pipe().unwrap();
    let (input, mut replies) = io::pipe().unwrap();
    let old = thread::spawn(move || {
        let hello = wire::read_frame(&mut requests).unwrap().unwrap();
        assert_eq!(hello.kind, kind::HELLO);
        wire::write_frame(
            &mut replies,
            kind::OK,
            hello.id,
            &(wire::VERSION - 1).to_le_bytes(),
        )
        .unwrap();
        assert!(wire::read_frame(&mut requests).unwrap().is_none());
    });
    let error = match Connection::over(input, output) {
        Ok(_) => panic!("incompatible protocol should not be accepted"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert_eq!(error.to_string(), "protocol version mismatch");
    old.join().unwrap();

    // 对端保持管道打开但不答复。用已到期的截止时间模拟启动超时，不等待真实的安装时限。
    let (input, _open) = io::pipe().unwrap();
    let silent = Connection::attach(input, io::sink(), None);
    let error = silent.hello(Some(Instant::now()), false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

/// 即使读前版本匹配，短读或读后的版本变化也不得交出这一块。
#[test]
fn checked_range_rejects_short_or_changed_replies() {
    let target = Target::new("checked-range-fixture").unwrap();
    let path = crate::virtual_path(&target, b"/fixture.bin");
    // Windows 同路径换成大小和修改时间相同的另一文件，只能靠卷号和文件号区分。
    let expected = crate::fs::Metadata {
        kind: crate::fs::Kind::File,
        len: 4,
        modified: None,
        changed: None,
        readonly: false,
        unix: None,
        identity: Some((1, 2)),
    };
    let (mut requests, output) = io::pipe().unwrap();
    let (input, mut replies) = io::pipe().unwrap();
    register(target.clone(), Connection::attach(input, output, None));
    let session = Session::capture(&target).unwrap();
    let responder = thread::spawn(move || {
        for (data, id) in [(b"abc".as_slice(), 2), (b"abcd", 3)] {
            let frame = wire::read_frame(&mut requests).unwrap().unwrap();
            assert_eq!(frame.kind, kind::BATCH);
            let mut after = expected;
            after.identity = Some((1, id));
            let metadata = |m| wire::write_metadata(Writer::default(), m).finish();
            let read = Writer::default().bytes(data).flag(true).finish();
            let reply = Writer::default()
                .flag(true)
                .bytes(&metadata(&expected))
                .flag(true)
                .bytes(&read)
                .flag(true)
                .bytes(&metadata(&after))
                .finish();
            wire::write_frame(&mut replies, kind::OK, frame.id, &reply).unwrap();
        }
        replies
    });
    for kind in [io::ErrorKind::UnexpectedEof, io::ErrorKind::AlreadyExists] {
        let mut buf = [0; 4];
        let error = session
            .read_exact_at_checked(&path, 0, &mut buf, &expected)
            .unwrap_err();
        assert_eq!(error.kind(), kind);
        assert_eq!(buf, [0; 4]);
    }
    drop(responder.join().unwrap());
    disconnect(&target);
}

#[test]
fn full_open_prefix_does_not_hide_readable_tail() {
    use std::io::Read;

    let mut metadata = crate::fs::metadata(std::env::current_exe().unwrap()).unwrap();
    let target = Target::new("prefix-tail-fixture").unwrap();
    let (mut requests, output) = io::pipe().unwrap();
    let (input, mut replies) = io::pipe().unwrap();
    let responder = thread::spawn(move || {
        // 写入大段前缀时，连接的定时探测可能先于下一条文件请求到达。
        let mut request = |expected, replies: &mut io::PipeWriter| loop {
            let frame = wire::read_frame(&mut requests).unwrap().unwrap();
            if frame.kind != kind::PING {
                assert_eq!(frame.kind, expected);
                break frame;
            }
            wire::write_frame(replies, kind::OK, frame.id, &[]).unwrap();
        };
        let hello = request(kind::HELLO, &mut replies);
        wire::write_frame(
            &mut replies,
            kind::OK,
            hello.id,
            &wire::VERSION.to_le_bytes(),
        )
        .unwrap();
        // 按偏移打开时不传回正文，后续改用顺序读取仍须从零开始。
        let ranges = request(kind::OPEN, &mut replies);
        let mut params = Reader::new(&ranges.payload);
        assert_eq!(params.bytes().unwrap(), b"/fixture.txt");
        assert_eq!(params.u32().unwrap(), 0);
        metadata.len = 4;
        let response = wire::write_metadata(Writer::default(), &metadata)
            .bytes(b"/fixture.txt")
            .bytes(&[])
            .finish();
        wire::write_frame(&mut replies, kind::OK, ranges.id, &response).unwrap();
        let read = request(kind::READ, &mut replies);
        let mut params = Reader::new(&read.payload);
        assert_eq!(params.bytes().unwrap(), b"/fixture.txt");
        assert_eq!(params.u64().unwrap(), 0);
        let response = Writer::default().bytes(b"body").u8(1).finish();
        wire::write_frame(&mut replies, kind::OK, read.id, &response).unwrap();

        let open = request(kind::OPEN, &mut replies);
        let mut params = Reader::new(&open.payload);
        assert_eq!(params.bytes().unwrap(), b"/fixture.txt");
        let prefix = vec![b'a'; params.u32().unwrap() as usize];
        metadata.len = prefix.len() as u64;
        let response = wire::write_metadata(Writer::default(), &metadata)
            .bytes(b"/fixture.txt")
            .bytes(&prefix)
            .finish();
        wire::write_frame(&mut replies, kind::OK, open.id, &response).unwrap();
        let read = request(kind::READ, &mut replies);
        let response = Writer::default().bytes(b"tail").u8(1).finish();
        wire::write_frame(&mut replies, kind::OK, read.id, &response).unwrap();
        prefix.len()
    });
    register(target.clone(), Connection::over(input, output).unwrap());
    let path = crate::virtual_path(&target, b"/fixture.txt");
    let mut ranges = crate::fs::open_for_ranges(&path).unwrap();
    let mut body = Vec::new();
    ranges.reader().unwrap().read_to_end(&mut body).unwrap();
    assert_eq!(body, b"body");
    let mut opened = crate::fs::open(path, 32).unwrap();
    assert_eq!(opened.head, [b'a'; 32]);
    let mut bytes = Vec::new();
    opened.reader().unwrap().read_to_end(&mut bytes).unwrap();
    disconnect(&target);
    let len = responder.join().unwrap();
    assert_eq!(bytes.len(), len + 4);
    assert_eq!(&bytes[len..], b"tail");

    // 同名主机重连后，旧首段和旧句柄不得从新连接续读。
    let (_, _session) = connected_session(target.as_str());
    let before = super::requests(&target);
    let mut buf = [0; 1];
    assert!(ranges.reader().unwrap().read(&mut buf).is_err());
    assert!(opened.into_handle().read_at(0, &mut buf).is_err());
    assert_eq!(super::requests(&target), before);
    disconnect(&target);
}

/// 不用实际传输 64 MiB。发出在途分块，验证越界与转存失败都只结束一次，连接仍可用。
#[cfg(unix)]
#[test]
fn failed_uploads_do_not_escape_or_corrupt_the_next_reply() {
    let base = std::env::temp_dir().join(format!("winc-spill-{}", std::process::id()));
    let allowed = base.join("allowed");
    let outside = base.join("outside");
    std::fs::create_dir(&base).unwrap();
    std::fs::create_dir(&allowed).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, allowed.join("escape")).unwrap();
    let blocker = allowed.join("file");
    std::fs::write(&blocker, b"original").unwrap();
    let mut frames = Vec::new();
    wire::write_frame(&mut frames, kind::HELLO, 0, &wire::VERSION.to_le_bytes()).unwrap();
    let len = wire::UPLOAD_MAX as u64 + 1;
    for (id, target, root) in [
        (
            1,
            allowed.join("escape/out"),
            crate::host_path::wire(&allowed),
        ),
        (2, blocker.join("out"), Vec::new()),
    ] {
        let path = crate::host_path::wire(&target);
        let begin = Writer::default()
            .bytes(&path)
            .flag(false)
            .flag(false)
            .u64(len)
            .bytes(&root)
            .finish();
        wire::write_frame(&mut frames, kind::SAVE_BEGIN, id, &begin).unwrap();
        for _ in 0..2 {
            wire::write_frame(&mut frames, kind::SAVE_DATA, id, b"part").unwrap();
        }
        let end = Writer::default()
            .bytes(&path)
            .bytes(&root)
            .u64(len)
            .flag(true)
            .bytes(&[])
            .flag(false)
            .u8(2)
            .flag(true)
            .u32(0)
            .u64(u64::MAX)
            .finish();
        wire::write_frame(&mut frames, kind::SAVE_END, id, &end).unwrap();
    }
    wire::write_frame(&mut frames, kind::PING, 3, &[]).unwrap();
    let (mut input, output) = io::pipe().unwrap();
    serve(frames.as_slice(), output).unwrap();
    for (id, expected) in [
        (0, kind::OK),
        (1, kind::ERROR),
        (2, kind::ERROR),
        (3, kind::OK),
    ] {
        let reply = wire::read_frame(&mut input).unwrap().unwrap();
        assert_eq!((reply.id, reply.kind), (id, expected));
        if id == 1 {
            assert_eq!(
                finish(reply).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
    assert!(wire::read_frame(&mut input).unwrap().is_none());
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
    assert_eq!(std::fs::read(&blocker).unwrap(), b"original");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_save_commit_waiting_for_the_pipe_cannot_write_after_close() {
    let (input, _peer) = io::pipe().unwrap();
    let (mut incoming, output) = io::pipe().unwrap();
    let connection = Connection::attach(input, output, None);
    let link = &connection.link;
    let (id, _replies) = link.reserve().unwrap();
    // 模拟 SAVE_END 排队时另一帧正持有管道，关闭只能清除应答端。
    let held = link.output.lock().unwrap();
    link.close();
    drop(held);
    // 已经通过排队前的检查，直接走拿到管道后的写入路径。
    let mut held = link.output.lock().unwrap();
    let pipe = held.as_mut().unwrap();
    let error = link
        .write_locked(pipe, kind::SAVE_END, id, &[])
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    drop(held.take());
    drop(held);
    assert!(wire::read_frame(&mut incoming).unwrap().is_none());
}

#[test]
fn read_replies_respect_the_wire_limit_and_drop_invalid_streams() {
    let long = vec![b'x'; wire::MAX_READ as usize + 1];
    for (size, frame, payload) in [
        // 调用方给出的缓冲区比额度更大，仍要按实际请求的长度核对。
        (
            u32::MAX,
            kind::OK,
            Writer::default().bytes(&long).u8(1).finish(),
        ),
        (1, kind::CHUNK, b"ab".to_vec()),
        (1, kind::OK, Writer::default().bytes(b"").u8(0).finish()),
    ] {
        let (input, mut peer) = io::pipe().unwrap();
        let (mut incoming, output) = io::pipe().unwrap();
        let connection = Connection::attach(input, output, None);
        let serve = thread::spawn(move || {
            let request = wire::read_frame(&mut incoming).unwrap().unwrap();
            assert_eq!(request.kind, kind::READ);
            wire::write_frame(&mut peer, frame, request.id, &payload).unwrap();
            // 分段出错时对端可能不会发末帧，也不断开连接。
            peer
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let data = connection.read_range_with_cancel(
            b"/file",
            0,
            size,
            Some(&|| Instant::now() >= deadline),
        );
        let _peer = serve.join().unwrap();
        assert!(matches!(data, Err(e) if e.kind() == io::ErrorKind::InvalidData));
        assert!(connection.link.waiting.lock().unwrap().replies.is_empty());
    }
}

#[test]
fn a_malformed_save_reply_cannot_confirm_the_result() {
    let mut malformed = wire::encode_error(&io::ErrorKind::PermissionDenied.into());
    malformed.push(0);
    // 只收到写入后的元数据，不能假定原路径仍指向这次保存的文件。
    let mut empty = crate::fs::metadata(std::env::current_exe().unwrap()).unwrap();
    empty.len = 0;
    let missing_path = wire::write_metadata(Writer::default().u8(kind::SAVED), &empty).finish();
    for (frame, payload) in [
        (kind::OK, missing_path),
        (kind::OK, vec![kind::SAVE_READ_ONLY, 0]),
        (kind::ERROR, malformed),
    ] {
        let (input, mut peer) = io::pipe().unwrap();
        let (mut incoming, output) = io::pipe().unwrap();
        let connection = Connection::attach(input, output, None);
        let serve = thread::spawn(move || {
            let begin = wire::read_frame(&mut incoming).unwrap().unwrap();
            let end = wire::read_frame(&mut incoming).unwrap().unwrap();
            assert_eq!((begin.kind, end.kind), (kind::SAVE_BEGIN, kind::SAVE_END));
            wire::write_frame(&mut peer, frame, end.id, &payload).unwrap();
        });
        let result = connection.save(b"/file", &crate::fs::SaveOptions::default(), |_| Ok(()));
        serve.join().unwrap();
        assert!(matches!(result, Err(SaveError::Io(e)) if save_unconfirmed(&e)));
    }
}
