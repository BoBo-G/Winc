//! 辅助栏的搜索结果标签、固定的书签和位置列表，以及结果的复制与导出。

use super::*;
use crate::app::workspace::panes::{GRIP, PANE_MIN};

/// 调用树的默认宽度为面板的四成。面板移到侧边后仍要给两栏留出可读的宽度。
fn call_width(width: f32, desired: f32) -> f32 {
    let min = PANE_MIN.min(width / 2.0);
    desired.clamp(min, width - min)
}

impl SearchDialog {
    /// 取当前或暂时换下的结果标签中的选中行。
    pub(in crate::app) fn result_index(&self, kind: PlacesKind) -> usize {
        if self.pinned == Some(kind) {
            return self.selected;
        }
        self.pins
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(0, |(_, list)| list.selected)
    }
}

impl DockParts {
    /// 调用方向切换与查找范围使用同样的分段控件。
    pub(crate) fn call_directions(&self) -> (Rect, [Rect; 2]) {
        let x = self.summary.x + 12.0;
        let w = (self.copy_all.x - x - 10.0).clamp(0.0, 160.0);
        let track = Rect::new(x, self.copy_all.y, w, self.copy_all.h);
        let inner = track.inset(2.0, 2.0);
        let slots = [0.0, 0.5]
            .map(|offset| Rect::new(inner.x + offset * inner.w, inner.y, inner.w / 2.0, inner.h));
        (track, slots)
    }
}

impl App {
    /// 返回正在显示的结果列表的区域、滚动量和全部行的高度，供滚动条使用；对话框和辅助栏的
    /// 「搜索」标签都没有显示时返回 `None`。
    pub(crate) fn search_results_extent(&self) -> Option<(Rect, f32, f32)> {
        if !self.search_dialog.open && !self.docked_search_shown() {
            return None;
        }
        let list = self.shown_list().list;
        let d = &self.search_dialog;
        Some((list, d.scroll, d.hits.len() as f32 * PICKER_ROW))
    }

    /// 正在显示的结果列表：对话框打开时是对话框中的，否则是辅助栏中的。
    pub(super) fn shown_list(&self) -> PickerParts {
        match self.docked_parts() {
            Some(dock) if !self.search_dialog.open => dock.list,
            _ => self.search_dialog_body_parts().list,
        }
    }

    /// 把结果放进面板的「搜索」标签并关闭对话框（`⌘↩`，Windows、Linux 上为 `Ctrl+↩`）。
    pub(in crate::app) fn dock_search_results(&mut self) {
        if self.search_dialog.open {
            self.close_search_dialog();
        }
        self.search_dialog.docked = true;
        self.reveal_result_tab();
    }

    /// 打开辅助标签所在的面板，显示列出的结果标签，焦点放进结果列表。
    fn reveal_result_tab(&mut self) {
        let dock = self.aux_tab_dock(crate::app::AuxTab::Result(self.search_dialog.pinned));
        self.yield_aux_panel(dock);
        self.reveal_aux_panel(dock);
        self.search_dialog.in_panel = true;
        self.set_focus(Focus::SearchDock);
        self.relayout();
        let selected = self.search_dialog.selected;
        self.search_dialog_select(selected);
        self.request_redraw();
    }

    /// 把位置浮窗列出的书签、用法或定义放进面板，关闭浮窗（浮窗中 `⌘↩`，Windows、Linux 上为
    /// `Ctrl+↩`）。每种条目一个标签，已有同种的标签时换掉其中的条目。
    ///
    /// 列出的是浮窗中的全部条目，不受筛选文字影响；之后的修改不再反映到列表中（书签除外），与
    /// 查找结果相同。
    pub(in crate::app) fn pin_places(&mut self) {
        let Some(places) = self.overlays.picker.places().cloned() else {
            return;
        };
        let kind = places.kind;
        // 浮窗中的书签按打开浮窗时的当前文档排列。
        let bookmarks = (kind == PlacesKind::Bookmarks).then(|| PinnedBookmarks {
            first: self.overlays.picker.doc,
            digest: Some(self.bookmarks_digest()),
        });
        self.close_picker();
        self.show_place_list(places, bookmarks, None);
    }

    /// 展开节点的结果可以在用户已切到其他标签后返回，更新列表但不抢焦点。
    pub(in crate::app) fn list_calls(&mut self, places: Places, selected: Option<usize>) {
        self.show_place_list(places, None, selected);
    }

    fn show_place_list(
        &mut self,
        places: Places,
        bookmarks: Option<PinnedBookmarks>,
        update: Option<usize>,
    ) {
        let kind = places.kind;
        let mut list = Listed {
            // 用法和定义标出名字；书签没有标记，预览中只铺选中行的底色。
            lens: (places.items.iter())
                .map(|place| place.marks.first().map_or(0, |mark| mark.len()))
                .collect(),
            hits: (0..places.items.len()).collect(),
            places: Some(places),
            bookmarks,
            ..Listed::default()
        };
        if let Some(selected) = update {
            let d = &mut self.search_dialog;
            // 选中的节点没变，只是前面增减了行。保留预览、滚动位置和用户选择状态。
            let shifted = |scroll: f32, old: usize| {
                (scroll + (selected as f32 - old as f32) * PICKER_ROW).max(0.0)
            };
            if d.pinned == Some(kind) {
                d.scroll = shifted(d.scroll, d.selected);
                d.selected = selected;
                d.places = list.places;
                d.hits = list.hits;
                d.lens = list.lens;
                if self.docked_search_shown() {
                    return self.scroll_search_dialog(0.0);
                }
            } else if let Some((_, previous)) = d.pins.iter_mut().find(|(k, _)| *k == kind) {
                list.selected = selected;
                list.picked = previous.picked;
                list.scroll = shifted(previous.scroll, previous.selected);
                *previous = list;
            }
            return self.request_redraw();
        }
        self.list_results();
        let pins = &mut self.search_dialog.pins;
        match pins.iter_mut().find(|(k, _)| *k == kind) {
            Some(pin) => pin.1 = list,
            None => pins.push((kind, list)),
        }
        self.show_result_tab(Some(kind));
    }

    /// 辅助栏列出的是书签时，工作区中的书签增删、有书签的文档修改，或文件打开、关闭之后重新
    /// 列出：行号随修改移动，选中项超出范围时停在最后一条。没有变化时不做任何事，每次唤醒时
    /// 调用。
    pub(super) fn refresh_pinned_bookmarks(&mut self) {
        let Some(pinned) = self.search_dialog.pinned_bookmarks else {
            return;
        };
        let digest = self.bookmarks_digest();
        if pinned.digest == Some(digest) {
            return;
        }
        let items = self.bookmark_places(pinned.first);
        let now = PinnedBookmarks {
            digest: Some(digest),
            ..pinned
        };
        let d = &mut self.search_dialog;
        d.lens = vec![0; items.len()];
        d.hits = (0..items.len()).collect();
        d.selected = d.selected.min(items.len().saturating_sub(1));
        // 预览按（路径，行号）缓存：书签的行号不变而文字改了时同样要重新取。
        d.preview.forget();
        if let Some(places) = &mut d.places {
            places.set_items(items);
        }
        d.pinned_bookmarks = Some(now);
        self.request_redraw();
    }

    /// 列出查找结果：列出的是放进面板的条目时换下来存回它的标签。面板显示着该标签而没有「搜索」
    /// 标签时改为显示终端。
    pub(super) fn list_results(&mut self) {
        let d = &mut self.search_dialog;
        let Some(kind) = d.pinned.take() else {
            return;
        };
        if let Some(at) = d.pins.iter().position(|(k, _)| *k == kind) {
            let mut list = std::mem::take(&mut d.pins[at].1);
            d.swap_list(&mut list);
            d.pins[at].1 = list;
        }
        if !d.docked {
            d.in_panel = false;
        }
        d.version = None;
        self.sync_search_dialog(false);
    }

    /// 列出放进面板的 `kind` 条目，查找结果换下来存着。
    pub(super) fn list_pinned(&mut self, kind: PlacesKind) {
        if self.search_dialog.pinned == Some(kind) {
            return;
        }
        self.list_results();
        let d = &mut self.search_dialog;
        let Some(at) = d.pins.iter().position(|(k, _)| *k == kind) else {
            return;
        };
        let mut list = std::mem::take(&mut d.pins[at].1);
        d.swap_list(&mut list);
        d.pins[at].1 = list;
        d.pinned = Some(kind);
        self.refresh_pinned_bookmarks();
    }

    /// 面板里的结果标签，按标签栏上的顺序：「搜索」标签在前，其余按放进来的先后。
    pub(crate) fn result_tabs(&self) -> Vec<ResultTab> {
        let d = &self.search_dialog;
        let pins = d.pins.iter().map(|(kind, _)| Some(*kind));
        d.docked.then_some(None).into_iter().chain(pins).collect()
    }

    /// 在面板中显示结果标签 `tab`，焦点放进结果列表。显示放进来的条目时关闭对话框：对话框只列出
    /// 查找结果。
    pub(in crate::app) fn show_result_tab(&mut self, tab: ResultTab) {
        match tab {
            None => self.list_results(),
            Some(kind) => {
                if self.search_dialog.open {
                    self.close_search_dialog();
                }
                self.list_pinned(kind);
            }
        }
        self.reveal_result_tab();
    }

    /// 关闭结果标签 `tab`。关闭的是正在显示的标签时改为显示余下的最后一个辅助标签；没有了时
    /// 显示终端，面板里也没有终端时一起收起（见 [`App::after_aux_tab_closed`]）。
    pub(in crate::app) fn close_result_tab(&mut self, tab: ResultTab) {
        if tab == Some(PlacesKind::Calls) {
            self.close_calls();
        }
        let shown = self.docked_search_shown() && self.search_dialog.pinned == tab;
        match tab {
            None => self.search_dialog.docked = false,
            Some(kind) => {
                if self.search_dialog.pinned == Some(kind) {
                    self.list_results();
                }
                self.search_dialog.pins.retain(|(k, _)| *k != kind);
            }
        }
        let dock = self.aux_tab_dock(crate::app::AuxTab::Result(tab));
        if shown {
            self.search_dialog.in_panel = false;
        }
        if shown && !self.search_dialog.open {
            return self.after_aux_tab_closed(dock);
        }
        if shown || !self.has_aux_tabs_in(dock) {
            if self.focus_in_docked_search() {
                self.set_focus(Focus::Editor);
            }
            if !self.terminal.dock_has_tabs(dock) && !self.has_aux_tabs_in(dock) {
                self.set_dock_open(dock, false);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 辅助标签所在的面板正在显示结果标签。
    pub(crate) fn docked_search_shown(&self) -> bool {
        let d = &self.search_dialog;
        let dock = self.aux_tab_dock(crate::app::AuxTab::Result(d.pinned));
        (d.docked || d.pinned.is_some()) && d.in_panel && self.terminal.dock_visible(dock)
    }

    /// 显示结果标签的面板的卡片。
    pub(crate) fn results_card(&self) -> Rect {
        let tab = crate::app::AuxTab::Result(self.search_dialog.pinned);
        self.terminal_dock_card(self.aux_tab_dock(tab))
    }

    /// 返回面板中结果标签各部件的位置；没有显示时返回 `None`。
    pub(crate) fn docked_parts(&self) -> Option<DockParts> {
        if !self.docked_search_shown() {
            return None;
        }
        let card = self.results_card();
        let top = card.y + crate::app::terminal::header_height(card);
        let body = Rect::new(card.x, top, card.w, (card.bottom() - top).max(0.0));
        use crate::app::{PICKER_PAD, PICKER_TEXT_X};
        use winc_theme::{BAR_HEIGHT, BUTTON_GAP, BUTTON_SMALL};
        let summary = Rect::new(body.x, body.y, body.w, BAR_HEIGHT);
        let side = BUTTON_SMALL;
        let square = |right: f32| {
            let y = summary.y + (summary.h - side) / 2.0;
            Rect::new(right - side, y, side, side)
        };
        let open_in_editor = square(summary.right() - 12.0);
        let copy_all = square(open_in_editor.x - BUTTON_GAP);
        let actions_divider = Rect::new(
            copy_all.x - 6.0,
            summary.y + (summary.h - 14.0) / 2.0,
            1.0,
            14.0,
        );
        let regex = square(actions_divider.x - 6.0);
        let word = square(regex.x - BUTTON_GAP);
        let case = square(word.x - BUTTON_GAP);
        let x = body.x + PICKER_TEXT_X;
        let d = &self.search_dialog;
        let stop = if d.pinned.is_none() && d.engine.is_running() {
            square(case.x - BUTTON_GAP)
        } else {
            Rect::new(case.x, summary.y, 0.0, 0.0)
        };
        let query = Rect::new(x, summary.y, (stop.x - 12.0 - x).max(0.0), summary.h);
        let width = if d.pinned == Some(PlacesKind::Calls) {
            call_width(body.w, body.w * d.call_share.unwrap_or(0.4))
        } else {
            body.w * 0.55
        };
        let split = (body.x + width).round();
        // 列表放整数行，第一行与预览的第一行齐平。
        let top = summary.bottom();
        let room = (body.bottom() - top - 2.0 * PICKER_PAD).max(0.0);
        let rows = (room / PICKER_ROW).floor().max(1.0);
        let list = PickerParts {
            bar: summary,
            actions: Rect::new(body.x, top, 0.0, 0.0),
            list: Rect::new(body.x, top + PICKER_PAD, split - body.x, rows * PICKER_ROW),
            footer: Rect::new(body.x, body.bottom(), 0.0, 0.0),
        };
        let preview = Rect::new(
            split,
            top,
            body.right() - split,
            (body.bottom() - top).max(0.0),
        );
        Some(DockParts {
            summary,
            query,
            stop,
            options: [case, word, regex],
            actions_divider,
            copy_all,
            open_in_editor,
            list,
            preview,
        })
    }

    /// 返回辅助栏的「搜索」标签中 (`x`, `y`) 处的部位。没有显示、不在其中或被最大化的 Git 面板
    /// 盖住时返回 `None`。列出的是位置浮窗放进来的条目时，顶部一行只是标题，没有查询框和搜索选项。
    pub(crate) fn docked_part_at(&self, x: f32, y: f32) -> Option<DialogPart> {
        if self.git.panel.full && self.in_git_panel(x, y) {
            return None;
        }
        let dock = self.docked_parts()?;
        let card = self.results_card();
        if !card.contains(x, y) || y < dock.summary.y {
            return None;
        }
        if dock.open_in_editor.contains(x, y) {
            return Some(DialogPart::OpenInEditor);
        }
        if dock.copy_all.contains(x, y) {
            return Some(DialogPart::CopyAll);
        }
        if dock.stop.contains(x, y) {
            return Some(DialogPart::Stop);
        }
        if self.search_dialog.pinned == Some(PlacesKind::Calls)
            && self.calls_current()
            && let Some(slot) = dock
                .call_directions()
                .1
                .iter()
                .position(|r| r.contains(x, y))
        {
            return Some(DialogPart::CallDirection(slot == 0));
        }
        let searching = self.search_dialog.pinned.is_none();
        if let Some(i) = (dock.options.iter().position(|r| r.contains(x, y))).filter(|_| searching)
        {
            return Some(DialogPart::Option(i));
        }
        if dock.summary.contains(x, y) {
            return Some(if searching {
                DialogPart::Query
            } else {
                DialogPart::Body
            });
        }
        if self.search_dialog.pinned == Some(PlacesKind::Calls)
            && card.w > 2.0 * PANE_MIN
            && (x - dock.preview.x).abs() <= GRIP
        {
            return Some(DialogPart::CallDivider);
        }
        let row = (dock.list.list.contains(x, y))
            .then(|| dock.list.row_at(y, self.search_dialog.scroll))
            .flatten()
            .filter(|&i| i < self.search_dialog.hits.len());
        Some(row.map_or(DialogPart::Body, DialogPart::Row))
    }

    /// 拖动时保存比例，避免窗口宽度改变后挤掉预览。
    pub(in crate::app) fn drag_call_divider(&mut self, x: f32) {
        let Some(dock) = self.docked_parts() else {
            return;
        };
        let area = dock.summary;
        let width = call_width(area.w, x - area.x);
        if area.w > 2.0 * PANE_MIN && (area.x + width).round() != dock.preview.x {
            self.search_dialog.call_share = Some(width / area.w);
            self.pointer.last_click = None;
            self.request_redraw();
        }
    }

    /// 处理在辅助栏的「搜索」标签中部位 `part` 上按下鼠标左键：查询框放进焦点，开关切换，单击
    /// 一行选中，双击打开。
    pub(in crate::app) fn press_docked_search(&mut self, part: DialogPart, x: f32, y: f32) {
        match part {
            DialogPart::Query => {
                // 对话框与查询框共用同一段文字，先关掉对话框，点击按这里的框定位。
                if self.search_dialog.open {
                    self.close_search_dialog();
                }
                self.set_focus(Focus::SearchDialog);
                self.click_field(x, y);
                return self.request_redraw();
            }
            DialogPart::CallDirection(incoming) => {
                self.set_focus(Focus::SearchDock);
                self.change_calls_direction(incoming);
                return;
            }
            DialogPart::CallDivider => {
                if self.click_count(x, y) == 2 {
                    self.search_dialog.call_share = None;
                } else if let Some(dock) = self.docked_parts() {
                    self.pointer.drag = Drag::CallDivider {
                        grab: x - dock.preview.x,
                    };
                }
            }
            DialogPart::Option(i) => {
                let buttons = [PanelButton::Case, PanelButton::Word, PanelButton::Regex];
                self.toggle_search_dialog_option(buttons[i]);
                return;
            }
            DialogPart::Stop => {
                self.search_dialog.engine.stop();
                return self.request_redraw();
            }
            DialogPart::CopyAll => {
                self.copy_all_docked_results();
                return;
            }
            DialogPart::OpenInEditor => {
                self.open_docked_results_in_editor();
                return;
            }
            DialogPart::Row(i) => {
                self.set_focus(Focus::SearchDock);
                let double = self.click_count(x, y) == 2;
                self.search_dialog.picked = true;
                self.search_dialog_select(i);
                if self.search_dialog.pinned == Some(PlacesKind::Calls)
                    && let Some(row) = self.call_row(i)
                    && (double || row.expanded.is_some())
                    && let Some(parts) = self.docked_parts()
                    && row
                        .arrow(parts.list.row(i, self.search_dialog.scroll))
                        .contains(x, y)
                {
                    if !double {
                        self.toggle_call(None);
                    }
                } else if double {
                    self.search_dialog_accept();
                }
            }
            _ => self.set_focus(Focus::SearchDock),
        }
        self.request_redraw();
    }

    /// 辅助栏结果标签中是否有可复制/可导出的结果。
    pub(crate) fn docked_has_results(&self) -> bool {
        let d = &self.search_dialog;
        !d.stale && !d.hits.is_empty()
    }

    /// 复制辅助栏结果列表中当前选中项所在行的完整文字。
    pub(in crate::app) fn copy_docked_search_line(&mut self) {
        let d = &self.search_dialog;
        if d.stale {
            return;
        }
        let Some(place) = d.places.as_ref().and_then(|p| p.items.get(d.selected)) else {
            return;
        };
        let files = self.export_places(
            std::slice::from_ref(place),
            d.pinned_bookmarks.and_then(|p| p.first),
        );
        self.export_results(files, None);
    }

    /// 复制辅助栏结果列表中的全部匹配行（同一行多处匹配仅输出一次）。
    pub(in crate::app) fn copy_all_docked_results(&mut self) {
        self.export_docked_results(false);
    }

    /// 将辅助栏结果列表整理后打开到新的可编辑未命名标签页，便于复制、筛选或保存。
    pub(in crate::app) fn open_docked_results_in_editor(&mut self) {
        self.export_docked_results(true);
    }

    fn export_docked_results(&mut self, open: bool) {
        let d = &self.search_dialog;
        let Some(places) = d.places.as_ref().filter(|_| self.docked_has_results()) else {
            return;
        };
        let files = self.export_places(&places.items, d.pinned_bookmarks.and_then(|p| p.first));
        let document = open.then(|| {
            if d.pinned.is_some() {
                let name = crate::field::single_line(&places.name);
                (
                    places.name.clone(),
                    format!("# {name} ({})", places.items.len()),
                )
            } else {
                let query = d.query.text().to_owned();
                let summary = crate::app::workspace::global::export_summary(&d.engine, &query);
                (query, summary)
            }
        });
        self.export_results(files, document);
    }

    /// 对选中的一条执行辅助栏结果列表的右键菜单命令：弹出菜单时已选中点到的一行，菜单打开期间
    /// 插入新结果时它的序号会变。
    pub(in crate::app) fn run_docked_search_command(
        &mut self,
        command: crate::app::input::context_menu::MenuCommand,
    ) {
        use crate::app::input::context_menu::MenuCommand;
        let path = self
            .search_dialog
            .places
            .as_ref()
            .and_then(|p| p.items.get(self.search_dialog.selected))
            .map(|place| place.path.clone());
        match command {
            MenuCommand::OpenFiles => self.search_dialog_accept(),
            MenuCommand::Copy => self.copy_docked_search_line(),
            MenuCommand::CopyAllSearchResults => self.copy_all_docked_results(),
            MenuCommand::CopyPath | MenuCommand::CopyRelativePath => {
                if let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) {
                    self.copy_path(&path, command == MenuCommand::CopyRelativePath);
                }
            }
            MenuCommand::CopyFileName => {
                if let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) {
                    self.copy_file_names(&[path]);
                }
            }
            MenuCommand::RevealInTree => {
                if let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) {
                    self.show_files();
                    self.reveal_path(&path);
                }
            }
            MenuCommand::OpenSearchInEditor => self.open_docked_results_in_editor(),
            _ => {}
        }
    }
}
