//! 插件快捷键的 `when`：按当前文档与项目生效，不成立时交给下一个绑定和默认快捷键。

use crate::app::plugins::PluginKey;
use winc_keymap::{Stroke, parse_spec};

use super::*;

fn stroke(spec: &str) -> Stroke {
    parse_spec(spec).unwrap().0
}

#[test]
fn plugin_keys_that_type_text_are_refused() {
    let dir = search_folder("plugin-key-typing");
    let plugins = dir.join("plugins");
    let text = r#"{
        "id":"acme.keys","name":"Keys","version":"1.0.0","winc":">=0.2.0",
        "contributes":{"keybindings":[
            {"key":"a","snippet":"A"},{"key":"shift+space","snippet":"S"},
            {"key":"ctrl+alt+shift+f1 b","snippet":"B"}
        ]}
    }"#;
    manifest(&plugins, "keys", text);
    winc_backend::fs::write(dir.join("a.txt"), b"").unwrap();
    let mut app = app_with(&dir, false);
    app.open_path(&dir.join("a.txt"));
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert("acme.keys".into(), true);
    app.state.approve_plugin("acme.keys", "1.0.0", &[]);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(plugins, &[], || true))));
    app.close_settings();

    assert_eq!(app.plugin_key(stroke("a"), None), None);
    assert_eq!(app.plugin_key(stroke("shift+space"), None), None);
    assert_eq!(
        app.plugin_key(stroke("ctrl+alt+shift+f1"), None),
        Some(PluginKey::Chord)
    );
    let snippet = t!("completion-kind-snippet");
    let refused = |key: &str| {
        t!(
            "settings-plugin-typing-binding",
            key = key,
            command = snippet
        )
    };
    let problems = &app.settings.listed.plugin_details_page[0].problems;
    assert_eq!(problems, &[refused("a"), refused("shift+space")]);
    delete_for_test(&dir).unwrap();
}

/// 切换文件后归还不再生效的全屏键。在终端按组合键时，全屏键仍应执行第二段。
#[cfg(target_os = "macos")]
#[test]
fn native_menu_yields_only_to_active_plugin_bindings() {
    let dir = sample_folder("plugin-menu-keys");
    let plugins = dir.join("plugins");
    manifest(
        &plugins,
        "keys",
        r#"{
            "id":"acme.keys","name":"Keys","version":"1.0.0","winc":">=0.2.0",
            "contributes":{"keybindings":[
                {"key":"cmd+ctrl+f","snippet":"A","language":"rust","when":{"fileNames":["short.rs"]}},
                {"key":"cmd+ctrl+u cmd+ctrl+f","command":"newFile"}
            ]}
        }"#,
    );
    let mut app = app_with(&dir.join("short.rs"), false);
    let catalog = PluginCatalog::load(plugins, &[], || true);
    enable_catalog(&mut app, &["acme.keys"], Arc::new(catalog));

    let full = stroke("cmd+ctrl+f");
    let first = stroke("cmd+ctrl+u");
    let menu = |app: &App| app.plugin_menu_strokes(app.key_context(), app.pending_stroke());
    let keys = menu(&app);
    assert!(keys.contains(&full) && keys.contains(&first));

    app.open_path(&dir.join("a.txt"));
    assert!(!menu(&app).contains(&full));
    app.set_focus(Focus::Terminal);
    app.config.terminal_application_priority = Some(true);
    let count = app.editor.documents.len();
    assert!(app.on_shortcut(first));
    assert_eq!(menu(&app), [full]);
    assert!(app.on_shortcut(full));
    assert_eq!(app.editor.documents.len(), count + 1);
    delete_for_test(&dir).unwrap();
}
