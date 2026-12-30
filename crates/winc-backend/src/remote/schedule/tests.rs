//! 在客户端与真实服务之间暂扣大额读取的末帧，其他请求和应答照常传递。

use super::*;
use std::collections::HashSet;

const TIMEOUT: Duration = Duration::from_secs(5);

/// 首个窗口的后续请求积压时，后来窗口应能先读一块。取消请求不得挤掉同一窗口的下一项。
#[test]
fn waiting_windows_get_a_turn_and_cancel_independently() {
    let mut state = Budget::default();
    let (a, b, c) = (Owner::Window(0), Owner::Window(1), Owner::Window(2));
    assert!(state.take(a, None, 1, 1));
    let first = state.enqueue(a);
    let last = state.enqueue(a);
    let cancelled = state.enqueue(b);
    let next = state.enqueue(b);
    let third = state.enqueue(c);
    state.cancel(b, cancelled);
    state.used -= 1;
    assert!(!state.take(a, Some(first), 1, 4));
    for (owner, ticket) in [(b, next), (a, first), (c, third), (a, last)] {
        assert!(state.take(owner, Some(ticket), 1, 4));
    }
    assert!(state.queue.is_empty());
}

fn until(ready: impl Fn() -> bool) {
    let limit = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < limit, "request did not reach the queue");
        thread::yield_now();
    }
}

fn pause_reads(
    mut left: usize,
) -> (
    Connection,
    Arc<Mutex<io::PipeWriter>>,
    mpsc::Receiver<Frame>,
) {
    let (requests, output) = io::pipe().unwrap();
    let (mut incoming, replies) = io::pipe().unwrap();
    let (input, writer) = io::pipe().unwrap();
    let client = Arc::new(Mutex::new(writer));
    let relay = Arc::clone(&client);
    let (hold, held) = mpsc::channel();
    thread::spawn(move || {
        let _ = serve(requests, replies);
    });
    thread::spawn(move || {
        let mut chunked = HashSet::new();
        while let Ok(Some(frame)) = wire::read_frame(&mut incoming) {
            if frame.kind == kind::CHUNK {
                chunked.insert(frame.id);
            } else if left > 0
                && (chunked.remove(&frame.id) || frame.payload.len() > MAX_READ as usize / 2)
            {
                left -= 1;
                hold.send(frame).unwrap();
                continue;
            }
            wire::write_frame(
                &mut *relay.lock().unwrap(),
                frame.kind,
                frame.id,
                &frame.payload,
            )
            .unwrap();
        }
    });
    (Connection::over(input, output).unwrap(), client, held)
}

#[test]
fn both_frame_classes_make_progress_in_fifo_order() {
    let turns = Turns::default();
    let (sent, seen) = mpsc::channel();
    thread::scope(|scope| {
        let held = turns.acquire(false);
        let mut issued = [1, 0];
        // 两个后台帧先排队，然后超过一轮的前台帧也在同一时刻等着。
        for (bulk, n) in [(true, 2), (false, BURST + 1)] {
            for i in 0..n {
                let turns = &turns;
                let sent = sent.clone();
                scope.spawn(move || {
                    let _turn = turns.acquire(bulk);
                    sent.send((bulk, i)).unwrap();
                });
                issued[usize::from(bulk)] += 1;
                until(|| turns.state.lock().unwrap().next == issued);
            }
        }
        drop(held);
        for i in 0..BURST {
            assert_eq!(seen.recv_timeout(TIMEOUT).unwrap(), (false, i));
        }
        for entry in [(true, 0), (false, BURST), (true, 1)] {
            assert_eq!(seen.recv_timeout(TIMEOUT).unwrap(), entry);
        }
    });
}

fn connect(target: &Target) -> Arc<Connection> {
    let (requests, output) = io::pipe().unwrap();
    let (input, replies) = io::pipe().unwrap();
    thread::spawn(move || {
        let _ = serve(requests, replies);
    });
    register(target.clone(), Connection::over(input, output).unwrap());
    connection(target).unwrap()
}

#[cfg(unix)]
#[test]
fn shared_ssh_waiters_leave_on_timeout_cancel_or_only_their_own_disconnect() {
    let host = Target::new("shared-read-window").unwrap();
    let docker = Target::docker("child", Some(&host)).unwrap();
    let main = connect(&host);
    let child = connect(&docker);
    let held: Vec<_> = (0..4)
        .map(|_| main.link.admit_read(MAX_READ, false, None, None).unwrap())
        .collect();
    let body = &main.link.reads.get().unwrap().body;
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            main.link
                .admit_read(
                    MAX_READ,
                    false,
                    Some(Instant::now() + TIMEOUT),
                    Some(&|| cancel.load(Ordering::Relaxed)),
                )
                .err()
                .unwrap()
                .kind()
        });
        until(|| body.state.lock().unwrap().pending() == 1);
        let second = scope.spawn(|| {
            child
                .link
                .admit_read(MAX_READ, false, None, None)
                .err()
                .unwrap()
                .kind()
        });
        until(|| body.state.lock().unwrap().pending() == 2);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(waiting.join().unwrap(), io::ErrorKind::Interrupted);
        disconnect(&docker);
        assert_eq!(second.join().unwrap(), io::ErrorKind::BrokenPipe);
    });
    let deadline = Instant::now() + Duration::from_millis(10);
    let error = main
        .link
        .admit_read(MAX_READ, false, Some(deadline), None)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(body.state.lock().unwrap().queue.is_empty());
    drop(held);
    assert!(main.link.admit_read(MAX_READ, false, None, None).is_ok());
    disconnect(&host);
}

#[test]
fn stalled_mirrors_allow_foreground_work_and_release_slots_on_cancel() {
    let host = Target::new("mirror-cancel").unwrap();
    let (slow, client, held) = pause_reads(5);
    let main = register(host.clone(), slow).upgrade().unwrap();
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "mirror", false).unwrap();
    file.set_len(u64::from(MAX_READ)).unwrap();
    drop(file);
    let name = crate::host_path::wire(&path);
    let virtual_path = crate::virtual_path(&host, &name);

    // 首段的 OPEN 也能中止，不等服务端回包，不占用下一个文件的首段额度。
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    let opening = virtual_path.clone();
    let (done, results) = mpsc::channel();
    let notify = done.clone();
    thread::spawn(move || {
        let result =
            crate::fs::Opened::open_cancellable(&opening, 1, &|| flag.load(Ordering::Relaxed));
        notify.send(result.err().unwrap().kind()).unwrap();
    });
    let mut paused = vec![held.recv_timeout(TIMEOUT).unwrap()];
    cancelled.store(true, Ordering::Relaxed);
    assert_eq!(
        results.recv_timeout(TIMEOUT).unwrap(),
        io::ErrorKind::Interrupted
    );
    let reads = main.link.reads.get().unwrap();
    assert_eq!(reads.opens.state.lock().unwrap().used, 0);

    let handle = Arc::new(
        crate::fs::open_for_ranges(&virtual_path)
            .unwrap()
            .into_handle(),
    );
    let start = |cancelled: &Arc<AtomicBool>| {
        let (handle, flag, notify) = (Arc::clone(&handle), Arc::clone(cancelled), done.clone());
        thread::spawn(move || {
            let mut bytes = vec![0; MAX_READ as usize];
            let result =
                handle.read_full_cancellable(0, &mut bytes, &|| flag.load(Ordering::Relaxed));
            notify.send(result.unwrap_err().kind()).unwrap();
        });
    };
    let active = Arc::new(AtomicBool::new(false));
    for _ in 0..4 {
        start(&active);
    }
    paused.extend((0..4).map(|_| held.recv_timeout(TIMEOUT).unwrap()));
    let queued = Arc::new(AtomicBool::new(false));
    start(&queued);
    let budget = &reads.body.state;
    until(|| budget.lock().unwrap().pending() == 1);
    queued.store(true, Ordering::Relaxed);
    assert_eq!(
        results.recv_timeout(TIMEOUT).unwrap(),
        io::ErrorKind::Interrupted
    );
    assert!(budget.lock().unwrap().queue.is_empty());
    assert_eq!(budget.lock().unwrap().used, 4 * MAX_READ);

    // 四条正文请求未收到末帧，同一连接仍可读取可见页、打开文件和提交其他保存。
    let (dest, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "saving", false).unwrap();
    drop(file);
    let target = crate::host_path::wire(&dest);
    let (sent, finished) = mpsc::channel();
    let reader = Arc::clone(&main);
    let foreground = name.clone();
    thread::spawn(move || {
        assert_eq!(
            reader.read_range(&foreground, 0, SHORT).unwrap().0.len(),
            SHORT as usize
        );
        assert_eq!(
            reader.open(&foreground, 2 * SHORT).unwrap().2.len(),
            (2 * SHORT) as usize
        );
        reader
            .save(&target, &crate::fs::SaveOptions::default(), |out| {
                out.write_all(b"saved")
            })
            .unwrap();
        sent.send(()).unwrap();
    });
    finished.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"saved");
    std::fs::remove_file(dest).unwrap();

    // Unix 上换一条同主机的容器连接，其他平台在原连接上排队。
    let peer = if cfg!(unix) {
        let docker = Target::docker("peer", Some(&host)).unwrap();
        connect(&docker);
        docker
    } else {
        host.clone()
    };
    let other = crate::virtual_path(&peer, &name);
    let (resume, resumed) = mpsc::channel();
    thread::spawn(move || {
        let data = crate::fs::read_range(&other, 0, MAX_READ).unwrap();
        resume.send(data.0.len()).unwrap();
    });
    until(|| budget.lock().unwrap().pending() == 1);
    active.store(true, Ordering::Relaxed);
    for _ in 0..4 {
        assert_eq!(
            results.recv_timeout(TIMEOUT).unwrap(),
            io::ErrorKind::Interrupted
        );
    }
    assert_eq!(resumed.recv_timeout(TIMEOUT).unwrap(), MAX_READ as usize);
    assert_eq!(budget.lock().unwrap().used, 0);

    // 此时才放行被取消请求的迟到应答，原连接上的新请求仍能正常完成。
    for frame in paused {
        assert!(
            !main
                .link
                .waiting
                .lock()
                .unwrap()
                .replies
                .contains_key(&frame.id)
        );
        wire::write_frame(
            &mut *client.lock().unwrap(),
            frame.kind,
            frame.id,
            &frame.payload,
        )
        .unwrap();
    }
    assert_eq!(handle.read_full(0, &mut [0; 64]).unwrap(), 64);
    disconnect(&peer);
    disconnect(&host);
    std::fs::remove_file(path).unwrap();
}
