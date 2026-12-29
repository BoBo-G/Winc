//! Markdown 预览中的点击、拖拽选区、右键目标与源码定位。

use winc_core::Selection;

use super::*;

impl App {
    /// 处理预览上的鼠标按下：获取焦点并从该处开始选择文字；双击选中一个词，按住 ⇧ 时扩展选区。
    ///
    /// 可编辑的预览中改为放置文档的光标，见 [`App::click_live`]。
    pub(in crate::app) fn click_markdown(&mut self, x: f32, y: f32) {
        self.set_focus(crate::app::Focus::Editor);
        // 内容一栏两侧的空白：分栏时将键盘焦点交给预览，但不放置光标、不开始选择，保留已有选区。
        if !crate::app::preview::markdown::laid::in_content(self, x, y) {
            if !self.markdown_live() {
                self.preview.markdown.focused = true;
                self.request_redraw();
            }
            return;
        }
        if self.markdown_live() {
            self.click_live(x, y);
            return;
        }
        self.preview.markdown.focused = true;
        self.request_redraw();
        let Some(hit) = laid::hit(self, x, y, false) else {
            self.preview.markdown.selection = None;
            return;
        };
        let at = hit.offset;
        let count = self.click_count(x, y);
        let shift = self.pointer.modifiers.shift_key();
        let unit = self.markdown_unit(at, count);
        self.preview.markdown.drag_unit = unit.map(|range| (count, range));
        self.preview.markdown.selection = match self.preview.markdown.selection {
            _ if count >= 2 => unit,
            Some((anchor, _)) if shift => Some((anchor, at)),
            _ => Some((at, at)),
        };
        self.pointer.drag = crate::app::Drag::MarkdownText;
        // 分栏时源代码的光标移到点中的字上。随后输入的文字插入此处，焦点回到源代码。只看
        // 预览时光标不可见，不移动。
        if count == 1
            && !shift
            && shown_area(self).is_some_and(|a| a != self.layout.editor)
            && let Some(source) = self
                .markdown_source_layout()
                .and_then(|l| l.hit_source(&hit))
        {
            self.place_caret_at_source(source);
            // 预览不随左侧滚动：点中的字保持在鼠标下方。
            self.preview.markdown.synced = self.markdown_sync_position();
        }
    }

    /// 文字光标在原文中的位置（字节偏移）；解析结果不是当前版本时为 `None`。
    pub(crate) fn markdown_caret_source(&self) -> Option<usize> {
        let doc = self.editor.active()?;
        if self.preview.markdown.checked != Some(doc.revision) {
            return None;
        }
        let rope = doc.text().rope()?;
        Some(rope.char_to_byte(doc.selection.head.min(rope.len_chars())))
    }

    /// 只有排版、解析结果和当前文档的版本一致时，预览中的位置才能映射回原文。
    fn markdown_source_layout(&self) -> Option<&laid::Laid> {
        let doc = self.editor.active()?;
        let md = &self.preview.markdown;
        let layout = md.layout.as_ref()?;
        (doc.preview_kind() == Some(PreviewKind::Markdown)
            && doc.reading.is_none()
            && md.lines.is_none()
            && md.doc == Some(doc.id)
            && md.checked == Some(doc.revision)
            && layout.source == md.parse_serial)
            .then_some(layout)
    }

    /// 复制引用所用的源码选区。只读预览中的选区独立于文档，未选中文字时取右键
    /// 点中的原文字节位置或预览中的光标。
    pub(in crate::app) fn markdown_reference_selection(
        &self,
        clicked: Option<usize>,
    ) -> Option<Selection> {
        let doc = self.editor.active()?;
        let layout = self.markdown_source_layout()?;
        if self.markdown_live() {
            return Some(doc.selection);
        }
        let rope = doc.text().rope()?;
        let pos = |at| rope.try_byte_to_char(at).ok();
        if let Some(range) = self.markdown_selected_range() {
            // 取最后一个选中的字，避免将下一行的缩进、列表标记或代码围栏算入引用。
            let start = pos(layout.source_at_offset(range.start)?)?;
            let last = pos(layout.source_at_offset(range.end - 1)?)?;
            return (start <= last)
                .then(|| Selection::new(start, (last + 1).min(rope.len_chars())));
        }
        let at = clicked.or_else(|| layout.source_at_offset(self.preview.markdown.selection?.0))?;
        Some(Selection::point(pos(at)?))
    }

    /// 将文字光标放到原文第 `source` 个字节处；光标所在行不可见时滚动到距顶部三分之一处。
    fn place_caret_at_source(&mut self, source: usize) {
        let Some(doc) = self.editor.active_mut() else {
            return;
        };
        let Some(rope) = doc.text().rope() else {
            return;
        };
        let pos = rope.byte_to_char(source.min(rope.len_bytes()));
        doc.goal_cell = None;
        doc.record_cursors();
        doc.collapse_selections();
        doc.selection = Selection::point(pos);
        let line = doc.text().pos_to_line_col(pos).0;
        self.scroll_to_line(line, 1.0 / 3.0, true);
        self.request_redraw();
    }

    /// 执行「在源代码中显示」：将光标放到右键点中的字在原文中的位置，键盘焦点回到文字；
    /// 只看预览时改为分栏，预览保留在旁边。
    pub(in crate::app) fn reveal_markdown_source(&mut self) {
        let Some(source) = self.preview.markdown.menu_source.take() else {
            return;
        };
        if self.editor.active().map(|d| d.preview_mode()) == Some(PreviewMode::Preview) {
            self.set_preview_mode(PreviewMode::Split);
        }
        self.preview.markdown.focused = false;
        self.set_focus(crate::app::Focus::Editor);
        self.place_caret_at_source(source);
    }

    /// 处理预览上的右键点击，返回是否弹出预览菜单。
    ///
    /// 预览获得焦点，点击位置在选区外时取消选区。可编辑的预览中改为将文档的光标移到该处
    /// （点在文档的选区内时不移动）。
    pub(in crate::app) fn markdown_context_target(&mut self, x: f32, y: f32) -> bool {
        let pictures = &self.hits.markdown_pictures;
        let picture = (pictures.iter().rev()).find(|(r, _)| r.contains(x, y));
        self.preview.markdown.menu_picture = picture.map(|(_, path)| path.clone());
        let on_control = self
            .markdown_link_at(x, y)
            .is_some_and(|i| self.markdown_link_is_control(i));
        if !self.preview.markdown.area.contains(x, y) || (on_control && picture.is_none()) {
            return false;
        }
        self.set_focus(crate::app::Focus::Editor);
        let live = self.markdown_live();
        let hit = laid::hit(self, x, y, !live);
        self.preview.markdown.menu_source = self
            .markdown_source_layout()
            .and_then(|layout| layout.hit_source(hit.as_ref()?));
        if live {
            self.preview.markdown.menu_image = self.image_at(x, y);
            if let Some(source) = self.preview.markdown.menu_source
                && let Some(doc) = self.editor.active_mut()
                && let Some(rope) = doc.text().rope()
            {
                let pos = rope.byte_to_char(source.min(rope.len_bytes()));
                Self::place_context_caret(doc, pos);
            }
            self.request_redraw();
            return true;
        }
        let md = &mut self.preview.markdown;
        md.focused = true;
        let at = hit.map(|hit| hit.offset);
        let inside = md
            .selection
            .zip(at)
            .is_some_and(|((a, b), at)| (a.min(b)..a.max(b)).contains(&at));
        if !inside {
            // 关闭菜单后通过命令面板复制引用时仍以点击位置为准。
            md.selection = md.menu_source.and(at).map(|at| (at, at));
        }
        self.request_redraw();
        true
    }

    /// 返回连击 `count` 次时第 `at` 个字符处选中的范围：双击为词，三击为行；单击时为 `None`。
    fn markdown_unit(&self, at: usize, count: u8) -> Option<(usize, usize)> {
        match count {
            2 => self.markdown_word(at),
            3 => self.preview.markdown.layout.as_ref()?.line_range(at),
            _ => None,
        }
    }

    /// 返回双击处的词：连续的字母数字、连续的中日韩文字，或单个其他字符。
    fn markdown_word(&self, at: usize) -> Option<(usize, usize)> {
        let laid = self.preview.markdown.layout.as_ref()?;
        const REACH: usize = 64;
        let from = at.saturating_sub(REACH);
        let text: Vec<char> = laid
            .text(from, (at + REACH).min(laid.chars()))
            .chars()
            .collect();
        let i = at - from;
        let class = |c: char| {
            if c.is_alphanumeric() && (c as u32) < 0x2E80 || c == '_' {
                1
            } else if c.is_alphanumeric() {
                2
            } else {
                0
            }
        };
        let kind = class(*text.get(i)?);
        if kind == 0 {
            return Some((at, at + 1));
        }
        let start = text[..i]
            .iter()
            .rposition(|&c| class(c) != kind)
            .map_or(0, |p| p + 1);
        let end = text[i..]
            .iter()
            .position(|&c| class(c) != kind)
            .map_or(text.len(), |p| i + p);
        Some((from + start, from + end))
    }

    /// 处理拖动选择文字：拖出上下边缘时随之滚动。
    pub(in crate::app) fn drag_markdown(&mut self, x: f32, y: f32) {
        let area = self.preview.markdown.area;
        if y < area.y {
            self.scroll_markdown((area.y - y).min(60.0));
        } else if y > area.bottom() {
            self.scroll_markdown(-(y - area.bottom()).min(60.0));
        }
        let y = y.clamp(area.y, (area.bottom() - 1.0).max(area.y));
        if self.markdown_live() {
            self.drag_live(x, y);
            self.request_redraw();
            return;
        }
        if let Some(at) = crate::app::preview::markdown::laid::offset_at(self, x, y)
            && let Some((anchor, _)) = self.preview.markdown.selection
        {
            self.preview.markdown.selection = Some(match self.preview.markdown.drag_unit {
                Some((count, (start, end))) => {
                    let here = self.markdown_unit(at, count).unwrap_or((at, at));
                    if here.0 < start {
                        (end, here.0)
                    } else {
                        (start, here.1.max(end))
                    }
                }
                None => (anchor, at),
            });
        }
        self.request_redraw();
    }

    /// 预览中选中的字符范围，不含末端；菜单据此判断是否可复制，无需拼接选中的文字。
    pub(in crate::app) fn markdown_selected_range(&self) -> Option<std::ops::Range<usize>> {
        let (a, b) = self.preview.markdown.selection?;
        let range = a.min(b)..a.max(b);
        (!range.is_empty() && range.end <= self.preview.markdown.layout.as_ref()?.chars())
            .then_some(range)
    }

    /// 返回预览中选中的文字；没有选中时返回 `None`。
    pub(crate) fn markdown_selected_text(&self) -> Option<String> {
        let range = self.markdown_selected_range()?;
        let layout = self.preview.markdown.layout.as_ref()?;
        Some(layout.text(range.start, range.end))
    }

    /// 若只读 Markdown 预览中的选区包含渲染后的表格，返回兼容 Word / `PowerPoint` 的富文本 HTML 表格。
    pub(crate) fn markdown_selected_table_html(&self) -> Option<String> {
        let range = self.markdown_selected_range()?;
        let layout = self.preview.markdown.layout.as_ref()?;
        let parsed = self.preview.markdown.parsed.as_ref()?;
        if layout.blocks.len() != parsed.blocks.len() {
            return None;
        }
        let first = layout.block_at_offset(range.start)?;
        let last = layout.block_at_offset(range.end - 1)?;
        if first == last
            && let winc_preview::markdown::Block::Table(aligns, rows, head) = &parsed.blocks[first]
        {
            let block_start = layout.starts[first];
            return winc_preview::markdown::to_html::table_selection_to_html(
                aligns,
                rows,
                *head,
                range.start - block_start,
                range.end - block_start,
            );
        }
        let visible: Vec<_> = (first..=last)
            .filter(|&i| layout.blocks[i].block.chars > 0)
            .map(|i| parsed.blocks[i].clone())
            .collect();
        winc_preview::markdown::to_html::blocks_to_rich_table_html(&visible)
    }

    /// 返回预览中选区覆盖的 Markdown 原文；没有选中、文档无源码（docx/EPUB/阅读标签）或解析
    /// 尚未匹配当前文档时返回 `None`。
    pub(in crate::app) fn markdown_selected_source(&self) -> Option<ropey::RopeSlice<'_>> {
        let range = self.markdown_selected_range()?;
        let layout = self.markdown_source_layout()?;
        let first = layout.block_at_offset(range.start)?;
        let last = layout.block_at_offset(range.end - 1)?;
        let rope = self.editor.active()?.text().rope()?;
        let source =
            rope.get_byte_slice(layout.ranges.get(first)?.start..layout.ranges.get(last)?.end)?;
        let len = source.len_chars();
        let trailing = source
            .chars_at(len)
            .reversed()
            .take_while(|c| matches!(c, '\r' | '\n'))
            .count();
        (trailing < len).then(|| source.slice(..len - trailing))
    }

    /// 选中预览中的文字（⌘A）：选区完全位于同一个代码块内且尚未全选该代码块时，先全选该代码块；
    /// 再次按 ⌘A 或在代码块外时，全选整篇预览文档。
    pub(crate) fn markdown_select_all(&mut self) {
        let Some(layout) = &self.preview.markdown.layout else {
            self.preview.markdown.selection = Some((0, 0));
            self.request_redraw();
            return;
        };
        let next = self
            .preview
            .markdown
            .selection
            .and_then(|(a, b)| {
                let (from, to) = (a.min(b), a.max(b));
                let range = layout.code_range(from, to)?;
                ((from, to) != range).then_some(range)
            })
            .unwrap_or((0, layout.chars()));
        self.preview.markdown.selection = Some(next);
        self.request_redraw();
    }

    /// 返回查找用的预览文字（见 [`MarkdownPreview::find_doc`]），尚未装入时立即装入。
    ///
    /// 尚未排版时返回 `None`。
    pub(crate) fn markdown_find_doc(&mut self) -> Option<&winc_editor::Document> {
        if self.preview.markdown.find_doc.is_none() {
            let text = crate::app::preview::markdown::laid::full_text(self)?;
            let md = &mut self.preview.markdown;
            md.find_serial += 1;
            // 与实际文档、差异所用的标识互不重叠。
            let id = DocumentId(u64::MAX - 1 - md.find_serial);
            md.find_doc = Some(winc_editor::Document::from_text(id, &text));
        }
        self.preview.markdown.find_doc.as_ref()
    }

    /// 选中预览中第 `from` 到 `to` 个字符（查找跳转到的匹配）并滚动使其可见：已在屏幕内时
    /// 不滚动，否则滚动到距顶部三分之一屏处。
    pub(crate) fn select_in_markdown(&mut self, from: usize, to: usize) {
        self.preview.markdown.selection = Some((from, to));
        if let Some(y) = crate::app::preview::markdown::laid::offset_top(self, from) {
            let md = &mut self.preview.markdown;
            let scroll = md.scroll();
            if y < scroll || y + 40.0 > scroll + md.area.h {
                let y = y - md.area.h / 3.0;
                self.glide_pane_to(ScrollTarget::Markdown, y);
            }
        }
        self.request_redraw();
    }
}

impl laid::Laid {
    /// 预览中第 `offset` 个字符所在的顶层块。
    fn block_at_offset(&self, offset: usize) -> Option<usize> {
        self.starts
            .partition_point(|&start| start <= offset)
            .checked_sub(1)
    }

    /// 由预览字符偏移查原文字节位置。段末的换行没有独立的排版项，取前一段末尾。
    fn source_at_offset(&self, offset: usize) -> Option<usize> {
        let block = self.block_at_offset(offset)?;
        let base = self.ranges.get(block)?.start;
        let mut boundary = None;
        for (_, start, _, _, _, span, _, text) in self.spans(block..block + 1) {
            let Some(at) = offset.checked_sub(start) else {
                continue;
            };
            if at < span.advances.len() {
                return Some(base + span.source_of(text, at)?);
            }
            if at == span.advances.len() {
                boundary = span.source_of(text, at).map(|byte| base + byte);
            }
        }
        boundary
    }
}
