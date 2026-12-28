//! 安装时只接受索引固定的完整插件目录。

use super::*;

#[test]
fn registry_installs_only_the_selected_directory_and_rejects_changed_files() {
    use winc_editor::format::Cancel;
    use winc_preview::zip::write;

    let root = tempfile::tempdir().unwrap();
    let entry = &registry::parse_index(registry::SAMPLE.as_bytes())
        .unwrap()
        .entries[0];
    let prefix = format!("winc-zig-{}/plugins", entry.commit);
    let manifest = br#"{"manifestVersion":1,"type":"declarative","license":"MIT","id":"acme.zig","name":"Zig Tools","version":"1.0.0","winc":">=0.2.0"}"#;
    let zip = |readme: &[u8]| {
        let directory = format!("{prefix}/zig/");
        write(&[
            (&directory, b"", false),
            (&format!("{prefix}/zig/plugin.json"), manifest, false),
            (&format!("{prefix}/zig/README.md"), readme, false),
            (
                &format!("{prefix}/zig/README.zh-CN.md"),
                "说明".as_bytes(),
                false,
            ),
            (&format!("{prefix}/zig/LICENSE"), b"MIT", false),
            (&format!("{prefix}/nord/plugin.json"), b"unrelated", false),
        ])
        .unwrap()
    };
    let prepare = |bytes: &[u8]| registry::prepare(entry, root.path(), bytes, &Cancel::default());
    assert!(prepare(&zip(b"changed")).is_err());
    let prepared = prepare(&zip(b"Zig")).unwrap();
    install(prepared).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("acme.zig/README.md")).unwrap(),
        "Zig"
    );
    assert!(!fs::is_file(root.path().join("acme.zig/nord/plugin.json")));
}

fn stub_install(id: &str, old: Option<(PathBuf, Option<String>)>) -> InstallPlugin {
    InstallPlugin {
        source: PathBuf::new(),
        archive: None,
        root: PathBuf::new(),
        id: id.into(),
        name: id.into(),
        version: "2.0.0".into(),
        permissions: Vec::new(),
        old,
        git_source: None,
        git_tree: None,
        temp: None,
        changelog: None,
        updating: true,
        unchanged: false,
        binary: None,
        archive_sha256: None,
        risk_confirmed: false,
    }
}

#[test]
fn update_all_advances_past_plugin_blocked_by_dirty_pages() {
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    app.link.shared.record_other_dirty_plugin_page("acme.a");

    let mk = |id: &str| stub_install(id, Some((PathBuf::from("/tmp/old"), Some("1.0.0".into()))));
    app.set_update_confirming_for_test("acme.a", [mk("acme.b")]);
    assert_eq!(app.plugin_update_current_id(), Some("acme.a"));
    app.install_plugin(mk("acme.a"));

    assert_ne!(app.plugin_update_current_id(), Some("acme.a"));
    assert_eq!(app.plugin_update_pending_len(), 0);
    assert!(!app.plugin_update_all_running());
}

#[test]
fn code_plugin_prepare_checks_manifest_kind_bom_and_binary_repository() {
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use winc_config::{
        Json,
        plugin::{Arch, Platform},
    };
    use winc_editor::format::Cancel;
    use winc_preview::zip::write;

    let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let build = |id: &str, repository: &str, official: bool, kind: &str, manifest: &[u8]| {
        let mut files = BTreeMap::new();
        files.insert(
            "plugin.json".to_owned(),
            Json::String(format!("{:x}", Sha256::digest(manifest))),
        );
        let mut map = Json::Object(files).write(0);
        map.push('\n');
        let digest = format!("{:x}", Sha256::digest(map.as_bytes()));
        let (_, repo_name) = repository.split_once('/').unwrap();
        let index_json = format!(
            r#"{{
              "schemaVersion": 1,
              "plugins": [{{
                "id": "{id}",
                "kind": "{kind}", "status": "active",
                "version": "1.0.0",
                "names": {{"en-US": "Demo"}},
                "descriptions": {{"en-US": "Demo plugin"}},
                "source": {{"ownerId":"282221413","repositoryId":"1486748215","url":"https://github.com/{repository}","path":"plugins/demo","commit":"{commit}","committedAt":"2026-12-27T00:00:00Z","official":{official}}},
                "download": {{"type":"github-archive","url":"https://codeload.github.com/{repository}/zip/{commit}","filesSha256":"{digest}"}}
              }}]
            }}"#
        );
        let entry = registry::parse_index(index_json.as_bytes())
            .unwrap()
            .entries
            .remove(0);
        let prefix = format!("{repo_name}-{commit}/plugins/demo");
        let zip = write(&[
            (&format!("{prefix}/"), b"", false),
            (&format!("{prefix}/plugin.json"), manifest, false),
        ])
        .unwrap();
        (entry, zip)
    };

    let root = tempfile::tempdir().unwrap();
    let code_manifest = "\u{FEFF}{\"manifestVersion\":1,\"type\":\"code\",\"license\":\"MIT\",\"id\":\"winc.demo\",\"name\":\"Demo\",\"version\":\"1.0.0\",\"winc\":\">=0.2.0\",\"permissions\":[{\"kind\":\"process\",\"command\":\"demo\"}],\"main\":{\"command\":\"demo\"}}";
    let decl_manifest = r#"{"manifestVersion":1,"type":"declarative","license":"MIT","id":"winc.demo","name":"Demo","version":"1.0.0","winc":">=0.2.0"}"#;

    // 官方代码插件（含 UTF-8 BOM 清单）允许准备安装。
    let (entry, zip) = build(
        "winc.demo",
        "DEEIX-AI/winc-plugins",
        true,
        "code",
        code_manifest.as_bytes(),
    );
    let prepared = registry::prepare(&entry, root.path(), &zip, &Cancel::default()).unwrap();
    assert_eq!(prepared.id, "winc.demo");

    // 索引类型与清单类型/main 不一致时必须拒绝。
    let (entry, zip) = build(
        "winc.demo",
        "DEEIX-AI/winc-plugins",
        true,
        "code",
        decl_manifest.as_bytes(),
    );
    assert!(registry::prepare(&entry, root.path(), &zip, &Cancel::default()).is_err());
    let (entry, zip) = build(
        "winc.demo",
        "DEEIX-AI/winc-plugins",
        true,
        "declarative",
        code_manifest.as_bytes(),
    );
    assert!(registry::prepare(&entry, root.path(), &zip, &Cancel::default()).is_err());

    // 社区代码插件的预编译程序必须来自注册仓库的 GitHub Release，拒绝跨仓库、任意域名与路径穿越。
    let Some(arch) = Arch::local() else {
        return;
    };
    let target = format!("{}-{}", Platform::LOCAL.key(), arch.key());
    let community_manifest = |url: &str| {
        format!(
            r#"{{"manifestVersion":1,"type":"code","license":"MIT","id":"acme.demo","name":"Demo","version":"1.0.0","winc":">=0.2.0","permissions":[{{"kind":"process","command":"demo"}}],"main":{{"command":"demo","platforms":["{}"],"binaries":{{"{target}":{{"url":"{url}","sha256":"{}","size":12}}}}}}}}"#,
            Platform::LOCAL.key(),
            "a".repeat(64)
        )
    };
    let good_url = "https://github.com/Acme/winc-demo/releases/download/v1.0.0/demo.zip";
    let (entry, zip) = build(
        "acme.demo",
        "acme/winc-demo",
        false,
        "code",
        community_manifest(good_url).as_bytes(),
    );
    let prepared = registry::prepare(&entry, root.path(), &zip, &Cancel::default()).unwrap();
    assert_eq!(prepared.id, "acme.demo");
    assert_eq!(
        prepared.binary.as_ref().map(|b| b.url.as_str()),
        Some(good_url)
    );

    for bad_url in [
        "https://github.com/other/winc-demo/releases/download/v1.0.0/demo.zip",
        "https://evil.example/acme/winc-demo/releases/download/v1.0.0/demo.zip",
        "https://github.com/acme/winc-demo/releases/download/../../other/repo/releases/download/v1/demo.zip",
        "https://github.com/acme/winc-demo/releases/download/%2e%2e/demo.zip",
        "https://github.com/acme/winc-demo/releases/download/v1.0.0/demo.zip?token=1",
    ] {
        let (entry, zip) = build(
            "acme.demo",
            "acme/winc-demo",
            false,
            "code",
            community_manifest(bad_url).as_bytes(),
        );
        assert!(
            registry::prepare(&entry, root.path(), &zip, &Cancel::default()).is_err(),
            "should reject binary url: {bad_url}"
        );
    }
}

#[test]
fn settings_window_install_error_advances_only_when_queued_or_updating_all() {
    use winit::keyboard::{Key, NamedKey};

    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    app.window.settings_only = true;
    app.plugins = Some(Box::default());
    // 单独安装失败弹出提示框，按 Esc 关闭后不触发 PluginUpdateNext。
    app.plugins
        .as_mut()
        .unwrap()
        .updates
        .pending
        .push_back(stub_install("acme.next", None));
    assert!(app.plugin_install_failed(vec!["network error".into()], false));
    assert!(app.overlays.alert.is_some());
    assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));
    assert!(app.overlays.alert.is_none());
    assert_eq!(app.plugin_update_pending_len(), 1);

    // 批量安装仍有待处理项时，按 Esc 关闭提示框后继续推进队列。
    assert!(app.plugin_install_failed(vec!["one failed".into()], true));
    assert!(app.overlays.alert.is_some());
    assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));
    assert_eq!(app.plugin_update_pending_len(), 0);

    // 官方来源与第三方来源的开启确认文案区分。
    let official = PluginSource {
        url: official::REPOSITORY.into(),
        commit: "a".repeat(40),
        path: Some("plugins/demo".into()),
        registry: None,
    };
    let third_party = PluginSource {
        url: "https://github.com/acme/demo".into(),
        commit: "a".repeat(40),
        path: None,
        registry: None,
    };
    let official_detail = provides::consent_detail(true, Some(&official), (&[], &[]));
    let third_detail = provides::consent_detail(true, Some(&third_party), (&[], &[]));
    assert!(official_detail.starts_with(t!("settings-plugin-consent-official-body")));
    assert!(third_detail.starts_with(t!("settings-plugin-consent-body")));
}
