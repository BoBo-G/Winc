//! 处理标签页菜单命令及固定状态。

use winc_editor::panes::Axis;

use super::*;

impl App {
    pub(super) fn run_tab_command(&mut self, command: MenuCommand, id: DocumentId) {
        if self.editor.document(id).is_some_and(|doc| doc.terminal) {
            match command {
                MenuCommand::MoveTerminalToPanel => {
                    self.move_editor_terminal_to_panel(id);
                    return;
                }
                MenuCommand::RenameTerminal => {
                    self.open_editor_terminal_rename(id);
                    return;
                }
                MenuCommand::KeepTerminal(on) => {
                    self.focus_editor_terminal_document(id);
                    if self.activate_editor_terminal()
                        && let Some(tab) = self.terminal.tab()
                    {
                        self.keep_terminal(tab.id, on);
                    }
                    return;
                }
                _ => {}
            }
        }
        let Some(index) = self.tab_index(id) else {
            return;
        };
        let docs = self.editor.tabs();
        let path = docs[index].path.clone();
        let targets: Vec<_> = self.tab_targets(index).collect();
        let selection = || targets.iter().map(|&i| docs[i].id).collect::<Vec<_>>();

        match command {
            MenuCommand::Save if targets.len() > 1 => self.save_documents(&selection()),
            MenuCommand::Save => self.save_tab(id, false),
            MenuCommand::SaveAs => self.pick(Pick::SaveAs(id)),
            MenuCommand::Rename => self.open_tab_rename(id),
            MenuCommand::FileHistory => {
                if let Some(path) = path {
                    self.git_file_history(&path);
                }
            }
            MenuCommand::CompareWithPrevious => {
                if let Some(path) = path {
                    self.git_compare_with_previous(path);
                }
            }
            MenuCommand::CompareWithBranch => {
                if let Some(path) = path {
                    self.open_compare_branch_picker(path);
                }
            }
            MenuCommand::CommitCheck(_) | MenuCommand::GitAddFile | MenuCommand::GitCommitFile => {
                if let Some(path) = path
                    && let Some((root, _)) = self.repo_of(&path)
                {
                    match command {
                        MenuCommand::CommitCheck(on) => self.stage_paths_in(&root, &[path], on),
                        MenuCommand::GitAddFile => self.stage_paths_in(&root, &[path], true),
                        MenuCommand::GitCommitFile => self.commit_paths(&root, &[path]),
                        _ => {}
                    }
                }
            }
            MenuCommand::GitRollbackFile => {
                if let Some(path) = path {
                    self.confirm_commit_rollback(vec![path]);
                }
            }
            MenuCommand::GitIgnore(file, kind) => {
                if let Some(path) = path {
                    self.git_ignore(&path, file, kind);
                }
            }
            MenuCommand::Close => self.close_tabs(selection()),
            MenuCommand::MoveToNewWindow => self.move_tabs_to_new_window(&selection()),
            MenuCommand::CopyToNewWindow => self.copy_tabs_to_new_window(&selection()),
            MenuCommand::MoveToOtherWindow => self.move_tabs_to_other_window(&selection()),
            MenuCommand::SplitRight | MenuCommand::SplitDown => {
                self.activate_tab(index);
                let down = command == MenuCommand::SplitDown;
                self.split_editor(if down { Axis::Column } else { Axis::Row });
            }
            MenuCommand::MoveToSplitRight | MenuCommand::MoveToSplitDown => {
                self.activate_tab(index);
                let down = command == MenuCommand::MoveToSplitDown;
                self.move_to_split(if down { Axis::Column } else { Axis::Row });
            }
            MenuCommand::ReadOnly(on) => self.set_read_only(id, on),
            MenuCommand::RunScript => {
                if let Some(path) = path {
                    self.run_script(&path);
                }
            }
            MenuCommand::PinTab(pinned) => self.pin_tabs(&targets, pinned),
            MenuCommand::CloseOthers
            | MenuCommand::CloseRight
            | MenuCommand::CloseLeft
            | MenuCommand::CloseSaved
            | MenuCommand::CloseAll => {
                self.close_tabs(tabs_to_close(docs, &targets, command).collect());
            }
            MenuCommand::CopyPath | MenuCommand::CopyRelativePath => {
                if let Some(path) = self.document_file_target(id).map(Path::to_owned) {
                    self.copy_path(&path, command == MenuCommand::CopyRelativePath);
                }
            }
            MenuCommand::CopyFileName => {
                if let Some(path) = self.document_file_target(id).map(Path::to_owned) {
                    self.copy_file_names(&[path]);
                }
            }
            MenuCommand::OpenWithDefaultApp => {
                if let Some(path) = path {
                    self.open_with_default_app(&path);
                }
            }
            MenuCommand::Reveal => {
                if let Some(path) = self.document_reveal_path(id).map(Path::to_owned) {
                    self.reveal_in_file_manager(&path);
                }
            }
            MenuCommand::RevealInTree => {
                if let Some(path) = path {
                    self.show_files();
                    self.reveal_path(&path);
                }
            }
            _ => {}
        }
    }

    /// 固定预览标签时使其成为普通标签。
    pub(in crate::app) fn pin_tabs(&mut self, indices: &[usize], pinned: bool) {
        if pinned {
            for &index in indices {
                self.keep_tab(index);
            }
        }
        self.editor.pin_tabs(indices, pinned);
        self.remember_session();
        self.relayout();
        self.request_redraw();
    }
}
