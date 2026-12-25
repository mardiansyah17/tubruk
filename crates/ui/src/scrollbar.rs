//! Vertical scroll bar for `gpui::list`.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, HitboxBehavior, IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Rgba, Styled, Window,
    canvas, fill, point, px, size,
};

/// Track width, same as the editor scroll bar.
const WIDTH: f32 = 14.;

/// A drag in progress: mouse y position and scroll at the start. Stored by the view owner
/// (persists across renders).
#[derive(Clone, Default)]
pub(crate) struct Drag(Rc<Cell<Option<(Pixels, f32)>>>);

pub(crate) struct Colors {
    pub thumb: Rgba,
    pub hover: Rgba,
    pub active: Rgba,
}


/// The real scroll limit of a `list`: `max_offset_for_scrollbar` does not count list padding
/// (`padding` = top + bottom), even though scrolling reaches it. Content shorter than the viewport
/// is clamped to 0 there, so its height is summed from the items (all already measured).
pub(crate) fn list_max(list: &ListState, padding: f32) -> f32 {
    let max = f32::from(list.max_offset_for_scrollbar().y);
    if max > 0. {
        return max + padding;
    }
    let items: f32 = (0..list.item_count()).filter_map(|ix| list.bounds_for_item(ix)).map(|b| f32::from(b.size.height)).sum();
    (items + padding - f32::from(list.viewport_bounds().size.height)).max(0.)
}

/// Overlay as tall as its parent (the `relative` one, list-sized) at the right edge. Not shown
/// when the content fits. `padding`: top + bottom list padding, which scrolls along but is not
/// counted by `max_offset_for_scrollbar` (without it the thumb at the end doesn't reach the bottom).
/// `on_scroll`: called when the bar moves the list (the list's own scroll handler only hears the wheel).
pub(crate) fn vertical(list: ListState, drag: Drag, padding: f32, colors: Colors, on_scroll: impl Fn(&mut Window, &mut App) + Clone + 'static) -> impl IntoElement {
    canvas(
        |track, window, _| window.insert_hitbox(track, HitboxBehavior::Normal),
        move |track, hitbox, window, _| {
            let h = f32::from(track.size.height);
            let (max, scroll) = (list_max(&list, padding), -f32::from(list.scroll_px_offset_for_scrollbar().y));
            let Some((top, height)) = crate::editor_view::scrollbar_thumb(h, h + max, max, scroll) else { return };
            let thumb = Bounds::new(point(track.left() + px(3.), track.top() + px(top)), size(track.size.width - px(6.), px(height)));
            let hovered = hitbox.is_hovered(window);
            let color = match (drag.0.get().is_some(), hovered) {
                (true, _) => colors.active,
                (false, true) => colors.hover,
                (false, false) => colors.thumb,
            };
            window.paint_quad(fill(thumb, color));
            match drag.0.get() {
                Some(_) => window.set_window_cursor_style(CursorStyle::Arrow),
                None => window.set_cursor_style(CursorStyle::Arrow, &hitbox),
            }
            let view = window.current_view();
            // New scroll = initial scroll + mouse delta, times the content-per-track-px ratio.
            let per_px = max / (h - height).max(1.);
            {
                let (drag, list, on_scroll) = (drag.clone(), list.clone(), on_scroll.clone());
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !hitbox.is_hovered(window) {
                        return;
                    }
                    let mut start = scroll;
                    if !thumb.contains(&e.position) {
                        // Click on the track: thumb center to the click position.
                        let at = f32::from(e.position.y - track.top()) - height / 2.;
                        start = (at * per_px).clamp(0., max);
                        list.set_offset_from_scrollbar(point(px(0.), px(-start)));
                        on_scroll(window, cx);
                    }
                    // Content height is frozen while dragging (newly measured items don't shift the thumb).
                    list.scrollbar_drag_started();
                    drag.0.set(Some((e.position.y, start)));
                    cx.stop_propagation();
                    cx.notify(view);
                });
            }
            {
                let (drag, list) = (drag.clone(), list.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    match drag.0.get() {
                        Some((y0, s0)) if e.pressed_button == Some(MouseButton::Left) => {
                            let s = (s0 + f32::from(e.position.y - y0) * per_px).clamp(0., max);
                            list.set_offset_from_scrollbar(point(px(0.), px(-s)));
                            on_scroll(window, cx);
                            cx.notify(view);
                        }
                        // Button released outside the window.
                        Some(_) => {
                            drag.0.set(None);
                            list.scrollbar_drag_ended();
                            cx.notify(view);
                        }
                        // Hover color only changes when the mouse enters/leaves the track.
                        None if hitbox.is_hovered(window) != hovered => cx.notify(view),
                        None => {}
                    }
                });
            }
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && drag.0.take().is_some() {
                    list.scrollbar_drag_ended();
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .right_0()
    .h_full()
    .w(px(WIDTH))
}
