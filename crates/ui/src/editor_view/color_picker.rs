//! Color picker for color swatches (`textDocument/documentColor`), like VS Code: a
//! saturation/brightness box, hue and opacity sliders (horizontal, round handles), original vs
//! current color swatch, then the color text + hex/opacity values. Every change is sent to the workspace
//! (`EditorEvent::ColorChanged`), which requests `textDocument/colorPresentation` and then replaces the color
//! text via `EditorView::apply_color_presentation`. Clicking the color text below = next
//! presentation (`#hex`, `rgb()`, `hsl()`), clicking the left half of the swatch (original color) = revert.

// ponytail: every color change is one undo step (VS Code also applies directly, but
// merges the steps); merge them via a dedicated EditKind if it becomes annoying.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, AnyElement, BoxShadow, Bounds, Context, Entity, Focusable, Subscription, Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    Pixels, Point, Rgba, Task, Window, StatefulInteractiveElement, Styled, anchored, canvas, deferred, div, linear_color_stop, linear_gradient, point, px, rgba,
};
use gpui::prelude::FluentBuilder;

use crate::icons::{Icon, icon};
use crate::anim;

use super::{CollapseCursors, EditorEvent, EditorView, Newline};

/// Width of the picker content; the saturation/brightness box is this wide.
const WIDTH: f32 = 232.;
const SQUARE_H: f32 = 148.;
/// Handle diameter and slider track height.
const KNOB: f32 = 14.;
const TRACK: f32 = 10.;
/// Side of the original/current swatch: as tall as two sliders plus the gap.
const SWATCH: f32 = KNOB * 2. + 6.;
const RADIUS: f32 = 5.;

/// Color in HSV + alpha, all 0..=1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Hsva {
    pub(crate) h: f32,
    pub(crate) s: f32,
    pub(crate) v: f32,
    pub(crate) a: f32,
}

impl Hsva {
    pub(crate) fn from_rgba(c: Rgba) -> Self {
        let max = c.r.max(c.g).max(c.b);
        let min = c.r.min(c.g).min(c.b);
        let d = max - min;
        let h = if d == 0. {
            0.
        } else if max == c.r {
            ((c.g - c.b) / d).rem_euclid(6.)
        } else if max == c.g {
            (c.b - c.r) / d + 2.
        } else {
            (c.r - c.g) / d + 4.
        } / 6.;
        Self { h, s: if max == 0. { 0. } else { d / max }, v: max, a: c.a }
    }

    pub(crate) fn to_rgba(self) -> Rgba {
        let h = self.h.rem_euclid(1.) * 6.;
        let c = self.v * self.s;
        let x = c * (1. - (h % 2. - 1.).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.),
            1 => (x, c, 0.),
            2 => (0., c, x),
            3 => (0., x, c),
            4 => (x, 0., c),
            _ => (c, 0., x),
        };
        let m = self.v - c;
        Rgba { r: r + m, g: g + m, b: b + m, a: self.a }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Square,
    Hue,
    Alpha,
}

pub(crate) struct ColorPicker {
    /// Range of the color text in the document, valid for text version `version`.
    pub(crate) range: Range<usize>,
    pub(crate) version: u64,
    color: Hsva,
    original: Rgba,
    restoring: Option<anim::Closing<Rgba>>,
    menu_open: Rc<Cell<bool>>,
    /// The current color text, and which presentation is in use (`None` = the one with the same format
    /// as the original color text, like VS Code's `guessColorPresentation`).
    label: String,
    pub(crate) presentation: Option<usize>,
    original_text: String,
    drag: Option<Part>,
    /// Editable hex text box; its content is applied as soon as it becomes a valid hex code.
    hex: Entity<EditorView>,
    hex_written: String,
    _hex_changed: Subscription,
    _hex_copied: Subscription,
    copied: Option<Task<()>>,
    /// Areas of the box, hue strip, and opacity strip when last painted.
    bounds: Rc<Cell<[Bounds<Pixels>; 3]>>,
}

impl EditorView {
    /// Open the picker for color `color` at `range` (current text); `hex` = an empty input for
    /// the hex code.
    pub(crate) fn open_color_picker(&mut self, range: Range<usize>, color: Rgba, hex: Entity<EditorView>, menu_open: Rc<Cell<bool>>, cx: &mut Context<Self>) {
        let label = self.editor.buffer().slice(range.start, range.end);
        self.hover = None;
        let original_text = label.clone();
        hex.update(cx, |h, cx| {
            h.use_ui_font(self.font.family.clone(), 11.5, cx);
            h.set_text(&hex_text(color), cx);
            // Cursor at the start: the input has no width yet when filled, autoscrolling to the end would
            // scroll its text out of view.
            h.select_range(0..0, cx);
        });
        // User typing that already forms a 6/8-digit code replaces the color immediately. Short forms
        // (`#f80`) are only applied on Enter: `#455`/`#4555` also appear midway through typing
        // `#45556C`, the color must not flicker. Text filled in by the picker itself
        // (`hex_written`) isn't processed again.
        let hex_changed = cx.observe(&hex, |this, hex, cx| {
            let text = hex.read(cx).text();
            if this.color_picker.as_ref().is_some_and(|p| text != p.hex_written) && matches!(hex_digits(&text), 6 | 8) {
                this.apply_hex(&text, cx);
            }
        });
        let hex_copied = cx.subscribe(&hex, |this, _, event, cx| {
            if !matches!(event, EditorEvent::Copied) {
                return;
            }
            if let Some(p) = &mut this.color_picker {
                p.copied = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(700)).await;
                    this.update(cx, |this, cx| {
                        if let Some(p) = &mut this.color_picker {
                            p.copied = None;
                            cx.notify();
                        }
                    }).ok();
                }));
                cx.notify();
            }
        });
        self.color_closed = None;
        self.color_picker = Some(ColorPicker {
            range,
            version: self.editor.version(),
            color: Hsva::from_rgba(color),
            original: color,
            restoring: None,
            menu_open,
            label,
            presentation: None,
            original_text,
            drag: None,
            hex_written: hex_text(color),
            hex,
            _hex_changed: hex_changed,
            _hex_copied: hex_copied,
            copied: None,
            bounds: Rc::default(),
        });
        cx.notify();
    }

    /// Color presentation from the server for text version `version`: replace the color text, the picker
    /// follows to point at the new text. Ignored if the document has changed some other way.
    pub(crate) fn apply_color_presentation(&mut self, version: u64, range: Range<usize>, text: String, index: usize, cx: &mut Context<Self>) {
        if self.color_picker.is_none() {
            // The picker is already closed: its last change is still applied once.
            if self.color_closed.take().is_some_and(|(_, v)| v == version && self.editor.version() == version)
                && self.editor.buffer().slice(range.start, range.end) != text
            {
                self.editor.apply_edits(vec![(range, text)]);
                cx.notify();
            }
            return;
        }
        let Some(picker) = self.color_picker.as_ref().filter(|p| p.version == version && self.editor.version() == version) else { return };
        let keep = picker.range.clone();
        if self.editor.buffer().slice(range.start, range.end) != text {
            self.editor.apply_edits(vec![(range.clone(), text.clone())]);
        }
        let picker = self.color_picker.as_mut().unwrap();
        // Server edits usually cover exactly the color range; if wider, the old range is used.
        picker.range = if range == keep { range.start..range.start + text.chars().count() } else { keep };
        picker.version = self.editor.version();
        picker.label = text;
        picker.presentation = Some(index);
        cx.notify();
    }

    /// Apply hex code `text` if valid (from the hex box).
    fn apply_hex(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(color) = parse_hex(text) else { return };
        let Some(p) = &mut self.color_picker else { return };
        p.hex_written = text.to_string();
        if p.color.to_rgba() != color {
            p.restoring = None;
            p.color = Hsva::from_rgba(color);
            self.emit_color(cx);
        }
    }

    /// Enter/Esc from the hex box: Enter applies a short form not yet applied; both
    /// close the picker and return focus to the editor.
    fn finish_hex(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        if apply && let Some(text) = self.color_picker.as_ref().map(|p| p.hex.read(cx).text()) {
            self.apply_hex(&text, cx);
        }
        self.close_color_picker(cx);
        window.focus(&self.focus_handle, cx);
    }

    pub(crate) fn close_color_picker(&mut self, cx: &mut Context<Self>) -> bool {
        let picker = self.color_picker.take();
        let open = picker.is_some();
        self.color_closed = picker.map(|p| (p.range, p.version));
        if open {
            cx.notify();
        }
        open
    }

    fn emit_color(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.color_picker else { return };
        cx.emit(EditorEvent::ColorChanged {
            range: p.range.clone(),
            version: p.version,
            color: p.color.to_rgba(),
            presentation: p.presentation,
            original: p.original_text.clone(),
        });
        cx.notify();
    }

    /// Fill the hex box with the current color (after dragging/reverting).
    fn sync_hex(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.color_picker else { return };
        let text = hex_text(p.color.to_rgba());
        if text != p.hex_written {
            p.hex_written = text.clone();
            p.hex.update(cx, |h, cx| {
                h.set_text(&text, cx);
                h.select_range(0..0, cx);
            });
        }
    }

    fn picker_press(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(p) = &mut self.color_picker else { return };
        let bounds = p.bounds.get();
        p.drag = [Part::Square, Part::Hue, Part::Alpha].into_iter().zip(bounds).find(|(_, b)| b.contains(&position)).map(|(part, _)| part);
        self.picker_drag(position, cx);
    }

    fn picker_release(&mut self, cx: &mut Context<Self>) {
        if self.color_picker.as_mut().is_some_and(|p| p.drag.take().is_some()) {
            cx.notify();
        }
    }

    fn picker_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(p) = &mut self.color_picker else { return };
        let Some(part) = p.drag else { return };
        p.restoring = None;
        let [square, hue, alpha] = p.bounds.get();
        let frac = |v: Pixels, start: Pixels, len: Pixels| ((v - start) / len).clamp(0., 1.);
        match part {
            Part::Square => {
                p.color.s = frac(position.x, square.left(), square.size.width);
                p.color.v = 1. - frac(position.y, square.top(), square.size.height);
            }
            Part::Hue => p.color.h = frac(position.x, hue.left(), hue.size.width).min(0.9999),
            Part::Alpha => p.color.a = frac(position.x, alpha.left(), alpha.size.width),
        }
        self.sync_hex(cx);
        self.emit_color(cx);
    }

    pub(super) fn render_color_picker(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.color_picker.as_ref()?;
        let origin = self.point_for_offset(p.range.start)?;
        let colors = self.colors;
        let current: Hsla = p.color.to_rgba().into();
        let displayed = p.restoring.as_ref()
            .filter(|_| !cx.reduce_motion())
            .and_then(|restore| restore.now().map(|t| {
                self.animate(window);
                Hsla::from(anim::mix(p.color.to_rgba(), restore.value, t * t))
            }))
            .unwrap_or(current);
        let opaque: Hsla = Hsva { a: 1., ..p.color }.to_rgba().into();
        let pure: Hsla = Hsva { s: 1., v: 1., a: 1., ..p.color }.to_rgba().into();
        let (white, black) = (gpui::white(), gpui::black());
        let store = |i: usize| {
            let cell = p.bounds.clone();
            canvas(
                move |b, _, _| {
                    let mut all = cell.get();
                    all[i] = b;
                    cell.set(all);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        // Round handle: white ring, filled with the color it represents, a shadow so it reads on
        // both light and dark colors.
        let knob = |x: f32, y: f32, fill: Hsla| {
            div()
                .absolute()
                .left(px(x - KNOB / 2.))
                .top(px(y - KNOB / 2.))
                .size(px(KNOB))
                .rounded_full()
                .border_2()
                .border_color(white)
                .bg(fill)
                .shadow(vec![
                    BoxShadow { color: black.opacity(0.35), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(1.), inset: false },
                    BoxShadow { color: black.opacity(0.3), offset: point(px(0.), px(1.)), blur_radius: px(3.), spread_radius: px(0.), inset: false },
                ])
        };
        // Box: pure hue color, white → transparent to the right, transparent → black downward.
        let square = div()
            .relative()
            .cursor_crosshair()
            .w(px(WIDTH))
            .h(px(SQUARE_H))
            .rounded(px(RADIUS))
            .bg(pure)
            .child(div().absolute().size_full().rounded(px(RADIUS)).bg(linear_gradient(90., linear_color_stop(white, 0.), linear_color_stop(white.opacity(0.), 1.))))
            .child(div().absolute().size_full().rounded(px(RADIUS)).bg(linear_gradient(180., linear_color_stop(black.opacity(0.), 0.), linear_color_stop(black, 1.))))
            .child(knob(p.color.s * WIDTH, (1. - p.color.v) * SQUARE_H, opaque))
            .child(store(0));
        // Horizontal slider: round track in the middle of a row as tall as the handle; click area = the whole row.
        let slider_w = WIDTH - SWATCH - 10.;
        let track_top = (KNOB - TRACK) / 2.;
        let track = || div().absolute().left_0().top(px(track_top)).w(px(slider_w)).h(px(TRACK)).rounded(px(TRACK / 2.));
        let segment = slider_w / 6.;
        let hue_at = |i: usize| -> Hsla { Hsva { h: i as f32 / 6., s: 1., v: 1., a: 1. }.to_rgba().into() };
        let hue = div()
            .relative()
            .cursor_ew_resize()
            .w(px(slider_w))
            .h(px(KNOB))
            .child(track().overflow_hidden().flex().children((0..6).map(|i| {
                let piece = div().h_full().w(px(segment)).bg(linear_gradient(90., linear_color_stop(hue_at(i), 0.), linear_color_stop(hue_at(i + 1), 1.)));
                // Rounded track ends: the first/last segment is rounded too.
                match i {
                    0 => piece.rounded_l(px(TRACK / 2.)),
                    5 => piece.rounded_r(px(TRACK / 2.)),
                    _ => piece,
                }
            })))
            .child(knob(p.color.h * slider_w, KNOB / 2., pure))
            .child(store(1));
        let alpha = div()
            .relative()
            .cursor_ew_resize()
            .w(px(slider_w))
            .h(px(KNOB))
            .child(track().child(checker(slider_w, TRACK, TRACK / 2.)))
            .child(track().bg(linear_gradient(90., linear_color_stop(opaque.opacity(0.), 0.), linear_color_stop(opaque, 1.))))
            .child(knob(p.color.a * slider_w, KNOB / 2., current))
            .child(store(2));
        // Swatch: original color on the left (click = revert), current color on the right; a checkerboard beneath
        // so opacity is visible.
        let swatch = div()
            .relative()
            .flex_none()
            .size(px(SWATCH))
            .rounded(px(RADIUS))
            .child(checker(SWATCH, SWATCH, 5.))
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(colors.widget_border)
                    .child(
                        div()
                            .id("color-picker-original")
                            .w_1_2()
                            .h_full()
                            .rounded_l(px(RADIUS))
                            .bg(Hsla::from(p.original))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(p) = &mut this.color_picker {
                                    let original = Hsva::from_rgba(p.original);
                                    if p.color != original && !cx.reduce_motion() {
                                        p.restoring = Some(anim::Closing::new(p.color.to_rgba()));
                                    }
                                    p.color = original;
                                }
                                this.sync_hex(cx);
                                this.emit_color(cx);
                            })),
                    )
                    .child(div().w_1_2().h_full().rounded_r(px(RADIUS)).bg(displayed)),
            );
        let controls = div().flex().items_center().gap(px(10.)).child(swatch).child(div().flex().flex_col().gap(px(6.)).child(hue).child(alpha));
        // Bottom row: the color text in the document (click = next format) and the hex value + opacity.
        let hex_focused = p.hex.focus_handle(cx).contains_focused(window, cx);
        let hex = div()
            .relative()
            .w(px(84.))
            .h(px(26.))
            .flex()
            .items_center()
            .px(px(6.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(if hex_focused { colors.foreground.opacity(0.35) } else { colors.foreground.opacity(0.08) })
            .bg(colors.background)
            .child(div().w_full().h(px(18.)).overflow_hidden().child(p.hex.clone()))
            .when(p.copied.is_some(), |d| d.child(
                div().absolute().right(px(-4.)).top(px(-4.)).p(px(2.)).rounded_full().bg(colors.widget_background)
                    .child(icon(Icon::Check, 10., colors.foreground)),
            ));
        let chip_bg = colors.foreground.opacity(0.06);
        let format = div()
            .id("color-picker-label")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .h(px(26.))
            .px_2()
            .rounded(px(RADIUS))
            .bg(chip_bg)
            .hover(|d| d.bg(colors.foreground.opacity(0.11)))
            .cursor_pointer()
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(colors.foreground).child(p.label.clone()))
            .child(icon(Icon::Refresh, 12., colors.description))
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.color_picker {
                    p.presentation = Some(p.presentation.map_or(1, |i| i + 1));
                }
                this.emit_color(cx);
            }));
        let readout = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .text_color(colors.description)
            .child(hex)
            .child(div().w(px(34.)).text_right().child(format!("{}%", (p.color.a * 100.).round())));
        // Fixed width: long format text (`hwb(...)`) is truncated, the popup doesn't widen.
        let footer = div().w(px(WIDTH)).flex().items_center().gap_2().font(self.font.clone()).text_size(px(11.5)).child(format).child(readout);
        let popup = div()
            .id("color-picker")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(colors.widget_border)
            .bg(colors.widget_background)
            .shadow(vec![
                BoxShadow { color: black.opacity(0.28), offset: point(px(0.), px(8.)), blur_radius: px(24.), spread_radius: px(-4.), inset: false },
                BoxShadow { color: black.opacity(0.18), offset: point(px(0.), px(2.)), blur_radius: px(6.), spread_radius: px(0.), inset: false },
            ])
            .cursor_default()
            .when_some(p.drag, |d, part| {
                let style = if matches!(part, Part::Square) { gpui::CursorStyle::Crosshair } else { gpui::CursorStyle::ResizeLeftRight };
                d.child(crate::hold_cursor(style))
            })
            .child(square)
            .child(controls)
            .child(footer)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| this.picker_press(e.position, cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    this.picker_drag(e.position, cx);
                } else {
                    this.picker_release(cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.picker_release(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.picker_release(cx)))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.color_picker.as_ref().is_some_and(|p| !p.menu_open.get()) {
                    this.close_color_picker(cx);
                }
            }))
            // Enter/Esc in the hex box close the picker and return to the editor; don't let them bubble up to the
            // parent editor (Enter would insert a new line in the document).
            .on_action(cx.listener(|this, _: &Newline, window, cx| this.finish_hex(true, window, cx)))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.finish_hex(false, window, cx)));
        let popup = match cx.reduce_motion() {
            true => popup.into_any_element(),
            false => crate::anim::popup(popup, "color-picker-enter", -4., None),
        };
        let below = point(origin.x, origin.y + self.line_height() + px(4.));
        Some(deferred(anchored().position(below).anchor(Anchor::TopLeft).snap_to_window_with_margin(px(8.)).child(popup)).with_priority(2).into_any_element())
    }
}

/// `#RRGGBB`, or `#RRGGBBAA` if not fully opaque.
fn hex_text(c: Rgba) -> String {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    let rgb = format!("#{:02X}{:02X}{:02X}", byte(c.r), byte(c.g), byte(c.b));
    match byte(c.a) {
        255 => rgb,
        a => format!("{rgb}{a:02X}"),
    }
}

/// Number of hex digits in `text` (without `#`), 0 if there are other characters.
fn hex_digits(text: &str) -> usize {
    let digits = text.trim().trim_start_matches('#');
    if digits.chars().all(|c| c.is_ascii_hexdigit()) { digits.len() } else { 0 }
}

/// Hex code typed by the user: `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA` (`#` may be omitted).
fn parse_hex(text: &str) -> Option<Rgba> {
    let digits = text.trim().trim_start_matches('#');
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let nibble = |i: usize| u8::from_str_radix(&digits[i..i + 1], 16).ok().map(|v| v * 17);
    let pair = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    let [r, g, b, a] = match digits.len() {
        3 => [nibble(0)?, nibble(1)?, nibble(2)?, 255],
        4 => [nibble(0)?, nibble(1)?, nibble(2)?, nibble(3)?],
        6 => [pair(0)?, pair(2)?, pair(4)?, 255],
        8 => [pair(0)?, pair(2)?, pair(4)?, pair(6)?],
        _ => return None,
    };
    let f = |v: u8| v as f32 / 255.;
    Some(Rgba { r: f(r), g: f(g), b: f(b), a: f(a) })
}

/// A `w`×`h` checkerboard (cells of `cell`) beneath transparent colors. Dark cells in the corners are skipped
/// so the container's rounded corners aren't painted over (GPUI content masks are rectangular only).
fn checker(w: f32, h: f32, cell: f32) -> gpui::Div {
    let (cols, rows) = ((w / cell).ceil() as usize, (h / cell).ceil() as usize);
    let dark = Hsla::from(rgba(0xC8CCD4FF));
    div().absolute().top_0().left_0().w(px(w)).h(px(h)).rounded(px(cell.min(RADIUS))).bg(rgba(0xF4F5F7FF)).children(
        (0..rows)
            .flat_map(move |r| (0..cols).map(move |c| (r, c)))
            .filter(move |&(r, c)| (r + c) % 2 == 1 && !((r == 0 || r + 1 == rows) && (c == 0 || c + 1 == cols)))
            .map(move |(r, c)| {
                let (x, y) = (c as f32 * cell, r as f32 * cell);
                div().absolute().left(px(x)).top(px(y)).w(px(cell.min(w - x))).h(px(cell.min(h - y))).bg(dark)
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::{Hsva, hex_digits, hex_text, parse_hex};
    use gpui::Rgba;

    #[test]
    fn hex_input_parses_short_long_and_alpha() {
        let c = |r: f32, g: f32, b: f32, a: f32| Some(Rgba { r: r / 255., g: g / 255., b: b / 255., a: a / 255. });
        assert_eq!(parse_hex("#45556C"), c(69., 85., 108., 255.));
        assert_eq!(parse_hex("45556c"), c(69., 85., 108., 255.));
        assert_eq!(parse_hex("#f80"), c(255., 136., 0., 255.));
        assert_eq!(parse_hex("#f808"), c(255., 136., 0., 136.));
        assert_eq!(parse_hex("#45556C80"), c(69., 85., 108., 128.));
        for bad in ["", "#", "#45", "#45556", "#zzzzzz", "#45556C8"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
        assert_eq!(hex_text(parse_hex("#45556C80").unwrap()), "#45556C80");
        assert_eq!((hex_digits("#45556C"), hex_digits("455"), hex_digits("#45z")), (6, 3, 0));
        assert_eq!(hex_text(parse_hex("#45556C").unwrap()), "#45556C");
    }

    #[test]
    fn hsv_round_trip() {
        for c in [
            Rgba { r: 1., g: 0., b: 0., a: 1. },
            Rgba { r: 0.2, g: 0.6, b: 0.4, a: 0.5 },
            Rgba { r: 0.1, g: 0.1, b: 0.9, a: 1. },
            Rgba { r: 0.5, g: 0.5, b: 0.5, a: 1. },
        ] {
            let back = Hsva::from_rgba(c).to_rgba();
            for (a, b) in [(c.r, back.r), (c.g, back.g), (c.b, back.b), (c.a, back.a)] {
                assert!((a - b).abs() < 1e-5, "{c:?} → {back:?}");
            }
        }
        let red = Hsva::from_rgba(Rgba { r: 1., g: 0., b: 0., a: 1. });
        assert_eq!((red.h, red.s, red.v), (0., 1., 1.));
    }
}
