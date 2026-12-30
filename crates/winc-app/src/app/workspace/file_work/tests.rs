use super::*;
use winc_backend::fs;

impl App {
    /// 文件已经改名，界面线程尚未取走结果，文档仍持有旧路径。
    pub(in crate::app) fn stage_file_rename(&mut self, from: &Path, to: &Path) {
        fs::rename(from, to).unwrap();
        let (from, to) = (from.to_owned(), to.to_owned());
        let work = &mut self.disk.file_work;
        let id = work.next;
        work.next += 1;
        let moved: Then = Box::new(move |app, _| app.editor.moved(&from, &to));
        work.pending.insert(id, (None, moved));
        work.results.0.send((id, Box::new(()))).unwrap();
    }
}

#[test]
fn save_all_does_not_recreate_a_file_awaiting_its_rename_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.txt");
    fs::write(&path, "disk").unwrap();
    let mut editor = winc_editor::Editor::default();
    let index = editor.open(&path);
    let doc = &mut editor.documents[index];
    doc.restore_draft("edited", doc.selection, false).unwrap();
    let mut app = App::for_test(editor, winc_config::Config::default());
    let new = dir.path().join("new.txt");
    app.stage_file_rename(&path, &new);
    app.save_all();
    assert!(!fs::exists(&path));
    assert!(app.editor.documents[index].is_dirty());

    // 等改名结果期间关闭标签，自动保存须等路径更新，不能提前询问或写回旧路径。
    app.config.auto_save = Some(winc_config::AutoSave::OnFocusChange);
    app.close_tab(index);
    assert!(app.closing_pending() && app.closing.prompt.is_none());
    app.poll_file_work();
    app.resume_page_close();
    assert!(app.editor.documents.is_empty());
    assert!(!fs::exists(&path));
    assert_eq!(fs::read_to_string(&new).unwrap(), "edited");
}
