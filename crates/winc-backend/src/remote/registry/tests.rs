//! 唤醒探测只能断开被探测且没有响应的那条连接。

use super::*;

#[test]
fn a_late_probe_cannot_disconnect_an_active_or_replaced_connection() {
    let target = Target::new("resume-probe").unwrap();
    let (input, mut peer) = io::pipe().unwrap();
    let first = Connection::attach(input, io::sink(), None);
    let first = register(target.clone(), first).upgrade().unwrap();
    let wait = Duration::from_secs(5);

    // 探测本身没有答复，但收到了另一个请求的应答。
    let (probe, heard) = first.link.ping(Instant::now() + wait).unwrap();
    let (id, replies) = first.link.reserve().unwrap();
    wire::write_frame(&mut peer, kind::OK, id, &[]).unwrap();
    replies.recv_timeout(wait).unwrap();
    assert!(first.link.forget(probe));
    disconnect_if(&target, Some((&first, heard)));
    assert!(is_connected(&target));

    // 下一次探测等待期间，同一主机已重新连接。
    let (_, heard) = first.link.ping(Instant::now() + wait).unwrap();
    let (input, _peer) = io::pipe().unwrap();
    let second = Connection::attach(input, io::sink(), None);
    let (closed, notification) = mpsc::channel();
    second.on_close(move || closed.send(()).unwrap());
    let second = register(target.clone(), second).upgrade().unwrap();
    disconnect_if(&target, Some((&first, heard)));
    assert!(is_connected(&target));
    assert!(notification.try_recv().is_err());

    // 只有新连接自己的探测超时后才通知重连。
    let (_, heard) = second.link.ping(Instant::now() + wait).unwrap();
    disconnect_if(&target, Some((&second, heard)));
    assert!(!is_connected(&target));
    notification.try_recv().unwrap();
}

#[test]
fn a_probe_waiting_for_the_pipe_cannot_disconnect_the_host() {
    let target = Target::new("queued-resume-probe").unwrap();
    let (input, _peer) = io::pipe().unwrap();
    let connection = register(target.clone(), Connection::attach(input, io::sink(), None))
        .upgrade()
        .unwrap();
    let held = connection.link.output.lock().unwrap();
    let id = connection.link.waiting.lock().unwrap().next;
    probe_hosts(vec![(target.clone(), Arc::clone(&connection))]);
    assert!(is_connected(&target));
    assert!(!connection.link.forget(id));
    assert!(connection.link.sent.load(Ordering::Relaxed) > 0);
    drop(held);
    disconnect(&target);
}
