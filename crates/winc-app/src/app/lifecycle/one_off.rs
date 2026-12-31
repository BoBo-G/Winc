//! 临时窗口中等待标签关闭和读取标准输入的处理。
//!
//! - `winc --wait 文件`：供 `git` 等程序把 winc 当作编辑器调用，等待的标签全部关闭后才退出。
//! - `winc -`：读取标准输入，边读边显示在「标准输入」标签中；读取期间标签只读，读完后转为可编辑
//!   的未命名文档。
//!
//! 临时打开时不记录现场、不加入最近列表、不备份，不影响下次启动的状态。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use super::*;
use crate::cli::Args;

mod stdin;
use stdin::Input;

/// 返回标准输入标签的标题。
pub fn stdin_title() -> &'static str {
    winc_i18n::t!("workspace-stdin-title")
}

/// 标准输入最多读取的字节数（256 MB，即 `256 << 20` 字节）。
///
/// 管道中的内容无法像文件那样按需读取，只能全部放进内存；达到上限后停止读取，并通过提示说明。
/// 该值取自调参，只限制内存占用。
const STDIN_LIMIT: usize = 256 << 20;

/// 临时打开模式的状态。
#[derive(Default)]
pub struct OneOff {
    /// `--wait` 等待的标签；标签全部关闭、且 `pending` 为 0 后退出。
    pub waiting: Option<HashSet<DocumentId>>,
    /// `--wait` 仍在后台比较的命令行 `--diff` 的对数：各对打开标签或读取失败之前继续等待。
    pending: usize,
    /// 等待的标签已全部关闭、退出尚未开始：处理完当前事件后退出（见 [`App::finish_waiting`]）。
    waited: bool,
    /// 本机与各远端终端的输入可同时到达。同名标签也必须各用一条通道。
    stdin: HashMap<DocumentId, Input>,
    /// 其他进程的 `winc --wait` 在等的标签，全部关闭后丢弃、使该进程退出的通道，以及标签是否由
    /// 其他窗口移来。
    callers: Vec<(Vec<DocumentId>, mpsc::Sender<bool>, bool)>,
}

/// 对一个标签的等待，随标签移到其他窗口。
#[derive(Default)]
pub struct TabWait {
    /// 本进程的 `--wait` 是否在等该标签。
    own: bool,
    /// 等该标签的其他进程的答复通道。
    callers: Vec<mpsc::Sender<bool>>,
}

/// 后台线程送回的一段标准输入。
enum Piece {
    Text(String),
    /// 读取结束；带原因时表示出错或达到 [`STDIN_LIMIT`]。
    Done(Option<String>),
}

impl App {
    /// 在启动时初始化临时打开模式：为 `--wait` 记录要等待的标签，为 `-` 开始读取标准输入。
    ///
    /// 在 [`App::open_diffs`] 之前调用：`--diff` 的各对在后台比较，标签打开后再加入等待
    /// （见 [`App::diff_resolved`]）。
    pub(crate) fn start_one_off(&mut self, args: &Args) {
        if args.stdin {
            self.start_stdin(None);
        }
        if args.wait {
            let ids = self.editor.documents.iter().map(|d| d.id).collect();
            self.one_off.waiting = Some(ids);
            self.one_off.pending = args.diffs.len();
        }
    }

    /// 命令行上的一对 `--diff` 比较完毕：`opened` 为打开的标签，读取失败时为 `None`。
    ///
    /// `--wait` 等待该标签；各对均有结果后若没有可等的标签，在终端说明原因并以失败状态退出。
    /// 临时打开的进程不接收之后启动的 winc 交来的文件，命令行上的比较均来自启动参数。
    pub(in crate::app) fn diff_resolved(&mut self, opened: Option<DocumentId>) {
        if self.one_off.pending == 0 {
            return;
        }
        self.one_off.pending -= 1;
        let Some(waiting) = &mut self.one_off.waiting else {
            return;
        };
        waiting.extend(opened);
        if self.one_off.pending == 0 && waiting.is_empty() {
            let reason = winc_i18n::t!("cmd-cli-wait-needs-openable-file");
            eprintln!("winc: {reason}");
            self.link.shared.fail_on_exit();
            self.one_off.waiting = None;
            self.one_off.waited = true;
            return;
        }
        self.check_waiting();
    }

    /// 返回是否保存成功：把标签 `id` 另存为 `path`（见 [`App::save_document`]）。
    ///
    /// 仍在读取的标准输入标签保存成功后转为对应该文件的普通标签，不再接收之后的输入；保存失败时
    /// 仍为只读的输出标签，继续接收。
    pub(in crate::app) fn save_picked(&mut self, id: DocumentId, path: PathBuf) -> bool {
        if !self.reading_stdin(id) {
            return self.save_document(id, Some(path));
        }
        let Some(doc) = self.editor.document_mut(id) else {
            return false;
        };
        doc.make_untitled();
        // 最后一行可能只收到一半。整理会改动正在接收的内容，写出失败后也无法接回原文。
        let saved = self.write_document_as(id, Some(path), false, false, true);
        if saved {
            self.stop_stdin(id);
        } else if let Some(doc) = self.editor.document_mut(id) {
            doc.make_output();
        }
        saved
    }

    /// 等最后一个标签关闭后丢弃答复通道，没有打开任何标签时立即丢弃。
    pub(super) fn wait_for_tabs(&mut self, ids: Vec<DocumentId>, answer: mpsc::Sender<bool>) {
        if !ids.is_empty() {
            self.one_off.callers.push((ids, answer, false));
        }
    }

    /// 取出对标签 `ids` 的等待，在标签移出本窗口之前调用，移走标签因此不结束等待。
    pub(in crate::app) fn take_waits(
        &mut self,
        ids: &[DocumentId],
    ) -> HashMap<DocumentId, TabWait> {
        let mut waits: HashMap<_, _> = ids.iter().map(|&id| (id, TabWait::default())).collect();
        let editor = &self.editor;
        self.one_off.callers.retain_mut(|(waited, answer, _)| {
            waited.retain(|id| match waits.get_mut(id) {
                Some(wait) => {
                    wait.callers.push(answer.clone());
                    false
                }
                None => true,
            });
            waited.iter().any(|&id| editor.document(id).is_some())
        });
        if let Some(waiting) = &mut self.one_off.waiting {
            for (id, wait) in &mut waits {
                wait.own = waiting.remove(id);
            }
            if self.one_off.pending == 0
                && waiting.iter().all(|&id| editor.document(id).is_none())
                && waits.values().any(|wait| wait.own)
            {
                self.one_off.waiting = None;
            }
        }
        waits
    }

    /// 使移入本窗口的标签 `id` 继续受到 `wait` 中的等待。
    pub(in crate::app) fn resume_wait(&mut self, id: DocumentId, wait: TabWait) {
        if wait.own {
            self.one_off.waiting.get_or_insert_default().insert(id);
        }
        for answer in wait.callers {
            self.one_off.callers.push((vec![id], answer, true));
        }
    }

    /// 标签关闭后检查 `--wait` 等待的标签。其他进程等的全部关闭时让它退出，焦点回到发起命令的
    /// 终端，由其他窗口移来的标签不改变焦点。本进程以 `--wait` 启动时，全部关闭且 `--diff` 均有结果
    /// 后记下，处理完当前事件后退出。
    pub(in crate::app) fn check_waiting(&mut self) {
        let mut ended = false;
        let editor = &self.editor;
        self.one_off.callers.retain(|(ids, _, moved)| {
            let open = ids.iter().any(|&id| editor.document(id).is_some());
            ended |= !open && !moved;
            open
        });
        if ended && self.focus == Focus::Editor {
            self.focus_shown_terminal();
        }
        let Some(waiting) = &self.one_off.waiting else {
            return;
        };
        if self.one_off.pending > 0 {
            return;
        }
        if waiting.iter().all(|id| self.editor.index_of(*id).is_none()) {
            self.one_off.waiting = None;
            self.one_off.waited = true;
        }
    }

    /// `--wait` 等待的标签全部关闭后，按 ⌘Q 的流程退出。
    ///
    /// 其他标签有未保存的修改时逐个询问（临时打开时不写备份），终端中有程序在运行时先确认；
    /// 用户取消后窗口保持打开，之后按正常流程退出。应用层在每个事件处理完后调用，因此退出在关闭
    /// 标签的流程（保存提示、另存为、关闭前的格式化）结束之后才开始。
    pub(crate) fn finish_waiting(&mut self) {
        if self.one_off.waited && !self.closing_pending() {
            self.one_off.waited = false;
            self.request_quit();
        }
    }
}

#[cfg(test)]
mod tests;
