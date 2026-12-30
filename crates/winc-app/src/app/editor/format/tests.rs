//! 格式化的测试：后台结果的收取与保存前的步骤。

use super::*;

impl App {
    /// 等待后台格式化完成并处理结果，最长等待 20 秒；没有正在进行的格式化时立即返回。
    ///
    /// 测试中没有事件循环。
    pub(in crate::app) fn wait_formatting(&mut self) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.format.running.is_empty() && Instant::now() < end {
            let id = if let Some((id, token)) = self
                .format
                .running
                .iter()
                .find_map(|r| r.lsp.as_ref().map(|c| (r.id, c.token)))
            {
                self.lsp_hub().borrow_mut().drain(None);
                self.receive_lsp();
                self.poll_formatting();
                self.format_progress_tick(Instant::now());
                if self.lsp_task_index(token).is_some() {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                id
            } else {
                let Ok((id, result)) = self
                    .format
                    .receiver
                    .recv_timeout(end.saturating_duration_since(Instant::now()))
                else {
                    return;
                };
                self.formatting_done(id, result);
                id
            };
            if !self
                .format
                .running
                .iter()
                .any(|r| r.id == id && r.sections.is_some())
            {
                break;
            }
        }
    }

    /// 返回正在后台格式化的文件数。
    pub(in crate::app) fn formatting_count(&self) -> usize {
        self.format.running.len()
    }
}
