//! `graph` 模块的测试：直线历史、分支与合并、多父提交、车道复用与分批推算的一致性。

use super::*;

/// 只列出部分提交时连到最近的列出祖先：跨过提交的连线标记出来，能经另一条线到达的不单独画。
#[test]
fn filtered_history_links_the_nearest_shown_ancestors() {
    // `m` 把分支 `f` 合并进主线 `b`，`f` 与 `b` 都从 `a` 分出。
    let history = [
        ("c", vec!["m"]),
        ("m", vec!["b", "f"]),
        ("f", vec!["a"]),
        ("b", vec!["a"]),
        ("a", vec![]),
    ];
    let link = |oid: &str, skips| Link {
        oid: oid.to_owned(),
        skips,
    };
    let found = links(&history, &["c", "b", "a"].into_iter().collect());
    // `a` 是 `b` 的祖先，`c` 只连到 `b`。
    assert_eq!(found["c"], [link("b", true)]);
    assert_eq!(found["b"], [link("a", false)]);
    assert_eq!(found["a"], []);
    // 两个互不包含的祖先各连一条。
    let found = links(&history, &["c", "b", "f"].into_iter().collect());
    assert_eq!(found["c"], [link("b", true), link("f", true)]);

    let mut graph = Graph::new();
    let row = graph.push_links("c", &found["c"]);
    assert!(row.down.iter().all(|s| s.skips));
}

/// 预留主干提交时，排在它上方的分支避开车道 0 且不画出悬空竖线；主干尖端及其第一父链固定在
/// 车道 0 并保持颜色 0，分支在分叉点合入车道 0。
#[test]
fn pinned_trunk_reserves_lane_zero_without_dangling_line() {
    let mut graph = Graph::with_trunk(Some("dev2".to_owned()));
    let f2 = graph.push("f2", &["f1"]);
    assert_eq!(f2.lane, 1);
    assert_ne!(f2.color, 0);
    assert!(f2.up.is_empty());

    let dev2 = graph.push("dev2", &["dev1"]);
    assert_eq!(dev2.lane, 0);
    assert_eq!(dev2.color, 0);
    assert!(!dev2.up.iter().any(|s| s.to == 0));

    let f1 = graph.push("f1", &["dev1"]);
    assert_eq!(f1.lane, 1);
    assert!(f1.down.iter().any(|s| s.from == 1 && s.to == 1));

    let dev1 = graph.push("dev1", &["base"]);
    assert_eq!(dev1.lane, 0);
    assert_eq!(dev1.color, 0);
    assert_eq!(dev1.line, dev2.line);
    assert!(dev1.up.iter().any(|s| s.from == 1 && s.to == 0));
}

/// 快进子提交在主干尖端之前引用主干时，子提交从车道 1 曲线合入车道 0 的主干尖端，不遗留旧车道。
#[test]
fn fast_forward_child_converges_into_pinned_trunk_without_leaking_lane() {
    let mut graph = Graph::with_trunk(Some("dev".to_owned()));
    let ff = graph.push("ff", &["dev"]);
    assert_eq!(ff.lane, 1);
    assert!(ff.down.iter().any(|s| s.from == 1 && s.to == 1));

    let dev = graph.push("dev", &["base"]);
    assert_eq!(dev.lane, 0);
    assert_eq!(dev.color, 0);
    assert_eq!(dev.up.len(), 1);
    assert_eq!((dev.up[0].from, dev.up[0].to), (1, 0));
    assert_eq!(dev.down.len(), 1);
    assert_eq!((dev.down[0].from, dev.down[0].to), (0, 0));

    let base = graph.push("base", &[] as &[&str]);
    assert_eq!(base.lane, 0);
    assert_eq!(base.width, 1);
}
