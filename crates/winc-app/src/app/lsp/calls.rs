//! 调用层级：保留服务器给出的符号，展开一行时才向原进程查询它的直接调用关系。

use std::ops::Range;
use std::sync::Arc;

use winc_editor::symbols::SymbolKind;
use winc_lsp::{
    CallItem, InteractiveRequest, InteractiveResponse, PositionEncoding, Request, Response,
};
use winc_theme::TREE_INDENT;

use super::*;
use crate::app::editor::definition::{Place, Places, PlacesKind};

/// 每次查询或切换方向都换一棵树；服务器重启后，旧符号中的私有数据不得交给新进程。
pub(super) struct Tree {
    token: Rc<()>,
    doc: DocumentId,
    revision: u64,
    wake: u64,
    encoding: PositionEncoding,
    source: LspSource,
    incoming: bool,
    roots: usize,
    nodes: Vec<Node>,
    /// 列表行号到稳定节点下标的映射，折叠父项时仍保留已取得的子项。
    visible: Vec<usize>,
}

struct Node {
    parent: Option<usize>,
    depth: usize,
    item: Arc<CallItem>,
    place: Place,
    children: Children,
}

enum Children {
    Unknown,
    Loading,
    Failed,
    Recursive,
    Loaded { range: Range<usize>, open: bool },
}

/// 调用树一行的绘制和点击信息。
pub(crate) struct CallRow<'a> {
    pub(crate) name: &'a str,
    pub(crate) kind: SymbolKind,
    pub(crate) note: &'static str,
    pub(crate) expanded: Option<bool>,
    depth: usize,
}

impl CallRow<'_> {
    /// 深层调用仍要给名字留出空间。绘制与点击按同样的完整缩进级数定位。
    pub(crate) fn visible_depth(&self, width: f32) -> usize {
        self.depth.min((width * 0.35 / TREE_INDENT) as usize)
    }

    pub(crate) fn arrow(&self, row: cpui_render::Rect) -> cpui_render::Rect {
        let indent = self.visible_depth(row.w) as f32 * TREE_INDENT;
        cpui_render::Rect::new(row.x + 8.0 + indent, row.y, 20.0, row.h)
    }
}

impl Tree {
    /// 从指定节点沿父链接回到本条调用链的根，包含起点。
    fn path(&self, start: Option<usize>) -> impl Iterator<Item = &Node> {
        std::iter::successors(start, move |&i| self.nodes[i].parent).map(move |i| &self.nodes[i])
    }

    fn children(&self, app: &App, parent: Option<usize>, items: Vec<CallItem>) -> Vec<Node> {
        let mut nodes = Vec::new();
        let depth = parent.map_or(0, |i| self.nodes[i].depth + 1);
        let above = parent.map(|i| self.nodes[i].item.as_ref());
        for item in items {
            let item = Arc::new(item);
            let recursive = self.path(parent).any(|node| {
                let ancestor = &node.item.location;
                ancestor.uri == item.location.uri && ancestor.selection == item.location.selection
            });
            for location in item.targets(above, self.incoming) {
                if let Some(place) = app.lsp_place(
                    location,
                    Some(self.source.clone()),
                    self.encoding,
                    &item.name,
                ) {
                    nodes.push(Node {
                        parent,
                        depth,
                        item: Arc::clone(&item),
                        place,
                        children: if recursive {
                            Children::Recursive
                        } else {
                            Children::Unknown
                        },
                    });
                }
            }
        }
        nodes
    }

    fn current(&self, app: &App) -> bool {
        app.editor
            .document(self.doc)
            .is_some_and(|doc| doc.revision == self.revision && doc.lsp_attached_to(self.wake))
    }

    fn rows(&mut self) -> Places {
        self.visible.clear();
        let mut stack: Vec<_> = (0..self.roots).rev().collect();
        let mut items = Vec::new();
        while let Some(i) = stack.pop() {
            self.visible.push(i);
            let node = &self.nodes[i];
            items.push(node.place.clone());
            if let Children::Loaded { range, open: true } = &node.children {
                stack.extend(range.clone().rev());
            }
        }
        Places {
            kind: PlacesKind::Calls,
            ..Places::search(self.nodes[0].item.name.clone(), items)
        }
    }
}

impl App {
    pub(super) fn start_calls(
        &mut self,
        wake: u64,
        encoding: PositionEncoding,
        result: Result<Response, RequestError>,
    ) {
        let Ok(Response::Interactive(InteractiveResponse::Calls(items))) = result else {
            return self.hint_at_name(t!("editor-call-failed"));
        };
        let (Some(doc), Some(source)) = (self.editor.active(), self.lsp_source(wake)) else {
            return;
        };
        let mut tree = Tree {
            token: Rc::new(()),
            doc: doc.id,
            revision: doc.revision,
            wake,
            encoding,
            source,
            incoming: true,
            roots: 0,
            nodes: Vec::new(),
            visible: Vec::new(),
        };
        tree.nodes = tree.children(self, None, items);
        tree.roots = tree.nodes.len();
        if tree.roots == 0 {
            return self.hint_at_name(t!("editor-call-none"));
        }
        self.cancel_call_requests();
        self.lsp.calls = Some(tree);
        self.expand_call(0);
        self.refresh_calls(true);
    }

    /// 关闭旧标签时，新查询可能还在准备根节点。只取消调用层级请求，保留同通道的其他导航。
    fn cancel_call_requests(&mut self) {
        use features::Feature;

        let hub = self.lsp_hub();
        for (key, session) in &mut self.lsp.sessions {
            let pending = session.requests.extract_if(|_, p| {
                matches!(
                    p.feature,
                    Feature::Calls { .. }
                        | Feature::Navigate {
                            goal: navigation::Goal::Calls,
                            ..
                        }
                )
            });
            for (_, request) in pending {
                hub.borrow_mut().cancel(key, request.id);
            }
        }
    }

    pub(in crate::app) fn close_calls(&mut self) {
        self.cancel_call_requests();
        self.lsp.calls = None;
    }

    pub(crate) fn calls_current(&self) -> bool {
        self.lsp
            .calls
            .as_ref()
            .is_some_and(|tree| tree.current(self))
    }

    pub(crate) fn calls_incoming(&self) -> bool {
        self.lsp.calls.as_ref().is_some_and(|tree| tree.incoming)
    }

    pub(in crate::app) fn change_calls_direction(&mut self, incoming: bool) {
        if !self.calls_current() || self.calls_incoming() == incoming {
            return;
        }
        self.cancel_call_requests();
        let Some(tree) = &mut self.lsp.calls else {
            return;
        };
        tree.token = Rc::new(());
        tree.incoming = incoming;
        tree.nodes.truncate(tree.roots);
        for node in &mut tree.nodes {
            node.children = Children::Unknown;
        }
        self.expand_call(0);
        self.refresh_calls(true);
    }

    fn expand_call(&mut self, node: usize) {
        let Some(tree) = self.lsp.calls.as_ref() else {
            return;
        };
        let (incoming, doc) = (tree.incoming, tree.doc);
        let key = (*tree.source.0).clone();
        let item = Arc::clone(&tree.nodes[node].item);
        let feature = features::Feature::Calls {
            tree: Rc::clone(&tree.token),
            node,
        };
        let sent = tree.current(self)
            && self.request_lsp_to(doc, key, feature, move |_, caps| {
                caps.interactive.call_hierarchy.then(|| {
                    Request::Interactive(InteractiveRequest::Calls {
                        incoming,
                        item: Arc::clone(&item),
                    })
                })
            });
        if let Some(tree) = &mut self.lsp.calls {
            tree.nodes[node].children = if sent {
                Children::Loading
            } else {
                Children::Failed
            };
        }
    }

    pub(super) fn calls_answered(
        &mut self,
        token: &Rc<()>,
        node: usize,
        wake: u64,
        result: Result<Response, RequestError>,
    ) {
        let Some(mut tree) = self.lsp.calls.take_if(|t| Rc::ptr_eq(&t.token, token)) else {
            return;
        };
        let children = match result {
            Ok(Response::Interactive(InteractiveResponse::Calls(items)))
                if wake == tree.wake && tree.current(self) =>
            {
                let start = tree.nodes.len();
                let children = tree.children(self, Some(node), items);
                tree.nodes.extend(children);
                Children::Loaded {
                    range: start..tree.nodes.len(),
                    open: true,
                }
            }
            _ => Children::Failed,
        };
        tree.nodes[node].children = children;
        self.lsp.calls = Some(tree);
        self.refresh_calls(false);
    }

    fn refresh_calls(&mut self, reveal: bool) {
        let Some(tree) = self.lsp.calls.as_mut() else {
            return;
        };
        let index = self.search_dialog.result_index(PlacesKind::Calls);
        let previous = tree.visible.get(index).copied();
        let places = tree.rows();
        let selected = previous.and_then(|id| tree.visible.iter().position(|&i| i == id));
        self.list_calls(places, (!reveal).then_some(selected.unwrap_or(0)));
    }

    /// 单击箭头切换，方向键展开、折叠或在父子节点间移动。
    pub(in crate::app) fn toggle_call(&mut self, direction: Option<bool>) {
        if self.search_dialog.pinned != Some(PlacesKind::Calls) {
            return;
        }
        let Some(tree) = &mut self.lsp.calls else {
            return;
        };
        let row = self.search_dialog.selected;
        let Some(&i) = tree.visible.get(row) else {
            return;
        };
        match &mut tree.nodes[i].children {
            Children::Loaded { range, open }
                if !Range::is_empty(range) && direction != Some(*open) =>
            {
                *open = !*open;
                self.refresh_calls(false);
            }
            Children::Unknown | Children::Failed if direction != Some(false) => {
                self.expand_call(i);
                self.request_redraw();
            }
            Children::Loaded { range, open: true }
                if !Range::is_empty(range) && direction == Some(true) =>
            {
                self.search_dialog_select(row + 1)
            }
            _ if direction == Some(false) => {
                if let Some(parent) = tree.nodes[i].parent
                    && let Some(at) = tree.visible.iter().position(|&n| n == parent)
                {
                    self.search_dialog_select(at);
                }
            }
            _ => {}
        }
    }

    /// 先返回选中项和直接相邻的符号，标题空间不足时优先展示这一段。
    pub(crate) fn call_path(&self) -> impl Iterator<Item = &str> {
        self.lsp
            .calls
            .iter()
            .flat_map(move |tree| tree.path(tree.visible.get(self.search_dialog.selected).copied()))
            .map(|node| node.item.name.as_str())
    }

    pub(crate) fn call_row(&self, row: usize) -> Option<CallRow<'_>> {
        let tree = self.lsp.calls.as_ref()?;
        let node = &tree.nodes[*tree.visible.get(row)?];
        let current = tree.current(self);
        let (expanded, note) = match &node.children {
            Children::Unknown | Children::Loading | Children::Failed if !current => (None, ""),
            Children::Unknown => (Some(false), ""),
            Children::Loading => (None, t!("editor-call-loading")),
            Children::Failed => (Some(false), t!("editor-call-retry")),
            Children::Recursive => (None, t!("editor-call-recursive")),
            Children::Loaded { range, .. } if range.is_empty() => {
                let note = if tree.incoming {
                    t!("editor-call-no-callers")
                } else {
                    t!("editor-call-no-callees")
                };
                (None, note)
            }
            Children::Loaded { open, .. } => (Some(*open), ""),
        };
        Some(CallRow {
            name: &node.item.name,
            kind: node
                .item
                .kind
                .map_or(SymbolKind::Function, symbols::outline_kind),
            note: if !current && node.parent.is_none() {
                t!("editor-call-expired")
            } else {
                note
            },
            expanded,
            depth: node.depth,
        })
    }
}
