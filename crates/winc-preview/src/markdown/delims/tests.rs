//! `delims` 的测试：LaTeX 定界符换成 `$$`、跳过的地方，以及解析出的公式。

use super::*;

#[test]
fn leading_greater_than_stays_in_display_math() {
    use crate::markdown::{Block, parse};

    let tex = "\\boxed{\nx\n>10^{-12}\n}";
    let doc = parse(&format!("$$\n{tex}\n$$\n> quote\n"));
    assert!(matches!(
        doc.blocks.as_slice(),
        [Block::Math(body, _), Block::Quote(..)] if body == tex
    ));

    // 第一层引用来自公式的起始行，后面的两个大于号都是公式内容。
    let doc = parse("> $$\n> x\n> >> y$$\n");
    let [Block::Quote(_, inner)] = doc.blocks.as_slice() else {
        panic!("expected one blockquote");
    };
    assert!(matches!(inner.as_slice(), [Block::Math(body, _)] if body == "x\n>> y"));
}

#[test]
fn unclosed_display_math_does_not_swallow_a_quote() {
    use crate::markdown::{Block, parse};

    for input in [
        "$$\nx\n> quote\n",
        "$$\nx\n> quote\n> \\$$\n",
        "$$\nx\n> quote\n> `$$`\n",
    ] {
        let doc = parse(input);
        assert!(matches!(
            doc.blocks.as_slice(),
            [Block::Paragraph(_), Block::Quote(..)]
        ));
    }

    let doc = parse("    $$\n    x\n> quote\n> $$y$$\n");
    assert!(matches!(
        doc.blocks.as_slice(),
        [Block::Code { .. }, Block::Quote(_, inner)]
            if matches!(inner.as_slice(), [Block::Paragraph(_), Block::Math(tex, _)] if tex == "y")
    ));
}

#[test]
fn unclosed_openers_only_search_their_paragraph() {
    // 很多没有收尾的 `\[`：每个只在自己那一段里找，不扫到文末。
    let line = "\\[1] 参考文献\n\n";
    let text = line.repeat(20_000);
    let started = std::time::Instant::now();
    assert!(matches!(mask(&text), Cow::Borrowed(_)));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // 收尾在下一段的不算。
    assert_eq!(mask("\\(x\n\ny\\)"), "\\(x\n\ny\\)");
    assert_eq!(mask("\\begin{equation"), "\\begin{equation");
}
