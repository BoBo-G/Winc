//! 分段格式化。每次只向工具提交一段，全部应答后再把修改作为一次编辑应用。

use std::ops::Range;

use super::*;

/// 各段使用同一版本的字符偏移。从文末开始处理，已收集的修改按位置从后向前排列。
#[derive(Debug, Clone)]
pub(in crate::app) struct Sections {
    pub(super) revision: u64,
    ranges: Vec<Range<usize>>,
    index: usize,
    changes: Vec<Change>,
    lines: usize,
    started: Option<Instant>,
}

/// 手动格式化与保存前格式化的时限。
fn time_limit(save: bool) -> Duration {
    if save { SAVE_TIMEOUT } else { TIMEOUT }
}

/// 所有区段共用首次启动工具的时间，等待用户授权的时间不计入首段。
pub(super) fn timing(save: bool, sections: Option<&Sections>) -> (Instant, Duration) {
    let started = sections
        .and_then(|s| s.started)
        .unwrap_or_else(Instant::now);
    (started, time_limit(save))
}

impl Sections {
    /// 当前交给工具的区段。
    pub(super) fn current(&self) -> Range<usize> {
        self.ranges[self.index].clone()
    }

    /// 收集本段的结果。还有未处理的区段时返回真，最后一段完成时把全部修改放回结果。
    pub(super) fn advance(
        &mut self,
        result: &mut Formatted,
        started: Instant,
        save: bool,
    ) -> Result<bool, FormatError> {
        if self.ranges.len() == 1 {
            return Ok(false);
        }
        let range = self.current();
        // 按行比较产生的修改会带上行末未变的换行符。跨出本段的修改不能和其他段安全合并。
        for change in &result.changes {
            let removed = ["\r\n", "\n", "\r"]
                .into_iter()
                .filter(|ending| change.inserted.ends_with(ending))
                .find_map(|ending| change.removed.strip_suffix(ending))
                .unwrap_or(&change.removed);
            if change.start < range.start || change.start + removed.chars().count() > range.end {
                return Err(FormatError::Unavailable(t!(
                    "format-no-range",
                    tool = result.tool.as_str()
                )));
            }
        }
        self.changes.append(&mut result.changes);
        self.lines += result.lines;
        if self.index == 0 {
            result.changes = std::mem::take(&mut self.changes);
            result.lines = self.lines;
            return Ok(false);
        }
        self.started = Some(started);
        let timeout = time_limit(save);
        if started.elapsed() >= timeout {
            let count = timeout.as_secs();
            return Err(FormatError::Failed(t!(
                "format-timeout",
                tool = result.tool.as_str(),
                count = count
            )));
        }
        self.index -= 1;
        Ok(true)
    }
}

impl App {
    /// 格式化按位置排列的各组行。相邻或重叠的行已由命令合并。
    pub(in crate::app) fn format_lines(&mut self, groups: Vec<(usize, usize)>) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        let text = doc.text();
        let last_line = text.line_count().saturating_sub(1);
        let ranges = groups
            .into_iter()
            .map(|(first, last)| {
                text.line_start(first.min(last_line))..text.line_end(last.min(last_line))
            })
            .collect();
        self.format_current(ranges);
    }

    /// 格式化当前文档。空列表表示全文。
    pub(super) fn format_current(&mut self, ranges: Vec<Range<usize>>) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        let id = doc.id;
        let sections = ranges.len().checked_sub(1).map(|index| {
            Box::new(Sections {
                revision: doc.revision,
                ranges,
                index,
                changes: Vec::new(),
                lines: 0,
                started: None,
            })
        });
        if let Err(e) = self.start(Task::Format, id, false, sections) {
            self.task_failed(Task::Format, id, &e);
        }
    }
}
