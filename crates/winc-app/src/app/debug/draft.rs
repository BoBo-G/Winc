//! 没有调试配置时为当前的 C、C++ 或 Rust 源文件生成一个：用户确认后写入 `.winc/run.json`，然后开始
//! 调试。

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use winc_config::{
    DebugConfig, DebugDraft, add_debug_config, debug_draft, drafts_debug, parse_run_configs,
    run_configs_path,
};
use winc_i18n::t;

use super::host_text;
use crate::app::lifecycle::alert::AlertButton;
use crate::app::{App, NoticeKind, UserEvent};

/// 为源文件 `file` 生成的配置，`folder` 是它所属的打开的目录。
#[derive(Debug, Clone)]
pub struct Draft {
    folder: PathBuf,
    file: PathBuf,
    /// 适配器的类型。
    adapter: String,
    config: DebugDraft,
}

/// 后台生成的配置，没有找到编译器时为它的名字，不能生成时为空字符串。
pub(crate) type Drafted = Arc<OnceLock<Result<Draft, &'static str>>>;

/// 已写入的草稿及其预期配置，包含避开重名后实际写入的名字。
pub(crate) type Added = Arc<OnceLock<(Draft, io::Result<DebugConfig>)>>;

impl Draft {
    /// 用写入时的模板和读取项目时的解析器还原用户确认的配置。只从写入结果取最终名称，
    /// 不从可能已被外部修改的文件中取得待批准的内容。
    fn write(&self) -> io::Result<DebugConfig> {
        let item = self.config.text(&self.adapter, "");
        let source = format!(r#"{{"debug":[{item}]}}"#);
        let path = run_configs_path(&self.folder);
        let (_, mut entries, problems) = parse_run_configs(&path, &source);
        let Some(mut expected) = entries.pop().filter(|_| problems.is_empty()) else {
            return Err(io::Error::other(t!("config-debug-draft-invalid")));
        };
        expected.name = add_debug_config(&self.folder, &self.adapter, &self.config)?;
        Ok(expected)
    }
}

impl App {
    /// 在后台为源文件 `file` 生成使用适配器 `adapter` 的调试配置，返回能否为它生成。
    pub(super) fn draft_debug_config(&mut self, file: PathBuf, adapter: String) -> bool {
        if !drafts_debug(&file) {
            return false;
        }
        let workspace = self.editor.workspace.as_ref();
        let Some(folder) = workspace.and_then(|workspace| workspace.folder_of(&file)) else {
            return false;
        };
        let folder = folder.to_path_buf();
        let shell = self.format.formatter.shell().clone();
        let drafted = Drafted::default();
        let slot = Arc::clone(&drafted);
        self.spawn_blocking_then(UserEvent::DebugDrafted(drafted), move || {
            let windows = winc_backend::host_path::from_windows_text(&host_text(&folder)).is_some();
            let finds = |name: &str| {
                shell
                    .lsp_program(&Default::default(), "debug", &folder, Some(name), &[])
                    .is_ok()
            };
            let draft = debug_draft(&folder, &file, windows, finds);
            let _ = slot.set(draft.map(|config| Draft {
                folder: folder.clone(),
                file,
                adapter,
                config,
            }));
        });
        true
    }

    /// 询问是否使用生成的配置。
    pub(in crate::app) fn debug_drafted(&mut self, drafted: &Drafted) {
        let draft = match drafted.get() {
            Some(Ok(draft)) => draft.clone(),
            Some(Err("")) => return self.notify_nothing_to_debug(),
            Some(Err(name)) => {
                let message = t!("debug-draft-no-compiler", name = *name);
                self.notify(NoticeKind::Info, message);
                return;
            }
            None => return,
        };
        if !self.run_folders().contains(&draft.folder) {
            return;
        }
        let name = winc_editor::display_name(&draft.file);
        let message = t!("debug-draft-confirm", name = &*name);
        let detail = match draft.config.build {
            Some(_) => t!("debug-draft-detail"),
            None => t!("debug-draft-detail-fill"),
        };
        let buttons = vec![
            AlertButton::new(t!("debug-draft-action")),
            AlertButton::cancel(t!("common-cancel")),
        ];
        self.show_alert(&message, detail, buttons, None, move |index, _| {
            (index == 0).then(|| UserEvent::DebugDraftApproved(Box::new(draft.clone())))
        });
    }

    /// 在后台把生成的配置加到配置文件，文件有未保存的修改时先保存。
    pub(in crate::app) fn add_debug_draft(&mut self, draft: Draft) {
        if !self.save_for_debugging(Some(&run_configs_path(&draft.folder))) {
            return;
        }
        let added = Added::default();
        let slot = Arc::clone(&added);
        self.spawn_blocking_then(UserEvent::DebugDraftAdded(added), move || {
            let result = draft.write();
            let _ = slot.set((draft, result));
        });
    }

    /// 选中写入的配置并开始调试，需要用户填写构建命令时改为打开配置文件。
    pub(in crate::app) fn debug_draft_added(&mut self, added: &Added) {
        let (draft, expected) = match added.get() {
            Some((draft, Ok(expected))) => (draft.clone(), expected.clone()),
            Some((_, Err(error))) => {
                let message = t!("debug-draft-failed", error = error.to_string());
                self.notify(NoticeKind::Error, message);
                return;
            }
            None => return,
        };
        // 后台写入期间窗口可能已切换项目，不能把旧项目的配置选入新窗口。
        if !self.run_folders().contains(&draft.folder) {
            return;
        }
        self.debug.selected = Some((draft.folder.clone(), expected.name.clone()));
        if draft.config.build.is_none() {
            self.open_path(&run_configs_path(&draft.folder));
            self.reload_run_configs();
            return;
        }
        self.reload_run_configs_then(move |app| {
            // 同时核对名字和批准记录覆盖的全部字段。内容有变时保留选择，留待下次启动时确认。
            let entry = (app.debug.entries.iter())
                .find(|entry| entry.folder == draft.folder && entry.config == expected);
            if let Some(mut entry) = entry.cloned() {
                entry.target = Some(draft.file);
                app.approved_debug(entry);
            }
        });
    }
}

/// 追加到已有项目时同名项会改名。在写入与重新读取之间改变启动参数，不能沿用生成时的确认。
#[test]
fn only_the_exact_generated_entry_is_approved_after_reload() {
    let dir = tempfile::tempdir().unwrap();
    let mut editor = winc_editor::Editor::default();
    editor.open_folder(dir.path()).unwrap();
    let mut app = App::for_test(editor, Default::default());
    app.config.terminal_enabled = Some(true);
    app.config.debug_enabled = Some(false);
    let folder = app.editor.root().unwrap().to_owned();
    let path = run_configs_path(&folder);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = r#"{"debug":[{"name":"main","type":"original","program":"existing"}]}"#;
    std::fs::write(&path, original).unwrap();
    let draft = Draft {
        file: folder.join("main.c"),
        folder,
        adapter: "custom".into(),
        config: DebugDraft {
            name: "main".into(),
            build: Some("cc main.c -o main".into()),
            program: Some("main".into()),
        },
    };
    let expected = draft.write().unwrap();
    assert_eq!(expected.name, "main 2");
    let added = Added::default();
    added.set((draft, Ok(expected))).unwrap();
    let generated = std::fs::read_to_string(&path).unwrap();
    let changed = generated.replace(r#""args": []"#, r#""args": [], "adapter": "other""#);
    assert_ne!(generated, changed);
    std::fs::write(&path, changed).unwrap();
    app.debug_draft_added(&added);
    assert!(app.state.approved_commands().is_empty());

    std::fs::write(&path, generated).unwrap();
    app.debug_draft_added(&added);
    let entries = &app.debug.entries;
    assert_eq!(app.debug_choice(entries), Some(1));
    let key = super::trust_key(&entries[1]);
    assert!(
        app.state
            .command_approved(&key, &entries[1].config.approval())
    );
}
