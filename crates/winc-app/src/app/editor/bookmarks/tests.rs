//! 书签列表的移除范围、断点隔离与过期确认。

use super::*;
use winc_editor::Bookmarks;
use winit::keyboard::{Key, NamedKey};

#[test]
fn filtered_removal_and_clear_keep_breakpoints_and_unlisted_documents() {
    let mut editor = Editor::default();
    let other = editor.new_untitled();
    editor.documents[other].toggle_bookmark();
    let current = editor.new_untitled();
    editor.documents[current].toggle_bookmark();
    let path = PathBuf::from("closed.rs");
    let mut marks = Bookmarks::from_lines(vec![3, 8]);
    marks.toggle_breakpoint(3);
    editor.bookmarks.insert(path.clone(), marks);
    let mut app = App::for_test(editor, Config::default());
    app.list_bookmarks();
    app.overlays.picker.input.set_text("closed");
    app.picker_refresh();

    let item = app.overlays.picker.hits[0];
    app.remove_picker_bookmarks(Some(item));
    assert_eq!(app.editor.bookmarks[&path].lines(), &[8]);
    assert_eq!(app.editor.documents[current].bookmark_lines(), &[0]);
    assert_eq!(app.overlays.picker.hits.len(), 1);

    app.remove_picker_bookmarks(None);
    app.alert_key(&Key::Named(NamedKey::Escape), false);
    assert_eq!(app.editor.bookmarks[&path].lines(), &[8]);
    app.remove_picker_bookmarks(None);
    app.alert_key(&Key::Named(NamedKey::Enter), false);
    assert!(app.editor.bookmarks[&path].lines().is_empty());
    assert_eq!(app.editor.bookmarks[&path].breakpoints(), &[3]);
    assert!(app.editor.documents[current].bookmark_lines().is_empty());
    assert_eq!(app.editor.documents[other].bookmark_lines(), &[0]);
}

#[test]
fn restoring_bookmarks_invalidates_clear_and_does_not_revive_a_removed_line() {
    let mut editor = Editor::default();
    let open = PathBuf::from("open.rs");
    let index = editor.new_untitled();
    editor.documents[index].path = Some(open.clone());
    editor.documents[index].toggle_bookmark();
    let mut app = App::for_test(editor, Config::default());
    app.list_bookmarks();
    app.remove_picker_bookmarks(None);

    // 恢复期间已打开的文件有新书签，会话中仍保存着同一行的书签。
    let path = PathBuf::from("new.rs");
    let marks = [
        (open.clone(), Bookmarks::from_lines(vec![0])),
        (path.clone(), Bookmarks::from_lines(vec![1])),
    ];
    app.editor
        .restore_annotations(marks.into(), Default::default());
    assert!(app.alert_key(&Key::Named(NamedKey::Enter), false));
    assert_eq!(app.editor.active().unwrap().bookmark_lines(), &[0]);
    assert_eq!(app.editor.bookmarks[&path].lines(), &[1]);
    app.remove_picker_bookmarks(Some(0));
    app.editor.close(index);
    let saved = app.editor.all_bookmarks();
    assert!(!saved.contains_key(&open));
    assert_eq!(saved[&path].lines(), &[1]);
}
