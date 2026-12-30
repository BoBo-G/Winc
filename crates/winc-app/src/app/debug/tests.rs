use std::path::Path;
use std::sync::Arc;

use super::selection::FileDebugger;
use super::{App, launch_arguments};
use crate::app::plugins::PluginCatalog;
use winc_config::{Json, NO_TOOL, plugin::Permission};
use winc_editor::{Document, Editor};

fn source() -> App {
    let mut editor = Editor::default();
    let name = "main.py";
    let mut doc = Document::empty(editor.allocate_id());
    doc.path = Some(std::env::temp_dir().join(name));
    doc.set_language(name);
    editor.insert_document(doc);
    let mut app = App::for_test(editor, Default::default());
    app.config.terminal_enabled = Some(true);
    app.config.debug_enabled = Some(true);
    app
}

/// 使用所选插件的程序参数。所选类型不可用时不切换到其他插件。
#[test]
fn selecting_an_adapter_overrides_the_installed_default() {
    let dir = tempfile::tempdir().unwrap();
    let id = "acme.debug";
    let folder = dir.path().join(id);
    std::fs::create_dir(&folder).unwrap();
    let manifest = r#"{"id":"acme.debug","name":"Debug","version":"1.0.0","winc":">=0.2.0",
        "permissions":["process"],"contributes":{"debuggers":[
        {"type":"first","language":"python","command":"one","program":"${file}"},
        {"type":"second","language":"python","command":"two","program":"${fileDirname}"}
    ]}}"#;
    std::fs::write(folder.join("plugin.json"), manifest).unwrap();
    let catalog = PluginCatalog::load(dir.path().into(), &[], || true);
    let mut app = source();
    app.config.plugins_enabled = Some(true);
    app.config.plugins_active.insert(id.into(), true);
    app.state
        .approve_plugin(id, "1.0.0", &[Permission::Process]);
    app.receive_plugins(Some(Arc::new(catalog)));
    app.config
        .debug_languages
        .insert("python".into(), "second".into());
    let entry = app.debug_choices().pop().unwrap();
    assert_eq!(entry.config.adapter, "second");
    assert_eq!(
        entry.config.arguments["program"].as_str(),
        Some("${fileDirname}")
    );

    app.config
        .debug_languages
        .insert("python".into(), "absent".into());
    // 已选类型不存在或停用时，不能改用默认的适配器。
    assert!(app.debug_choices().is_empty());
    app.config
        .debug_languages
        .insert("python".into(), NO_TOOL.into());
    assert!(app.debug_choices().is_empty());
    app.config.debug_languages.remove("python");
    assert_eq!(app.debug_choices()[0].config.adapter, "first");
}

/// 只有本机命令时，编译型语言使用构建配置，脚本直接传入当前文件。远端不能用本机命令。
#[test]
fn custom_stdio_uses_the_host_and_language_of_the_file() {
    let mut app = source();
    app.config
        .debug_languages
        .insert("python".into(), "my-dap".into());
    app.config
        .debug_adapters
        .insert("my-dap".into(), "tool --dap".into());
    app.config
        .debug_adapters
        .insert("gdb".into(), "gdb -i dap".into());
    let root = std::env::temp_dir();
    app.config.debug_languages.insert("c".into(), "gdb".into());
    assert_eq!(app.file_debugger(&root, "c"), FileDebugger::Native("gdb"));
    // 旧的官方适配器命令覆盖仍需插件决定通信方式。
    app.config
        .debug_adapters
        .insert("go".into(), "dlv dap".into());
    assert!(app.resolve_debug_adapter(&root, "go").is_none());
    let target = winc_backend::Target::new("test-host").unwrap();
    let remote = winc_backend::virtual_path(&target, b"/project");
    assert_eq!(
        app.file_debugger(&remote, "c"),
        FileDebugger::Missing("gdb")
    );
    assert!(app.resolve_debug_adapter(&remote, "gdb").is_none());

    let mut entry = app.debug_choices().pop().unwrap();
    assert_eq!(entry.config.adapter, "my-dap");
    entry.target = app.editor.active().unwrap().path.clone();
    let adapter = app.resolve_debug_adapter(&entry.folder, "my-dap").unwrap();
    assert!(!adapter.declared.port);
    assert_eq!(app.custom_adapter(&entry).as_deref(), Some("tool --dap"));
    let launch = launch_arguments(&adapter, &entry, None).unwrap();
    let arguments = Json::parse(&launch).unwrap();
    let program = arguments.get("program").unwrap().as_str().unwrap();
    assert_eq!(Path::new(program), entry.target.as_deref().unwrap());

    // 项目配置的类型和经过确认的命令独立于当前语言的选择。
    entry.file = false;
    entry.config.command = Some("project --dap".into());
    app.debug.entries.push(entry.clone());
    app.config
        .debug_languages
        .insert("python".into(), NO_TOOL.into());
    assert_eq!(app.custom_adapter(&entry).as_deref(), Some("project --dap"));
    // 用户上次明确选择了当前文件，停用此语言后不能改为自动启动项目配置。
    app.debug.selected = Some((entry.folder.clone(), String::new()));
    assert_eq!(app.debug_choice(&app.debug_choices()), None);
    app.select_debug_entry(0);
    // 刷新配置后，已选项目项消失也不得误启动同名的其他目标。
    app.debug.entries[0].folder.push("different-project");
    app.start_loaded_debug(None, false);
    assert_eq!(app.debug_choice(&app.debug_choices()), None);
}
