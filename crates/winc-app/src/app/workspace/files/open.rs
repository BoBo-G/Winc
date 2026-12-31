//! 从路径打开文件或目录。快速打开和文件面板共用文件类型判断，指定文本位置时直接交给编辑器。

use super::*;

impl App {
    pub(in crate::app) fn open_preloaded_path(&mut self, path: &Path, opened: winc_editor::Opened) {
        self.open_file(path, false, false, Some(opened));
    }

    /// 打开文件或目录 `path`（拖入窗口的，或在「打开」面板中选择的）。
    ///
    /// 文件总会打开一个标签，无法打开的在编辑区中说明原因；只打开该文件，还没有打开目录时
    /// 不把它所在的目录当作项目打开（那可能是「下载」或主目录）。目录见 [`Self::open_folder`]。
    /// 文件在预览标签中时，该标签成为普通标签。
    pub(crate) fn open_path(&mut self, path: &Path) {
        self.open_file(path, false, false, None);
    }

    /// 打开命令行给出的文件或目录 `path`，同 [`Self::open_path`]；文件不存在时打开对应该路径的
    /// 新文件，保存时才写入磁盘（见 [`winc_editor::Editor::open_tab_or_new`]）。
    /// 指定位置时始终使用文本编辑器，与启动时打开命令行目标的行为一致。
    pub(in crate::app) fn open_path_or_new(
        &mut self,
        path: &Path,
        pos: Option<winc_editor::goto::TargetPos>,
    ) {
        if let Some(pos) = pos {
            self.open_file_text(path, false, true, None, None);
            self.jump_to_target(pos);
        } else {
            self.open_file(path, false, true, None);
        }
        self.note_opened_file(path);
    }

    /// 在预览标签中打开文件 `path`。
    ///
    /// 文件已打开时切换到其标签；否则替换现有的预览标签，没有预览标签时新建一个。
    pub(in crate::app) fn preview_path(&mut self, path: &Path) {
        self.open_file(path, true, false, None);
    }

    /// 从文件树或位置历史打开 `path`。要求保留标签（`keep`）时直接打开，否则按预览标签设置打开。
    pub(in crate::app) fn open_from_navigation(&mut self, path: &Path, keep: bool) {
        self.open_file(path, !keep && self.preview_on_click(), false, None);
    }

    /// 打开文件或目录 `path`；`preview` 为真时在预览标签中打开文件（见 [`Self::preview_path`]），
    /// `new` 为真时文件不存在则打开新文件（见 [`Self::open_path_or_new`]）。由插件页面打开的
    /// 文件在页面中打开（见 [`Self::open_in_file_page`]）。
    fn open_file(
        &mut self,
        path: &Path,
        preview: bool,
        new: bool,
        opened: Option<winc_editor::Opened>,
    ) {
        let resolved = winc_editor::wsl::resolve_symlink_here(path);
        let path = resolved.as_path();
        if self.open_in_file_page(
            path,
            preview,
            crate::app::plugins::file_pages::OpenOrigin::User,
        ) {
            return;
        }
        self.open_file_text_resolved(path, preview, new, opened, None);
    }

    /// 在文本编辑器中打开文件 `path`，不经过插件页面。文件已在标签中打开时切换过去。
    pub(in crate::app) fn open_text_path(&mut self, path: &Path) {
        self.open_file_text(path, false, false, None, None);
    }

    /// 同 [`Self::open_file`]，文件总在文本编辑器中打开。
    pub(in crate::app) fn open_file_text(
        &mut self,
        path: &Path,
        preview: bool,
        new: bool,
        opened: Option<winc_editor::Opened>,
        origin: Option<OpenOrigin>,
    ) {
        let resolved = winc_editor::wsl::resolve_symlink_here(path);
        self.open_file_text_resolved(&resolved, preview, new, opened, origin);
    }

    fn open_file_text_resolved(
        &mut self,
        path: &Path,
        preview: bool,
        new: bool,
        opened: Option<winc_editor::Opened>,
        origin: Option<OpenOrigin>,
    ) {
        if self.is_folder(path) {
            self.open_folder(path);
            return;
        }

        self.open_text_tab(preview, opened, origin, |editor| {
            if new {
                editor.open_tab_or_new(path)
            } else {
                editor.open_tab(path)
            }
        });
    }

    /// 直接使用在工作线程核对的路径和同一次读取的内容。
    pub(in crate::app) fn open_checked_text(
        &mut self,
        path: &Path,
        opened: winc_editor::Opened,
        origin: Option<OpenOrigin>,
    ) {
        self.open_text_tab(false, Some(opened), origin, |editor| {
            editor.open_resolved(path)
        });
    }
}
