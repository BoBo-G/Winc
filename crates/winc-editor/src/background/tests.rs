//! `background` 模块的测试：线程复用与空闲退出、任务互相等待不死锁、`split` 的结果顺序，以及
//! 没有帮手时由调用线程完成。

use std::sync::mpsc;
use std::time::Instant;

use super::*;

fn leaked(max: usize, keep_alive: Duration) -> &'static Pool {
    Box::leak(Box::new(Pool::new(max, keep_alive)))
}

#[test]
fn parallel_remote_reads_belong_to_the_submitting_window() {
    let original = read_window();
    with_read_window(Some(17), || {
        let owners = winc_backend::remote::allow_blocking(|| both(true, read_window, read_window));
        assert_eq!(owners, (Some(17), Some(17)));

        // 让每个线程都领取一项，避免测试只在调用线程上执行。
        let ready = std::sync::Barrier::new(3);
        let owners = together(3, 3, |_| {
            ready.wait();
            read_window()
        });
        assert_eq!(owners, [Some(17); 3]);
    });
    assert_eq!(read_window(), original);
}

#[test]
fn tasks_that_wait_for_each_other_do_not_deadlock() {
    let pool = leaked(4, Duration::from_secs(1));

    // 第一个任务等待第二个任务发来的消息：线程数未达上限时会新建线程，第二个任务不会
    // 排在第一个之后而造成死锁。
    let (sender, receiver) = mpsc::channel::<()>();
    let (done, finished) = mpsc::channel();
    pool.spawn(Box::new(move || {
        receiver.recv().unwrap();
        done.send(()).unwrap();
    }));
    pool.spawn(Box::new(move || sender.send(()).unwrap()));
    finished.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn split_keeps_the_order_and_finishes_without_helpers() {
    let pool = leaked(4, Duration::from_secs(1));
    let squares = split_in(pool, 100, 4, Kind::Regular, |i| i * i);
    assert_eq!(squares, (0..100).map(|i| i * i).collect::<Vec<_>>());

    // 线程池中唯一的线程被占用，没有帮手可用：调用线程独立完成全部份，不会死等。
    let busy = leaked(1, Duration::from_secs(1));
    let (release, blocked) = mpsc::channel::<()>();
    busy.spawn(Box::new(move || {
        let _ = blocked.recv();
    }));
    let started = Instant::now();
    let sums = split_in(busy, 10, 4, Kind::Regular, |i| i + 1);
    assert_eq!(sums, (1..=10).collect::<Vec<_>>());
    assert!(started.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
}

#[test]
fn concurrent_scans_reserve_a_slot_for_new_work_and_resume_as_capacity_returns() {
    let pool = leaked(3, Duration::from_secs(10));
    let (started, ready) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let hold = Arc::new(Mutex::new(hold));
    // 两个调用者各占一个名额，最后一个名额要能执行新来的普通读写。
    for _ in 0..2 {
        let (started, hold) = (started.clone(), Arc::clone(&hold));
        pool.spawn(Box::new(move || {
            started.send(()).unwrap();
            let _ = hold.lock().unwrap().recv();
        }));
    }
    let timeout = Duration::from_secs(5);
    ready.recv_timeout(timeout).unwrap();
    ready.recv_timeout(timeout).unwrap();
    let (report, observed) = mpsc::channel();
    for id in 1..=2 {
        let next = report.clone();
        pool.submit(
            Some(Arc::new(CrewState::default())),
            Box::new(move || next.send(id).unwrap()),
        );
    }
    pool.spawn(Box::new(move || report.send(0).unwrap()));
    assert_eq!(observed.recv_timeout(timeout).unwrap(), 0);
    assert!(observed.try_recv().is_err());
    release.send(()).unwrap();
    assert_eq!(observed.recv_timeout(timeout).unwrap(), 1);
    assert_eq!(observed.recv_timeout(timeout).unwrap(), 2);
    release.send(()).unwrap();
}
