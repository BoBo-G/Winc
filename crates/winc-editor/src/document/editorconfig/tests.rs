//! `editorconfig` 的测试：通配模式的匹配规则、逐级向上查找与优先级、只写一半的缩进设置、
//! 保存前的清理。

use std::fs;

use super::*;

/// 设置中的保存清理（#1237）：`.editorconfig` 没写的项按设置；Markdown 不删行尾空白（行尾两个
/// 空格表示换行），`.editorconfig` 写了的以它为准。
#[test]
fn save_defaults_fill_in_what_editorconfig_leaves_unset() {
    let dir = crate::test_util::scratch("tidy-defaults");
    let on = SaveDefaults {
        trim_trailing_whitespace: true,
        insert_final_newline: true,
    };
    let tidied = |name: &str, text: &str| {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        let mut doc = crate::Document::open(crate::DocumentId(1), path).unwrap();
        doc.tidy_for_save(None, false, on);
        doc.text_range(0, 100).unwrap()
    };
    assert_eq!(tidied("a.py", "a = \nb"), "a =\nb\n");
    assert_eq!(tidied("a.md", "a  \nb"), "a  \nb\n");
    fs::write(
        dir.join(".editorconfig"),
        "root = true\n[*]\ntrim_trailing_whitespace = false\ninsert_final_newline = false\n",
    )
    .unwrap();
    assert_eq!(tidied("b.py", "a = \nb"), "a = \nb");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn save_checks_only_the_ranges_in_the_matching_alternative() {
    let dir = crate::test_util::scratch("editorconfig-range-alternatives");
    fs::write(
        dir.join(".editorconfig"),
        "root = true\n[*]\ntrim_trailing_whitespace = true\n\
         [{README,chapter{1..3},appendix{4..6}}.md]\ntrim_trailing_whitespace = false\n",
    )
    .unwrap();
    for (name, preserve) in [
        ("README.md", true),
        ("chapter2.md", true),
        ("appendix5.md", true),
        ("chapter5.md", false),
        ("appendix2.md", false),
    ] {
        let path = dir.join(name);
        let original = "first  \nsecond\n";
        fs::write(&path, original).unwrap();
        let mut doc = crate::Document::open(crate::DocumentId(1), path.clone()).unwrap();
        doc.tidy_for_save(None, false, SaveDefaults::default());
        doc.save().unwrap();
        let expected = if preserve {
            original
        } else {
            "first\nsecond\n"
        };
        assert_eq!(fs::read_to_string(path).unwrap(), expected, "{name}");
    }
    fs::remove_dir_all(dir).unwrap();
}
