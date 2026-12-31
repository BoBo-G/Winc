//! 全局搜索结果的完整性、导出和剪贴板保护。
use super::*;

#[test]
fn skipped_files_block_replace_all_even_if_confirmation_arrives_late() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("small.txt");
    let large = dir.path().join("large.txt");
    let text = "first\nsecond";
    std::fs::write(&file, text).unwrap();
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let g = &mut app.panels.global;
    g.query.set_text(text);
    g.replace.set_text("changed");
    g.engine
        .start(dir.path(), &g.current_query(), Vec::new(), || {});
    g.engine.wait();
    assert_eq!(g.engine.total(), 1);
    assert!(!g.engine.is_incomplete());
    let version = g.engine.version();

    // 刚提出全部替换之后出现一个无法跨行搜索的大文件。重搜未增加匹配，原来的确认也应作废。
    std::fs::write(&large, text).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(winc_editor::LARGE_FILE + 1)
        .unwrap();
    g.engine.refresh_file(&large, None);
    assert!(g.engine.skipped_files());
    let summary = export_summary(&g.engine, text);
    assert!(summary.contains("1+") && summary.contains(t!("workspace-search-skipped-files")));
    app.replace_all_confirmed(version, "changed".into());
    app.ask_replace_all();
    assert_eq!(app.panels.global.engine.total(), 1);
    assert_eq!(
        app.status_text().as_deref(),
        Some(t!("workspace-replace-all-skipped-files"))
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

#[test]
fn open_search_results_in_editor_preserves_full_lines_and_deduplicates_matches() {
    use winc_editor::{FileResult, LineMatch};

    let dir = tempfile::tempdir().unwrap();
    let app_log = dir.path().join("app.log");
    let long_tail = format!("{} status=500", "x".repeat(200));
    let full_line = format!("ERROR: upstream ERROR {long_tail}");
    std::fs::write(&app_log, format!("{}{full_line}\n", "\n".repeat(11))).unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.panels.global.query.set_text("ERROR");
    app.panels.global.engine.results = vec![
        FileResult {
            path: app_log,
            relative: "logs/app.log".into(),
            matches: vec![
                LineMatch {
                    line: 11,
                    cols: 0..5,
                    preview: "ERROR: upstream ERROR xxx…".into(),
                    highlight: 0..5,
                },
                LineMatch {
                    line: 11,
                    cols: 16..21,
                    preview: "ERROR: upstream ERROR xxx…".into(),
                    highlight: 16..21,
                },
            ],
            lossy: false,
        },
        FileResult {
            path: dir.path().join("missing.log"),
            relative: "logs/missing.log".into(),
            matches: vec![LineMatch {
                line: 4,
                cols: 0..5,
                preview: "ERROR: fallback preview".into(),
                highlight: 0..5,
            }],
            lossy: false,
        },
    ];

    app.open_search_results_in_editor();
    let doc = app.editor.active().unwrap();
    assert!(!doc.readonly);
    assert!(!doc.is_dirty());
    assert_eq!(
        doc.name(),
        t!("workspace-search-editor-title", query = "ERROR")
    );
    let summary = t!(
        "workspace-search-summary",
        files = 2usize,
        total = 3usize,
        more = ""
    );
    let text = doc.text().substring(0, doc.text().end_pos());
    assert_eq!(
        text,
        format!(
            "# {summary} — ERROR\n\nlogs/app.log:\n  12: {full_line}\n\nlogs/missing.log:\n   5: ERROR: fallback preview\n"
        )
    );
}

#[test]
fn a_late_search_export_preserves_a_newer_clipboard_write() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let ticket = app.clipboard.write_ticket();
    app.panels
        .global
        .copying
        .set((ticket.at(), "old results".into()))
        .unwrap();

    // 后台已完成读取，窗口收到通知前又剪切了文本。
    app.set_clipboard("new text".into(), false);
    app.poll_search_export();
    assert_eq!(app.clipboard_text().as_deref(), Some("new text"));
}

#[test]
fn global_search_excludes_unsaved_search_results_editor_tabs() {
    use winc_editor::{FileResult, LineMatch};

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.panels.global.open_only = true;
    app.panels.global.query.set_text("NEEDLE");
    app.panels.global.engine.results = vec![FileResult {
        path: PathBuf::from("/missing/needle.txt"),
        relative: "needle.txt".into(),
        matches: vec![LineMatch {
            line: 0,
            cols: 0..6,
            preview: "NEEDLE match".into(),
            highlight: 0..6,
        }],
        lossy: false,
    }];
    app.open_search_results_in_editor();
    let result_id = app.editor.active().unwrap().id;
    assert!(
        !app.searchable_documents().any(|d| d.id == result_id),
        "unsaved search results tab should be excluded from global search"
    );
    assert_eq!(
        app.active_searchable_document().map(|d| d.id),
        Some(result_id),
        "search results tab should still allow local find when active"
    );
    app.run_global_search();
    app.panels.global.engine.wait();
    assert_eq!(app.panels.global.engine.total(), 0);
}
