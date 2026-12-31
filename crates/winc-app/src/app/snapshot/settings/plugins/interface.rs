//! 插件菜单和栏按钮的呈现及操作。

use super::*;
use crate::app::input::context_menu::{MenuEntry, MenuTarget};

/// 项目菜单中的插件项在「关闭目录」之前单独成组，条件按项目根目录判断，命令的目标是项目根目录。
#[test]
fn plugin_project_menu_items_target_the_project_root() {
    let dir = sample_folder("plugin-project-menu");
    let plugins = dir.join("plugins");
    manifest(
        &plugins,
        "project",
        r#"{
            "id":"project","name":"Project","version":"1.0.0","winc":">=0.2.0",
            "permissions":["process"],
            "contributes":{
                "commands":[{"id":"publish","title":"Publish","command":"tool",
                             "args":["${project:root}"],"in":"background"}],
                "menus":[{"command":"project.publish","where":["project"],
                          "when":{"projectFiles":[".git"]}}]
            }
        }"#,
    );
    let mut app = blank_app(false);
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert("project".into(), true);
    app.state.approve_plugin(
        "project",
        "1.0.0",
        &[winc_config::plugin::Permission::Process],
    );
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(plugins, &[], || true))));
    let plugin_entries = |app: &mut App| {
        app.open_context_menu(MenuTarget::Project, (10.0, 10.0));
        let entries = app.overlays.context_menu.as_ref().unwrap().entries.clone();
        let at = entries.iter().position(|entry| {
            matches!(
                entry,
                MenuEntry::Item(MenuCommand::PluginContribution(_), true)
            )
        });
        (entries, at)
    };
    // 没有打开目录时没有插件一组。
    assert_eq!(plugin_entries(&mut app).1, None);

    app.open_folder_now(&dir);
    assert_eq!(plugin_entries(&mut app).1, None);
    let marker = dir.join(".git");
    winc_backend::fs::create_dir_all(&marker).unwrap();
    app.apply_changes(winc_editor::Changes {
        paths: vec![marker],
        ..Default::default()
    });
    let (entries, at) = plugin_entries(&mut app);
    let at = at.unwrap();
    assert_eq!(entries[at - 1], MenuEntry::Separator);
    assert_eq!(entries[at + 1], MenuEntry::Separator);
    assert_eq!(
        entries[at + 2],
        MenuEntry::Item(MenuCommand::CloseFolder, true)
    );
    let MenuEntry::Item(command, _) = entries[at] else {
        unreachable!()
    };
    assert_eq!(app.menu_label(command).title, "Publish");

    app.run_menu_command(command);
    let run = &app.plugin_runtime.command_runs.background[0];
    assert_eq!(run.entry.config.args, [dir.to_string_lossy()]);
    delete_for_test(&dir).unwrap();
}

/// `where: "gitCommit"` 按钮在无仓库时隐藏，有仓库时（即使无文档标签）显示在提交卡片底行；
/// 点击会带上 `${git:repository}` 上下文，且 `main:` 按钮会记下用户操作以便插件调用
/// `winc/setCommitMessage` 回填提交信息。
#[test]
fn git_commit_plugin_button_shows_without_document_and_passes_repository() {
    use winc_config::plugin::ButtonLocation;

    let dir = sample_folder("plugin-git-commit-button");
    let plugins = dir.join("plugins");
    let text = r#"{
        "id":"emoji","name":"Emoji","version":"1.0.0","winc":">=0.2.0",
        "permissions":["process"],
        "main":{"command":"fixture-tool"},
        "contributes":{
            "commands":[{"id":"pick","title":"Pick","command":"fixture-tool",
                         "args":["${git:repository}"],"in":"background"}],
            "buttons":[
                {"command":"emoji.pick","where":"gitCommit","title":"Emoji",
                 "icon":"winc:run"},
                {"command":"main:emoji.compose","where":"gitCommit","title":"Compose",
                 "icon":"winc:run"}
            ]
        }
    }"#;
    manifest(&plugins, "emoji", text);
    let permissions = winc_config::plugin::Plugin::parse(text, "0.4.0")
        .unwrap()
        .permissions;
    let mut app = blank_app(false);
    app.config.git_enabled = Some(true);
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert("emoji".into(), true);
    app.state.approve_plugin("emoji", "1.0.0", &permissions);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(plugins, &[], || true))));
    app.open_folder_now(&dir);
    paint(&mut app);

    // 没有 Git 仓库时按钮不显示。
    assert!(
        app.visible_plugin_buttons(ButtonLocation::GitCommit)
            .is_empty()
    );
    assert!(app.hits.plugin_git_commit.is_empty());

    // 切到有仓库且显示提交卡片的状态（不打开任何文档标签），按钮出现在提交卡片底行。
    app.git.root = Some(dir.clone());
    app.git.status = Some(winc_editor::git::Status::default());
    app.git.commit.amend = true;
    app.git.problem = None;
    app.set_sidebar(true);
    app.set_sidebar_view(winc_layout::SidebarView::Commit);
    paint(&mut app);

    assert_eq!(
        app.visible_plugin_buttons(ButtonLocation::GitCommit).len(),
        2
    );
    let find_button = |app: &App, target_index: usize| {
        let &(rect, index) = app
            .hits
            .plugin_git_commit
            .iter()
            .find(|&&(_, idx)| idx == target_index)
            .expect("gitCommit plugin button should be painted");
        let id = app
            .bar_button_at(rect.x + 2.0, rect.y + 2.0)
            .expect("hit test should find gitCommit button");
        assert_eq!(
            id,
            crate::app::BarButtonId::Plugin(ButtonLocation::GitCommit, index)
        );
        id
    };

    let cmd_id = find_button(&app, 0);
    app.click_bar_button(cmd_id);
    let run = &app.plugin_runtime.command_runs.background[0];
    assert_eq!(run.entry.config.args, [dir.to_string_lossy()]);

    // 点击 `main:` 按钮会授予用户操作窗口，使 `winc/setCommitMessage` 回填成功。
    app.code_fake_start("emoji", "fixture-tool");
    let main_id = find_button(&app, 1);
    app.click_bar_button(main_id);
    let msg = winc_config::Json::object([
        ("jsonrpc", winc_config::Json::String("2.0".into())),
        ("id", winc_config::Json::Number(1.0)),
        (
            "method",
            winc_config::Json::String("winc/setCommitMessage".into()),
        ),
        (
            "params",
            winc_config::Json::object([(
                "message",
                winc_config::Json::String("feat: from plugin".into()),
            )]),
        ),
    ])
    .compact();
    app.code_message("emoji", &msg);
    assert_eq!(app.git.commit.message.text(), "feat: from plugin");

    let _ = delete_for_test(&dir);
}
