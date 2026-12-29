//! 把 Markdown 预览中的表格（及包含表格的块选区）渲染为兼容 Word / `PowerPoint` / Office 的富文本 HTML。

use std::fmt::Write;

use super::{Align, Block, IMAGE_MARK, Inline, Style, parse};

const HTML_META: &str = r#"<meta charset="utf-8">"#;
const TABLE_STYLE: &str = "border-collapse: collapse; border: 1px solid #d0d7de;";
const TH_STYLE_PREFIX: &str =
    "border: 1px solid #d0d7de; padding: 6px 13px; font-weight: bold; background-color: #f6f8fa;";
const TD_STYLE_PREFIX: &str = "border: 1px solid #d0d7de; padding: 6px 13px;";

/// 块列表（含嵌套引用、列表、脚注、折叠块）中是否包含至少一个表格。
pub fn contains_table(blocks: &[Block]) -> bool {
    blocks.iter().any(block_contains_table)
}

fn block_contains_table(block: &Block) -> bool {
    match block {
        Block::Table(_, rows, _) => !rows.is_empty(),
        Block::Quote(_, inner)
        | Block::Footnote(_, inner)
        | Block::Details { blocks: inner, .. } => contains_table(inner),
        Block::List(_, items) => items.iter().any(|item| contains_table(&item.blocks)),
        _ => false,
    }
}

/// 若 Markdown 源码 `source` 解析后包含表格，返回带 `<meta charset="utf-8">` 的富文本 HTML；
/// 不含表格时返回 `None`。
pub fn markdown_source_table_html(source: &str) -> Option<String> {
    let parsed = parse(source);
    blocks_to_rich_table_html(&parsed.blocks)
}

/// 若块切片 `blocks` 包含至少一个表格，将整段块渲染为富文本 HTML；不含表格时返回 `None`。
pub fn blocks_to_rich_table_html(blocks: &[Block]) -> Option<String> {
    if !contains_table(blocks) {
        return None;
    }
    let mut out = String::from(HTML_META);
    for block in blocks {
        write_block(&mut out, block);
    }
    Some(out)
}

/// 把单个表格渲染为富文本 HTML（含 `<meta charset="utf-8">`）。
pub fn table_to_html(aligns: &[Align], rows: &[Vec<Inline>], head: bool) -> String {
    let mut out = String::from(HTML_META);
    write_table(&mut out, aligns, rows, head);
    out
}

/// 针对只读预览中落在单个 `Block::Table` 内部的字符选区 `(rel_from, rel_to)`（相对该表格块
/// 排版文本起点的字符偏移），若选区跨越多格（或选满单格表），输出对应行列切片的富文本 HTML；
/// 仅在多格表的单个单元格内选词时返回 `None`，保留纯文本复制。
pub fn table_selection_to_html(
    aligns: &[Align],
    rows: &[Vec<Inline>],
    head: bool,
    rel_from: usize,
    rel_to: usize,
) -> Option<String> {
    if rows.is_empty() || rel_from >= rel_to {
        return None;
    }
    let mut cursor = 0usize;
    let mut min_row = usize::MAX;
    let mut max_row = 0usize;
    let mut min_col = usize::MAX;
    let mut max_col = 0usize;
    let mut hit_cells = 0usize;
    let total_cells: usize = rows.iter().map(Vec::len).sum();

    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            // 同步 winc-typeset 对单元格文字的排版字符计数：IMAGE_MARK 不写入纯文本；
            // 空单元格（无文字且无图片）及非空且不以 `\n` 结尾的单元格会由 end_paragraph 追加 1 个 `\n`。
            let mut emitted = 0usize;
            let mut last_ch = None;
            let mut has_image = false;
            for ch in cell.text.chars() {
                if ch == IMAGE_MARK {
                    has_image = true;
                } else {
                    emitted += 1;
                    last_ch = Some(ch);
                }
            }
            let trailing_nl = if emitted == 0 {
                usize::from(!has_image)
            } else {
                usize::from(last_ch != Some('\n'))
            };
            let start = cursor;
            let end = start + emitted;
            let span_end = end + trailing_nl;
            let hit = if emitted == 0 {
                rel_from < span_end && rel_to > start
            } else {
                rel_from < end && rel_to > start
            };
            if hit {
                min_row = min_row.min(r);
                max_row = max_row.max(r);
                min_col = min_col.min(c);
                max_col = max_col.max(c);
                hit_cells += 1;
            }
            cursor = span_end;
        }
    }

    if hit_cells == 0 || (hit_cells == 1 && total_cells > 1) {
        return None;
    }

    let sliced_aligns: Vec<Align> = (min_col..=max_col)
        .map(|c| aligns.get(c).copied().unwrap_or_default())
        .collect();
    let sliced_rows: Vec<Vec<Inline>> = (min_row..=max_row)
        .map(|r| {
            let row = &rows[r];
            (min_col..=max_col)
                .map(|c| row.get(c).cloned().unwrap_or_default())
                .collect()
        })
        .collect();
    let sliced_head = head && min_row == 0;
    Some(table_to_html(&sliced_aligns, &sliced_rows, sliced_head))
}

fn write_block(out: &mut String, block: &Block) {
    match block {
        Block::Paragraph(inline) => {
            out.push_str("<p>");
            write_inline(out, inline);
            out.push_str("</p>");
        }
        Block::Heading(level, inline) => {
            let level = (*level).clamp(1, 6);
            let _ = write!(out, "<h{level}>");
            write_inline(out, inline);
            let _ = write!(out, "</h{level}>");
        }
        Block::Code { text, .. } => {
            out.push_str("<pre><code>");
            write_escaped(out, text);
            out.push_str("</code></pre>");
        }
        Block::Quote(_, inner) => {
            out.push_str("<blockquote>");
            for child in inner {
                write_block(out, child);
            }
            out.push_str("</blockquote>");
        }
        Block::List(start, items) => {
            match start {
                Some(1) => out.push_str("<ol>"),
                Some(n) => {
                    let _ = write!(out, r#"<ol start="{n}">"#);
                }
                None => out.push_str("<ul>"),
            }
            for item in items {
                out.push_str("<li>");
                if let Some(checked) = item.task {
                    out.push_str(if checked { "[x] " } else { "[ ] " });
                }
                for child in &item.blocks {
                    write_block(out, child);
                }
                out.push_str("</li>");
            }
            out.push_str(if start.is_some() { "</ol>" } else { "</ul>" });
        }
        Block::Table(aligns, rows, head) => {
            write_table(out, aligns, rows, *head);
        }
        Block::Math(tex, _) => {
            out.push_str("<p><code>");
            write_escaped(out, tex);
            out.push_str("</code></p>");
        }
        Block::Rule(_) => out.push_str("<hr>"),
        Block::Footnote(_, inner) => {
            for child in inner {
                write_block(out, child);
            }
        }
        Block::Details {
            summary, blocks, ..
        } => {
            out.push_str("<details><summary>");
            write_inline(out, summary);
            out.push_str("</summary>");
            for child in blocks {
                write_block(out, child);
            }
            out.push_str("</details>");
        }
    }
}

fn write_table(out: &mut String, aligns: &[Align], rows: &[Vec<Inline>], head: bool) {
    if rows.is_empty() {
        return;
    }
    let cols = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(aligns.len());
    let _ = write!(out, r#"<table style="{TABLE_STYLE}">"#);
    let body_start = if head {
        out.push_str("<thead><tr>");
        write_cells(out, &rows[0], cols, aligns, true);
        out.push_str("</tr></thead>");
        1
    } else {
        0
    };
    if body_start < rows.len() {
        out.push_str("<tbody>");
        for row in &rows[body_start..] {
            out.push_str("<tr>");
            write_cells(out, row, cols, aligns, false);
            out.push_str("</tr>");
        }
        out.push_str("</tbody>");
    }
    out.push_str("</table>");
}

fn write_cells(out: &mut String, row: &[Inline], cols: usize, aligns: &[Align], header: bool) {
    let tag = if header { "th" } else { "td" };
    let base = if header {
        TH_STYLE_PREFIX
    } else {
        TD_STYLE_PREFIX
    };
    for col in 0..cols {
        let align = aligns.get(col).copied().unwrap_or_default();
        let align_name = match align {
            Align::None => None,
            Align::Left => Some("left"),
            Align::Center => Some("center"),
            Align::Right => Some("right"),
        };
        match align_name {
            Some(a) => {
                let _ = write!(
                    out,
                    r#"<{tag} align="{a}" style="{base} text-align: {a};">"#
                );
            }
            None => {
                let _ = write!(out, r#"<{tag} style="{base}">"#);
            }
        }
        if let Some(cell) = row.get(col) {
            write_inline(out, cell);
        }
        let _ = write!(out, "</{tag}>");
    }
}

fn write_inline(out: &mut String, inline: &Inline) {
    if inline.text.is_empty() {
        return;
    }
    let mut image_index = 0usize;
    let runs: Vec<_> = inline.runs().collect();
    if runs.is_empty() {
        write_inline_text(out, &inline.text, &inline.images, &mut image_index);
        return;
    }
    for (range, style) in runs {
        let Some(slice) = inline.text.get(range) else {
            continue;
        };
        if slice.is_empty() || style.has(Style::SYNTAX) {
            continue;
        }
        let link = style
            .link
            .checked_sub(1)
            .and_then(|i| inline.links.get(i as usize));
        if let Some(url) = link {
            out.push_str(r#"<a href=""#);
            write_escaped(out, url);
            out.push_str(r#"">"#);
        }
        if style.has(Style::STRONG) {
            out.push_str("<strong>");
        }
        if style.has(Style::EMPHASIS) {
            out.push_str("<em>");
        }
        if style.has(Style::STRIKE) {
            out.push_str("<del>");
        }
        if style.has(Style::UNDERLINE) {
            out.push_str("<u>");
        }
        if style.has(Style::MARK) {
            out.push_str("<mark>");
        }
        if style.has(Style::SMALL) {
            out.push_str("<small>");
        }
        if style.has(Style::SUP) || style.has(Style::NOTE) {
            out.push_str("<sup>");
        }
        if style.has(Style::SUB) {
            out.push_str("<sub>");
        }
        if style.has(Style::CODE) {
            out.push_str("<code>");
        }

        write_inline_text(out, slice, &inline.images, &mut image_index);

        if style.has(Style::CODE) {
            out.push_str("</code>");
        }
        if style.has(Style::SUB) {
            out.push_str("</sub>");
        }
        if style.has(Style::SUP) || style.has(Style::NOTE) {
            out.push_str("</sup>");
        }
        if style.has(Style::SMALL) {
            out.push_str("</small>");
        }
        if style.has(Style::MARK) {
            out.push_str("</mark>");
        }
        if style.has(Style::UNDERLINE) {
            out.push_str("</u>");
        }
        if style.has(Style::STRIKE) {
            out.push_str("</del>");
        }
        if style.has(Style::EMPHASIS) {
            out.push_str("</em>");
        }
        if style.has(Style::STRONG) {
            out.push_str("</strong>");
        }
        if link.is_some() {
            out.push_str("</a>");
        }
    }
}

fn write_inline_text(
    out: &mut String,
    text: &str,
    images: &[super::Image],
    image_index: &mut usize,
) {
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("<br>"),
            IMAGE_MARK => {
                if let Some(img) = images.get(*image_index) {
                    write_escaped(out, &img.alt);
                }
                *image_index += 1;
            }
            other => write_escaped_char(out, other),
        }
    }
}

fn write_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        write_escaped_char(out, ch);
    }
}

fn write_escaped_char(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        other => out.push(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_gfm_table_with_alignment_and_inline_formatting() {
        assert!(markdown_source_table_html("# Title\n\nJust a paragraph.\n").is_none());
        let md = "| Name | Score | Notes |\n| :--- | :---: | ---: |\n| **Alice** | `100` | *great* & [doc](https://example.com) |\n| ~~Bob~~ | 90 | a < b |\n";
        let html = markdown_source_table_html(md).expect("should render table html");
        assert!(html.starts_with(HTML_META));
        assert!(html.contains("<table "));
        assert!(html.contains("<thead><tr>"));
        assert!(html.contains(r#"align="left""#));
        assert!(html.contains(r#"align="center""#));
        assert!(html.contains(r#"align="right""#));
        assert!(html.contains("<strong>Alice</strong>"));
        assert!(html.contains("<code>100</code>"));
        assert!(html.contains("<em>great</em> &amp; <a href=\"https://example.com\">doc</a>"));
        assert!(html.contains("<del>Bob</del>"));
        assert!(html.contains("a &lt; b"));
    }

    #[test]
    fn partial_table_selection_preserves_header_and_respects_boundaries() {
        let parsed = parse("| A | B |\n|---|---|\n| foo | bar |\n");
        let Block::Table(aligns, rows, head) = &parsed.blocks[0] else {
            panic!("expected table");
        };
        // Cell 0 ("A\n") 0..2, Cell 1 ("B\n") 2..4, Cell 2 ("foo\n") 4..8, Cell 3 ("bar\n") 8..12
        assert!(table_selection_to_html(aligns, rows, *head, 4, 7).is_none());
        // Starting on cell 0's trailing '\n' (offset 1) into cell 1 must NOT pull cell 0 in.
        assert!(table_selection_to_html(aligns, rows, *head, 1, 3).is_none());
        // Header-only multi-cell selection keeps <thead>/<th>.
        let header_only =
            table_selection_to_html(aligns, rows, *head, 0, 3).expect("header-only table");
        assert!(header_only.contains("<thead><tr>"));
        assert!(!header_only.contains("foo"));
        // Multi-row selection includes header and body.
        let html = table_selection_to_html(aligns, rows, *head, 0, 8).expect("multi-cell table");
        assert!(html.contains("<thead><tr>"));
        assert!(html.contains("foo"));
    }
}
