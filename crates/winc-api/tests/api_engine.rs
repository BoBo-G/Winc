//! `winc-api` 核心引擎集成测试：覆盖识别、解析、双向联动、响应同步、无损补丁、环境变量、
//! OpenAPI/Swagger/Bruno 导入与增量合并。

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use winc_api::env::{format_env_entries, parse_env_file};
use winc_api::json::{JsonValue, eval_jsonpath};
use winc_api::{
    BodyFormat, CaptureSource, DetectionLevel, EnvStore, ImportOptions, LiveResponse,
    ParamLocation, ParamRow, RequiredFlag, apply_edits, compare_response, detect_api_document,
    detect_body_format, extract_captures, import_bru_file, import_bruno_dir, import_openapi,
    import_opencollection_yaml, is_api_document, list_env_profiles, merge_into_existing_markdown,
    parse_document, parse_multipart_pairs, patch_append_endpoint, patch_request_sync_both,
    patch_response_sync, resolve_endpoint_request, set_body_format, sync_http_to_request_params,
    sync_live_response, sync_request_params_to_http,
};

const SAMPLE_API_MD: &str = r#"---
type: api
title: 订单服务接口文档
base_url: https://api.example.com
env: .env
auth: bearer
---

# 订单服务接口文档

> 说明：本文件同时用于第三方对接与 Winc 本地联调。

## 1. 创建订单

创建一笔新订单并返回订单编号。

### 请求参数

| 参数 | 位置 | 类型 | 必填 | 示例值 | 说明 |
| --- | --- | --- | --- | --- | --- |
| `tenantId` | header | string | 是 | T001 | 租户编号 |
| `dryRun` | query | boolean | 否 | false | 是否仅演练不落库 |
| `orderId` | path | string | 是 | ORD-9001 | 业务单号 |
| `dept.id` | body | integer | 是 | 101 | 科室 ID |
| `items[].code` | body | string | 是 | ITEM_A | 项目编码 |
| `items[].qty` | body | integer | 是 | 2 | 数量 |

### 请求示例

```http
# @capture created_id = $.data.orderId
# @capture trace_id = header:X-Trace-Id
POST {{base_url}}/api/v1/orders/{orderId}?dryRun=false
Content-Type: application/json
tenantId: T001

{
  "dept": {
    "id": 101,
    "keepExtra": "untouched"
  },
  "items": [
    {
      "code": "ITEM_A",
      "qty": 2
    }
  ]
}
```

### 响应参数

| 参数 | 类型 | 必含 | 示例值 | 说明 |
| --- | --- | --- | --- | --- |
| `code` | integer | 是 | 0 | 业务状态码，0 为成功 |
| `data` | object | 是 |  | 返回数据对象 |
| `data.orderId` | string | 是 | ORD-9001 | 订单主键 |
| `data.legacyField` | string | 否 | old | 历史兼容字段 |

### 响应示例

```http
HTTP/1.1 200 OK
Content-Type: application/json

{
  "code": 0,
  "data": {
    "orderId": "ORD-9001"
  }
}
```

## 2. 查询订单详情

按订单编号查询。

### 请求示例

```http
GET {{base_url}}/api/v1/orders/{{created_id}}
```
"#;

#[test]
fn detects_strong_weak_and_non_api_documents() {
    assert_eq!(detect_api_document(SAMPLE_API_MD), DetectionLevel::Strong);
    assert!(is_api_document(SAMPLE_API_MD));

    let weak_md = "# 临时测试\n\n```http\nGET https://httpbin.org/get\n```\n";
    assert_eq!(detect_api_document(weak_md), DetectionLevel::Weak);
    assert!(is_api_document(weak_md));

    // 仅含 HTTP 响应示例或普通 JSON 代码块不应误触发接口调试模式
    let response_only_md = "# 响应样例\n\n```http\nHTTP/1.1 200 OK\nContent-Type: application/json\n\n{\"ok\":true}\n```\n";
    assert_eq!(detect_api_document(response_only_md), DetectionLevel::None);
    assert!(!is_api_document(response_only_md));

    let plain_md = "# 周报\n\n本周完成项目整理。\n";
    assert_eq!(detect_api_document(plain_md), DetectionLevel::None);
}

#[test]
fn parses_five_section_document_with_accurate_spans() {
    let doc = parse_document(SAMPLE_API_MD);
    assert_eq!(doc.detection, DetectionLevel::Strong);
    assert_eq!(
        doc.frontmatter.base_url.as_deref(),
        Some("https://api.example.com")
    );
    assert_eq!(doc.frontmatter.auth.as_deref(), Some("bearer"));
    assert_eq!(doc.title.as_deref(), Some("订单服务接口文档"));
    assert_eq!(doc.endpoints.len(), 2);

    let ep1 = &doc.endpoints[0];
    assert_eq!(ep1.name, "1. 创建订单");
    assert_eq!(ep1.id, "POST /api/v1/orders/{orderId}");
    assert_eq!(ep1.description, "创建一笔新订单并返回订单编号。");

    let req_table = ep1.request_params.as_ref().expect("应解析出请求参数表");
    assert_eq!(req_table.rows.len(), 6);
    assert_eq!(req_table.rows[0].location, ParamLocation::Header);
    assert_eq!(req_table.rows[2].location, ParamLocation::Path);
    assert_eq!(req_table.rows[4].name, "items[].code");
    assert!(SAMPLE_API_MD[req_table.table_span.clone()].starts_with("| 参数 |"));

    let req = ep1.request.as_ref().expect("应解析出请求示例");
    assert_eq!(req.method, "POST");
    assert_eq!(req.captures.len(), 2);
    assert_eq!(req.captures[0].var_name, "created_id");
    assert_eq!(
        req.captures[0].source,
        CaptureSource::JsonPath("$.data.orderId".to_owned())
    );
    assert_eq!(
        req.captures[1].source,
        CaptureSource::Header("X-Trace-Id".to_owned())
    );
    assert!(SAMPLE_API_MD[req.fence_span.clone()].starts_with("```http"));

    let resp_table = ep1.response_params.as_ref().expect("应解析出响应参数表");
    assert_eq!(resp_table.rows.len(), 4);
    assert_eq!(resp_table.rows[2].description, "订单主键");

    let resp_ex = ep1.response_example.as_ref().expect("应解析出响应示例");
    assert_eq!(resp_ex.status, 200);
    assert!(resp_ex.body.contains("ORD-9001"));
}

#[test]
fn request_params_bidirectional_sync_and_lossless_patch() {
    let doc = parse_document(SAMPLE_API_MD);
    let ep1 = &doc.endpoints[0];
    let mut table = ep1.request_params.clone().unwrap();
    let req = ep1.request.clone().unwrap();

    // 修改表中的 query、header、嵌套对象整数与数组对象字段，并新增字段
    table.rows[0].example = "T999".to_owned(); // tenantId (header)
    table.rows[1].example = "true".to_owned(); // dryRun (query)
    table.rows[3].example = "202".to_owned(); // dept.id (integer)
    table.rows[5].example = "5".to_owned(); // items[].qty (integer)
    table.rows.push(ParamRow::new_request(
        "remark",
        ParamLocation::Body,
        "string",
        RequiredFlag::No,
        "加急单",
        "备注信息",
    ));

    // 正向联动：参数表 → HTTP 请求块
    let synced_req = sync_request_params_to_http(&table, &req);
    assert_eq!(
        synced_req.url,
        "{{base_url}}/api/v1/orders/{orderId}?dryRun=true"
    );
    assert!(
        synced_req
            .headers
            .iter()
            .any(|(k, v)| k == "tenantId" && v == "T999")
    );
    let body_json = JsonValue::parse(&synced_req.body).expect("联动后的正文必须是合法 JSON");
    assert_eq!(body_json.get_by_path("dept.id"), Some(&JsonValue::Int(202)));
    // 未在参数表列出的原字段必须保留！
    assert_eq!(
        body_json.get_by_path("dept.keepExtra"),
        Some(&JsonValue::String("untouched".to_owned()))
    );
    assert_eq!(
        body_json.get_by_path("items[0].qty"),
        Some(&JsonValue::Int(5))
    );
    assert_eq!(
        body_json.get_by_path("remark"),
        Some(&JsonValue::String("加急单".to_owned()))
    );

    // 无损补丁回写全文：验证文档外围说明文字与第 2 个接口一字未动
    let edits = patch_request_sync_both(SAMPLE_API_MD, ep1, &table, &synced_req);
    let patched = apply_edits(SAMPLE_API_MD, &edits).expect("无损补丁应用应成功");
    assert!(patched.contains("> 说明：本文件同时用于第三方对接与 Winc 本地联调。"));
    assert!(patched.contains("## 2. 查询订单详情"));
    assert!(patched.contains("GET {{base_url}}/api/v1/orders/{{created_id}}"));

    // 反向联动：手动改请求体后同步回参数表，验证手写「说明」和「必填」完整保留
    let mut edited_req = synced_req.clone();
    edited_req.body = r#"{
  "dept": {
    "id": 303
  },
  "items": [
    {
      "code": "ITEM_B",
      "qty": 9
    }
  ],
  "priority": 1
}"#
    .to_owned();
    let reversed_table = sync_http_to_request_params(&edited_req, Some(&table), false);
    let dept_row = reversed_table
        .rows
        .iter()
        .find(|r| r.name == "dept.id")
        .unwrap();
    assert_eq!(dept_row.example, "303");
    assert_eq!(dept_row.description, "科室 ID");
    assert_eq!(dept_row.required, RequiredFlag::Yes);
    let priority_row = reversed_table
        .rows
        .iter()
        .find(|r| r.name == "priority")
        .expect("新增字段应自动追加到请求参数表");
    assert_eq!(priority_row.param_type, "integer");
    assert_eq!(priority_row.example, "1");
}

#[test]
fn live_response_sync_preserves_descriptions_detects_drift_and_patches_missing_sections() {
    let doc = parse_document(SAMPLE_API_MD);
    let ep1 = &doc.endpoints[0];

    let live = LiveResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![
            (
                "Content-Type".to_owned(),
                "application/json; charset=utf-8".to_owned(),
            ),
            ("X-Trace-Id".to_owned(), "TRACE-888".to_owned()),
            ("Server".to_owned(), "nginx".to_owned()),
        ],
        body: br#"{
            "code": "0",
            "data": {
                "orderId": "ORD-9002",
                "items": [
                    {"sku": "A1"},
                    {"sku": "A2", "discount": 0.9}
                ]
            }
        }"#
        .to_vec(),
        elapsed_ms: 42,
    };

    // 1. 响应同步到已有响应表（ep1）
    let synced = sync_live_response(
        &live,
        ep1.response_params.as_ref(),
        ep1.response_example.as_ref(),
    );
    let table = synced.response_params.as_ref().unwrap();
    // 保留手写说明
    let order_row = table
        .rows
        .iter()
        .find(|r| r.name == "data.orderId")
        .unwrap();
    assert_eq!(order_row.description, "订单主键");
    assert_eq!(order_row.example, "ORD-9002");
    // 合并数组多元素键：element 2 的 discount 也被识别且标记为非必含
    let discount_row = table
        .rows
        .iter()
        .find(|r| r.name == "data.items[].discount")
        .expect("应合并数组中后续元素的可选字段");
    assert_eq!(discount_row.required, RequiredFlag::No);
    // 发现类型漂移：`code` 文档为 integer，实测为 string
    assert!(
        synced
            .report
            .type_mismatches
            .iter()
            .any(|m| m.name == "code" && m.doc_type == "integer" && m.live_type == "string")
    );
    // 发现缺失字段但不删除
    assert!(
        synced
            .report
            .missing_in_live
            .contains(&"data.legacyField".to_owned())
    );
    assert!(table.rows.iter().any(|r| r.name == "data.legacyField"));

    // 2. 期望与实测 Diff 对比
    let diff = compare_response(ep1, &live);
    assert!(diff.status_matches);
    assert!(!diff.type_mismatches.is_empty());
    assert!(diff.extra_fields.contains(&"data.items[].sku".to_owned()));

    // 3. 对原本没有响应小节的 ep2 执行无损补丁，自动插入 `### 响应参数` 与 `### 响应示例`
    let ep2 = &doc.endpoints[1];
    let synced2 = sync_live_response(
        &live,
        ep2.response_params.as_ref(),
        ep2.response_example.as_ref(),
    );
    let edits2 = patch_response_sync(
        SAMPLE_API_MD,
        ep2,
        synced2.response_params.as_ref(),
        &synced2.response_example,
    );
    let updated_md = apply_edits(SAMPLE_API_MD, &edits2).unwrap();
    let reparsed = parse_document(&updated_md);
    assert!(reparsed.endpoints[1].response_params.is_some());
    assert!(reparsed.endpoints[1].response_example.is_some());
}

#[test]
fn env_precedence_path_params_dynamic_vars_and_captures() {
    let tmp = std::env::temp_dir().join(format!(
        "winc-api-env-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp).unwrap();
    fs::write(
        tmp.join(".env"),
        "base_url=http://localhost:8080\ntoken=base_tok\nonly_base=yes\n",
    )
    .unwrap();
    fs::write(
        tmp.join(".env.prod"),
        "export token=\"prod_tok\"\nprod_only=1 # comment\n",
    )
    .unwrap();
    fs::write(tmp.join(".env.example"), "token=placeholder\n").unwrap();

    let profiles = list_env_profiles(&tmp);
    assert_eq!(profiles, vec!["prod".to_owned()]);

    let doc_path = tmp.join("orders.md");
    let doc = parse_document(SAMPLE_API_MD);
    let mut env = EnvStore::load_for_document(Some(&doc_path), &doc, Some("prod"));

    // 优先级：Frontmatter(https://api.example.com) > .env(http://localhost:8080)
    assert_eq!(
        env.get("base_url", &[]),
        Some("https://api.example.com".to_owned())
    );
    // 优先级：.env.prod(prod_tok) > .env(base_tok)
    assert_eq!(env.get("token", &[]), Some("prod_tok".to_owned()));

    // 模拟登录响应捕获：runtime > frontmatter / .env
    let login_resp = LiveResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![("X-Trace-Id".to_owned(), "TR-123".to_owned())],
        body: br#"{"data":{"orderId":"ORD-LIVE-77"}}"#.to_vec(),
        elapsed_ms: 15,
    };
    let captured = extract_captures(
        &doc.endpoints[0].request.as_ref().unwrap().captures,
        &login_resp,
    );
    assert_eq!(
        captured,
        vec![
            ("created_id".to_owned(), "ORD-LIVE-77".to_owned()),
            ("trace_id".to_owned(), "TR-123".to_owned()),
        ]
    );
    env.apply_captures(captured);

    // 解析 ep1：路径参数 `{orderId}` 替换为 `ORD-9001`，自动注入 `Authorization: Bearer prod_tok`
    let resolved1 =
        resolve_endpoint_request(&doc.endpoints[0], doc.frontmatter.auth.as_deref(), &env).unwrap();
    assert_eq!(
        resolved1.url,
        "https://api.example.com/api/v1/orders/ORD-9001?dryRun=false"
    );
    assert!(
        resolved1
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Bearer prod_tok")
    );
    assert!(resolved1.unresolved_vars.is_empty());

    // 解析 ep2：使用刚捕获的 `{{created_id}}`
    let resolved2 =
        resolve_endpoint_request(&doc.endpoints[1], doc.frontmatter.auth.as_deref(), &env).unwrap();
    assert_eq!(
        resolved2.url,
        "https://api.example.com/api/v1/orders/ORD-LIVE-77"
    );

    // 内置动态变量与 JSONPath
    let (dyn_text, unres) = env.substitute("{{$uuid}}|{{$timestamp}}|{{$date}}|{{missing}}", &[]);
    let parts: Vec<&str> = dyn_text.split('|').collect();
    assert_eq!(parts[0].len(), 36);
    assert!(parts[1].parse::<u64>().is_ok());
    assert_eq!(parts[2].len(), 10);
    assert_eq!(unres, vec!["missing".to_owned()]);

    let j = JsonValue::parse(r#"{"items":[{"id":"X1"}]}"#).unwrap();
    assert_eq!(
        eval_jsonpath(&j, "$.items[0].id"),
        Some(&JsonValue::String("X1".to_owned()))
    );

    // `.env` 渲染与回读往返
    let env_text = format_env_entries(&[
        ("token".to_owned(), "abc".to_owned()),
        ("note".to_owned(), "hello world".to_owned()),
    ]);
    assert_eq!(
        parse_env_file(&env_text),
        vec![
            ("token".to_owned(), "abc".to_owned()),
            ("note".to_owned(), "hello world".to_owned()),
        ]
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn imports_openapi3_yaml_and_swagger2_json_with_circular_ref_protection() {
    let oas3_yaml = r#"
openapi: 3.0.3
info:
  title: 医疗质控平台 API
  version: 1.0.0
servers:
  - url: https://his.example.com/api
components:
  securitySchemes:
    bearerAuth:
      type: http
      scheme: bearer
  schemas:
    OrderReq:
      type: object
      required:
        - visitId
        - items
      properties:
        visitId:
          type: string
          example: V20260101
          description: 就诊流水号
        items:
          type: array
          items:
            $ref: '#/components/schemas/OrderItem'
    OrderItem:
      type: object
      required: [code]
      properties:
        code:
          type: string
          example: LAB001
          description: 检查编码
        selfRef:
          $ref: '#/components/schemas/OrderItem'
    OrderResp:
      type: object
      required: [code, data]
      properties:
        code:
          type: integer
          example: 0
          description: 状态码
        data:
          type: object
          properties:
            recordId:
              type: string
              example: REC-001
              description: 生成的病历 ID
paths:
  /v1/records/{deptId}:
    post:
      summary: 生成门诊病历
      description: 调用 AI 引擎生成结构化门诊病历。
      parameters:
        - name: deptId
          in: path
          required: true
          description: 科室编码
          schema:
            type: string
            example: DEPT01
        - name: async
          in: query
          schema:
            type: boolean
            default: false
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/OrderReq'
      responses:
        '200':
          description: 成功
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/OrderResp'
"#;

    let res = import_openapi(oas3_yaml, &ImportOptions::default()).expect("OpenAPI 3 导入应成功");
    assert_eq!(res.document.detection, DetectionLevel::Strong);
    assert_eq!(
        res.document.frontmatter.base_url.as_deref(),
        Some("https://his.example.com/api")
    );
    assert_eq!(res.document.frontmatter.auth.as_deref(), Some("bearer"));
    assert_eq!(res.document.endpoints.len(), 1);

    let ep = &res.document.endpoints[0];
    assert_eq!(ep.name, "生成门诊病历");
    let req_params = ep.request_params.as_ref().unwrap();
    assert!(
        req_params
            .rows
            .iter()
            .any(|r| r.name == "deptId" && r.location == ParamLocation::Path)
    );
    assert!(
        req_params
            .rows
            .iter()
            .any(|r| r.name == "items[].code" && r.example == "LAB001")
    );
    let resp_params = ep.response_params.as_ref().unwrap();
    assert!(
        resp_params
            .rows
            .iter()
            .any(|r| r.name == "data.recordId" && r.description == "生成的病历 ID")
    );
    assert!(
        ep.response_example
            .as_ref()
            .unwrap()
            .body
            .contains("REC-001")
    );

    // Swagger 2.0 JSON 测试
    let swagger2 = r#"{
      "swagger": "2.0",
      "info": { "title": "旧版网关", "version": "2.0" },
      "host": "gw.local:8080",
      "basePath": "/v2",
      "schemes": ["http"],
      "paths": {
        "/ping": {
          "get": {
            "summary": "健康检查",
            "responses": {
              "200": {
                "description": "ok",
                "schema": {
                  "type": "object",
                  "properties": { "ok": { "type": "boolean", "example": true } }
                }
              }
            }
          }
        }
      }
    }"#;
    let sw_res =
        import_openapi(swagger2, &ImportOptions::default()).expect("Swagger 2.0 导入应成功");
    assert_eq!(
        sw_res.document.frontmatter.base_url.as_deref(),
        Some("http://gw.local:8080/v2")
    );
    assert_eq!(sw_res.document.endpoints[0].name, "健康检查");
}

#[test]
fn imports_bruno_bru_opencollection_yaml_and_extracts_secrets() {
    let sample_bru = r#"meta {
  name: 添加api
  type: http
  seq: 1
}

post {
  url: https://gw.example.cn/api/service/addNew
  body: json
  auth: none
}

query {
  ~disabledParam: ignore_me
  stage: RELEASE
}

headers {
  Authorization: eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ1c2VyMSJ9.signature_payload_abcdef1234567890
  Content-Type: application/json
}

body:json {
  {
    "api": {
      "name": "testuser04",
      "appId": 1220833
    },
    "step": 1
  }
}

vars:post-response {
  api_id: res.body.data.id
}
"#;

    let bru_res = import_bru_file(sample_bru, &ImportOptions::default()).expect(".bru 导入应成功");
    assert!(bru_res.markdown.contains("{{authorization}}"));
    assert!(!bru_res.markdown.contains("eyJhbGciOiJSUzI1NiJ9"));
    assert!(!bru_res.markdown.contains("disabledParam"));
    assert!(bru_res.markdown.contains("# @capture api_id = $.data.id"));
    assert!(
        bru_res
            .suggested_env
            .iter()
            .any(|(k, v)| k == "authorization" && v.starts_with("eyJ"))
    );
    let ep = &bru_res.document.endpoints[0];
    let req_table = ep.request_params.as_ref().unwrap();
    assert!(
        req_table
            .rows
            .iter()
            .any(|r| r.name == "api.appId" && r.param_type == "integer")
    );

    // OpenCollection `.yml` 导入测试
    let sample_oc = r#"info:
  name: 获取预问诊信息
  type: http
  seq: 2
http:
  method: POST
  url: http://localhost:8088/api/v1/medical-record/generate
  headers:
    - name: X-API-Key
      value: sk-secret-demo-key-999
  body:
    type: json
    data: |-
      {
        "visit_id": "CASE_07"
      }
"#;
    let oc_res = import_opencollection_yaml(sample_oc, &ImportOptions::default())
        .expect("OpenCollection 导入应成功");
    assert_eq!(oc_res.document.endpoints[0].name, "获取预问诊信息");
    assert!(!oc_res.markdown.contains("sk-secret-demo-key-999"));
    assert!(
        oc_res
            .suggested_env
            .iter()
            .any(|(_, v)| v == "sk-secret-demo-key-999")
    );

    // 完整目录导入测试
    let tmp = std::env::temp_dir().join(format!(
        "winc-api-bruno-dir-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(tmp.join("environments")).unwrap();
    fs::write(tmp.join("bruno.json"), r#"{"name": "示例集合"}"#).unwrap();
    fs::write(tmp.join("a.bru"), sample_bru).unwrap();
    fs::write(tmp.join("b.yml"), sample_oc).unwrap();
    fs::write(
        tmp.join("environments/dev.bru"),
        "vars {\n  env_flag: dev\n}\n",
    )
    .unwrap();

    let dir_res = import_bruno_dir(&tmp, &ImportOptions::default()).expect("目录导入应成功");
    assert_eq!(dir_res.document.title.as_deref(), Some("示例集合"));
    assert_eq!(dir_res.document.endpoints.len(), 2);
    assert!(
        dir_res
            .suggested_env
            .iter()
            .any(|(k, v)| k == "env_flag" && v == "dev")
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn incremental_merge_preserves_manual_descriptions_captures_and_extra_endpoints() {
    let incoming_oas = r#"{
      "openapi": "3.0.3",
      "info": { "title": "订单服务接口文档", "version": "1.1" },
      "servers": [{ "url": "https://api.example.com" }],
      "paths": {
        "/api/v1/orders/{orderId}": {
          "post": {
            "summary": "1. 创建订单",
            "parameters": [
              { "name": "orderId", "in": "path", "required": true, "schema": { "type": "string", "example": "ORD-9001" } },
              { "name": "dryRun", "in": "query", "schema": { "type": "boolean", "example": false } }
            ],
            "requestBody": {
              "content": {
                "application/json": {
                  "schema": {
                    "type": "object",
                    "required": ["dept"],
                    "properties": {
                      "dept": { "type": "object", "properties": { "id": { "type": "integer", "example": 101 } } },
                      "channel": { "type": "string", "example": "WEB", "description": "下单渠道" }
                    }
                  }
                }
              }
            },
            "responses": {
              "200": {
                "description": "ok",
                "content": {
                  "application/json": {
                    "schema": {
                      "type": "object",
                      "properties": {
                        "code": { "type": "integer", "example": 0 },
                        "data": { "type": "object", "properties": { "orderId": { "type": "string", "example": "ORD-9001" } } }
                      }
                    }
                  }
                }
              }
            }
          }
        },
        "/api/v1/orders/{orderId}/cancel": {
          "post": {
            "summary": "取消订单",
            "responses": { "200": { "description": "ok" } }
          }
        }
      }
    }"#;

    let imported = import_openapi(incoming_oas, &ImportOptions::default()).unwrap();
    let report = merge_into_existing_markdown(SAMPLE_API_MD, &imported.document);

    assert_eq!(
        report.updated_endpoints,
        vec!["POST /api/v1/orders/{orderId}".to_owned()]
    );
    assert_eq!(
        report.added_endpoints,
        vec!["POST /api/v1/orders/{orderId}/cancel".to_owned()]
    );
    assert_eq!(
        report.preserved_manual_endpoints,
        vec!["GET /api/v1/orders/{{created_id}}".to_owned()]
    );

    let merged_doc = parse_document(&report.merged_markdown);
    assert_eq!(merged_doc.endpoints.len(), 3);
    let ep1 = &merged_doc.endpoints[0];
    // 保留手写描述、手写字段说明与 `# @capture`
    assert_eq!(ep1.description, "创建一笔新订单并返回订单编号。");
    assert_eq!(ep1.request.as_ref().unwrap().captures.len(), 2);
    let dept_row = ep1
        .request_params
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|r| r.name == "dept.id")
        .unwrap();
    assert_eq!(dept_row.description, "科室 ID");
    // 新字段已合并进来
    assert!(
        ep1.request_params
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.name == "channel" && r.description == "下单渠道")
    );

    // 验证追加新接口补丁
    let append_edit = patch_append_endpoint(SAMPLE_API_MD, &merged_doc.endpoints[2]);
    let appended = apply_edits(SAMPLE_API_MD, &[append_edit]).unwrap();
    assert_eq!(parse_document(&appended).endpoints.len(), 3);
}

#[test]
fn handles_disabled_param_toggle_and_roundtrip() {
    let doc = parse_document(SAMPLE_API_MD);
    let ep1 = &doc.endpoints[0];
    let mut table = ep1.request_params.clone().unwrap();
    let req = ep1.request.clone().unwrap();

    // 禁用 dryRun (query)、tenantId (header) 与 items[].qty (body)
    table.rows[0].enabled = false;
    table.rows[1].enabled = false;
    table.rows[5].enabled = false;

    let synced_req = sync_request_params_to_http(&table, &req);
    assert!(!synced_req.url.contains("dryRun"));
    assert!(!synced_req.headers.iter().any(|(k, _)| k == "tenantId"));
    let body_json = JsonValue::parse(&synced_req.body).unwrap();
    assert!(body_json.get_by_path("items[0].qty").is_none());
    assert_eq!(
        body_json.get_by_path("items[0].code"),
        Some(&JsonValue::String("ITEM_A".to_owned()))
    );

    // 写回 Markdown 后重新解析，禁用状态（`~` 前缀）保持往返一致
    let edits = patch_request_sync_both(SAMPLE_API_MD, ep1, &table, &synced_req);
    let patched = apply_edits(SAMPLE_API_MD, &edits).unwrap();
    let reparsed = parse_document(&patched);
    let reparsed_table = reparsed.endpoints[0].request_params.as_ref().unwrap();
    assert!(!reparsed_table.rows[0].enabled);
    assert_eq!(reparsed_table.rows[0].name, "tenantId");
    assert!(!reparsed_table.rows[1].enabled);
    assert!(!reparsed_table.rows[5].enabled);
}

#[test]
fn parses_grouped_headings_and_infers_missing_locations_with_json_response() {
    let grouped_md = r#"---
type: api
base_url: https://his.local
---

# 医嘱接口规范

## 一、检查检验模块

本模块包含检查与检验相关接口。

### 1.1 查询检查医嘱

按患者就诊号查询检查医嘱。

#### 请求参数

| 字段 | 必填 | 示例值 | 说明 |
| --- | --- | --- | --- |
| `deptId` | 是 | D01 | 科室编码 |
| `page` | 否 | 1 | 页码 |
| `APPID` | 是 | APP_01 | 应用编码 |
| `visitId` | 是 | V1001 | 就诊号 |

#### 请求示例

```http
POST {{base_url}}/orders/{deptId}?page=1
APPID: APP_01
Content-Type: application/json

{
  "visitId": "V1001"
}
```

#### 响应示例

```json
{
  "code": 0,
  "items": [
    { "orderNo": "O001", "name": "血常规" }
  ]
}
```
"#;

    let doc = parse_document(grouped_md);
    // H2 分组标题不应被误当成空接口
    assert_eq!(doc.endpoints.len(), 1);
    let ep = &doc.endpoints[0];
    assert_eq!(ep.name, "1.1 查询检查医嘱");
    assert_eq!(ep.heading_level, 3);

    // 缺少「位置」列时应自动从请求块推断 Path / Query / Header / Body
    let req_table = ep.request_params.as_ref().unwrap();
    assert_eq!(req_table.rows[0].location, ParamLocation::Path);
    assert_eq!(req_table.rows[1].location, ParamLocation::Query);
    assert_eq!(req_table.rows[2].location, ParamLocation::Header);
    assert_eq!(req_table.rows[3].location, ParamLocation::Body);

    // 纯 `json` 响应示例也能解析并同步出响应参数表
    let resp_ex = ep.response_example.as_ref().unwrap();
    assert_eq!(resp_ex.language, "json");
    let (resp_table, _) = winc_api::sync_response_example_to_params(resp_ex, None).unwrap();
    assert!(resp_table.rows.iter().any(|r| r.name == "items[].orderNo"));
}

#[test]
fn multi_format_body_detection_switching_and_bidirectional_sync() {
    let doc = parse_document(SAMPLE_API_MD);
    let ep1 = &doc.endpoints[0];
    let mut req = ep1.request.clone().unwrap();

    // 1. 初始为 JSON
    assert_eq!(detect_body_format(&req), BodyFormat::Json);

    // 2. JSON → FormUrlEncoded：平铺字段并切换 Content-Type
    set_body_format(&mut req, BodyFormat::FormUrlEncoded);
    assert_eq!(detect_body_format(&req), BodyFormat::FormUrlEncoded);
    assert!(req.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("content-type") && v == "application/x-www-form-urlencoded"
    }));
    assert!(req.body.contains("dept.id=101"));

    // Form 正向联动（参数表修改与禁用自动同步到 form 串）
    let mut form_table = sync_http_to_request_params(&req, ep1.request_params.as_ref(), false);
    let dept_row = form_table
        .rows
        .iter_mut()
        .find(|r| r.name == "dept.id")
        .unwrap();
    dept_row.example = "505".to_owned();
    let keep_row = form_table
        .rows
        .iter_mut()
        .find(|r| r.name == "dept.keepExtra")
        .unwrap();
    keep_row.enabled = false;
    let synced_form = sync_request_params_to_http(&form_table, &req);
    assert!(synced_form.body.contains("dept.id=505"));
    assert!(!synced_form.body.contains("dept.keepExtra"));

    // 3. FormUrlEncoded → Multipart：按行生成 `key=value`，支持 `@/path` 文件字段推断
    let mut mp_req = synced_form;
    set_body_format(&mut mp_req, BodyFormat::Multipart);
    assert_eq!(detect_body_format(&mp_req), BodyFormat::Multipart);
    assert!(
        mp_req
            .headers
            .iter()
            .any(|(k, v)| { k.eq_ignore_ascii_case("content-type") && v == "multipart/form-data" })
    );
    mp_req.body.push_str("\navatar=@/tmp/avatar.png");
    let mp_pairs = parse_multipart_pairs(&mp_req.body);
    assert!(
        mp_pairs
            .iter()
            .any(|(k, v)| k == "avatar" && v == "@/tmp/avatar.png")
    );

    let mut mp_table = sync_http_to_request_params(&mp_req, Some(&form_table), false);
    let avatar_row = mp_table
        .rows
        .iter()
        .find(|r| r.name == "avatar")
        .expect("multipart 文件字段应自动同步到请求参数表");
    assert_eq!(avatar_row.param_type, "file");
    assert_eq!(avatar_row.example, "@/tmp/avatar.png");

    // Multipart 正向联动更新文件与普通字段
    mp_table
        .rows
        .iter_mut()
        .find(|r| r.name == "avatar")
        .unwrap()
        .example = "@/tmp/new.png".to_owned();
    let synced_mp = sync_request_params_to_http(&mp_table, &mp_req);
    assert!(synced_mp.body.contains("avatar=@/tmp/new.png"));
    assert!(synced_mp.body.contains("dept.id=505"));

    // 4. XML / Text 原始正文在联动 query/header 参数时不得被覆写为 JSON
    let mut xml_req = synced_mp;
    set_body_format(&mut xml_req, BodyFormat::Xml);
    xml_req.body = "<order><id>1</id></order>".to_owned();
    assert_eq!(detect_body_format(&xml_req), BodyFormat::Xml);
    let synced_xml = sync_request_params_to_http(&mp_table, &xml_req);
    assert_eq!(synced_xml.body, "<order><id>1</id></order>");

    let mut text_req = synced_xml;
    set_body_format(&mut text_req, BodyFormat::Text);
    text_req.body = "hello plain text".to_owned();
    assert_eq!(detect_body_format(&text_req), BodyFormat::Text);
    let synced_text = sync_request_params_to_http(&mp_table, &text_req);
    assert_eq!(synced_text.body, "hello plain text");

    // 5. 切回 None：清空正文并移除 Content-Type
    let mut none_req = synced_text;
    set_body_format(&mut none_req, BodyFormat::None);
    assert_eq!(detect_body_format(&none_req), BodyFormat::None);
    assert!(none_req.body.is_empty());
    assert!(
        !none_req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    );

    // 6. 回归测试：空请求从 无 → JSON → Form → Multipart → XML → Text 往返切换时，
    // 不得残留 `{\n  \n}` 或产生 `}=` 垃圾键值
    let mut empty_req = none_req;
    set_body_format(&mut empty_req, BodyFormat::Json);
    assert_eq!(detect_body_format(&empty_req), BodyFormat::Json);
    set_body_format(&mut empty_req, BodyFormat::FormUrlEncoded);
    assert_eq!(detect_body_format(&empty_req), BodyFormat::FormUrlEncoded);
    assert!(
        empty_req.body.is_empty(),
        "空 JSON 切 Form 不应残留: {:?}",
        empty_req.body
    );
    set_body_format(&mut empty_req, BodyFormat::Multipart);
    assert_eq!(detect_body_format(&empty_req), BodyFormat::Multipart);
    assert!(empty_req.body.is_empty());
    set_body_format(&mut empty_req, BodyFormat::Xml);
    assert_eq!(detect_body_format(&empty_req), BodyFormat::Xml);
    set_body_format(&mut empty_req, BodyFormat::Text);
    assert_eq!(detect_body_format(&empty_req), BodyFormat::Text);
    assert!(empty_req.body.is_empty());

    // 7. Form 中文/空格/&/=/+ 文档可读往返 + 发送阶段自动 RFC 百分号编码
    let pairs = vec![
        ("name".to_owned(), "张三".to_owned()),
        ("expr".to_owned(), "a+b & c=1".to_owned()),
        ("token".to_owned(), "{{tok}}".to_owned()),
    ];
    let doc_form = winc_api::format_form_pairs(&pairs);
    assert!(doc_form.contains("name=张三"));
    assert_eq!(winc_api::parse_form_pairs(&doc_form), pairs);

    let mut env = EnvStore::default();
    env.apply_captures(vec![("tok".to_owned(), "x y&z".to_owned())]);
    let mut form_req = empty_req;
    set_body_format(&mut form_req, BodyFormat::FormUrlEncoded);
    form_req.body = doc_form;
    let resolved = winc_api::env::resolve_http_block(&form_req, &[], None, &env);
    assert_eq!(
        resolved.body,
        "name=%E5%BC%A0%E4%B8%89&expr=a%2Bb%20%26%20c%3D1&token=x%20y%26z"
    );

    // 8. 二进制响应检测与体积格式化
    let png_resp = LiveResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![("Content-Type".to_owned(), "image/png".to_owned())],
        body: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01],
        elapsed_ms: 15,
    };
    assert!(png_resp.is_binary());
    assert_eq!(png_resp.formatted_size(), "10 B");

    let svg_resp = LiveResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![(
            "Content-Type".to_owned(),
            "image/svg+xml; charset=utf-8".to_owned(),
        )],
        body: b"<svg></svg>".to_vec(),
        elapsed_ms: 8,
    };
    assert!(!svg_resp.is_binary());

    let big_resp = LiveResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![("Content-Type".to_owned(), "application/pdf".to_owned())],
        body: vec![b'%'; 2048],
        elapsed_ms: 20,
    };
    assert!(big_resp.is_binary());
    assert_eq!(big_resp.formatted_size(), "2.0 KB");
}
