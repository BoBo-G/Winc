//! 快照的测试：还原后的终端与原来的终端内容和状态相同，处理之后的输出结果也相同。

use super::*;

/// shell 集成上报命令开始时附带的随机数。
const NONCE: &str = "0123456789abcdef";

/// 返回一个终端可以观察到的全部内容。
fn state(t: &mut Terminal) -> (String, String, String) {
    let blocks = t.take_blocks().unwrap_or_default().into_iter();
    let blocks: Vec<_> = blocks
        .map(|block| (block.prompt, block.output, block.end, block.text, block.cwd))
        .collect();
    let lines = t.history(0, u64::MAX);
    let mut frame = t.take_frame().expect("有变化的帧");
    (frame.cleared, frame.full) = (0, true);
    let sgr = |lines: &[crate::protocol::Line]| lines.iter().map(|l| format!("{l:?}\n")).collect();
    let screen: Vec<_> = frame.lines.drain(..).map(|(_, line)| line).collect();
    let text: String = sgr(&screen);
    (
        format!("{frame:?}\n{text}"),
        sgr(&lines.1),
        format!("{blocks:?}"),
    )
}

#[test]
fn a_restored_terminal_matches_the_original() {
    let run = |cmd: &str, out: &str| {
        let arg = cmd.replace(' ', "%20");
        format!(
            "\x1b]7;file://h/tmp/a%20b\x07\x1b]133;A;redraw=last\x07$ \x1b]133;B\x07{cmd}\r\n\
             \x1b]133;C;nonce={NONCE};cmdline_url={arg}\x07{out}\x1b]133;D;3;nonce={NONCE}\x07"
        )
    };
    let shell = [
        run(
            "ls -l",
            "\x1b[1;31mred\x1b[0m \x1b]8;;http://a/;b\x07link\x1b]8;;\x07\r\n",
        ),
        run("seq", "1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n"),
        run(
            "wrap",
            "这是一行写满之后会折到下一行的中文，后面还有字。\r\n",
        ),
    ]
    .concat();
    let prompt = "\x1b]133;A;redraw=last\x07$ \x1b]133;B\x07";
    let more = "x\x0eq\x0fq\x1b8y\r\n\n\n\nz\x1b[?6lw\x1b[?1049lend\r\nnext";
    for (tail, name) in [
        (format!("{prompt}typed"), "提示符"),
        // 写满一行后光标停在行末，标题、制表位和滚动区域都改过。
        (
            format!(
                "{prompt}\x1b]2;a;b\x07\x1b[3g\x1b[5G\x1bH\x1b[2;4r\x1b[4;1H12345678901234567890"
            ),
            "行末",
        ),
        // 全屏程序：备用屏、保存的光标、鼠标、键盘协议、光标形状和字符集。
        (
            "\x1b7\x1b[?1049h\x1b[2J\x1b[44mpanel\x1b[2;3H\x1b[7m\x1b7\x1b[0m\x1b[?1002;1006;2004h\
             \x1b[?7;25l\x1b[>1u\x1b[5 q\x1b(0lqk\x1b[2;5r\x1b[?6h\x1b[3;4H\x1b[32m"
                .to_owned(),
            "全屏",
        ),
    ] {
        let mut old = Terminal::new(20, 6, 100);
        old.set_nonce(NONCE.into());
        old.feed(format!("{shell}{tail}").as_bytes());
        let mut new = Terminal::new(20, 6, 100);
        new.set_nonce(NONCE.into());
        new.restore(&old.snapshot());
        assert_eq!(state(&mut new), state(&mut old), "{name}");
        old.feed(more.as_bytes());
        new.feed(more.as_bytes());
        assert_eq!(state(&mut new).0, state(&mut old).0, "{name}之后");
    }
}
