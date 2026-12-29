//! 监视模式的解码、监视范围和变化通知的编码。

use super::*;

/// 用 `json` 中的 `FileSystemWatcher` 解码一条模式，服务器根目录为 `/work`。
fn rule(json: &str) -> Rule {
    Rule::parse(
        Value::parse(json).unwrap(),
        Path::new("/work"),
        Some(&Host { windows: false }),
    )
    .unwrap()
}

/// 提取实际交给监视器的目录与递归范围，保留登记时的大小写。
fn targets(rules: &[(String, Vec<Rule>)], root: &WatchPath) -> Vec<(PathBuf, bool)> {
    plan(rules, root)
        .into_iter()
        .map(|target| (target.base.original, target.recursive))
        .collect()
}

/// 相对模式以根目录为起点，`*` 不跨目录，`**` 跨任意层。
#[test]
fn relative_patterns_start_at_the_root() {
    let path = |name: &str| WatchPath::new(name.into(), false);
    let rs = rule(r#"{"globPattern":"**/*.rs"}"#);
    assert_eq!(rs.base, path("/work"));
    assert!(rs.recursive);
    assert!(rs.matches(&path("/work/a.rs")));
    assert!(rs.matches(&path("/work/src/deep/b.rs")));
    assert!(!rs.matches(&path("/other/a.rs")));
    assert!(!rs.matches(&path("/Work/a.rs")));
    assert!(!rs.matches(&path("/work/a.rsx")));

    let top = rule(r#"{"globPattern":"*.toml"}"#);
    assert!(!top.recursive);
    assert!(top.matches(&path("/work/Cargo.toml")));
    assert!(!top.matches(&path("/work/crate/Cargo.toml")));
}

/// 被递归监视覆盖的目录不再单独监视；根目录的上级目录只监视这一层。
#[test]
fn the_plan_drops_covered_directories_and_never_recurses_above_the_root() {
    let rules = vec![(
        "w".to_owned(),
        vec![
            rule(r#"{"globPattern":"**/*.rs"}"#),
            rule(r#"{"globPattern":"src/*.rs"}"#),
            rule(r#"{"globPattern":"/work/sub/**/*.toml"}"#),
            rule(r#"{"globPattern":"/elsewhere/**/*.rs"}"#),
            rule(r#"{"globPattern":"/**/*.rs"}"#),
        ],
    )];
    assert_eq!(
        targets(&rules, &WatchPath::new("/work".into(), false)),
        [
            (PathBuf::from("/"), false),
            (PathBuf::from("/elsewhere"), true),
            (PathBuf::from("/work"), true),
        ]
    );
}

/// 模拟远端主机，只有 `new.go` 和 `old.go` 存在。
#[derive(Debug)]
struct Host {
    windows: bool,
}

impl RemoteFiles for Host {
    fn windows(&self) -> bool {
        self.windows
    }

    fn watch(&self, _: &Path, _: bool, _: RemoteReport) -> std::io::Result<Box<dyn RemoteWatch>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn exist(&self, paths: &[&Path]) -> Vec<bool> {
        let exists = |path: &&Path| {
            path.ends_with("new.go")
                || path.ends_with("old.go")
                || self.windows && path.ends_with("New.go")
        };
        paths.iter().map(exists).collect()
    }
}

/// 模式和 URI 按服务器所在主机的写法解释，新建、修改和删除分别报告。
#[test]
fn changes_on_a_remote_host_follow_the_paths_of_that_host() {
    use notify::event::RenameMode;

    let remote = Some(&Host { windows: true } as &dyn RemoteFiles);
    let root = remote::path(remote, "file:///c%3A/work").unwrap();
    let parse = |json| Rule::parse(Value::parse(json).unwrap(), &root, remote).unwrap();
    let rules = vec![
        parse(r#"{"globPattern":{"baseUri":"file:///c%3A/Work","pattern":"**/*.go"}}"#),
        parse(r#"{"globPattern":"c:\\lib\\**\\*.go"}"#),
    ];
    let rules = Mutex::new(Rules {
        registered: vec![("w".to_owned(), rules)],
        watched: Vec::new(),
    });
    assert_eq!(
        targets(&lock(&rules).registered, &WatchPath::new(root, true)),
        [
            (PathBuf::from("/C:/lib"), true),
            (PathBuf::from("/C:/Work"), true),
        ]
    );

    let mut batch = Batch::default();
    for (path, arrived) in [
        ("/C:/WORK/a/new.go", false),
        ("/C:/work/a/new.go", true),
        ("/C:/work/a/old.go", false),
        ("/C:/work/a/GONE.GO", true),
        ("/C:/work/a/notes.txt", true),
        // 旧版远端把改名前后都标为新建，不能按字典序丢弃其中之一。
        ("/C:/work/d/New.go", true),
        ("/C:/work/d/new.go", true),
        ("/C:/Lib/old.go", false),
        ("/C:/Library/old.go", false),
    ] {
        let path = PathBuf::from(path);
        batch.add_remote(RemoteChange::Path { path, arrived });
    }
    // 只改大小写时两个名字都能访问。两种系统通知都应只报告目标。
    let rename = |mode| notify::Event::new(EventKind::Modify(ModifyKind::Name(mode)));
    batch.add(Ok(
        rename(RenameMode::From).add_path("/C:/work/b/New.go".into())
    ));
    batch.add(Ok(
        rename(RenameMode::To).add_path("/C:/work/b/new.go".into())
    ));
    // 同批内先改名到 New.go，再改成 new.go。
    batch.add(Ok(
        rename(RenameMode::To).add_path("/C:/work/c/New.go".into())
    ));
    batch.add(Ok(rename(RenameMode::Both)
        .add_path("/C:/work/c/New.go".into())
        .add_path("/C:/work/c/new.go".into())));
    let message = notification(&rules, batch, remote).unwrap();
    let changes = Value::parse(&message)
        .and_then(|message| message.field("params")?.field("changes"))
        .unwrap();
    assert_eq!(
        changes.0,
        concat!(
            r#"[{"uri":"file:///C:/Lib/old.go","type":2},"#,
            r#"{"uri":"file:///C:/work/a/GONE.GO","type":3},"#,
            r#"{"uri":"file:///C:/work/a/new.go","type":1},"#,
            r#"{"uri":"file:///C:/work/a/old.go","type":2},"#,
            r#"{"uri":"file:///C:/work/b/new.go","type":1},"#,
            r#"{"uri":"file:///C:/work/c/new.go","type":1},"#,
            r#"{"uri":"file:///C:/work/d/New.go","type":1},"#,
            r#"{"uri":"file:///C:/work/d/new.go","type":1}]"#,
        )
    );
}

/// Windows 目录的不同大小写指向同一监视；上级目录不应递归，已覆盖的子目录不应重复监视。
#[test]
fn windows_watches_share_directories_without_recursing_above_the_root() {
    let host = Host { windows: true };
    for remote in [Some(&host as &dyn RemoteFiles), None] {
        if !remote::windows(remote) {
            continue;
        }
        let path = |uri| remote::path(remote, uri).unwrap();
        let root = WatchPath::new(path("file:///C:/Users/ΟΣ/İ"), true);
        let parse =
            |json| Rule::parse(Value::parse(json).unwrap(), &root.original, remote).unwrap();
        let relative =
            parse(r#"{"globPattern":{"baseUri":"file:///c:/users/οσ/İ","pattern":"**/*.rs"}}"#);
        // Σ 与 σ 在词尾仍应相同，İ 与 i 后接组合点则是不同目录。
        let matches = |uri| relative.matches(&WatchPath::new(path(uri), true));
        assert!(matches("file:///C:/Users/ΟΣ/İ/src/main.rs"));
        assert!(!matches("file:///C:/Users/ΟΣ/i\u{307}/src/main.rs"));
        let rules = vec![(
            "w".to_owned(),
            vec![
                parse(r#"{"globPattern":"C:/users/οσ/**/*.rs"}"#),
                parse(r#"{"globPattern":"C:/Users/ΟΣ/İ/**/*.rs"}"#),
                parse(r#"{"globPattern":"C:/users/οσ/İ/*.toml"}"#),
                parse(r#"{"globPattern":"C:/users/οσ/İ/src/*.rs"}"#),
                parse(r#"{"globPattern":"C:/Other/**/*.rs"}"#),
            ],
        )];
        assert_eq!(
            targets(&rules, &root),
            [
                (path("file:///C:/Other"), true),
                (path("file:///C:/users/οσ"), false),
                (path("file:///C:/Users/ΟΣ/İ"), true),
            ]
        );
        let previous = plan(&[("w".to_owned(), vec![relative])], &root);
        assert!(plan(&rules, &root).contains(&previous[0]));
    }
}

/// 远端监视长时间不发出 `Started` 时，释放 `FileWatch` 须立即中止等待并释放监视句柄。
#[test]
fn dropping_file_watch_unblocks_stalled_remote_start() {
    struct StalledWatch {
        _report: RemoteReport,
        dropped: mpsc::Sender<()>,
    }

    impl RemoteWatch for StalledWatch {
        fn live(&self) -> bool {
            false
        }
    }

    impl Drop for StalledWatch {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }

    #[derive(Debug)]
    struct StalledHost {
        started: mpsc::Sender<()>,
        dropped: mpsc::Sender<()>,
    }

    impl RemoteFiles for StalledHost {
        fn windows(&self) -> bool {
            false
        }

        fn watch(
            &self,
            _: &Path,
            _: bool,
            report: RemoteReport,
        ) -> std::io::Result<Box<dyn RemoteWatch>> {
            let _ = self.started.send(());
            Ok(Box::new(StalledWatch {
                _report: report,
                dropped: self.dropped.clone(),
            }))
        }

        fn exist(&self, paths: &[&Path]) -> Vec<bool> {
            vec![true; paths.len()]
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let host = Arc::new(StalledHost {
        started: started_tx,
        dropped: dropped_tx,
    });
    let (client, _input) = super::super::Client::channel(|| {}, super::super::INITIALIZE_TIMEOUT);
    let mut watch = FileWatch::new(
        PathBuf::from("/work"),
        "file:///work",
        Some(host),
        client.send.clone(),
        Arc::clone(&client.shared),
    );
    let params = Value::parse(
        r#"{"registrations":[{"id":"w","method":"workspace/didChangeWatchedFiles","registerOptions":{"watchers":[{"globPattern":"**/*.rs"}]}}]}"#,
    )
    .unwrap();
    watch.register(params, r#"{"jsonrpc":"2.0","id":1,"result":null}"#.into());
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("remote watch should start");
    drop(watch);
    dropped_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("dropping FileWatch should immediately stop stalled remote watch");
}
