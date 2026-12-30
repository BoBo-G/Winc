//! 请求期间的输入顺序、剪贴板应答与隐藏画布的请求撤销。

use super::*;
use winc_keymap::Action;
use winit::event::MouseButton;
use winit::keyboard::{Key, NamedKey};

const PLUGIN: &str = "acme.a";
const NODE: &str =
    r#"{"type":"canvas","id":"model","version":1,"formats":["rgbaBase64"],"edit":true}"#;
const FRAME_RESULT: &str = r#""result":{"width":1,"height":1,"data":"AAAA/w=="}"#;
const CUT_RESULT: &str = r#""result":{"width":1,"height":1,"data":"AAAA/w==","clipboard":"new"}"#;

fn page() -> (App, DocumentId) {
    let mut app = App::for_test(Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    app.code_fake_start(PLUGIN, "test");
    app.code_fake_file_page(PLUGIN, "list", &[]);
    let (doc, _) = app.open_plugin_page(PLUGIN, "list", "model").unwrap();
    let body = format!(r#"{{"method":"winc/render","params":{{"page":"list","nodes":[{NODE}]}}}}"#);
    app.code_message(PLUGIN, &body);
    app.code_fake_sent(PLUGIN);
    (app, doc)
}

fn show(app: &mut App, doc: DocumentId) {
    let spec = declaration(&Json::parse(NODE).unwrap()).unwrap();
    let area = Rect::new(10., 20., 40., 30.);
    app.paint_canvas(doc, &"model".into(), &spec, (area, area, 2.), |_| {});
    app.finish_document_frame();
}

fn editing() -> (App, DocumentId) {
    let (mut app, doc) = page();
    show(&mut app, doc);
    let view = app.views().unwrap().canvases[0].view;
    app.pointer.mouse = (15., 25.);
    app.canvas_down(view, MouseButton::Left, 1);
    assert!(app.canvas_up(MouseButton::Left));
    app.set_clipboard("old".into(), false);
    (app, doc)
}

/// 运行一次调度并返回发出的消息。
fn sent_at(app: &mut App, now: Instant) -> Vec<Json> {
    app.document_tick(now);
    (app.code_fake_sent(PLUGIN).iter())
        .map(|body| Json::parse(body).unwrap())
        .collect()
}

fn sent(app: &mut App) -> Vec<Json> {
    sent_at(app, Instant::now())
}

fn is_frame(m: &Json) -> bool {
    m.get("method").and_then(Json::as_str) == Some("winc/canvasFrame")
}

fn frame(app: &mut App) -> Json {
    sent(app).into_iter().find(is_frame).unwrap()
}

fn events(frame: &Json) -> &[Json] {
    frame
        .get("params")
        .unwrap()
        .get("events")
        .unwrap()
        .as_array()
        .unwrap()
}

fn reply(app: &mut App, request: &Json, response: &str) {
    let id = request.get("id").unwrap().as_number().unwrap();
    let body = format!(r#"{{"jsonrpc":"2.0","id":{id},{response}}}"#);
    assert!(app.view_reply(PLUGIN, id as u64, Some(body.into())));
    let views = app.views().unwrap();
    let done = views.rx.recv_timeout(Duration::from_secs(5)).unwrap();
    views.tx.send(done).unwrap();
}

#[test]
fn input_during_a_request_is_merged_without_losing_presses() {
    let (mut app, doc) = page();
    show(&mut app, doc);
    let first = sent(&mut app).remove(0);
    let size = |key| first.get("params").unwrap().get(key).unwrap().as_number();
    assert_eq!((size("width"), size("height")), (Some(80.), Some(60.)));

    let view = app.views().unwrap().canvases[0].view;
    app.pointer.mouse = (15., 25.);
    app.canvas_down(view, MouseButton::Left, 1);
    for x in [20., 90.] {
        app.pointer.mouse.0 = x;
        app.canvas_drag();
    }
    assert!(app.canvas_up(MouseButton::Left));
    app.canvas_scroll(view, (1., 2.));
    app.canvas_scroll(view, (3., 4.));
    app.canvas_zoom(view, 2.);
    app.canvas_zoom(view, 1.5);
    assert!(app.canvas_key(doc, &Key::Named(NamedKey::ArrowLeft)));
    assert!(!app.canvas_key(doc, &Key::Named(NamedKey::Tab)));
    assert!(!sent(&mut app).iter().any(is_frame));

    reply(&mut app, &first, FRAME_RESULT);
    let next = frame(&mut app);
    let expected = r#"[
        {"type":"down","button":"left","buttons":["left"],"clicks":1,"modifiers":[],"x":5,"y":5},
        {"type":"move","buttons":["left"],"modifiers":[],"x":80,"y":5},
        {"type":"up","button":"left","buttons":[],"modifiers":[],"x":80,"y":5},
        {"type":"wheel","dx":4,"dy":6,"modifiers":[],"x":80,"y":5},
        {"type":"pinch","factor":3,"modifiers":[],"x":80,"y":5},
        {"type":"key","key":"ArrowLeft","modifiers":[]}
    ]"#;
    assert_eq!(
        events(&next),
        Json::parse(expected).unwrap().as_array().unwrap()
    );
}

/// 剪切请求发出前和在途时的粘贴都要等应答，不能把旧剪贴板交给插件。
#[test]
fn paste_waits_for_the_cut_result_and_never_uses_stale_text() {
    let (mut app, _) = editing();
    assert!(app.run_action(Action::Cut));
    assert!(app.run_action(Action::Paste));
    let cut = frame(&mut app);
    assert_eq!(
        events(&cut)
            .last()
            .unwrap()
            .get("command")
            .and_then(Json::as_str),
        Some("cut")
    );
    assert!(app.run_action(Action::Paste));
    app.set_clipboard("later".into(), false);
    reply(&mut app, &cut, CUT_RESULT);
    let paste = frame(&mut app);
    assert_eq!(app.clipboard_text().as_deref(), Some("later"));
    assert_eq!(events(&paste).len(), 2);
    assert!(
        events(&paste)
            .iter()
            .all(|event| event.get("text").and_then(Json::as_str) == Some("new"))
    );

    reply(&mut app, &paste, FRAME_RESULT);
    assert!(app.run_action(Action::Copy));
    let copy = frame(&mut app);
    assert!(app.run_action(Action::Paste));
    reply(&mut app, &copy, r#""result":{"unchanged":true}"#);
    assert!(app.run_action(Action::Undo));
    let next = frame(&mut app);
    assert_eq!(events(&next).len(), 1);
    assert_eq!(
        events(&next)[0].get("command").and_then(Json::as_str),
        Some("undo")
    );
}

#[test]
fn a_hidden_canvas_cancels_its_request_and_asks_for_nothing() {
    let (mut app, doc) = page();
    show(&mut app, doc);
    let view = app.views().unwrap().canvases[0].view;
    app.set_canvas_gesture(Some((doc, view, false)));
    assert_eq!(sent(&mut app).len(), 1);
    app.finish_document_frame();
    // 隐藏画布时同步清掉锁存的滚轮手势，避免后续惯性滚动被已隐藏画布吞掉。
    assert_eq!(app.canvas_gesture(), None);
    let cancelled = sent(&mut app);
    assert_eq!(cancelled.len(), 1);
    let method = cancelled[0].get("method").unwrap().as_str();
    assert_eq!(method, Some("$/cancelRequest"));
    app.redraw_canvas(PLUGIN, "list", None, "model");
    assert!(sent(&mut app).is_empty());
    show(&mut app, doc);
    assert_eq!(sent(&mut app).len(), 1);
}

/// 请求途中排满后续输入，忙碌重试仍须先交付剪切，未能排队的复制不能抢走剪贴板。
#[test]
fn busy_retry_preserves_cut_before_a_full_frame_of_input() {
    let (mut app, doc) = editing();
    assert!(app.run_action(Action::Cut));
    let cut = frame(&mut app);
    assert!(app.run_action(Action::Paste));
    for _ in 1..input::EVENTS {
        assert!(app.canvas_key(doc, &Key::Named(NamedKey::ArrowRight)));
    }
    assert!(app.run_action(Action::Copy));
    let busy = format!(r#""error":{{"code":{},"message":"busy"}}"#, host::BUSY);
    reply(&mut app, &cut, &busy);
    app.document_tick(Instant::now());
    let retry = sent_at(&mut app, Instant::now() + Duration::from_secs(1))
        .into_iter()
        .find(is_frame)
        .unwrap();
    assert_eq!(events(&retry), events(&cut));
    reply(&mut app, &retry, CUT_RESULT);
    let paste = frame(&mut app);
    assert_eq!(events(&paste).len(), input::EVENTS);
    assert_eq!(
        events(&paste)[0].get("text").and_then(Json::as_str),
        Some("new")
    );
    assert_eq!(app.clipboard_text().as_deref(), Some("new"));
}
