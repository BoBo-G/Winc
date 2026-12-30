//! 在诊断之间跳转，处理符号导航的协议结果。

use std::collections::HashMap;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

use ropey::Rope;
use winc_core::Lines;
use winc_editor::LARGE_FILE;
use winc_lsp::{NavigationKind, Severity};

use super::*;
use crate::app::editor::definition::{
    NavigationPoint, Place, PlacesKind, ProtocolRange, for_each_file, local_place, merge_lines,
};

impl App {
    /// 跳到下一处或上一处非提示级诊断，越过文档边界时从另一端继续。
    pub(in crate::app) fn step_lsp_problem(&mut self, forward: bool) {
        self.dismiss_hover_card();
        let Some(doc) = self.editor.active().filter(|doc| doc.has_diagnostics()) else {
            return;
        };
        let head = doc.selection.head;
        let mut first = None;
        let mut last = None;
        let mut next = None;
        for (range, item) in doc.diagnostics(0..usize::MAX) {
            if item.severity == Some(Severity::Hint) {
                continue;
            }
            first.get_or_insert(range.clone());
            last = Some(range.clone());
            if forward && range.start > head {
                next = Some(range);
                break;
            }
            if !forward && range.start < head {
                next = Some(range);
            }
        }
        let Some(range) = next.or(if forward { first } else { last }) else {
            return;
        };
        let line = doc.text().line_of(range.start);
        let card = card::DiagnosticCard::collect(doc, line, Some(range.clone()));
        self.jump_to(line, range.start - doc.text().line_start(line), 0);
        if let Some(card) = card {
            self.hint_diagnostic(card);
        }
    }
}

/// 协议导航的目的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Goal {
    /// 转到定义。
    Definition,
    /// 在旁边窗格转到定义。
    DefinitionBeside,
    /// 仅使用服务器返回的目标位置。
    Symbol(NavigationKind),
    /// 直接查找引用，或在定义处查询其他用法。
    References,
    /// 准备光标处的调用层级。
    Calls,
}

/// 显示引用查询进度前的等待时间，避免快速返回的查询在状态栏闪现。
const REFERENCE_DELAY: Duration = Duration::from_millis(300);

/// 当前窗口的引用查询进度。
#[derive(Default)]
pub(super) enum ReferenceProgress {
    #[default]
    Idle,
    Waiting(Instant),
    Shown,
}

/// 同一文档可以重新查找服务器。只有发起导航时等待的那次查找能继续这条命令。
pub(super) struct DeferredNavigation {
    ticket: Arc<()>,
    pub(super) origin: NavigationPoint,
    resume: fn(&mut App),
}

/// 等待后台读取预览行的协议导航结果，读完后列出。
pub(super) struct PlacePreviews {
    /// 查询取消或被取代时释放，后台不再请求下一个数据块。
    ticket: Arc<()>,
    /// 读好预览行的各处位置。
    receiver: mpsc::Receiver<Vec<Place>>,
    /// 列出的内容种类。
    kind: PlacesKind,
    /// 被查找的名字。
    name: String,
    /// 读完时只在发起查询的标签和位置列出结果。
    origin: NavigationPoint,
    /// 选中或直接跳转时是否在旁边窗格打开。
    beside: bool,
}

impl App {
    /// 查询光标处的定义，按需在旁边窗格打开。
    pub(in crate::app) fn lsp_definition(&mut self, beside: bool) -> bool {
        self.lsp_request_places(if beside {
            Goal::DefinitionBeside
        } else {
            Goal::Definition
        })
    }

    /// 只有当前文档没有引用查询能力时，才交由调用方做文本查找。
    pub(in crate::app) fn lsp_references(&mut self) -> bool {
        if self.lsp_request_places(Goal::References) {
            self.lsp.references = ReferenceProgress::Waiting(Instant::now() + REFERENCE_DELAY);
        } else if let Some(reason) = self.reference_unavailable() {
            self.hint_at_name(reason);
        } else {
            return false;
        }
        true
    }

    pub(in crate::app) fn reference_in_progress(&self) -> Option<&'static str> {
        matches!(self.lsp.references, ReferenceProgress::Shown)
            .then(|| t!("editor-references-waiting"))
    }

    /// 取消尚未发出的导航或进行中的引用查询。文档本身仍需完成服务器查找。
    pub(in crate::app) fn cancel_pending_navigation(&mut self) -> bool {
        let deferred = self.lsp.navigation.take().is_some();
        if matches!(self.lsp.references, ReferenceProgress::Idle) {
            return deferred;
        }
        let pending = self.pending_reference_origin().is_some();
        if pending {
            self.cancel_lsp(features::Lane::Navigation);
        }
        let preview = self.lsp.previews.take_if(|p| p.kind == PlacesKind::Usages);
        self.lsp.references = ReferenceProgress::Idle;
        self.request_redraw();
        deferred || pending || preview.is_some()
    }

    fn pending_reference_origin(&self) -> Option<NavigationPoint> {
        self.lsp.sessions.values().find_map(|session| {
            session
                .requests
                .get(&features::Lane::Navigation)?
                .reference_origin()
        })
    }

    /// 文档可能先等待读取项目配置，再查找服务器。插件安装没有确定的完成时间，不等待。
    fn navigation_ticket(&self, id: DocumentId) -> Option<&Arc<()>> {
        if let Some(lookup) = self.lsp.pending.get(&id) {
            return (!lookup.waiting).then_some(&lookup.ticket);
        }
        let path = self.editor.document(id)?.path.as_deref()?;
        self.lsp.projects.pending_read(path, id)
    }

    /// 回到原导航入口，让差异视图恢复源文档，并沿用普通标签的文本查找规则。
    pub(super) fn resume_navigation(&mut self, ticket: &Arc<()>) {
        if let Some(mut nav) = self
            .lsp
            .navigation
            .take_if(|nav| Arc::ptr_eq(&nav.ticket, ticket))
            && self.navigation_here() == Some(nav.origin)
        {
            // 读取配置后已开始查找服务器，直接改等这次查找，不重复执行导航命令。
            if let Some(next) = self.navigation_ticket(nav.origin.document) {
                nav.ticket = Arc::clone(next);
                self.lsp.navigation = Some(nav);
                return;
            }
            // 同一次引用查询进入下一阶段时，沿用已经开始的等待提示。
            let progress = std::mem::take(&mut self.lsp.references);
            (nav.resume)(self);
            if matches!(self.lsp.references, ReferenceProgress::Waiting(_)) {
                self.lsp.references = progress;
            }
        }
    }

    /// 离开发起位置后丢弃旧导航。查询引用时，等待提示也覆盖查找服务器和读取预览。
    pub(super) fn navigation_tick(&mut self, now: Instant) -> Option<Instant> {
        let waiting = if let Some(nav) = &self.lsp.navigation {
            self.navigation_here() == Some(nav.origin)
                && self
                    .navigation_ticket(nav.origin.document)
                    .is_some_and(|t| Arc::ptr_eq(t, &nav.ticket))
        } else if let Some(preview) = &self.lsp.previews {
            if self.navigation_here() == Some(preview.origin) {
                preview.kind == PlacesKind::Usages
            } else {
                self.lsp.previews = None;
                false
            }
        } else if matches!(self.lsp.references, ReferenceProgress::Idle) {
            return None;
        } else {
            self.pending_reference_origin()
                .is_some_and(|origin| self.navigation_here() == Some(origin))
        };
        if !waiting {
            self.cancel_pending_navigation();
        } else if let ReferenceProgress::Waiting(at) = self.lsp.references {
            if now < at {
                return Some(at);
            }
            self.lsp.references = ReferenceProgress::Shown;
            self.request_redraw();
        }
        None
    }

    /// 查询光标处符号的目标位置，没有结果时显示提示。
    pub(in crate::app) fn go_to_lsp_symbol(&mut self, kind: NavigationKind) {
        if !self.lsp_navigation_available(kind) {
            self.hint_at_name(match kind {
                NavigationKind::Implementation => t!("editor-implementation-unavailable"),
                NavigationKind::Supertypes => t!("editor-supertypes-unavailable"),
                NavigationKind::Declaration => t!("editor-declaration-unavailable"),
                NavigationKind::TypeDefinition => t!("editor-type-definition-unavailable"),
            });
        } else if !self.lsp_request_places(Goal::Symbol(kind)) {
            self.hint_at_name(t!("editor-definition-no-name"));
        }
    }

    /// 当前文档是否关联了支持此跳转的已就绪服务器。
    pub(in crate::app) fn lsp_navigation_available(&self, kind: NavigationKind) -> bool {
        self.lsp_any(|caps| kind.supported(caps))
    }

    /// 查看光标处方法的调用链。
    pub(in crate::app) fn show_call_hierarchy(&mut self) {
        if !self.lsp_request_places(Goal::Calls) {
            self.hint_at_name(t!("editor-call-failed"));
        }
    }

    pub(in crate::app) fn call_hierarchy_available(&self) -> bool {
        self.lsp_any(|caps| caps.interactive.call_hierarchy)
    }

    /// 向服务器查询光标处符号的位置，返回是否已发出请求或正在等待服务器查找。
    fn lsp_request_places(&mut self, goal: Goal) -> bool {
        use features::Feature;

        self.cancel_pending_navigation();
        self.lsp.previews = None;
        let Some(doc) = self.editor.active() else {
            return false;
        };
        let attached = doc.lsp_attached();
        if !attached && (!doc.supports_lsp() || !self.lsp_language(doc)) {
            return false;
        }
        let span = self.name_span();
        let name = span.and_then(|(start, end)| doc.text_range(start, end));
        let name = match (goal, name) {
            (_, Some(name)) => name,
            // 查询层级时允许光标停在声明空白或符号上，由服务器解析名称。
            (Goal::Symbol(NavigationKind::Supertypes) | Goal::Calls, None) => String::new(),
            (_, None) => return false,
        };
        let Some(origin) = self.navigation_here() else {
            return false;
        };
        if !attached {
            // 只在差异中显示的本机文件没有独立标签，首次导航时才需要查找服务器。
            let resume: fn(&mut App) = match goal {
                Goal::Definition => Self::go_to_definition,
                Goal::DefinitionBeside => Self::go_to_definition_beside,
                Goal::References => Self::find_references,
                Goal::Symbol(_) | Goal::Calls => return false,
            };
            self.lsp_opened(origin.document);
            if let Some(ticket) = self.navigation_ticket(origin.document) {
                self.lsp.navigation = Some(DeferredNavigation {
                    ticket: ticket.clone(),
                    origin,
                    resume,
                });
                return true;
            }
        }
        let feature = Feature::Navigate { goal, name, origin };
        self.request_lsp_in(origin.document, feature, move |doc, caps| {
            // 光标紧贴名字末尾（如点击方法名末字符右半边落在 `(` 前）时，向服务器查询名字最后
            // 一个字符的位置，避免服务器将分隔符视作无符号而放弃跳转。
            let head = match span {
                Some((start, end)) if doc.selection.head == end && start < end => end - 1,
                _ => doc.selection.head,
            };
            let position = caps.encoding.position(doc.text().rope()?, head)?;
            match goal {
                Goal::References if caps.references => Some(winc_lsp::Request::References {
                    position,
                    include_declaration: false,
                }),
                Goal::Definition | Goal::DefinitionBeside if caps.definition => {
                    Some(winc_lsp::Request::Definition(position))
                }
                Goal::Calls if caps.interactive.call_hierarchy => {
                    Some(winc_lsp::Request::Interactive(
                        winc_lsp::InteractiveRequest::PrepareCallHierarchy(position),
                    ))
                }
                Goal::Symbol(NavigationKind::Supertypes) if caps.interactive.type_hierarchy => {
                    Some(winc_lsp::Request::Interactive(
                        winc_lsp::InteractiveRequest::PrepareTypeHierarchy(position),
                    ))
                }
                Goal::Symbol(kind) if kind.supported(caps) => {
                    Some(winc_lsp::Request::Navigate(kind, position))
                }
                _ => None,
            }
        })
    }

    /// 处理服务器报告的位置：只有一处时直接跳转，多处时列出供选择。
    ///
    /// 定义只指向光标所在的名字时改为查询用法。
    /// 定义查询失败或没有结果时回退到文本查找；引用查询区分失败和无结果。
    pub(super) fn lsp_navigation_result(
        &mut self,
        key: ServerKey,
        goal: Goal,
        name: String,
        wake: u64,
        encoding: winc_lsp::PositionEncoding,
        result: Result<winc_lsp::Response, winc_lsp::RequestError>,
    ) {
        use winc_lsp::{InteractiveRequest, InteractiveResponse, Request, Response};

        if goal == Goal::Calls {
            return self.start_calls(wake, encoding, result);
        }
        let mut locations = match result {
            Err(error) if goal == Goal::References => {
                return self.hint_at_name(match error {
                    RequestError::Timeout => t!("editor-references-timeout"),
                    RequestError::Closed => t!("editor-references-disconnected"),
                    _ => t!("editor-references-failed"),
                });
            }
            Ok(Response::Interactive(InteractiveResponse::TypeHierarchyItems(items))) => {
                if let Some(item) = items.into_iter().next()
                    && let Some(origin) = self.navigation_here()
                {
                    let display = if item.name.is_empty() {
                        name.clone()
                    } else {
                        item.name.clone()
                    };
                    if self.request_lsp_to(
                        origin.document,
                        key,
                        features::Feature::Navigate {
                            goal,
                            name: display,
                            origin,
                        },
                        move |_, caps| {
                            caps.interactive.type_hierarchy.then(|| {
                                Request::Interactive(InteractiveRequest::TypeHierarchySupertypes(
                                    item.clone(),
                                ))
                            })
                        },
                    ) {
                        return;
                    }
                }
                Vec::new()
            }
            Ok(
                Response::Definition(locations)
                | Response::Navigation(locations)
                | Response::References(locations)
                | Response::Interactive(InteractiveResponse::Locations(locations)),
            ) => locations,
            _ => Vec::new(),
        };
        // 服务器可能重复报告同一位置，列表中只保留首次出现的一项。
        let mut seen = std::collections::HashSet::with_capacity(locations.len());
        locations.retain(|location| {
            let start = location.selection.start;
            seen.insert((location.uri.clone(), start.line, start.character))
        });
        if goal == Goal::Symbol(NavigationKind::Supertypes)
            && self.lsp_points_at_caret(&locations, encoding)
        {
            locations.clear();
        }
        if matches!(goal, Goal::Definition | Goal::DefinitionBeside)
            && self.lsp_points_at_caret(&locations, encoding)
        {
            if !self.lsp_references() {
                if goal == Goal::DefinitionBeside {
                    self.text_definition_beside();
                } else {
                    self.text_definition();
                }
            }
            return;
        }
        let source = self.lsp_source(wake);
        let mut items: Vec<_> = locations
            .into_iter()
            .filter_map(|location| self.lsp_place(location, source.clone(), encoding, &name))
            .collect();
        // 查找引用/用法遵循工作区的 `files.exclude`；跳转定义/声明等保留，避免无法跳进外部或生成代码。
        if goal == Goal::References {
            items.retain(|place| {
                let (root, rules) = winc_editor::rules_for(&place.path);
                !rules.excludes_any(&root, &place.path)
            });
        }
        let beside = goal == Goal::DefinitionBeside;
        match (goal, items.as_slice()) {
            (Goal::Definition, []) => return self.text_definition(),
            (Goal::DefinitionBeside, []) => return self.text_definition_beside(),
            (Goal::References, []) => {
                return self.hint_at_name(t!("editor-usages-not-found", name = name.as_str()));
            }
            (Goal::Symbol(kind), []) => {
                let name = name.as_str();
                return self.hint_at_name(match kind {
                    NavigationKind::Implementation => {
                        t!("editor-implementation-not-found", name = name)
                    }
                    NavigationKind::Supertypes => {
                        if name.is_empty() {
                            t!("editor-definition-no-name").to_owned()
                        } else {
                            t!("editor-supertypes-not-found", name = name)
                        }
                    }
                    NavigationKind::Declaration => t!("editor-declaration-not-found", name = name),
                    NavigationKind::TypeDefinition => {
                        t!("editor-type-definition-not-found", name = name)
                    }
                });
            }
            (_, [only]) if beside => return self.open_place_beside(only, &name),
            (_, [only]) => return self.open_place(only, &name),
            _ => {}
        }
        let kind = match goal {
            Goal::Definition | Goal::DefinitionBeside => PlacesKind::Definitions,
            Goal::Symbol(NavigationKind::Implementation) => PlacesKind::Implementations,
            Goal::Symbol(NavigationKind::Supertypes) => PlacesKind::Supertypes,
            Goal::Symbol(NavigationKind::Declaration) => PlacesKind::Declarations,
            Goal::Symbol(NavigationKind::TypeDefinition) => PlacesKind::TypeDefinitions,
            Goal::References => PlacesKind::Usages,
            Goal::Calls => unreachable!(),
        };
        if items.iter().all(|place| place.col.is_some()) {
            return self.list_lsp_places(kind, name, items, beside);
        }
        let Some(origin) = self.navigation_here() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let previews = PlacePreviews {
            ticket: Arc::new(()),
            receiver,
            kind,
            name,
            origin,
            beside,
        };
        let ticket = Arc::downgrade(&previews.ticket);
        let read = move |path: &Path| read_text(path, &ticket);
        let Some(proxy) = self.link.proxy.clone() else {
            // 测试中没有事件循环，同步读取。
            return self.list_lsp_places(kind, previews.name, read_previews(items, read), beside);
        };
        winc_editor::background::spawn_blocking(move || {
            let items = read_previews(items, read);
            if sender.send(items).is_ok() {
                let _ = proxy.send_event(UserEvent::Definitions);
            }
        });
        self.lsp.previews = Some(previews);
    }

    /// 后台读好预览行后列出协议导航的结果。
    pub(in crate::app) fn poll_lsp_places(&mut self) {
        let Some(previews) = self.lsp.previews.take() else {
            return;
        };
        let items = match previews.receiver.try_recv() {
            Ok(items) => items,
            Err(mpsc::TryRecvError::Empty) => {
                self.lsp.previews = Some(previews);
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => return,
        };
        if self.navigation_here() == Some(previews.origin) {
            let (kind, name, beside) = (previews.kind, previews.name, previews.beside);
            if self.diff_navigation_doc().is_some() {
                let list = |app: &mut App| app.list_lsp_places(kind, name, items, beside);
                self.in_active_diff(|app| app.in_diff_navigation(list));
            } else {
                self.list_lsp_places(kind, name, items, beside);
            }
            self.request_redraw();
        }
    }

    /// 列出协议导航的多处结果。
    ///
    /// 用法按当前文件在前、其余按路径和行号排列，同一行的几处合并成一项。
    /// 合并后只剩一处时直接跳转。其他结果保持服务器给出的顺序。
    fn list_lsp_places(
        &mut self,
        kind: PlacesKind,
        name: String,
        mut items: Vec<Place>,
        beside: bool,
    ) {
        if kind == PlacesKind::Usages {
            let from = self.editor.active().and_then(|doc| doc.path.clone());
            let key = |p: &Place| {
                let range = p
                    .protocol_range
                    .as_ref()
                    .map(|location| location.range.start);
                (
                    Some(&p.path) != from.as_ref(),
                    p.relative.clone(),
                    p.line,
                    range,
                )
            };
            items.sort_by_cached_key(key);
            merge_lines(&mut items);
        }
        match items.as_slice() {
            [only] if beside => self.open_place_beside(only, &name),
            [only] => self.open_place(only, &name),
            _ => self.show_places_in(kind, name, items, beside),
        }
    }

    /// `locations` 是否都指向光标所在的名字，即光标原本就在定义上。
    fn lsp_points_at_caret(
        &self,
        locations: &[winc_lsp::Location],
        encoding: winc_lsp::PositionEncoding,
    ) -> bool {
        let Some(doc) = self.editor.active() else {
            return false;
        };
        let (Some(path), Some(rope)) = (doc.path.as_deref(), doc.text().rope()) else {
            return false;
        };
        let Some(caret) = encoding.position(rope, doc.selection.head) else {
            return false;
        };
        !locations.is_empty()
            && locations.iter().all(|location| {
                let range = location.selection;
                self.lsp_uri_path(&location.uri).as_deref() == Some(path)
                    && (range.start..=range.end).contains(&caret)
            })
    }

    /// 为已读入的文档取行预览。尚未读入的文档先以名字作预览，列出前由 [`read_previews`] 补上。
    pub(super) fn lsp_place(
        &self,
        location: winc_lsp::Location,
        source: Option<LspSource>,
        encoding: winc_lsp::PositionEncoding,
        name: &str,
    ) -> Option<Place> {
        let path = self.lsp_source_path(source.as_ref(), &location.uri)?;
        let target = ProtocolRange {
            source,
            encoding,
            range: location.selection,
        };
        let relative = winc_editor::display_path(&path, self.editor.root());
        // 待加载标签也有空的占位 Rope，预览和行号校验需要文件的实际内容。
        if let Some(rope) = self
            .editor
            .documents
            .iter()
            .find(|doc| !doc.is_pending() && doc.path.as_ref() == Some(&path))
            .and_then(|doc| doc.text().rope())
        {
            return place_in(&path, &relative, rope, target);
        }
        Some(Place {
            path,
            relative,
            line: target.range.start.line,
            col: None,
            protocol_range: Some(target),
            preview: name.to_owned(),
            marks: Vec::new(),
        })
    }

    /// 当前活动文档是否支持切换头文件/源文件（C/C++/Objective-C 文件或已接入支持切换的服务器）。
    pub(in crate::app) fn switch_header_source_available(&self) -> bool {
        self.editor.active().is_some_and(|doc| {
            doc.path.as_deref().is_some_and(|path| {
                header_source_role(path).is_some() || self.header_switch_key(doc.id).is_some()
            })
        })
    }

    /// 返回文档 `id` 已接入的、支持切换头文件/源文件的服务器键（如有）。
    fn header_switch_key(&self, id: DocumentId) -> Option<ServerKey> {
        let servers = self.lsp_servers();
        let switches = |key: &&ServerKey| {
            let name = winc_config::plugin::server_name(&key.program);
            servers
                .iter()
                .any(|server| server.switches_header && server.name.eq_ignore_ascii_case(&name))
        };
        self.lsp.keys(id).find(switches).cloned()
    }

    /// 切换当前 C/C++/Objective-C 文件对应的头文件或源文件：接入支持切换的服务器时优先发
    /// `textDocument/switchSourceHeader`，未接入或未返回结果时按同目录及 `include`/`src`
    /// 对应路径回退查找。
    pub(in crate::app) fn switch_header_source(&mut self) {
        let Some((id, path)) = self
            .editor
            .active()
            .and_then(|doc| Some((doc.id, doc.path.clone()?)))
        else {
            return;
        };
        if let Some(key) = self.header_switch_key(id)
            && self.request_lsp_to(id, key, features::Feature::SwitchSourceHeader, |_, _| {
                Some(winc_lsp::Request::Interactive(
                    winc_lsp::InteractiveRequest::SwitchSourceHeader,
                ))
            })
        {
            return;
        }
        self.switch_header_source_local(&path);
    }

    /// 处理 `textDocument/switchSourceHeader` 应答：返回有效目标路径时直接打开，否则回退本地查找。
    pub(super) fn switch_header_source_result(
        &mut self,
        result: Result<winc_lsp::Response, winc_lsp::RequestError>,
    ) {
        let current = self.editor.active().and_then(|doc| doc.path.clone());
        if let Ok(winc_lsp::Response::Interactive(
            winc_lsp::InteractiveResponse::SwitchSourceHeader(Some(uri)),
        )) = result
            && let Some(target) = self.lsp_uri_path(&uri)
            && current.as_deref() != Some(target.as_path())
        {
            self.open_path(&target);
            return;
        }
        if let Some(path) = current {
            self.switch_header_source_local(&path);
        }
    }

    /// 在已打开的文档与本地文件系统中查找 `path` 对应的头文件或源文件并打开。
    fn switch_header_source_local(&mut self, path: &Path) {
        let candidates = header_source_candidates(path);
        let found = candidates
            .iter()
            .find(|candidate| {
                self.editor
                    .documents
                    .iter()
                    .any(|doc| doc.path.as_deref() == Some(candidate.as_path()))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .find(|candidate| winc_backend::fs::exists(candidate))
            })
            .cloned();
        if let Some(target) = found {
            self.open_path(&target);
        } else {
            self.flash(t!("editor-header-source-not-found"));
        }
    }
}

/// 判断 `path` 是否为 C/C++/Objective-C 头文件或源文件，返回其对应的目标后缀与目录映射。
fn header_source_role(
    path: &Path,
) -> Option<(
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
)> {
    const HEADERS: &[&str] = &["h", "hpp", "hh", "hxx", "h++", "inl", "ipp", "tpp"];
    const SOURCES: &[&str] = &["cpp", "cc", "cxx", "c", "c++", "mm", "m"];
    const INCLUDE_DIRS: &[&str] = &["include", "inc"];
    const SOURCE_DIRS: &[&str] = &["src", "source", "sources"];

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if HEADERS.contains(&ext.as_str()) {
        Some((SOURCES, INCLUDE_DIRS, SOURCE_DIRS))
    } else if SOURCES.contains(&ext.as_str()) {
        Some((HEADERS, SOURCE_DIRS, INCLUDE_DIRS))
    } else {
        None
    }
}

/// 按 C/C++/Objective-C 常见的头文件与源文件后缀及 `include`/`src` 目录映射生成候选路径。
fn header_source_candidates(path: &Path) -> Vec<PathBuf> {
    let Some((targets, from_dirs, to_dirs)) = header_source_role(path) else {
        return Vec::new();
    };
    let Some(stem) = path.file_stem() else {
        return Vec::new();
    };
    let Some(parent) = path.parent() else {
        return Vec::new();
    };

    let mut dirs = vec![parent.to_path_buf()];
    let components: Vec<_> = parent.components().collect();
    if let Some(index) = components.iter().rposition(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|name| from_dirs.iter().any(|d| name.eq_ignore_ascii_case(d)))
    }) {
        let prefix: PathBuf = components[..index].iter().collect();
        let tail: PathBuf = components[index + 1..].iter().collect();
        for &to in to_dirs {
            dirs.push(prefix.join(to).join(&tail));
        }
    }

    let mut out = Vec::with_capacity(dirs.len() * targets.len());
    for dir in dirs {
        for &ext in targets {
            let mut file = stem.to_os_string();
            file.push(".");
            file.push(ext);
            out.push(dir.join(file));
        }
    }
    out
}

/// 返回协议位置及其起点所在行的预览。
fn place_in(path: &Path, relative: &str, text: &Rope, target: ProtocolRange) -> Option<Place> {
    let range = target.range;
    let line = range.start.line;
    // 范围的终点可以指向文件末尾，预览的起点必须位于实际存在的行。
    if line >= text.len_lines() {
        return None;
    }
    let chars = target.encoding.char_range(text, range)?;
    let col = chars.start - text.line_to_char(line);
    let end = chars.end.min(text.line_to_char(line + 1));
    let mut place = local_place(path, relative, text, line, col, end - chars.start);
    place.protocol_range = Some(target);
    Some(place)
}

/// 远端同时读取预览的文件数上限（个），与远端服务处理只读请求的线程数相同。
const REMOTE_PREVIEWS: usize = 4;

/// 按文件分组，原位补上预览。各组读完即释放全文，读取顺序不影响列表顺序和跳转目标。
fn read_previews(mut items: Vec<Place>, read: impl Fn(&Path) -> Option<Rope> + Sync) -> Vec<Place> {
    let mut files: HashMap<PathBuf, Vec<&mut Place>> = HashMap::new();
    for place in &mut items {
        if place.col.is_some() || place.protocol_range.is_none() {
            continue;
        }
        if let Some(group) = files.get_mut(&place.path) {
            group.push(place);
        } else {
            files.insert(place.path.clone(), vec![place]);
        }
    }
    let remote = files.keys().any(|path| winc_backend::is_remote(path));
    let limit = if remote && winc_backend::remote::may_block() {
        REMOTE_PREVIEWS
    } else {
        1
    };
    for_each_file(files.into_iter(), limit, |(path, places)| {
        let Some(text) = read(&path) else { return };
        for place in places {
            if let Some(target) = place.protocol_range.clone()
                && let Some(found) = place_in(&path, &place.relative, &text, target)
            {
                *place = found;
            }
        }
    });
    items
}

/// 远端大文件分段取回，取消查询后停止续读，已发出的请求仍等待返回。
struct PreviewReader<'a> {
    ticket: &'a Weak<()>,
    reader: Box<dyn Read + 'a>,
}

impl Read for PreviewReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ticket.strong_count() == 0 {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        self.reader.read(buf)
    }
}

/// 远端打开文件时一并取回文件信息和开头的内容，小文件只需一次往返。
/// 超过 [`LARGE_FILE`]、读取失败或不是 UTF-8 的文件仍以名字作预览。
fn read_text(path: &Path, ticket: &Weak<()>) -> Option<Rope> {
    if ticket.strong_count() == 0 {
        return None;
    }
    let mut file = winc_backend::fs::open(path, 0).ok()?;
    if file.metadata.len > LARGE_FILE {
        return None;
    }
    // 文件在打开后仍可能增长，实际读取时也限制大小。
    let reader = PreviewReader {
        ticket,
        reader: file.reader().ok()?,
    };
    let text = Rope::from_reader(BufReader::new(reader.take(LARGE_FILE + 1))).ok()?;
    (text.len_bytes() as u64 <= LARGE_FILE).then_some(text)
}

#[cfg(test)]
mod tests;
