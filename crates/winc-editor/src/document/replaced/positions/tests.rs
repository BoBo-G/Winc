//! 整体替换完成之后才添加的标记，撤销、重做时按两个版本间的偏移移动。

use super::*;

#[test]
fn marks_added_after_search_follow_undo_and_redo() {
    let count = 1024;
    let original = format!("{}\r\n末尾\r\n最后", "甲".repeat(count));
    let mut doc = Document::from_text(DocumentId(1), &original);
    doc.line_ending = LineEnding::CrLf;
    let mut search = crate::Search::default();
    search.query = "甲".into();
    search.replacement = "🙂\n".into();
    search.update(&doc);
    while !search.is_complete() {
        search.update(&doc);
    }
    assert_eq!(search.replace_all(&mut doc), Ok(count));
    let tail = doc.text().line_start(count + 1);
    doc.selection = Selection::point(tail);
    doc.toggle_bookmark();
    doc.toggle_breakpoint(count + 1);
    doc.set_modal_mark('a', tail + 1);
    doc.record_modal_change(tail);

    doc.execute(Command::Undo, 10, 4);
    assert_eq!(doc.bookmark_lines(), &[1]);
    assert_eq!(doc.bookmarks().breakpoints(), &[1]);
    assert_eq!(doc.modal_mark('a'), Some(count + 3));
    assert_eq!(doc.modal_changes(), &[count + 2]);
    let last = doc.text().line_start(2);
    doc.selection = Selection::point(last);
    doc.toggle_bookmark();
    doc.set_modal_mark('b', last);

    doc.execute(Command::Redo, 10, 4);
    assert_eq!(doc.bookmark_lines(), &[count + 1, count + 2]);
    assert_eq!(doc.bookmarks().breakpoints(), &[count + 1]);
    assert_eq!(doc.modal_mark('a'), Some(tail + 1));
    assert_eq!(doc.modal_mark('b'), Some(doc.text().line_start(count + 2)));
    assert_eq!(doc.modal_changes(), &[tail]);
}

#[test]
fn undoing_adjacent_deletions_restores_the_following_line() {
    let mut doc = Document::from_text(DocumentId(1), "a\nb\nc\r\n尾");
    let mut positions = SearchMap::new(0);
    positions.push(0, 2);
    positions.push(2, 4);
    positions.push(4, 7);
    doc.swap_search_text(Rope::from_str("尾"), 0, positions);
    doc.toggle_bookmark();
    doc.set_modal_mark('a', 0);
    doc.execute(Command::Undo, 10, 4);
    assert_eq!(doc.bookmark_lines(), &[3]);
    assert_eq!(doc.modal_mark('a'), Some(7));
    doc.toggle_breakpoint(1);
    doc.set_modal_mark('b', 2);
    doc.execute(Command::Redo, 10, 4);
    assert_eq!(doc.bookmark_lines(), &[0]);
    assert_eq!(doc.modal_mark('a'), Some(0));
    assert!(doc.bookmarks().breakpoints().is_empty());
    assert_eq!(doc.modal_mark('b'), None);
}
