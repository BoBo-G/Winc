//! 提交与回滚的测试：在指定仓库提交完成之后收下结果。

use super::*;

/// 切换仓库后迟到的结果不能触发新视图的推送，也不能清掉同名的独立草稿。
#[test]
fn a_late_commit_cannot_finish_the_next_commit() {
    let root = std::env::temp_dir().join("winc-delayed-commit");
    let mut app = App::for_test(Default::default(), Default::default());
    app.git.root = Some(root.clone());
    let outcome = Outcome::Committed {
        result: Ok((root.clone(), "abc1234".into())),
        message: "msg".into(),
        root,
        view_id: app.git.commit.view_id,
        shared: true,
        pushes: true,
    };
    // 切走再切回同一路径，改为单仓提交。两份草稿的内容相同。
    app.reset_commit_view();
    let commit = &mut app.git.commit;
    commit.drafts.insert(None, "msg".into());
    commit.message.set_text("msg");
    commit.busy = true;
    commit.push_after = true;
    commit.results.0.send(outcome).unwrap();
    app.poll_commit();
    assert!(app.git.branch.running.is_none());
    assert!(app.git.commit.busy && app.git.commit.push_after);
    assert_eq!(app.git.commit.message.text(), "msg");
    assert!(!app.git.commit.drafts.contains_key(&None));
}

/// `git` 没有写入冲突标记的冲突文件，勾选式和暂存区视图都先询问，取消以后不提交。
#[test]
fn unmarked_conflicts_are_not_committed_without_asking() {
    for staging in [false, true] {
        let mut app = App::for_test(Default::default(), Default::default());
        let root = std::env::temp_dir().join("winc-unmarked-conflict");
        let path = root.join("image.png");
        app.git.root = Some(root);
        app.git.status = Some(Status {
            entries: vec![Entry {
                path: path.clone(),
                from: None,
                staged: None,
                unstaged: Some(Change::Conflicted),
                is_dir: false,
                is_submodule: false,
            }],
            unmarked: [path].into(),
            operation: Some(Operation::Merge),
            ..Status::default()
        });
        app.git.commit.set_staging(staging);
        app.git.commit.message.set_text("merge");
        app.git_commit();
        assert!(app.overlays.alert.take().is_some());
        assert!(!app.git.commit.busy);
        app.unmarked_confirmed(None);
        assert!(!app.git.commit.busy && !app.git.commit.pending());
    }
}

/// 恢复已删除的文件会删除占用原处的其他文件，这些文件没有选中时不能回滚。
#[test]
fn rollback_spares_unselected_files_in_the_way() {
    let root = std::env::temp_dir().join("winc-rollback-occupied");
    let at = |name: &str| root.join(name);
    let status = Status {
        entries: vec![Entry {
            path: at("a/new"),
            from: None,
            staged: None,
            unstaged: Some(Change::Untracked),
            is_dir: false,
            is_submodule: false,
        }],
        ignored: vec![at("build"), at("old")],
        ..Status::default()
    };
    let occupied = |wanted: &[&str], target: &str| {
        let wanted: Vec<PathBuf> = wanted.iter().map(|name| at(name)).collect();
        occupied_by(&status, &wanted.iter().collect(), [&*at(target)].into())
    };
    assert_eq!(occupied(&["a"], "a"), Some(at("a/new")));
    assert_eq!(occupied(&["a", "a/new"], "a"), None);
    assert_eq!(occupied(&["a/new/b"], "a/new/b"), Some(at("a/new")));
    assert_eq!(occupied(&["renamed"], "old"), Some(at("old")));
    assert_eq!(occupied(&["build/x"], "build/x"), None);
}
