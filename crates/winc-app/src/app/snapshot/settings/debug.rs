//! 调试设置按语言更新，共用命令不能随语言一起删除。

use super::*;
use crate::app::input::context_menu::MenuCommand;

fn add_language(app: &mut App, id: &'static str) {
    click_part(app, SettingsPart::Action(Setting::AddDebugLanguage));
    let index = app
        .editor
        .languages()
        .iter()
        .position(|l| l.id == id)
        .unwrap();
    app.run_menu_command(MenuCommand::Language(index));
}

#[test]
fn removing_one_language_keeps_the_shared_adapter_for_other_languages() {
    let mut app = blank_app(false);
    app.window.settings_only = true;
    app.config.terminal_enabled = Some(true);
    app.config.debug_enabled = Some(true);
    app.open_settings_local(crate::winc::SettingsTarget::Page(SettingsPage::Debug));
    let dir = search_folder("debugger-by-language");
    let path = dir.join("config.json");
    app.store.config_path = Some(path.clone());
    add_language(&mut app, "c");
    let c = Setting::DebugLanguage("c");
    app.run_menu_command(MenuCommand::AddDebugAdapter);
    app.insert_field_text("gdb = gdb -i dap");
    app.settings_commit_field();
    add_language(&mut app, "cpp");
    app.run_menu_command(MenuCommand::Debugger(Some("gdb")));
    click_part(&mut app, SettingsPart::Field(c));
    app.run_menu_command(MenuCommand::ToolDisable);
    assert_eq!(app.config.debug_languages["c"], winc_config::NO_TOOL);
    click_part(&mut app, SettingsPart::Field(c));
    app.run_menu_command(MenuCommand::ToolRemove);
    let (saved, _) = Config::load_from(&path);
    assert!(!saved.debug_languages.contains_key("c"));
    assert_eq!(saved.debug_languages["cpp"], "gdb");
    assert_eq!(saved.debug_adapters["gdb"], "gdb -i dap");
    delete_for_test(&dir).unwrap();
}
