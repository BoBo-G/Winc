//! 竖向终端标签的布局、滚动与拖动，及终端内容区域的隔离。

use super::*;

/// 打开第一个目录时只替换没有输入过内容的终端，用过的保留。
#[test]
fn opening_the_first_folder_keeps_used_terminals() {
    let dir = sample_folder("terminal-first-folder");
    for typed in [false, true] {
        let mut app = blank_app(false);
        show_terminal(&mut app, "");
        let id = app.terminal.tabs[0].id;
        app.terminal.tabs[0].typed = typed;
        app.open_path(&dir);
        let kept = app.terminal.all_tabs().any(|tab| tab.id == id);
        assert_eq!(kept, typed, "typed = {typed}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 多文件夹工作区中新建终端时，优先使用当前活动文件所属工作区文件夹的根目录；
/// 未命名文档或不属于任何工作区文件夹的外部文件回退到主目录。
#[test]
fn new_terminal_uses_active_file_workspace_folder() {
    use winc_pty::protocol::ToHelper;

    let dir_a = sample_folder("terminal-multi-a");
    let dir_b = sample_folder("terminal-multi-b");
    let outside = sample_folder("terminal-multi-outside");
    let nested = dir_b.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let nested_file = nested.join("main.rs");
    std::fs::write(&nested_file, "fn main() {}\n").unwrap();
    let outside_file = outside.join("other.rs");
    std::fs::write(&outside_file, "fn other() {}\n").unwrap();

    let mut app = app_with(&dir_a.join("short.rs"), false);
    app.config.terminal_enabled = Some(true);
    app.add_folder(&dir_b);
    app.relayout();
    let log = app.attach_recording_helper(&dir_a);

    let root_a = app.editor.root().unwrap().to_path_buf();
    let root_b = app
        .editor
        .workspace
        .as_ref()
        .unwrap()
        .extra_folders()
        .first()
        .unwrap()
        .clone();

    let last_spawn_cwd = |app: &App| {
        app.sent_to_helper(&log)
            .into_iter()
            .rev()
            .find_map(|msg| match msg {
                ToHelper::Spawn { cwd, .. } => Some(cwd),
                _ => None,
            })
            .expect("应该发了 Spawn")
    };

    // 活动文件在附加目录的子目录里：新终端应进入附加目录的根目录。
    app.open_path(&nested_file);
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_b.to_str().unwrap().as_bytes());

    // 未命名文档：回退到主目录。
    app.new_file();
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_a.to_str().unwrap().as_bytes());

    // 外部文件：回退到主目录。
    app.open_path(&outside_file);
    app.new_terminal_tab();
    app.relayout();
    assert_eq!(last_spawn_cwd(&app), root_a.to_str().unwrap().as_bytes());

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn terminal_link_context_menu_exposes_reveal_and_url_actions() {
    use crate::app::terminal::link::Target;

    let workspace = sample_folder("terminal-link-menu-ws");
    let outside = sample_folder("terminal-link-menu-out");
    let inside_file = workspace.join("short.rs");
    let outside_file = outside.join("artifact.bin");
    std::fs::write(&outside_file, b"bin").unwrap();

    let mut app = app_with(&inside_file, false);
    show_terminal(&mut app, &format!("{}\r\n", outside_file.display()));
    app.relayout();
    let id = app.terminal.tabs[0].id;
    let grid = app.terminal_grid();
    let (_, origin) = app.terminal_origin();

    // 工作区外的本地文件：端到端右键命中输出路径，提供打开链接、复制路径、默认应用打开、
    // 在文件管理器中显示，不含相对路径与文件树定位。
    app.context_click(grid.x + 2.0, origin + 2.0);
    let cmds = menu_commands(&app);
    assert!(cmds.contains(&(MenuCommand::OpenLink, true)));
    assert!(cmds.contains(&(MenuCommand::CopyPath, true)));
    assert!(cmds.contains(&(MenuCommand::OpenWithDefaultApp, true)));
    assert!(cmds.contains(&(MenuCommand::Reveal, true)));
    assert!(
        !cmds
            .iter()
            .any(|(c, _)| *c == MenuCommand::CopyRelativePath)
    );
    assert!(!cmds.iter().any(|(c, _)| *c == MenuCommand::RevealInTree));
    app.run_menu_command(MenuCommand::CopyPath);
    assert_eq!(
        app.clipboard_text().as_deref(),
        Some(outside_file.to_string_lossy().as_ref())
    );

    // 工作区内文件：同时提供相对路径和文件树定位。
    let inside_target = Target::File {
        path: inside_file.clone(),
        line: Some(1),
        col: Some(1),
    };
    app.open_context_menu(
        MenuTarget::Terminal(id, None, Some(inside_target)),
        (0.0, 0.0),
    );
    let cmds = menu_commands(&app);
    assert!(cmds.contains(&(MenuCommand::CopyRelativePath, true)));
    assert!(cmds.contains(&(MenuCommand::RevealInTree, true)));
    assert!(cmds.contains(&(MenuCommand::Reveal, true)));

    // URL 链接：提供打开链接和复制链接地址。
    let url = "https://example.com/path".to_owned();
    app.open_context_menu(
        MenuTarget::Terminal(id, None, Some(Target::Url(url.clone()))),
        (0.0, 0.0),
    );
    let cmds = menu_commands(&app);
    assert!(cmds.contains(&(MenuCommand::OpenLink, true)));
    assert!(cmds.contains(&(MenuCommand::CopyLinkUrl, true)));
    app.run_menu_command(MenuCommand::CopyLinkUrl);
    assert_eq!(app.clipboard_text().as_deref(), Some(url.as_str()));

    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn terminal_recent_dirs_filters_sends_cd_and_skips_running_programs() {
    use winc_pty::protocol::{Block, Event, FromHelper, Modes, ToHelper};

    let dir = sample_folder("terminal-recent-dirs");
    let sub_a = dir.join("crates/winc-app");
    let sub_b = dir.join("docs/my notes");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&sub_b).unwrap();

    let mut app = app_with(&dir.join("short.rs"), false);
    app.config.terminal_enabled = Some(true);
    let log = app.attach_recording_helper(&dir);
    app.new_terminal_tab();
    app.relayout();
    let id = app.terminal.tabs[0].id;

    // 模拟 shell 依次访问根目录、sub_a、sub_b，再回到根目录。
    for path in [&sub_a, &sub_b, &dir] {
        app.terminal_message(FromHelper::Event {
            tab: id,
            event: Event::Cwd(path.to_string_lossy().into_owned().into_bytes()),
        });
    }

    // 前台正在运行交互式程序（或备用屏）时拒绝打开并发送 cd。
    app.terminal.tabs[0].process = "vim".into();
    app.open_terminal_recent_dirs();
    assert!(!app.overlays.picker.open);
    app.terminal.tabs[0].process = "zsh".into();
    app.terminal.tabs[0].modes = Modes(Modes::ALT_SCREEN);
    app.open_terminal_recent_dirs();
    assert!(!app.overlays.picker.open);
    app.terminal.tabs[0].modes = Modes::default();

    // 正常打开：按最近顺序排列且排除当前目录。
    app.open_terminal_recent_dirs();
    assert!(app.overlays.picker.open);
    let list = app.overlays.picker.terminal_dirs().unwrap();
    assert_eq!(
        list.dirs,
        [
            sub_b.to_string_lossy().into_owned(),
            sub_a.to_string_lossy().into_owned()
        ]
    );
    shoot_if_asked(&mut app, "terminal_recent_dirs");

    // 模糊筛选命中 sub_a，确认时若突然有运行中的命令块则拒绝发送。
    app.overlays.picker.input.set_text("winc-app");
    app.terminal_dirs_refresh();
    assert_eq!(app.overlays.picker.hits.len(), 1);
    app.terminal.tabs[0].blocks.push(Block {
        id: 1,
        prompt: 0,
        command: 0,
        output: Some(0),
        end: None,
        exit: None,
        text: "sleep 10".into(),
        cwd: Vec::new(),
        duration: None,
    });
    app.terminal_dirs_accept();
    assert!(
        !app.sent_to_helper(&log)
            .iter()
            .any(|m| matches!(m, ToHelper::Input { .. }))
    );

    // 命令结束后若标签实例已变更（模拟关闭后复用同 id 的新标签），拒绝发送 cd。
    app.terminal.tabs[0].blocks.clear();
    app.open_terminal_recent_dirs();
    app.terminal.tabs[0].instance += 1;
    app.terminal_dirs_accept();
    assert!(
        !app.sent_to_helper(&log)
            .iter()
            .any(|m| matches!(m, ToHelper::Input { .. }))
    );

    // 正常打开并确认：发送带引号的 cd 命令并恢复终端焦点。
    app.open_terminal_recent_dirs();
    app.overlays.picker.input.set_text("notes");
    app.terminal_dirs_refresh();
    // 名称命中排在首位（路径中也可能包含模糊子序列匹配）。
    let first = app.overlays.picker.hits[0];
    assert_eq!(
        app.overlays.picker.terminal_dirs().unwrap().dirs[first],
        sub_b.to_string_lossy().as_ref()
    );
    app.terminal_dirs_accept();
    assert_eq!(app.focus, Focus::Terminal);
    let sent = app
        .sent_to_helper(&log)
        .into_iter()
        .rev()
        .find_map(|m| match m {
            ToHelper::Input { bytes, .. } => Some(String::from_utf8_lossy(&bytes).into_owned()),
            _ => None,
        })
        .expect("应该发送了 ToHelper::Input");
    assert!(sent.contains("cd -- "), "{sent:?}");
    assert!(sent.contains("my notes"), "{sent:?}");

    let _ = std::fs::remove_dir_all(&dir);
}
