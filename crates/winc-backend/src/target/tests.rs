//! 连接目标的校验。

use super::*;

#[test]
fn options_metacharacters_and_separators_are_rejected() {
    // 以 `-` 开头会被 `ssh` 当作选项；其余字符在 shell 或路径中有特殊含义。
    for text in [
        "",
        "-oProxyCommand=sh",
        "host name",
        "host;reboot",
        "host$(id)",
        "host/path",
        "host\\path",
        "主机",
    ] {
        assert_eq!(Target::new(text), None, "{text:?}");
    }
    assert!(Target::new(&"a".repeat(200)).is_some());
    assert!(Target::new(&"a".repeat(201)).is_none());
}

#[test]
fn ipv6_addresses_are_written_in_brackets() {
    let target = Target::new("root@[2001:db8::1]:22022").unwrap();
    assert_eq!(
        (&*target.host(), target.port()),
        ("root@2001:db8::1", Some(22022))
    );
    let plain = Target::new("[::1]").unwrap();
    assert_eq!((&*plain.host(), plain.port()), ("::1", None));
    let scoped = Target::new("[fe80::1%eth0]").unwrap();
    assert_eq!(&*scoped.host(), "fe80::1%eth0");
    assert_eq!(
        Target::with_port("root@2001:db8::1", Some(22022)),
        Some(target)
    );
    assert_eq!(Target::with_port("::1", None), Some(plain.clone()));
    assert_eq!(Target::with_port("[::1]", None), Some(plain));
    for text in [
        "2001:db8::1",
        "[2001:db8::1",
        "2001:db8::1]",
        "[]",
        "[devbox]",
        "[10.0.0.8]",
        "[::1]22",
        "[::1]:",
        "[::1]:0",
        "x[::1]",
        "-o@[::1]",
        "[::1%]",
        "[::1%a b]",
        "[::1%$(id)]",
        "[[::1]]",
        "[::1]@host",
    ] {
        assert_eq!(Target::new(text), None, "{text:?}");
    }
    assert_eq!(Target::with_port("abc:22", None), None);
    assert_eq!(Target::with_port("-o@::1", None), None);
}

#[test]
fn docker_container_targets_validate_and_roundtrip() {
    let local = Target::docker("my-dev_1.0", None).unwrap();
    assert!(local.is_container());
    assert_eq!(local.as_str(), "docker=my-dev_1.0");
    assert_eq!(local.container(), Some(("my-dev_1.0", None)));
    assert_eq!(local.ssh_target(), None);

    let host = Target::new("alice@devbox:2222").unwrap();
    let remote = Target::docker("app-1", Some(&host)).unwrap();
    assert!(remote.is_container());
    assert_eq!(remote.as_str(), "docker=app-1@alice@devbox:2222");
    assert_eq!(remote.container(), Some(("app-1", Some(host.clone()))));
    assert_eq!(remote.ssh_target(), Some(host));

    // Virtual path round-trip for container targets.
    let vpath = crate::virtual_path(&remote, b"/workspace/src/main.rs");
    let loc = crate::locate(&vpath).unwrap();
    assert_eq!(loc.target, remote);
    assert_eq!(loc.path, b"/workspace/src/main.rs");

    // Reject invalid container names, nested containers, and invalid hosts.
    assert_eq!(Target::docker("nested", Some(&local)), None);
    for text in [
        "docker=",
        "docker=-bad",
        "docker=.bad",
        "docker=a/b",
        "docker=a:b",
        "docker=a+b",
        "docker=ok@",
        "docker=ok@-oBad",
        "docker=ok@docker=nested",
    ] {
        assert_eq!(Target::new(text), None, "{text:?}");
    }
}

#[test]
fn with_user_replaces_ssh_login_and_rejects_invalid_users() {
    let bare = Target::new("192.168.1.10").unwrap();
    assert_eq!(bare.with_user("alice"), Target::new("alice@192.168.1.10"));

    let existing = Target::new("old@devbox:2222").unwrap();
    assert_eq!(existing.with_user("bob"), Target::new("bob@devbox:2222"));

    let ipv6 = Target::new("old@[::1]:22022").unwrap();
    assert_eq!(ipv6.with_user("root"), Target::new("root@[::1]:22022"));

    let remote_docker = Target::docker("web", Some(&existing)).unwrap();
    assert_eq!(
        remote_docker.with_user("bob"),
        Target::docker("web", Target::new("bob@devbox:2222").as_ref())
    );
    assert_eq!(Target::wsl("Ubuntu").unwrap().with_user("bob"), None);
    assert_eq!(Target::docker("web", None).unwrap().with_user("bob"), None);

    for bad in ["", "-oProxyCommand=sh", "a@b", "a b", "a/b"] {
        assert_eq!(bare.with_user(bad), None, "{bad:?}");
    }
}
