//! mermaid 解析的测试：流程图的形状与连线、状态图、时序图的事件、饼图、类图、实体关系图、
//! 思维导图、Git 提交图、甘特图，以及不受支持的图。

use super::*;

#[test]
fn too_many_edges_are_left_as_source() {
    // `A & B --> C & D` 生成两组节点数之积条连线：20 × 20 = 400 条低于上限，正常绘制；
    // 30 × 30 = 900 条超过上限，不绘制，按代码块显示原文。
    let chain = |n: usize| {
        let group = |side: &str| {
            (0..n)
                .map(|i| format!("{side}{i}"))
                .collect::<Vec<_>>()
                .join(" & ")
        };
        format!("graph LR\n{} --> {}", group("a"), group("b"))
    };
    let Some(Diagram::Flow(flow)) = parse(&chain(20)) else {
        panic!("400 条连线应当照常画");
    };
    assert_eq!((flow.nodes.len(), flow.edges.len()), (40, 400));
    assert_eq!(parse(&chain(30)), None);
}

#[test]
fn flowchart_preserves_semicolons_and_entities_in_labels_and_inline_header() {
    let Some(Diagram::Flow(flow)) = parse("flowchart LR; A[\"x #lt; y; z\"] -->|a; b| B") else {
        panic!("expected flowchart");
    };
    assert_eq!(flow.dir, Dir::Right);
    assert_eq!(flow.nodes.len(), 2);
    assert_eq!(flow.nodes[0].label, "x < y; z");
    assert_eq!(flow.edges.len(), 1);
    assert_eq!(flow.edges[0].label, "a; b");
}

#[test]
fn math_labels_keep_tex_commands_and_edge_targets() {
    use crate::markdown::{Style, math};

    let Some(Diagram::Flow(flow)) = parse(
        r#"flowchart LR
           A["`**Q**: $$x*y \neq 0$$`"] -->|$$|x|\;+\sqrt[3]{y}$$| B[$$\sqrt[3]{x}$$]
           B -->|$$x\neq 0| C -->|$$10\$$$ USD| D
           D[$$x] --> E[$$y$$]"#,
    ) else {
        panic!("节点和边上的公式属于标签");
    };
    assert_eq!(flow.edges.len(), 4);
    assert_eq!(flow.nodes[0].label, r"Q: $$x*y \neq 0$$");
    assert_eq!(flow.edges[0].label, r"$$|x|\;+\sqrt[3]{y}$$");
    assert_eq!(flow.nodes[1].label, r"$$\sqrt[3]{x}$$");
    assert_eq!(flow.edges[1].label, r"$$x\neq 0");
    assert_eq!(flow.nodes[3].label, "$$x");
    assert_eq!(flow.nodes[4].label, "$$y$$");

    let inline = label_inline(&flow.nodes[0].label);
    let (range, style) = inline.runs().nth(1).unwrap();
    assert!(style.has(Style::MATH_LABEL));
    assert_eq!(
        math::parse_label(&inline.text[range]),
        Some(math::parse(r"x*y \neq 0"))
    );
    let price = label_inline(&flow.edges[2].label);
    let (range, _) = price.runs().next().unwrap();
    assert_eq!(&price.text[range], r"$$10\$$$");
    for text in [
        r"$$\frac{\unknown}{x}$$",
        r"$$\begin{pmatrix}a\end{bmatrix}$$",
        r"$$x\end{matrix}$$",
        r"$$\begin{matrix}x$$",
    ] {
        assert!(math::parse_label(text).is_none(), "{text}");
    }
}

#[test]
fn unusable_subgraph_endpoints_leave_the_diagram_as_source() {
    assert!(parse("flowchart TD; subgraph G; A; end; subgraph G; B; end; X --> G").is_none());
    assert!(parse("flowchart TD; subgraph G; A --> B; end; B --> G").is_none());
    // 取出局部方向的 D 后，部分重叠的外框不能再唯一确定 A 的成员。
    let graph = "flowchart TD
        subgraph A; X; Y; V; end
        subgraph B; X; Z; end
        subgraph C; Y; W; end
        subgraph D; direction LR; V; D1; D2; D3; end
        A --> P --> A";
    assert!(parse(graph).is_none());
}

#[test]
fn excessive_nodes_or_subgraph_nesting_returns_none() {
    let nodes = (0..=MAX_NODES)
        .map(|i| format!("N{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(parse(&format!("graph TD\n{nodes}")), None);

    let mut nested = String::from("graph TD\n");
    for i in 0..=MAX_NESTING {
        nested.push_str(&format!("subgraph G{i}\n"));
    }
    nested.push_str("A\n");
    for _ in 0..=MAX_NESTING {
        nested.push_str("end\n");
    }
    assert_eq!(parse(&nested), None);
}

#[test]
fn flowchart_parses_class_def_class_inline_style_and_link_style() {
    let src = "flowchart LR
    A[校验请求] -->|通过| B[继续处理]
    A -->|失败| C[返回错误]
    D:::success
    classDef success fill:#DCFCE7,stroke:#15803D,color:#14532D
    class B,C success
    style C fill:#FEE2E2,stroke:rgb(220, 38, 38),stroke-width:2px,color:#7F1D1D,unknown:foo
    linkStyle default stroke:#64748B
    linkStyle 1 stroke:#DC2626,stroke-width:3px";
    let Some(Diagram::Flow(flow)) = parse(src) else {
        panic!("expected flowchart");
    };
    let node = |id: &str| flow.nodes.iter().find(|n| n.id == id).unwrap();
    let success = NodeStyle {
        fill: Some([0xDC, 0xFC, 0xE7, 0xFF]),
        stroke: Some([0x15, 0x80, 0x3D, 0xFF]),
        stroke_width: None,
        color: Some([0x14, 0x53, 0x2D, 0xFF]),
    };
    assert_eq!(node("A").style, NodeStyle::default());
    assert_eq!(node("B").style, success);
    assert_eq!(node("D").style, success);
    assert_eq!(
        node("C").style,
        NodeStyle {
            fill: Some([0xFE, 0xE2, 0xE2, 0xFF]),
            stroke: Some([0xDC, 0x26, 0x26, 0xFF]),
            stroke_width: Some(2.0),
            color: Some([0x7F, 0x1D, 0x1D, 0xFF]),
        }
    );
    assert_eq!(
        flow.edges[0].style,
        EdgeStyle {
            stroke: Some([0x64, 0x74, 0x8B, 0xFF]),
            stroke_width: None,
        }
    );
    assert_eq!(
        flow.edges[1].style,
        EdgeStyle {
            stroke: Some([0xDC, 0x26, 0x26, 0xFF]),
            stroke_width: Some(3.0),
        }
    );
}
