//! 全局搜索与跨文件替换的测试：忽略规则与 glob、大小写与全词、预览截断、结果上限、按块
//! 读取与大文件、跨行匹配，以及替换后保持编码和换行符。

use std::fs;
use std::ops::Range;
use std::path::MAIN_SEPARATOR;

use winc_core::Lines;
use winc_search::LARGE_FILE;

use super::*;
use crate::test_util::scratch;

fn write(dir: &Path, name: &str, text: &[u8]) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn query(text: &str) -> Query {
    Query {
        text: text.into(),
        ..Query::default()
    }
}

fn search(dir: &Path, query: &Query) -> ProjectSearch {
    let mut search = ProjectSearch::default();
    search.start(dir, query, Vec::new(), || {});
    search.wait();
    search
}

fn files(search: &ProjectSearch) -> Vec<&str> {
    search.results.iter().map(|f| f.relative.as_str()).collect()
}

/// 包含与排除的 glob 决定搜索和「全部替换」改动哪些文件。
#[test]
fn include_and_exclude_globs() {
    let dir = scratch("globs");
    for name in [
        "src/a.rs",
        "src/a.ts",
        "src/deep/b.rs",
        "web/src/c.ts",
        "docs/d.md",
    ] {
        write(&dir, name, b"x\n");
    }
    let mut cases = vec![
        ("*.rs", "", vec!["src/a.rs", "src/deep/b.rs"]),
        // 不含 `/` 的目录名在任意一级生效；以 `./` 开头的只从根目录起算。
        (
            "src",
            "",
            vec!["src/a.rs", "src/a.ts", "src/deep/b.rs", "web/src/c.ts"],
        ),
        ("./src", "", vec!["src/a.rs", "src/a.ts", "src/deep/b.rs"]),
        ("src/deep, docs", "", vec!["docs/d.md", "src/deep/b.rs"]),
        // 花括号内的逗号属于模式，不分隔两个模式。
        (
            "src/*.{rs,ts}, docs",
            "",
            vec!["docs/d.md", "src/a.rs", "src/a.ts"],
        ),
        // `[!!]` 中第二个 `!` 是字面量，后面的 `docs` 是独立的排除规则。
        ("", "[!!]*.ts, docs", vec!["src/a.rs", "src/deep/b.rs"]),
        ("", "*.ts, docs", vec!["src/a.rs", "src/deep/b.rs"]),
        ("src", "deep", vec!["src/a.rs", "src/a.ts", "web/src/c.ts"]),
    ];
    // Windows 上 `\` 与 `/` 同样分隔路径：从文件树「在目录中查找」时填入的就是这种写法。
    if cfg!(windows) {
        cases.push((r".\src\deep", "", vec!["src/deep/b.rs"]));
        cases.push((
            "",
            r"src\deep, docs",
            vec!["src/a.rs", "src/a.ts", "web/src/c.ts"],
        ));
    }
    for (include, exclude, expected) in cases {
        let q = Query {
            include: include.into(),
            exclude: exclude.into(),
            ..query("x")
        };
        let found = search(&dir, &q);
        assert_eq!(files(&found), expected, "{include:?} {exclude:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsaved_documents_are_searched_in_memory_and_results_are_capped() {
    let dir = scratch("dirty");
    write(&dir, "a.rs", b"old\n");
    write(&dir, "many.txt", "hit ".repeat(MAX_RESULTS + 50).as_bytes());

    // 有未保存修改的文档按内存中的内容搜索：磁盘上是 `old`，内存中第二行是 `new hit`。
    let mut found = ProjectSearch::default();
    let dirty = vec![(dir.join("a.rs"), Rope::from_str("first\nnew hit\n"))];
    found.start(&dir, &query("new"), dirty, || {});
    found.wait();
    assert_eq!(files(&found), ["a.rs"]);
    assert_eq!(found.results[0].matches[0].line, 1);
    assert!(search(&dir, &query("old")).results.len() == 1);

    // 结果超出上限时停止，并标记结果不全。
    let found = search(&dir, &query("hit"));
    assert_eq!(found.total(), MAX_RESULTS);
    assert!(found.is_truncated());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_full_result_list_is_complete_until_another_match_is_found() {
    let dir = scratch("search-limit");
    let path = dir.join("many.txt");
    let q = query("hit");
    write(&dir, "many.txt", &b"hit\n".repeat(MAX_RESULTS));
    let mut found = search(&dir, &q);
    assert_eq!(found.total(), MAX_RESULTS);
    assert!(!found.is_truncated());

    // 重搜单个文件与异步重搜一批文件共用展示上限，原有匹配也要计入。
    let fewer = Rope::from_str(&"hit\n".repeat(MAX_RESULTS - 1));
    found.refresh_file(&path, Some(&fewer));
    let extra = dir.join("extra.txt");
    found.refresh_file(&extra, Some(&Rope::from_str("hit")));
    assert_eq!(found.total(), MAX_RESULTS);
    assert!(!found.is_truncated());
    assert!(found.refresh_files([(extra.clone(), Some(Rope::from_str("hit hit")))]));
    found.wait();
    assert_eq!(found.total(), MAX_RESULTS);
    assert!(found.is_truncated());
    assert_eq!(found.results[0].matches.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_full_untitled_result_list_still_checks_the_remote_files() {
    let dir = scratch("search-remote-limit");
    let target = crate::test_util::loopback("search-remote-limit");
    let root = winc_backend::virtual_path(&target, &winc_backend::host_path::wire(&dir));
    let untitled = Untitled {
        id: DocumentId(1),
        name: "new".into(),
        text: Rope::from_str(&"hit\n".repeat(MAX_RESULTS)),
    };
    for (content, extra) in [("none", false), ("hit", true)] {
        write(&dir, "last.txt", content.as_bytes());
        let mut found = ProjectSearch::default();
        let before = winc_backend::remote::requests(&target);
        found.start_in_open(
            Some(&root),
            &query("hit"),
            vec![(root.join("last.txt"), None)],
            vec![untitled.clone()],
            || {},
        );
        found.wait();
        assert_eq!(winc_backend::remote::requests(&target) - before, 1);
        assert!(!found.remote_failed());
        assert_eq!(found.total(), MAX_RESULTS);
        assert_eq!(found.is_truncated(), extra);
        assert_eq!(found.results.len(), 1);
    }
    winc_backend::remote::disconnect(&target);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn skipped_text_files_make_local_and_remote_results_incomplete() {
    let dir = scratch("search-skipped");
    let target = crate::test_util::loopback("search-skipped");
    let remote = winc_backend::virtual_path(&target, &winc_backend::host_path::wire(&dir));
    let large = dir.join("large.txt");
    let q = query("first\nsecond");
    write(&dir, "small.txt", b"first\nsecond");
    for root in [&dir, &remote] {
        // 二进制文件不在文本搜索范围内，大小本身不应阻止其他文件的全部替换。
        fs::File::create(&large)
            .unwrap()
            .set_len(LARGE_FILE + 1)
            .unwrap();
        let mut found = search(root, &q);
        assert_eq!(found.total(), 1);
        assert!(!found.is_incomplete());

        // 同样大小的文本文件需要跨行搜索，尽管只命中小文件，结果也不能视为完整。
        write(&dir, "large.txt", &vec![b'a'; winc_search::BINARY_SNIFF]);
        fs::File::options()
            .write(true)
            .open(&large)
            .unwrap()
            .set_len(LARGE_FILE + 1)
            .unwrap();
        found.refresh_file(&root.join("large.txt"), None);
        found.wait();
        assert!(found.skipped_files());
        assert!(found.is_incomplete());
        assert!(!found.is_truncated());
        assert_eq!(found.total(), 1);
        let none = search(root, &query("absent\ntext"));
        assert_eq!(none.total(), 0);
        assert!(none.skipped_files());
        assert!(!none.remote_failed());

        // 已编辑的索引大文件不再使用磁盘旧内容；不在搜索范围内则不影响其他文件。
        write(&dir, "large.txt", b"first");
        found.unsaved_large.insert(root.join("large.txt"));
        found.start(root, &query("first"), Vec::new(), || {});
        found.wait();
        assert_eq!(files(&found), ["small.txt"]);
        assert!(found.skipped_files());

        // 收窄搜索范围后重新搜索，清除上次的遗漏标志。
        let filtered = Query {
            include: "small.txt".into(),
            ..q.clone()
        };
        found.start(root, &filtered, Vec::new(), || {});
        found.wait();
        assert_eq!(found.total(), 1);
        assert!(!found.is_incomplete());
    }
    winc_backend::remote::disconnect(&target);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn replace_in_files_keeps_encoding_and_line_endings() {
    let dir = scratch("replace");
    write(&dir, "a.txt", b"\xEF\xBB\xBFfoo1 foo2\r\nbar foo3\r\n");
    write(&dir, "gbk.txt", b"foo \xC4\xE3\n");

    let q = Query {
        regex: true,
        ..query(r"foo(\d)")
    };
    let a = &search(&dir, &q).results[0];
    assert!(a.path.ends_with("a.txt"));
    assert_eq!(
        SearchSessions::default().replace_in_file(&a.path, &q, "baz$1", &a.matches),
        Ok(3)
    );
    assert_eq!(
        fs::read(dir.join("a.txt")).unwrap(),
        b"\xEF\xBB\xBFbaz1 baz2\r\nbar baz3\r\n"
    );

    // 其他编码的文件按原编码写回，未修改的字节保持不变。
    let plain = query("foo");
    let first = [at(0, 0..3)];
    assert_eq!(
        SearchSessions::default().replace_in_file(&dir.join("gbk.txt"), &plain, "x", &first),
        Ok(1)
    );
    assert_eq!(fs::read(dir.join("gbk.txt")).unwrap(), b"x \xC4\xE3\n");

    // 无法解码的文件（UTF-8 中有非法字节）不修改，保持原样。
    let mut damaged = "中文中文中文中文中文".as_bytes().to_vec();
    damaged.splice(0..0, b"foo ".iter().copied());
    damaged.push(0xFF);
    write(&dir, "bad.txt", &damaged);
    assert!(
        SearchSessions::default()
            .replace_in_file(&dir.join("bad.txt"), &plain, "x", &first)
            .is_err()
    );
    assert_eq!(fs::read(dir.join("bad.txt")).unwrap(), damaged);

    // 已打开的文档：作为一次可撤销的修改，不写盘。
    let mut doc = Document::from_text(DocumentId(1), "foo foo\n");
    let both = [at(0, 0..3), at(0, 4..7)];
    assert_eq!(replace_in_document(&mut doc, &plain, "x", &both), Ok(2));
    assert_eq!(doc.text().substring(0, doc.text().end_pos()), "x x\n");
    doc.execute(crate::Command::Undo, 10, 4);
    assert_eq!(doc.text().substring(0, doc.text().end_pos()), "foo foo\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kept_prefix_captures_match_preview_and_saved_file() {
    let dir = scratch("replace-kept-prefix");
    let path = dir.join("input.txt");
    let prefix = "a".repeat(25);
    let long = "b".repeat(180);
    let original = format!("…{prefix}12 {prefix}34…\r\n名\t56\r\n{long}78");
    fs::write(&path, &original).unwrap();
    let mut query = query(r"(?:a{25}|名\t|b{180})\K(\d+)|(\d+)");
    query.regex = true;
    let results = search(&dir, &query);
    let hits = &results.results[0].matches;
    let preview = results.replace_preview("[$1]").unwrap();
    // 正文里的省略号和制表符不影响捕获。最后一行缺少前缀时，不把错误分支的 [] 当成结果。
    let expected = [Some("[12]"), Some("[34]"), Some("[56]"), None];
    assert_eq!(hits.len(), expected.len());
    for (hit, expected) in hits.iter().zip(expected) {
        assert_eq!(
            preview
                .apply(&hit.preview, hit.highlight.clone())
                .as_deref(),
            expected
        );
    }
    assert_eq!(
        results
            .sessions()
            .replace_in_file(&path, &query, "[$1]", hits),
        Ok(4)
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("…{prefix}[12] {prefix}[34]…\r\n名\t[56]\r\n{long}[78]")
    );
    fs::remove_dir_all(dir).unwrap();
}

/// 构造一处匹配（测试用）：只有位置，没有预览。
fn at(line: usize, cols: Range<usize>) -> LineMatch {
    LineMatch {
        line,
        cols,
        preview: String::new(),
        highlight: 0..0,
    }
}

#[test]
fn large_files_are_searched_and_replaced_too() {
    let dir = scratch("large-replace");
    let mut text = b"needle\r\n".to_vec();
    let filler = [&[b'a'; 1023][..], b"\n"].concat();
    while text.len() as u64 <= LARGE_FILE {
        text.extend_from_slice(&filler);
    }
    text.extend_from_slice(b"x needle");
    write(&dir, "big.log", &text);

    let query = query("needle");
    let found = search(&dir, &query);
    let file = &found.results[0];
    assert_eq!(file.matches.len(), 2);
    let last = text.iter().filter(|&&b| b == b'\n').count();
    assert_eq!(
        (file.matches[1].line, file.matches[1].cols.clone()),
        (last, 2..8)
    );

    let count = found
        .sessions()
        .replace_in_file(&file.path, &query, "pin", &file.matches)
        .unwrap();
    assert_eq!(count, 2);
    let after = fs::read(&file.path).unwrap();
    assert!(after.starts_with(b"pin\r\n") && after.ends_with(b"x pin"));
    assert_eq!(after.len(), text.len() - 6);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regexes_with_newlines_match_across_lines_in_every_file() {
    let dir = scratch("multiline");
    write(&dir, "crlf.txt", b"x\r\nfn a()\r\n{\r\n}");
    write(&dir, "cr.txt", "中fn b()\r{".as_bytes());
    write(&dir, "gbk.txt", b"\xD6\xD0fn c()\n{");
    write(&dir, "open.txt", b"fn d()\n{");
    let mut query = query("fn \\w+\\(\\)\\n\\{");
    query.regex = true;

    // 有未保存修改的文档按内存中的内容搜索。
    let dirty = vec![(dir.join("open.txt"), Rope::from_str("// 改过\nfn e()\r\n{"))];
    let mut found = ProjectSearch::default();
    found.start(&dir, &query, dirty, || {});
    found.wait();
    let got: Vec<(&str, usize, Range<usize>, &str)> = found
        .results
        .iter()
        .flat_map(|f| {
            f.matches.iter().map(|m| {
                let text = &m.preview[m.highlight.clone()];
                (f.relative.as_str(), m.line, m.cols.clone(), text)
            })
        })
        .collect();
    // 列的结尾按文件中的位置计算：`\r\n` 是两个字符。预览取起始行。
    assert_eq!(
        got,
        [
            ("cr.txt", 0, 1..9, "fn b()"),
            ("crlf.txt", 1, 0..9, "fn a()"),
            ("gbk.txt", 0, 1..9, "fn c()"),
            ("open.txt", 1, 0..9, "fn e()"),
        ]
    );

    // 替换：只替换找到的匹配，换行符保持文件原有的写法。
    let file = &found.results[1];
    let count = found
        .sessions()
        .replace_in_file(&file.path, &query, "fn z() {", &file.matches)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(fs::read(&file.path).unwrap(), b"x\r\nfn z() {\r\n}");

    let _ = fs::remove_dir_all(&dir);
}

/// 文件和指向它的符号链接都在结果中时，每处匹配只替换一次，已打开的文件不写盘。写入之后，另一个
/// 路径的旧结果不再替换。
#[cfg(unix)]
#[test]
fn replaces_a_file_and_its_link_once() {
    let dir = scratch("replace-link");
    write(&dir, "a.md", b"foo and foo\n");
    std::os::unix::fs::symlink("a.md", dir.join("b.md")).unwrap();
    let query = query("foo");
    let files = || {
        let found = search(&dir, &query).results.into_iter();
        found.map(|file| (file.path, file.matches)).collect()
    };

    let old = files();
    let opened = replace_targets(files(), &[dir.join("a.md")], &[]);
    assert!(opened.0.is_empty());
    for target in replace_targets(files(), &[], &[]).0 {
        let path = &target.paths[0];
        assert_eq!(
            SearchSessions::default().replace_in_file(path, &query, "foobar", &target.matches),
            Ok(2)
        );
    }
    let text = fs::read_to_string(dir.join("a.md")).unwrap();
    assert_eq!(text, "foobar and foobar\n");
    let replaced = ReplacedFiles::new(vec![dir.join("a.md")]);
    replaced.finish(&[&dir.join("a.md")]);
    let (targets, stale) = replace_targets(old, &[], &[Arc::new(replaced)]);
    assert_eq!((targets.len(), stale), (1, 2));
    assert_eq!(targets[0].paths, [dir.join("a.md")]);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn searches_symlinked_files_and_directories_and_skips_cycles() {
    use std::os::unix::fs::symlink;

    let dir = scratch("links");
    let ext_a = scratch("links-ext-a");
    let ext_b = scratch("links-ext-b");
    write(&dir, "lib/a.rs", b"needle\n");
    write(&ext_a, "src/one.rs", b"needle\n");
    write(&ext_b, "src/two.rs", b"needle\n");
    symlink(dir.join("lib/a.rs"), dir.join("link.rs")).unwrap();
    symlink(&ext_a, dir.join("project-a")).unwrap();
    symlink(&ext_b, dir.join("project-b")).unwrap();
    // 成环符号链接（指向根目录、父级祖先目录与跨软链回指）和悬空链接都不应死循环或越界上跳。
    symlink(&dir, dir.join("loop")).unwrap();
    symlink(&dir, dir.join("lib/up")).unwrap();
    symlink(&dir, ext_a.join("back")).unwrap();
    symlink(dir.join("missing.rs"), dir.join("broken.rs")).unwrap();

    let found = search(&dir, &query("needle"));
    assert_eq!(
        files(&found),
        [
            "lib/a.rs",
            "link.rs",
            "project-a/src/one.rs",
            "project-b/src/two.rs",
        ]
    );

    // 以子目录 `lib` 为起点搜索时，指向父目录 `dir` 的上跳链接 `up` 同样按成环跳过。
    let in_lib = search(&dir.join("lib"), &query("needle"));
    assert_eq!(files(&in_lib), ["a.rs"]);

    // 已打开文档的路径规范化为真实路径时，经软链目录遍历仍能搜到未保存的内存内容。
    let mut dirty_search = ProjectSearch::default();
    let real_one = crate::canonical_path(&ext_a.join("src/one.rs"));
    dirty_search.start(
        &dir,
        &query("unsaved_in_symlink"),
        vec![(real_one, Rope::from_str("unsaved_in_symlink\n"))],
        || {},
    );
    dirty_search.wait();
    assert_eq!(files(&dirty_search), ["project-a/src/one.rs"]);

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&ext_a);
    let _ = fs::remove_dir_all(&ext_b);
}

/// 回归：正则回溯超过上限的行按没有匹配处理，结果不完整且没有提示。
#[test]
fn regex_backtracking_limits_are_reported_across_files() {
    let dir = scratch("gave-up");
    write(
        &dir,
        "slow.txt",
        format!("{}bc\n", "a".repeat(40)).as_bytes(),
    );
    write(&dir, "fine.txt", b"aac\n");
    let found = search(
        &dir,
        &Query {
            regex: true,
            ..query(r"(a|aa)+\1c")
        },
    );
    assert_eq!(files(&found), ["fine.txt"]);
    assert!(found.gave_up() && !found.is_truncated());
    let found = search(&dir, &query("aac"));
    assert!(!found.gave_up());
    let _ = fs::remove_dir_all(&dir);
}

/// 远端主机上的目录由远端搜索，只传回结果：一次搜索只有一个请求，文件不经连接读取；匹配和
/// 结果与本机搜索的相同，有未保存修改的文件按内存中的内容搜索。
#[cfg(unix)]
#[test]
fn folders_on_a_remote_host_are_searched_on_the_host() {
    use std::os::unix::ffi::OsStrExt;
    use winc_backend::remote;

    let local = scratch("search-remote");
    write(&local, "src/main.rs", b"let needle = 1;\nNEEDLE again\n");
    write(&local, "src/other.rs", b"nothing here\n");
    write(
        &local,
        "docs/guide.md",
        "找 needle，也找 Ünïcode\n".as_bytes(),
    );
    write(&local, "dist/out.js", b"needle\n");
    write(&local, "node_modules/pkg/index.js", b"needle\n");
    let target = crate::test_util::loopback("search-remote");
    let root = winc_backend::virtual_path(&target, local.as_os_str().as_bytes());
    let names = |q: &Query| -> Vec<String> {
        let mut found: Vec<String> = (files(&search(&root, q)).iter())
            .map(ToString::to_string)
            .collect();
        found.sort();
        found
    };

    // 不是仓库：没有忽略规则，只跳过文件树中不显示的名字。
    let all = [
        "dist/out.js",
        "docs/guide.md",
        "node_modules/pkg/index.js",
        "src/main.rs",
    ];
    let before = remote::requests(&target);
    assert_eq!(names(&query("needle")), all);
    assert_eq!(remote::requests(&target) - before, 1);
    // 匹配的位置与本机搜索的相同。
    let matches = |found: &ProjectSearch| -> Vec<(String, Vec<LineMatch>)> {
        let mut all: Vec<_> = (found.results.iter())
            .map(|file| (file.relative.clone(), file.matches.clone()))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    };
    let there = search(&root, &query("needle"));
    assert_eq!(matches(&search(&local, &query("needle"))), matches(&there));
    assert!(
        there
            .results
            .iter()
            .all(|file| file.path.starts_with(&root))
    );

    // 本机和远端指向相同内容，限定远端目录后，本机路径不能经重搜混回结果。
    let mut scoped = ProjectSearch::default();
    scoped.set_extra_folders(vec![root.clone()]);
    scoped.mask_root = Some(root.clone());
    let q = Query {
        include: ProjectSearch::folder_mask(&root.join("src")),
        ..query("needle")
    };
    scoped.start(&local, &q, Vec::new(), || {});
    scoped.wait();
    scoped.refresh_file(&local.join("src/main.rs"), None);
    assert!(!scoped.refresh_files([(root.join("dist/out.js"), None)]));
    assert_eq!(files(&scoped), ["src/main.rs"]);
    assert_eq!(scoped.results[0].path, root.join("src/main.rs"));

    // 区分大小写、包含与排除、没有共同文字的正则、不区分大小写的非 ASCII 文字。
    let exact = Query {
        case_sensitive: true,
        ..query("NEEDLE")
    };
    assert_eq!(names(&exact), ["src/main.rs"]);
    let filtered = Query {
        include: "*.rs, *.md".to_owned(),
        exclude: "docs".to_owned(),
        ..query("needle")
    };
    assert_eq!(names(&filtered), ["src/main.rs"]);
    let regex = Query {
        regex: true,
        ..query("n[e]+dle = \\d|nothing")
    };
    assert_eq!(names(&regex), ["src/main.rs", "src/other.rs"]);
    assert_eq!(names(&query("ünïCODE")), ["docs/guide.md"]);
    assert!(names(&query("no such text anywhere")).is_empty());

    // 有未保存修改的文件：按内存中的内容搜索，不读远端磁盘上的。
    let other = winc_backend::join(&root, "src/other.rs");
    let main = winc_backend::join(&root, "src/main.rs");
    let dirty = vec![
        (other, Rope::from_str("a needle\n")),
        (main, Rope::from_str("nothing\n")),
    ];
    let mut edited = ProjectSearch::default();
    edited.start(&root, &query("needle"), dirty, || {});
    edited.wait();
    let mut found: Vec<&str> = files(&edited);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "dist/out.js",
            "docs/guide.md",
            "node_modules/pkg/index.js",
            "src/other.rs"
        ]
    );

    // 是仓库：遵守忽略规则，要求时也搜索被忽略的文件。
    write(&local, ".gitignore", b"dist/\nnode_modules/\n");
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&local)
        .status();
    if git.is_ok_and(|status| status.success()) {
        assert_eq!(names(&query("needle")), ["docs/guide.md", "src/main.rs"]);
        let ignored = Query {
            include_ignored: true,
            ..query("needle")
        };
        assert_eq!(names(&ignored), all);
        // 「包含」不会让被忽略的文件重新出现。
        let included = Query {
            include: "*.js".to_owned(),
            ..query("needle")
        };
        assert!(names(&included).is_empty());
    }
    // 同名重连后的文件即使内容也完全相同，旧的替换任务也不能在新主机上读写。
    let main = there
        .results
        .iter()
        .find(|f| f.relative == "src/main.rs")
        .unwrap();
    let job = ReplaceTarget::new(main.path.clone(), main.matches.clone());
    remote::disconnect(&target);
    let target = crate::test_util::loopback("search-remote");
    assert!(there.is_incomplete());
    let before = remote::requests(&target);
    let result = there
        .sessions()
        .replace_in_files(&[job], &query("needle"), "changed");
    assert!(result[0].is_err());
    assert_eq!(remote::requests(&target), before);
    remote::disconnect(&target);
    let _ = std::fs::remove_dir_all(&local);
}

/// `.properties` 中的 `\uXXXX` 转义按显示的字符查找，替换后写回转义。
#[test]
fn properties_escapes_are_searched_as_characters() {
    let dir = scratch("properties-escapes");
    write(
        &dir,
        "zh.properties",
        b"hi=\\u4F60\\u597D\nbye=\\u518D\\u89C1\n",
    );
    let found = search(&dir, &query("你好"));
    assert_eq!(files(&found), ["zh.properties"]);
    let file = &found.results[0];
    assert_eq!(file.matches[0].line, 0);
    assert_eq!(file.matches[0].preview, "hi=你好");
    assert_eq!(
        found
            .sessions()
            .replace_in_file(&file.path, &query("你好"), "您好", &file.matches),
        Ok(1)
    );
    assert_eq!(
        fs::read_to_string(dir.join("zh.properties")).unwrap(),
        "hi=\\u60A8\\u597D\nbye=\\u518D\\u89C1\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// 只在打开的文件中搜索：只搜给出的文件（未保存的按内存中的内容，被忽略的也搜），按「包含」
/// 「排除」过滤；未命名的文档按内存中的内容搜索，以名字显示、以键区分，「包含」不为空时不搜。
#[test]
fn open_files_and_untitled_documents_are_searched_alone() {
    let dir = scratch("open-only");
    write(&dir, ".gitignore", b"dist/\n");
    write(&dir, "src/main.rs", b"needle\n");
    write(&dir, "src/lib.rs", b"nothing here\n");
    write(&dir, "dist/out.js", b"needle\n");
    write(&dir, "notes.md", b"needle\n");
    let open = vec![
        (dir.join("src/main.rs"), None),
        (
            dir.join("src/lib.rs"),
            Some(Rope::from_str("unsaved needle\n")),
        ),
        (dir.join("dist/out.js"), None),
    ];
    let untitled = vec![
        Untitled {
            id: DocumentId(7),
            name: "untitled-2".into(),
            text: Rope::from_str("first\nneedle in a draft\n"),
        },
        Untitled {
            id: DocumentId(8),
            name: "untitled-3".into(),
            text: Rope::from_str("no match\n"),
        },
    ];
    let run = |q: &Query| {
        let mut search = ProjectSearch::default();
        search.start_in_open(Some(&dir), q, open.clone(), untitled.clone(), || {});
        search.wait();
        search
    };

    let found = run(&query("needle"));
    let names = files(&found);
    assert_eq!(
        names,
        ["dist/out.js", "src/lib.rs", "src/main.rs", "untitled-2"]
    );
    let draft = found
        .results
        .iter()
        .find(|f| f.relative == "untitled-2")
        .unwrap();
    assert_eq!(draft.path, untitled_key(DocumentId(7)));
    assert_eq!(untitled_id(&draft.path), Some(DocumentId(7)));
    assert_eq!(draft.matches[0].line, 1);
    assert_eq!(found.total(), 4);

    let rs = Query {
        include: "*.rs".into(),
        ..query("needle")
    };
    assert_eq!(files(&run(&rs)), ["src/lib.rs", "src/main.rs"]);
    let no_dist = Query {
        exclude: "dist".into(),
        ..query("needle")
    };
    assert_eq!(
        files(&run(&no_dist)),
        ["src/lib.rs", "src/main.rs", "untitled-2"]
    );

    // 替换之后重新搜索一个未命名的文档：沿用它的名字，没有匹配时移出结果。
    let mut found = run(&query("needle"));
    let key = untitled_key(DocumentId(7));
    found.refresh_file(&key, Some(&Rope::from_str("needle\nneedle\n")));
    let draft = found.results.iter().find(|f| f.path == key).unwrap();
    assert_eq!(
        (draft.relative.as_str(), draft.matches.len()),
        ("untitled-2", 2)
    );
    found.refresh_file(&key, Some(&Rope::from_str("gone\n")));
    assert!(found.results.iter().all(|f| f.path != key));

    // 没有打开目录：文件以完整路径显示，「包含」「排除」同样生效。
    let mut alone = ProjectSearch::default();
    let rs = Query {
        include: "*.rs".into(),
        ..query("needle")
    };
    alone.start_in_open(None, &rs, open.clone(), Vec::new(), || {});
    alone.wait();
    let label =
        |name: &str| crate::display_path(&dir.join(name), None).replace(MAIN_SEPARATOR, "/");
    assert_eq!(files(&alone), [label("src/lib.rs"), label("src/main.rs")]);
    let _ = std::fs::remove_dir_all(&dir);
}
