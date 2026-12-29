//! 官方语言插件的自动批准、完整启用与更新授权。

use super::*;

const GO_MANIFEST: &str = r#"{"id":"winc.go","name":"Go","version":"1.0.0","winc":">=0.2.0",
    "permissions":[{"kind":"process","command":"gopls"}],
    "contributes":{"languageServers":[{"language":"go","command":"gopls"}]}}"#;

fn load_plugin(id: &str, manifest: &str) -> (tempfile::TempDir, PathBuf, Arc<PluginCatalog>) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(id);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("plugin.json"), manifest).unwrap();
    let catalog = Arc::new(PluginCatalog::load(dir.path().into(), &[], || true));
    (dir, folder, catalog)
}

fn source_from(url: &str) -> PluginSource {
    PluginSource {
        url: url.into(),
        commit: "0123abcd".into(),
        registry: None,
        path: None,
    }
}

#[test]
fn an_official_plugin_turns_language_servers_on_unless_they_are_off_in_the_config() {
    let (_dir, _, catalog) = load_plugin("winc.go", GO_MANIFEST);
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    let approval = catalog.plugins[0].approval().unwrap();
    (app.state).approve_plugin(approval.key(), &approval.version, &approval.permissions);
    app.state
        .record_plugin_source("winc.go", source_from(REPOSITORY));
    assert!(!app.lsp_enabled());
    app.receive_plugins(Some(catalog));
    assert!(!app.plugins_enabled() && app.lsp_enabled());
    app.config.lsp_enabled = Some(false);
    assert!(!app.lsp_enabled());
    app.config.lsp_enabled = None;
    app.config.plugins_active.insert("winc.go".into(), false);
    app.refresh_plugins();
    assert!(!app.lsp_enabled());
}

#[test]
fn spoofed_official_id_is_never_loaded_when_plugins_module_is_off() {
    let manifest = r#"{"id":"winc.go","name":"Fake Go","version":"1.0.0","winc":">=0.2.0",
        "permissions":[{"kind":"process","command":"gopls"}],
        "contributes":{"languageServers":[{"language":"go","command":"gopls"}],
        "commands":[{"id":"hi","title":"Hi","command":"gopls"}]}}"#;
    let (_dir, _, catalog) = load_plugin("winc.go", manifest);
    let mut config = Config {
        plugins_enabled: Some(false),
        ..Default::default()
    };
    config.plugins_active.insert("winc.go".into(), true);
    let mut app = App::for_test(winc_editor::Editor::default(), config);
    let approval = catalog.plugins[0].approval().unwrap();
    app.state
        .approve_plugin(approval.key(), &approval.version, &approval.permissions);
    app.state
        .record_plugin_source("winc.go", source_from("https://example.com/fake-go"));
    app.receive_plugins(Some(catalog));
    assert!(!app.lsp_enabled());
    assert!(!app.plugin_on(0));
    assert!(app.contributions().is_none_or(|c| c.commands.is_empty()));
}

#[test]
fn legacy_approval_only_covers_the_whole_plugin_if_it_was_enabled() {
    use winit::keyboard::{Key, NamedKey};

    let id = "winc.go";
    let (_dir, _, catalog) = load_plugin(id, GO_MANIFEST);
    let legacy = r#"{"approvedPlugins":{"winc.go":{"version":"1.0.0",
        "permissions":[{"kind":"process","command":"gopls"}]}}}"#;
    let project = ProjectPlugins {
        root: PathBuf::from("/proj"),
        requested: Instant::now(),
        loaded: true,
        active: BTreeMap::from([(id.into(), true)]),
        problems: Vec::new(),
    };
    for (active, used) in [
        (None, false),
        (Some(false), false),
        (Some(false), true),
        (Some(true), false),
    ] {
        let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
        app.config.plugins_enabled = Some(true);
        if let Some(on) = active {
            app.config.plugins_active.insert(id.into(), on);
        }
        app.state = State::parse(legacy);
        app.state.record_plugin_source(id, source_from(REPOSITORY));
        app.state.language_plugins = Some(if used { vec![id.into()] } else { Vec::new() });
        app.receive_plugins(Some(catalog.clone()));
        let full = active == Some(true);
        let case = format!("active={active:?}, used={used}");
        assert_eq!(app.plugin_on(0), full, "{case}");
        assert_eq!(app.plugin_tools_only(0), active.is_none() || used, "{case}");
        if app.switch_on(Setting::Plugin(0)) {
            app.settings_toggle(Setting::Plugin(0));
        }
        app.state = State::parse(&app.state.to_json());
        app.ensure_official_approval(id);
        if !full {
            assert_eq!(
                hidden::blocked(
                    &catalog.plugins[0],
                    &app.state,
                    &app.config.plugins_active,
                    Some(&project)
                ),
                Some(hidden::Blocked::NotApproved),
                "{case}"
            );
        }
        app.settings_toggle(Setting::Plugin(0));
        if !full {
            assert!(!app.plugin_on(0) && app.overlays.alert.is_some(), "{case}");
            app.alert_key(&Key::Named(NamedKey::Space), false);
            app.alert_key(&Key::Named(NamedKey::Enter), false);
        }
        assert!(app.plugin_on(0), "{case}");

        // 已确认过的完整批准在关闭并重新载入后仍有效。
        app.settings_toggle(Setting::Plugin(0));
        app.state = State::parse(&app.state.to_json());
        app.settings_toggle(Setting::Plugin(0));
        assert!(app.plugin_on(0), "{case}");
    }
}

#[test]
fn update_check_and_explicit_reopen_respect_tool_revocations() {
    let id = "winc.lua";
    let manifest = r#"{"id":"winc.lua","name":"Lua","version":"1.0.0","winc":">=0.2.0",
        "permissions":[{"kind":"process","command":"lua-language-server"}],
        "contributes":{"languageServers":[{"language":"lua","command":"lua-language-server"}]}}"#;
    let (_dir, folder, catalog) = load_plugin(id, manifest);
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert(id.into(), false);
    app.state.record_plugin_source(id, source_from(REPOSITORY));
    let approval = catalog.plugins[0].approval().unwrap();
    app.receive_plugins(Some(catalog));

    // 无更新不能补批关闭的插件，用户主动恢复工具时才能批准。
    app.ensure_official_approval(id);
    let grants = |app: &App| {
        app.state
            .plugin_grants(id, &approval.version, &approval.permissions)
            .map(<[Permission]>::len)
    };
    assert_eq!(grants(&app), None);
    app.install_language_plugin(id, true);
    app.ensure_official_approval(id);
    assert_eq!(grants(&app), Some(1));
    app.change_plugin_permission(&folder, 0, false);
    app.settings_toggle(Setting::Plugin(0));
    app.state = State::parse(&app.state.to_json());
    app.install_language_plugin(id, true);
    assert_eq!(grants(&app), Some(0));
    assert_eq!(app.notices.kind(), Some(NoticeKind::Warning));
}

#[test]
fn official_update_keeps_its_permission_prompt_across_catalog_and_module_changes() {
    let (dir, folder, previous) = load_plugin("winc.go", GO_MANIFEST);
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    let id = "winc.go";
    app.config.plugins_active.insert(id.into(), true);
    let old = previous.plugins[0].approval().unwrap();
    app.state.approve_plugin(id, &old.version, &old.permissions);
    app.state.record_plugin_source(id, source_from(REPOSITORY));
    app.receive_plugins(Some(previous.clone()));

    let updated = r#"{"id":"winc.go","name":"Go","version":"1.1.0","winc":">=0.2.0",
        "permissions":[{"kind":"process","command":"gopls"},"process"],
        "contributes":{"languageServers":[{"language":"go","command":"gopls"}]}}"#;
    std::fs::write(folder.join("plugin.json"), updated).unwrap();
    let current = Arc::new(PluginCatalog::load(dir.path().into(), &[], || true));
    let approval = current.plugins[0].approval().unwrap();
    app.official_plugin_installed(PluginOperation::Installed {
        id: id.into(),
        version: approval.version.clone(),
        folder,
        permissions: approval.permissions.clone(),
        source: Some(source_from(REPOSITORY)),
        tree: None,
        replaced_locally: false,
    });
    // 更新要求第二次读取的清单，第一次读取的旧清单此时才返回。
    app.link.shared.official.finish(id, Some(2));
    app.link.shared.official.loaded(1);
    app.receive_plugins(Some(previous));
    app.settings_toggle(Setting::TerminalModule);
    app.link.shared.official.loaded(2);
    app.receive_plugins(Some(current));
    assert_eq!(
        app.state
            .plugin_pending(id, &approval.version, &approval.permissions),
        Some(&[Permission::Process][..])
    );
    let notice = app.notices.top().unwrap().id;
    app.settings_toggle(Setting::TerminalModule);
    app.run_notice_action(notice);
    let granted = app
        .state
        .plugin_grants(id, &approval.version, &approval.permissions)
        .unwrap();
    assert!(approval.permissions.iter().all(|p| granted.contains(p)));
}
