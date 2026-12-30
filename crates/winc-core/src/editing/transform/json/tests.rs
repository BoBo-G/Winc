//! 美化与压缩 JSON 的测试：记号逐字节保留、缩进与换行、转换范围的确定，以及各种无效的写法。

use ropey::Rope;

use super::*;
use crate::editing::edit::History;

/// 按 `layout` 转换 `text` 中 `selection` 范围的 JSON（每级缩进两个空格，换行为 `\n`），
/// 返回转换后的文本和选区；内容已是该排版时返回 `Ok(None)`。
///
/// 撤销后必须还原为原文，否则断言失败。
fn convert(
    text: &str,
    selection: Selection,
    layout: JsonLayout,
) -> Result<Option<(String, Selection)>, JsonError> {
    let mut rope = Rope::from_str(text);
    let Some(transaction) = reformat_json(&rope, selection, layout, "  ", "\n", true)? else {
        return Ok(None);
    };
    transaction.apply(&mut rope);
    let after = rope.to_string();
    let mut history = History::default();
    history.push(transaction.clone());
    history.undo(&mut rope).unwrap();
    assert_eq!(rope.to_string(), text, "撤销后应恢复原文");
    Ok(Some((after, transaction.after)))
}

/// 美化 `text` 中 `selection` 范围的 JSON，返回转换后的文本；内容没有变化时返回原文。
fn pretty(text: &str, selection: Selection) -> Result<String, JsonError> {
    let converted = convert(text, selection, JsonLayout::Pretty)?;
    Ok(converted.map_or_else(|| text.to_owned(), |(after, _)| after))
}

/// 压缩 `text` 中 `selection` 范围的 JSON，返回转换后的文本；内容没有变化时返回原文。
fn compact(text: &str, selection: Selection) -> Result<String, JsonError> {
    let converted = convert(text, selection, JsonLayout::Compact)?;
    Ok(converted.map_or_else(|| text.to_owned(), |(after, _)| after))
}

/// 返回选中整个 `text` 的选区。
fn all(text: &str) -> Selection {
    Selection::new(0, text.chars().count())
}

#[test]
fn pretty_and_compact_keep_every_token_verbatim() {
    // 键的顺序不变；超出 `f64` 精度的整数、小数末尾的 0、转义原样保留；空的容器不换行。
    let source =
        r#"{"b":1,"a":[1,2.50,{"x":null}],"n":12345678901234567890,"s":"é\"\\","e":{},"l":[]}"#;
    let expected = r#"{
  "b": 1,
  "a": [
    1,
    2.50,
    {
      "x": null
    }
  ],
  "n": 12345678901234567890,
  "s": "é\"\\",
  "e": {},
  "l": []
}"#;
    let converted = convert(source, all(source), JsonLayout::Pretty).unwrap();
    let length = expected.chars().count();
    assert_eq!(
        converted,
        Some((expected.to_owned(), Selection::new(0, length)))
    );
    // 压缩是美化的逆过程；字符串中的空白不动。
    assert_eq!(compact(expected, all(expected)).unwrap(), source);
    let spaced = "[ \"a b\" ,\t{ \"c\" :\r\n 1 } ]";
    assert_eq!(compact(spaced, all(spaced)).unwrap(), "[\"a b\",{\"c\":1}]");
    // 已是目标排版时不产生修改。
    assert_eq!(
        convert(expected, all(expected), JsonLayout::Pretty),
        Ok(None)
    );
    assert_eq!(convert(source, all(source), JsonLayout::Compact), Ok(None));
    // 单独的标量也是有效的 JSON。
    assert_eq!(convert("\"a\"", all("\"a\""), JsonLayout::Pretty), Ok(None));
}

#[test]
fn invalid_json_reports_where_it_goes_wrong() {
    let invalid = |text: &'static str, needle: &str| {
        let at = text.find(needle).unwrap();
        (
            text,
            Err::<String, _>(JsonError::Invalid(text[..at].chars().count())),
        )
    };
    // 位置按字符计，不按字节计。
    for (text, error) in [
        invalid("{\"名称\":1,}", "}"),
        invalid("[01]", "1"),
        invalid("[1.]", "]"),
        invalid("[.5]", "."),
        invalid("[+1]", "+"),
        invalid("[-a]", "a"),
        invalid("[1e]", "]"),
        invalid("['a']", "'"),
        invalid("[tru]", "]"),
        invalid("[NaN]", "N"),
        invalid("[\"a\tb\"]", "\t"),
        invalid("[\"\\x\"]", "x"),
        invalid("[\"\\u12G4\"]", "G"),
        invalid("{\"a\" 1}", "1"),
        invalid("{1:2}", "1"),
        invalid("[1 2]", "2"),
        invalid("[1,]", "]"),
        invalid("{\"a\":1} x", "x"),
        invalid("[1] // note", "//"),
    ] {
        assert_eq!(pretty(text, all(text)), error, "{text}");
    }
    for text in ["{\"a\":", "[1, 2", "\"abc", "[\"\\u12", "[-"] {
        assert_eq!(
            pretty(text, all(text)),
            Err(JsonError::Incomplete),
            "{text}"
        );
    }
    assert_eq!(pretty(" \n ", all(" \n ")), Err(JsonError::NotFound));

    let deep = format!(
        "{}{}",
        "[".repeat(JSON_MAX_DEPTH),
        "]".repeat(JSON_MAX_DEPTH)
    );
    assert_eq!(compact(&deep, all(&deep)).unwrap(), deep);
    let deeper = format!("[{deep}]");
    assert_eq!(compact(&deeper, all(&deeper)), Err(JsonError::TooDeep));
}

#[test]
fn measured_bytes_match_the_transaction_without_materializing_expansion() {
    for (source, selection) in [
        ("  { \"中\" : [ 0, 1 ] }  ", Selection::point(3)),
        ("\tother [ 0,1 ] ok", Selection::new(7, 14)),
        ("  { \"x\":0 }", Selection::new(0, 11)),
    ] {
        let rope = Rope::from_str(source);
        for layout in [JsonLayout::Pretty, JsonLayout::Compact] {
            let bytes = json_output_bytes(&rope, selection, layout, "\t", "\r\n", true).unwrap();
            let transaction = reformat_json(&rope, selection, layout, "\t", "\r\n", true)
                .unwrap()
                .unwrap();
            assert_eq!(bytes, transaction.changes[0].inserted.len() as u64);
        }
    }
    // 约 100 KiB 的行首缩进与数万个成员足以把候选放大到 4 GiB 以上。
    let prefix = " ".repeat(100_000);
    let raw = format!("{prefix}[{}0]", "0,".repeat(50_000));
    let size = json_output_bytes(
        &Rope::from_str(&raw),
        all(&raw),
        JsonLayout::Pretty,
        "  ",
        "\n",
        true,
    )
    .unwrap();
    assert!(size > 4 << 30);
}

#[test]
fn an_expanding_outer_value_is_only_materialized_when_valid() {
    let base = " ".repeat(8192);
    let prefix = format!("{base}[[0],{}", "0,".repeat(256));
    let good = format!("{prefix}0]");
    let rope = Rope::from_str(&good);
    let found = find::<true>(&rope, all(&good), JsonLayout::Pretty, "  ", "\n", true).unwrap();
    assert!(found.output.deferred);
    let transaction = reformat_json(&rope, all(&good), JsonLayout::Pretty, "  ", "\n", true)
        .unwrap()
        .unwrap();
    assert_eq!(
        found.output.bytes,
        transaction.changes[0].inserted.len() as u64
    );
    assert_eq!(transaction.changes[0].removed, &good[base.len()..]);

    // 外层在末尾出错，光标所在的内层仍能独立转换。
    let bad = format!("{prefix}]");
    let rope = Rope::from_str(&bad);
    let caret = Selection::point(base.len() + 1);
    let transaction = reformat_json(&rope, caret, JsonLayout::Pretty, "  ", "\n", true)
        .unwrap()
        .unwrap();
    assert_eq!(transaction.changes[0].removed, "[0]");
    assert_eq!(
        transaction.changes[0].inserted,
        format!("[\n{base}  0\n{base}]")
    );
}
