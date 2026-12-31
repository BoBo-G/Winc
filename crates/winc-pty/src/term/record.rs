//! 保存终端最近的输出：主屏幕和回滚缓冲末尾的行写成带样式的字节，新建终端时先写进去，
//! 重新打开时接着看到上次的内容。

use std::collections::HashMap;

use super::Terminal;
use super::perform::sgr_params;
use super::width::cells;
use crate::protocol::{Attrs, Line, Marks, Style};

/// 最多保存的行数（行）：主屏幕连同回滚缓冲末尾的这些行。
const RECORD_LINES: usize = 1000;
/// 最多保存的字节数（1 MiB）：超过时去掉最早的行，个别很长的行不会使文件过大。
const RECORD_BYTES: usize = 1 << 20;

impl Terminal {
    /// 返回最近的输出写成的字节：主屏幕和回滚缓冲末尾的行，不含备用屏（全屏程序的画面），
    /// 最多 1000 行、1 MiB。
    ///
    /// 用 SGR 设置样式；软换行的行直接接下一行，其余行之间是 CR LF，写进宽度不同的终端时按新的
    /// 宽度折行。末尾的空行不写；最后一个提示符之后没有命令输出（shell 在等输入）时，从该提示符
    /// 起都不写：新的 shell 会重新显示提示符。没有可写的内容时返回空。
    pub fn recent_output(&self) -> Vec<u8> {
        let emu = &self.emu;
        let (_, end) = emu.history.range();
        let (_, mut lines) = emu
            .history
            .get(end.saturating_sub(RECORD_LINES as u64), end);
        lines.extend(emu.primary.rows.iter().map(|row| row.to_line()));
        let prompt = lines
            .iter()
            .rposition(|line| line.marks.flags & Marks::PROMPT != 0);
        if let Some(at) = prompt
            && !lines[at..]
                .iter()
                .any(|line| line.marks.flags & Marks::OUTPUT != 0)
        {
            lines.truncate(at);
        }
        while lines.last().is_some_and(|line| line.trimmed().is_empty()) {
            lines.pop();
        }
        let from = lines.len().saturating_sub(RECORD_LINES);
        let texts: Vec<String> = (lines[from..].iter())
            .map(|line| {
                let end = if line.wrapped { "" } else { "\r\n" };
                line_bytes(line, &HashMap::new()) + end
            })
            .collect();
        let mut total: usize = texts.iter().map(String::len).sum();
        let mut first = 0;
        while total > RECORD_BYTES {
            total -= texts[first].len();
            first += 1;
        }
        texts[first..].concat().into_bytes()
    }
}

/// 返回一行写成的文字：从默认样式开始，样式变化处写 SGR，结束时回到默认样式，各行可以单独
/// 去掉。
///
/// `links` 是超链接的编号和地址，不在其中的链接不写。宽字符换到下一行时留下的填充格不写，按新的
/// 宽度重新折行。
pub(super) fn line_bytes(line: &Line, links: &HashMap<u16, &str>) -> String {
    let mut out = String::new();
    let mut runs = line.runs.iter().peekable();
    let (mut pen, mut style) = (Style::default(), Style::default());
    let mut col = 0;
    for (c, width) in cells(&line.text) {
        // 不占格的字符跟着前一个字符的样式。
        if width > 0 {
            while let Some(run) = runs.next_if(|run| usize::from(run.start) <= col) {
                style = run.style;
                if !links.contains_key(&style.link) {
                    style.link = 0;
                }
            }
            col += width;
        }
        if style.attrs.has(Attrs::FILLER) {
            continue;
        }
        if style != pen {
            out.push_str(&style_bytes(&style, pen.link, links));
            pen = style;
        }
        out.push(c);
    }
    if pen != Style::default() {
        out.push_str(&style_bytes(&Style::default(), pen.link, links));
    }
    out
}

/// 返回把画笔换成 `style` 的序列。`link` 是换之前的链接，变化时才写链接的序列。
pub(super) fn style_bytes(style: &Style, link: u16, links: &HashMap<u16, &str>) -> String {
    let mut out = format!("\x1b[{}m", sgr_params(style));
    if style.link != link {
        let uri = links.get(&style.link).copied().unwrap_or_default();
        out.push_str(&format!("\x1b]8;;{uri}\x1b\\"));
    }
    out
}

#[cfg(test)]
mod tests;
