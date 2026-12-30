//! Helix 键位的测试：按键前后的文本与各选区。

mod common;

use common::{TestHost, feed};
use winc_core::Selection;
use winc_vim::{Host, Shared, Vim};

/// 解析标记：`‹›` 是选区，`«»` 是主选区，光标都在末端。
fn parse(marked: &str) -> (String, Vec<Selection>, usize) {
    let (mut text, mut all, mut primary, mut start) = (String::new(), Vec::new(), 0, 0);
    for c in marked.chars() {
        let len = text.chars().count();
        match c {
            '‹' => start = len,
            '«' => (start, primary) = (len, all.len()),
            '›' | '»' => all.push(Selection::new(start, len)),
            c => text.push(c),
        }
    }
    (text, all, primary)
}

/// 按 [`parse`] 的标记写出文本与选区。光标标出所在的字符。
fn show(host: &TestHost) -> String {
    let text: Vec<char> = host.text().chars().collect();
    let primary = host.selection();
    let (mut out, mut at) = (String::new(), 0);
    for s in host.selections() {
        let to = s.to().max((s.from() + 1).min(text.len()));
        let (open, close) = if s == primary {
            ('«', '»')
        } else {
            ('‹', '›')
        };
        out.extend(&text[at..s.from()]);
        out.push(open);
        out.extend(&text[s.from()..to]);
        out.push(close);
        at = to;
    }
    out.extend(&text[at..]);
    out
}

/// 各条命令改动的恰好是选中的文本，改动之后的选区也正确。
#[test]
fn commands_act_on_every_selection() {
    for (before, keys, after) in [
        ("«f»oo bar", "wd", "«b»ar"),
        ("«f»oo.a bar", "vWd", "«b»ar"),
        ("«a»b\ncxd", "fxd", "«d»"),
        ("a«b»\ncd\ne", "xxd", "«e»"),
        ("«foo»A‹foo›BCDE", "c<Esc>uUd", "«C»DE"),
        ("a«(») b‹(›one)", "mi(dud", "a(«)» b(‹)›"),
        ("foo«(»)", "mi(cX<Esc>ud", "foo(«)»"),
        ("«ab»c ‹bc›", "sbc<CR>d", "abc «»"),
        ("«ab» ‹cd›", r#""ay,"by%s[a-z]+<CR>"aR"#, "«ab» ‹cd›"),
        ("«foo bar foo»", "sfoo<CR>cx<Esc>", "x« »bar x‹›"),
        ("«a, b, c»", "S, <CR>rx", "«x», ‹x›, ‹x›"),
        ("«a»b\ncd\nef", "CCd", "‹b›\n‹d›\n«f»"),
        ("«ab» ‹cd›", "yp", "ab«ab» cd‹cd›"),
        ("a«b»\ncd", "xyp", "ab\n«ab\n»cd"),
        ("«ab» cd", "yeR", "ab«ab»"),
        ("«ab» ‹cd›", "axy<Esc>", "«abxy» ‹cdxy›"),
        ("a«b»\ncd", "xcx<Esc>", "x«\n»cd"),
        ("a«b»\n‹c›d", "ox<Esc>", "ab\nx«\n»cd\nx‹›"),
        ("«ab»c", "cx<Esc>.", "xx«»"),
        ("a«b»\n  cd", "J", "a«b» cd"),
        ("x(a «b» c)", "mi(d", "x(«)»"),
        ("(a«b»)", "mr([", "[a«b»]"),
        ("«ab» ‹cd›", "ms(", "«(ab)» ‹(cd)›"),
        ("a «=» 1\nbcd ‹=› 2", "&", "a   «=» 1\nbcd ‹=› 2"),
        ("«a» foo Foo", "/foo<CR>nd", "a foo «»"),
        ("«a»b\nab\nab", "QxdQq", "«a»b"),
        ("«ab» ‹cd› e", "du", "«ab» ‹cd› e"),
        ("«ab» ‹cd› e", "cx<Esc>u", "«ab» ‹cd› e"),
        ("«ab» ‹cd› e", "ax<C-g>uy<Esc>uu", "«ab» ‹cd› e"),
        ("«ab» ‹cd› e", "~uwU", "«AB» ‹CD› e"),
    ] {
        let (text, all, primary) = parse(before);
        let mut host = TestHost::new(&text);
        let (mut vim, mut shared) = (Vim::default(), Shared::default());
        host.set_selections(all, primary);
        vim.set_helix(true);
        vim.sync(&mut host);
        feed(&mut vim, &mut shared, &mut host, keys);
        assert_eq!((show(&host).as_str(), host.groups), (after, 0), "{keys}");
    }
}
