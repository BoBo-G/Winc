//! 快速打开面板（⌘P）的测试：匹配与排序、最近打开、选区预填、`文件:行:列` 跳转、选中项的移动、
//! 滚动、滚动条与卡片高度动画。

use super::*;
use crate::app::workspace::picker::{PICKER_ROW, PickerMode, picker_span};

#[test]
fn typing_a_wildcard_only_opens_a_file_in_the_requested_scope() {
    let dir = tempfile::tempdir().unwrap();
    let root = winc_config::files::canonicalize(dir.path()).unwrap();
    let current = root.join("main.go.bak");
    let target = root.join("源码/main.GO");
    std::fs::create_dir(root.join("源码")).unwrap();
    std::fs::write(&current, "first\nsecond").unwrap();
    std::fs::write(&target, "").unwrap();

    let mut app = app_with(&current, false);
    app.open_picker();
    app.overlays.picker.input.set_text("a/*.go:2");
    app.picker_refresh();
    app.picker_accept();
    assert!(app.overlays.picker.open);
    assert_eq!(app.editor.active().unwrap().selection.head, 0);

    for query in [r".\*.go", &format!("{}/*.go", root.display()), "*.g"] {
        app.overlays.picker.input.set_text(query);
        app.picker_refresh();
        assert!(app.overlays.picker.hits.is_empty(), "{query}");
    }
    app.overlays.picker.input.set_text("*.go");
    app.picker_refresh();
    app.picker_accept();
    assert_eq!(app.editor.active().unwrap().path.as_ref(), Some(&target));
}

#[test]
fn an_absolute_path_in_an_extra_folder_opens_the_exact_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = winc_config::files::canonicalize(dir.path()).unwrap();
    let main = root.join("main");
    let other = root.join("other");
    std::fs::create_dir(&main).unwrap();
    std::fs::create_dir(&other).unwrap();
    let path = other.join("a b.rs");
    std::fs::write(&path, "first\nsecond").unwrap();
    std::fs::write(other.join("ab.rs"), "").unwrap();

    let mut app = app_with(&main, false);
    app.add_folder(&other);
    app.open_picker();
    assert_eq!(app.overlays.picker.index.indexed(&path), Some(true));
    app.overlays
        .picker
        .input
        .set_text(&format!("{}:2:3", path.display()));
    app.picker_refresh();
    app.picker_accept();
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_ref(), Some(&path));
    assert_eq!(doc.text().pos_to_line_col(doc.selection.head), (1, 2));
}

/// 选中的是只在最近打开中的文件（被忽略）时后台换了文件表：换表以后仍选中它，回车打开的
/// 还是它。
#[test]
fn rewalking_keeps_a_selected_history_only_file() {
    let dir = sample_folder("picker-rewalk-history");
    let project = dir.join("workspace");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join(".gitignore"), ".env*\n").unwrap();
    std::fs::write(project.join(".env"), "").unwrap();
    for name in ["env.txt", "envoy.txt", "venv.txt"] {
        std::fs::write(project.join(name), "").unwrap();
    }
    let mut app = app_with(&project, false);
    let root = app.editor.root().unwrap().to_path_buf();
    app.open_path(&root.join(".env"));
    app.close_tab(app.editor.active.unwrap());
    app.open_picker();
    app.overlays.picker.input.set_text("env");
    app.picker_refresh();
    let picker = &app.overlays.picker;
    let selected = (picker.hits.iter())
        .position(|&i| picker.index.absolute(i).as_deref() == Some(root.join(".env").as_path()))
        .unwrap();
    app.overlays.picker.selected = selected;

    app.overlays.picker.index.refresh();
    for _ in 0..500 {
        app.picker_indexed();
        if app.overlays.picker.index.is_ready() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.overlays.picker.index.is_ready());
    let picker = &app.overlays.picker;
    let chosen = picker.hits.get(picker.selected).copied();
    let path = chosen.and_then(|i| picker.index.absolute(i));
    assert_eq!(path.as_deref(), Some(root.join(".env").as_path()));
    app.picker_accept();
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_deref(), Some(root.join(".env").as_path()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn picker_wraps_on_step_and_clamps_on_page() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.overlays.picker.open = true;
    app.overlays.picker.mode = PickerMode::Text;
    app.layout.picker = cpui_render::Rect::new(0.0, 0.0, 560.0, 320.0);
    app.overlays.picker.hits = (0..25).collect();
    app.overlays.picker.selected = 0;

    app.picker_move(false);
    assert_eq!(app.overlays.picker.selected, 24);
    app.picker_move(true);
    assert_eq!(app.overlays.picker.selected, 0);

    let page = ((picker_span(&app) / PICKER_ROW).floor() as usize).max(1);
    app.picker_page(true);
    assert_eq!(app.overlays.picker.selected, page.min(24));
    app.overlays.picker.selected = 23;
    app.picker_page(true);
    assert_eq!(app.overlays.picker.selected, 24);
    app.overlays.picker.selected = 1;
    app.picker_page(false);
    assert_eq!(app.overlays.picker.selected, 0);

    app.overlays.picker.hits = vec![0];
    app.picker_move(true);
    assert_eq!(app.overlays.picker.selected, 0);
}
