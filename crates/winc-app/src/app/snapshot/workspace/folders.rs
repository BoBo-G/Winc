//! 启动时分配目录和恢复目录现场的测试。

use super::*;

#[test]
fn launching_multiple_folders_keeps_the_files_in_the_first_window() {
    use crate::cli::{Args, Target};
    use crate::winc::{Request, Winc};

    let dir = sample_folder("folders-launch-multiple");
    let file = dir.join("a.txt");
    let src = dir.join("src");
    let mut args = Args {
        targets: [file.clone(), dir.clone(), src.clone(), src.join("main.rs")]
            .map(Target::path)
            .into(),
        ..Default::default()
    };
    let (first, others) = Winc::split_folders(&mut args.targets);
    let mut editor = Editor::default();
    let opened = crate::open_targets(&mut editor, &args);
    assert_eq!(first.map(|i| args.targets[i].path.as_path()), editor.root());
    assert_eq!(editor.root(), Some(dir.as_path()));
    assert_eq!(opened.files, [file, src.join("main.rs")]);
    let mut winc = Winc::new(None, None);
    let key = winc.add_detached(App::for_test(editor, Config::default()));
    winc.open_other_folders(key, others);
    assert!(matches!(
        winc.settle_for_test().0.as_slice(),
        [Request::OpenOutside(path), Request::Focus(focus, None)] if path == &src && *focus == key
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 回归：不带参数启动时恢复上次打开的目录，现场中附加的目录同样加回来；退出时记下的现场仍有这些
/// 目录，不会在下一次启动后丢失。
#[test]
fn added_folders_come_back_when_the_last_folder_is_restored_at_launch() {
    let main = sample_folder("folders-launch-main");
    let other = sample_folder("folders-launch-other");
    let (main, other) = (
        winc_config::files::canonicalize(&main).unwrap(),
        winc_config::files::canonicalize(&other).unwrap(),
    );
    let mut state = winc_config::State::default();
    state.set_session(winc_config::Session {
        folder: main.clone(),
        folders: vec![other.clone()],
        ..winc_config::Session::default()
    });
    state.last = Some(main.clone());

    // 与启动时相同：事件循环建立之前打开目录、恢复标签，再建窗口的 `App`。
    let mut editor = Editor::default();
    let session = state.last_session().unwrap();
    assert!(crate::open_session_folder(&mut editor, session));
    crate::app::restore_at_launch(&mut editor, Some(session), None);
    let mut app = App::for_test(editor, Config::default());
    app.state = state;
    app.restore_launch_group();
    assert_eq!(app.editor.root(), Some(main.as_path()));
    assert_eq!(app.extra_folders(), std::slice::from_ref(&other));

    app.remember_session();
    let saved = app.state.session_for(&main).unwrap();
    assert_eq!(saved.folders, std::slice::from_ref(&other));

    let _ = std::fs::remove_dir_all(&main);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn a_relative_folder_restores_its_session_only_when_opened_alone() {
    use crate::cli::{Args, Diff, Target};

    let mut args = Args {
        targets: vec![Target::path(".".into())],
        ..Default::default()
    };
    let mut editor = Editor::default();
    crate::open_targets(&mut editor, &args);
    let folder = editor.root().unwrap().to_owned();
    let mut state = winc_config::State::default();
    state.set_session(winc_config::Session {
        folder: folder.clone(),
        ..Default::default()
    });
    assert_eq!(
        crate::launch_home(&state, &args, &Config::default()),
        Some(folder.clone())
    );
    args.targets[0].path = folder;
    args.diffs.push(Diff {
        left: "a".into(),
        right: "b".into(),
    });
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
}

#[test]
fn launching_an_outside_file_restores_the_local_folder_and_keeps_the_file_active() {
    let root = sample_folder("launch-outside");
    let folder = root.join("src");
    let file = root.join("a.txt");
    let args = crate::cli::Args {
        targets: vec![crate::cli::Target::path(file.clone())],
        ..Default::default()
    };
    let mut state = winc_config::State::default();
    state.set_session(winc_config::Session {
        folder: folder.clone(),
        tabs: vec![winc_config::Tab::File(folder.join("main.rs"))],
        ..Default::default()
    });
    state.last = Some(folder.clone());
    let mut config = Config::default();
    let mut editor = Editor::default();
    let opened = crate::open_targets(&mut editor, &args);
    assert!(opened.problems.is_empty());
    let home = crate::launch_home(&state, &args, &config).unwrap();
    let session = state.session_for(&home).unwrap();
    assert!(crate::open_session_folder(&mut editor, session));
    crate::app::restore_at_launch(&mut editor, Some(session), None);
    assert_eq!(editor.root(), Some(folder.as_path()));
    assert_eq!(editor.active().unwrap().path.as_ref(), Some(&file));
    assert_eq!(editor.documents.len(), 2);
    config.open_files_in_new_window = Some(true);
    assert!(crate::launch_home(&state, &args, &config).is_none());
    config.open_files_in_new_window = None;
    config.restore_folder = Some(false);
    assert!(crate::launch_home(&state, &args, &config).is_none());
    state.standalone = Some(winc_config::Session::default());
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
    // 上次的项目文件保存在本机，实际工作区在 SSH 主机上，不能用它接收本机文件。
    state.standalone = None;
    let project = root.join("remote.winc-project");
    std::fs::write(&project, r#"{"folders":[{"host":"build","path":"/work"}]}"#).unwrap();
    state.last = Some(project);
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn launch_files_choose_the_deepest_previous_window_only_for_file_targets() {
    use crate::cli::{Args, Target};

    let root = sample_folder("launch-home-files");
    let inner = root.join("src");
    let mut args = Args {
        targets: vec![Target::path(inner.join("main.rs"))],
        ..Default::default()
    };
    let mut state = winc_config::State::default();
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
    state.set_session(winc_config::Session {
        folder: inner.clone(),
        ..Default::default()
    });
    // 仅有历史现场时，打开文件不会恢复已关闭的窗口。
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
    state.last = Some(root.clone());
    state.others.push(inner.clone());
    args.targets.push(Target::path(root.join("a.txt")));
    assert_eq!(
        crate::launch_home(&state, &args, &Config::default()),
        Some(inner)
    );
    args.targets.push(Target::path(root.clone()));
    assert!(crate::launch_home(&state, &args, &Config::default()).is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn launch_home_resolves_a_new_file_under_a_symlink() {
    use crate::cli::{Args, Target};

    let root = sample_folder("launch-home-link");
    let folder = root.join("src");
    let link = root.join("link");
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    let mut state = winc_config::State::default();
    state.last = Some(folder.clone());
    let args = Args {
        targets: vec![Target::path(link.join("new.txt"))],
        ..Default::default()
    };
    assert_eq!(
        crate::launch_home(&state, &args, &Config::default()),
        Some(folder)
    );
    std::fs::remove_dir_all(root).unwrap();
}
