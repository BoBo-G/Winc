//! 截获内容视图的按键和输入法消息，补足 `winit` 对输入法提交的处理。
//!
//! 输入法在没有组字时提交的文字（如拼音下按 `,` 提交 `，`）保存下来，由 `with_inserted_text`
//! 替换随后按键事件中的文字。`winit` 在提交标记文本后把下一次按键视为输入法按键，不再派发：
//! 提交发生在按键以外（离开窗口、点选候选词）时复位输入状态；按键中提交以后，带 `⌘` 或 `⌃` 的
//! 按键仍作为快捷键派发。

mod touch;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use objc2::runtime::Bool;
use ropey::Rope;
use winc_core::Selection;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, ModifiersState};

use super::files::{ns_string, rust_string};
use super::*;
use crate::app::UserEvent;
use crate::winc::WindowProxy;

type InsertText = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, NSRange);
type KeyDown = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
type DoCommand = extern "C-unwind" fn(*mut AnyObject, Sel, Sel);
type SelectedRange = extern "C-unwind" fn(*mut AnyObject, Sel) -> NSRange;
type Substring = extern "C-unwind" fn(*mut AnyObject, Sel, NSRange, *mut NSRange) -> *mut AnyObject;
type FirstRect = extern "C-unwind" fn(*mut AnyObject, Sel, NSRange, *mut NSRange) -> CGRect;

/// 被替换前的方法实现。
struct Originals {
    insert_text: InsertText,
    key_down: KeyDown,
    do_command: DoCommand,
    selected_range: SelectedRange,
    substring: Substring,
    first_rect: FirstRect,
}

/// 被替换前的方法实现；内容视图类缺少其中任一方法时为 `None`，不做替换。
static ORIGINALS: OnceLock<Option<Originals>> = OnceLock::new();

/// 与窗口同寿命的输入上下文。只共享文档快照，输入法查询时才读取局部文字。
pub struct InputContext {
    window: objc2::rc::Weak<AnyObject>,
    proxy: Option<WindowProxy>,
    editor: RefCell<Option<(Rope, Selection)>>,
    /// 首次查询前只保存视图坐标，窗口跨屏移动后仍以查询时所在的屏幕为准。
    initial_area: Cell<Option<CGRect>>,
    use_native_area: Cell<bool>,
    touches: RefCell<Vec<Retained<AnyObject>>>,
}

impl InputContext {
    /// `winit` 设置候选框位置会同步取得 `AppKit` 输入上下文并通知它重新查询位置。
    /// 首次查询由 `first_rect` 直接应答，避免首次绘制正文时就创建输入上下文。
    /// 已经查询过、正在组字或未能安装钩子时，仍由 `winit` 通知位置变化。
    pub fn defer_initial_area(
        &self,
        position: LogicalPosition<f64>,
        size: LogicalSize<f64>,
        idle_editor: bool,
    ) -> bool {
        if !idle_editor || self.use_native_area.get() {
            self.use_native_area.set(true);
            self.initial_area.set(None);
            return false;
        }
        self.initial_area.set(Some(CGRect::new(
            CGPoint::new(position.x, position.y),
            CGSize::new(size.width, size.height),
        )));
        true
    }

    /// 按事件更新，连续按键之间可能还没有重绘。
    pub fn update(&self, editor: Option<(&Rope, Selection)>) {
        let mut current = self.editor.borrow_mut();
        if let (Some((rope, selection)), Some((next, range))) = (&mut *current, editor)
            && rope.is_instance(next)
        {
            *selection = range;
            return;
        }
        *current = editor.map(|(rope, selection)| (rope.clone(), selection));
    }
}

thread_local! {
    /// 内容视图地址对应的输入上下文，窗口关闭后自动失效。
    static WINDOWS: RefCell<Vec<(usize, Weak<InputContext>)>> = const { RefCell::new(Vec::new()) };
    static KEY: RefCell<Option<KeyInput>> = const { RefCell::new(None) };
}

/// 一次 `keyDown:` 内输入法的处理结果。嵌套派发时各次按键分别保存。
#[derive(Default)]
struct KeyInput {
    modifiers: ModifiersState,
    inserted: String,
    committed: bool,
    command: bool,
}

impl KeyInput {
    /// 按当前原生按键的修饰键状态派发，触控板拖选结束时修饰键事件可能尚未到达。
    fn new(flags: usize) -> Self {
        let mut modifiers = ModifiersState::empty();
        for (bit, key) in [
            (17, ModifiersState::SHIFT),
            (18, ModifiersState::CONTROL),
            (19, ModifiersState::ALT),
            (20, ModifiersState::SUPER),
        ] {
            modifiers.set(key, flags & (1 << bit) != 0);
        }
        Self {
            modifiers,
            ..Self::default()
        }
    }

    fn shortcut(&self) -> bool {
        self.modifiers.control_key() || self.modifiers.super_key()
    }
}

/// 在窗口接收按键之前接入内容视图的输入法消息。
pub fn hook_text_input(window: &Window, proxy: Option<WindowProxy>) -> Option<Rc<InputContext>> {
    let view = ns_view(window)?;
    let context = register(view, ns_window(window)?, proxy);
    if context.proxy.is_some() {
        touch::enable(view);
    }
    Some(context)
}

fn register(view: &AnyObject, window: &AnyObject, proxy: Option<WindowProxy>) -> Rc<InputContext> {
    install(view.class());
    // SAFETY: `look_up` 的参数依次为 self、_cmd 与 NSEvent，没有返回值，与编码一致。
    unsafe {
        let look_up = std::mem::transmute::<KeyDown, Imp>(look_up);
        add_raw_method(view.class(), sel!(quickLookWithEvent:), look_up, c"v@:@");
    }
    let view = std::ptr::from_ref(view) as usize;
    let context = Rc::new(InputContext {
        window: objc2::rc::Weak::new(window),
        proxy,
        editor: RefCell::default(),
        initial_area: Cell::default(),
        use_native_area: Cell::new(!matches!(ORIGINALS.get(), Some(Some(_)))),
        touches: RefCell::default(),
    });
    WINDOWS.with_borrow_mut(|windows| {
        windows.retain(|(id, client)| *id != view && client.strong_count() != 0);
        windows.push((view, Rc::downgrade(&context)));
    });
    context
}

/// 按内容视图查找仍然存活的窗口。
fn client(view: *mut AnyObject) -> Option<Rc<InputContext>> {
    WINDOWS.with_borrow(|windows| {
        windows
            .iter()
            .find(|(id, _)| *id == view as usize)?
            .1
            .upgrade()
    })
}

/// 替换内容视图的输入法方法；缺少其中任一方法时不做替换。
fn install(class: &AnyClass) {
    ORIGINALS.get_or_init(|| {
        let method = |selector| {
            // SAFETY: `class` 是有效的类对象，找不到方法时返回空指针。
            let method = unsafe { ffi::class_getInstanceMethod(class, selector) };
            (!method.is_null()).then_some(method)
        };
        let insert = method(sel!(insertText:replacementRange:))?;
        let key = method(sel!(keyDown:))?;
        let command = method(sel!(doCommandBySelector:))?;
        let selected = method(sel!(selectedRange))?;
        let substring = method(sel!(attributedSubstringForProposedRange:actualRange:))?;
        let rect = method(sel!(firstRectForCharacterRange:actualRange:))?;
        // SAFETY: 方法均存在，返回的原实现非空。各函数的参数和返回值与 NSResponder 和
        // NSTextInputClient 的声明一致，选区和矩形按值返回，子串返回自动释放的对象。
        // 这些类型与 `Imp` 同为 `extern "C-unwind"` 函数指针，大小相同。
        unsafe {
            use std::mem::transmute;
            let insert =
                ffi::method_setImplementation(insert, transmute::<InsertText, Imp>(insert_text))?;
            let key = ffi::method_setImplementation(key, transmute::<KeyDown, Imp>(key_down))?;
            let command =
                ffi::method_setImplementation(command, transmute::<DoCommand, Imp>(do_command))?;
            let selected = ffi::method_setImplementation(
                selected,
                transmute::<SelectedRange, Imp>(selected_range),
            )?;
            let substring = ffi::method_setImplementation(
                substring,
                transmute::<Substring, Imp>(attributed_substring),
            )?;
            let rect =
                ffi::method_setImplementation(rect, transmute::<FirstRect, Imp>(first_rect))?;
            Some(Originals {
                first_rect: transmute::<Imp, FirstRect>(rect),
                selected_range: transmute::<Imp, SelectedRange>(selected),
                substring: transmute::<Imp, Substring>(substring),
                insert_text: transmute::<Imp, InsertText>(insert),
                key_down: transmute::<Imp, KeyDown>(key),
                do_command: transmute::<Imp, DoCommand>(command),
            })
        }
    });
}

/// 被替换前的方法实现。只在替换成功后由替换的方法调用。
fn originals() -> &'static Originals {
    ORIGINALS
        .get()
        .and_then(Option::as_ref)
        .expect("方法已替换")
}

/// 组字期间的范围属于 winit 管理的标记文本，继续使用原实现。
fn context(view: *mut AnyObject) -> Option<Rc<InputContext>> {
    // SAFETY: 主线程调用，view 是实现 NSTextInputClient 的内容视图。
    let marked: Bool = unsafe { msg_send![view, hasMarkedText] };
    if marked.as_bool() {
        return None;
    }
    client(view)
}

fn utf16_range(text: &Rope, start: usize, end: usize) -> NSRange {
    let location = text.char_to_utf16_cu(start);
    NSRange {
        location,
        length: text.char_to_utf16_cu(end) - location,
    }
}

extern "C-unwind" fn selected_range(this: *mut AnyObject, cmd: Sel) -> NSRange {
    if let Some(context) = context(this)
        && let Some((text, selection)) = &*context.editor.borrow()
    {
        let range = selection.clamped(text.len_chars()).range();
        return utf16_range(text, range.start, range.end);
    }
    (originals().selected_range)(this, cmd)
}

/// 按 UTF-16 码元截取光标周围的文字。限制单次查询，避免输入法请求整篇文档时复制大文件。
fn surrounding(text: &Rope, selection: Selection, request: NSRange) -> Option<(String, NSRange)> {
    // 光标前后各取至多 2048 个码元，兼顾长句和输入法请求整篇文字的情况。
    const LIMIT: usize = 2048;
    let end = request
        .location
        .saturating_add(request.length)
        .min(text.len_utf16_cu());
    let caret = text.char_to_utf16_cu(selection.head.min(text.len_chars()));
    let start = request.location.max(caret.saturating_sub(LIMIT));
    let end = end.min(caret.saturating_add(LIMIT));
    if start >= end {
        return None;
    }
    let from = text.utf16_cu_to_char(start);
    let mut to = text.utf16_cu_to_char(end);
    // 请求端点落在代理对中间时向外扩到完整字符，并告知实际范围。
    if text.char_to_utf16_cu(to) < end {
        to += 1;
    }
    Some((
        text.slice(from..to).to_string(),
        utf16_range(text, from, to),
    ))
}

extern "C-unwind" fn attributed_substring(
    this: *mut AnyObject,
    cmd: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> *mut AnyObject {
    let slice = context(this).and_then(|context| {
        let current = context.editor.borrow();
        let (text, selection) = current.as_ref()?;
        surrounding(text, *selection, range)
    });
    let Some((text, returned)) = slice else {
        return (originals().substring)(this, cmd, range, actual);
    };
    let Some(string) = ns_string(&text) else {
        return std::ptr::null_mut();
    };
    // SAFETY: AppKit 传入的 actual 为空或可写。initWithString: 复制有效的 NSString；
    // 返回的 +1 对象按 NSTextInputClient 的约定自动释放。
    unsafe {
        let object: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
        let attributed: Retained<AnyObject> = msg_send![object, initWithString: &*string];
        if let Some(actual) = actual.as_mut() {
            *actual = returned;
        }
        Retained::autorelease_return(attributed)
    }
}

/// 释放窗口时，输入法仍可能向内容视图查询光标位置。winit 转换屏幕坐标需要窗口存活，
/// 因此只在能持有该窗口直到查询结束时调用原实现。
extern "C-unwind" fn first_rect(
    this: *mut AnyObject,
    cmd: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> CGRect {
    if let Some(context) = client(this)
        && let Some(window) = context.window.load()
    {
        context.use_native_area.set(true);
        // 同一帧可能连续查询。下次更改位置、交给 winit 之前始终用最新的视图坐标。
        if let Some(area) = context.initial_area.get() {
            // SAFETY: 主线程调用。this 是内容视图，window 在转换期间保持存活。
            // 与 winit 相同，先转到所属窗口坐标，再由窗口转换为屏幕坐标。
            unsafe {
                let rect: CGRect =
                    msg_send![this, convertRect: area, toView: std::ptr::null::<AnyObject>()];
                return msg_send![&*window, convertRectToScreen: rect];
            }
        }
        return (originals().first_rect)(this, cmd, range, actual);
    }
    // SAFETY: AppKit 传入的 actual 为空或可写。窗口已关闭，没有对应的文字范围。
    unsafe {
        if let Some(actual) = actual.as_mut() {
            *actual = NSRange {
                location: isize::MAX as usize,
                length: 0,
            };
        }
    }
    CGRect::ZERO
}

/// 实现 `- quickLookWithEvent:`：由应用查找指针处的词。默认实现经 `characterIndexForPoint:` 定位，
/// `winit` 对它总是返回 0，查到的是文档开头的词。
extern "C-unwind" fn look_up(this: *mut AnyObject, _: Sel, _: *mut AnyObject) {
    if let Some(client) = client(this)
        && let Some(proxy) = &client.proxy
    {
        let _ = proxy.send_event(UserEvent::LookUp);
    }
}

/// 返回 `text` 中第 `at` 个字符所在的词的字符范围，由系统按语言分词。只有 ASCII 字符时返回
/// `None`。
pub fn system_word_at(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    if text.is_ascii() {
        return None;
    }
    let string = ns_string(text)?;
    let index: usize = text.chars().take(at).map(char::len_utf16).sum();
    // SAFETY: 主线程调用公开的 AppKit 方法，参数和返回类型与声明一致，`index` 小于文字的长度。
    let range: NSRange = unsafe {
        let words: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
        let words: Retained<AnyObject> = msg_send![words, initWithString: &*string];
        msg_send![&*words, doubleClickAtIndex: index]
    };
    let chars_before = |end: usize| {
        let mut units = 0;
        text.chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= end
            })
            .count()
    };
    Some(chars_before(range.location)..chars_before(range.location + range.length))
}

/// 在窗口中显示 `text` 的系统释义浮窗：`x`、`y` 是文字起点与基线（AppKit 点），`size` 是字号。
pub fn show_definition(window: &Window, text: &str, (x, y): (f32, f32), size: f32) {
    let (Some(view), Some(text), Some(key)) =
        (ns_view(window), ns_string(text), ns_string("NSFont"))
    else {
        return;
    };
    // SAFETY: 主线程调用，均为公开的 AppKit 方法，参数类型与声明一致；字体判空后再使用。
    // 内容视图的坐标以左上角为原点，与界面一致。
    unsafe {
        let font: *mut AnyObject =
            msg_send![class!(NSFont), userFixedPitchFontOfSize: f64::from(size)];
        let Some(font) = font.as_ref() else { return };
        let attributes: *mut AnyObject =
            msg_send![class!(NSDictionary), dictionaryWithObject: font, forKey: &*key];
        let string: objc2::rc::Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
        let string: Retained<AnyObject> =
            msg_send![string, initWithString: &*text, attributes: attributes];
        let point = CGPoint::new(x.into(), y.into());
        let () = msg_send![view, showDefinitionForAttributedString: &*string, atPoint: point];
    }
}

/// 实现 `- keyDown:`：记录按键的修饰键，再调用原实现。
extern "C-unwind" fn key_down(this: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
    // SAFETY: `AppKit` 在主线程调用本方法，`event` 是有效的 NSEvent 或空指针，判空后再使用。
    let flags = unsafe {
        event.as_ref().map_or(0, |event| {
            let flags: usize = msg_send![event, modifierFlags];
            flags
        })
    };
    let outer = KEY.replace(Some(KeyInput::new(flags)));
    (originals().key_down)(this, cmd, event);
    // 组字结束后同一按键还可能直接插入标点，此时 winit 不一定派发键盘事件。
    if let Some(key) = KEY.replace(outer)
        && !key.inserted.is_empty()
        && !key.shortcut()
        && !key.command
    {
        send_text(this, key.inserted);
    }
}

fn send_text(view: *mut AnyObject, text: String) {
    if let Some(client) = client(view)
        && let Some(proxy) = &client.proxy
    {
        let _ = proxy.send_event(UserEvent::NativeText(text));
    }
}

/// 实现 `- insertText:replacementRange:`。
///
/// 按键中没有标记文本时保存文字；有标记文本时为提交，按键以外的提交在原实现之后复位输入状态。
extern "C-unwind" fn insert_text(
    this: *mut AnyObject,
    cmd: Sel,
    text: *mut AnyObject,
    range: NSRange,
) {
    // SAFETY: `AppKit` 在主线程调用本方法，`this` 是有效的内容视图，`text` 是 NSString 或
    // NSAttributedString；字符串由 `rust_string` 立即拷贝。
    let (marked, string) = unsafe {
        let marked: Bool = msg_send![this, hasMarkedText];
        let string = text.as_ref().and_then(|text| {
            let attributed: Bool = msg_send![text, isKindOfClass: class!(NSAttributedString)];
            let string: *mut AnyObject = if attributed.as_bool() {
                msg_send![text, string]
            } else {
                (text as *const AnyObject).cast_mut()
            };
            string.as_ref().and_then(|string| rust_string(string))
        });
        (marked.as_bool(), string)
    };
    (originals().insert_text)(this, cmd, text, range);
    let Some(text) = string.filter(|text| !text.is_empty() && !text.starts_with(char::is_control))
    else {
        return;
    };
    if KEY.with_borrow_mut(|slot| {
        let Some(key) = slot else { return false };
        if marked {
            key.committed = true;
        } else {
            key.inserted.push_str(&text);
        }
        true
    }) {
        return;
    }
    if !marked {
        send_text(this, text);
    } else {
        // SAFETY: `this` 是有效的内容视图，`unmarkText` 是 `NSTextInputClient` 的方法。
        unsafe {
            let _: () = msg_send![this, unmarkText];
        }
    }
}

/// 实现 `- doCommandBySelector:`。
///
/// 同一次按键中刚提交标记文本、按键带 `⌘` 或 `⌃` 时，先复位输入状态，使按键作为快捷键派发。
extern "C-unwind" fn do_command(this: *mut AnyObject, cmd: Sel, selector: Sel) {
    if KEY.with_borrow_mut(|slot| {
        slot.as_mut().is_some_and(|key| {
            key.command = true;
            key.shortcut() && std::mem::take(&mut key.committed)
        })
    }) {
        // SAFETY: `this` 是有效的内容视图，`unmarkText` 是 `NSTextInputClient` 的方法。
        unsafe {
            let _: () = msg_send![this, unmarkText];
        }
    }
    (originals().do_command)(this, cmd, selector);
}

/// 返回当前原生按键的修饰键及输入法处理后的事件。组字提交后即使输入法清空标记，
/// 同一次按键的普通字符也不能再次插入。命令和快捷键仍交给应用。
pub fn with_inserted_text(mut event: KeyEvent) -> Option<(KeyEvent, Option<ModifiersState>)> {
    KEY.with_borrow_mut(|slot| {
        let Some(key) = slot
            .as_mut()
            .filter(|_| event.state == ElementState::Pressed)
        else {
            return Some((event, None));
        };
        if !key.command && !key.shortcut() {
            if key.inserted.is_empty() && key.committed {
                return None;
            }
            if !key.inserted.is_empty()
                && !key.inserted.chars().any(char::is_control)
                && event.text.as_deref() != Some(&key.inserted)
            {
                let text = winit::keyboard::SmolStr::new(&key.inserted);
                event.logical_key = Key::Character(text.clone());
                event.text = Some(text);
            }
        }
        key.inserted.clear();
        Some((event, Some(key.modifiers)))
    })
}

#[cfg(test)]
mod tests;
