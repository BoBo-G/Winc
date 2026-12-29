//! X11 窗口激活和鼠标位置查询。从文件管理器拖文件进来时，拖动源抓住了鼠标，窗口收不到
//! 鼠标移动事件。

// Xlib 调用；不保存连接和窗口。
#![allow(unsafe_code)]

pub(crate) mod xim;

use std::os::raw::{c_int, c_uint, c_ulong};

use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;
use x11_dl::xlib::{self, Xlib};

/// 只在窗口存活期间借用 winit 的 X11 连接。
fn handles(window: &Window) -> Option<(Xlib, *mut xlib::Display, c_int, c_ulong)> {
    let RawDisplayHandle::Xlib(display) = window.display_handle().ok()?.as_raw() else {
        return None;
    };
    Some((
        Xlib::open().ok()?,
        display.display?.as_ptr().cast(),
        display.screen,
        c_ulong::from(x11_id(window)?),
    ))
}

/// 使用文件管理器启动通知中的用户操作时间请求激活，是否切换桌面由窗口管理器决定。
/// 没有有效时间时交回 winit 的常规聚焦流程。
pub(crate) fn activate(window: &Window, token: &str) -> bool {
    let Some(time) = token
        .rsplit_once("_TIME")
        .and_then(|(_, t)| t.parse::<u32>().ok())
        .filter(|t| *t != 0)
    else {
        return false;
    };
    let Some((xlib, display, screen, id)) = handles(window) else {
        return false;
    };
    let mut data = xlib::ClientMessageData::default();
    data.set_long(0, 1); // 请求来自应用。
    data.set_long(1, time as _);
    // SAFETY: 窗口、连接和屏幕来自同一存活的窗口，事件及其数据在调用期间有效。
    unsafe {
        let atom = (xlib.XInternAtom)(display, c"_NET_ACTIVE_WINDOW".as_ptr(), xlib::True);
        if atom == 0 {
            return false;
        }
        let mut event = xlib::XEvent {
            client_message: xlib::XClientMessageEvent {
                type_: xlib::ClientMessage,
                serial: 0,
                send_event: xlib::True,
                display,
                window: id,
                message_type: atom,
                format: 32,
                data,
            },
        };
        let root = (xlib.XRootWindow)(display, screen);
        let mask = xlib::SubstructureRedirectMask | xlib::SubstructureNotifyMask;
        let sent = (xlib.XSendEvent)(display, root, xlib::False, mask, &mut event);
        (xlib.XFlush)(display);
        sent != 0
    }
}

/// 返回鼠标此刻在窗口中的位置（逻辑像素，原点在左上角）；不是 X11 窗口或取不到时返回 `None`。
///
/// 拖文件进来的过程中和松手后的 `DroppedFile` 都不带位置；该事件在松手后立即处理，此时鼠标的
/// 位置就是落点。`XQueryPointer` 在鼠标被其他程序抓住时也能查询。物理像素按窗口的缩放系数换算。
pub fn mouse_location(window: &Window) -> Option<(f32, f32)> {
    let (xlib, display, _, id) = handles(window)?;
    let (mut root, mut child): (c_ulong, c_ulong) = (0, 0);
    let (mut root_x, mut root_y, mut x, mut y): (c_int, c_int, c_int, c_int) = (0, 0, 0, 0);
    let mut mask: c_uint = 0;
    // SAFETY: `display` 和 `handle.window` 属于仍然存活的 `window`，在主线程调用；输出参数都是
    // 可写的栈变量。
    let same_screen = unsafe {
        (xlib.XQueryPointer)(
            display,
            id,
            &mut root,
            &mut child,
            &mut root_x,
            &mut root_y,
            &mut x,
            &mut y,
            &mut mask,
        )
    };
    if same_screen == 0 {
        return None;
    }
    let scale = window.scale_factor() as f32;
    Some((x as f32 / scale, y as f32 / scale))
}

/// 返回 X11 窗口的 XID；不是 X11 窗口时返回 `None`。
pub(super) fn x11_id(window: &Window) -> Option<u32> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => Some(handle.window as u32),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }
}
