//! Markdown 接口文档的核心数据模型与精确字节范围（[`ByteSpan`]）。
//!
//! 所有区块都保留在原文中的 UTF-8 字节区间，使参数表联动、响应回写与增删接口可以生成最小化
//! 的局部文本补丁，无缝接入 Winc 的撤销栈并完整保留用户手写排版。

use std::ops::Range;

/// 原文中的 UTF-8 字节范围。
pub type ByteSpan = Range<usize>;

/// API 文档识别级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionLevel {
    /// 不是接口文档。
    None,
    /// 弱触发：文档未声明 `type: api`，但包含可执行的 `http` 请求代码块。
    Weak,
    /// 强触发：YAML Frontmatter 明确声明了 `type: api`（或等价标记）。
    Strong,
}

impl DetectionLevel {
    /// 是否命中接口文档识别（强触发或弱触发）。
    #[must_use]
    pub const fn is_api(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// 文档顶部 YAML Frontmatter 中与接口调试相关的元数据。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Frontmatter {
    /// Frontmatter 在原文中的完整字节范围（含首尾 `---`）。
    pub span: Option<ByteSpan>,
    /// `type` 字段值（例如 `api`）。
    pub doc_type: Option<String>,
    /// `title` 字段值。
    pub title: Option<String>,
    /// 默认基础地址 `base_url`（亦兼容 `baseUrl`）。
    pub base_url: Option<String>,
    /// 关联的环境变量文件名或路径，例如 `.env`。
    pub env_file: Option<String>,
    /// 文档级默认认证方式，例如 `bearer`、`apikey`、`basic`。
    pub auth: Option<String>,
    /// Frontmatter 中声明的变量键值对（保留声明顺序）。
    pub vars: Vec<(String, String)>,
    /// 其他未特殊归类的原始键值对。
    pub extra: Vec<(String, String)>,
}

/// 行内变量定义（`@name = value`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarDef {
    /// 变量名。
    pub name: String,
    /// 变量值。
    pub value: String,
    /// 该定义所在行在原文中的字节范围（若有）。
    pub span: Option<ByteSpan>,
}

/// 响应捕获规则，对应代码块中的 `# @capture token = $.data.token`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRule {
    /// 捕获后写入的运行时变量名。
    pub var_name: String,
    /// 捕获来源表达式。
    pub source: CaptureSource,
}

/// 响应捕获来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureSource {
    /// 从 JSON 响应体提取，例如 `$.data.token`。
    JsonPath(String),
    /// 从响应头提取，例如 `header:X-Request-Id`。
    Header(String),
    /// 提取 HTTP 状态码（`status`）。
    Status,
    /// 提取完整响应正文（`body`）。
    Body,
}

/// 参数所在位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamLocation {
    /// 路径参数（如 `/orders/{id}`）。
    Path,
    /// 查询参数（如 `?page=1`）。
    Query,
    /// 请求头（如 `Authorization`）。
    Header,
    /// 请求体字段（JSON 点号/数组嵌套路径）。
    Body,
    /// Cookie 参数。
    Cookie,
    /// 响应字段或未显式声明位置的参数。
    Unknown,
}

impl ParamLocation {
    /// 从表单元格文字解析位置（兼容中英文）。
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().trim_matches('`').to_ascii_lowercase().as_str() {
            "path" | "路径" => Self::Path,
            "query" | "查询" | "url" => Self::Query,
            "header" | "headers" | "请求头" => Self::Header,
            "body" | "json" | "表单" | "form" | "请求体" | "正文" => Self::Body,
            "cookie" => Self::Cookie,
            _ => Self::Unknown,
        }
    }

    /// 输出标准化的表格位置文本。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Header => "header",
            Self::Body => "body",
            Self::Cookie => "cookie",
            Self::Unknown => "body",
        }
    }
}

/// 参数必填/必含标记。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RequiredFlag {
    /// 必填 / 必含。
    Yes,
    /// 可选 / 非必含。
    #[default]
    No,
    /// 有条件必填（保留原文描述，如「按平台要求」「建议」）。
    Conditional(String),
}

impl RequiredFlag {
    /// 从表单元格文字解析必填标记。
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim().trim_matches('`');
        match trimmed.to_ascii_lowercase().as_str() {
            "是" | "必填" | "必含" | "true" | "yes" | "y" | "1" | "required" | "*" | "✓" | "✅" => {
                Self::Yes
            }
            "" | "否" | "可选" | "非必填" | "非必含" | "false" | "no" | "n" | "0" | "optional"
            | "-" => Self::No,
            _ => Self::Conditional(trimmed.to_owned()),
        }
    }

    /// 格式化为中文表格文本。
    #[must_use]
    pub fn as_table_text(&self) -> &str {
        match self {
            Self::Yes => "是",
            Self::No => "否",
            Self::Conditional(text) => text.as_str(),
        }
    }

    /// 是否为明确必填。
    #[must_use]
    pub const fn is_yes(&self) -> bool {
        matches!(self, Self::Yes)
    }
}

/// 参数表类型：请求参数表或响应参数表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamTableKind {
    /// 请求参数表（`### 请求参数`）。
    Request,
    /// 响应参数表（`### 响应参数`）。
    Response,
}

/// 参数表列的语义角色。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamColumn {
    /// 参数名 / 字段路径。
    Name,
    /// 参数位置（`path`/`query`/`header`/`body`）。
    Location,
    /// 参数类型。
    Type,
    /// 必填 / 必含。
    Required,
    /// 示例值 / 固定值 / 默认值。
    Example,
    /// 说明 / 描述。
    Description,
    /// 其他自定义列（保留表头标题）。
    Custom(String),
}

impl ParamColumn {
    /// 从表头标题识别语义角色。
    #[must_use]
    pub fn from_header(header: &str) -> Self {
        let h = header.trim().to_ascii_lowercase();
        match h.as_str() {
            "参数" | "参数名" | "字段" | "字段名" | "名称" | "header" | "name" | "field"
            | "param" | "parameter" | "key" => Self::Name,
            "位置" | "来源" | "in" | "location" | "position" => Self::Location,
            "类型" | "数据类型" | "type" | "data type" => Self::Type,
            "必填" | "必含" | "必传" | "是否必填" | "是否必含" | "required" | "mandatory" => {
                Self::Required
            }
            "示例" | "示例值" | "默认值" | "固定值" | "值" | "example" | "default" | "value"
            | "sample" => Self::Example,
            "说明" | "描述" | "备注" | "含义" | "description" | "desc" | "comment" | "note" => {
                Self::Description
            }
            _ => Self::Custom(header.trim().to_owned()),
        }
    }

    /// 输出标准中文表头文本。
    #[must_use]
    pub fn header_label(&self, kind: ParamTableKind) -> &str {
        match self {
            Self::Name => "参数",
            Self::Location => "位置",
            Self::Type => "类型",
            Self::Required => match kind {
                ParamTableKind::Request => "必填",
                ParamTableKind::Response => "必含",
            },
            Self::Example => "示例值",
            Self::Description => "说明",
            Self::Custom(label) => label.as_str(),
        }
    }
}

/// 参数表中的单行参数定义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamRow {
    /// 参数名或点号/数组嵌套路径，例如 `dept.id`、`items[].code`。
    pub name: String,
    /// 参数位置（响应参数表中通常为 [`ParamLocation::Unknown`]）。
    pub location: ParamLocation,
    /// 类型字符串，例如 `string`、`integer`、`object[]`。
    pub param_type: String,
    /// 必填 / 必含标记。
    pub required: RequiredFlag,
    /// 示例值。
    pub example: String,
    /// 面向第三方和研发的字段说明。
    pub description: String,
    /// 是否参与当前调试请求（默认 `true`，调试面板可临时取消勾选）。
    pub enabled: bool,
    /// 其他自定义列的单元格内容（与表头中的 [`ParamColumn::Custom`] 对应）。
    pub extra_cells: Vec<(String, String)>,
}

impl ParamRow {
    /// 创建一条带默认启用的请求参数行。
    #[must_use]
    pub fn new_request(
        name: impl Into<String>,
        location: ParamLocation,
        param_type: impl Into<String>,
        required: RequiredFlag,
        example: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            location,
            param_type: param_type.into(),
            required,
            example: example.into(),
            description: description.into(),
            enabled: true,
            extra_cells: Vec::new(),
        }
    }

    /// 创建一条响应参数行。
    #[must_use]
    pub fn new_response(
        name: impl Into<String>,
        param_type: impl Into<String>,
        required: RequiredFlag,
        example: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            location: ParamLocation::Unknown,
            param_type: param_type.into(),
            required,
            example: example.into(),
            description: description.into(),
            enabled: true,
            extra_cells: Vec::new(),
        }
    }
}

/// Markdown 中的参数表（请求参数表或响应参数表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamTable {
    /// 表格类型。
    pub kind: ParamTableKind,
    /// 小节标题（如 `### 请求参数`）的字节范围（若有）。
    pub heading_span: Option<ByteSpan>,
    /// 表格本体在原文中的精确字节范围。
    pub table_span: ByteSpan,
    /// 原始表头列顺序与语义。
    pub columns: Vec<ParamColumn>,
    /// 原始表头文字（用于回写时保留用户的表头命名）。
    pub raw_headers: Vec<String>,
    /// 参数行列表。
    pub rows: Vec<ParamRow>,
}

impl ParamTable {
    /// 标准 6 列请求参数表头。
    #[must_use]
    pub fn standard_request_columns() -> Vec<ParamColumn> {
        vec![
            ParamColumn::Name,
            ParamColumn::Location,
            ParamColumn::Type,
            ParamColumn::Required,
            ParamColumn::Example,
            ParamColumn::Description,
        ]
    }

    /// 标准 5 列响应参数表头。
    #[must_use]
    pub fn standard_response_columns() -> Vec<ParamColumn> {
        vec![
            ParamColumn::Name,
            ParamColumn::Type,
            ParamColumn::Required,
            ParamColumn::Example,
            ParamColumn::Description,
        ]
    }
}

/// 围栏代码块中的 HTTP 请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequestBlock {
    /// 整个围栏代码块在原文中的字节范围（含首尾反引号）。
    pub fence_span: ByteSpan,
    /// 代码块内部正文在原文中的字节范围（不含围栏首尾行）。
    pub inner_span: ByteSpan,
    /// 代码块起始行号（从 0 起，便于与编辑器行号联动）。
    pub start_line: usize,
    /// HTTP 方法（大写，如 `GET`、`POST`）。
    pub method: String,
    /// 原始请求 URL（保留 `{{base_url}}` 与 `{path}` 占位符以及查询串）。
    pub url: String,
    /// 可选的 HTTP 协议版本（例如 `HTTP/1.1`）。
    pub http_version: Option<String>,
    /// 请求头列表（保留顺序）。
    pub headers: Vec<(String, String)>,
    /// 请求正文原文。
    pub body: String,
    /// 代码块内定义的 `@var = value` 变量。
    pub inline_vars: Vec<VarDef>,
    /// 代码块内声明的 `# @capture ...` 响应捕获规则。
    pub captures: Vec<CaptureRule>,
    /// 代码块顶部保留的普通注释行（不含 `@capture`）。
    pub leading_comments: Vec<String>,
}

/// 围栏代码块中的 HTTP 响应示例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponseBlock {
    /// 整个围栏代码块在原文中的字节范围。
    pub fence_span: ByteSpan,
    /// 代码块内部正文在原文中的字节范围。
    pub inner_span: ByteSpan,
    /// 语言标签（通常为 `http` 或 `json`）。
    pub language: String,
    /// 状态行（如 `HTTP/1.1 200 OK`）；当代码块为纯 `json` 时可为空。
    pub status_line: String,
    /// 状态码；未声明状态行时默认为 200。
    pub status: u16,
    /// 响应头列表。
    pub headers: Vec<(String, String)>,
    /// 响应正文原文。
    pub body: String,
}

/// 单个接口定义（对应 5 段式 Markdown 区块）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// 稳定标识（如 `POST /api/v1/orders` 或标题文本，供增量合并与界面选中定位）。
    pub id: String,
    /// 接口标题文本。
    pub name: String,
    /// 标题层级（例如 `##` 为 2）。
    pub heading_level: u8,
    /// 标题行字节范围。
    pub heading_span: ByteSpan,
    /// 整个接口区块在原文中的字节范围（到下一个同级/更高级标题或文件末尾）。
    pub section_span: ByteSpan,
    /// 接口概述说明文字。
    pub description: String,
    /// 接口概述字节范围。
    pub description_span: Option<ByteSpan>,
    /// 请求参数表（`### 请求参数`）。
    pub request_params: Option<ParamTable>,
    /// 请求示例（```` ```http ````）。
    pub request: Option<HttpRequestBlock>,
    /// 响应参数表（`### 响应参数`）。
    pub response_params: Option<ParamTable>,
    /// 响应示例（```` ```http ```` 以 `HTTP/` 开头，或 `### 响应示例` 下的 ```` ```json ````）。
    pub response_example: Option<HttpResponseBlock>,
}

/// 整份解析后的 Markdown 接口文档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiDocument {
    /// 接口文档识别级别。
    pub detection: DetectionLevel,
    /// 顶部 YAML Frontmatter。
    pub frontmatter: Frontmatter,
    /// 文档一级标题（若有）。
    pub title: Option<String>,
    /// 散落在文档或代码块中的变量定义（后定义覆盖前定义）。
    pub doc_vars: Vec<VarDef>,
    /// 文档中的全部接口。
    pub endpoints: Vec<Endpoint>,
}

impl ApiDocument {
    /// 按字节偏移查找所在的接口下标。
    #[must_use]
    pub fn endpoint_at_offset(&self, offset: usize) -> Option<usize> {
        self.endpoints
            .iter()
            .position(|ep| ep.section_span.start <= offset && offset <= ep.section_span.end)
    }

    /// 按稳定 ID 查找接口引用。
    #[must_use]
    pub fn find_endpoint(&self, id: &str) -> Option<&Endpoint> {
        self.endpoints.iter().find(|ep| ep.id == id)
    }
}

/// 实际发送 HTTP 请求后得到的响应数据（与具体网络客户端解耦，可直接从 `winc-editor` 传入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveResponse {
    /// 状态行，例如 `HTTP/1.1 200 OK`。
    pub status_line: String,
    /// 状态码，例如 `200`。
    pub status: u16,
    /// 响应头（按收到顺序）。
    pub headers: Vec<(String, String)>,
    /// 响应正文原始字节。
    pub body: Vec<u8>,
    /// 请求耗时（毫秒）。
    pub elapsed_ms: u64,
}

impl LiveResponse {
    /// 以 UTF-8（必要时有损转换）读取响应正文文本。
    #[must_use]
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// 按大小写不敏感方式查找第一个匹配的响应头值。
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// 返回去掉参数（如 `; charset=utf-8`）后的主 MIME 类型。
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
            .map(|ct| ct.split(';').next().unwrap_or(ct).trim())
            .filter(|s| !s.is_empty())
    }

    /// 判断响应正文是否为非文本二进制内容（图片、PDF、Excel、压缩包、含 NUL 或非法 UTF-8）。
    #[must_use]
    pub fn is_binary(&self) -> bool {
        if self.body.is_empty() {
            return false;
        }
        if let Some(ct) = self.content_type() {
            let lower = ct.to_ascii_lowercase();
            let is_text_mime = lower.starts_with("text/")
                || lower.contains("json")
                || lower.contains("xml")
                || lower.contains("javascript")
                || lower.contains("ecmascript")
                || lower == "application/x-www-form-urlencoded"
                || lower == "application/graphql";
            if is_text_mime {
                return self.body.iter().take(4096).any(|&b| b == 0);
            }
            let is_binary_mime = lower.starts_with("image/")
                || lower.starts_with("audio/")
                || lower.starts_with("video/")
                || lower.starts_with("font/")
                || matches!(
                    lower.as_str(),
                    "application/pdf"
                        | "application/octet-stream"
                        | "application/zip"
                        | "application/gzip"
                        | "application/x-gzip"
                        | "application/x-tar"
                        | "application/x-7z-compressed"
                        | "application/msword"
                        | "application/vnd.ms-excel"
                        | "application/vnd.ms-powerpoint"
                        | "application/wasm"
                        | "application/protobuf"
                )
                || lower.starts_with("application/vnd.openxmlformats-officedocument.");
            if is_binary_mime {
                return true;
            }
        }
        if self.body.iter().take(4096).any(|&b| b == 0) {
            return true;
        }
        std::str::from_utf8(&self.body).is_err()
    }

    /// 以人类可读形式格式化响应正文体积（如 `512 B`、`1.4 KB`、`2.3 MB`）。
    #[must_use]
    pub fn formatted_size(&self) -> String {
        let len = self.body.len();
        if len < 1024 {
            format!("{len} B")
        } else if len < 1024 * 1024 {
            format!("{:.1} KB", len as f64 / 1024.0)
        } else {
            format!("{:.1} MB", len as f64 / (1024.0 * 1024.0))
        }
    }
}

/// 替换全部变量与路径参数后可直接交给 `curl` 发送的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRequest {
    /// 大写 HTTP 方法。
    pub method: String,
    /// 完整可发送 URL。
    pub url: String,
    /// 请求头列表。
    pub headers: Vec<(String, String)>,
    /// 请求体正文。
    pub body: String,
    /// 替换后仍未找到定义的变量名列表（去重保序），供 UI 提示用户补全。
    pub unresolved_vars: Vec<String>,
}
