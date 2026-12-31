//! 粘贴到终端：把剪贴板里的内容变成程序读得到的文字。
//!
//! 终端与程序之间只有字节流，无法传递剪贴板里的图片和复制的文件。各个命令行程序读取剪贴板图片
//! 的按键各不相同，程序在远端主机或 WSL 中时也读不到本机的剪贴板，但都接受粘贴进来的文件路径。
//! 因此文字原样粘贴，图片和文件换成程序所在的文件系统中的路径再粘贴。
//!
//! | 程序所在的位置 | 复制的文件 | 只有图片 |
//! |---|---|---|
//! | 本机 | 文件的路径 | 存为 PNG 文件，粘贴其路径（`local_paste`） |
//! | 远端主机 | 传到该主机，粘贴那里的路径（`upload`） | 同左 |
//! | 无法访问本机文件 | 按文字粘贴 | 按文字粘贴 |

use winc_backend::Target;

use super::editor::path_text;
use super::*;

impl TermTab {
    /// 上传只认标签启动时的主机。未记录主机的旧标签沿用虚拟工作目录。
    pub(super) fn upload_target(&self) -> Option<Target> {
        self.remote_target.clone().or_else(|| {
            winc_backend::locate(&bytes_path(&self.cwd)).map(|location| location.target)
        })
    }
}

impl App {
    /// 文件优先于文字（访达复制文件时两者都有）。只有图片时，粘贴保存后的路径。
    pub(super) fn paste_files_or_image(&mut self, text_empty: bool) -> bool {
        let Some(tab) = self.terminal.tab() else {
            return false;
        };
        if let Some(target) = tab.upload_target() {
            return self.upload_paste(target, text_empty);
        }
        // 本机 WSL 或嵌套登录的 Unix shell 无法直接访问本机路径，沿用文字粘贴。
        if cfg!(windows) && tab.cwd.starts_with(b"/")
            || winc_editor::wsl::locate(&bytes_path(&tab.cwd)).is_some()
        {
            return false;
        }
        self.paste_local(tab.id, text_empty)
    }

    /// 在本机的标签 `id` 中粘贴复制的文件的路径（包括目录），没有文件而有图片时存为文件后粘贴
    /// 其路径（[`App::save_clipboard_image`]）。返回是否这样处理了。
    fn paste_local(&mut self, id: u16, text_empty: bool) -> bool {
        let files = self.clipboard.files();
        if !files.is_empty() {
            let paths: Vec<String> = files.iter().map(|file| path_text(file)).collect();
            self.confirmed_terminal_paste(id, paths.join(" "));
            return true;
        }
        text_empty && self.save_clipboard_image(id)
    }
}
