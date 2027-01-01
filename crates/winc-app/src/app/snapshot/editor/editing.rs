//! 编辑区行为的测试：剪贴板、自动保存、`.editorconfig`、状态栏的缩进与编码、滚动条标记、
//! 书签、CSV 列对齐、自动换行。

use super::*;

#[test]
fn auto_save_writes_on_switching_tabs_and_leaving_the_window() {
    let dir = winc_config::files::canonicalize(sample_folder("auto-save")).unwrap();
    let mut app = app_with(&dir, false);
    let (a, b) = (dir.join("a.txt"), dir.join("short.rs"));
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    let original = read(&a);

    // 未开启自动保存：切换标签不保存。
    app.open_path(&a);
    app.run(Command::Insert("x".into()));
    app.open_path(&b);
    assert_eq!(read(&a), original);
    let a_index = app
        .editor
        .documents
        .iter()
        .position(|d| d.path.as_deref() == Some(&*a));

    // 开启自动保存：切换离开时保存，且不在状态栏提示。
    app.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
    app.status.message = None;
    app.activate_tab(a_index.unwrap());
    app.run(Command::Insert("y".into()));
    app.open_path(&b);
    assert!(read(&a).starts_with("xy"), "{}", read(&a));
    assert!(app.status.message.is_none());
    assert!(
        app.editor
            .documents
            .iter()
            .all(|d| !d.is_dirty() || d.path.as_deref() == Some(&*b))
    );

    // 窗口失去焦点：保存所有有修改的文档。
    app.run(Command::Insert("z".into()));
    let ids: Vec<DocumentId> = app.editor.documents.iter().map(|d| d.id).collect();
    app.auto_save(&ids);
    assert!(read(&b).starts_with('z'));

    // 首次打开文件页面也会离开当前文本标签。
    let page = dir.join("tool.py");
    std::fs::write(&page, "").unwrap();
    app.plugins = Some(Box::default());
    app.code_fake_start("acme.a", "test");
    app.code_fake_file_page("acme.a", "list", &["*.py"]);
    app.run(Command::Insert("p".into()));
    app.open_path(&page);
    assert!(
        app.plugin_page_file(app.editor.active().unwrap().id)
            .is_some()
    );
    assert!(read(&b).starts_with("zp"));

    // 磁盘文件已被其他程序修改（修改时间设为当前时间之后 5 秒，保证晚于文档记录的时间）：
    // 自动保存不覆盖，留待用户决定。
    app.open_path(&b);
    app.run(Command::Insert("w".into()));
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::write(&b, "theirs\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let ids: Vec<DocumentId> = app.editor.documents.iter().map(|d| d.id).collect();
    app.auto_save(&ids);
    assert_eq!(read(&b), "theirs\n");
    assert!(app.editor.active().unwrap().is_dirty());

    // 磁盘上的文件被其他程序删除后，自动保存不写回文件，只提示一次如何重新创建；再次失去焦点
    // 不再提示。用户手动保存时仍然新建文件。
    std::fs::remove_file(&b).unwrap();
    let ids: Vec<DocumentId> = app.editor.documents.iter().map(|d| d.id).collect();
    app.auto_save(&ids);
    assert!(!b.exists());
    assert!(app.editor.active().unwrap().is_dirty());
    let notice = app.notices.take_text().unwrap();
    assert!(notice.contains("已从磁盘上删除"), "{notice}");
    app.auto_save(&ids);
    assert!(app.notices.is_empty());
    assert!(app.run_action(winc_keymap::Action::Save));
    assert!(b.exists());

    // 从未保存的新文档不自动保存：该文档没有路径，且自动保存不会弹出「另存为」。
    app.new_file();
    app.run(Command::Insert("new".into()));
    let ids: Vec<DocumentId> = app.editor.documents.iter().map(|d| d.id).collect();
    app.auto_save(&ids);
    assert!(app.editor.active().unwrap().is_dirty());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 同一版本的反复检查不推迟保存，新输入则从最后一次修改重新计时。
#[test]
fn delayed_auto_save_restarts_only_after_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "").unwrap();
    let mut app = app_with(&path, false);
    app.config.auto_save = Some(winc_config::AutoSave::AfterDelay);
    app.run(Command::Insert("a".into()));
    let now = Instant::now();
    let first = app.auto_save_tick(now).unwrap();
    let later = now + (first - now) / 2;
    assert_eq!(app.auto_save_tick(later), Some(first));
    app.run(Command::Insert("b".into()));
    let second = app.auto_save_tick(later).unwrap();
    assert!(second > first);
    assert_eq!(app.auto_save_tick(first), Some(second));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    assert_eq!(app.auto_save_tick(second), None);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "ab");
    assert_eq!(app.auto_save_tick(second), None);

    // 无法自动保存的文档（如未命名草稿）尝试过一次后不再重复排定；其他文档手动保存回到该集合时
    // 同样取消到期时间。
    app.new_file();
    app.run(Command::Insert("draft".into()));
    let untitled_due = app.auto_save_tick(second).unwrap();
    assert_eq!(app.auto_save_tick(untitled_due), None);
    assert!(app.editor.active().unwrap().is_dirty());
    assert_eq!(app.auto_save_tick(untitled_due + (first - now)), None);

    app.activate_tab(0);
    app.run(Command::Insert("c".into()));
    let after = untitled_due + (first - now);
    assert!(app.auto_save_tick(after).is_some());
    app.save_active();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "abc");
    assert_eq!(app.auto_save_tick(after), None);
}

/// 正在询问要不要保存时不自动保存：否则选「不保存」之前修改已经写入磁盘。
#[test]
fn auto_save_waits_while_the_close_prompt_is_open() {
    use std::time::Instant;
    use winc_config::AutoSave;
    let dir = winc_config::files::canonicalize(sample_folder("auto-save-prompt")).unwrap();
    let mut app = app_with(&dir, false);
    let a = dir.join("a.txt");
    let before = std::fs::read_to_string(&a).unwrap();
    app.config.auto_save = Some(AutoSave::OnFocusChange);
    app.new_file();
    app.run(Command::Insert("draft".into()));
    app.open_path(&a);
    app.focus = Focus::Editor;
    app.run(Command::Insert("x".into()));
    let now = Instant::now();
    app.auto_save_tick(now);
    // 关闭后台的未命名草稿，保存询问使前台文件失去焦点。
    app.close_tab(0);
    assert!(app.closing.prompt.is_some());
    app.focus = Focus::Terminal;
    app.auto_save_tick(now);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 以管理员身份保存之前同样检查外部修改：文件已被其他程序改过时不写，提示冲突。
#[test]
fn saving_as_administrator_keeps_outside_changes() {
    let dir = sample_folder("save-as-admin-conflict");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "old\n").unwrap();
    let mut app = app_with(&file, false);
    let id = app.editor.active().unwrap().id;
    app.run(Command::Insert("mine ".into()));
    std::fs::write(&file, "theirs, and longer\n").unwrap();
    app.save_as_admin(id);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "theirs, and longer\n"
    );
    assert!(app.editor.document(id).unwrap().is_dirty());
    let notice = app.notices.text().map(str::to_owned).unwrap_or_default();
    assert!(notice.contains("文件已被其他程序修改"), "{notice}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn other_encodings_can_be_reopened_and_saved_from_the_status_bar() {
    use winc_editor::Encoding;
    use winc_editor::encoding::{CHOICES, label};

    let dir = std::env::temp_dir().join(format!("winc-encoding-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("readme.txt");
    let text = "这是一份用 GBK 写的说明文件，里面都是中文。\n";
    let gbk_encoding = CHOICES
        .iter()
        .find(|(_, label)| label.contains("GBK"))
        .unwrap()
        .0;
    let gbk = gbk_encoding.encode(text).unwrap();
    std::fs::write(&file, &gbk).unwrap();
    let mut app = app_with(&file, false);
    let index = |e: Encoding| CHOICES.iter().position(|(c, _)| *c == e).unwrap();
    let id = app.editor.active().unwrap().id;

    // 检测为简体中文，状态栏显示 GB18030：猜测为 GBK 时按其超集 GB18030 记录，
    // 保存时四字节的字符也能写回；该项可点击。
    paint(&mut app);
    assert_eq!(label(app.editor.active().unwrap().encoding), "GB18030");
    assert!(
        app.hits
            .status
            .iter()
            .any(|&(_, i)| i == StatusItem::Encoding)
    );

    // 按 Big5 重新打开：解码结果与原文不同；再按 GBK 重新打开：恢复原文，且文档可编辑。
    let big5 = CHOICES
        .iter()
        .position(|(_, l)| l.contains("Big5"))
        .unwrap();
    app.run_status_command(MenuCommand::ReopenEncoding(big5), id);
    let doc = app.editor.active().unwrap();
    assert_ne!(doc.text().rope().unwrap().to_string(), text);
    let gbk_index = index(gbk_encoding);
    app.run_status_command(MenuCommand::ReopenEncoding(gbk_index), id);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.text().rope().unwrap().to_string(), text);
    assert!(!doc.readonly);

    // 文档有未保存的修改时，重新打开需要先确认；测试中没有确认框，因此文档保持不变。
    app.run(Command::Insert("x".into()));
    app.run_status_command(MenuCommand::ReopenEncoding(gbk_index), id);
    assert!(app.editor.active().unwrap().is_dirty());

    // 以 UTF-8 编码保存：立即写入，文件变为 UTF-8。
    app.run_status_command(MenuCommand::SaveEncoding(index(Encoding::Utf8)), id);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.encoding, Encoding::Utf8);
    assert!(!doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("x{text}"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 纵向滚动不应把横向位置拉回行首；折叠或改短最宽行后则应收回多余的滚动范围。
#[test]
fn horizontal_scroll_tracks_the_widest_line_beyond_the_viewport() {
    let mut app = blank_app(false);
    app.new_file();
    let long = "rgb(1,2,3) ".repeat(40);
    app.run(Command::Insert(format!(
        "top\n{long}\n{}",
        "short\n".repeat(200)
    )));
    app.select(0, 0);
    app.set_active_scroll(0.0);
    let doc = app.editor.active_mut().unwrap();
    let id = doc.id;
    doc.update_swatches(std::slice::from_ref(&(0..40)), true);
    let max = app.text_max_scroll_x();
    assert!(max > 0.0);
    app.scroll_editor_by_pixels(id, -max, 0.0);
    app.scroll_editor_by_pixels(id, 0.0, -100.0 * app.fonts.line_height);
    assert_eq!(app.editor.active().unwrap().scroll_x, max);

    // 滚远后色块被淘汰，不能把横向位置往回拉。
    let doc = app.editor.active_mut().unwrap();
    assert!(doc.update_swatches(std::slice::from_ref(&(100..108)), true));
    assert_eq!(app.text_max_scroll_x(), max);
    app.editor.active_mut().unwrap().fold_lines(0, 1);
    assert_eq!(app.text_max_scroll_x(), 0.0);
    app.editor.active_mut().unwrap().unfold_at(0);
    app.set_active_scroll(0.0);
    assert!(app.text_max_scroll_x() > 0.0);
    app.select(4, 4 + long.len());
    app.run(Command::Insert("short".into()));
    assert_eq!(app.text_max_scroll_x(), 0.0);
}

/// 屏外的词只用于预填，第一次替换先定位。滚出查找条的留白后，点选仍命中正确的字符。
#[test]
fn find_does_not_replace_offscreen_or_shift_text_hits() {
    let mut app = blank_app(false);
    app.new_file();
    app.run(Command::Insert("alpha\nbeta\n".repeat(100)));
    app.select(0, 0);
    app.set_active_scroll(30.0);
    app.open_search(true);
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.scroll_line, 30.0);
    let (id, revision) = (doc.id, doc.revision);
    app.bars.search.replacement = "gamma".into();
    app.replace_current();
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.revision, revision);
    assert_eq!(doc.selection, Selection::new(0, 5));

    app.scroll_editor_by_pixels(id, 0.0, 500.0);
    let x = app.layout.text.x + app.text_pad();
    let y = app.layout.search.bottom() + 1.5 * app.fonts.line_height;
    assert_eq!(app.pos_at(x, y), Some(6));
}

/// 查找无结果时收起查找条选中的匹配，保留用户在正文中重新选中的同一段文字。
#[test]
fn failed_find_clears_only_the_find_bars_selection() {
    let mut app = blank_app(false);
    app.new_file();
    app.run(Command::Insert(" a a".into()));
    app.select(0, 0);
    app.open_find(false, false);
    app.edit_field(|field| field.insert("a"));
    app.edit_field(|field| field.insert("x"));
    assert_eq!(app.editor.active().unwrap().selection, Selection::point(1));

    // 查找条仍开着，在正文中查找下一处，再用方向键收起并重新选中它。
    app.open_search(false);
    app.set_focus(Focus::Editor);
    app.find_again(false);
    app.run(Command::MoveLeft {
        word: false,
        extend: false,
    });
    app.run(Command::MoveRight {
        word: false,
        extend: true,
    });
    app.open_search(false);
    app.edit_field(|field| field.insert("missing"));
    assert_eq!(app.editor.active().unwrap().selection, Selection::new(3, 4));
}

#[test]
fn zero_width_find_advances_after_replace_and_selects_carets() {
    let dir = sample_folder("zero-width-find");
    let path = dir.join("anchors.txt");
    std::fs::write(&path, "test\n1231\nsafas").unwrap();
    let mut app = app_with(&path, false);
    app.open_search(true);
    app.bars.search.query = "$".into();
    app.bars.search.regex = true;
    app.bars.search.replacement = "!".into();
    app.search_changed();
    assert_eq!(app.bars.search.current, Some(0));
    app.find_next(false);
    assert_eq!(app.bars.search.current, Some(1));
    app.find_next(true);
    assert_eq!(app.bars.search.current, Some(0));

    app.replace_current();
    assert_eq!(app.bars.search.current, Some(1));
    assert!(app.select_all_matches());
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.text().substring(0, 100), "test!\n1231\nsafas");
    let (points, _) = doc.selections();
    assert_eq!(points, [5, 10, 16].map(winc_core::Selection::point));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
#[test]
fn unbound_alt_preserves_the_selection_but_altgr_replaces_it() {
    use crate::app::input::keyboard::EditorKey;
    use winit::keyboard::{Key, ModifiersState};

    let mut app = App::for_test(Default::default(), Default::default());
    app.new_file_with_text("keep".into(), None);
    app.run(Command::SelectAll);
    let mut type_char = |modifiers, value: &str| {
        app.pointer.modifiers = modifiers;
        let event = EditorKey {
            key: &Key::Character(value.into()),
            text: Some(value),
            repeat: false,
        };
        app.on_key_editor(&event, false);
        text(&app)
    };
    assert_eq!(type_char(ModifiersState::ALT, "b"), "keep");
    let altgr = ModifiersState::CONTROL | ModifiersState::ALT;
    assert_eq!(type_char(altgr, "@"), "@");
}

#[test]
fn ime_replaces_the_selection_only_on_commit() {
    use winit::event::Ime;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, "你好，世界").unwrap();
    let mut app = app_with(&path, false);
    app.focus = Focus::Editor;
    app.config.auto_save = Some(winc_config::AutoSave::AfterDelay);
    let selection = Selection::new(5, 3);
    app.editor.active_mut().unwrap().selection = selection;
    let preedit = || Ime::Preedit("zhong".into(), Some((5, 5)));
    app.on_ime(preedit());
    if let Some(due) = app.auto_save_tick(Instant::now()) {
        app.auto_save_tick(due);
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "你好，世界");
    app.on_ime(Ime::Disabled);
    let doc = app.editor.active().unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.selection, selection);

    app.on_ime(preedit());
    app.on_ime(Ime::Preedit(String::new(), None));
    app.on_ime(Ime::Commit("中国".into()));
    assert_eq!(text(&app), "你好，中国");
    app.run(Command::Undo);
    assert_eq!(text(&app), "你好，世界");
}

#[test]
fn modal_alert_suspends_composition_until_dismissed() {
    use winit::event::Ime;
    use winit::keyboard::{Key, NamedKey};

    let mut app = blank_app(false);
    app.new_file();
    app.on_ime(Ime::Preedit("n".into(), Some((1, 1))));
    assert!(app.show_confirm("Discard changes?", "", "Discard", |_| None));
    assert!(!app.takes_text());
    assert!(app.ime.preedit.is_empty());
    app.on_ime(Ime::Commit("你".into()));
    app.alert_key(&Key::Named(NamedKey::Escape), false);
    assert!(app.takes_text());
    app.on_ime(Ime::Commit("好".into()));
    assert_eq!(text(&app), "好");
}

#[test]
fn ime_reveals_the_start_of_an_offscreen_selection() {
    use winit::event::Ime;

    let mut app = blank_app(false);
    app.new_file();
    app.run(Command::Insert("内容\n".repeat(160)));
    app.run(Command::SelectAll);
    assert!(app.editor.active().unwrap().scroll_line > 0.0);
    app.on_ime(Ime::Preedit("zhong".into(), Some((5, 5))));
    paint(&mut app);
    let cursor = app.ime.cursor.unwrap();
    assert!(app.layout.text.contains(cursor.x, cursor.y));
}

#[test]
fn failed_clipboard_writes_keep_the_cut_text() {
    let mut app = blank_app(false);
    app.editor.open_untitled_with("cut", "abc\ndef");
    app.clipboard.unavailable = true;
    app.select(1, 1);
    app.cut_to_line_end();
    assert_eq!(text(&app), "abc\ndef");
    app.select(0, 2);
    app.copy(true);
    assert_eq!(text(&app), "abc\ndef");
    app.editor
        .active_mut()
        .unwrap()
        .set_selections(vec![Selection::new(0, 2), Selection::new(4, 6)], 0);
    app.copy(true);
    assert_eq!(text(&app), "abc\ndef");
}

#[test]
fn copy_writes_syntax_highlighted_html_without_breaking_markdown_paste() {
    let dir = sample_folder("html-copy");
    let rs = dir.join("code.rs");
    std::fs::write(&rs, "fn main() {\n\t// <note>\n\tlet x = 1;\n}\n").unwrap();
    let mut app = blank_app(false);
    app.open_path(&rs);
    app.run(Command::SelectAll);
    app.copy(false);

    let plain = app.clipboard.copied.clone().expect("plain text copied");
    assert_eq!(plain, "fn main() {\n\t// <note>\n\tlet x = 1;\n}\n");
    let html = app.clipboard.copied_html.clone().expect("html copied");
    assert!(html.contains("white-space: pre;"), "{html}");
    assert!(html.contains("<span style=\"color: #"), "{html}");
    assert!(html.contains("&lt;note&gt;"), "{html}");
    assert!(html.contains("font-style: italic;"), "{html}");
    assert!(!html.contains('\t'), "tabs expanded for Word: {html}");

    // 粘贴回 Winc 的 Markdown 文件时不被当成外部富文本网页改写。
    let md = dir.join("notes.md");
    std::fs::write(&md, "").unwrap();
    app.open_path(&md);
    assert!(app.markdown_html_paste(&plain).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn whole_line_copy_pastes_as_line_across_windows() {
    let shared = std::rc::Rc::default();
    let mut source = blank_app(false);
    let mut target = blank_app(false);
    source.clipboard.share(std::rc::Rc::clone(&shared));
    target.clipboard.share(shared);

    source.editor.open_untitled_with("a", "first\nsecond\n");
    source.select(2, 2);
    source.copy(false);
    assert_eq!(source.clipboard.copied.as_deref(), Some("first\n"));

    // 模拟系统剪贴板将文本同步至另一窗口，行中无选区粘贴应插入当前行上方而非光标处。
    target.clipboard.copied = source.clipboard.copied.clone();

    // 文件列表写入失败，剪贴板仍保留原窗口复制的整行。
    let host = winc_backend::Target::new("clipboard").unwrap();
    let files = [winc_backend::virtual_path(&host, b"/file")];
    assert!(!target.clipboard.set_files(&files));
    target.editor.open_untitled_with("b", "alpha\nbeta\n");
    target.select(2, 2);
    target.paste();
    assert_eq!(text(&target), "first\nalpha\nbeta\n");

    // 另一窗口以普通选区复制包含换行的相同内容后，原窗口不再将其视为整行复制。
    target.select(0, 6);
    target.copy(false);
    assert!(!source.clipboard.holds_line("first\n"));

    // 编辑区源码 HTML 标记同样跨窗口共享。
    assert!(
        source
            .clipboard
            .set_html("<pre>code</pre>".into(), "code".into(), false,)
    );
    assert!(target.clipboard.holds_editor_html("code"));
    assert!(!target.clipboard.set_files(&files));
    assert!(source.clipboard.holds_editor_html("code"));
}
