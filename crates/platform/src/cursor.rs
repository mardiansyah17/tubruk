//! Hand cursors for things that can be dragged (Windows). Windows has no open or closed hand, so GPUI shows an
//! arrow for both; here they are drawn at the system cursor size and set from a window procedure in front of GPUI's.

use std::cell::Cell;
use std::sync::OnceLock;

use gpui::CursorStyle;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    /// The hand to show now; `None` = GPUI's own cursor.
    static HAND: Cell<Option<HCURSOR>> = const { Cell::new(None) };
    /// The window the mouse was last seen in.
    static HOVERED: Cell<Option<HWND>> = const { Cell::new(None) };
    /// GPUI's window procedure (all its windows share one class).
    static GPUI_PROC: Cell<WNDPROC> = const { Cell::new(None) };
}

/// Put our window procedure in front of a window GPUI just created.
pub(crate) fn attach(hwnd: HWND) {
    unsafe {
        let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, window_proc as *const () as isize);
        if old != 0 {
            GPUI_PROC.set(std::mem::transmute::<isize, WNDPROC>(old));
        }
    }
}

/// Follow GPUI's cursor style; call after GPUI has handled it. `visible` = not hidden while typing.
pub(crate) fn set(style: CursorStyle, visible: bool) {
    let hand = match style {
        CursorStyle::OpenHand => load(false),
        CursorStyle::ClosedHand => load(true),
        _ => None,
    };
    if HAND.replace(hand) == hand || !visible {
        return;
    }
    // Applied right away: Windows only asks for the cursor when the mouse moves, and not at all while a button is
    // held (GPUI captures the mouse). Posted, so it runs after GPUI's own message about the new style.
    if let Some(hwnd) = HOVERED.get() {
        let lparam = LPARAM(((WM_MOUSEMOVE << 16) | HTCLIENT) as isize);
        unsafe { _ = PostMessageW(Some(hwnd), WM_SETCURSOR, WPARAM(hwnd.0 as usize), lparam) };
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SETCURSOR => {
                HOVERED.set(Some(hwnd));
                // The resize borders keep their arrows.
                let border = (HTLEFT..=HTBOTTOMRIGHT).contains(&(lparam.0 as u32 & 0xffff));
                if let Some(hand) = HAND.get().filter(|_| !border && IsWindowEnabled(hwnd).as_bool()) {
                    SetCursor(Some(hand));
                    return LRESULT(1);
                }
            }
            WM_NCDESTROY if HOVERED.get() == Some(hwnd) => HOVERED.set(None),
            _ => {}
        }
        CallWindowProcW(GPUI_PROC.get(), hwnd, msg, wparam, lparam)
    }
}

/// The hand cursor, made once and kept for the life of the process.
fn load(closed: bool) -> Option<HCURSOR> {
    static HANDS: [OnceLock<isize>; 2] = [OnceLock::new(), OnceLock::new()];
    let handle = *HANDS[usize::from(closed)].get_or_init(|| create(closed).map_or(0, |c| c.0 as isize));
    (handle != 0).then_some(HCURSOR(handle as *mut _))
}

fn create(closed: bool) -> Option<HCURSOR> {
    unsafe {
        let size = GetSystemMetrics(SM_CXCURSOR).max(16);
        let pixels = draw(closed, size as usize);
        // Transparency comes from the alpha channel; the mask is required but all zero.
        let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
        let color = CreateBitmap(size, size, 1, 32, Some(pixels.as_ptr().cast()));
        let mask = CreateBitmap(size, size, 1, 1, Some(mask.as_ptr().cast()));
        let info = ICONINFO { fIcon: false.into(), xHotspot: size as u32 / 2, yHotspot: size as u32 / 2, hbmMask: mask, hbmColor: color };
        let cursor = CreateIconIndirect(&info).ok();
        _ = DeleteObject(color.into());
        _ = DeleteObject(mask.into());
        cursor.map(|c| HCURSOR(c.0))
    }
}

/// White hand with a black outline as straight-alpha BGRA, `size` pixels square, from the distance to its shapes
/// (sharp at every cursor size). Coordinates below are on a 32 unit grid, the hot spot in the middle.
fn draw(closed: bool, size: usize) -> Vec<u8> {
    const OUTLINE: f32 = 1.15;
    /// Fingers: x at the root, x and y of the tip.
    const OPEN: [(f32, f32, f32); 4] = [(12.1, 10.2, 10.4), (15.0, 14.4, 7.6), (18.0, 18.5, 8.0), (20.9, 22.4, 10.8)];
    const CLOSED: [(f32, f32, f32); 4] = [(11.7, 11.7, 13.2), (14.8, 14.8, 12.2), (17.9, 17.9, 12.4), (21.0, 21.0, 13.6)];
    let scale = size as f32 / 32.;
    let fingers = if closed { &CLOSED } else { &OPEN };
    // Thumb from the palm to its tip.
    let thumb = if closed { ((13., 19.6), (10.2, 17.6)) } else { ((13.5, 21.), (8.3, 16.6)) };
    let distance = |x: f32, y: f32| {
        // Palm: a box with round corners.
        let (dx, dy) = ((x - 16.35).abs() - 2.2, (y - 19.8).abs() - 0.7);
        let palm = dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - 4.;
        let thumb = segment((x, y), thumb.0, thumb.1) - 1.35;
        fingers.iter().map(|&(root, tip, top)| segment((x, y), (root, 18.), (tip, top)) - 1.05).fold(palm.min(thumb), f32::min)
    };
    let mut out = Vec::with_capacity(size * size * 4);
    for i in 0..size * size {
        let d = distance(((i % size) as f32 + 0.5) / scale, ((i / size) as f32 + 0.5) / scale);
        let cover = |d: f32| (0.5 - d * scale).clamp(0., 1.);
        let (white, alpha) = (cover(d), cover(d - OUTLINE));
        let level = if alpha > 0. { (white / alpha * 255.).round() as u8 } else { 0 };
        out.extend([level, level, level, (alpha * 255.).round() as u8]);
    }
    out
}

/// Distance from `p` to the line segment `a`–`b`.
fn segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (pa, ba) = ((p.0 - a.0, p.1 - a.1), (b.0 - a.0, b.1 - a.1));
    let t = ((pa.0 * ba.0 + pa.1 * ba.1) / (ba.0 * ba.0 + ba.1 * ba.1)).clamp(0., 1.);
    (pa.0 - ba.0 * t).hypot(pa.1 - ba.1 * t)
}

#[cfg(test)]
mod tests {
    use super::{attach, draw, load, set};
    use gpui::CursorStyle;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    #[test]
    fn hand_replaces_the_cursor_until_the_style_changes() {
        unsafe {
            // Never shown: only its messages matter.
            let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 10, 10, None, None, None, None).unwrap();
            let ask = |hit: u32| SendMessageW(hwnd, WM_SETCURSOR, Some(WPARAM(hwnd.0 as usize)), Some(LPARAM(hit as isize)));
            // Handles the posted request, as the message loop does while the mouse is held still.
            let pump = || {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            };
            attach(hwnd);
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap();
            SetCursor(Some(arrow));
            ask(HTCLIENT);
            set(CursorStyle::ClosedHand, true);
            pump();
            assert_eq!(Some(GetCursor()), load(true), "shown without a mouse move");
            SetCursor(Some(arrow));
            ask(HTLEFT);
            assert_ne!(Some(GetCursor()), load(true), "resize borders keep their arrows");
            ask(HTCLIENT);
            assert_eq!(Some(GetCursor()), load(true));
            set(CursorStyle::Arrow, true);
            SetCursor(Some(arrow));
            ask(HTCLIENT);
            assert_eq!(GetCursor(), arrow, "back to GPUI's cursor");
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn hands_are_drawn_at_every_size() {
        for size in [32, 48, 96] {
            let height = |closed: bool| {
                let px = draw(closed, size);
                let at = |x: usize, y: usize| &px[(y * size + x) * 4..][..4];
                assert_eq!(at(size / 2, size * 5 / 8), [255; 4], "white palm");
                assert_eq!(at(0, 0)[3], 0, "transparent corner");
                assert!(px.chunks(4).any(|p| p == [0, 0, 0, 255]), "black outline");
                (0..size).filter(|y| (0..size).any(|x| at(x, *y)[3] > 0)).count()
            };
            assert!(height(true) < height(false), "the closed hand has its fingers pulled in");
        }
        assert!(load(true).is_some() && load(false).is_some() && load(true) != load(false));
        if let Ok(dir) = std::env::var("CURSOR_OUT") {
            for closed in [false, true] {
                std::fs::write(format!("{dir}/hand-{closed}.bgra"), draw(closed, 32)).unwrap();
                std::fs::write(format!("{dir}/hand-{closed}-x4.bgra"), draw(closed, 128)).unwrap();
            }
        }
    }
}
