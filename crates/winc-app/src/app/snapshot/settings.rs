//! 设置浮层的测试：模态行为、键盘遍历、快捷键打开、分类列表的滚动、窗口位置的记录，以及开始页的
//! 首次设置。

mod ai_key;
// 格式化设置页的测试用 sh 脚本冒充格式化工具。
mod appearance;
mod debug;
mod plugins;
mod transfer;

use super::*;

#[test]
fn settings_stepper_rejects_a_decimal_paste_in_an_integer_field() {
    let mut app = blank_app(false);
    app.config.tab_width = Some(2);
    app.editor.tab_width = 2;
    app.open_settings_local(crate::winc::SettingsTarget::Setting(Setting::TabWidth));
    click_part(&mut app, SettingsPart::Field(Setting::TabWidth));
    let revision = app.store.config_rev;
    // 15 是合法的制表符长度，不能在粘贴时去掉小数点后误写。
    app.clipboard.copied = Some("1.5".into());
    app.paste();
    assert_eq!(app.focused_field().unwrap().text(), "2");
    assert!(matches!(app.settings.error, Some((Setting::TabWidth, _))));
    // 失焦回退后原值有效，既不保留草稿的感叹号，也不附带加一。
    click_part(&mut app, SettingsPart::Increase(Setting::TabWidth));
    assert!(app.settings.editing.is_none());
    assert!(app.settings.error.is_none());
    assert_eq!(app.config.tab_width, Some(2));
    assert_eq!(app.store.config_rev, revision);

    // 点击恢复时不先把草稿写入磁盘，运行中的宽度也要恢复。
    click_part(&mut app, SettingsPart::Field(Setting::TabWidth));
    app.insert_field_text("8");
    paint(&mut app);
    click_part(&mut app, SettingsPart::Reset(Setting::TabWidth));
    assert_eq!(app.store.config_rev, revision + 1);
    assert_eq!(app.config.tab_width, None);
    assert_eq!(app.editor.tab_width, Editor::DEFAULT_TAB_WIDTH);
}

/// 编辑过程中切换配置来源，不能把未提交的字体或开始编辑时的旧值写回。
#[test]
fn cancelling_a_font_draft_preserves_an_external_change() {
    let mut app = blank_app(false);
    app.open_settings();
    app.settings_start_editing(Setting::EditorFont);
    app.insert_field_text("draft");
    assert_eq!(app.config.editor_font, None);
    app.config.editor_font = Some("external".into());
    app.settings_cancel_field();
    assert_eq!(app.config.editor_font.as_deref(), Some("external"));
}

#[test]
fn changing_vim_case_options_affects_the_next_substitution() {
    let mut editor = Editor::default();
    editor.open_untitled_with("draft", "abc ABC foo FOO bar BAR");
    let mut app = App::for_test(editor, Config::default());
    app.focus = Focus::Editor;
    app.settings_toggle(Setting::VimMode);
    for (setting, command) in [
        (Setting::VimIgnoreCase, "s/ABC/1/g"),
        (Setting::VimSmartCase, "s/FOO/2/g"),
        (Setting::VimIgnoreCase, "s/bar/3/g"),
    ] {
        app.settings_toggle(setting);
        assert!(app.vim_press(winc_vim::Key::char(':')), "{command}");
        app.edit_field(|field| field.insert(command));
        app.submit_prompt();
    }
    assert_eq!(
        app.editor.active().unwrap().text().rope().unwrap(),
        "1 1 foo 2 3 BAR"
    );
}

#[cfg(windows)]
#[test]
fn standalone_settings_allows_native_resize_below_the_title_bar() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{HTBOTTOM, HTCLIENT, HTRIGHT};
    let mut app = blank_app(false);
    app.window.settings_only = true;
    app.window.controls = true;
    app.open_settings();
    let hit = app.window_hit_test();
    assert_eq!(hit.hit(799.0, 300.0, 800.0, 600.0, false), HTRIGHT);
    assert_eq!(hit.hit(400.0, 599.0, 800.0, 600.0, false), HTBOTTOM);
    assert_eq!(hit.hit(400.0, 599.0, 800.0, 600.0, true), HTCLIENT);
}

#[test]
fn settings_window_header_clears_window_controls() {
    let mut app = blank_app(false);
    app.config.plugins_enabled = Some(true);
    app.window.settings_only = true;
    app.window.controls = true;
    app.frame.renderer = Some(offscreen(&app, (860.0, 620.0), SCALE));
    app.set_window_controls(WindowControls::default());
    app.relayout();
    app.open_settings();
    app.settings_show_page(SettingsPage::Keys);
    let keys = app.keys_layout().header;
    shoot_if_asked(&mut app, "settings-window-keys");
    app.settings_show_page(SettingsPage::Plugins);
    shoot_if_asked(&mut app, "settings-window-plugins");
    let layout = app.settings_layout();
    let tools = layout.row(Setting::InstallPlugin).unwrap();
    let search = winc_layout::plugin_search_rect(tools);
    assert_eq!(app.window_control_rects().count(), 3);
    let items = [keys.search, keys.record, search, tools.control];
    let end = app.layout.controls.x - 8.0;
    assert!(
        items.iter().all(|r| r.w > 0.0 && r.right() <= end),
        "{items:?}, end = {end}"
    );
    assert!(keys.search.y >= layout.header.y && keys.search.bottom() <= layout.header.bottom());
    app.set_window_controls(WindowControls {
        left: WindowControl::ALL.to_vec(),
        right: Vec::new(),
    });
    let left_search = app.settings_layout().search;
    assert!(left_search.y >= app.layout.controls_left.bottom());
    assert!(left_search.w > 120.0);
}

#[test]
fn remote_settings_page_shows_global_defaults_and_host_overrides() {
    let mut app = blank_app(false);
    app.config.remote_enabled = Some(true);
    app.config.remote_server_dir = Some("~/.local/share/winc-server".into());
    app.config
        .remote_env
        .insert("HTTP_PROXY".into(), "http://127.0.0.1:7890".into());
    app.window.settings_only = true;
    app.frame.renderer = Some(offscreen(&app, (860.0, 680.0), SCALE));
    app.relayout();
    app.open_settings();
    app.settings_show_page(SettingsPage::Remote);

    let layout = app.settings_layout();
    assert!(layout.row(Setting::RemoteServerDir).is_some());
    assert!(layout.row(Setting::AddRemoteEnv).is_some());
    assert!(layout.row(Setting::HostServerDir).is_none());
    shoot_if_asked(&mut app, "settings-remote-global");

    app.settings.listed.remote_host = Some("prod");
    let layout = app.settings_layout();
    assert!(layout.row(Setting::HostServerDir).is_some());
    assert!(layout.row(Setting::AddHostEnv).is_some());
    shoot_if_asked(&mut app, "settings-remote-with-host");
}

#[test]
fn palette_shortcuts_outline_toggle_and_open_global_config() {
    use winc_keymap::Action;

    let dir = search_folder("keymap-commands-preview");
    let config_path = dir.join("config.json");
    let mut app = app_with(&dir, false);
    app.store.config_path = Some(config_path.clone());
    app.frame.renderer = Some(offscreen(&app, (980.0, 660.0), SCALE));
    app.relayout();

    // 1. ShowOutline 两次触发切换大纲显示与隐藏。
    assert!(!app.panels.outline.open);
    app.run_action(Action::ShowOutline);
    assert!(app.panels.outline.open);
    app.run_action(Action::ShowOutline);
    assert!(!app.panels.outline.open);

    // 2. 命令面板 `>` 显示右侧快捷键配置按钮，点击直达对应命令的快捷键录制。
    app.open_palette();
    app.overlays.picker.input.set_text(">折叠所有目录");
    app.palette_refresh();
    draw(&mut app);
    shoot_if_asked(&mut app, "palette-shortcuts-light");
    let hit = app.overlays.picker.hits[0];
    let part = crate::app::PickerPart::ConfigureShortcut(hit);
    assert!(app.hits.picker_parts.iter().any(|(_, p)| *p == part));
    app.press_picker_part(part);
    assert!(app.settings.open);
    assert_eq!(app.settings.selected.page(), SettingsPage::Keys);
    assert_eq!(
        app.settings.key_edit.as_ref().map(|e| e.row),
        Some(winc_keymap::RowId::Action(Action::CollapseAllFolders))
    );
    shoot_if_asked(&mut app, "settings-keys-jump-light");

    // 3. 设置 → 通用 中的「全局配置文件」按钮一键写出并打开 config.json。
    app.settings_show_page(SettingsPage::General);
    app.settings.scroll = app.settings_layout().max_scroll();
    shoot_if_asked(&mut app, "settings-general-config-light");
    app.run_action(Action::OpenConfigFile);
    assert!(!app.settings.open);
    assert!(config_path.exists());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(config_path.as_path())
    );

    // 4. 项目配置文件：不存在时创建 .winc/config.json 并打开，已存在时不覆写内容。
    let project_config = winc_config::project_config_path(&dir);
    assert!(!project_config.exists());
    assert!(app.run_action(Action::OpenProjectConfigFile));
    assert!(project_config.exists());
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(project_config.as_path())
    );
    let custom = "{\n  \"files\": {\"exclude\": [\"dist/**\"]}\n}\n";
    std::fs::write(&project_config, custom).unwrap();
    assert!(app.run_action(Action::OpenProjectConfigFile));
    assert_eq!(std::fs::read_to_string(&project_config).unwrap(), custom);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 从搜索结果打开配置，按未保存的文字定位键。新文件在手动保存时才创建，不覆盖后来出现的文件。
#[test]
fn settings_search_locates_config_keys_without_writing_files() {
    let dir = sample_folder("settings-config-key-jump");
    let path = dir.join("preferences/config.json");
    let mut app = app_with(&dir, false);
    app.store.config_path = Some(path.clone());
    app.run_editor_request(crate::winc::EditorRequest::OpenGlobalConfigKey("vim.keys"));
    assert!(!path.parent().unwrap().exists());
    app.run(Command::Insert("{}".into()));
    app.save_active();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");

    app.select(1, 1);
    app.run(Command::Insert(
        r#"/* 注释中的 "keys" */ "vim": {"keys": []}"#.into(),
    ));

    app.open_settings();
    app.settings.search.set_text("vim.keys");
    app.settings_search_changed();
    click_part(
        &mut app,
        SettingsPart::Action(Setting::ConfigKey("vim.keys")),
    );
    let doc = app.editor.active().unwrap();
    let rope = doc.text().rope().unwrap();
    assert_eq!(rope.slice(doc.selection.range()), r#""keys""#);
    assert_eq!(rope.char(doc.selection.to()), ':');
    assert!(doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");

    app.open_settings();
    app.settings.search.set_text("window.color");
    app.settings_search_changed();
    click_part(
        &mut app,
        SettingsPart::Action(Setting::ProjectConfigKey("window.color")),
    );
    let project = winc_config::project_config_path(&dir);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_ref(), Some(&project));
    assert!(doc.is_new_file() && !doc.is_dirty());
    assert!(!project.parent().unwrap().exists());
    let project_text = r##"{"window":{"color":"#3366cc"}}"##;
    app.run(Command::Insert(project_text.into()));
    app.save_active();
    assert_eq!(std::fs::read_to_string(&project).unwrap(), project_text);

    // 配置窗口在此标签打开后先写出了另一份全局配置。手动保存必须保留双方的修改。
    let other = dir.join("config.json");
    app.store.config_path = Some(other.clone());
    app.open_global_config_key("terminal.shells");
    app.run(Command::Insert("{}".into()));
    let external = r#"{"theme":"dark"}"#;
    std::fs::write(&other, external).unwrap();
    app.save_active();
    assert_eq!(std::fs::read_to_string(&other).unwrap(), external);
    let doc = app.editor.active().unwrap();
    assert!(doc.is_dirty() && doc.in_conflict());
    std::fs::remove_dir_all(dir).unwrap();
}

/// 关闭设置后记住上次停留的分类页与滚动位置，普通再打开及重启后恢复；
/// 明确入口跳转不被覆盖，搜索等临时状态不记入，模块关闭后安全回退到通用页（#2833）。
#[test]
fn settings_remembers_page_and_scroll_without_overriding_explicit_targets() {
    let dir = search_folder("settings-memory");
    let state_path = dir.join("state.json");
    let mut app = blank_app(false);
    app.store.state_path = Some(state_path.clone());
    app.config.git_enabled = Some(true);
    app.frame.renderer = Some(offscreen(&app, (860.0, 360.0), SCALE));
    app.relayout();

    // 1. 切到编辑器页并滚动后关闭，验证持久化并能在重启（重新加载 State）后恢复。
    app.open_settings_local(crate::winc::SettingsTarget::Default);
    app.settings_show_page(SettingsPage::Editor);
    app.settings.scroll = 140.0;
    app.settings.nav_scroll = 24.0;
    app.close_settings();
    winc_config::state_writer::flush();

    app.state = winc_config::State::load_from(&state_path);
    app.open_settings_local(crate::winc::SettingsTarget::Default);
    assert_eq!(app.settings.selected.page(), SettingsPage::Editor);
    assert!((app.settings.scroll - 140.0).abs() < 0.5);
    assert!((app.settings.nav_scroll - 24.0).abs() < 0.5);

    // 2. 明确入口仍跳到指定设置项，不被上次记忆覆盖。
    app.close_settings();
    app.open_settings_local(crate::winc::SettingsTarget::Setting(Setting::AutoSave));
    assert_eq!(app.settings.selected, Setting::AutoSave);
    assert_eq!(app.settings.selected.page(), SettingsPage::General);

    // 3. 在搜索状态下关闭不记住搜索词与搜索滚动，再次打开回到干净分类页。
    app.settings_show_page(SettingsPage::Markdown);
    app.settings.search.set_text("font");
    app.settings_search_changed();
    app.settings.scroll = 88.0;
    app.close_settings();
    app.open_settings_local(crate::winc::SettingsTarget::Default);
    assert_eq!(app.settings.selected.page(), SettingsPage::Markdown);
    assert_eq!(app.settings.search.text(), "");
    assert_eq!(app.settings.scroll, 0.0);

    // 4. 上次停留在 Git 页、随后关闭 Git 模块：再打开回退到通用页。
    app.settings_show_page(SettingsPage::Git);
    app.close_settings();
    app.config.git_enabled = Some(false);
    app.open_settings_local(crate::winc::SettingsTarget::Default);
    assert_eq!(app.settings.selected.page(), SettingsPage::General);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 查找命令在编辑区优先于全局单键和以此键开头的组合键。只有同范围改绑才会让出该键。
#[test]
fn shortcut_editor_distinguishes_scope_priority_from_reassignment() {
    use winc_keymap::{Action, RowId, When};
    let mut app = blank_app(false);
    app.open_settings();
    app.settings_show_page(SettingsPage::Keys);
    let (key, _) = app.current_keys(Action::FindNext)[0];
    let table = winc_keymap::current();
    let matches = |app: &App| app.settings.key_edit.as_ref().unwrap().matches(&table);

    let expected: &[(Action, When)] = if cfg!(target_os = "macos") {
        &[
            (Action::TerminalRecentDirs, When::Terminal),
            (Action::FindNext, When::EditorOrFind),
        ]
    } else {
        &[(Action::FindNext, When::EditorOrFind)]
    };
    app.start_key_edit(RowId::Action(Action::GitShowLog), true);
    for _ in 0..2 {
        app.key_edit_stroke(key);
        let found = matches(&app);
        assert_eq!(found.priorities, expected);
        assert!(found.conflicts.is_empty());
    }

    app.start_key_edit(RowId::Action(Action::FindPrevious), true);
    app.key_edit_stroke(key);
    let found = matches(&app);
    assert!(found.priorities.is_empty());
    assert!(found.conflicts.contains(&Action::FindNext));
}

/// 「新建终端」的终端专用键被占用后，再改绑仍会覆盖同范围的「滚动到顶部」。
#[test]
fn shortcut_reassignment_uses_all_preset_scopes() {
    use winc_keymap::{Action, Context, Custom, Lookup, Os, Preset, parse_spec};
    let mut custom = Custom::default();
    custom.set(Action::CloseTerminal, vec![parse_spec("cmd+t").unwrap()]);
    let table = custom.apply(Preset::VsCode, Os::Mac);
    let key = parse_spec("cmd+home").unwrap();
    let mut edit = KeyEdit::for_action(Action::NewTerminal, Preset::VsCode, Os::Mac);
    edit.recorded = Some(key);
    let found = edit.matches(&table);
    assert_eq!(found.conflicts, [Action::ScrollTerminalTop]);
    assert!(found.priorities.is_empty());

    custom.set(Action::NewTerminal, vec![key]);
    let saved = custom.apply(Preset::VsCode, Os::Mac);
    assert_eq!(
        winc_keymap::lookup(&saved, key.0, None, Context::Terminal),
        Lookup::Run(vec![Action::NewTerminal])
    );
}
