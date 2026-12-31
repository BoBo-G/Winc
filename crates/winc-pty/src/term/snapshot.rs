//! 终端的快照：把屏幕、回滚缓冲、命令块和模式写成控制序列，写进同样大小的新终端后还原。

use std::collections::HashMap;
use std::fmt::Write as _;

use super::record::{line_bytes, style_bytes};
use super::{Emulator, Saved, Screen, Terminal};
use crate::protocol::{CursorShape, Marks, Modes, Style};

/// 回滚缓冲写成的字节数上限（8 MiB）：超过时去掉最早的行，为协议的消息上限留出余量。
const HISTORY_BYTES: usize = 8 << 20;

/// 字符集换回 ASCII、使用 G0。
const ASCII: &str = "\x1b(B\x1b)B\x0f";

impl Terminal {
    /// 返回还原当前状态的字节，接收的终端须与本终端大小相同、带有相同的随机数，并且没有写入过
    /// 内容。
    ///
    /// 图片和程序报告的状态不包含在内。
    pub fn snapshot(&self) -> Vec<u8> {
        self.emu.snapshot().into_bytes()
    }

    /// 写入 [`Self::snapshot`] 返回的字节。命令的运行时长不包含在内，不按写入的时刻计算。
    pub fn restore(&mut self, snapshot: &[u8]) {
        self.feed(snapshot);
        self.emu.blocks.forget_times();
    }

    /// 命令块、`$BROWSER` 助手和 `GIT_EDITOR` 助手的随机数。
    pub fn nonces(&self) -> [Option<String>; 3] {
        let emu = &self.emu;
        [&emu.nonce, &emu.browser_nonce, &emu.editor_nonce].map(Clone::clone)
    }
}

impl Emulator {
    fn snapshot(&self) -> String {
        let links: HashMap<u16, &str> = (self.links.ids.iter())
            .map(|(uri, &id)| (id, uri.as_str()))
            .collect();
        let mut out = self.main_screen(&links);
        self.screen_state(&self.primary, &links, &mut out);
        if self.alt {
            out.push_str("\x1b[?1047h");
            for (at, row) in self.alternate.rows.iter().enumerate() {
                let line = line_bytes(&row.to_line(), &links);
                let _ = write!(out, "\x1b[{}H{line}", at + 1);
            }
            self.screen_state(&self.alternate, &links, &mut out);
        }

        for title in self.titles.iter().chain([&self.title]) {
            if !title.is_empty() {
                let _ = write!(out, "\x1b]2;{title}\x1b\\");
            }
            out.push_str("\x1b[22t");
        }
        out.push_str("\x1b[23t");
        directory(&self.blocks.cwd, &mut out);

        out.push_str("\x1b[3g");
        for (col, _) in self.tabs.iter().enumerate().filter(|(_, on)| **on) {
            let _ = write!(out, "\x1b[{}G\x1bH", col + 1);
        }
        for mode in [
            1, 5, 7, 25, 66, 1000, 1002, 1003, 1004, 1006, 1007, 2004, 2031,
        ] {
            let on = self.private_mode_state(mode) == 1;
            let _ = write!(out, "\x1b[?{mode}{}", if on { 'h' } else { 'l' });
        }
        if self.modes.has(Modes::NEWLINE) {
            out.push_str("\x1b[20h");
        }
        if let Some(shape) = self.shape {
            let shape = match shape {
                CursorShape::Block => 2,
                CursorShape::Underline => 4,
                CursorShape::Bar => 6,
            };
            let _ = write!(out, "\x1b[{shape} q");
        }
        if let Some(blink) = self.blink {
            let _ = write!(out, "\x1b[?12{}", if blink { 'h' } else { 'l' });
        }
        if (self.top, self.bottom) != (0, self.rows) {
            let _ = write!(out, "\x1b[{};{}r", self.top + 1, self.bottom);
        }
        if self.origin {
            out.push_str("\x1b[?6h");
        }
        let (row, col) = self.report_position();
        let _ = write!(out, "\x1b[{row};{col}H");
        // 重写整行，光标停在写满的行末，下一个字从新的一行开始。
        let cursor = self.cursor();
        if cursor.pending_wrap {
            let line = self.screen().rows[cursor.row].to_line();
            let _ = write!(out, "\r{}", line_bytes(&line, &links));
        }
        if self.insert {
            out.push_str("\x1b[4h");
        }
        out.push_str(&style_bytes(&self.pen, 0, &links));
        charsets(self.charsets, self.shift_out, &mut out);
        out
    }

    /// 回滚缓冲和主屏的各行，连同行上的命令标记。
    fn main_screen(&self, links: &HashMap<u16, &str>) -> String {
        let (first, end) = self.history.range();
        let (_, mut lines) = self.history.get(first, end);
        lines.extend(self.primary.rows.iter().map(|row| row.to_line()));
        let screen = lines.len() - self.primary.rows.len();

        let mut texts = Vec::with_capacity(lines.len());
        let mut block = None;
        let mut wrapped = false;
        for (at, line) in lines.iter().enumerate() {
            let mut text = line_bytes(line, links);
            // 上一行写满后光标仍停在它的末尾，写入一个字才折到这一行。
            if wrapped && line.text.is_empty() {
                text.push(' ');
            }
            self.marks(line.marks, &mut block, &mut text);
            if !line.wrapped && at + 1 < lines.len() {
                text.push_str("\r\n");
            }
            wrapped = line.wrapped;
            texts.push(text);
        }
        let mut from = screen;
        let mut left = HISTORY_BYTES;
        while from > 0 && texts[from - 1].len() <= left {
            from -= 1;
            left -= texts[from].len();
        }
        texts[from..].concat()
    }

    /// 写出一行上的标记 `marks`，`block` 是其中的提示符所属的块。
    ///
    /// 同一行上的标记按 C、D、A、B 的顺序记下，见 `blocks::collect`。
    fn marks(&self, marks: Marks, block: &mut Option<u32>, out: &mut String) {
        let nonce = self.nonce.as_deref();
        let info = |id: &Option<u32>| id.and_then(|id| self.blocks.info(id));
        if marks.flags & Marks::OUTPUT != 0 {
            let (text, cwd) = info(block).unwrap_or_default();
            directory(cwd, out);
            out.push_str("\x1b]133;C");
            if let Some(nonce) = nonce.filter(|_| self.verified || !text.is_empty()) {
                let _ = write!(out, ";nonce={nonce};cmdline_url=");
                escape(text.as_bytes(), out);
            }
            out.push_str("\x1b\\");
        }
        if marks.flags & Marks::DONE != 0 {
            let _ = write!(out, "\x1b]133;D;{}", marks.exit);
            if let Some(nonce) = nonce {
                let _ = write!(out, ";nonce={nonce}");
            }
            out.push_str("\x1b\\");
        }
        if marks.flags & Marks::PROMPT != 0 {
            *block = Some(marks.block);
            directory(info(block).unwrap_or_default().1, out);
            let redraw = match self.blocks.redraw {
                super::Redraw::None => "0",
                super::Redraw::All => "1",
                super::Redraw::Last => "last",
            };
            let signed = if self.signed_end { ";signed=1" } else { "" };
            let _ = write!(out, "\x1b]133;A;redraw={redraw}{signed}\x1b\\");
        }
        if marks.flags & Marks::COMMAND != 0 {
            out.push_str("\x1b]133;B\x1b\\");
        }
    }

    /// 写出一个屏幕保存的光标、键盘协议的状态和光标位置，此时画笔、字符集和滚动区域都是默认的。
    fn screen_state(&self, screen: &Screen, links: &HashMap<u16, &str>, out: &mut String) {
        if let Some(saved) = &screen.saved {
            let Saved {
                pos,
                pen,
                origin,
                charsets: sets,
                shift_out,
            } = saved;
            if *origin {
                out.push_str("\x1b[?6h");
            }
            let _ = write!(out, "\x1b[{};{}H", pos.row + 1, pos.col + 1);
            out.push_str(&style_bytes(pen, 0, links));
            charsets(*sets, *shift_out, out);
            out.push_str("\x1b7\x1b[?6l");
            out.push_str(&style_bytes(&Style::default(), pen.link, links));
            out.push_str(ASCII);
        }
        for flags in &screen.keyboard {
            let _ = write!(out, "\x1b[>{flags}u");
        }
        if screen.modify_other_keys != 0 {
            let _ = write!(out, "\x1b[>4;{}m", screen.modify_other_keys);
        }
        let _ = write!(
            out,
            "\x1b[{};{}H",
            screen.cursor.row + 1,
            screen.cursor.col + 1
        );
    }
}

/// 写出 G0、G1 的字符集和是否使用 G1。
fn charsets(sets: [bool; 2], shift_out: bool, out: &mut String) {
    for (at, on) in ['(', ')'].into_iter().zip(sets) {
        let _ = write!(out, "\x1b{at}{}", if on { '0' } else { 'B' });
    }
    out.push(if shift_out { '\x0e' } else { '\x0f' });
}

/// 写出当前目录（OSC 7），空的不写。Windows 路径写成 Git for Windows 中的写法。
fn directory(path: &[u8], out: &mut String) {
    if path.is_empty() {
        return;
    }
    out.push_str("\x1b]7;file://");
    if path.starts_with(b"/") {
        escape(path, out);
    } else {
        let text = String::from_utf8_lossy(path);
        let posix = crate::msys::posix_path(&text).unwrap_or_else(|| text.replace('\\', "/"));
        escape(posix.as_bytes(), out);
    }
    out.push_str("\x1b\\");
}

/// 百分号转义，保留字母、数字和路径中常见的符号。
fn escape(bytes: &[u8], out: &mut String) {
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

#[cfg(test)]
mod tests;
