//! 将 `AppKit` 直接触屏事件转交给窗口已有的触控手势处理。触控板仍由 winit 处理。

use objc2::runtime::ClassBuilder;
use winit::event::{DeviceId, Touch, TouchPhase};

use super::*;

impl InputContext {
    /// 窗口失焦或系统接管拖动时不一定有抬手事件，随窗口手势一起释放原生接触点。
    pub(crate) fn cancel_touches(&self) {
        self.touches.borrow_mut().clear();
    }
}

/// `AppKit` 回调及其 `NSTouchPhase` 位掩码。只派发当前阶段的触点。
fn phases() -> [(Sel, usize, TouchPhase); 4] {
    [
        (sel!(touchesBeganWithEvent:), 1, TouchPhase::Started),
        (sel!(touchesMovedWithEvent:), 2, TouchPhase::Moved),
        (sel!(touchesEndedWithEvent:), 8, TouchPhase::Ended),
        (sel!(touchesCancelledWithEvent:), 16, TouchPhase::Cancelled),
    ]
}

/// 在内容视图上安装接收直接触控的手势识别器。
///
/// 视图上有接收直接触控的识别器时，`AppKit` 不再把触摸模拟成鼠标事件。
pub(super) fn enable(view: &AnyObject) {
    let Some(class) = recognizer_class() else {
        return;
    };
    // SAFETY: 主线程上的内容视图是 NSView 子类，`class` 是 NSGestureRecognizer 的子类，视图持有
    // 添加的识别器。
    unsafe {
        let recognizer: Retained<AnyObject> = msg_send![class, new];
        // macOS 27 之前识别器默认不接收触控，显式指定 NSTouchTypeMaskDirect。
        let _: () = msg_send![&*recognizer, setAllowedTouchTypes: 1usize];
        let _: () = msg_send![view, addGestureRecognizer: &*recognizer];
    }
}

/// 返回接收触控回调的识别器类，注册失败时为 `None`。
fn recognizer_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"WincTouchRecognizer", class!(NSGestureRecognizer))?;
        for (selector, ..) in phases() {
            // SAFETY: 四个方法均接收一个 NSEvent，无返回值，与 `KeyDown` 一致。
            unsafe { builder.add_method(selector, touches as KeyDown) };
        }
        Some(builder.register())
    })
}

extern "C-unwind" fn touches(recognizer: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
    // SAFETY: AppKit 在主线程以有效的识别器调用，`view` 返回它所在的内容视图。
    let view: *mut AnyObject = unsafe { msg_send![recognizer, view] };
    let Some(context) = client(view) else { return };
    let Some(proxy) = &context.proxy else { return };
    let Some((_, mask, phase)) = phases().into_iter().find(|(selector, ..)| *selector == cmd)
    else {
        return;
    };
    // SAFETY: AppKit 在主线程派发 NSEvent，接触点及其标识在本次回调期间有效。
    // WinitView 以左上角为原点。转换到后备像素后由窗口统一换算为界面坐标。
    unsafe {
        let set: *mut AnyObject = msg_send![event, touchesMatchingPhase: mask, inView: view];
        let items: *mut AnyObject = msg_send![set, objectEnumerator];
        loop {
            let item: *mut AnyObject = msg_send![items, nextObject];
            let Some(item) = item.as_ref() else { break };
            let kind: isize = msg_send![item, type];
            if kind != 0 {
                continue;
            }
            let identity: *mut AnyObject = msg_send![item, identity];
            // 同一手指各次回调的 identity 对象可能不同。按 isEqual: 找到落指时保留的
            // 对象，用它的地址作本次接触的编号，结束或取消后释放。
            let mut active = context.touches.borrow_mut();
            let id = if phase == TouchPhase::Started {
                let Some(first) = Retained::retain(identity) else {
                    continue;
                };
                active.push(first);
                identity as u64
            } else {
                let Some(index) = active.iter().position(|first| {
                    let equal: Bool = msg_send![&**first, isEqual: identity];
                    equal.as_bool()
                }) else {
                    continue;
                };
                let id = Retained::as_ptr(&active[index]) as u64;
                if phase != TouchPhase::Moved {
                    active.swap_remove(index);
                }
                id
            };
            drop(active);
            let point: CGPoint = msg_send![item, locationInView: view];
            let point: CGPoint = msg_send![view, convertPointToBacking: point];
            let _ = proxy.send_event(UserEvent::DirectTouch(Touch {
                device_id: DeviceId::dummy(),
                phase,
                location: (point.x, point.y).into(),
                force: None,
                id,
            }));
        }
    }
}
