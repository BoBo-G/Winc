//! 文档预览：图片、SVG、Markdown 与表格的呈现、编辑区与预览之间的切换，以及解码好的图片、
//! 读好的表格等派生状态。

use super::*;
use winc_preview::image::Picture;
use winc_preview::table::{Area, Table};

/// 可预览文件的种类，见 `Document::preview_kind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// SVG：预览为绘制出的图像（`Document::picture`）。
    Svg,
    /// Markdown：预览为排版后的文档，由界面解析和排版。
    Markdown,
    /// csv、tsv：预览为表格（`Document::table`）。
    Table,
    /// LaTeX：预览只读。
    Latex,
    /// Mermaid：整个文件按一张图排版，预览只读。
    Mermaid,
}

impl PreviewKind {
    /// 全部种类。
    pub const ALL: [PreviewKind; 5] = [
        PreviewKind::Svg,
        PreviewKind::Markdown,
        PreviewKind::Table,
        PreviewKind::Latex,
        PreviewKind::Mermaid,
    ];

    /// 是否按 Markdown 预览排版（Markdown，以及转换成 Markdown 的 LaTeX、Mermaid）。
    pub fn typeset(self) -> bool {
        matches!(
            self,
            PreviewKind::Markdown | PreviewKind::Latex | PreviewKind::Mermaid
        )
    }

    /// 返回语言 `language` 的文本可以预览成哪一种；不能预览的语言返回 `None`。
    pub fn of(language: &winc_syntax::Language) -> Option<PreviewKind> {
        match language.id {
            "svg" => Some(PreviewKind::Svg),
            "markdown" => Some(PreviewKind::Markdown),
            "csv" | "tsv" => Some(PreviewKind::Table),
            "latex" => Some(PreviewKind::Latex),
            "mermaid" => Some(PreviewKind::Mermaid),
            _ => None,
        }
    }
}

/// 可预览文件（SVG、Markdown）的显示方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    /// 只显示源代码。
    Source,
    /// 左侧显示源代码（可以继续编辑），右侧随文字实时预览。
    Split,
    /// 只显示预览，文档暂时只读。
    Preview,
}

/// 编辑区中显示的图像的状态：解码或绘制中、已就绪，或失败原因。
#[derive(Debug, Clone)]
pub enum PictureState {
    /// 已交给后台线程解码（图片）或绘制（SVG）。
    Loading,
    /// 已生成可直接显示的位图。
    Ready(Arc<Picture>),
    /// 生成失败的原因（例如 SVG 语法错误）。
    Failed(String),
}

/// 表格读取的状态，见 [`TableView`]。
#[derive(Debug, Clone)]
pub enum TableState {
    /// 已交给后台线程读取。
    Loading,
    /// 已读取的表格。
    Ready(Arc<Table>),
    /// 读取失败的原因（例如文件损坏）。
    Failed(String),
}

/// 后台按读取时的条件算好的可见行。
#[derive(Debug)]
pub struct TableRows {
    /// 工作表的序号（从 0 起）。
    pub sheet: usize,
    /// 计算所用的筛选与排序条件。
    pub filter: winc_preview::table::SheetFilter,
    /// 可见行映射，见 [`TableView::visible_rows`]。
    pub rows: Option<Arc<[usize]>>,
}

/// 编辑区中只读的表格：xlsx 工作簿，或切换到预览、分栏的 csv、tsv。
#[derive(Debug, Clone)]
pub struct TableView {
    /// 读取的状态。
    pub state: TableState,
    /// 显示的表格依据的文档版本号（`revision`）：落后于文档时重新读取表格。
    pub revision: u64,
    /// 显示的是第几张工作表（从 0 起）。
    pub sheet: usize,
    /// 横向、纵向的滚动位置（逻辑像素）。纵向用 `f64`：行数很多时总高度超出 `f32` 能精确
    /// 表示的范围。
    pub scroll: (f32, f64),
    /// 选中的单元格：起点（按下处，或按住 `⇧` 之前所在的单元格）和当前格，均为（行号，列号）。
    ///
    /// 选区是以两者为对角的区域，打开时选中 A1。
    pub selection: ((usize, usize), (usize, usize)),
    /// 当前格内的选字（起点、终点、是否在卡片中）。按原文字节偏移记录，两端重合时仍复制整格。
    pub text_selection: Option<(usize, usize, bool)>,
    /// 当前格卡片（完整显示单元格中未显示全的文字）的滚动位置（逻辑像素）。
    pub card_scroll: f32,
    /// 当前格的卡片是否已按 Esc 收起；切换到另一格时重新显示。
    pub card_closed: bool,
    /// 底部工作表标签栏的横向滚动位置（逻辑像素）。
    pub bar_scroll: f32,
    /// 当前工作表的标签是否已滚入标签栏的可见范围。
    pub bar_revealed: bool,
    /// 各工作表的筛选与排序条件（工作表序号 -> 条件），仅作用于预览，不修改源文件。
    pub filters: std::collections::HashMap<usize, winc_preview::table::SheetFilter>,
    /// 当前工作表应用筛选/排序后的可见行映射（显示行号 -> 原始行号）；未启用筛选排序时为 `None`。
    pub visible_rows: Option<Arc<[usize]>>,
    /// 可见行映射的变化次数：筛选、排序、切换工作表或重新读取后递增，供查找等缓存判断是否过期。
    pub generation: u64,
}

impl TableView {
    /// 待读取的表格，依据文档版本 `revision`。
    pub(super) fn loading(revision: u64) -> Box<Self> {
        Box::new(Self {
            state: TableState::Loading,
            revision,
            sheet: 0,
            scroll: (0.0, 0.0),
            selection: ((0, 0), (0, 0)),
            text_selection: None,
            card_scroll: 0.0,
            card_closed: false,
            bar_scroll: 0.0,
            bar_revealed: false,
            filters: std::collections::HashMap::new(),
            visible_rows: None,
            generation: 0,
        })
    }

    /// 返回已读取的表格；尚未读完或读取失败时返回 `None`。
    pub fn table(&self) -> Option<&Arc<Table>> {
        match &self.state {
            TableState::Ready(table) => Some(table),
            _ => None,
        }
    }

    /// 返回当前显示的总行数（含表头）。
    pub fn display_row_count(&self, sheet: &winc_preview::table::Sheet) -> usize {
        self.visible_rows
            .as_ref()
            .map_or_else(|| sheet.row_count(), |rows| rows.len())
    }

    /// 将显示行号映射为原始工作表中的行号。
    pub fn sheet_row(&self, display_row: usize) -> usize {
        self.visible_rows.as_ref().map_or(display_row, |rows| {
            rows.get(display_row).copied().unwrap_or(display_row)
        })
    }

    /// 单元格 `cell` 覆盖的区域（显示行号）。排序或筛选后不再合并单元格。
    pub fn cell_area(&self, cell: (usize, usize)) -> Area {
        if !self.is_filtered_or_sorted()
            && let Some(sheet) = self.table().and_then(|t| t.sheets.get(self.sheet))
            && let Some(merged) = sheet.merge_at(cell.0, cell.1)
        {
            return merged;
        }
        Area::spanning(cell, cell)
    }

    /// 当前格内非空文字选区对应的原文字节范围。
    pub fn selected_bytes(&self) -> Option<std::ops::Range<usize>> {
        let (a, b, _) = self.text_selection?;
        (a != b).then_some(a.min(b)..a.max(b))
    }

    /// 当前工作表是否处于筛选或排序状态。
    pub fn is_filtered_or_sorted(&self) -> bool {
        self.visible_rows.is_some()
    }

    /// 返回当前工作表的筛选与排序条件（若有）。
    pub fn active_filter(&self) -> Option<&winc_preview::table::SheetFilter> {
        self.filters.get(&self.sheet)
    }

    /// 按当前工作表的筛选与排序条件重建可见行映射，并修正越界的选区。
    pub fn rebuild_visible_rows(&mut self) {
        let rows = self
            .table()
            .and_then(|t| t.sheets.get(self.sheet))
            .and_then(|sheet| {
                self.filters
                    .get(&self.sheet)
                    .and_then(|f| f.compute_rows(sheet))
            });
        self.show_rows(rows.map(Arc::from));
    }

    /// 采用可见行映射 `rows`，并修正越界的选区。
    fn show_rows(&mut self, rows: Option<Arc<[usize]>>) {
        // 重新读取、切表或筛选排序后，同一显示位置的文字可能已经变化。
        self.text_selection = None;
        self.card_scroll = 0.0;
        self.card_closed = false;
        self.visible_rows = rows;
        let max_row = self
            .table()
            .and_then(|t| t.sheets.get(self.sheet))
            .map(|s| self.display_row_count(s).saturating_sub(1))
            .unwrap_or(0);
        self.selection.0.0 = self.selection.0.0.min(max_row);
        self.selection.1.0 = self.selection.1.0.min(max_row);
        self.generation = self.generation.wrapping_add(1);
    }
}

impl Document {
    /// 返回编辑区显示的图；尚未解码完成或没有图时返回 `None`。
    pub fn picture(&self) -> Option<&Arc<Picture>> {
        match &self.picture {
            Some(PictureState::Ready(picture)) => Some(picture),
            _ => None,
        }
    }

    /// 是否在编辑区显示文本：不是图片、差异、日志、阅读、终端标签或无法打开的文件，且 SVG
    /// 没有切换到预览。
    ///
    /// 光标、查找、折叠等只对文本有意义。
    pub fn shows_text(&self) -> bool {
        self.unsupported.is_none()
            && self.picture.is_none()
            && (self.table.is_none() || self.split)
            && !self.rendered
            && self.diff.is_none()
            && self.log.is_none()
            && self.hex.is_none()
            && self.reading.is_none()
            && !self.terminal
    }

    /// 是否能编辑文本：显示文本（见 [`Document::shows_text`]），或者是 Markdown 的预览（预览
    /// 上直接编辑，光标所在的块显示原文）。
    ///
    /// 编辑命令、粘贴、查找按它判断；只与编辑区的文本区有关的（折叠、粘滞滚动、逐行追溯）
    /// 仍按 [`Document::shows_text`]。
    pub fn edits_text(&self) -> bool {
        self.shows_text() || self.rendered
    }

    /// 是否可以切换到预览：语言是 SVG、Markdown、LaTeX、Mermaid、CSV 或 TSV 的文本，且不是大文件。
    pub fn can_preview(&self) -> bool {
        self.preview_kind().is_some()
    }

    /// 能预览时是哪一种；不能预览时返回 `None`（见 [`Document::can_preview`]）。
    ///
    /// 按文档当前的语言判断，与文件名无关：未保存的新文件和扩展名不符的文件选择语言后同样可以预览。
    pub fn preview_kind(&self) -> Option<PreviewKind> {
        if self.unsupported.is_some() || self.title.is_some() {
            return None;
        }
        let kind = PreviewKind::of(self.highlighter.language())?;
        // 大文件的原文不在内存中：只有表格可以预览，内容取自磁盘上的文件。
        (!self.is_large() || kind == PreviewKind::Table).then_some(kind)
    }

    /// 是否正在只看预览（SVG 的图、排好版的 Markdown 或 csv 的表格）。
    pub(super) fn previewing(&self) -> bool {
        self.picture.is_some() || self.rendered || (self.table.is_some() && !self.split)
    }

    /// 文本是否可以编辑。
    ///
    /// 与 `readonly` 不同：正在预览的 SVG 在预览期间暂时只读，文本仍可编辑，切回源代码即可
    /// 修改；未保存的修改仍需备份，也可以换成磁盘版本。
    pub fn text_editable(&self) -> bool {
        if self.previewing() && self.can_preview() {
            !self.readonly_before_preview
        } else {
            !self.readonly
        }
    }

    /// 返回文档的显示方式：不能预览的文件总是 [`PreviewMode::Source`]。
    pub fn preview_mode(&self) -> PreviewMode {
        if !self.can_preview() {
            PreviewMode::Source
        } else if self.previewing() {
            PreviewMode::Preview
        } else if self.split {
            PreviewMode::Split
        } else {
            PreviewMode::Source
        }
    }

    /// 换成 `mode` 显示。
    ///
    /// 只看 SVG、表格、LaTeX 的预览期间文档只读（看不到文字），离开时恢复原来的只读状态；
    /// Markdown 的预览可以直接编辑，不改只读状态。不满足 [`Document::can_preview`] 时不切换，
    /// 返回 `false`。
    pub fn set_preview_mode(&mut self, mode: PreviewMode) -> bool {
        let Some(kind) = self.preview_kind() else {
            return false;
        };
        self.plugin_changed();
        if self.previewing() {
            self.picture = None;
            self.rendered = false;
            self.readonly = self.readonly_before_preview;
        }
        if mode != PreviewMode::Preview {
            self.preview_locked = false;
        }
        // 表格在只看预览和分栏时都有，换显示方式时一律重新读。
        self.table = None;
        self.split = mode == PreviewMode::Split;
        if self.split && kind == PreviewKind::Table {
            self.table = Some(TableView::loading(self.revision));
        }
        if mode == PreviewMode::Preview {
            self.readonly_before_preview = self.readonly;
            if kind != PreviewKind::Markdown {
                self.readonly = true;
            }
            match kind {
                PreviewKind::Svg => self.picture = Some(PictureState::Loading),
                PreviewKind::Markdown | PreviewKind::Latex | PreviewKind::Mermaid => {
                    self.rendered = true
                }
                PreviewKind::Table => self.table = Some(TableView::loading(self.revision)),
            }
        }
        true
    }

    /// 在 SVG 的源代码（或分栏）和只看预览之间切换，返回切换后是否处于预览。
    ///
    /// 不满足 [`Document::can_preview`] 时不切换，返回 `false`。
    pub fn toggle_preview(&mut self) -> bool {
        let mode = match self.preview_mode() {
            PreviewMode::Preview => PreviewMode::Source,
            PreviewMode::Source | PreviewMode::Split => PreviewMode::Preview,
        };
        self.set_preview_mode(mode) && mode == PreviewMode::Preview
    }

    /// 释放已经解码好的图，返回是否释放了；再次显示时重新解码（[`PictureState::Loading`]）。
    ///
    /// 用于不在屏幕上的标签：解码后的图片最多约 64 MB（长截图）。
    pub fn release_picture(&mut self) -> bool {
        if !matches!(self.picture, Some(PictureState::Ready(_))) {
            return false;
        }
        self.picture = Some(PictureState::Loading);
        true
    }

    /// 接收后台解码或绘制完成的结果，返回是否采用。
    ///
    /// `revision` 是生成该结果所依据的文档版本。版本已变化（例如文件被重新读取），或当前不在
    /// [`PictureState::Loading`] 状态时丢弃结果并返回 `false`。图片文件解码失败时，文档转为
    /// 无法读取的文件（`unsupported`），用户可以「重试」。
    pub fn set_picture(&mut self, revision: u64, result: Result<Picture, String>) -> bool {
        if revision != self.revision || !matches!(self.picture, Some(PictureState::Loading)) {
            return false;
        }
        match result {
            Ok(picture) => self.picture = Some(PictureState::Ready(Arc::new(picture))),
            Err(reason) if self.unsupported.is_some() => {
                self.picture = None;
                self.unsupported = Some(Unsupported::Unreadable(reason));
            }
            Err(reason) => self.picture = Some(PictureState::Failed(reason)),
        }
        true
    }

    /// 释放读好的表格，返回是否释放了；再次显示时重新读取（[`TableState::Loading`]），工作表
    /// 和滚动位置保留。
    ///
    /// 用于不在屏幕上的标签：读好的表格最多有上百万个单元格。
    pub fn release_table(&mut self) -> bool {
        match &mut self.table {
            Some(view) if matches!(view.state, TableState::Ready(_)) => {
                view.state = TableState::Loading;
                true
            }
            _ => false,
        }
    }

    /// 需要（重新）读取表格时返回依据的文档版本；表格已经是最新的时返回 `None`。
    ///
    /// 尚未读取过，或者读好的表格落后于文档时返回当前版本，例如文本被编辑过、表格文件在磁盘上
    /// 已改变。读好的表格在按新版本读好之前继续显示。
    pub fn table_to_load(&self) -> Option<u64> {
        let view = self.table.as_ref()?;
        let stale = matches!(view.state, TableState::Loading) || view.revision != self.revision;
        stale.then_some(self.revision)
    }

    /// 接收后台读好的表格，返回是否采用。
    ///
    /// `revision` 是读取所依据的文档版本；文档已经又变了时丢弃结果并返回 `false`，随后按最新的
    /// 版本再读（见 [`Document::table_to_load`]）。`rows` 是按读取时的条件算好的可见行，显示的
    /// 工作表或条件已经改变时重新计算。
    pub fn set_table(
        &mut self,
        revision: u64,
        result: Result<Table, String>,
        rows: Option<TableRows>,
    ) -> bool {
        let Some(view) = &mut self.table else {
            return false;
        };
        if revision != self.revision {
            return false;
        }
        view.revision = revision;
        view.state = match result {
            Ok(table) => {
                view.sheet = view.sheet.min(table.sheets.len().saturating_sub(1));
                TableState::Ready(Arc::new(table))
            }
            Err(reason) => TableState::Failed(reason),
        };
        match rows {
            Some(done)
                if done.sheet == view.sheet && view.active_filter() == Some(&done.filter) =>
            {
                view.show_rows(done.rows);
            }
            _ => view.rebuild_visible_rows(),
        }
        true
    }
}
