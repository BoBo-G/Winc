//! 测试远端选择面板的目录导航、筛选和容器选择。

use super::*;
use crate::app::remote::path::typed_file;

/// 目录阶段的输入框显示当前目录（主目录之下写成 `~/…`）：其后的文字用来筛选，进入、回到
/// 上级、改写路径时随之更新。
#[test]
fn browse_input_keeps_the_folder_while_filtering_and_navigating() {
    let mut app = App::for_test(Default::default(), Default::default());
    let target = Target::new("picker-test").unwrap();
    app.show_remote_picker(Stage::Hosts, Purpose::Open);
    let list = app.overlays.picker.remote_mut().unwrap();
    for (dir, names) in [
        ("/", vec!["home"]),
        ("/home", vec!["me"]),
        ("/home/me", vec!["src"]),
        ("/home/me/src", vec![]),
    ] {
        list.listings.insert(
            (Some(target.clone()), dir.into()),
            Listing::Ready(Entries {
                folders: names.into_iter().map(String::from).collect(),
                files: Vec::new(),
            }),
        );
    }
    app.open_remote_browser(target, "/home/me".into());
    assert_eq!(app.overlays.picker.input.text(), "~/");
    app.edit_field(|field| field.insert("sr"));
    assert_eq!(app.overlays.picker.input.text(), "~/sr");
    let rows = &app.overlays.picker.remote().unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "src");
    assert!(app.remote_picker_message().is_none());

    let backspace = Key::Named(NamedKey::Backspace);
    assert!(!app.remote_picker_key(&backspace));
    app.remote_picker_accept();
    assert_eq!(app.overlays.picker.input.text(), "~/src/");
    // `⌫` 像普通输入框一样删字：删去末尾的 `/` 回到上级，按原目录名筛选。
    assert!(!app.remote_picker_key(&backspace));
    app.edit_field(|field| field.delete(crate::field::Unit::Char, false));
    assert_eq!(app.overlays.picker.input.text(), "~/src");
    let list = app.overlays.picker.remote().unwrap();
    assert!(matches!(&list.stage, Stage::Browse { dir, .. } if dir == "/home/me"));
    assert_eq!(list.rows.len(), 1);
    assert_eq!(list.rows[0].title, "src");

    // 整段改写成另一个路径：按新路径进入并筛选。
    app.edit_field(|field| {
        field.select_all();
        field.insert("/home/m")
    });
    assert_eq!(app.overlays.picker.input.text(), "/home/m");
    assert!(app.remote_picker_key(&Key::Named(NamedKey::Tab)));
    assert_eq!(app.overlays.picker.input.text(), "~/");
    // 删去 `~/` 的 `/`：主目录之上同样回到上级，按主目录的名字筛选。
    app.edit_field(|field| field.delete(crate::field::Unit::Char, false));
    assert_eq!(app.overlays.picker.input.text(), "/home/me");
    app.edit_field(|field| field.insert("/"));
    assert_eq!(app.overlays.picker.input.text(), "~/");
    app.edit_field(|field| field.insert("../../"));
    assert_eq!(app.overlays.picker.input.text(), "/");
    // 输入为空时 `⌫` 回到上级，根目录没有上级。
    app.overlays.picker.input.set_text("");
    assert!(app.remote_picker_key(&backspace));
    assert_eq!(app.overlays.picker.input.text(), "");
}

#[test]
fn folders_are_filtered_by_what_is_typed() {
    let names: Vec<String> = ["build", "Docs", ".git", "old-docs", "src"]
        .map(String::from)
        .into();
    assert_eq!(matching(&names, ""), ["build", "Docs", "old-docs", "src"]);
    // 以输入开头的在前，包含它的在后；不区分大小写。
    assert_eq!(matching(&names, "do"), ["Docs", "old-docs"]);
    assert_eq!(matching(&names, "D"), ["Docs", "build", "old-docs"]);
    // 以 `.` 开头的目录在输入 `.` 之后才列出。
    assert_eq!(matching(&names, "."), [".git"]);
    assert!(matching(&names, "zzz").is_empty());
}

#[test]
fn container_stage_filters_containers_and_navigates_back() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.show_remote_picker(Stage::Hosts, Purpose::Open);
    assert!(
        app.overlays
            .picker
            .remote()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.action == RowAction::Containers(None))
    );

    // 进入本机容器阶段并注入已读取的容器列表。
    app.show_remote_picker(Stage::Containers { host: None }, Purpose::Open);
    let ready = vec![
        winc_backend::remote::Container {
            id: "aaa111".to_owned(),
            name: "rust-dev".to_owned(),
            image: "rust:1.85".to_owned(),
            status: "Up 2 hours".to_owned(),
        },
        winc_backend::remote::Container {
            id: "bbb222".to_owned(),
            name: "pg-db".to_owned(),
            image: "postgres:16".to_owned(),
            status: "Up 1 day".to_owned(),
        },
    ];
    app.overlays
        .picker
        .remote_mut()
        .unwrap()
        .containers
        .insert(None, ContainerListing::Ready(ready));
    app.overlays.picker.input.set_text("postgres");
    app.remote_picker_refresh();
    let rows = &app.overlays.picker.remote().unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "pg-db");
    assert_eq!(
        rows[0].action,
        RowAction::Host(Target::docker("pg-db", None).unwrap())
    );

    // Esc 从本机容器返回主机阶段。
    assert!(app.remote_picker_back());
    assert!(matches!(
        app.overlays.picker.remote().unwrap().stage,
        Stage::Hosts
    ));
}

/// 存在 SSH 主机入口时，缺少 docker、空容器列表（含筛选主机）仍显示消息，并由 `picker_parts`
/// 预留独立底行。
#[test]
fn container_picker_reserves_message_row_alongside_ssh_hosts() {
    let mut app = App::for_test(
        Default::default(),
        winc_config::Config {
            remote_enabled: Some(true),
            ..Default::default()
        },
    );
    app.show_remote_picker(Stage::Containers { host: None }, Purpose::Open);

    // 模拟存在 SSH 主机行且本机 docker 命令不存在（NotFound）。
    let ssh_host = Target::new("devbox").unwrap();
    let ssh_row = || Row {
        title: t!("workspace-picker-remote-containers-on", host = "devbox"),
        detail: String::new(),
        icon: RowIcon::Host,
        removable: false,
        hint: None,
        action: RowAction::Containers(Some(ssh_host.clone())),
    };
    {
        let mut results = app
            .remote
            .listed
            .containers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        results.push((
            None,
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no docker",
            )),
        ));
    }
    app.poll_remote_listings();
    app.overlays.picker.remote_mut().unwrap().rows = vec![ssh_row()];
    app.overlays.picker.hits = vec![0];
    assert_eq!(
        app.remote_picker_message(),
        Some(t!(
            "workspace-picker-remote-failed",
            error = t!("workspace-picker-remote-no-docker")
        ))
    );

    let card = cpui_render::Rect::new(0.0, 0.0, 560.0, 120.0);
    let base = winc_layout::PickerParts::new(card);
    let with_msg = crate::app::workspace::picker::picker_parts(&app, card);
    assert_eq!(with_msg.list.h, base.list.h - crate::app::PICKER_ROW);

    // 本机无运行中容器时，即使输入筛选 SSH 主机，仍应提示「无运行中的容器」。
    app.overlays
        .picker
        .remote_mut()
        .unwrap()
        .containers
        .insert(None, ContainerListing::Ready(Vec::new()));
    app.overlays.picker.input.set_text("devbox");
    assert_eq!(
        app.remote_picker_message(),
        Some(t!("workspace-picker-remote-no-containers").to_owned())
    );

    // 存在容器但均不匹配当前筛选时，提示「无匹配的容器」。
    app.overlays.picker.remote_mut().unwrap().containers.insert(
        None,
        ContainerListing::Ready(vec![remote::Container {
            id: "aaa111".to_owned(),
            name: "web".to_owned(),
            image: "nginx".to_owned(),
            status: "Up".to_owned(),
        }]),
    );
    assert_eq!(
        app.remote_picker_message(),
        Some(t!("workspace-picker-remote-no-matching-containers").to_owned())
    );
}

#[test]
fn remote_typed_path_resolves_against_connected_host_and_displays_cleanly() {
    let target = Target::new("router").unwrap();
    let root = winc_backend::virtual_path(&target, b"/etc/config");

    let resolved = typed_file(&root, " /etc/dropbear/dropbear.conf ").unwrap();
    assert_eq!(
        resolved,
        winc_backend::virtual_path(&target, b"/etc/dropbear/dropbear.conf")
    );
    assert!(typed_file(&root, "dropbear.conf").is_none());
    assert!(typed_file(&root, "/etc/dropbear/").is_none());
    assert!(typed_file(&root, "/").is_none());
    assert!(typed_file(&root, "/etc/..").is_none());

    let mut index = winc_editor::FileIndex::default();
    let pos = index.outside(resolved.clone());
    assert_eq!(
        index.file(pos).map(|file| file.path),
        Some("router:/etc/dropbear/dropbear.conf")
    );
    assert_eq!(index.absolute(pos), Some(resolved));
}
