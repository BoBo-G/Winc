//! 原生 CPUI Markdown 接口调试视图端到端测试：绘制、参数表全自动双向联动、多请求体格式切换、
//! 无损回写、2xx 响应自动同步文档、对比变更、模式切换与 Bruno/OpenAPI 导入。

use std::time::Duration;

use winc_api::BodyFormat;
use winc_editor::PreviewMode;
use winc_editor::http::Response as HttpResponse;

use super::*;
use crate::app::api::{ApiHit, ApiHttpContext, ApiRequestTab, ApiResponseTab};

const API_SAMPLE: &str = r#"---
type: api
title: 订单接口
base_url: https://api.example.com
---

# 订单接口

> 手写前置说明，必须无损保留。

## 1. 创建订单

创建新订单。

### 请求参数

| 参数 | 位置 | 类型 | 必填 | 示例值 | 说明 |
| --- | --- | --- | --- | --- | --- |
| `dept.id` | body | integer | 是 | 101 | 科室编号 |
| `dryRun` | query | boolean | 否 | false | 演练模式 |

### 请求示例

```http
# @capture order_id = $.data.orderId
POST {{base_url}}/api/v1/orders?dryRun=false
Content-Type: application/json

{
  "dept": {
    "id": 101
  }
}
```

### 响应参数

| 参数 | 类型 | 必含 | 示例值 | 说明 |
| --- | --- | --- | --- | --- |
| `code` | integer | 是 | 0 | 业务状态码 |
| `data` | object | 是 |  | 返回载荷 |
| `data.orderId` | string | 是 | ORD-1 | 订单主键 |

### 响应示例

```http
HTTP/1.1 200 OK
Content-Type: application/json

{
  "code": 0,
  "data": {
    "orderId": "ORD-1"
  }
}
```
"#;

#[test]
fn api_debug_view_paints_syncs_params_responses_and_switches_modes() {
    let dir = sample_folder("api-debug-e2e");
    let path = dir.join("orders.md");
    std::fs::write(&path, API_SAMPLE).unwrap();

    let mut app = app_with(&path, false);
    paint(&mut app);
    app.set_preview_mode(PreviewMode::Preview);
    paint(&mut app);

    // 1. 强触发 `type: api` 自动进入原生 API 调试视图（默认落在「请求体」，无多余接口列表）
    assert!(app.api_view_active());
    assert_eq!(app.api.req_tab, ApiRequestTab::Body);
    assert!(app.api.area.w > 0.0 && app.api.area.h > 0.0);
    let send_rect = app
        .hits
        .api
        .iter()
        .find_map(|(r, h)| (*h == ApiHit::SendRequest).then_some(*r))
        .expect("应存在发送按钮命中区域");
    assert_eq!(
        app.hover_at(send_rect.x + 4.0, send_rect.y + 4.0),
        crate::app::Hover::Api(ApiHit::SendRequest)
    );
    assert!(
        !app.hits
            .api
            .iter()
            .any(|(_, h)| matches!(h, ApiHit::Endpoint(_)))
    );

    // 2. 直接编辑请求体 JSON 中的 `dept.id` 为 `202`，验证语法合法性缓存与自动无损同步回 Markdown 请求参数表
    app.click_api_hit(ApiHit::BodyField, 0.0, 0.0);
    assert_eq!(app.focus, Focus::ApiField);
    // 非法 JSON 中间态标记 `body_json_valid == false` 且正常绘制不崩溃
    app.edit_field(|f| {
        f.set_text("{\"dept\": {\"id\": ");
        true
    });
    assert!(!app.api.body_json_valid);
    paint(&mut app);

    app.edit_field(|f| {
        f.set_text("{\n  \"dept\": {\n    \"id\": 202\n  }\n}");
        true
    });
    assert!(app.api.body_json_valid);
    paint(&mut app);

    let after_edit = doc_text(&app);
    assert!(after_edit.contains("> 手写前置说明，必须无损保留。"));
    assert!(after_edit.contains("| `dept.id` | body | integer | 是 | 202 | 科室编号 |"));
    assert!(after_edit.contains("\"id\": 202"));

    // 切到请求头、解析预览、请求体子标签均能正常绘制不崩溃
    for tab in [
        ApiRequestTab::Headers,
        ApiRequestTab::Preview,
        ApiRequestTab::Body,
    ] {
        app.click_api_hit(ApiHit::ReqTab(tab), 0.0, 0.0);
        paint(&mut app);
    }

    // 3. 模拟收到 200 实测 HTTP 响应：验证 `# @capture` 捕获与自动无损同步文档（无需点击同步按钮）
    let doc_id = app.editor.active().unwrap().id;
    let captures = app
        .api_selected_endpoint()
        .unwrap()
        .request
        .as_ref()
        .unwrap()
        .captures
        .clone();
    let ep_id = app.api_selected_endpoint().unwrap().id.clone();
    let resp = HttpResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: br#"{"code":0,"data":{"orderId":"ORD-999","extra":"new_val"}}"#.to_vec(),
        elapsed: Duration::from_millis(38),
    };
    app.on_api_http_done(
        doc_id,
        "POST orders",
        ApiHttpContext {
            endpoint_id: Some(ep_id.clone()),
            captures: captures.clone(),
            open_split_tab: false,
        },
        Ok(resp),
    );
    assert_eq!(
        app.api_env_store().get("order_id", &[]),
        Some("ORD-999".to_owned())
    );
    paint(&mut app);

    // 2xx 响应已自动同步回 Markdown：`data.orderId` 手写说明「订单主键」保留且自动追加 `data.extra`
    let after_resp = doc_text(&app);
    assert!(after_resp.contains("| `data.orderId` | string | 是 | ORD-999 | 订单主键 |"));
    assert!(after_resp.contains("| `data.extra` | string | 是 | new_val |"));

    // 切换响应子标签并绘制；同时验证只读响应正文支持点击聚焦划选且不会破坏文本
    for tab in [
        ApiResponseTab::Headers,
        ApiResponseTab::Params,
        ApiResponseTab::Body,
    ] {
        app.click_api_hit(ApiHit::RespTab(tab), 0.0, 0.0);
        paint(&mut app);
    }
    assert!(app.api.resp_body_use_field);
    app.click_api_hit(ApiHit::RespBodyField, 0.0, 0.0);
    assert!(app.api_editing_readonly());
    app.blur_api_field();

    // 验证上下分屏分隔线拖动生效
    let mid_y = app.api.split_area.y + app.api.split_area.h * 0.65;
    app.drag_api_split(mid_y);
    assert!(app.api.split_ratio.is_some_and(|r| r > 0.60));
    paint(&mut app);

    // 验证「+ 添加请求头」创建空白草稿行，未输入直接失焦不污染 `.md`
    let before_hdr = doc_text(&app);
    app.click_api_hit(ApiHit::ReqTab(ApiRequestTab::Headers), 0.0, 0.0);
    paint(&mut app);
    app.click_api_hit(ApiHit::HeaderAdd, 0.0, 0.0);
    assert!(app.api.pending_header.is_some());
    paint(&mut app);
    app.blur_api_field();
    assert!(app.api.pending_header.is_none());
    assert_eq!(doc_text(&app), before_hdr);

    // 对比变更仍可对比同步前基线（ORD-1）与本次实测（ORD-999）并打开原生 Diff 标签
    let tabs_before_diff = app.editor.documents.len();
    app.click_api_hit(ApiHit::CompareExpectedResponse, 0.0, 0.0);
    paint(&mut app);
    assert_eq!(app.editor.documents.len(), tabs_before_diff + 1);
    app.close_tab(tabs_before_diff);
    paint(&mut app);

    // 非 2xx 失败响应不会覆盖文档中已记录的 200 OK 响应
    let err_resp = HttpResponse {
        status_line: "HTTP/1.1 500 Internal Server Error".to_owned(),
        status: 500,
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: br#"{"error":"boom"}"#.to_vec(),
        elapsed: Duration::from_millis(12),
    };
    app.on_api_http_done(
        doc_id,
        "POST orders",
        ApiHttpContext {
            endpoint_id: Some(ep_id.clone()),
            captures: captures.clone(),
            open_split_tab: false,
        },
        Ok(err_resp),
    );
    paint(&mut app);
    let after_err = doc_text(&app);
    assert!(after_err.contains("HTTP/1.1 200 OK"));
    assert!(!after_err.contains("\"error\": \"boom\""));

    // 二进制 200 响应（如图片/Excel/PDF）：安全提示，不按 UTF-8 解码也不覆盖文档响应示例
    let bin_resp = HttpResponse {
        status_line: "HTTP/1.1 200 OK".to_owned(),
        status: 200,
        headers: vec![("Content-Type".to_owned(), "image/png".to_owned())],
        body: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF],
        elapsed: Duration::from_millis(20),
    };
    app.on_api_http_done(
        doc_id,
        "POST orders",
        ApiHttpContext {
            endpoint_id: Some(ep_id),
            captures,
            open_split_tab: false,
        },
        Ok(bin_resp),
    );
    paint(&mut app);
    assert!(
        app.api
            .resp_body_cache
            .as_ref()
            .is_some_and(|c| c.is_binary && c.binary_summary.contains("image/png"))
    );
    assert!(doc_text(&app).contains("\"orderId\": \"ORD-999\""));

    // 按需路径参数条：普通 URL 无占位符时不出现；含 `{orderId}` 时出现并实时同步文档
    assert!(app.active_path_params().is_empty());
    assert!(
        !app.hits
            .api
            .iter()
            .any(|(_, h)| matches!(h, ApiHit::PathParam(_)))
    );
    app.click_api_hit(ApiHit::UrlField, 0.0, 0.0);
    app.edit_field(|f| {
        f.set_text("{{base_url}}/api/v1/orders/{orderId}?dryRun=false");
        true
    });
    paint(&mut app);
    assert_eq!(app.active_path_params().len(), 1);
    assert!(
        app.hits
            .api
            .iter()
            .any(|(_, h)| *h == ApiHit::PathParam(0))
    );
    app.click_api_hit(ApiHit::PathParam(0), 0.0, 0.0);
    app.edit_field(|f| {
        f.set_text("ORD-777");
        true
    });
    paint(&mut app);
    assert!(doc_text(&app).contains("| `orderId` | path | string | 是 | ORD-777 |"));

    // 4. 通过命令切回「文档」预览与「源码」模式
    app.toggle_api_debug_view();
    paint(&mut app);
    assert!(!app.api_view_active());

    app.enter_api_debug_view();
    paint(&mut app);
    assert!(app.api_view_active());

    app.choose_preview_mode(PreviewMode::Source);
    paint(&mut app);
    assert_eq!(
        app.editor.active().unwrap().preview_mode(),
        PreviewMode::Source
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn api_debug_view_switches_body_formats_and_auto_syncs_form_and_multipart() {
    let dir = sample_folder("api-body-formats");
    let path = dir.join("upload.md");
    std::fs::write(&path, API_SAMPLE).unwrap();

    let mut app = app_with(&path, false);
    app.set_preview_mode(PreviewMode::Preview);
    paint(&mut app);

    // 切换到「请求体」子标签，依次切换所有请求体格式并验证内容与自动联动
    app.click_api_hit(ApiHit::ReqTab(ApiRequestTab::Body), 0.0, 0.0);
    paint(&mut app);

    // 1. 切换为 Form (`application/x-www-form-urlencoded`)，验证键值表格自动带入已有字段
    app.click_api_hit(ApiHit::BodyFormat(BodyFormat::FormUrlEncoded), 0.0, 0.0);
    paint(&mut app);
    let form_md = doc_text(&app);
    assert!(form_md.contains("Content-Type: application/x-www-form-urlencoded"));
    assert!(form_md.contains("dept.id=101"));

    // 2. 切换为 Multipart，通过表格单元格修改第 0 行并新增文件上传行，自动同步到请求参数表
    app.click_api_hit(ApiHit::BodyFormat(BodyFormat::Multipart), 0.0, 0.0);
    paint(&mut app);
    app.click_api_hit(ApiHit::FormValue(0), 0.0, 0.0);
    app.edit_field(|f| {
        f.set_text("303");
        true
    });
    app.click_api_hit(ApiHit::FormAdd, 0.0, 0.0);
    app.edit_field(|f| {
        f.set_text("avatar");
        true
    });
    app.set_api_multipart_file(1, std::path::Path::new("/tmp/a.png"));
    paint(&mut app);
    let mp_md = doc_text(&app);
    assert!(mp_md.contains("Content-Type: multipart/form-data"));
    assert!(mp_md.contains("| `avatar` | body | file | 是 | @/tmp/a.png |"));
    assert!(mp_md.contains("| `dept.id` | body | integer | 是 | 303 | 科室编号 |"));

    // 3. 切回无，再连续切换 无 → JSON → Form → Multipart，验证不会出现 `}=` 等空模板残留
    for fmt in [
        BodyFormat::Xml,
        BodyFormat::Text,
        BodyFormat::None,
        BodyFormat::Json,
        BodyFormat::FormUrlEncoded,
        BodyFormat::Multipart,
        BodyFormat::None,
    ] {
        app.click_api_hit(ApiHit::BodyFormat(fmt), 0.0, 0.0);
        paint(&mut app);
        if matches!(fmt, BodyFormat::FormUrlEncoded | BodyFormat::Multipart) {
            assert!(app.active_form_pairs().is_empty());
        }
    }
    let req = app
        .api_selected_endpoint()
        .unwrap()
        .request
        .as_ref()
        .unwrap();
    assert!(req.body.is_empty());
    assert!(
        !req.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn imports_bruno_file_extracts_secret_and_opens_api_debug_view() {
    let dir = sample_folder("api-import-e2e");
    let bru_path = dir.join("create.bru");
    std::fs::write(
        &bru_path,
        r#"meta {
  name: 创建订单
  type: http
  seq: 1
}

post {
  url: https://gw.example.com/v1/orders
  body: json
}

headers {
  Authorization: Bearer demo-secret-token-value-12345
  Content-Type: application/json
}

body:json {
  {
    "visitId": "V001"
  }
}
"#,
    )
    .unwrap();

    let mut app = app_with(&bru_path, false);
    paint(&mut app);
    app.import_api_spec_from_path(&bru_path);
    paint(&mut app);

    assert!(app.api_view_active());
    let md_path = dir.join("create.api.md");
    let env_path = dir.join(".env");
    assert!(md_path.exists());
    assert!(env_path.exists());

    let md = std::fs::read_to_string(&md_path).unwrap();
    let env = std::fs::read_to_string(&env_path).unwrap();
    assert!(md.contains("Bearer {{token}}"));
    assert!(!md.contains("demo-secret-token-value-12345"));
    assert!(env.contains("token=demo-secret-token-value-12345"));

    let _ = std::fs::remove_dir_all(&dir);
}
