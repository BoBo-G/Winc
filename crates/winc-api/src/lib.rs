//! Markdown 接口文档与调试核心引擎（`winc-api`）。
//!
//! 以标准 `.md` 文件作为唯一事实源（Single Source of Truth），同时服务于面向第三方的接口文档阅读
//! 与 Winc 编辑器内的原生接口调试：
//!
//! - [`detect`]：强/弱触发识别接口文档，自动区分请求块与 `HTTP/1.x` 响应示例块
//! - [`parser`]：基于 `pulldown-cmark` 的无损解析，记录每个区块的精确 [`ByteSpan`]
//! - [`sync`]：请求参数表 ↔ 请求示例双向联动、实测响应 → 响应参数表/响应示例同步、期望与实测 Diff
//! - [`patch`]：最小化无损局部文本补丁（[`TextEdit`]），无缝对接编辑器 `Rope` 与撤销栈
//! - [`mod@env`]：分层环境变量（行内 `@var` > `# @capture` > Frontmatter > `.env.<profile>` > `.env`）与动态变量
//! - [`import`]：`OpenAPI` 3.0/3.1、Swagger 2.0 与 Bruno（`.bru` / `OpenCollection` `.yml`）导入及增量合并

pub mod detect;
pub mod env;
pub mod import;
pub mod json;
pub mod model;
pub mod parser;
pub mod patch;
pub mod sync;
pub mod yaml_bridge;

pub use detect::{detect_api_document, is_api_document};
pub use env::{EnvStore, extract_captures, list_env_profiles, resolve_endpoint_request};
pub use import::{
    ImportError, ImportOptions, ImportResult, MergeReport, import_bru_file, import_bruno_dir,
    import_openapi, import_opencollection_yaml, merge_into_existing_markdown,
};
pub use model::{
    ApiDocument, ByteSpan, CaptureRule, CaptureSource, DetectionLevel, Endpoint, Frontmatter,
    HttpRequestBlock, HttpResponseBlock, LiveResponse, ParamColumn, ParamLocation, ParamRow,
    ParamTable, ParamTableKind, RequiredFlag, ResolvedRequest, VarDef,
};
pub use parser::{parse_document, parse_http_request_block, parse_http_response_block};
pub use patch::{
    PatchError, TextEdit, apply_edits, patch_append_endpoint, patch_http_request,
    patch_request_params, patch_request_sync_both, patch_response_sync, render_document_markdown,
    render_endpoint_markdown, render_param_table,
};
pub use sync::{
    BodyFormat, FieldTypeMismatch, LiveResponseSync, ResponseDiff, ResponseSyncReport,
    compare_response, detect_body_format, encode_form_body, encode_form_component,
    extract_path_params, format_form_pairs, format_multipart_pairs, parse_form_pairs,
    parse_multipart_pairs, set_body_format, sync_http_to_request_params, sync_live_response,
    sync_request_params_to_http, sync_response_example_to_params,
};
