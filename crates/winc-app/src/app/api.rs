//! Markdown 接口文档原生调试控制器：缓存解析、双向参数表联动、无损补丁写回、分层环境变量、
//! 请求发送与 `# @capture` 响应捕获、响应同步与期望对比，以及 `OpenAPI` / Bruno 导入。

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use cpui_render::Rect;
use winc_api::{
    ApiDocument, BodyFormat, CaptureRule, DetectionLevel, Endpoint, EnvStore, HttpRequestBlock,
    ImportOptions, ImportResult, LiveResponse, ParamLocation, ParamRow, ParamTable, ParamTableKind,
    RequiredFlag, ResponseSyncReport, TextEdit, apply_edits, compare_response, detect_api_document,
    detect_body_format, extract_captures, extract_path_params, format_form_pairs,
    format_multipart_pairs, import_bru_file, import_bruno_dir, import_openapi,
    import_opencollection_yaml, list_env_profiles, parse_document, parse_form_pairs,
    parse_http_request_block, parse_multipart_pairs, patch_http_request, patch_request_params,
    patch_request_sync_both, patch_response_sync, resolve_endpoint_request, set_body_format,
    sync_http_to_request_params, sync_live_response,
};
use winc_core::{Change, EditKind, Selection, Transaction};
use winc_editor::diff_view::{DiffSide, DiffView};
use winc_editor::http::{Request as HttpRequest, Response as HttpResponse, SendError};
use winc_editor::{DocumentId, PreviewKind, PreviewMode};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::*;
use crate::app::editor::http::send_error;
use crate::app::workspace::files::Pick;
use crate::field::TextField;

/// 供方法下拉框与按钮循环使用的 HTTP 方法列表。
pub(crate) const API_METHODS: &[&str] =
    &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// 请求区子标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ApiRequestTab {
    /// 多行请求体编辑器（支持 无 / JSON / Form / Multipart / XML / Text）。
    #[default]
    Body,
    /// 请求头列表。
    Headers,
    /// 展开变量后的最终 HTTP 请求预览。
    Preview,
}

/// 响应区子标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ApiResponseTab {
    /// 响应正文（自动美化并语法高亮 JSON）。
    #[default]
    Body,
    /// 响应头列表。
    Headers,
    /// 响应参数表（含文档漂移标记与说明编辑）。
    Params,
}

/// 调试视图内打开的轻量级下拉弹层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ApiDropdown {
    /// 无下拉弹层。
    #[default]
    None,
    /// HTTP 方法选择器。
    Method,
}

/// 当前持有 [`Focus::ApiField`] 的输入目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiEditTarget {
    /// 顶部请求 URL 输入框。
    Url,
    /// 按需路径参数条第 `index` 个占位符输入框。
    PathParam(usize),
    /// 多行请求体输入框。
    Body,
    /// 响应正文多行只读区（支持鼠标划选与 `⌘C` 复制局部文本）。
    RespBody,
    /// 解析预览多行只读区（支持鼠标划选与 `⌘C` 复制局部文本）。
    Preview,
    /// Form / Multipart 表格第 `row` 行的字段名单元格。
    FormKey(usize),
    /// Form / Multipart 表格第 `row` 行的字段值单元格。
    FormValue(usize),
    /// 请求头第 `row` 行的名称单元格。
    HeaderName(usize),
    /// 请求头第 `row` 行的值单元格。
    HeaderValue(usize),
    /// 响应参数表第 `row` 行的说明单元格。
    RespParamDesc(usize),
}

/// API 调试视图中的所有可点击命中目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiHit {
    /// 点击「▶ 发送」或发送中「■ 取消」。
    SendRequest,
    /// 选中顶部接口切换标签的第 `index` 项（仅单文件多接口时显示）。
    Endpoint(usize),
    /// 点击方法按钮打开方法选择弹层。
    MethodButton,
    /// 选中第 `index` 个 HTTP 方法。
    MethodChoice(usize),
    /// 点击 URL 输入框。
    UrlField,
    /// 点击路径参数条第 `index` 个输入框。
    PathParam(usize),
    /// 切换请求区子标签。
    ReqTab(ApiRequestTab),
    /// 编辑第 `row` 行请求头名。
    HeaderName(usize),
    /// 编辑第 `row` 行请求头值。
    HeaderValue(usize),
    /// 删除第 `row` 行请求头。
    HeaderDelete(usize),
    /// 追加一行请求头。
    HeaderAdd,
    /// 点击多行请求体输入框。
    BodyField,
    /// 点击只读响应正文区（放置选区/拖选复制）。
    RespBodyField,
    /// 点击只读解析预览区（放置选区/拖选复制）。
    PreviewField,
    /// 拖动请求区与响应区之间的上下分屏分隔线。
    SplitDivider,
    /// 拖动对应滚动区域的细滚动条滑块（0=请求列表, 1=响应列表, 2=请求体, 3=响应体, 4=解析预览）。
    Scrollbar(u8),
    /// 切换请求体格式（无 / JSON / Form / Multipart / XML / Text）。
    BodyFormat(BodyFormat),
    /// 格式化请求体 JSON。
    FormatBodyJson,
    /// 编辑 Form / Multipart 第 `row` 行的字段名。
    FormKey(usize),
    /// 切换 Multipart 第 `row` 行的字段类型（文本 / 文件）。
    FormTypeToggle(usize),
    /// 编辑 Form / Multipart 第 `row` 行的字段值或文件路径。
    FormValue(usize),
    /// 为 Multipart 第 `row` 行打开系统文件选择器。
    FormPickFile(usize),
    /// 删除 Form / Multipart 第 `row` 行字段。
    FormDelete(usize),
    /// 追加一行 Form / Multipart 文本字段。
    FormAdd,
    /// 追加一行 Multipart 文件上传字段并打开文件选择器。
    FormAddFile,
    /// 切换响应区子标签。
    RespTab(ApiResponseTab),
    /// 对比自动同步前的文档基线与本次实测响应（打开 Winc 并排差异视图）。
    CompareExpectedResponse,
    /// 复制响应正文到剪贴板。
    CopyResponseBody,
    /// 切换第 `row` 行响应参数必含标记。
    RespParamRequired(usize),
    /// 编辑第 `row` 行响应参数说明。
    RespParamDesc(usize),
}

/// 解析预览标签页的渲染缓存（避免每帧读取 `.env` 与重新展开模板变量）。
pub(crate) struct ApiPreviewCache {
    pub(crate) doc_id: DocumentId,
    pub(crate) revision: u64,
    pub(crate) endpoint_idx: usize,
    pub(crate) runtime_rev: u64,
    pub(crate) line_count: usize,
}

/// 响应正文的格式化行缓存（避免每帧重新解析 JSON 与逐行克隆字符串，同时记录二进制响应元信息）。
pub(crate) struct ApiRespBodyCache {
    pub(crate) doc_id: DocumentId,
    pub(crate) revision: u64,
    pub(crate) endpoint_id: String,
    pub(crate) live_rev: u64,
    pub(crate) is_json: bool,
    pub(crate) is_binary: bool,
    pub(crate) binary_summary: String,
    pub(crate) lines: Vec<String>,
}

/// 发起 API HTTP 请求的来源上下文，供后台响应返回时路由处理。
#[derive(Debug, Clone)]
pub(crate) struct ApiHttpContext {
    /// 请求关联的接口 ID（用于缓存实测响应）。
    pub(crate) endpoint_id: Option<String>,
    /// 本次请求携带的 `# @capture` 响应提取规则。
    pub(crate) captures: Vec<CaptureRule>,
    /// 是否同时在 Winc 分屏只读标签中展示响应（Markdown 预览区代码块直接点击运行时为真）。
    pub(crate) open_split_tab: bool,
}

/// API 调试视图的运行时状态（挂在 `App` 上）。
pub(crate) struct ApiState {
    /// 上一次解析缓存对应的文档 ID。
    pub(crate) doc_id: Option<DocumentId>,
    /// 上一次解析缓存对应的文档版本号。
    pub(crate) doc_revision: u64,
    /// 上一次解析得到的接口文档结构。
    pub(crate) parsed: Option<ApiDocument>,
    /// 轻量接口文档探测缓存（避免在源码/预览态每帧拷贝整篇 Rope 文本）。
    pub(crate) detection_cache: Cell<Option<(DocumentId, u64, DetectionLevel)>>,
    /// 各文档的模式覆写：`true` 强制显示调试视图，`false` 保持 Markdown 预览。
    pub(crate) debug_override: HashMap<DocumentId, bool>,
    /// 各文档当前选中的接口下标。
    pub(crate) selected_endpoint: HashMap<DocumentId, usize>,
    /// 各文档当前激活的 `.env.<profile>` 名称。
    pub(crate) selected_profile: HashMap<DocumentId, Option<String>>,
    /// 上次扫描 `.env.<profile>` 的目录，目录未变时不重复访问磁盘。
    pub(crate) profiles_dir: Option<PathBuf>,
    /// 当前文档同目录下发现的 `.env.<profile>` 列表。
    pub(crate) profiles: Vec<String>,
    /// 各文档会话内通过 `# @capture` 捕获的运行时变量。
    pub(crate) runtime_vars: HashMap<DocumentId, Vec<(String, String)>>,
    /// 运行时变量或环境变更计数（供解析预览缓存失效判断）。
    pub(crate) runtime_rev: u64,
    /// 各 `(文档, 接口 ID)` 最近一次实测得到的 HTTP 响应。
    pub(crate) live_responses: HashMap<(DocumentId, String), LiveResponse>,
    /// 实测响应更新计数（供响应正文行缓存失效判断）。
    pub(crate) live_rev: u64,
    /// 各 `(文档, 接口 ID)` 最近一次响应同步或对比摘要。
    pub(crate) sync_reports: HashMap<(DocumentId, String), ResponseSyncReport>,
    /// 自动同步响应前保留的文档期望基线（状态码, 美化正文），供「对比变更」查看本次响应差异。
    pub(crate) pre_sync_expected: HashMap<(DocumentId, String), (Option<u16>, String)>,
    /// 解析预览行缓存。
    pub(crate) preview_cache: Option<ApiPreviewCache>,
    /// 响应正文格式化行缓存。
    pub(crate) resp_body_cache: Option<ApiRespBodyCache>,
    /// 当前选中的请求区子标签。
    pub(crate) req_tab: ApiRequestTab,
    /// 当前选中的响应区子标签。
    pub(crate) resp_tab: ApiResponseTab,
    /// 当前打开的内联下拉弹层。
    pub(crate) dropdown: ApiDropdown,
    /// 请求 URL 单行输入框。
    pub(crate) url_field: TextField,
    /// 请求正文多行输入框。
    pub(crate) body_field: TextField,
    /// 响应正文只读划选多行文本（响应体 `<= 64 KiB` 时启用软折行与局部划选复制）。
    pub(crate) resp_body_field: TextField,
    /// 当前响应正文是否走可划选的 `resp_body_field`（超大响应自动退回 O(visible) 切片模式）。
    pub(crate) resp_body_use_field: bool,
    /// 解析预览只读划选多行文本。
    pub(crate) preview_field: TextField,
    /// 当前请求体（JSON 格式下）是否为合法 JSON（仅在加载/编辑时更新，绘制热路径 O(1) 读取）。
    pub(crate) body_json_valid: bool,
    /// 表格单元格编辑时的单行输入框。
    pub(crate) cell_field: TextField,
    /// 尚未输入名称的新增请求头草稿行（输入首字符前不写入 `.md`，失焦/Esc 自动丢弃）。
    pub(crate) pending_header: Option<(String, String)>,
    /// 尚未输入名称的新增 Form / Multipart 草稿行（输入首字符前不写入 `.md`）。
    pub(crate) pending_form: Option<(String, String)>,
    /// 当前正在编辑的目标字段。
    pub(crate) editing: Option<ApiEditTarget>,
    /// 当前加载到 `url_field`/`body_field` 的 `(doc_id, revision, endpoint_idx)`。
    pub(crate) loaded_key: Option<(DocumentId, u64, usize)>,
    /// 上一帧绘制的整个 API 调试视图区域。
    pub(crate) area: Rect,
    /// 用户拖动过的上下分屏比例（`None` 时根据有无请求体自适应分配）。
    pub(crate) split_ratio: Option<f32>,
    /// 上一帧绘制的上下分屏总区域（用于拖动分隔线换算比例）。
    pub(crate) split_area: Rect,
    /// 各滚动区细滚动条的 `(轨道矩形, 内容总高, 可见高度)`，用于鼠标拖拽滑块。
    pub(crate) scrollbar_tracks: [(Rect, f32, f32); 5],
    /// 上一帧绘制的请求区滚动容器区域。
    pub(crate) req_rect: Rect,
    /// 请求区纵向滚动偏移。
    pub(crate) req_scroll: f32,
    /// 请求区最大可滚动距离。
    pub(crate) req_max_scroll: f32,
    /// 上一帧绘制的响应区滚动容器区域。
    pub(crate) resp_rect: Rect,
    /// 响应区纵向滚动偏移。
    pub(crate) resp_scroll: f32,
    /// 响应区最大可滚动距离。
    pub(crate) resp_max_scroll: f32,
    /// 上一帧绘制的内联下拉框区域（用于点击外部关闭）。
    pub(crate) dropdown_rect: Option<Rect>,
}

impl Default for ApiState {
    fn default() -> Self {
        Self {
            doc_id: None,
            doc_revision: 0,
            parsed: None,
            detection_cache: Cell::new(None),
            debug_override: HashMap::new(),
            selected_endpoint: HashMap::new(),
            selected_profile: HashMap::new(),
            profiles_dir: None,
            profiles: Vec::new(),
            runtime_vars: HashMap::new(),
            runtime_rev: 0,
            live_responses: HashMap::new(),
            live_rev: 0,
            sync_reports: HashMap::new(),
            pre_sync_expected: HashMap::new(),
            preview_cache: None,
            resp_body_cache: None,
            req_tab: ApiRequestTab::Body,
            resp_tab: ApiResponseTab::Body,
            dropdown: ApiDropdown::None,
            url_field: TextField::default(),
            body_field: TextField::multiline(),
            resp_body_field: TextField::multiline(),
            resp_body_use_field: true,
            preview_field: TextField::multiline(),
            body_json_valid: true,
            cell_field: TextField::default(),
            pending_header: None,
            pending_form: None,
            editing: None,
            loaded_key: None,
            area: Rect::default(),
            split_ratio: None,
            split_area: Rect::default(),
            scrollbar_tracks: [(Rect::default(), 0.0, 0.0); 5],
            req_rect: Rect::default(),
            req_scroll: 0.0,
            req_max_scroll: 0.0,
            resp_rect: Rect::default(),
            resp_scroll: 0.0,
            resp_max_scroll: 0.0,
            dropdown_rect: None,
        }
    }
}

impl App {
    /// 同步当前活动 Markdown 文档的 API 解析缓存、环境列表与编辑框内容。
    ///
    /// 文档未变化时直接命中缓存（O(1)），可在每帧绘制前安全调用。
    pub(crate) fn ensure_api_parsed(&mut self) {
        let Some(doc) = self.editor.active() else {
            self.api.doc_id = None;
            self.api.parsed = None;
            return;
        };
        if doc.preview_kind() != Some(PreviewKind::Markdown) {
            return;
        }
        let doc_id = doc.id;
        let revision = doc.revision;
        let doc_dir = doc
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);

        if self.api.profiles_dir != doc_dir {
            self.api.profiles = doc_dir
                .as_deref()
                .map(list_env_profiles)
                .unwrap_or_default();
            self.api.profiles_dir = doc_dir;
        }

        if self.api.doc_id != Some(doc_id) || self.api.doc_revision != revision {
            let text = doc.text().rope().map(|r| r.to_string()).unwrap_or_default();
            let parsed = parse_document(&text);
            self.api
                .detection_cache
                .set(Some((doc_id, revision, parsed.detection)));
            self.api.doc_id = Some(doc_id);
            self.api.doc_revision = revision;
            self.api.parsed = Some(parsed);

            // 修正选中接口下标，避免删除接口后越界
            let count = self.api.parsed.as_ref().map_or(0, |d| d.endpoints.len());
            let entry = self.api.selected_endpoint.entry(doc_id).or_insert(0);
            if count == 0 {
                *entry = 0;
            } else if *entry >= count {
                *entry = count - 1;
            }
        }

        let ep_idx = self.api_selected_index();
        let target_key = (doc_id, revision, ep_idx);
        if self.api.loaded_key != Some(target_key) {
            self.api.loaded_key = Some(target_key);
            if let Some(ep) = self
                .api
                .parsed
                .as_ref()
                .and_then(|d| d.endpoints.get(ep_idx))
            {
                let url = ep.request.as_ref().map_or("", |r| r.url.as_str());
                let raw_body = ep.request.as_ref().map_or("", |r| r.body.as_str());
                let is_json = ep
                    .request
                    .as_ref()
                    .is_some_and(|r| detect_body_format(r) == BodyFormat::Json);
                // 加载未格式化的单行合法 JSON 时，在编辑框内自动美化缩进展示
                let body = if is_json
                    && !raw_body.contains('\n')
                    && !raw_body.trim().is_empty()
                    && let Ok(parsed) = winc_api::json::JsonValue::parse_lenient(raw_body)
                {
                    std::borrow::Cow::Owned(parsed.to_pretty_string())
                } else {
                    std::borrow::Cow::Borrowed(raw_body)
                };
                if self.api.editing != Some(ApiEditTarget::Url) || self.api.url_field.text() != url
                {
                    self.api.url_field.set_text(url);
                }
                if self.api.editing != Some(ApiEditTarget::Body)
                    || self.api.body_field.text() != body.as_ref()
                {
                    self.api.body_field.set_text(&body);
                }
                self.api.body_json_valid = if is_json && !body.trim().is_empty() {
                    winc_api::json::JsonValue::parse_lenient(&body).is_ok()
                } else {
                    true
                };
            } else {
                self.api.url_field.set_text("");
                self.api.body_field.set_text("");
                self.api.body_json_valid = true;
            }
        }
    }

    /// 刷新「解析预览」只读文本缓存（文档、选中接口和运行时变量未变化时 O(1) 命中，无磁盘读取）。
    pub(crate) fn ensure_api_preview_cached(&mut self) -> usize {
        self.ensure_api_parsed();
        let Some(doc) = self.editor.active() else {
            self.api.preview_cache = None;
            return 0;
        };
        let doc_id = doc.id;
        let revision = doc.revision;
        let ep_idx = self.api_selected_index();
        let runtime_rev = self.api.runtime_rev;

        let fresh = self.api.preview_cache.as_ref().is_some_and(|c| {
            c.doc_id == doc_id
                && c.revision == revision
                && c.endpoint_idx == ep_idx
                && c.runtime_rev == runtime_rev
        });
        if !fresh {
            let mut lines: Vec<String> = Vec::new();
            if let Some(ep) = self.api_selected_endpoint().cloned() {
                let env = self.api_env_store();
                let default_auth = self
                    .api
                    .parsed
                    .as_ref()
                    .and_then(|d| d.frontmatter.auth.as_deref());
                if let Some(resolved) = resolve_endpoint_request(&ep, default_auth, &env) {
                    if !resolved.unresolved_vars.is_empty() {
                        lines.push(format!(
                            "⚠ 未定义变量：{}（请在 Frontmatter 或 `.env` 中补充）",
                            resolved.unresolved_vars.join(", ")
                        ));
                    }
                    lines.push(format!("{} {}", resolved.method, resolved.url));
                    for (k, v) in resolved.headers {
                        lines.push(format!("{k}: {v}"));
                    }
                    if !resolved.body.is_empty() {
                        lines.push(String::new());
                        for l in resolved.body.lines() {
                            lines.push(l.to_owned());
                        }
                    }
                }
            }
            let line_count = lines.len();
            let preview_text = lines.join("\n");
            if self.api.preview_field.text() != preview_text {
                self.api.preview_field.set_text(&preview_text);
                self.api.preview_field.view.scroll = 0.0;
            }
            self.api.preview_cache = Some(ApiPreviewCache {
                doc_id,
                revision,
                endpoint_idx: ep_idx,
                runtime_rev,
                line_count,
            });
        }
        self.api.preview_cache.as_ref().map_or(0, |c| c.line_count)
    }

    /// 刷新并返回「响应正文」格式化行缓存（未变化时 O(1) 命中，不重复解析 JSON 或拷贝字符串）。
    pub(crate) fn ensure_api_resp_body_cached(&mut self) -> (&[String], bool) {
        self.ensure_api_parsed();
        let Some(doc) = self.editor.active() else {
            self.api.resp_body_cache = None;
            return (&[], false);
        };
        let doc_id = doc.id;
        let revision = doc.revision;
        let live_rev = self.api.live_rev;
        let Some(ep) = self.api_selected_endpoint() else {
            self.api.resp_body_cache = None;
            return (&[], false);
        };
        let ep_id = ep.id.clone();

        let fresh = self.api.resp_body_cache.as_ref().is_some_and(|c| {
            c.doc_id == doc_id
                && c.revision == revision
                && c.endpoint_id == ep_id
                && c.live_rev == live_rev
        });
        if !fresh {
            let live_opt = self.api.live_responses.get(&(doc_id, ep_id.clone()));
            if let Some(resp) = live_opt
                && resp.is_binary()
            {
                let mime = resp.content_type().unwrap_or("application/octet-stream");
                let summary = format!("二进制响应 · {mime} · {}", resp.formatted_size());
                self.api.resp_body_use_field = false;
                if !self.api.resp_body_field.text().is_empty() {
                    self.api.resp_body_field.set_text("");
                }
                self.api.resp_body_cache = Some(ApiRespBodyCache {
                    doc_id,
                    revision,
                    endpoint_id: ep_id,
                    live_rev,
                    is_json: false,
                    is_binary: true,
                    binary_summary: summary,
                    lines: Vec::new(),
                });
            } else {
                let (formatted, is_json) = if let Some(resp) = live_opt {
                    let raw = resp.body_text();
                    match winc_api::json::JsonValue::parse_lenient(&raw) {
                        Ok(j) => (j.to_pretty_string(), true),
                        Err(_) => (raw, false),
                    }
                } else if let Some(ex) = self
                    .api_selected_endpoint()
                    .and_then(|e| e.response_example.as_ref())
                {
                    let trimmed = ex.body.trim_start();
                    let is_json = trimmed.starts_with('{') || trimmed.starts_with('[');
                    (ex.body.clone(), is_json)
                } else {
                    (String::new(), false)
                };
                let lines = if formatted.is_empty() {
                    Vec::new()
                } else {
                    formatted.lines().map(ToOwned::to_owned).collect()
                };
                // 常规响应（<= 64 KiB）接入可软折行划选的 `resp_body_field`；超大响应保留 O(visible) 快速切片
                let use_field = !formatted.is_empty() && formatted.len() <= 64 * 1024;
                self.api.resp_body_use_field = use_field;
                if use_field {
                    if self.api.resp_body_field.text() != formatted {
                        self.api.resp_body_field.set_text(&formatted);
                        self.api.resp_body_field.view.scroll = 0.0;
                    }
                } else if !self.api.resp_body_field.text().is_empty() {
                    self.api.resp_body_field.set_text("");
                }
                self.api.resp_body_cache = Some(ApiRespBodyCache {
                    doc_id,
                    revision,
                    endpoint_id: ep_id,
                    live_rev,
                    is_json,
                    is_binary: false,
                    binary_summary: String::new(),
                    lines,
                });
            }
        }
        self.api
            .resp_body_cache
            .as_ref()
            .map_or((&[], false), |c| (c.lines.as_slice(), c.is_json))
    }

    /// 判断当前活动 Markdown 文档是否命中接口文档识别（全路径 O(1) 缓存，避免每帧拷贝 Rope）。
    pub(crate) fn active_markdown_detection(&self) -> DetectionLevel {
        let Some(doc) = self.editor.active() else {
            return DetectionLevel::None;
        };
        if doc.preview_kind() != Some(PreviewKind::Markdown) {
            return DetectionLevel::None;
        }
        if self.api.doc_id == Some(doc.id)
            && self.api.doc_revision == doc.revision
            && let Some(parsed) = &self.api.parsed
        {
            return parsed.detection;
        }
        if let Some((cached_id, cached_rev, level)) = self.api.detection_cache.get()
            && cached_id == doc.id
            && cached_rev == doc.revision
        {
            return level;
        }
        let level = doc.text().rope().map_or(DetectionLevel::None, |r| {
            detect_api_document(&r.to_string())
        });
        self.api
            .detection_cache
            .set(Some((doc.id, doc.revision, level)));
        level
    }

    /// 当前活动 Markdown 文档是否属于接口文档（强触发或弱触发）。
    pub(crate) fn active_markdown_is_api(&self) -> bool {
        self.active_markdown_detection().is_api()
    }

    /// 当前编辑区是否应当渲染原生 API 调试视图。
    ///
    /// - 仅在活动标签为 Markdown 且处于 [`PreviewMode::Preview`] 时生效
    /// - 强触发（`type: api`）文档默认进入调试视图，除非用户手动切回「文档」
    /// - 弱触发或普通 Markdown 文档默认留在文档预览，点击「接口调试」或执行切换命令后进入
    pub(crate) fn api_view_active(&self) -> bool {
        let Some(doc) = self.editor.active() else {
            return false;
        };
        if doc.preview_kind() != Some(PreviewKind::Markdown)
            || doc.preview_mode() != PreviewMode::Preview
        {
            return false;
        }
        if let Some(&forced) = self.api.debug_override.get(&doc.id) {
            return forced;
        }
        self.active_markdown_detection() == DetectionLevel::Strong
    }

    /// 当前文档选中的接口下标。
    pub(crate) fn api_selected_index(&self) -> usize {
        self.editor
            .active()
            .and_then(|d| self.api.selected_endpoint.get(&d.id).copied())
            .unwrap_or(0)
    }

    /// 当前文档激活的环境名称（`None` 表示基础 `.env`）。
    pub(crate) fn api_active_profile(&self) -> Option<&str> {
        self.editor
            .active()
            .and_then(|d| self.api.selected_profile.get(&d.id))
            .and_then(Option::as_deref)
    }

    /// 构造当前文档的分层 [`EnvStore`]（含会话内 `# @capture` 运行时变量）。
    pub(crate) fn api_env_store(&self) -> EnvStore {
        let Some(doc) = self.editor.active() else {
            return EnvStore::default();
        };
        let Some(parsed) = self
            .api
            .parsed
            .as_ref()
            .filter(|_| self.api.doc_id == Some(doc.id))
        else {
            return EnvStore::default();
        };
        let profile = self.api_active_profile();
        let mut store = EnvStore::load_for_document(doc.path.as_deref(), parsed, profile);
        if let Some(captured) = self.api.runtime_vars.get(&doc.id) {
            store.apply_captures(captured.clone());
        }
        store
    }

    /// 当前选中的接口最近一次实测响应（若有）。
    pub(crate) fn api_active_live_response(&self) -> Option<&LiveResponse> {
        let doc_id = self.editor.active()?.id;
        let ep = self.api_selected_endpoint()?;
        self.api.live_responses.get(&(doc_id, ep.id.clone()))
    }

    /// 当前选中的接口最近一次同步/漂移报告（若有）。
    pub(crate) fn api_active_sync_report(&self) -> Option<&ResponseSyncReport> {
        let doc_id = self.editor.active()?.id;
        let ep = self.api_selected_endpoint()?;
        self.api.sync_reports.get(&(doc_id, ep.id.clone()))
    }

    /// 获取当前选中的接口只读引用。
    pub(crate) fn api_selected_endpoint(&self) -> Option<&Endpoint> {
        let idx = self.api_selected_index();
        self.api.parsed.as_ref()?.endpoints.get(idx)
    }

    /// 切换进入或退出原生 API 调试视图（供命令面板与快捷键调用）。
    pub(in crate::app) fn toggle_api_debug_view(&mut self) {
        let Some(doc) = self.editor.active() else {
            self.flash("请先打开一个 Markdown 接口文档");
            return;
        };
        if doc.preview_kind() != Some(PreviewKind::Markdown) {
            self.flash("接口调试视图仅支持 Markdown（.md）文档");
            return;
        }
        let doc_id = doc.id;
        if self.api_view_active() {
            self.api.debug_override.insert(doc_id, false);
            self.api.area = Rect::default();
            self.blur_api_field();
            self.request_redraw();
        } else {
            self.enter_api_debug_view();
        }
    }

    /// 进入原生 API 调试视图。
    pub(crate) fn enter_api_debug_view(&mut self) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        if doc.preview_kind() != Some(PreviewKind::Markdown) {
            return;
        }
        let doc_id = doc.id;
        self.api.debug_override.insert(doc_id, true);
        if doc.preview_mode() != PreviewMode::Preview {
            self.set_preview_mode(PreviewMode::Preview);
        }
        self.ensure_api_parsed();
        self.request_redraw();
    }

    /// 退出内联单元格焦点，回到编辑区焦点；若存在未填写键名的空白草稿行则自动丢弃。
    pub(crate) fn blur_api_field(&mut self) {
        self.api.editing = None;
        self.api.dropdown = ApiDropdown::None;
        if self
            .api
            .pending_header
            .as_ref()
            .is_some_and(|(k, _)| k.trim().is_empty())
        {
            self.api.pending_header = None;
        }
        if self
            .api
            .pending_form
            .as_ref()
            .is_some_and(|(k, _)| k.trim().is_empty())
        {
            self.api.pending_form = None;
        }
        if self.focus == Focus::ApiField {
            self.set_focus(Focus::Editor);
        }
    }

    /// 当前 API 焦点是否位于只读划选区域（响应正文或解析预览）。
    pub(crate) fn api_editing_readonly(&self) -> bool {
        matches!(
            self.api.editing,
            Some(ApiEditTarget::RespBody | ApiEditTarget::Preview)
        )
    }

    /// 返回当前持有 [`Focus::ApiField`] 的 [`TextField`] 可变引用。
    pub(crate) fn api_focused_field(&mut self) -> Option<&mut TextField> {
        match self.api.editing? {
            ApiEditTarget::Url => Some(&mut self.api.url_field),
            ApiEditTarget::Body => Some(&mut self.api.body_field),
            ApiEditTarget::RespBody => Some(&mut self.api.resp_body_field),
            ApiEditTarget::Preview => Some(&mut self.api.preview_field),
            ApiEditTarget::PathParam(_)
            | ApiEditTarget::FormKey(_)
            | ApiEditTarget::FormValue(_)
            | ApiEditTarget::HeaderName(_)
            | ApiEditTarget::HeaderValue(_)
            | ApiEditTarget::RespParamDesc(_) => Some(&mut self.api.cell_field),
        }
    }

    /// API 输入框文字变化后实时将修改无损写回当前 Markdown 文档。
    pub(in crate::app) fn on_api_field_changed(&mut self) {
        let Some(target) = self.api.editing else {
            return;
        };
        match target {
            ApiEditTarget::RespBody | ApiEditTarget::Preview => {}
            ApiEditTarget::Url => {
                let new_url = self.api.url_field.text().to_owned();
                self.update_active_endpoint_request(|req| req.url = new_url, true);
            }
            ApiEditTarget::PathParam(idx) => {
                let val = self.api.cell_field.text().to_owned();
                self.set_active_path_param(idx, val);
            }
            ApiEditTarget::Body => {
                let new_body = self.api.body_field.text().to_owned();
                let is_json = self
                    .api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .is_some_and(|r| detect_body_format(r) == BodyFormat::Json);
                self.api.body_json_valid = if is_json && !new_body.trim().is_empty() {
                    winc_api::json::JsonValue::parse_lenient(&new_body).is_ok()
                } else {
                    true
                };
                self.update_active_endpoint_request(|req| req.body = new_body, true);
            }
            ApiEditTarget::FormKey(row) => {
                let val = self.api.cell_field.text().to_owned();
                let real_len = self.active_form_pairs().len();
                if row == real_len {
                    if let Some((k, v)) = &mut self.api.pending_form {
                        *k = val.clone();
                        if !val.trim().is_empty() {
                            let committed = (val, v.clone());
                            self.api.pending_form = None;
                            self.mutate_active_form_pairs(|pairs| pairs.push(committed));
                        }
                    }
                    return;
                }
                // 键名暂时删空时不删除整行，待用户输入新键名后立即写回
                if val.trim().is_empty() {
                    return;
                }
                self.mutate_active_form_pairs(|pairs| {
                    if let Some((k, _)) = pairs.get_mut(row) {
                        *k = val;
                    }
                });
            }
            ApiEditTarget::FormValue(row) => {
                let val = self.api.cell_field.text().to_owned();
                let real_len = self.active_form_pairs().len();
                if row == real_len {
                    if let Some((_, v)) = &mut self.api.pending_form {
                        *v = val;
                    }
                    return;
                }
                self.mutate_active_form_pairs(|pairs| {
                    if let Some((_, v)) = pairs.get_mut(row) {
                        *v = val;
                    }
                });
            }
            ApiEditTarget::HeaderName(row) => {
                let val = self.api.cell_field.text().to_owned();
                let real_len = self
                    .api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .map_or(0, |r| r.headers.len());
                if row == real_len {
                    if let Some((k, v)) = &mut self.api.pending_header {
                        *k = val.clone();
                        if !val.trim().is_empty() {
                            let committed = (val, v.clone());
                            self.api.pending_header = None;
                            self.update_active_endpoint_request(
                                |req| req.headers.push(committed),
                                true,
                            );
                        }
                    }
                    return;
                }
                if val.trim().is_empty() {
                    return;
                }
                self.update_active_endpoint_request(
                    |req| {
                        if let Some((k, _)) = req.headers.get_mut(row) {
                            *k = val;
                        }
                    },
                    true,
                );
            }
            ApiEditTarget::HeaderValue(row) => {
                let val = self.api.cell_field.text().to_owned();
                let real_len = self
                    .api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .map_or(0, |r| r.headers.len());
                if row == real_len {
                    if let Some((_, v)) = &mut self.api.pending_header {
                        *v = val;
                    }
                    return;
                }
                self.update_active_endpoint_request(
                    |req| {
                        if let Some((_, v)) = req.headers.get_mut(row) {
                            *v = val;
                        }
                    },
                    true,
                );
            }
            ApiEditTarget::RespParamDesc(row) => {
                let val = self.api.cell_field.text().to_owned();
                self.mutate_response_param_row(row, |r| r.description = val);
            }
        }
    }

    /// 处理焦点位于 [`Focus::ApiField`] 时的键盘按键。
    pub(in crate::app) fn on_key_api_field(&mut self, event: &KeyEvent, base: &str, cmd: bool) {
        if self.api_editing_readonly() {
            match &event.logical_key {
                Key::Named(NamedKey::Enter) if cmd => self.send_api_endpoint_request(),
                Key::Named(NamedKey::Escape) => {
                    self.blur_api_field();
                    self.request_redraw();
                }
                // 只读划选区仅允许方向键移动/扩展选区与 Home/End，屏蔽修改类按键
                Key::Named(
                    NamedKey::ArrowLeft
                    | NamedKey::ArrowRight
                    | NamedKey::ArrowUp
                    | NamedKey::ArrowDown
                    | NamedKey::Home
                    | NamedKey::End,
                ) => self.on_key_field(event, base, cmd),
                _ if cmd && matches!(base, "a" | "c") => self.on_key_field(event, base, cmd),
                _ => {}
            }
            return;
        }
        let is_body = self.api.editing == Some(ApiEditTarget::Body);
        match &event.logical_key {
            Key::Named(NamedKey::Enter) if cmd => {
                self.send_api_endpoint_request();
            }
            Key::Named(NamedKey::Escape) => {
                self.blur_api_field();
                self.request_redraw();
            }
            Key::Named(NamedKey::Enter) if !is_body => {
                // 单行输入框按回车完成编辑（若是 URL 框直接发请求更顺手，表格单元格结束编辑）
                if self.api.editing == Some(ApiEditTarget::Url) {
                    self.send_api_endpoint_request();
                } else {
                    self.blur_api_field();
                    self.request_redraw();
                }
            }
            Key::Named(NamedKey::Enter) if is_body => {
                self.edit_field(|f| {
                    let caret = f.caret();
                    let text = f.text();
                    let line_start = text[..caret].rfind('\n').map_or(0, |i| i + 1);
                    let before = &text[line_start..caret];
                    let indent: String = before
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    let opens = before.trim_end().ends_with(['{', '[']);
                    let after_char = text[caret..].chars().next();
                    if opens && matches!(after_char, Some('}' | ']')) {
                        let snippet = format!("\n{indent}  \n{indent}");
                        let new_caret = caret + 1 + indent.len() + 2;
                        let changed = f.insert(&snippet);
                        if changed {
                            f.set_caret(new_caret, false);
                        }
                        changed
                    } else if opens {
                        f.insert(&format!("\n{indent}  "))
                    } else {
                        f.insert(&format!("\n{indent}"))
                    }
                });
            }
            Key::Named(NamedKey::Tab) if is_body => {
                self.edit_field(|f| {
                    f.insert("  ");
                    true
                });
            }
            Key::Named(NamedKey::Tab) => {
                self.advance_api_cell_focus(self.pointer.modifiers.shift_key());
            }
            _ => self.on_key_field(event, base, cmd),
        }
    }

    /// 在表格单元格间按 Tab / Shift+Tab 依次切换焦点。
    fn advance_api_cell_focus(&mut self, backward: bool) {
        let Some(current) = self.api.editing else {
            return;
        };
        let next = match current {
            ApiEditTarget::PathParam(idx) => {
                if backward {
                    idx.checked_sub(1).map(ApiEditTarget::PathParam)
                } else {
                    let count = self.active_path_params().len();
                    (idx + 1 < count).then_some(ApiEditTarget::PathParam(idx + 1))
                }
            }
            ApiEditTarget::FormKey(r) => {
                if backward {
                    r.checked_sub(1).map(ApiEditTarget::FormValue)
                } else {
                    Some(ApiEditTarget::FormValue(r))
                }
            }
            ApiEditTarget::FormValue(r) => {
                if backward {
                    Some(ApiEditTarget::FormKey(r))
                } else {
                    let count = self.active_form_pairs().len();
                    (r + 1 < count).then_some(ApiEditTarget::FormKey(r + 1))
                }
            }
            ApiEditTarget::HeaderName(r) => {
                if backward {
                    r.checked_sub(1).map(ApiEditTarget::HeaderValue)
                } else {
                    Some(ApiEditTarget::HeaderValue(r))
                }
            }
            ApiEditTarget::HeaderValue(r) => {
                if backward {
                    Some(ApiEditTarget::HeaderName(r))
                } else {
                    let count = self
                        .api_selected_endpoint()
                        .and_then(|e| e.request.as_ref())
                        .map_or(0, |req| req.headers.len());
                    (r + 1 < count).then_some(ApiEditTarget::HeaderName(r + 1))
                }
            }
            ApiEditTarget::RespParamDesc(r) => {
                if backward {
                    r.checked_sub(1).map(ApiEditTarget::RespParamDesc)
                } else {
                    let count = self
                        .api_selected_endpoint()
                        .and_then(|e| e.response_params.as_ref())
                        .map_or(0, |t| t.rows.len());
                    (r + 1 < count).then_some(ApiEditTarget::RespParamDesc(r + 1))
                }
            }
            _ => None,
        };
        if let Some(target) = next {
            self.begin_api_edit(target, None);
        } else {
            self.blur_api_field();
        }
        self.request_redraw();
    }

    /// 滚动 API 调试视图的对应分栏（`region`: 0=请求区, 1=响应区）。
    pub(crate) fn scroll_api_by(&mut self, region: u8, dy: f32) {
        let in_code_body = self.api.req_tab == ApiRequestTab::Body
            && matches!(
                self.api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .map(detect_body_format),
                Some(BodyFormat::Json | BodyFormat::Xml | BodyFormat::Text)
            );
        match region {
            0 if self.api.req_tab == ApiRequestTab::Preview => {
                let view = &mut self.api.preview_field.view;
                view.scroll = (view.scroll - dy).max(0.0);
            }
            0 if in_code_body => {
                let view = &mut self.api.body_field.view;
                view.scroll = (view.scroll - dy).max(0.0);
            }
            0 => {
                self.api.req_scroll =
                    (self.api.req_scroll - dy).clamp(0.0, self.api.req_max_scroll);
            }
            _ if self.api.resp_tab == ApiResponseTab::Body && self.api.resp_body_use_field => {
                let view = &mut self.api.resp_body_field.view;
                view.scroll = (view.scroll - dy).max(0.0);
            }
            _ => {
                self.api.resp_scroll =
                    (self.api.resp_scroll - dy).clamp(0.0, self.api.resp_max_scroll);
            }
        }
        self.request_redraw();
    }

    /// 拖动请求区与响应区之间的上下分屏分隔线。
    pub(in crate::app) fn drag_api_split(&mut self, y: f32) {
        let area = self.api.split_area;
        if area.h > 80.0 {
            let ratio = ((y - area.y) / area.h).clamp(0.18, 0.82);
            self.api.split_ratio = Some(ratio);
            self.request_redraw();
        }
    }

    /// 当前是否正在拖动 API 上下分屏分隔线。
    pub(crate) fn api_dragging_split(&self) -> bool {
        matches!(self.pointer.drag, Drag::ApiSplit)
    }

    /// 当前是否正在拖动指定编号的 API 细滚动条。
    pub(crate) fn api_dragging_scrollbar(&self, id: u8) -> bool {
        matches!(self.pointer.drag, Drag::ApiScrollbar { id: cur, .. } if cur == id)
    }

    fn api_scroll_value(&self, id: u8) -> f32 {
        match id {
            0 => self.api.req_scroll,
            1 => self.api.resp_scroll,
            2 => self.api.body_field.view.scroll,
            3 => self.api.resp_body_field.view.scroll,
            _ => self.api.preview_field.view.scroll,
        }
    }

    fn set_api_scroll_value(&mut self, id: u8, val: f32) {
        let val = val.max(0.0);
        match id {
            0 => self.api.req_scroll = val.clamp(0.0, self.api.req_max_scroll),
            1 => self.api.resp_scroll = val.clamp(0.0, self.api.resp_max_scroll),
            2 => self.api.body_field.view.scroll = val,
            3 => self.api.resp_body_field.view.scroll = val,
            _ => self.api.preview_field.view.scroll = val,
        }
    }

    fn start_api_scrollbar_drag(&mut self, id: u8, y: f32) {
        let Some(&(track, content_h, _)) = self.api.scrollbar_tracks.get(id as usize) else {
            return;
        };
        let scroll = self.api_scroll_value(id);
        let Some(thumb) = winc_layout::scrollbar_thumb(track, scroll, content_h) else {
            return;
        };
        let grab = if y >= thumb.y && y <= thumb.bottom() {
            y - thumb.y
        } else {
            let center = thumb.h / 2.0;
            self.drag_api_scrollbar(id, y, center);
            center
        };
        self.pointer.drag = Drag::ApiScrollbar { id, grab };
    }

    /// 按拖拽位置更新对应 API 滚动区的滚动偏移。
    pub(in crate::app) fn drag_api_scrollbar(&mut self, id: u8, y: f32, grab: f32) {
        let Some(&(track, content_h, view_h)) = self.api.scrollbar_tracks.get(id as usize) else {
            return;
        };
        let max_scroll = (content_h - view_h).max(0.0);
        if max_scroll <= 0.0 || track.h <= 0.0 {
            return;
        }
        let thumb_h = winc_layout::scrollbar_thumb(track, 0.0, content_h).map_or(24.0, |t| t.h);
        let travel = (track.h - thumb_h).max(1.0);
        let frac = ((y - grab - track.y) / travel).clamp(0.0, 1.0);
        self.set_api_scroll_value(id, frac * max_scroll);
        self.request_redraw();
    }

    /// 响应 API 调试视图中的鼠标左键点击。
    pub(in crate::app) fn click_api_hit(&mut self, hit: ApiHit, x: f32, y: f32) {
        // 先关闭不相关的下拉弹层
        let keeps_dropdown = matches!(hit, ApiHit::MethodButton | ApiHit::MethodChoice(_));
        if !keeps_dropdown {
            self.api.dropdown = ApiDropdown::None;
        }

        match hit {
            ApiHit::SendRequest => self.send_api_endpoint_request(),
            ApiHit::Endpoint(idx) => {
                if let Some(doc) = self.editor.active() {
                    self.api.selected_endpoint.insert(doc.id, idx);
                    self.api.loaded_key = None;
                    self.api.req_scroll = 0.0;
                    self.api.resp_scroll = 0.0;
                    self.blur_api_field();
                    self.ensure_api_parsed();
                }
            }
            ApiHit::MethodButton => {
                self.api.dropdown = if self.api.dropdown == ApiDropdown::Method {
                    ApiDropdown::None
                } else {
                    ApiDropdown::Method
                };
            }
            ApiHit::MethodChoice(idx) => {
                self.api.dropdown = ApiDropdown::None;
                if let Some(&method) = API_METHODS.get(idx) {
                    self.update_active_endpoint_request(
                        |req| req.method = method.to_owned(),
                        false,
                    );
                }
            }
            ApiHit::UrlField => self.begin_api_edit(ApiEditTarget::Url, Some((x, y))),
            ApiHit::PathParam(idx) => {
                self.begin_api_edit(ApiEditTarget::PathParam(idx), Some((x, y)));
            }
            ApiHit::ReqTab(tab) => {
                self.blur_api_field();
                self.api.req_tab = tab;
                self.api.req_scroll = 0.0;
            }
            ApiHit::HeaderName(row) => {
                self.begin_api_edit(ApiEditTarget::HeaderName(row), Some((x, y)));
            }
            ApiHit::HeaderValue(row) => {
                self.begin_api_edit(ApiEditTarget::HeaderValue(row), Some((x, y)));
            }
            ApiHit::HeaderDelete(row) => {
                self.blur_api_field();
                let real_len = self
                    .api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .map_or(0, |r| r.headers.len());
                if row == real_len {
                    self.api.pending_header = None;
                } else {
                    self.update_active_endpoint_request(
                        |req| {
                            if row < req.headers.len() {
                                req.headers.remove(row);
                            }
                        },
                        true,
                    );
                }
            }
            ApiHit::HeaderAdd => {
                self.ensure_api_parsed();
                let new_idx = self
                    .api_selected_endpoint()
                    .and_then(|e| e.request.as_ref())
                    .map_or(0, |r| r.headers.len());
                // 先建空白草稿行，用户输入首字符后再正式写入 `.md`，避免污染文档
                self.api.pending_header = Some((String::new(), String::new()));
                self.begin_api_edit(ApiEditTarget::HeaderName(new_idx), None);
            }
            ApiHit::BodyField => self.begin_api_edit(ApiEditTarget::Body, Some((x, y))),
            ApiHit::RespBodyField => self.begin_api_edit(ApiEditTarget::RespBody, Some((x, y))),
            ApiHit::PreviewField => self.begin_api_edit(ApiEditTarget::Preview, Some((x, y))),
            ApiHit::SplitDivider => {
                if self.click_count(x, y) >= 2 {
                    self.api.split_ratio = None;
                } else {
                    self.pointer.drag = Drag::ApiSplit;
                }
            }
            ApiHit::Scrollbar(id) => self.start_api_scrollbar_drag(id, y),
            ApiHit::BodyFormat(fmt) => self.switch_active_body_format(fmt),
            ApiHit::FormatBodyJson => self.format_active_body_json(),
            ApiHit::FormKey(row) => {
                self.begin_api_edit(ApiEditTarget::FormKey(row), Some((x, y)));
            }
            ApiHit::FormTypeToggle(row) => {
                self.blur_api_field();
                self.mutate_active_form_pairs(|pairs| {
                    if let Some((_, v)) = pairs.get_mut(row) {
                        if let Some(stripped) = v.strip_prefix('@') {
                            *v = stripped.to_owned();
                        } else {
                            *v = format!("@{v}");
                        }
                    }
                });
            }
            ApiHit::FormValue(row) => {
                self.begin_api_edit(ApiEditTarget::FormValue(row), Some((x, y)));
            }
            ApiHit::FormPickFile(row) => {
                self.blur_api_field();
                self.pick(Pick::ApiUploadFile(row));
            }
            ApiHit::FormDelete(row) => {
                self.blur_api_field();
                let real_len = self.active_form_pairs().len();
                if row == real_len {
                    self.api.pending_form = None;
                } else {
                    self.mutate_active_form_pairs(|pairs| {
                        if row < pairs.len() {
                            pairs.remove(row);
                        }
                    });
                }
            }
            ApiHit::FormAdd => {
                self.ensure_api_parsed();
                let new_idx = self.active_form_pairs().len();
                self.api.pending_form = Some((String::new(), String::new()));
                self.begin_api_edit(ApiEditTarget::FormKey(new_idx), None);
            }
            ApiHit::FormAddFile => {
                self.blur_api_field();
                let mut new_idx = 0;
                self.mutate_active_form_pairs(|pairs| {
                    new_idx = pairs.len();
                    let name = next_unique_field_name(pairs, "file");
                    pairs.push((name, "@".to_owned()));
                });
                self.pick(Pick::ApiUploadFile(new_idx));
            }
            ApiHit::RespTab(tab) => {
                self.blur_api_field();
                self.api.resp_tab = tab;
                self.api.resp_scroll = 0.0;
            }
            ApiHit::CompareExpectedResponse => self.compare_active_response(),
            ApiHit::CopyResponseBody => self.copy_active_response_body(),
            ApiHit::RespParamRequired(row) => {
                self.mutate_response_param_row(row, |r| {
                    r.required = if r.required.is_yes() {
                        RequiredFlag::No
                    } else {
                        RequiredFlag::Yes
                    };
                });
            }
            ApiHit::RespParamDesc(row) => {
                self.begin_api_edit(ApiEditTarget::RespParamDesc(row), Some((x, y)));
            }
        }
        self.request_redraw();
    }

    fn begin_api_edit(&mut self, target: ApiEditTarget, click: Option<(f32, f32)>) {
        self.ensure_api_parsed();
        let already = self.api.editing == Some(target);
        if !already {
            match target {
                ApiEditTarget::Url
                | ApiEditTarget::Body
                | ApiEditTarget::RespBody
                | ApiEditTarget::Preview => {}
                ApiEditTarget::PathParam(idx) => {
                    let text = self
                        .active_path_params()
                        .get(idx)
                        .map_or_else(String::new, |(_, v)| v.clone());
                    self.api.cell_field.set_text(&text);
                }
                ApiEditTarget::FormKey(row) => {
                    let pairs = self.active_form_pairs();
                    let text = if row == pairs.len() {
                        self.api
                            .pending_form
                            .as_ref()
                            .map_or_else(String::new, |(k, _)| k.clone())
                    } else {
                        pairs.get(row).map_or_else(String::new, |(k, _)| k.clone())
                    };
                    self.api.cell_field.set_text(&text);
                }
                ApiEditTarget::FormValue(row) => {
                    let pairs = self.active_form_pairs();
                    let text = if row == pairs.len() {
                        self.api
                            .pending_form
                            .as_ref()
                            .map_or_else(String::new, |(_, v)| v.clone())
                    } else {
                        pairs.get(row).map_or_else(String::new, |(_, v)| v.clone())
                    };
                    self.api.cell_field.set_text(&text);
                }
                ApiEditTarget::HeaderName(row) => {
                    let real_len = self
                        .api_selected_endpoint()
                        .and_then(|e| e.request.as_ref())
                        .map_or(0, |r| r.headers.len());
                    let text = if row == real_len {
                        self.api
                            .pending_header
                            .as_ref()
                            .map_or_else(String::new, |(k, _)| k.clone())
                    } else {
                        self.api_selected_endpoint()
                            .and_then(|e| e.request.as_ref())
                            .and_then(|r| r.headers.get(row))
                            .map_or("", |(k, _)| k.as_str())
                            .to_owned()
                    };
                    self.api.cell_field.set_text(&text);
                }
                ApiEditTarget::HeaderValue(row) => {
                    let real_len = self
                        .api_selected_endpoint()
                        .and_then(|e| e.request.as_ref())
                        .map_or(0, |r| r.headers.len());
                    let text = if row == real_len {
                        self.api
                            .pending_header
                            .as_ref()
                            .map_or_else(String::new, |(_, v)| v.clone())
                    } else {
                        self.api_selected_endpoint()
                            .and_then(|e| e.request.as_ref())
                            .and_then(|r| r.headers.get(row))
                            .map_or("", |(_, v)| v.as_str())
                            .to_owned()
                    };
                    self.api.cell_field.set_text(&text);
                }
                ApiEditTarget::RespParamDesc(row) => {
                    let text = self
                        .api_selected_endpoint()
                        .and_then(|e| e.response_params.as_ref())
                        .and_then(|t| t.rows.get(row))
                        .map_or("", |r| r.description.as_str())
                        .to_owned();
                    self.api.cell_field.set_text(&text);
                }
            }
            self.api.editing = Some(target);
        }
        self.set_focus(Focus::ApiField);
        if let Some((x, y)) = click {
            if already
                || matches!(
                    target,
                    ApiEditTarget::Url
                        | ApiEditTarget::Body
                        | ApiEditTarget::RespBody
                        | ApiEditTarget::Preview
                )
            {
                self.click_field(x, y);
            } else if let Some(field) = self.api_focused_field() {
                let end = field.text().len();
                field.set_caret(end, false);
            }
        } else if let Some(field) = self.api_focused_field() {
            field.select_all();
        }
        self.reset_blink();
    }

    fn update_active_endpoint_request(
        &mut self,
        mutate: impl FnOnce(&mut HttpRequestBlock),
        allow_reverse_sync: bool,
    ) {
        self.ensure_api_parsed();
        let Some(ep) = self.api_selected_endpoint().cloned() else {
            return;
        };
        let Some(mut req) = ep.request.clone() else {
            return;
        };
        mutate(&mut req);
        let Some(source) = self.active_doc_string() else {
            return;
        };
        let edits = if allow_reverse_sync {
            let updated_table =
                sync_http_to_request_params(&req, ep.request_params.as_ref(), false);
            if ep.request_params.is_some() || !updated_table.rows.is_empty() {
                patch_request_sync_both(&source, &ep, &updated_table, &req)
            } else {
                patch_http_request(&source, &ep, &req)
            }
        } else {
            patch_http_request(&source, &ep, &req)
        };
        if let Some(new_text) = self.apply_api_text_edits_from(&source, &edits) {
            self.refresh_parsed_from_text(&new_text, false);
        }
    }

    fn switch_active_body_format(&mut self, format: BodyFormat) {
        self.blur_api_field();
        self.api.req_scroll = 0.0;
        self.update_active_endpoint_request(|req| set_body_format(req, format), true);
        self.api.loaded_key = None;
        self.ensure_api_parsed();
    }

    /// 提取当前接口 URL 中的路径占位符（如 `{orderId}` / `:id`）及文档中记录的示例值。
    pub(crate) fn active_path_params(&self) -> Vec<(String, String)> {
        let Some(ep) = self.api_selected_endpoint() else {
            return Vec::new();
        };
        let Some(req) = &ep.request else {
            return Vec::new();
        };
        let base_url = req.url.split('?').next().unwrap_or(&req.url);
        let names = extract_path_params(base_url);
        if names.is_empty() {
            return Vec::new();
        }
        names
            .into_iter()
            .map(|name| {
                let val = ep
                    .request_params
                    .as_ref()
                    .and_then(|t| {
                        t.rows
                            .iter()
                            .find(|r| r.location == ParamLocation::Path && r.name == name)
                    })
                    .map_or_else(String::new, |r| r.example.clone());
                (name, val)
            })
            .collect()
    }

    fn set_active_path_param(&mut self, index: usize, value: String) {
        self.ensure_api_parsed();
        let params = self.active_path_params();
        let Some((name, _)) = params.get(index).cloned() else {
            return;
        };
        let Some(ep) = self.api_selected_endpoint().cloned() else {
            return;
        };
        let Some(source) = self.active_doc_string() else {
            return;
        };
        let mut table = ep.request_params.clone().unwrap_or_else(|| ParamTable {
            kind: ParamTableKind::Request,
            heading_span: None,
            table_span: 0..0,
            columns: ParamTable::standard_request_columns(),
            raw_headers: vec![
                "参数".to_owned(),
                "位置".to_owned(),
                "类型".to_owned(),
                "必填".to_owned(),
                "示例值".to_owned(),
                "说明".to_owned(),
            ],
            rows: Vec::new(),
        });
        if let Some(row) = table
            .rows
            .iter_mut()
            .find(|r| r.location == ParamLocation::Path && r.name == name)
        {
            row.example = value;
            row.enabled = true;
        } else {
            table.rows.push(ParamRow::new_request(
                name,
                ParamLocation::Path,
                "string",
                RequiredFlag::Yes,
                value,
                String::new(),
            ));
        }
        let edits = patch_request_params(&source, &ep, &table);
        if let Some(new_text) = self.apply_api_text_edits_from(&source, &edits) {
            self.refresh_parsed_from_text(&new_text, false);
        }
    }

    /// 读取当前接口 `Form` / `Multipart` 正文中的键值对列表。
    pub(crate) fn active_form_pairs(&self) -> Vec<(String, String)> {
        let Some(req) = self
            .api_selected_endpoint()
            .and_then(|e| e.request.as_ref())
        else {
            return Vec::new();
        };
        match detect_body_format(req) {
            BodyFormat::FormUrlEncoded => parse_form_pairs(&req.body),
            BodyFormat::Multipart => parse_multipart_pairs(&req.body),
            _ => Vec::new(),
        }
    }

    fn mutate_active_form_pairs(&mut self, mutate: impl FnOnce(&mut Vec<(String, String)>)) {
        self.update_active_endpoint_request(
            |req| {
                let fmt = detect_body_format(req);
                let mut pairs = match fmt {
                    BodyFormat::FormUrlEncoded => parse_form_pairs(&req.body),
                    BodyFormat::Multipart => parse_multipart_pairs(&req.body),
                    _ => return,
                };
                mutate(&mut pairs);
                req.body = match fmt {
                    BodyFormat::FormUrlEncoded => format_form_pairs(&pairs),
                    BodyFormat::Multipart => format_multipart_pairs(&pairs),
                    _ => return,
                };
            },
            true,
        );
        self.api.loaded_key = None;
        self.ensure_api_parsed();
    }

    /// 为 `multipart/form-data` 第 `row` 行写入通过系统文件选择器选中的本地文件路径。
    pub(in crate::app) fn set_api_multipart_file(&mut self, row: usize, path: &Path) {
        let value = format!("@{}", path.display());
        self.mutate_active_form_pairs(|pairs| {
            if let Some((_, v)) = pairs.get_mut(row) {
                *v = value;
            }
        });
        self.request_redraw();
    }

    fn mutate_response_param_row(&mut self, row_idx: usize, mutate: impl FnOnce(&mut ParamRow)) {
        self.ensure_api_parsed();
        let Some(ep) = self.api_selected_endpoint().cloned() else {
            return;
        };
        let Some(mut table) = ep.response_params.clone() else {
            return;
        };
        let Some(row) = table.rows.get_mut(row_idx) else {
            return;
        };
        mutate(row);
        let Some(source) = self.active_doc_string() else {
            return;
        };
        let rendered = winc_api::render_param_table(&table);
        if table.table_span.start < table.table_span.end && table.table_span.end <= source.len() {
            let edit = TextEdit {
                range: table.table_span.clone(),
                replacement: rendered,
            };
            if let Some(new_text) = self.apply_api_text_edits_from(&source, &[edit]) {
                self.refresh_parsed_from_text(&new_text, false);
            }
        }
    }

    fn format_active_body_json(&mut self) {
        let raw = self.api.body_field.text().to_owned();
        match winc_api::json::JsonValue::parse_lenient(&raw) {
            Ok(json) => {
                let pretty = json.to_pretty_string();
                self.api.body_field.set_text(&pretty);
                self.api.body_json_valid = true;
                self.update_active_endpoint_request(|req| req.body = pretty, true);
                self.flash("已格式化请求体 JSON");
            }
            Err(e) => {
                self.api.body_json_valid = false;
                self.notify(NoticeKind::Warning, format!("请求体不是合法 JSON：{e}"));
            }
        }
    }

    /// 阶段 2a：直接发送 Markdown 预览区点击的单个 `http` 代码块。
    pub(crate) fn send_markdown_http_block(&mut self, code: &str) {
        self.ensure_api_parsed();
        let Some(doc) = self.editor.active() else {
            return;
        };
        let doc_id = doc.id;
        let Some(block) = parse_http_request_block(code, 0..0, 0..0, 0) else {
            self.flash("当前代码块不是可执行的 HTTP 请求");
            return;
        };
        let env = self.api_env_store();
        let default_auth = self
            .api
            .parsed
            .as_ref()
            .and_then(|d| d.frontmatter.auth.as_deref());
        // 若能匹配到文档里的对应接口，一并携带其路径参数表
        let matched_ep = self.api.parsed.as_ref().and_then(|d| {
            d.endpoints.iter().find(|ep| {
                ep.request
                    .as_ref()
                    .is_some_and(|r| r.method == block.method && r.url == block.url)
            })
        });
        let path_params: Vec<(String, String)> = matched_ep
            .and_then(|ep| ep.request_params.as_ref())
            .map(|table| {
                table
                    .rows
                    .iter()
                    .filter(|r| {
                        r.enabled && r.location == ParamLocation::Path && !r.example.is_empty()
                    })
                    .map(|r| (r.name.clone(), r.example.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let resolved = winc_api::env::resolve_http_block(&block, &path_params, default_auth, &env);
        if let Some(missing) = resolved.unresolved_vars.first() {
            self.notify(
                NoticeKind::Error,
                format!(
                    "存在未定义变量 `{{{{{missing}}}}}`，请在 Frontmatter 或同目录 `.env` 中配置"
                ),
            );
            return;
        }
        let endpoint_id = matched_ep.map(|e| e.id.clone());
        let http_req = HttpRequest {
            line: block.start_line,
            method: resolved.method,
            url: resolved.url,
            headers: resolved.headers,
            body: resolved.body,
        };
        self.dispatch_api_http_request(
            doc_id,
            http_req,
            ApiHttpContext {
                endpoint_id,
                captures: block.captures,
                open_split_tab: true,
            },
        );
    }

    /// 阶段 2b：发送原生 API 调试视图中当前选中的接口请求。
    pub(crate) fn send_api_endpoint_request(&mut self) {
        if self.http_busy() {
            self.cancel_http_request();
            return;
        }
        self.ensure_api_parsed();
        let Some(doc_id) = self.editor.active().map(|d| d.id) else {
            return;
        };
        let Some(ep) = self.api_selected_endpoint().cloned() else {
            self.flash("当前文档中还没有可发送的 HTTP 请求块");
            return;
        };
        let default_auth = self
            .api
            .parsed
            .as_ref()
            .and_then(|d| d.frontmatter.auth.as_deref());
        let env = self.api_env_store();
        let Some(resolved) = resolve_endpoint_request(&ep, default_auth, &env) else {
            self.flash("当前接口缺少 `http` 请求示例");
            return;
        };
        if let Some(missing) = resolved.unresolved_vars.first() {
            self.notify(
                NoticeKind::Error,
                format!("存在未定义变量 `{{{{{missing}}}}}`，请在 Frontmatter、`.env` 或前序 `# @capture` 中配置"),
            );
            return;
        }
        let captures = ep
            .request
            .as_ref()
            .map(|r| r.captures.clone())
            .unwrap_or_default();
        let http_req = HttpRequest {
            line: ep.request.as_ref().map_or(0, |r| r.start_line),
            method: resolved.method,
            url: resolved.url,
            headers: resolved.headers,
            body: resolved.body,
        };
        self.dispatch_api_http_request(
            doc_id,
            http_req,
            ApiHttpContext {
                endpoint_id: Some(ep.id),
                captures,
                open_split_tab: false,
            },
        );
    }

    /// 后台 `curl` 线程完成后由 `poll_http` 回调：记录实测响应、执行 `# @capture` 与漂移分析。
    pub(in crate::app) fn on_api_http_done(
        &mut self,
        doc_id: DocumentId,
        title: &str,
        ctx: ApiHttpContext,
        result: Result<HttpResponse, SendError>,
    ) {
        match result {
            Ok(response) => {
                let elapsed_ms = response.elapsed.as_millis() as u64;
                let live = LiveResponse {
                    status_line: response.status_line.clone(),
                    status: response.status,
                    headers: response.headers.clone(),
                    body: response.body.clone(),
                    elapsed_ms,
                };

                // 执行 `# @capture` 变量捕获并存入当前文档会话
                let captured = extract_captures(&ctx.captures, &live);
                let capture_note = if !captured.is_empty() {
                    let names: Vec<&str> = captured.iter().map(|(k, _)| k.as_str()).collect();
                    let entry = self.api.runtime_vars.entry(doc_id).or_default();
                    for (k, v) in &captured {
                        if let Some((_, slot)) = entry.iter_mut().find(|(ek, _)| ek == k) {
                            *slot = v.clone();
                        } else {
                            entry.push((k.clone(), v.clone()));
                        }
                    }
                    self.api.runtime_rev = self.api.runtime_rev.wrapping_add(1);
                    format!(" · 已捕获 {}", names.join(", "))
                } else {
                    String::new()
                };

                let is_binary = live.is_binary();
                let size_label = live.formatted_size();
                let mut sync_note = String::new();
                if let Some(ep_id) = &ctx.endpoint_id {
                    self.ensure_api_parsed();
                    let active_is_same = self.editor.active().is_some_and(|d| d.id == doc_id);
                    let matched_ep = self
                        .api
                        .parsed
                        .as_ref()
                        .filter(|_| self.api.doc_id == Some(doc_id))
                        .and_then(|d| d.find_endpoint(ep_id))
                        .cloned();

                    if is_binary {
                        sync_note = " · 二进制响应（已跳过同步）".to_owned();
                    } else if let Some(ep) = matched_ep {
                        // 收到 2xx 成功文本响应时自动将「响应参数」与「响应示例」无损同步到当前 Markdown
                        let prev_expected = compare_response(&ep, &live);
                        self.api.pre_sync_expected.insert(
                            (doc_id, ep_id.clone()),
                            (
                                prev_expected.expected_status,
                                prev_expected.expected_body_pretty,
                            ),
                        );

                        let synced = sync_live_response(
                            &live,
                            ep.response_params.as_ref(),
                            ep.response_example.as_ref(),
                        );

                        if active_is_same
                            && (200..300).contains(&live.status)
                            && let Some(source) = self.active_doc_string()
                        {
                            let edits = patch_response_sync(
                                &source,
                                &ep,
                                synced.response_params.as_ref(),
                                &synced.response_example,
                            );
                            if let Some(new_text) = self.apply_api_text_edits_from(&source, &edits)
                            {
                                self.refresh_parsed_from_text(&new_text, true);
                                sync_note = if !synced.report.added_fields.is_empty() {
                                    format!(
                                        " · 已自动同步文档（新增 {} 字段）",
                                        synced.report.added_fields.len()
                                    )
                                } else {
                                    " · 已自动同步文档".to_owned()
                                };
                            }
                        }

                        self.api
                            .sync_reports
                            .insert((doc_id, ep_id.clone()), synced.report);
                    }

                    self.api
                        .live_responses
                        .insert((doc_id, ep_id.clone()), live);
                    self.api.live_rev = self.api.live_rev.wrapping_add(1);
                }

                if ctx.open_split_tab {
                    let text = crate::app::editor::http::response_text(&response);
                    self.show_response(title.to_owned(), &response, &text);
                }
                self.flash(format!(
                    "{} · {} ms · {size_label}{sync_note}{capture_note}",
                    response.status_line, elapsed_ms
                ));
            }
            Err(SendError::Cancelled) => {}
            Err(SendError::Curl { stderr, .. }) => {
                let detail = stderr
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(crate::web::redact);
                let msg = match detail {
                    Some(line) => format!("请求失败：{line}"),
                    None => "请求失败：无法连接目标服务器".to_owned(),
                };
                self.notify(NoticeKind::Error, msg);
            }
            Err(e) => {
                self.notify(NoticeKind::Error, format!("请求失败：{}", send_error(&e)));
            }
        }
        self.request_redraw();
    }

    /// 对比自动同步前的文档期望基线与本次实测响应：打开 Winc 原生并排差异视图。
    pub(crate) fn compare_active_response(&mut self) {
        self.ensure_api_parsed();
        let Some(doc_id) = self.editor.active().map(|d| d.id) else {
            return;
        };
        let Some(ep) = self.api_selected_endpoint().cloned() else {
            return;
        };
        let Some(live) = self
            .api
            .live_responses
            .get(&(doc_id, ep.id.clone()))
            .cloned()
        else {
            self.flash("请先发送一次请求获取实测响应");
            return;
        };
        if live.is_binary() {
            self.flash("当前响应为二进制数据，不支持文本差异对比");
            return;
        }
        let (expected_status, expected_pretty) = self
            .api
            .pre_sync_expected
            .get(&(doc_id, ep.id.clone()))
            .cloned()
            .unwrap_or_else(|| {
                let d = compare_response(&ep, &live);
                (d.expected_status, d.expected_body_pretty)
            });
        let actual_raw = live.body_text();
        let actual_pretty = winc_api::json::JsonValue::parse_lenient(&actual_raw)
            .map_or_else(|_| actual_raw.trim().to_owned(), |j| j.to_pretty_string());

        if expected_pretty.is_empty() {
            self.flash("本次请求前文档尚无响应示例基线");
            return;
        }
        let lang = winc_syntax::detect("response.json");
        let old = DiffSide::new(
            format!(
                "原文档响应 ({})",
                expected_status.map_or_else(|| "-".to_owned(), |s| s.to_string())
            ),
            &expected_pretty,
            None,
            lang,
        );
        let new = DiffSide::new(
            format!("实测响应 ({})", live.status),
            &actual_pretty,
            None,
            lang,
        );
        let view = DiffView::new_with(old, new, true);
        if view.is_identical() && expected_status.is_none_or(|s| s == live.status) {
            self.flash("实测响应与原文档响应完全一致");
            return;
        }
        self.blur_api_field();
        let title = format!("响应对比 — {}", ep.name);
        self.show_compare(&title, view);
    }

    fn copy_active_response_body(&mut self) {
        let text = if let Some(live) = self.api_active_live_response() {
            if live.is_binary() {
                self.flash("当前响应为二进制数据，不支持复制为文本");
                return;
            }
            let raw = live.body_text();
            winc_api::json::JsonValue::parse_lenient(&raw).map_or(raw, |j| j.to_pretty_string())
        } else if let Some(ex) = self
            .api_selected_endpoint()
            .and_then(|e| e.response_example.as_ref())
        {
            ex.body.clone()
        } else {
            return;
        };
        self.set_clipboard(text, false);
        self.flash("已复制响应正文");
    }

    /// 打开系统选择面板，导入 `OpenAPI` / Swagger 文件或 Bruno 集合目录。
    pub(in crate::app) fn trigger_import_api_spec(&mut self) {
        // 如果当前活动标签本身就是未转换的 OpenAPI / Swagger / Bruno 文件，直接转换它更便捷
        if let Some(path) = self
            .editor
            .active()
            .and_then(|d| d.path.as_deref())
            .filter(|p| looks_like_importable_spec(p))
            .map(Path::to_path_buf)
        {
            self.import_api_spec_from_path(&path);
            return;
        }
        self.pick(Pick::ImportApiSpec);
    }

    /// 打开外部文件时探测是否为 `.bru` 或 OpenAPI/Swagger 规范，若是则弹出不打扰编辑的一键导入提示条。
    pub(in crate::app) fn maybe_offer_api_import(&mut self, path: &Path) {
        if !looks_like_importable_spec(path) {
            return;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("接口规范");
        self.notify_with(
            NoticeKind::Info,
            format!("检测到接口规范文件 `{name}`，可一键转为 Markdown 接口文档并进入调试视图"),
            NoticeAction::ImportApiSpec(path.to_path_buf()),
        );
    }

    /// 从指定文件或目录导入 `OpenAPI` / Swagger / Bruno，生成 `.md`（与必要 `.env`）并在 API 调试视图中打开。
    pub(in crate::app) fn import_api_spec_from_path(&mut self, path: &Path) {
        let options = ImportOptions::default();
        let imported: Result<(ImportResult, PathBuf), String> = if winc_backend::fs::is_dir(path) {
            if winc_backend::is_remote(path) {
                self.notify(
                    NoticeKind::Warning,
                    "目录导入暂仅支持本机磁盘上的 Bruno 集合",
                );
                return;
            }
            import_bruno_dir(path, &options)
                .map(|res| {
                    let stem = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("api-collection");
                    let out_path = path.join(format!("{stem}.api.md"));
                    (res, out_path)
                })
                .map_err(|e| e.to_string())
        } else {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let content = match winc_backend::fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) => {
                    self.notify(NoticeKind::Error, format!("无法读取文件：{e}"));
                    return;
                }
            };
            let res = if ext == "bru" {
                import_bru_file(&content, &options).map_err(|e| e.to_string())
            } else if is_opencollection_yaml_text(&content) {
                import_opencollection_yaml(&content, &options).map_err(|e| e.to_string())
            } else {
                import_openapi(&content, &options).map_err(|e| e.to_string())
            };
            res.map(|r| {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("api");
                let parent = path.parent().unwrap_or_else(|| Path::new("."));
                (r, parent.join(format!("{stem}.api.md")))
            })
        };

        let (result, out_path) = match imported {
            Ok(pair) => pair,
            Err(err) => {
                self.notify(NoticeKind::Error, err);
                return;
            }
        };

        // 如果目标 `.api.md` 已存在，执行增量 Diff 合并以保护已有手写说明！
        let (final_md, merged_note) = if winc_backend::fs::exists(&out_path)
            && let Ok(existing) = winc_backend::fs::read_to_string(&out_path)
        {
            let report = winc_api::merge_into_existing_markdown(&existing, &result.document);
            (
                report.merged_markdown,
                format!(
                    "（已与现有文档增量合并：新增 {}，更新 {}，保留手写 {}）",
                    report.added_endpoints.len(),
                    report.updated_endpoints.len(),
                    report.preserved_manual_endpoints.len()
                ),
            )
        } else {
            (result.markdown, String::new())
        };

        if let Err(e) = winc_backend::fs::write(&out_path, final_md.as_bytes()) {
            self.notify(NoticeKind::Error, format!("写入 Markdown 失败：{e}"));
            return;
        }

        // 若自动提取了密钥/环境变量，安全合并写入同目录 `.env`（不覆盖已有键）
        let mut env_note = String::new();
        if !result.suggested_env.is_empty()
            && let Some(dir) = out_path.parent()
        {
            let env_path = dir.join(".env");
            let mut merged_env = winc_backend::fs::read_to_string(&env_path)
                .map(|s| winc_api::env::parse_env_file(&s))
                .unwrap_or_default();
            let mut added = 0usize;
            for (k, v) in &result.suggested_env {
                if !merged_env.iter().any(|(ek, _)| ek == k) {
                    merged_env.push((k.clone(), v.clone()));
                    added += 1;
                }
            }
            if added > 0 {
                let env_text = winc_api::env::format_env_entries(&merged_env);
                if winc_backend::fs::write(&env_path, env_text.as_bytes()).is_ok() {
                    env_note = format!("，并已提取 {added} 个凭据/变量至 `.env`");
                }
            }
        }

        self.open_path(&out_path);
        self.enter_api_debug_view();
        self.notify(
            NoticeKind::Done,
            format!(
                "已导入 {} 个接口到 `{}`{env_note}{merged_note}",
                result.document.endpoints.len(),
                out_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("api.md")
            ),
        );
    }

    fn active_doc_string(&self) -> Option<String> {
        self.editor.active()?.text().rope().map(ToString::to_string)
    }

    /// 直接用刚写回的文档字符串刷新解析缓存，避免再拷贝一遍 `Rope` 或重复扫描磁盘。
    fn refresh_parsed_from_text(&mut self, text: &str, reload_fields: bool) {
        let Some(doc) = self.editor.active() else {
            return;
        };
        let doc_id = doc.id;
        let revision = doc.revision;
        let parsed = parse_document(text);
        self.api
            .detection_cache
            .set(Some((doc_id, revision, parsed.detection)));
        self.api.doc_id = Some(doc_id);
        self.api.doc_revision = revision;
        self.api.parsed = Some(parsed);
        let ep_idx = self.api_selected_index();
        if reload_fields {
            self.api.loaded_key = None;
            self.ensure_api_parsed();
        } else {
            self.api.loaded_key = Some((doc_id, revision, ep_idx));
        }
    }

    /// 将一组无损 [`TextEdit`] 作为单次可撤销事务写入当前文档的 `Rope`，返回更新后的全文。
    fn apply_api_text_edits_from(&mut self, old: &str, edits: &[TextEdit]) -> Option<String> {
        if edits.is_empty() {
            return Some(old.to_owned());
        }
        let doc = self.editor.active()?;
        if !doc.edits_text() {
            return None;
        }
        if let Some(reason) = doc.edit_blocked(&winc_editor::Command::Paste(String::new())) {
            self.flash(reason);
            return None;
        }
        let rope = doc.text().rope()?;
        let new = apply_edits(old, edits).ok()?;
        if old == new {
            return Some(new);
        }

        // 计算最小前缀/后缀差量，确保撤销栈只记录改动的局部区间
        let prefix = old
            .char_indices()
            .zip(new.chars())
            .find(|((_, a), b)| a != b)
            .map_or(old.len().min(new.len()), |((i, _), _)| i);
        let suffix = old[prefix..]
            .chars()
            .rev()
            .zip(new[prefix..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum::<usize>();

        let from_byte = prefix;
        let to_byte = old.len() - suffix;
        let inserted = new[prefix..new.len() - suffix].to_owned();
        let a = rope.byte_to_char(from_byte);
        let b = rope.byte_to_char(to_byte);
        let removed = rope.slice(a..b).to_string();
        let before = doc.selection;
        let after_pos = a + inserted.chars().count();
        let transaction = Transaction::new(
            vec![Change {
                start: a,
                removed,
                inserted,
            }],
            before,
            Selection::point(after_pos),
            EditKind::Other,
        );

        let doc = self.editor.active_mut()?;
        doc.collapse_selections();
        doc.apply(transaction);
        doc.goal_cell = None;
        self.request_redraw();
        Some(new)
    }
}

fn next_unique_field_name(pairs: &[(String, String)], base: &str) -> String {
    if !pairs.iter().any(|(k, _)| k == base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let cand = format!("{base}{n}");
        if !pairs.iter().any(|(k, _)| k == &cand) {
            return cand;
        }
    }
    base.to_owned()
}

/// 快速探测磁盘上的文件是否为 Bruno 或 `OpenAPI` / Swagger 规范文件。
fn looks_like_importable_spec(path: &Path) -> bool {
    if winc_backend::fs::is_dir(path) {
        return winc_backend::fs::exists(path.join("bruno.json"))
            || winc_backend::fs::exists(path.join("opencollection.yml"));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "bru" {
        return true;
    }
    if !matches!(ext.as_str(), "json" | "yaml" | "yml") {
        return false;
    }
    // 读取文件头部判断是否为 OpenAPI / Swagger / OpenCollection 规范
    let Ok(bytes) = winc_backend::fs::read(path) else {
        return false;
    };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    head.contains("\"openapi\"")
        || head.contains("openapi:")
        || head.contains("\"swagger\"")
        || head.contains("swagger:")
        || is_opencollection_yaml_text(&head)
}

fn is_opencollection_yaml_text(text: &str) -> bool {
    text.contains("http:") && text.contains("method:") && text.contains("url:")
}
