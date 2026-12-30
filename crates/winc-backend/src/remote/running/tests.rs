use super::*;
use crate::remote::{disconnect, register};
use std::thread;
use std::time::Duration;

#[test]
fn a_blocked_writer_cannot_hold_a_cancelled_listing() {
    let target = Target::new("shared-listing").unwrap();
    let root = crate::virtual_path(&target, b"/project");
    let (input, _peer) = io::pipe().unwrap();
    let conn = register(target.clone(), Connection::attach(input, io::sink(), None))
        .upgrade()
        .unwrap();
    thread::scope(|scope| {
        let held = conn.link.output.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        scope.spawn(move || {
            let cancel = AtomicBool::new(false);
            let result = with_listing(&root, Vec::new(), true, &cancel, |input| {
                cancel.store(true, Ordering::Relaxed);
                // read_exact 会重试 Interrupted，取消必须真正结束解码。
                input.read_exact(&mut [0]).unwrap_err().kind()
            })
            .unwrap();
            let _ = tx.send(result);
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        drop(held);
        assert_eq!(result.unwrap(), io::ErrorKind::ConnectionAborted);
    });
    disconnect(&target);
}

#[test]
fn a_shrunk_listing_never_waits_for_more_than_the_server_can_send() {
    let mut credit = ListingCredit::new();
    credit.begin(0);
    credit.round_trip = Duration::from_millis(20);
    let chunk = STEP / 2;
    credit.begin(chunk);
    credit.since -= Duration::from_millis(20);
    // 首次归还不堆积整窗口。前台请求到来后，远端仅剩两个分块的额度。
    assert_eq!(credit.grant(STEP, wire::WINDOW), STEP);
    let page = schedule::SHORT as usize;
    assert_eq!(credit.grant(STEP, page), 0);
    // 两条输出管道共用额度。余下字节不足一个分块时，不能等满原来的半页。
    assert!(credit.threshold() <= chunk + 1);
    assert_eq!(credit.grant(chunk + 1, page), chunk + 1);
    assert_eq!(credit.grant(chunk, wire::WINDOW), chunk + STEP);
}
