//! 页面更新、输入框替换和关闭时的编辑投递。

use super::*;
use crate::app::plugins::page_input::HitKind;
use crate::app::plugins::pages::PageState;

fn page_app(name: &str) -> (App, std::path::PathBuf) {
    let dir = sample_folder(name);
    let mut app = plugin_app(&dir, &dir.join("plugins"));
    app.open_plugin_page("acme.a", "main", "A").unwrap();
    app.code_fake_start("acme.a", "python3 main.py");
    (app, dir)
}

fn render_nodes(app: &mut App, nodes: Vec<Json>) {
    let params = Json::object([("page", text("main")), ("nodes", Json::Array(nodes))]);
    app.code_message("acme.a", &notification("winc/render", params));
}

fn update_node(app: &mut App, id: &str, replacement: Json) {
    let params = Json::object([
        ("page", text("main")),
        ("id", text(id)),
        ("node", replacement),
    ]);
    app.code_message("acme.a", &notification("winc/update", params));
}

fn sent_messages(app: &mut App) -> Vec<Json> {
    app.code_fake_sent("acme.a")
        .into_iter()
        .filter_map(|s| Json::parse(&s))
        .collect()
}

/// 容器滚到顶部后加载历史并移除首行，保留下一条消息的位置，回到底部后继续跟随。
#[test]
fn follow_end_keeps_the_first_retained_message_when_history_is_prepended() {
    let (mut app, dir) = page_app("plugin-page-history");
    let doc = app.editor.active().unwrap().id;
    let id: Arc<str> = "chat".into();
    let messages = |rows: std::ops::Range<usize>| {
        rows.map(|i| {
            let fields = [("id", text(&i.to_string())), ("text", text("message"))];
            node("text", &fields)
        })
    };
    let render = |app: &mut App, children, at_end: bool| {
        let chat = node(
            "box",
            &[
                ("id", text(&id)),
                ("anchor", text("end")),
                ("maxHeight", Json::Number(100.0)),
                ("children", Json::Array(children)),
            ],
        );
        render_nodes(app, vec![chat]);
        paint(app);
        let messages = sent_messages(app);
        let event = messages
            .iter()
            .find(|m| m.get("method").and_then(Json::as_str) == Some("winc/scrolled"))
            .unwrap();
        let params = event.get("params").unwrap();
        assert_eq!(params.get("nearEnd"), Some(&Json::Bool(true)));
        let inner = &params.get("containers").unwrap().as_array().unwrap()[0];
        assert_eq!(inner.get("id"), Some(&text(&id)));
        assert_eq!(inner.get("nearEnd"), Some(&Json::Bool(at_end)));
        assert_eq!(inner.get("atEnd"), Some(&Json::Bool(at_end)));
        let (revision, view, ..) = app.page_hit_stamp(doc);
        app.preview
            .pages
            .bars(doc, revision, view)
            .find(|b| b.end)
            .unwrap()
            .max
    };

    let old = render(&mut app, messages(10..30).collect(), true);
    app.plugin_page_mut(doc)
        .unwrap()
        .view
        .set_offset(&id, 0.0, old, true);
    let history = messages(0..10).chain(messages(11..30));
    let max = render(&mut app, history.collect(), false);
    let view = &mut app.plugin_page_mut(doc).unwrap().view;
    assert!((max - view.offset(&id, max, true) - old).abs() < 1.0);
    view.set_offset(&id, max, max, true);
    render(
        &mut app,
        messages(0..10).chain(messages(11..40)).collect(),
        true,
    );
    delete_for_test(&dir).unwrap();
}

/// 超出输入框数或节点数的替换保留原树及尚未送出的文字。
#[test]
fn page_update_rejects_truncated_children_atomically() {
    let (mut app, dir) = page_app("plugin-page-atomic");
    let doc = app.editor.active().unwrap().id;
    render_nodes(&mut app, vec![node("input", &[("id", text("old"))])]);
    let page = app.plugin_page_mut(doc).unwrap();
    page.inputs[0].field.set_text("local");
    page.inputs[0].changed = true;
    let PageState::Ready(before) = page.state.clone() else {
        panic!()
    };
    let fields = (0..65)
        .map(|i| node("input", &[("id", text(&i.to_string()))]))
        .collect();
    for children in [fields, vec![node("text", &[("text", text("line"))]); 4096]] {
        update_node(
            &mut app,
            "old",
            node("box", &[("children", Json::Array(children))]),
        );
        let page = app.plugin_page(doc).unwrap();
        let PageState::Ready(after) = &page.state else {
            panic!()
        };
        assert!(Arc::ptr_eq(&before, after));
        assert_eq!(page.inputs[0].field.text(), "local");
        assert!(page.inputs[0].changed);
    }
    delete_for_test(&dir).unwrap();
}

/// 关闭前按顺序发送最后的输入、合并后的取值和关闭事件，下一帧不再重复发送。
#[test]
fn page_close_delivers_pending_edits_once_in_order() {
    let (mut app, dir) = page_app("plugin-page-close");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node("input", &[("id", text("body"))]),
            node(
                "checkbox",
                &[("id", text("checked")), ("value", Json::Bool(false))],
            ),
        ],
    );
    paint(&mut app);
    app.code_fake_sent("acme.a");
    let toggle = app
        .hits
        .plugin_page
        .iter()
        .position(|(_, h)| h.kind == HitKind::Toggle)
        .unwrap();
    for _ in 0..3 {
        app.click_page_button(toggle);
    }
    let input = &mut app.plugin_page_mut(doc).unwrap().inputs[0];
    input.field.set_text("last");
    input.changed = true;
    app.forget_plugin_page(doc);
    let messages = sent_messages(&mut app);
    let methods: Vec<_> = messages
        .iter()
        .map(|m| m.get("method").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(methods, ["winc/input", "winc/change", "winc/pageClosed"]);
    assert_eq!(
        messages[0].get("params").unwrap().get("value"),
        Some(&text("last"))
    );
    assert_eq!(
        messages[1].get("params").unwrap().get("value"),
        Some(&Json::Bool(true))
    );
    app.flush_page_inputs();
    assert!(app.code_fake_sent("acme.a").is_empty());
    delete_for_test(&dir).unwrap();
}

/// 输入框与代码框沿用替换目标的标识，不得覆盖同名的兄弟输入框。
#[test]
fn replacement_inputs_cannot_take_a_siblings_edits() {
    let (mut app, dir) = page_app("plugin-page-inherited-input");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node("button", &[("id", text("a"))]),
            node("input", &[("id", text("b")), ("value", text("kept"))]),
        ],
    );
    for replacement in [
        node("input", &[("id", text("b")), ("value", text("first"))]),
        node(
            "code",
            &[
                ("id", text("b")),
                ("editable", Json::Bool(true)),
                ("text", text("second")),
            ],
        ),
    ] {
        update_node(&mut app, "a", replacement);
        let page = app.plugin_page(doc).unwrap();
        assert_eq!(page.inputs.len(), 2);
        assert_eq!(
            page.inputs
                .iter()
                .find(|f| f.id == "b")
                .unwrap()
                .field
                .text(),
            "kept"
        );
    }
    let page = app.plugin_page(doc).unwrap();
    let code = page.inputs.iter().find(|f| f.id == "a").unwrap();
    assert!(code.language.is_some());
    assert_eq!(code.field.text(), "second");
    delete_for_test(&dir).unwrap();
}

/// submit 为 enter 的多行输入框中回车提交、Shift+回车换行，输入法组字时回车不提交。
#[test]
fn enter_submits_a_multiline_input_unless_composing() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    let (mut app, dir) = page_app("plugin-page-enter-submit");
    let doc = app.editor.active().unwrap().id;
    let enter = Key::Named(NamedKey::Enter);
    let press = |app: &mut App, submit: Option<&str>, modifiers, composing: bool| {
        let mut fields = vec![("id", text("msg")), ("multiline", Json::Bool(true))];
        fields.extend(submit.map(|mode| ("submit", text(mode))));
        render_nodes(app, vec![node("input", &fields)]);
        paint(app);
        app.focus_page_field(doc, "msg".into());
        app.focused_page_field().unwrap().field.set_text("");
        app.code_fake_sent("acme.a");
        app.pointer.modifiers = modifiers;
        app.ime.field_preedit = if composing {
            "ni".into()
        } else {
            String::new()
        };
        assert!(app.page_field_key(&enter, false));
        let sent = app.code_fake_sent("acme.a");
        let submits = sent.iter().filter(|s| s.contains("winc/submit")).count();
        (
            submits,
            app.focused_page_field().unwrap().field.text().to_owned(),
        )
    };
    let (none, shift) = (ModifiersState::empty(), ModifiersState::SHIFT);
    assert_eq!(
        press(&mut app, Some("enter"), none, false),
        (1, String::new())
    );
    assert_eq!(
        press(&mut app, Some("enter"), shift, false),
        (0, "\n".into())
    );
    assert_eq!(
        press(&mut app, Some("enter"), none, true),
        (0, String::new())
    );
    assert_eq!(press(&mut app, None, none, false), (0, "\n".into()));
    for input in [
        node("input", &[("id", text("msg"))]),
        node(
            "code",
            &[
                ("id", text("msg")),
                ("editable", Json::Bool(true)),
                ("text", text("")),
            ],
        ),
    ] {
        render_nodes(&mut app, vec![input]);
        app.focus_page_field(doc, "msg".into());
        app.code_fake_sent("acme.a");
        let before = app.focused_page_field().unwrap().field.snapshot();
        app.ime.field_preedit = "ni".into();
        assert!(app.page_field_key(&enter, false));
        assert_eq!(
            app.focused_page_field().unwrap().field.text(),
            before.as_str()
        );
        assert!(
            !app.code_fake_sent("acme.a")
                .iter()
                .any(|s| s.contains("winc/submit"))
        );
        app.ime.field_preedit.clear();
    }
    delete_for_test(&dir).unwrap();
}

/// 声明的按键发给插件而不执行默认动作，未声明的按键不变，组字时从不捕获，声明的回车优先于
/// 回车提交。
#[test]
fn declared_input_keys_go_to_the_plugin() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    let (mut app, dir) = page_app("plugin-page-input-keys");
    let doc = app.editor.active().unwrap().id;
    let input = |keys: &[&str]| {
        let keys = keys.iter().map(|k| text(k)).collect();
        node(
            "input",
            &[
                ("id", text("msg")),
                ("multiline", Json::Bool(true)),
                ("submit", text("enter")),
                ("keys", Json::Array(keys)),
            ],
        )
    };
    render_nodes(&mut app, vec![input(&["up", "enter", "shift+tab"])]);
    paint(&mut app);
    app.focus_page_field(doc, "msg".into());
    let field = &mut app.focused_page_field().unwrap().field;
    field.set_text("one\ntwo");
    field.set_caret(7, false);
    let press = |app: &mut App, key: NamedKey, shift: bool, composing: bool| {
        app.code_fake_sent("acme.a");
        app.pointer.modifiers = if shift {
            ModifiersState::SHIFT
        } else {
            ModifiersState::empty()
        };
        app.ime.field_preedit = if composing {
            "ni".into()
        } else {
            String::new()
        };
        assert!(
            app.page_field_key(&Key::Named(key), false) || composing || key == NamedKey::ArrowDown
        );
        sent_messages(app)
            .into_iter()
            .inspect(|m| assert_ne!(m.get("method"), Some(&text("winc/submit"))))
            .filter(|m| m.get("method").and_then(Json::as_str) == Some("winc/key"))
            .filter_map(|m| m.get("params")?.get("key")?.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(press(&mut app, NamedKey::ArrowUp, false, false), ["up"]);
    assert_eq!(press(&mut app, NamedKey::Enter, false, false), ["enter"]);
    assert_eq!(press(&mut app, NamedKey::Tab, true, false), ["shift+tab"]);
    assert!(press(&mut app, NamedKey::ArrowUp, false, true).is_empty());
    assert!(press(&mut app, NamedKey::ArrowDown, false, false).is_empty());
    assert!(press(&mut app, NamedKey::Enter, true, false).is_empty());
    assert_eq!(app.focused_page_field().unwrap().field.text(), "one\ntwo\n");
    delete_for_test(&dir).unwrap();
}

/// 声明接收图片的输入框收到剪贴板中的图片，发给插件的是 base64，不插入文字，超过上限的图片
/// 被拒绝。
#[test]
fn pasting_an_image_into_an_accepting_input_sends_it_to_the_plugin() {
    let (mut app, dir) = page_app("plugin-page-paste-image");
    let doc = app.editor.active().unwrap().id;
    render_nodes(
        &mut app,
        vec![
            node(
                "input",
                &[("id", text("msg")), ("images", Json::Bool(true))],
            ),
            node("input", &[("id", text("plain"))]),
            node("button", &[("id", text("send")), ("text", text("Send"))]),
        ],
    );
    paint(&mut app);
    let sent = |app: &mut App| {
        sent_messages(app)
            .into_iter()
            .filter(|m| {
                matches!(
                    m.get("method").and_then(Json::as_str),
                    Some("winc/paste" | "winc/submit" | "winc/click")
                )
            })
            .collect::<Vec<_>>()
    };
    app.focus_page_field(doc, "msg".into());
    app.clipboard.copied = Some("ignored text".into());
    app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
    app.code_fake_sent("acme.a");
    app.paste();
    app.insert_field_text("caption");
    app.page_field_key(
        &winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter),
        false,
    );
    app.insert_field_text(" next");
    app.code_tick(Instant::now());
    app.wait_page_files("acme.a");
    let events = sent(&mut app);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].get("method"), Some(&text("winc/paste")));
    assert_eq!(events[1].get("method"), Some(&text("winc/submit")));
    assert_eq!(
        events[1].get("params").unwrap().get("value"),
        Some(&text("caption"))
    );
    let params = events[0].get("params").unwrap();
    assert_eq!(params.get("id"), Some(&text("msg")));
    assert_eq!(params.get("mime"), Some(&text("image/png")));
    assert_eq!(params.get("data"), Some(&text("iVBORw==")));
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "caption next"
    );

    app.paste();
    paint(&mut app);
    let at = app
        .hits
        .plugin_page
        .iter()
        .position(|(_, hit)| &*hit.id == "send")
        .unwrap();
    let rect = app.hits.plugin_page[at].0;
    app.pointer.mouse = (rect.x + 1.0, rect.y + 1.0);
    app.click_page_button(at);
    app.wait_page_files("acme.a");
    let events = sent(&mut app);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].get("method"), Some(&text("winc/paste")));
    assert_eq!(events[1].get("method"), Some(&text("winc/click")));
    app.focus_page_field(doc, "msg".into());

    let small = dir.join("small.png");
    let large = dir.join("large.png");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    winc_backend::fs::write(&small, &png).unwrap();
    png.resize(3_000_001, 0);
    winc_backend::fs::write(&large, &png).unwrap();
    app.clipboard.copied_files = vec![large, small];
    app.paste();
    app.wait_page_files("acme.a");
    let events = sent(&mut app);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].get("method"), Some(&text("winc/paste")));
    assert_eq!(
        app.notices.top().unwrap().text,
        t!("plugin-page-image-too-large", pixels = 33_177_600)
    );

    // 文件不含图片时，旧操作不能把文字插入后来获得焦点的输入框。
    app.clipboard.copied = Some(" fallback".into());
    app.clipboard.copied_files = vec![dir.join("short.rs")];
    app.clipboard.copied_image = None;
    app.paste();
    app.focus_page_field(doc, "plain".into());
    app.wait_page_files("acme.a");
    assert_eq!(app.focused_page_field().unwrap().field.text(), "");
    app.focus_page_field(doc, "msg".into());
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "caption next fallback"
    );
    app.clipboard.copied_files.clear();
    app.clipboard.copied_image = Some(png);
    app.paste();
    app.wait_page_files("acme.a");
    assert!(sent(&mut app).is_empty());
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "caption next fallback"
    );

    app.focus_page_field(doc, "plain".into());
    app.clipboard.copied = Some("ignored text".into());
    app.clipboard.copied_image = Some(vec![0x89, b'P', b'N', b'G']);
    app.paste();
    assert!(sent(&mut app).is_empty());
    assert_eq!(
        app.focused_page_field().unwrap().field.text(),
        "ignored text"
    );
    delete_for_test(&dir).unwrap();
}

fn tree(items: Vec<Json>) -> Json {
    node(
        "tree",
        &[("id", text("tree")), ("items", Json::Array(items))],
    )
}

fn tree_item(id: &str, expanded: Option<bool>, items: Vec<Json>) -> Json {
    let mut fields = vec![
        ("id", text(id)),
        ("text", text(id)),
        ("items", Json::Array(items)),
    ];
    fields.extend(expanded.map(|value| ("expanded", Json::Bool(value))));
    Json::object(fields)
}

fn tree_leaf(id: &str) -> Json {
    tree_item(id, None, Vec::new())
}

/// 本帧列表中各行的标识和中心。
fn tree_rows(app: &App) -> Vec<(String, (f32, f32))> {
    (app.hits.plugin_page.iter().enumerate())
        .filter_map(|(index, (rect, _))| {
            let at = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            let (_, _, item) = app.page_tree_row(index, at)?;
            Some((item.to_string(), at))
        })
        .collect()
}

fn tree_ids(app: &App) -> Vec<String> {
    tree_rows(app).into_iter().map(|(id, _)| id).collect()
}

/// 自上次调用以来发出的列表事件：方法、项的标识或选中的项、展开状态。
fn tree_events(app: &mut App) -> Vec<String> {
    app.flush_page_inputs();
    (sent_messages(app).iter())
        .filter_map(|message| {
            let params = message.get("params")?;
            let item = params.get("item").and_then(Json::as_str).unwrap_or("-");
            match message.get("method")?.as_str()? {
                "winc/click" => Some(format!("click {item}")),
                "winc/change" => {
                    let property = params.get("property")?.as_str()?;
                    let value = params.get("value")?.compact();
                    Some(format!("{property} {item} {value}"))
                }
                _ => None,
            }
        })
        .collect()
}

/// 重新渲染后按标识保留用户的展开和选中状态，插件给出与上次不同的取值时才改用新值。选中项
/// 消失后改选上级并告知插件，内容有误的替换不改变列表。
#[test]
fn tree_state_follows_item_ids_across_renders() {
    let (mut app, dir) = page_app("plugin-page-tree-state");
    let groups = |a: Option<bool>, b: &[&str]| {
        vec![
            tree_item("a", a, vec![tree_leaf("x"), tree_leaf("y")]),
            tree_item("b", None, b.iter().map(|id| tree_leaf(id)).collect()),
        ]
    };
    render_nodes(&mut app, vec![tree(groups(Some(true), &["z"]))]);
    paint(&mut app);
    assert_eq!(tree_ids(&app), ["a", "x", "y", "b"]);
    app.code_fake_sent("acme.a");

    for id in ["a", "b", "z"] {
        let rows = tree_rows(&app);
        app.pointer.mouse = rows.iter().find(|(row, _)| row == id).unwrap().1;
        app.on_mouse_down(MouseButton::Left);
        app.on_mouse_up(MouseButton::Left);
        paint(&mut app);
    }
    assert_eq!(tree_ids(&app), ["a", "b", "z"]);
    assert_eq!(
        tree_events(&mut app),
        [
            r#"selected - "a""#,
            "expanded a false",
            "click a",
            r#"selected - "b""#,
            "expanded b true",
            "click b",
            r#"selected - "z""#,
            "click z",
        ]
    );

    let mut items = groups(Some(true), &["new", "z"]);
    items.reverse();
    render_nodes(&mut app, vec![tree(items)]);
    let repeated = tree_item("b", None, vec![tree_leaf("z"), tree_leaf("z")]);
    update_node(&mut app, "tree", tree(vec![repeated]));
    paint(&mut app);
    assert_eq!(tree_ids(&app), ["b", "new", "z", "a"]);
    assert!(tree_events(&mut app).is_empty());

    update_node(&mut app, "tree", tree(groups(None, &["new"])));
    paint(&mut app);
    assert_eq!(tree_ids(&app), ["a", "b", "new"]);
    assert_eq!(tree_events(&mut app), [r#"selected - "b""#]);

    update_node(&mut app, "tree", tree(groups(Some(true), &["new"])));
    paint(&mut app);
    assert_eq!(tree_ids(&app), ["a", "x", "y", "b", "new"]);
    assert!(tree_events(&mut app).is_empty());
    delete_for_test(&dir).unwrap();
}

/// 按下之后插件重绘列表时，松开只作用于按下的那一项，不会落到移到指针下的另一项上。
#[test]
fn tree_click_never_lands_on_another_item() {
    let (mut app, dir) = page_app("plugin-page-tree-press");
    let show = |app: &mut App, ids: &[&str]| {
        render_nodes(
            app,
            vec![tree(ids.iter().map(|id| tree_leaf(id)).collect())],
        );
        paint(app);
    };
    show(&mut app, &["x", "y"]);
    app.code_fake_sent("acme.a");

    app.pointer.mouse = tree_rows(&app)[1].1;
    app.on_mouse_down(MouseButton::Left);
    show(&mut app, &["x", "y", "z"]);
    app.on_mouse_up(MouseButton::Left);
    assert_eq!(tree_events(&mut app), [r#"selected - "y""#, "click y"]);

    app.on_mouse_down(MouseButton::Left);
    show(&mut app, &["w", "x", "y"]);
    app.on_mouse_up(MouseButton::Left);
    assert!(tree_events(&mut app).is_empty());
    delete_for_test(&dir).unwrap();
}

/// 按住期间插件更新页面时，松开仍点击按下的控件，不点击已换掉、禁用或移到指针下的控件。
#[test]
fn page_clicks_follow_the_pressed_control_across_updates() {
    let (mut app, dir) = page_app("plugin-page-click-update");
    let button = |id: &str, off: bool| {
        let fields = [("id", text(id)), ("disabled", Json::Bool(off))];
        node("button", &[&fields[..], &[("text", text("Run"))]].concat())
    };
    let tabs = |titles: [&str; 2]| {
        let child = node("text", &[("text", text("body"))]);
        let fields = [
            ("id", text("tabs")),
            ("titles", Json::Array(titles.map(text).to_vec())),
            ("children", Json::Array(vec![child.clone(), child])),
        ];
        node("tabs", &fields)
    };
    let stream = node("text", &[("text", text("more"))]);
    // 前后的内容、按下的命中范围、松开后发出的消息。
    let run = || button("run", false);
    let cases = [
        (run(), vec![run(), stream], 0, Some("winc/click")),
        (run(), vec![button("run", true)], 0, None),
        (run(), vec![button("other", false)], 0, None),
        (
            tabs(["a", "b"]),
            vec![tabs(["a", "b"]), run()],
            1,
            Some("winc/change"),
        ),
        (tabs(["a", "b"]), vec![tabs(["b", "c"])], 1, None),
    ];
    for (at, (before, after, index, expected)) in cases.into_iter().enumerate() {
        for redrawn in [false, true] {
            render_nodes(&mut app, vec![before.clone()]);
            paint(&mut app);
            let rect = app.hits.plugin_page[index].0;
            app.pointer.mouse = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            app.code_fake_sent("acme.a");
            app.on_mouse_down(MouseButton::Left);
            render_nodes(&mut app, after.clone());
            if redrawn {
                paint(&mut app);
            }
            app.on_mouse_up(MouseButton::Left);
            app.flush_page_inputs();
            let messages = sent_messages(&mut app);
            let method = (messages.iter())
                .filter_map(|message| message.get("method")?.as_str())
                .find(|name| matches!(*name, "winc/click" | "winc/change"));
            assert_eq!(method, expected, "case {at}, redrawn {redrawn}");
        }
    }
    delete_for_test(&dir).unwrap();
}

/// Vim 模式下代码框中的修改、键入、撤销与点重复都写回代码框并发给插件，离开后回到同一代码框仍
/// 可撤销，超过长度上限的修改不改动文字。普通输入框照常键入，关闭 Vim 模式后代码框也照常键入。
#[test]
fn vim_edits_in_a_code_box_reach_the_plugin() {
    use winc_vim::Mode;
    let (mut app, dir) = page_app("plugin-page-vim");
    app.config.vim_enabled = Some(true);
    app.vim_apply_config();
    let doc = app.editor.active().unwrap().id;
    let code = |id: &str, body: &str| {
        let editable = ("editable", Json::Bool(true));
        node("code", &[("id", text(id)), editable, ("text", text(body))])
    };
    let name = node("input", &[("id", text("name"))]);
    render_nodes(
        &mut app,
        vec![code("a", "你 one\ntwo"), code("b", "x"), name],
    );
    let enter = |app: &mut App, id: &str| {
        app.focus_page_field(doc, id.into());
        paint(app);
    };
    let keys = |app: &mut App, keys: &str| {
        for key in winc_vim::notation::parse(keys) {
            app.vim_sync();
            if !app.vim_press(key) && app.vim_mode() != Some(Mode::Normal) {
                app.insert_field_text(&key.as_char().unwrap().to_string());
            }
        }
        app.vim_sync();
        app.focused_page_field().unwrap().field.text().to_owned()
    };
    enter(&mut app, "a");
    app.focused_page_field().unwrap().field.set_caret(0, false);
    assert_eq!(keys(&mut app, "wcwab<Esc>j0."), "你 ab\nab");
    app.flush_page_inputs();
    let sent = app.code_fake_sent("acme.a");
    assert!(sent.last().unwrap().contains("你 ab\\nab"));
    enter(&mut app, "b");
    assert_eq!(keys(&mut app, "x"), "");
    // 插入模式中的系统撤销与普通模式的 u 共用历史，不能把刚恢复的字符再次删除。
    assert_eq!(keys(&mut app, "ui"), "x");
    app.run_action(winc_keymap::Action::Undo);
    assert_eq!(app.focused_page_field().unwrap().field.text(), "x");
    app.run_action(winc_keymap::Action::Redo);
    assert_eq!(keys(&mut app, "<Esc>"), "");
    enter(&mut app, "a");
    assert_eq!(keys(&mut app, "u"), "你 ab\ntwo");
    assert_eq!(keys(&mut app, "yy99999p"), "你 ab\ntwo");
    assert_eq!(keys(&mut app, "u"), "你 one\ntwo");
    enter(&mut app, "name");
    assert_eq!(keys(&mut app, "dd"), "dd");
    app.config.vim_enabled = Some(false);
    app.vim_apply_config();
    enter(&mut app, "b");
    assert_eq!(keys(&mut app, "dd"), "dd");
    delete_for_test(&dir).unwrap();
}

/// 多处修改之间的屏蔽行保留原文，删除框间分隔符时整组修改都不写入。
#[test]
fn edits_of_joined_code_boxes_return_to_their_box() {
    let (mut app, dir) = page_app("code-box-edits");
    app.config.lsp_enabled = Some(true);
    let doc = app.editor.active().unwrap().id;
    let cell = |id: &str, body: &str| {
        let spec = Json::object([
            ("path", text("a.ipynb.py")),
            ("skipLines", Json::Array(vec![text("%")])),
        ]);
        let fields = [
            ("id", text(id)),
            ("editable", Json::Bool(true)),
            ("language", text("python")),
            ("text", text(body)),
            ("document", spec),
        ];
        node("code", &fields)
    };
    render_nodes(&mut app, vec![cell("a", "x = 1"), cell("b", "x\n%时间\nx")]);
    app.focus_page_field(doc, "a".into());
    app.sync_code_boxes();
    let change = |start, removed: &str, inserted: &str| winc_core::Change {
        start,
        removed: removed.to_owned(),
        inserted: inserted.to_owned(),
    };
    let edits = vec![change(12, "x", "value"), change(6, "x", "value")];
    app.insert_code_snippet("%time xy\n", Some(0..0), edits)
        .unwrap();
    // 追加修改试图删除两框间的换行，主修改也必须舍弃。
    let cross = change(13, "1\n", "");
    assert!(
        app.insert_code_snippet("y", Some(15..20), vec![cross])
            .is_none()
    );
    let inputs = &app.plugin_page(doc).unwrap().inputs;
    assert_eq!(inputs[0].field.text(), "%time xy\nx = 1");
    assert_eq!(inputs[1].field.text(), "value\n%时间\nvalue");
    assert_eq!(
        app.editor.hidden[0].text().rope().unwrap(),
        "        \nx = 1\nvalue\n   \nvalue"
    );
    delete_for_test(&dir).unwrap();
}

/// 标记了 `scroll: "contain"` 的容器滚到底后，同一次滚动不带动页面，停顿后再次滚动才带动。
#[test]
fn a_contained_scroll_box_keeps_one_scroll_inside() {
    use winit::dpi::PhysicalPosition;
    use winit::event::MouseScrollDelta;

    let (mut app, dir) = page_app("plugin-page-scroll-contain");
    let doc = app.editor.active().unwrap().id;
    let lines = |count: usize| -> Vec<Json> {
        (0..count)
            .map(|i| node("text", &[("text", text(&format!("line {i}")))]))
            .collect()
    };
    let output = node(
        "box",
        &[
            ("id", text("out")),
            ("maxHeight", Json::Number(120.0)),
            ("scroll", text("contain")),
            ("children", Json::Array(lines(20))),
        ],
    );
    render_nodes(&mut app, [vec![output], lines(60)].concat());
    paint(&mut app);

    let (revision, view, ..) = app.page_hit_stamp(doc);
    let (key, clip, max) = (app.preview.pages.bars(doc, revision, view))
        .find_map(|bar| Some((bar.key.clone()?, bar.clip, bar.max)))
        .unwrap();
    app.pointer.mouse = (clip.x + clip.w * 0.5, clip.y + clip.h * 0.5);
    let wheel = |app: &mut App| {
        app.on_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(
            0.0, -2000.0,
        )));
    };
    wheel(&mut app);
    let page = app.plugin_page_mut(doc).unwrap();
    assert_eq!(page.view.offset(&key, max, false), max);
    assert_eq!(page.scroll, 0.0);

    // 清除上次滚动的时刻等同于停顿。
    page.view.scrolled = None;
    wheel(&mut app);
    assert!(app.plugin_page(doc).unwrap().scroll > 0.0);
    delete_for_test(&dir).unwrap();
}
