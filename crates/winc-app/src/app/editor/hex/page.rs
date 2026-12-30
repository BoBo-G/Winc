//! 在只读字节视图内按页浏览远端 UTF-8 文本，翻页和定位都不经过全文打开流程。

use super::*;

impl App {
    /// 在调度首次读取之前就选用按块读取，避免先把大文件镜像到本机。
    pub(in crate::app) fn open_remote_pages(&mut self, path: &std::path::Path) {
        if !winc_backend::is_remote(path) || !self.may_be_file(path) {
            return;
        }
        let path = self.editor.document_path(path);
        let existing = self
            .editor
            .documents
            .iter()
            .find(|d| d.path.as_ref() == Some(&path));
        if let Some(doc) = existing {
            // 必须先于切换标签时的自动保存，保留尚未落盘的编辑。
            if doc.is_dirty() {
                self.flash(t!("workspace-reopen-dirty"));
                return;
            }
            self.cancel_load(doc.id);
        }
        self.open_text_tab(false, None, None, |editor| {
            let index = editor.open_tab(&path);
            if !editor.documents[index].is_dirty() {
                editor.show_hex(index);
            }
            index
        });
        self.when_loaded(|app| {
            if let Some(view) = app.editor.active().and_then(|doc| doc.hex.as_deref()) {
                app.open_text_page(view.head);
            }
        });
    }

    /// 从超限页进入或在十六进制与分页之间切换，失败时重开同一个只读标签。
    pub(in crate::app) fn browse_text(&mut self) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        if !doc.path.as_deref().is_some_and(winc_backend::is_remote) || doc.is_dirty() {
            return;
        }
        let offset = if let Some(view) = doc.hex.as_deref() {
            if view.failure().is_none() {
                return self.open_text_page(view.head);
            }
            view.head
        } else if matches!(doc.unsupported, Some(winc_editor::Unsupported::TooLarge(_))) {
            0
        } else {
            return;
        };
        let id = doc.id;
        self.show_hex_now(id);
        self.when_loaded(move |app| app.open_text_page(offset));
    }

    pub(super) fn open_text_page(&mut self, offset: u64) {
        self.hex_view_mut(|view| view.show_page(offset));
        self.set_active_scroll(0.0);
        self.set_focus(Focus::Editor);
        self.request_redraw();
    }

    pub(in crate::app) fn turn_text_page(&mut self, next: bool) {
        if let Some(at) = self
            .editor
            .active()
            .and_then(|d| d.hex.as_deref())
            .and_then(|view| view.adjacent_page(next))
        {
            self.open_text_page(at);
        }
    }

    /// 左右键换页，上下键逐行移动，翻页键先在本页滚动。按住 Shift 可选中多行。
    pub(super) fn text_page_key(&mut self, key: &Key, cmd: bool) {
        let Some(view) = self.editor.active().and_then(|d| d.hex.as_deref()) else {
            return;
        };
        match key {
            Key::Named(NamedKey::ArrowLeft) => return self.turn_text_page(false),
            Key::Named(NamedKey::ArrowRight) => return self.turn_text_page(true),
            Key::Named(NamedKey::Home) if cmd => return self.open_text_page(0),
            Key::Named(NamedKey::End) if cmd => {
                return self.open_text_page(view.size().saturating_sub(1));
            }
            _ => {}
        }
        let Some(page) = view.page() else { return };
        let row = page.row_at(view.head);
        let last = page.rows().saturating_sub(1);
        let extend = self.pointer.modifiers.shift_key();
        let to = match key {
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => last,
            Key::Named(NamedKey::PageUp) if row == 0 && !extend => {
                return self.turn_text_page(false);
            }
            Key::Named(NamedKey::PageDown) if row == last && !extend => {
                return self.turn_text_page(true);
            }
            Key::Named(NamedKey::PageUp) => row.saturating_sub(self.page_lines()),
            Key::Named(NamedKey::PageDown) => (row + self.page_lines()).min(last),
            Key::Named(NamedKey::ArrowUp) => row.saturating_sub(1),
            Key::Named(NamedKey::ArrowDown) => (row + 1).min(last),
            _ => return,
        };
        let at = page.offset(to);
        self.hex_view_mut(|view| view.move_to(at, extend));
        self.reveal_hex();
        self.request_redraw();
    }
}
