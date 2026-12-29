//! 将 `AppKit` 直接触屏事件转交给窗口已有的触控手势处理。触控板仍由 winit 处理。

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

/// 仅在内容视图尚未实现触控回调时安装。保留原有的间接触控设置。
pub(super) fn enable(view: &AnyObject) {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    let class = view.class();
    // SAFETY: 主线程上的内容视图是 NSView 子类。四个方法均接收一个 NSEvent，无返回值。
    unsafe {
        if *INSTALLED.get_or_init(|| {
            let phases = phases();
            if class.instance_methods().iter().any(|method| {
                phases
                    .iter()
                    .any(|(selector, ..)| *selector == method.name())
            }) {
                return false;
            }
            let callback = std::mem::transmute::<KeyDown, Imp>(touches);
            phases
                .into_iter()
                .all(|(selector, ..)| add_raw_method(class, selector, callback, c"v@:@"))
        }) {
            let types: usize = msg_send![view, allowedTouchTypes];
            let _: () = msg_send![view, setAllowedTouchTypes: types | 1usize];
        }
    }
}

extern "C-unwind" fn touches(view: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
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
