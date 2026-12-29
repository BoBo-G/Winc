use super::*;

fn activation_app() -> App {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.config.plugins_enabled = Some(true);
    app.config
        .plugins_active
        .insert("test.activation".into(), true);
    app
}

fn catalog(root: &Path, manifest: &str) -> Arc<PluginCatalog> {
    let folder = root.join("test.activation");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("plugin.json"), manifest).unwrap();
    Arc::new(PluginCatalog::load(root.to_path_buf(), &[], || true))
}

#[test]
fn a_declarative_grant_does_not_activate_a_new_main_process() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = activation_app();
    let old = r#"{"id":"test.activation","name":"Fixture","version":"1.0.0","winc":">=0.2.0","permissions":[{"kind":"process","command":"fixture-tool"}]}"#;
    app.state.approve_plugin(
        "test.activation",
        "1.0.0",
        &[Permission::Program("fixture-tool".into())],
    );
    app.receive_plugins(Some(catalog(dir.path(), old)));
    assert!(app.plugin_on(0));
    let next = format!(
        r#"{},"main":{{"command":"fixture-tool","documents":["rust"]}}}}"#,
        old.strip_suffix('}').unwrap()
    );
    let loaded = catalog(dir.path(), &next);
    app.receive_plugins(Some(loaded.clone()));
    assert!(app.plugins.as_ref().unwrap().active.code.is_empty());

    let approval = loaded.plugins[0].approval().unwrap();
    app.state
        .approve_plugin(approval.key(), &approval.version, &approval.permissions);
    app.receive_plugins(Some(loaded));
    assert!(app.plugins.as_ref().unwrap().active.code["test.activation"].follows("rust", None));
}

#[test]
fn changing_a_file_or_preview_rule_requires_new_activation_consent() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = activation_app();
    let source = r#"{
      "id":"test.activation","name":"Fixture","version":"1.0.0","winc":">=0.2.0",
      "permissions":[{"kind":"process","command":"fixture-tool"}],
      "main":{"command":"fixture-tool"},
      "contributes":{"pages":[
        {"id":"file","title":"File","opens":["*.txt"]},
        {"id":"preview","title":"Preview","where":"preview","preview":{"languages":["rust"]}}
      ]}
    }"#;
    let catalog_before = catalog(dir.path(), source);
    let approval = catalog_before.plugins[0].approval().unwrap();
    app.state
        .approve_plugin(approval.key(), &approval.version, &approval.permissions);
    app.receive_plugins(Some(catalog_before));
    assert!(app.file_page_for(&dir.path().join("sample.txt")).is_some());
    assert_eq!(app.plugins.as_ref().unwrap().active.previews.len(), 1);
    for (prior, next) in [("*.txt", "*.rs"), ("\"rust\"", "\"python\"")] {
        app.receive_plugins(Some(catalog(dir.path(), &source.replace(prior, next))));
        assert!(!app.plugin_on(0));
        assert!(app.file_page_for(&dir.path().join("sample.rs")).is_none());
        assert!(app.plugins.as_ref().unwrap().active.previews.is_empty());
    }
}
