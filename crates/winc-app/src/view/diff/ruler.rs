//! 差异视图的概览标尺。按正文相同的对齐、折叠和单栏换算，位置以两侧共用的滚动行为准。

use super::*;
use crate::app::git::combined::Body;
use crate::view::editor::{draw_ruler_thumb, occurrence_lines, sample_lines};
use winc_layout::{DIFF_LANES, DIFF_RULER_MIN, Ruler, editor_content_height};

/// 查找和选区共用增删两列左侧的空隙，避免在同一行上覆盖新增标记。
const MATCH_LANE: (f32, f32) = (SCROLLBAR_HIT, SCROLLBAR_HIT - DIFF_LANES[LEFT].0);

/// 单文件占整条轨道，多文件中正文从段头之后开始，折叠的段起止位置相同。
struct Rows<'a> {
    view: &'a DiffView,
    start: f64,
    end: f64,
    /// 合并差异中，展开未更改内容的过渡期间仍收起的范围，按段内的滚动位置计。
    fold: Option<Range<f64>>,
}

impl Rows<'_> {
    /// 折叠范围内的行归到最后露出的一行，其后的行整体上移。
    fn position(&self, pos: f64) -> f64 {
        self.start
            + match &self.fold {
                Some(fold) if pos > fold.start => fold.start + (pos - fold.end).max(0.0),
                _ => pos,
            }
    }

    /// 文件以换行符结尾时，末尾空行没有独立的显示行，归到段末。
    fn at(&self, side: usize, row: usize) -> usize {
        let pos = self.position(self.view.pos_of(side, row as f64));
        pos.min(self.end - 1.0) as usize
    }

    fn caret(&self, edit: &EditState) -> Option<usize> {
        let (side, (line, col)) = edit
            .modal
            .map(|(side, at, _)| (side, at))
            .or(edit.read_caret)
            .or(edit.editing.map(|side| (side, edit.caret)))?;
        Some(self.at(side, self.view.row_of_col(side, line, col)))
    }

    /// 左列表示删除，右列表示新增。收起一段时，标记随正文一起裁短。
    fn hunks(&self, frame: &mut Frame<'_>, ruler: &Ruler, p: &Palette) {
        let colors = [p.diff_deleted.mark, p.diff_added.mark];
        for i in 0..self.view.hunks.len() {
            for (side, span) in self.view.hunk_halves(i).into_iter().enumerate() {
                let start = self.position(span.start);
                if span.is_empty() || start >= self.end {
                    continue;
                }
                let rows = start as usize..self.position(span.end).min(self.end).ceil() as usize;
                ruler.mark_min(frame, DIFF_LANES[side], rows, DIFF_RULER_MIN, colors[side]);
            }
        }
    }

    /// `base` 是该段在查找快照中的起始行，单个文件内查找时为零。
    fn marks(
        &self,
        frame: &mut Frame<'_>,
        ruler: &Ruler,
        side: usize,
        base: usize,
        lines: &[usize],
        color: Color,
    ) {
        let view = self.view;
        let step = ruler.rows_per_pixel() as f64;
        let rows = sample_lines(lines, |line| {
            let local = view.row_of(side, line - base);
            let row = self.at(side, local);
            let target = row as f64 + step;
            if target >= self.end {
                return (row, base + view.side(side).text.len_lines());
            }
            let mut pos = target - self.start;
            if let Some(fold) = &self.fold
                && pos > fold.start
            {
                pos += fold.end - fold.start;
            }
            let next = (view.row_at(side, pos) as usize).max(local + 1);
            let line = match view.rows[side].get(next) {
                Some(SideRow::Line { line, .. }) => *line,
                Some(SideRow::Fold { lines, .. }) => lines.start,
                None => view.side(side).text.len_lines(),
            };
            (row, base + line)
        });
        ruler.runs(frame, MATCH_LANE, rows, color);
    }
}

/// 单个文件的差异。只有一侧有内容时不画贯穿全长的增删色条，仍标注光标和查找结果。
pub(super) fn draw_overview(
    app: &mut App,
    frame: &mut Frame<'_>,
    view: &DiffView,
    parts: &DiffParts,
    index: usize,
    edit: EditState,
) {
    let doc = &app.editor.documents[index];
    let owner = doc.id.0;
    let total = view.scroll_rows().max(1);
    // 轨道从正文上沿开始，不含标题栏；绘制时差异已从文档中取出，`App::scroll_track` 无法识别。
    let track = Rect::new(
        app.layout.editor.x,
        parts.body.y,
        app.layout.editor.w,
        parts.body.h,
    );
    let lh = app.fonts.line_height;
    let content =
        winc_layout::scroll_content_height(diff_max_scroll(view, track.h, lh), track.h, lh);
    let ruler = Ruler::new(track, total, app.layout.scrollbar_extra);
    let rows = Rows {
        view,
        start: 0.0,
        end: total as f64,
        fold: None,
    };
    if !view.one_side_empty() {
        rows.hunks(frame, &ruler, &app.palette);
    }
    let caret = rows.caret(&edit);
    if let Some((side, _)) = edit.searched {
        rows.marks(
            frame,
            &ruler,
            side,
            0,
            app.bars.search.lines(),
            app.palette.search_ruler,
        );
    } else if let Some((side, occurrences)) = edit.occurrences
        && let Some(lines) = occurrence_lines(
            app.caches.ruler_cache.entry(app.editor.panes.focused),
            &view.side(side).text,
            occurrences,
        )
    {
        rows.marks(frame, &ruler, side, 0, &lines, app.palette.ruler_occurrence);
    }
    draw_ruler_thumb(app, frame, index, &ruler, track, content, caret);

    let scroll_x = app.editor.documents[index].scroll_x;
    let tab_width = app.editor.active_tab_width();
    let bars = DiffHScroll::of(
        parts,
        view,
        app.metrics.cell,
        tab_width,
        app.layout.scrollbar_hit(),
    );
    draw_diff_hscroll(app, frame, &bars, owner, scroll_x);
}

/// 合并差异按段定位，查找覆盖整份快照，光标和选区只属于当前文件。
pub(super) fn draw_combined(
    app: &mut App,
    frame: &mut Frame<'_>,
    index: usize,
    track: Rect,
    starts: &[f64],
    edit: Option<EditState>,
) {
    let Some(tab) = app.git.combined.as_ref() else {
        return;
    };
    let total = (starts[tab.sections.len()].ceil() as usize).max(1);
    let lh = app.fonts.line_height;
    let content = editor_content_height(total, track.h, lh);
    let ruler = Ruler::new(track, total, app.layout.scrollbar_extra);
    let searching = app.layout.search.h > 0.0 || app.vim_highlights();
    let mut active = None;
    {
        let mut matches = searching.then(|| app.combined_search_lines().peekable());
        for (i, section) in tab.sections.iter().enumerate() {
            let found = matches
                .as_mut()
                .and_then(|m| m.next_if(|&(at, ..)| at == i));
            if section.folded {
                if found.is_some() {
                    let head = starts[i] + f64::from(app.combined_gap(i) / lh);
                    ruler.runs(frame, MATCH_LANE, [head as usize], app.palette.search_ruler);
                }
                continue;
            }
            let Body::Ready(view) = &section.body else {
                continue;
            };
            let start = starts[i] + app.combined_header_rows(i);
            let end = starts[i + 1];
            // 与 combined_starts 共用本帧的高度，避免重新读时钟，段内折叠只移动它下方的标记。
            let fold = app
                .motion
                .diff_fold
                .as_ref()
                .filter(|m| m.section == Some(section.id) && view.is_open(m.gap))
                .map(|m| {
                    let last = view.pos_of(RIGHT, m.rows[RIGHT].end as f64 - 1.0);
                    let hidden = view.scroll_rows() as f64 - (end - start);
                    last - hidden..last
                });
            let rows = Rows {
                view,
                start,
                end,
                fold,
            };
            rows.hunks(frame, &ruler, &app.palette);
            if let Some((_, side, base, lines)) = found {
                rows.marks(frame, &ruler, side, base, lines, app.palette.search_ruler);
            }
            if tab.current == Some(i) {
                active = Some(rows);
            }
        }
    }
    let mut caret = None;
    if let Some(rows) = active {
        let edit = edit.unwrap_or_else(|| edit_state(app, rows.view, None));
        caret = rows.caret(&edit);
        if !searching
            && let Some((side, occurrences)) = edit.occurrences
            && let Some(lines) = occurrence_lines(
                app.caches.ruler_cache.entry(app.editor.panes.focused),
                &rows.view.side(side).text,
                occurrences,
            )
        {
            rows.marks(frame, &ruler, side, 0, &lines, app.palette.ruler_occurrence);
        }
    }
    draw_ruler_thumb(app, frame, index, &ruler, track, content, caret);
}
