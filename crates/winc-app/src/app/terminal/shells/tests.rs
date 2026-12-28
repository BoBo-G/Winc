//! Windows 上 Scoop 自定义目录与远端 shell 探测的回归测试。

use super::*;

#[test]
fn scoop_install_dirs_handle_quotes_priority_and_dedup() {
    let vars = [
        ("SystemDrive", "C:"),
        ("UserProfile", r"C:\Users\alice"),
        (
            "PATH",
            r#"C:\Windows\System32;"D:\My Tools\Scoop\shims\";c:\users\alice\scoop\shims"#,
        ),
        ("SCOOP_GLOBAL", r"C:\ProgramData\scoop\"),
    ];
    let var = |key: &str| {
        vars.iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| (*value).to_owned())
    };

    let dirs = install_dirs(var, &MSYS2_DIRS, "msys2");
    assert_eq!(
        dirs,
        vec![
            r"C:\msys64",
            r"C:\tools\msys64",
            r"D:\My Tools\Scoop\apps\msys2\current",
            r"c:\users\alice\scoop\apps\msys2\current",
            r"C:\ProgramData\scoop\apps\msys2\current",
        ]
    );

    // 远端探测候选路径中不应出现重复的默认 Scoop 条目。
    let candidates = remote_windows_candidates(var);
    let scoop_env_count = candidates
        .iter()
        .filter(|path| {
            path.eq_ignore_ascii_case(r"C:\Users\alice\scoop\apps\msys2\current\usr\bin\env.exe")
        })
        .count();
    assert_eq!(scoop_env_count, 1);

    // 带空格引号的自定义 Scoop 优先于旧 UserProfile\scoop 生效。
    let existing = [
        r"D:\My Tools\Scoop\apps\msys2\current\usr\bin\env.exe",
        r"D:\My Tools\Scoop\apps\msys2\current\usr\bin\fish.exe",
        r"C:\Users\alice\scoop\apps\msys2\current\usr\bin\env.exe",
        r"C:\Users\alice\scoop\apps\msys2\current\usr\bin\bash.exe",
        r"D:\My Tools\Scoop\apps\git\current\bin\bash.exe",
    ];
    let exists = |path: &str| existing.iter().any(|item| item.eq_ignore_ascii_case(path));
    let shells = remote_windows_shells(var, exists);
    assert!(shells.iter().any(|s| {
        s.name == "Git Bash"
            && s.command
                .contains(r"D:\My Tools\Scoop\apps\git\current\bin\bash.exe")
    }));
    assert!(shells.iter().any(|s| {
        s.name == "MSYS2 fish"
            && s.command
                .contains(r"D:\My Tools\Scoop\apps\msys2\current\usr\bin\env.exe")
    }));
    assert!(!shells.iter().any(|s| s.name == "MSYS2"));
}
