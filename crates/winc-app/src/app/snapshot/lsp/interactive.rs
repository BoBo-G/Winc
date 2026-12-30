//! 交互请求通过真实管道的应用测试。

use winc_editor::Command;

use super::*;

/// 等到语言服务器完成初始化和文档登记。
pub(super) fn ready(name: &str) -> (App, PathBuf, PathBuf) {
    let (app, dir, key, trace) = server_app(name, false);
    (attach(app, key), dir, trace)
}

/// 启动服务器，等到文档登记后把光标放在 `main` 之后。
pub(super) fn attach(mut app: App, key: ServerKey) -> App {
    app.enable_lsp(key);
    wait_for(&mut app, |app| app.editor.active().unwrap().lsp_attached());
    app.jump_to(0, 7, 0);
    paint(&mut app);
    app
}

/// 返回服务器收到的 `method` 请求数。
pub(super) fn count(trace: &Path, method: &str) -> usize {
    methods(trace).iter().filter(|m| *m == method).count()
}

/// 比较的文件均未单独打开。首次导航就应把请求发给对应侧的文档。
#[test]
fn diff_navigation_uses_the_selected_file_without_a_tab() {
    use winc_editor::diff_view::{LEFT, RIGHT};

    let (mut app, dir, trace) = ready("lsp-diff-navigation");
    let left = dir.join("src/main.rs");
    let right = dir.join("other.rs");
    std::fs::write(&right, "fn other() {}\n").unwrap();
    app.compare_files(&left, &right);

    let check = |app: &mut App, method: &str, file: &Path| {
        let uri = winc_lsp::file_uri(file).unwrap();
        wait_for(app, |_| {
            let frames = std::fs::read_to_string(&trace).unwrap();
            let mut sent = frames
                .lines()
                .filter_map(winc_config::Json::parse)
                .filter(|frame| {
                    frame.get("method").and_then(winc_config::Json::as_str) == Some(method)
                });
            let Some(request) = sent.next() else {
                return false;
            };
            assert_eq!(document_uri(&request), Some(uri.as_str()));
            assert!(sent.next().is_none());
            true
        });
    };
    app.diff_select(LEFT, (0, 4), 0);
    app.go_to_definition();
    check(&mut app, "textDocument/definition", &left);

    app.diff_select(RIGHT, (0, 4), 0);
    app.find_references();
    check(&mut app, "textDocument/references", &right);
    finish_server_fixture(app, dir);
}

/// 保持快速打开和输入不变，重启时清掉旧符号，新进程就绪后自动补查。
#[test]
fn workspace_symbols_follow_a_restarted_server() {
    let (app, dir, key, trace) = server_app("lsp-symbols-restart", false);
    let mut app = attach(app, key.clone());
    app.open_picker();
    app.overlays.picker.input.set_text("#main");
    app.picker_refresh();
    app.lsp_feature_tick(Instant::now());
    wait_for(&mut app, |app| app.workspace_symbol_row(0).is_some());
    app.stop_lsp(&key, true);
    assert!(app.overlays.picker.hits.is_empty());
    wait_for(&mut app, |app| {
        starts(&trace) == 2 && app.editor.active().unwrap().lsp_attached()
    });
    app.lsp_feature_tick(Instant::now());
    wait_for(&mut app, |app| app.workspace_symbol_row(0).is_some());
    assert_eq!(count(&trace, "workspace/symbol"), 2);
    finish_server_fixture(app, dir);
}

/// 确认不带版本的工作区编辑在文档有尚未发送的修改时被拒绝，并向服务器报告失败。
#[test]
fn lsp_unversioned_workspace_edit_requires_synced_document() {
    let (mut app, dir, trace) = ready("lsp-stale-edit");
    show_actions(&mut app);
    app.run_menu_command(MenuCommand::LspApplyAction(0));
    wait_for(&mut app, |_| {
        methods(&trace)
            .iter()
            .any(|method| method == "workspace/executeCommand")
    });
    // 服务器在 0.5 秒后发出编辑；此前插入的内容尚未发送，编辑的范围依据的是旧文本。
    app.jump_to(0, 0, 0);
    app.run(Command::Insert("x".into()));
    std::thread::sleep(Duration::from_secs(1));
    wait_for(&mut app, |_| {
        std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .contains(r#""id":"apply-1","result":{"applied":false"#)
    });
    assert!(text(&app).starts_with("xfn main("));
    finish_server_fixture(app, dir);
}

/// 未配置外部工具时，保存（含后台非激活标签）依次通过语言服务器执行 `source.fixAll` 与格式化；
/// 显式配置外部命令后则让位于外部命令。
#[test]
fn save_reuses_lsp_for_fix_all_and_formatting_when_unconfigured() {
    let (mut app, dir, trace) = ready("lsp-fixall-save");
    let file = dir.join("short.rs");
    app.config.fix_on_save = Some(true);
    app.config.format_on_save = Some(true);

    // 1. 当前标签保存：依次走 `source.fixAll`（含 `codeAction/resolve`）→ `didChange` → `formatting` → 落盘。
    app.save_active();
    app.wait_formatting();
    app.wait_formatting();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn pretty_main() {\n    eprint!(\"hello\");\n}\n"
    );
    assert!(!app.editor.active().unwrap().is_dirty());
    assert_eq!(count(&trace, "textDocument/codeAction"), 1);
    assert_eq!(count(&trace, "codeAction/resolve"), 1);
    assert_eq!(count(&trace, "textDocument/formatting"), 1);

    // 2. 修改 `short.rs` 后切到其他标签再触发「全部保存」：后台非激活标签也能通过 LSP 正常格式化并落盘，且不污染当前活动标签。
    app.config.fix_on_save = Some(false);
    let other = dir.join("a.txt");
    let other_before = std::fs::read_to_string(&other).unwrap();
    std::fs::write(&file, "fn main() {\n    println!(\"bg\");\n}\n").unwrap();
    let short_id = app.editor.active().unwrap().id;
    let _ = app.editor.document_mut(short_id).unwrap().sync_with_disk();
    let end = app.editor.document(short_id).unwrap().text().end_pos();
    app.select(end, end);
    app.run(Command::Insert("// tail\n".into()));
    app.open_path(&other);
    app.run_action(winc_keymap::Action::SaveAll);
    app.wait_formatting();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn pretty_main() {\n    println!(\"bg\");\n}\n// tail\n"
    );
    assert_eq!(text(&app), other_before);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), other_before);
    assert_eq!(count(&trace, "textDocument/formatting"), 2);

    // 3. 显式配置了外部格式化命令后，不再走 LSP `textDocument/formatting`。
    let tool = dir.join("ext-fmt");
    winc_backend::testing::write_script(&tool, "#!/bin/sh\ncat\n");
    app.config
        .format_commands
        .insert("rust".into(), format!("'{}'", tool.display()));
    app.open_path(&file);
    app.jump_to(0, 0, 0);
    app.run(Command::Insert("// ext\n".into()));
    app.save_active();
    app.wait_formatting();
    assert_eq!(count(&trace, "textDocument/formatting"), 2);

    // 4. `codeAction/resolve` 返回 `disabled` 且同时附带 `edit` 时，保存应跳过该编辑、保留原文。
    let disabled = dir.join("disabled.rs");
    let before = "fn main() {\n    println!(\"keep\");\n}\n";
    std::fs::write(&disabled, before).unwrap();
    app.config.fix_on_save = Some(true);
    app.config.format_on_save = Some(false);
    app.open_path(&disabled);
    wait_for(&mut app, |app| app.editor.active().unwrap().lsp_attached());
    app.save_active();
    app.wait_formatting();
    assert_eq!(std::fs::read_to_string(&disabled).unwrap(), before);
    assert_eq!(count(&trace, "codeAction/resolve"), 2);

    // 关闭期间代码操作先于改名结果返回，仍应等路径更新后只写入新文件。
    app.config.auto_save = Some(winc_config::AutoSave::AfterDelay);
    app.config.code_actions_on_save.global.insert(
        "source.fixAll".into(),
        winc_config::CodeActionOnSave::Always,
    );
    let id = app.editor.active().unwrap().id;
    app.jump_to(0, 0, 0);
    app.run(Command::Insert("// keep\n".into()));
    app.close_tabs(vec![id]);
    assert!(app.closing_pending() && app.closing.prompt.is_none());
    let renamed = dir.join("renamed.rs");
    app.stage_file_rename(&disabled, &renamed);
    app.wait_formatting();
    app.resume_page_close();
    assert!(app.closing_pending() && app.closing.prompt.is_none());
    app.poll_file_work();
    app.resume_page_close();
    assert!(app.editor.document(id).is_none());
    assert!(!disabled.exists());
    assert_eq!(
        std::fs::read_to_string(&renamed).unwrap(),
        format!("// keep\n{before}")
    );

    finish_server_fixture(app, dir);
}

const SAVE_COMMAND: &str = r#"{"lsp":{"servers":{"fake-ls":{"commandsOnSave":["sample.fix"]}}}}"#;

/// 手动接管自动保存时，先同步直接编辑，再执行授权命令，整组拒绝跨文件和过期编辑。
#[test]
fn manual_save_confines_authorized_commands_to_the_synced_document() {
    let (mut app, dir, trace) = ready("lsp-save-command");
    let file = dir.join("short.rs");
    let other = dir.join("a.txt");
    let untouched = std::fs::read(&other).unwrap();
    let explicit = winc_config::CodeActionOnSave::Explicit;
    app.config
        .code_actions_on_save
        .global
        .insert("source.organizeImports".into(), explicit);
    app.save_active();
    app.wait_formatting();
    assert_eq!(count(&trace, "textDocument/codeAction"), 1);
    assert_eq!(count(&trace, "workspace/executeCommand"), 0);

    let (project, problems) =
        winc_config::Config::parse_at(&dir.join(".winc/config.json"), SAVE_COMMAND, true);
    assert!(!problems.is_empty());
    assert!(
        project.unwrap().lsp_servers["fake-ls"]
            .commands_on_save
            .is_empty()
    );
    app.config.lsp_servers = winc_config::Config::parse(SAVE_COMMAND).0.lsp_servers;
    app.config.fix_on_save = Some(true);
    app.config.code_actions_on_save.global.insert(
        "source.fixAll".into(),
        winc_config::CodeActionOnSave::Always,
    );
    let id = app.editor.active().unwrap().id;
    assert!(app.start_auto_save_code_actions(id));
    app.save_active();
    app.wait_formatting();
    app.save_active(); // 整理导入尚未完成，不得从头执行修复。
    app.wait_formatting();
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "fn fixed() {\n    eprint!(\"hello\");\n}\n"
    );
    assert_eq!(std::fs::read(other).unwrap(), untouched);
    wait_for(&mut app, |_| {
        let log = std::fs::read_to_string(&trace).unwrap_or_default();
        log.contains(r#""id":"valid","result":{"applied":true"#)
    });
    let log = std::fs::read_to_string(&trace).unwrap();
    for id in ["cross", "stale"] {
        assert!(log.contains(&format!(r#""id":"{id}","result":{{"applied":false"#)));
    }
    assert_eq!(count(&trace, "workspace/executeCommand"), 2);
    assert!(
        log.find("textDocument/didChange").unwrap() < log.find("workspace/executeCommand").unwrap()
    );
    finish_server_fixture(app, dir);
}

/// 命令超时后不能部分应用下一组操作，也不能把旧进程的编辑交给新命令。
#[test]
fn timed_out_save_command_keeps_its_server_isolated_until_restart() {
    let (app, dir, key, trace) = server_app("lsp-save-command-busy", false);
    let mut app = attach(app, key.clone());
    let file = dir.join("short.rs");
    let before = std::fs::read_to_string(&file).unwrap();
    app.config.lsp_servers = winc_config::Config::parse(SAVE_COMMAND).0.lsp_servers;
    let explicit = winc_config::CodeActionOnSave::Explicit;
    app.config
        .code_actions_on_save
        .global
        .insert("source.organizeImports".into(), explicit);
    app.save_active();
    wait_for(&mut app, |_| count(&trace, "workspace/executeCommand") == 1);

    // 保存不再等待，服务器仍未确认取消。下一次保存收到的 edit + command 必须整组跳过。
    app.format_progress_tick(Instant::now() + TIMEOUT);
    let actions = &mut app.config.code_actions_on_save.global;
    actions.clear();
    actions.insert("source.fixAll".into(), explicit);
    app.save_active();
    app.wait_formatting();
    assert_eq!(count(&trace, "codeAction/resolve"), 1);
    assert_eq!(count(&trace, "workspace/executeCommand"), 1);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    assert_eq!(text(&app), before);

    assert_eq!(count(&trace, "$/cancelRequest"), 1);
    app.lsp_hub().borrow_mut().expire_save_command(&key);
    wait_for(&mut app, |app| {
        starts(&trace) == 2 && app.editor.active().unwrap().lsp_attached()
    });
    finish_server_fixture(app, dir);
}

/// 通过实际命令显示快速修复菜单。
pub(super) fn show_actions(app: &mut App) {
    app.show_lsp_actions();
    wait_for(app, |app| app.overlays.context_menu.is_some());
}

/// 返回当前测试文档的全文。
pub(super) fn text(app: &App) -> String {
    app.editor
        .active()
        .unwrap()
        .text()
        .rope()
        .unwrap()
        .to_string()
}
