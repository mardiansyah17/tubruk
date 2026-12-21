//! Small overlay window attached to the main window (Tubruk pets): position and size are set
//! directly in physical screen pixels, because GPUI has no API to move windows.
//!
//! All coordinates here are physical screen pixels (not GPUI logical pixels).
// ponytail: Windows only; on other OSes every function is a no-op / `None`, so pets don't appear.
// Upgrade for macOS: `NSWindow` child window (`addChildWindow:ordered:`) + `setFrame`.

use raw_window_handle::HasWindowHandle;

/// Rectangle on screen, physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// OS window handle that can be stored (does not borrow `Window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle(isize);

impl Handle {
    pub fn of(window: &impl HasWindowHandle) -> Option<Handle> {
        match window.window_handle().ok()?.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(h) => Some(Handle(h.hwnd.get())),
            _ => None,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Handle, Rect};
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::*;

    fn hwnd(h: Handle) -> HWND {
        HWND(h.0 as *mut _)
    }

    fn rect(r: RECT) -> Rect {
        Rect { left: r.left as f32, top: r.top as f32, right: r.right as f32, bottom: r.bottom as f32 }
    }

    pub fn attach(overlay: Handle, owner: Handle) {
        let w = hwnd(overlay);
        unsafe {
            // An owned window is always above its owner and hides along with it when the owner
            // is minimized; NOACTIVATE so clicking a pet doesn't take focus from the editor.
            SetWindowLongPtrW(w, GWLP_HWNDPARENT, owner.0);
            let ex = GetWindowLongPtrW(w, GWL_EXSTYLE);
            SetWindowLongPtrW(w, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
            // GPUI creates PopUps as TOPMOST; a pet only needs to be above Tubruk, not above every app.
            let _ = SetWindowPos(w, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Offset of the client area corner from the window corner (invisible GPUI/DWM border).
    fn client_offset(w: HWND) -> (i32, i32) {
        let (mut r, mut p) = (RECT::default(), POINT::default());
        unsafe {
            if GetWindowRect(w, &mut r).is_err() || !ClientToScreen(w, &mut p).as_bool() {
                return (0, 0);
            }
        }
        (p.x - r.left, p.y - r.top)
    }

    pub fn move_to(overlay: Handle, x: f32, y: f32) {
        let w = hwnd(overlay);
        let (dx, dy) = client_offset(w);
        unsafe {
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            let _ = SetWindowPos(w, None, x.round() as i32 - dx, y.round() as i32 - dy, 0, 0, flags);
        }
    }

    pub fn resize(overlay: Handle, width: f32, height: f32) {
        let w = hwnd(overlay);
        let (mut outer, mut client) = (RECT::default(), RECT::default());
        unsafe {
            if GetWindowRect(w, &mut outer).is_err() || GetClientRect(w, &mut client).is_err() {
                return;
            }
            // Requested size = client area; SetWindowPos uses the outer window size.
            let dw = (outer.right - outer.left) - (client.right - client.left);
            let dh = (outer.bottom - outer.top) - (client.bottom - client.top);
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            let _ = SetWindowPos(w, None, 0, 0, width.round() as i32 + dw, height.round() as i32 + dh, flags);
        }
    }

    pub fn set_visible(overlay: Handle, visible: bool) {
        unsafe {
            let _ = ShowWindow(hwnd(overlay), if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    pub fn frame(window: Handle) -> Option<Rect> {
        let mut r = RECT::default();
        // Visible bounds (without DWM's invisible resize border).
        unsafe {
            DwmGetWindowAttribute(hwnd(window), DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).ok()?;
        }
        Some(rect(r))
    }

    pub fn client_origin(window: Handle) -> Option<(f32, f32)> {
        let mut p = POINT::default();
        unsafe { ClientToScreen(hwnd(window), &mut p).as_bool().then_some((p.x as f32, p.y as f32)) }
    }

    pub fn work_area(window: Handle) -> Option<Rect> {
        unsafe {
            let monitor = MonitorFromWindow(hwnd(window), MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(monitor, &mut info).as_bool().then(|| rect(info.rcWork))
        }
    }

    pub fn cursor() -> Option<(f32, f32)> {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p).ok()? };
        Some((p.x as f32, p.y as f32))
    }

    pub fn is_minimized(window: Handle) -> bool {
        unsafe { IsIconic(hwnd(window)).as_bool() }
    }

    pub fn set_shape(overlay: Handle, rects: &[Rect]) {
        use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_OR, SetWindowRgn};
        // The window region is measured from the window corner, not the client area.
        let (dx, dy) = client_offset(hwnd(overlay));
        unsafe {
            let region = CreateRectRgn(0, 0, 0, 0);
            for r in rects {
                let part = CreateRectRgn(r.left as i32 + dx, r.top as i32 + dy, r.right as i32 + dx, r.bottom as i32 + dy);
                CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(part.into());
            }
            // The region belongs to the system after SetWindowRgn succeeds; don't delete it. No
            // forced repaint: the window content is already drawn by GPUI, WM_PAINT only triggers an extra frame.
            if SetWindowRgn(hwnd(overlay), Some(region), false) == 0 {
                let _ = DeleteObject(region.into());
            }
        }
    }

    pub fn primary_button_down() -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
        // GetAsyncKeyState reads the physical buttons; if buttons are swapped, primary = right.
        let key = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
        unsafe { GetAsyncKeyState(key.0 as i32) < 0 }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Handle, Rect};
    pub fn attach(_: Handle, _: Handle) {}
    pub fn move_to(_: Handle, _: f32, _: f32) {}
    pub fn resize(_: Handle, _: f32, _: f32) {}
    pub fn set_visible(_: Handle, _: bool) {}
    pub fn frame(_: Handle) -> Option<Rect> {
        None
    }
    pub fn client_origin(_: Handle) -> Option<(f32, f32)> {
        None
    }
    pub fn work_area(_: Handle) -> Option<Rect> {
        None
    }
    pub fn cursor() -> Option<(f32, f32)> {
        None
    }
    pub fn is_minimized(_: Handle) -> bool {
        false
    }
    pub fn set_shape(_: Handle, _: &[Rect]) {}
    pub fn primary_button_down() -> bool {
        false
    }
}

/// Make `overlay` owned by `owner`: always right above it, doesn't steal focus, disappears
/// when `owner` is minimized.
pub fn attach(overlay: Handle, owner: Handle) {
    imp::attach(overlay, owner)
}

/// Move the top-left corner of the overlay's client area. Its size is unchanged (see [`resize`]).
pub fn move_to(overlay: Handle, x: f32, y: f32) {
    imp::move_to(overlay, x, y)
}

/// Resize the overlay's client area (physical px), top-left corner stays put. The OS immediately
/// sends `WM_SIZE` to GPUI, so don't call this inside a GPUI update (the App is borrowed,
/// the new size gets lost); schedule it through the executor like GPUI's `Window::resize`.
pub fn resize(overlay: Handle, width: f32, height: f32) {
    imp::resize(overlay, width, height)
}

/// Show (without taking focus) or hide the overlay.
pub fn set_visible(overlay: Handle, visible: bool) {
    imp::set_visible(overlay, visible)
}

/// Visible window bounds. `None` on OSes not yet supported.
pub fn frame(window: Handle) -> Option<Rect> {
    imp::frame(window)
}

/// Point (0, 0) of the window's client area on screen.
pub fn client_origin(window: Handle) -> Option<(f32, f32)> {
    imp::client_origin(window)
}

/// Work area of the monitor the window is on (screen without the taskbar).
pub fn work_area(window: Handle) -> Option<Rect> {
    imp::work_area(window)
}

/// Mouse position on screen.
pub fn cursor() -> Option<(f32, f32)> {
    imp::cursor()
}

pub fn is_minimized(window: Handle) -> bool {
    imp::is_minimized(window)
}

/// Overlay shape (rectangles relative to the client area's top-left corner, physical px): outside this shape
/// the window isn't drawn and clicks pass through to the window below.
pub fn set_shape(overlay: Handle, rects: &[Rect]) {
    imp::set_shape(overlay, rects)
}

/// Primary mouse button is currently pressed (anywhere on screen).
pub fn primary_button_down() -> bool {
    imp::primary_button_down()
}
