//! 远程连接的登录密码的测试：自动填入、拒绝后删除、目标改指其他主机，使用进程内的凭据表。

use std::sync::mpsc::{Receiver, channel};

use super::*;

/// 返回 `用户@主机` 的登录密码请求和接收答复的通道。
fn asked(account: &str, host: &str) -> (Question, Receiver<String>) {
    let (reply, answers) = channel();
    let prompt = Prompt::SshPassword {
        account: account.into(),
        host: host.into(),
    };
    let question = Question {
        prompt,
        reply,
        remember: None,
    };
    (question, answers)
}

/// 保存过的密码自动填入一次；`ssh` 再次询问说明密码被拒绝：删除保存的密码，交给用户并提供
/// 「记住密码」。
#[test]
fn a_saved_password_is_filled_once_and_dropped_when_rejected() {
    let target = "me@filled.passwords.test:2222";
    assert!(credentials::save_ssh(
        target,
        "me@filled.passwords.test",
        "s3cret"
    ));
    let passwords = Passwords::new(target, true, None);
    assert!(passwords.saved());

    let (question, answers) = asked("me", "filled.passwords.test");
    assert!(passwords.screen(question).is_none());
    assert_eq!(answers.try_recv().unwrap(), "s3cret");

    let (question, answers) = asked("me", "filled.passwords.test");
    let forwarded = passwords.screen(question).unwrap();
    assert!(forwarded.remember.is_some());
    assert!(answers.try_recv().is_err());
    assert!(credentials::find_ssh(target).is_none());
    assert!(!passwords.saved());
}

/// 连接目标改为指向其他用户或主机（`~/.ssh/config` 中的别名）：保存的密码不填入，也不删除。
#[test]
fn a_password_saved_for_another_login_is_not_sent() {
    let target = "alias.passwords.test";
    assert!(credentials::save_ssh(target, "me@old.example", "s3cret"));
    let passwords = Passwords::new(target, true, None);
    let (question, answers) = asked("me", "new.example");
    assert!(passwords.screen(question).unwrap().remember.is_some());
    assert!(answers.try_recv().is_err());
    assert!(credentials::find_ssh(target).is_some());
    credentials::forget_ssh(target);
}

/// 设置不允许记住密码时：不填入保存的密码，也不提供「记住密码」。其他请求原样交给用户。
#[test]
fn nothing_is_filled_or_offered_when_not_allowed() {
    let target = "off.passwords.test";
    assert!(credentials::save_ssh(
        target,
        "me@off.passwords.test",
        "s3cret"
    ));
    let passwords = Passwords::new(target, false, None);
    assert!(!passwords.saved());
    let (question, answers) = asked("me", "off.passwords.test");
    assert!(passwords.screen(question).unwrap().remember.is_none());
    assert!(answers.try_recv().is_err());
    credentials::forget_ssh(target);

    let (reply, _answers) = channel();
    let host_key = Question {
        prompt: Prompt::HostKey {
            host: "off.passwords.test".into(),
            key_type: "ED25519".into(),
            fingerprint: "SHA256:abc".into(),
        },
        reply,
        remember: None,
    };
    let allowed = Passwords::new(target, true, None);
    assert!(allowed.screen(host_key).unwrap().remember.is_none());
}

/// 切换账户重连带过的一次性密码在两阶段登录重置 `filled` 后仍可复用，连续拒绝时清除并交给用户。
#[test]
fn prefilled_password_answers_matching_account_once_even_when_remember_is_off() {
    let passwords = Passwords::new("alice@devbox", false, Some(("alice".into(), "pw".into())));
    let (wrong_user, wrong_rx) = asked("bob", "devbox");
    assert!(passwords.screen(wrong_user).is_some());
    assert!(wrong_rx.try_recv().is_err());

    // 首次登录阶段自动填入并置位 `filled`。
    let (first, first_rx) = asked("alice", "devbox");
    assert!(passwords.screen(first).is_none());
    assert_eq!(first_rx.try_recv().unwrap(), "pw");
    assert!(passwords.filled.load(Ordering::Relaxed));

    // Windows 首次探测返回后连接流程重置 `filled`，第二阶段登录仍可复用预填密码。
    passwords.filled.store(false, Ordering::Relaxed);
    let (deploy, deploy_rx) = asked("alice", "devbox");
    assert!(passwords.screen(deploy).is_none());
    assert_eq!(deploy_rx.try_recv().unwrap(), "pw");
    assert!(passwords.filled.load(Ordering::Relaxed));

    // 同一次登录内再次询问说明服务器拒绝了该密码：清除预填并交给用户。
    let (rejected, rejected_rx) = asked("alice", "devbox");
    assert!(passwords.screen(rejected).is_some());
    assert!(rejected_rx.try_recv().is_err());

    // 即使之后再次重置 `filled`，已清除的预填密码也不会被重新发送。
    passwords.filled.store(false, Ordering::Relaxed);
    let (later, later_rx) = asked("alice", "devbox");
    assert!(passwords.screen(later).is_some());
    assert!(later_rx.try_recv().is_err());
}
