//! Image tab (also the SVG preview): the picture fills the tab and is looked at through a [`Camera`] that zooms and
//! pans smoothly. Pan with the mouse (hold Space, the middle button, or just drag), the wheel, two fingers or the arrow keys;
//! while part of the picture is out of view a small map shows where you are. One slim bar holds the facts and zoom.
//! With the color picker on (I) a loupe follows the mouse and a click copies the color under it.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, BorderStyle, ClipboardItem, Context, CursorStyle, Div, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point,
    RenderImage, Rgba, ScrollDelta, ScrollEvent, Stateful, Window, canvas, div, point, prelude::*, px, size,
};

use super::{AnimatedImage, AssetView, Picture, PictureLoader, extension, fit_scale, format_size, fraction_at, paint_backdrop, slider};
use crate::anim::{self, Glide};
use crate::icons::{Icon, icon};

/// Zoom range, and where the buttons and keys stop.
const MIN: f32 = 0.05;
const MAX: f32 = 32.;
const STOPS: [f32; 17] = [0.05, 0.1, 0.15, 0.25, 0.33, 0.5, 0.67, 1., 1.5, 2., 3., 4., 6., 8., 12., 16., 32.];
/// Free space around a fitted picture.
const MARGIN: f32 = 24.;
const BAR: f32 = 36.;
const ZOOM_TIME: Duration = Duration::from_millis(260);
/// How long a pan keeps going (time constant, seconds): after a flick, and to smooth out wheel notches and keys.
const FLICK: f32 = 0.16;
const NOTCH: f32 = 0.05;
/// Largest side of the map.
const MAP: (f32, f32) = (156., 112.);
/// Pixels drawn one by one at most; above it the GPU's smoothing is used.
const MAX_CRISP: usize = 40_000;
/// Loupe of the color picker: pixels per side (odd, one is in the middle), their size, and the height of the code below.
const LOUPE: usize = 11;
const LOUPE_CELL: f32 = 10.;
const LOUPE_TEXT: f32 = 26.;

/// Color picker: while it is on, a click takes the color under the mouse instead of moving the picture.
#[derive(Default)]
pub(super) struct Picker {
    on: bool,
    /// Last color taken (RGBA).
    color: Option<[u8; 4]>,
    /// How it was copied last, and the next one will be.
    format: Format,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Format {
    #[default]
    Hex,
    Rgb,
    Hsl,
}

impl Format {
    const ALL: [Self; 3] = [Self::Hex, Self::Rgb, Self::Hsl];

    /// `color` (RGBA) the way CSS writes it.
    fn text(self, [r, g, b, a]: [u8; 4]) -> String {
        let alpha = (f32::from(a) / 2.55).round() / 100.;
        match self {
            Self::Hex if a == 255 => format!("#{r:02X}{g:02X}{b:02X}"),
            Self::Hex => format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
            Self::Rgb if a == 255 => format!("rgb({r}, {g}, {b})"),
            Self::Rgb => format!("rgba({r}, {g}, {b}, {alpha})"),
            Self::Hsl => {
                let c = Hsla::from(to_color([r, g, b, a]));
                let (h, s, l) = ((c.h * 360.).round() % 360., (c.s * 100.).round(), (c.l * 100.).round());
                if a == 255 { format!("hsl({h}, {s}%, {l}%)") } else { format!("hsla({h}, {s}%, {l}%, {alpha})") }
            }
        }
    }
}

fn to_color(rgba: [u8; 4]) -> Rgba {
    let [r, g, b, a] = rgba.map(|v| f32::from(v) / 255.);
    Rgba { r, g, b, a }
}

/// The scale is animated as its logarithm (every step looks equally large), in units fine enough for `Glide` to
/// come to rest without a visible jump.
fn to_log(scale: f32) -> f32 {
    scale.ln() * 100.
}

fn from_log(log: f32) -> f32 {
    (log / 100.).exp()
}

/// Next zoom stop from `scale`.
fn next_stop(scale: f32, up: bool) -> f32 {
    match up {
        true => STOPS.into_iter().find(|s| *s > scale * 1.01).unwrap_or(MAX),
        false => STOPS.into_iter().rev().find(|s| *s < scale * 0.99).unwrap_or(MIN),
    }
}

/// Slider position 0..1 of `scale`, and back.
fn slider_at(scale: f32) -> f32 {
    ((scale / MIN).ln() / (MAX / MIN).ln()).clamp(0., 1.)
}

fn slider_scale(fraction: f32) -> f32 {
    let scale = MIN * (MAX / MIN).powf(fraction);
    // Easy to land on 100%.
    if (fraction - slider_at(1.)).abs() < 0.02 { 1. } else { scale }
}

struct Drag {
    mouse: Point<f32>,
    at: Instant,
}

/// Which part of the picture is shown. Positions are relative to the view, offsets are the picture's top-left corner.
pub(super) struct Camera {
    /// Chosen scale; `None` = fit to the tab (never enlarged).
    pub(super) zoom: Option<f32>,
    pub(super) area: (f32, f32),
    origin: Point<f32>,
    dims: (f32, f32),
    log: Glide,
    offset: Point<f32>,
    /// View position and picture point (in picture pixels) that stay together while zooming.
    pin: (Point<f32>, Point<f32>),
    velocity: Point<f32>,
    /// Time constant of the current velocity.
    slowing: f32,
    drag: Option<Drag>,
    /// 0 = just loaded, 1 = fully visible.
    appear: Glide,
    map: Glide,
    at: Option<Instant>,
}

impl Default for Camera {
    fn default() -> Self {
        let glide = |value, ms| Glide::new(value, Duration::from_millis(ms));
        let zero = point(0., 0.);
        Self {
            zoom: None,
            area: (0., 0.),
            origin: zero,
            dims: (0., 0.),
            log: Glide::new(0., ZOOM_TIME),
            offset: zero,
            pin: (zero, zero),
            velocity: zero,
            slowing: FLICK,
            drag: None,
            appear: glide(0., 320),
            map: glide(0., 220),
            at: None,
        }
    }
}

/// Offset along one axis: a picture shorter than the view is centered, a longer one can't leave its edges behind.
fn settle(offset: f32, len: f32, area: f32) -> f32 {
    if len <= area { (area - len) / 2. } else { offset.clamp(area - len, 0.) }
}

impl Camera {
    /// The scale a picture of `dims` will have when the camera is at rest.
    pub(super) fn target(&self, dims: (f32, f32)) -> f32 {
        shown_at(self.zoom, self.area)(dims)
    }

    fn scale(&self) -> f32 {
        from_log(self.log.value())
    }

    fn center(&self) -> Point<f32> {
        point(self.area.0 / 2., self.area.1 / 2.)
    }

    /// Size of the picture on screen.
    fn len(&self) -> (f32, f32) {
        (self.dims.0 * self.scale(), self.dims.1 * self.scale())
    }

    /// Part of the picture is out of view.
    fn overflows(&self) -> bool {
        let (w, h) = self.len();
        w > self.area.0 + 1. || h > self.area.1 + 1.
    }

    fn pin_at(&mut self, at: Point<f32>) {
        let s = self.scale();
        self.pin = (at, point((at.x - self.offset.x) / s, (at.y - self.offset.y) / s));
    }

    fn zoom_to(&mut self, zoom: Option<f32>, at: Option<Point<f32>>) {
        self.pin_at(at.unwrap_or_else(|| self.center()));
        self.zoom = zoom.map(|z| z.clamp(MIN, MAX));
        self.velocity = point(0., 0.);
    }

    /// Zoom by `factor` at once: fingers on a touchpad are followed exactly, without the animation of `zoom_to`.
    fn pinch(&mut self, factor: f32, at: Point<f32>) {
        self.zoom_to(Some(self.scale() * factor.max(0.1)), Some(at));
        self.log.jump(to_log(self.target(self.dims)));
        let (s, (view, picture)) = (self.scale(), self.pin);
        self.offset = point(view.x - picture.x * s, view.y - picture.y * s);
        self.pan(0., 0.);
    }

    fn pan(&mut self, dx: f32, dy: f32) {
        let (w, h) = self.len();
        self.offset = point(settle(self.offset.x + dx, w, self.area.0), settle(self.offset.y + dy, h, self.area.1));
        self.pin_at(self.pin.0);
    }

    /// Pan by a distance that is covered smoothly.
    fn push(&mut self, dx: f32, dy: f32) {
        // The rest of an earlier push isn't lost.
        let rest = self.slowing / NOTCH;
        self.velocity = point(self.velocity.x * rest + dx / NOTCH, self.velocity.y * rest + dy / NOTCH);
        self.slowing = NOTCH;
    }

    fn drag_to(&mut self, mouse: Point<f32>, now: Instant) {
        let Some(drag) = &mut self.drag else { return };
        let (dx, dy) = (mouse.x - drag.mouse.x, mouse.y - drag.mouse.y);
        let dt = (now - drag.at).as_secs_f32().max(0.001);
        *drag = Drag { mouse, at: now };
        // Speed over the last few moves.
        let k = 1. - (-dt / 0.03).exp();
        self.velocity = point(self.velocity.x + (dx / dt - self.velocity.x) * k, self.velocity.y + (dy / dt - self.velocity.y) * k);
        self.pan(dx, dy);
    }

    fn release(&mut self, now: Instant) {
        if let Some(drag) = self.drag.take() {
            // Held still before letting go: no flick.
            if now - drag.at > Duration::from_millis(60) {
                self.velocity = point(0., 0.);
            }
            self.slowing = FLICK;
        }
    }

    /// Advance to this frame in a view of `area`; `true` while something still moves.
    fn frame(&mut self, area: (f32, f32), dims: (f32, f32), dt: Duration, reduce: bool) -> bool {
        let first = self.dims != dims || self.area.0 <= 0.;
        let resized = self.area != area;
        let (grow_x, grow_y) = (area.0 - self.area.0, area.1 - self.area.1);
        (self.area, self.dims) = (area, dims);
        let target = to_log(self.target(dims));
        if first {
            self.log.jump(target);
            let (w, h) = self.len();
            self.offset = point((area.0 - w) / 2., (area.1 - h) / 2.);
            self.pin_at(self.center());
            // A new picture comes a little closer while it appears.
            if self.appear.value() == 0. {
                self.log.jump(target + to_log(0.94));
            }
        } else if resized {
            // The middle stays in the middle; a fitted picture follows without a delay.
            self.offset = point(self.offset.x + grow_x / 2., self.offset.y + grow_y / 2.);
            if self.zoom.is_none() {
                self.log.jump(target);
            }
            self.pin_at(self.center());
        }
        self.log.aim(target);
        self.appear.aim(1.);
        if reduce {
            self.log.jump(target);
            self.appear.jump(1.);
            let travel = self.slowing;
            self.offset = point(self.offset.x + self.velocity.x * travel, self.offset.y + self.velocity.y * travel);
            self.velocity = point(0., 0.);
        }
        let zooming = self.log.value() != target || reduce;
        self.log.step(dt);
        self.appear.step(dt);
        if zooming {
            let s = self.scale();
            self.offset = point(self.pin.0.x - self.pin.1.x * s, self.pin.0.y - self.pin.1.y * s);
        }
        if self.drag.is_none() && !zooming {
            let decay = (-dt.as_secs_f32() / self.slowing).exp();
            let travel = self.slowing * (1. - decay);
            self.offset = point(self.offset.x + self.velocity.x * travel, self.offset.y + self.velocity.y * travel);
            self.velocity = point(self.velocity.x * decay, self.velocity.y * decay);
            if self.velocity.x.hypot(self.velocity.y) < 4. {
                self.velocity = point(0., 0.);
            }
        }
        let (w, h) = self.len();
        let free = self.offset;
        self.offset = point(settle(free.x, w, area.0), settle(free.y, h, area.1));
        // Stopped by an edge.
        if self.drag.is_none() && !zooming {
            self.velocity = point(if self.offset.x == free.x { self.velocity.x } else { 0. }, if self.offset.y == free.y { self.velocity.y } else { 0. });
        }
        self.map.aim(f32::from(u8::from(self.overflows() && area.0 >= 420. && area.1 >= 260.)));
        self.map.step(dt);
        if reduce {
            self.map.jump(self.map.target());
        }
        let rest = |g: &Glide| g.value() == g.target();
        !(rest(&self.log) && rest(&self.appear) && rest(&self.map)) || self.drag.is_none() && self.velocity != point(0., 0.)
    }

    /// Picture on screen, in window coordinates.
    fn picture(&self) -> Bounds<Pixels> {
        let (w, h) = self.len();
        Bounds::new(point(px(self.origin.x + self.offset.x), px(self.origin.y + self.offset.y)), size(px(w), px(h)))
    }

    /// Window position → position in the view.
    fn local(&self, p: Point<Pixels>) -> Point<f32> {
        point(f32::from(p.x) - self.origin.x, f32::from(p.y) - self.origin.y)
    }

    /// Picture pixel at a window position.
    fn pixel(&self, p: Point<Pixels>) -> Option<(u32, u32)> {
        let (at, s) = (self.local(p), self.scale());
        let (x, y) = ((at.x - self.offset.x) / s, (at.y - self.offset.y) / s);
        (x >= 0. && y >= 0. && x < self.dims.0 && y < self.dims.1).then_some((x as u32, y as u32))
    }

    /// Where a window position is on the picture, as fractions of its size.
    fn fraction(&self, p: Point<Pixels>) -> Option<(f32, f32)> {
        let (at, (w, h)) = (self.local(p), self.len());
        let (x, y) = ((at.x - self.offset.x) / w, (at.y - self.offset.y) / h);
        ((0. ..1.).contains(&x) && (0. ..1.).contains(&y)).then_some((x, y))
    }

    /// Bring the point at fraction `fx`, `fy` of the picture to the middle.
    fn look_at(&mut self, fx: f32, fy: f32) {
        let ((w, h), middle) = (self.len(), self.center());
        self.velocity = point(0., 0.);
        self.pan(middle.x - fx * w - self.offset.x, middle.y - fy * h - self.offset.y);
    }
}

/// Scale of a picture of some size with this zoom in this area.
pub(super) fn shown_at(zoom: Option<f32>, area: (f32, f32)) -> impl Fn((f32, f32)) -> f32 + Send + 'static {
    move |dims| zoom.unwrap_or_else(|| fit_scale(dims, (area.0 - 2. * MARGIN, area.1 - 2. * MARGIN)).max(MIN / 10.))
}

/// Stretches of equal color in a part of a BGRA picture `width` pixels wide: row, columns, color.
fn runs(bgra: &[u8], width: usize, cols: Range<usize>, rows: Range<usize>) -> impl Iterator<Item = (usize, Range<usize>, [u8; 4])> {
    rows.flat_map(move |y| {
        let row = &bgra[(y * width + cols.start) * 4..(y * width + cols.end) * 4];
        let mut x = cols.start;
        row.as_chunks::<4>().0.chunk_by(|a, b| a == b).map(move |same| {
            let run = x..x + same.len();
            x = run.end;
            (y, run, same[0])
        })
    })
}

/// Enlarged pixels with sharp edges: the GPU would blur them into each other. `false` = too many, nothing drawn.
fn paint_pixels(image: &RenderImage, bounds: Bounds<Pixels>, window: &mut Window) -> bool {
    let (w, h) = (image.size(0).width.0 as usize, image.size(0).height.0 as usize);
    let (step_x, step_y) = (f32::from(bounds.size.width) / w as f32, f32::from(bounds.size.height) / h as f32);
    if step_x < 2. {
        return false;
    }
    let seen = window.content_mask().bounds.intersect(&bounds);
    if seen.size.width <= px(0.) || seen.size.height <= px(0.) {
        return true;
    }
    let range = |from: Pixels, len: Pixels, start: Pixels, step: f32, max: usize| {
        let from = f32::from(from - start) / step;
        from.floor().max(0.) as usize..((from + f32::from(len) / step).ceil() as usize).min(max)
    };
    let cols = range(seen.origin.x, seen.size.width, bounds.origin.x, step_x, w);
    let rows = range(seen.origin.y, seen.size.height, bounds.origin.y, step_y, h);
    let Some(bytes) = image.as_bytes(0).filter(|_| cols.len() * rows.len() <= MAX_CRISP) else { return false };
    // Edges on whole screen pixels, so neighbors touch without gaps.
    let dpr = window.scale_factor();
    let snap = |v: f32| px((v * dpr).round() / dpr);
    let (left, top) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    // One layer: thousands of quads that don't overlap need no ordering among themselves.
    window.paint_layer(|window| {
        for (y, run, [b, g, r, a]) in runs(bytes, w, cols, rows) {
            if a == 0 {
                continue;
            }
            let from = point(snap(left + run.start as f32 * step_x), snap(top + y as f32 * step_y));
            let to = point(snap(left + run.end as f32 * step_x), snap(top + (y + 1) as f32 * step_y));
            let c = |v: u8| f32::from(v) / 255.;
            window.paint_quad(gpui::fill(Bounds::from_corners(from, to), Rgba { r: c(r), g: c(g), b: c(b), a: c(a) }));
        }
    });
    true
}

impl AssetView {
    pub(super) fn render_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let reduce = cx.reduce_motion();
        self.update_svg(window, cx);
        let error = self.svg.as_ref().and_then(|s| s.error.clone());
        let picture = if self.svg.is_some() {
            match (&self.shown, self.native, &error) {
                (Some(image), Some(size), _) => Some(Picture { image: image.clone(), size, animation: None, alpha: true }),
                (_, _, Some(error)) => return self.failure(error, None),
                _ => None,
            }
        } else {
            match window.use_asset::<PictureLoader>(&self.path.as_path().into(), cx) {
                Some(Err(error)) => return self.failure(&error, Some(self.open_button(cx))),
                Some(Ok(picture)) => Some(picture),
                None => None,
            }
        };
        self.native = picture.as_ref().map(|p| p.size);
        self.shown = picture.as_ref().map(|p| p.image.clone());
        match picture.as_ref().and_then(|p| p.animation.clone()).filter(|_| !reduce) {
            Some(bytes) => {
                self.animation.get_or_insert_with(|| AnimatedImage::new(bytes));
                self.schedule_frame(window, cx);
            }
            None => self.animation = None,
        }
        // Released while another view or window had the keyboard.
        self.space &= self.focus.is_focused(window) && window.is_window_active();
        let alpha = picture.as_ref().is_some_and(|p| p.alpha);
        let image = picture.map(|p| self.animation.as_ref().and_then(|a| a.frame.clone()).unwrap_or(p.image));
        let bar = self.image_bar(image.as_ref(), alpha, cx);
        let stage = div().id("asset-image").relative().flex_1().min_h_0().w_full().overflow_hidden();
        let stage = match (image, self.native) {
            (Some(image), Some(dims)) => self.stage_events(stage, cx).child(self.picture_canvas(image.clone(), dims, alpha, reduce, cx)).children(self.map(image.clone(), dims, cx)).children(self.loupe(image, alpha)).children(self.picker_card(cx)),
            // Only seen for files that take a while (large photos, camera RAW).
            _ => stage.flex().items_center().justify_center().text_color(self.color("descriptionForeground")).child(super::enter(
                div().child(format!("Decoding {}…", self.file_name())),
                "asset-loading",
                0.,
                900,
                reduce,
            )),
        };
        // The last good picture stays while the text is broken halfway through an edit.
        let stage = stage.children(error.map(|error| {
            let color = self.color("editorWarning.foreground");
            div()
                .absolute()
                .top(px(12.))
                .left(px(12.))
                .max_w(px(560.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(self.color("widget.border"))
                .bg(self.color("editorWidget.background"))
                .text_size(px(12.))
                .text_color(color)
                .child(icon(Icon::Warning, 14., color))
                .child(div().min_w_0().truncate().child(error))
        }));
        div().size_full().flex().flex_col().child(stage).child(bar)
    }

    fn stage_events(&self, stage: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let press = |this: &mut Self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>| {
            window.focus(&this.focus, cx);
            if this.picker.on && e.button == MouseButton::Left && !this.space {
                return this.pick(e.position, cx);
            }
            let mut camera = this.camera.borrow_mut();
            let at = camera.local(e.position);
            if e.button == MouseButton::Left && e.click_count == 2 && !this.space {
                // Between the whole picture and its real pixels.
                let actual = camera.target(camera.dims) == 1.;
                camera.drag = None;
                camera.zoom_to((!actual).then_some(1.), Some(at));
            } else {
                camera.velocity = point(0., 0.);
                camera.drag = Some(Drag { mouse: at, at: Instant::now() });
            }
            cx.notify();
        };
        stage
            .on_mouse_down(MouseButton::Left, cx.listener(press))
            .on_mouse_down(MouseButton::Middle, cx.listener(press))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let before = this.mouse.replace(e.position);
                let camera = this.camera.borrow();
                if this.picker.on || before.and_then(|p| camera.pixel(p)) != camera.pixel(e.position) {
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.mouse.take().is_some() {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                let delta = e.delta.pixel_delta(px(24.));
                let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                let mut camera = this.camera.borrow_mut();
                if e.modifiers.secondary(cx) {
                    // Zoomed in, the next thing is holding Space: the keyboard may still be in the explorer.
                    window.focus(&this.focus, cx);
                    // A wheel notch (3 lines) is about 20%, a touchpad gets as much as it scrolls.
                    let (at, target, factor) = (camera.local(e.position), camera.target(camera.dims), (dy / 380.).clamp(-0.4, 0.4).exp());
                    match e.delta {
                        ScrollDelta::Pixels(_) => camera.pinch(factor, at),
                        ScrollDelta::Lines(_) => camera.zoom_to(Some(target * factor), Some(at)),
                    }
                } else if camera.overflows() {
                    match e.delta {
                        // Touchpads are smooth already and bring their own momentum.
                        ScrollDelta::Pixels(_) => {
                            camera.velocity = point(0., 0.);
                            camera.pan(dx, dy);
                        }
                        ScrollDelta::Lines(_) => camera.push(dx, dy),
                    }
                } else {
                    return;
                }
                cx.stop_propagation();
                cx.notify();
            }))
    }

    /// The picture itself; the camera moves here, where the exact size of the view is known.
    fn picture_canvas(&self, image: Arc<RenderImage>, dims: (f32, f32), alpha: bool, reduce: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let camera = self.camera.clone();
        let (opacity, shown, space) = (camera.borrow().appear.value(), camera.borrow().scale(), self.space);
        let (backdrop, vector, picking) = (self.backdrop, self.svg.is_some(), self.picker.on);
        let (base, alt, border) = (self.color("editorWidget.background"), self.color("scrollbarSlider.background"), self.color("widget.border"));
        let view = cx.entity().downgrade();
        let map = self.map_bounds.clone();
        let picture = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let mut cam = camera.borrow_mut();
                cam.origin = point(bounds.origin.x.into(), bounds.origin.y.into());
                let dt = anim::frame_step(&mut cam.at);
                let moving = cam.frame((bounds.size.width.into(), bounds.size.height.into()), dims, dt, reduce);
                if !moving {
                    cam.at = None;
                }
                // Also once at rest: the bar and the fade were built with the values of the previous frame.
                if moving || cam.scale() != shown || cam.appear.value() != opacity {
                    window.request_animation_frame();
                }
                let b = cam.picture();
                if alpha {
                    paint_backdrop(b, backdrop, base, alt, window);
                }
                // An SVG is redrawn sharp instead (`update_svg`).
                if vector || !paint_pixels(&image, b, window) {
                    window.paint_image(b, b, Default::default(), image.clone(), 0, false).ok();
                }
                let edge = Bounds::new(b.origin - point(px(1.), px(1.)), b.size + size(px(2.), px(2.)));
                window.paint_quad(gpui::outline(edge, border, BorderStyle::Solid));
                if cam.drag.is_some() && cam.overflows() || map.get().1 {
                    window.set_window_cursor_style(CursorStyle::ClosedHand);
                } else if space && cam.overflows() {
                    window.set_cursor_style(CursorStyle::OpenHand, &hitbox);
                } else if picking {
                    window.set_cursor_style(CursorStyle::Crosshair, &hitbox);
                }
                // Not `on_pinch`: that one ignores pinches from a key press (Space, 0, 1) until the mouse moves.
                let pinched = view.clone();
                window.on_mouse_event(move |e: &PinchEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    _ = pinched.update(cx, |this, cx| {
                        window.focus(&this.focus, cx);
                        let mut camera = this.camera.borrow_mut();
                        // A pinch also starts and ends with an event that zooms by nothing.
                        if e.delta != 0. {
                            let at = camera.local(e.position);
                            camera.pinch(1. + e.delta, at);
                        }
                        cx.stop_propagation();
                        cx.notify();
                    });
                });
                if cam.drag.is_none() && !map.get().1 {
                    return;
                }
                // While held, the mouse is followed everywhere in the window.
                let notify = move |cx: &mut gpui::App| _ = view.update(cx, |_, cx| cx.notify());
                let (held, held_map, moved) = (camera.clone(), map.clone(), notify.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    {
                        let (mut cam, (bounds, on_map)) = (held.borrow_mut(), held_map.get());
                        if !matches!(e.pressed_button, Some(MouseButton::Left | MouseButton::Middle)) {
                            // Released outside the window.
                            cam.release(Instant::now());
                            held_map.set((bounds, false));
                        } else if on_map {
                            look_from_map(&mut cam, bounds, e.position);
                        } else {
                            let at = cam.local(e.position);
                            cam.drag_to(at, Instant::now());
                        }
                    }
                    moved(cx);
                });
                let (camera, map) = (camera.clone(), map.clone());
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble {
                        camera.borrow_mut().release(Instant::now());
                        map.set((map.get().0, false));
                        notify(cx);
                    }
                });
            },
        );
        div().absolute().size_full().opacity(opacity).child(picture.size_full())
    }

    /// Small map of the whole picture while only a part of it is in view; click or drag to look elsewhere.
    fn map(&self, image: Arc<RenderImage>, dims: (f32, f32), cx: &Context<Self>) -> Option<AnyElement> {
        let shown = self.camera.borrow().map.value();
        if shown < 0.01 {
            return None;
        }
        let (w, h) = super::contain(dims, MAP);
        // A long strip would leave nothing to grab.
        let (w, h) = (w.max(12.), h.max(12.));
        let (camera, bounds) = (self.camera.clone(), self.map_bounds.clone());
        let (accent, shade) = (self.color("focusBorder"), self.color("editorWidget.background").opacity(0.62));
        let content = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                bounds.set((b, bounds.get().1));
                if !paint_pixels(&image, b, window) {
                    window.paint_image(b, b, Default::default(), image, 0, false).ok();
                }
                let cam = camera.borrow();
                let ((len_w, len_h), side) = (cam.len(), |v: Pixels| f32::from(v));
                // Visible part as fractions of the picture.
                let part = |offset: f32, len: f32, area: f32| ((-offset / len).clamp(0., 1.), ((area - offset) / len).clamp(0., 1.));
                let ((x0, x1), (y0, y1)) = (part(cam.offset.x, len_w, cam.area.0), part(cam.offset.y, len_h, cam.area.1));
                let at = |x: f32, y: f32| b.origin + point(px(x * side(b.size.width)), px(y * side(b.size.height)));
                for (from, to) in [((0., 0.), (1., y0)), ((0., y1), (1., 1.)), ((0., y0), (x0, y1)), ((x1, y0), (1., y1))] {
                    window.paint_quad(gpui::fill(Bounds::from_corners(at(from.0, from.1), at(to.0, to.1)), shade));
                }
                let mut frame = Bounds::from_corners(at(x0, y0), at(x1, y1));
                // Far zoomed in the part is smaller than a pixel here.
                frame.size = size(frame.size.width.max(px(6.)), frame.size.height.max(px(6.)));
                window.paint_quad(gpui::quad(frame, px(2.), gpui::transparent_black(), px(1.5), accent, BorderStyle::Solid));
            },
        );
        let map = div()
            .id("asset-map")
            .block_mouse_except_scroll()
            .absolute()
            .right(px(16.))
            .bottom(px(16. - 8. * (1. - shown)))
            .opacity(shown.clamp(0., 1.))
            .p(px(4.))
            .rounded(px(6.))
            .bg(self.color("editorWidget.background"))
            .border_1()
            .border_color(self.color("widget.border"))
            .shadow_md()
            .cursor(CursorStyle::OpenHand)
            .when(!self.map_bounds.get().1, |d| d.tooltip(self.tip("Drag to move around, or hold Space and drag the image")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    let (bounds, _) = this.map_bounds.get();
                    this.map_bounds.set((bounds, true));
                    look_from_map(&mut this.camera.borrow_mut(), bounds, e.position);
                    cx.notify();
                }),
            )
            .child(content.w(px(w)).h(px(h)));
        Some(map.into_any_element())
    }

    /// Turn the color picker on or off.
    fn toggle_picker(&mut self, cx: &mut Context<Self>) {
        self.picker.on = !self.picker.on;
        cx.notify();
    }

    /// Take the color at a window position and copy it.
    fn pick(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let at = self.camera.borrow().fraction(position);
        let image = self.animation.as_ref().and_then(|a| a.frame.as_ref()).or(self.shown.as_ref());
        let color = at.zip(image).and_then(|(at, image)| rgba_at(image, texel(image, at)));
        if color.is_some() {
            self.picker.color = color;
            self.copy_color(self.picker.format, cx);
        }
    }

    fn copy_color(&mut self, format: Format, cx: &mut Context<Self>) {
        let Some(color) = self.picker.color else { return };
        self.picker.format = format;
        cx.write_to_clipboard(ClipboardItem::new_string(format.text(color)));
        cx.notify();
    }

    /// The pixels around the mouse, enlarged, with the code of the one a click takes.
    fn loupe(&self, image: Arc<RenderImage>, alpha: bool) -> Option<Div> {
        let mouse = self.mouse.filter(|_| self.picker.on && !self.space)?;
        let camera = self.camera.borrow();
        if camera.drag.is_some() {
            return None;
        }
        let (x, y) = texel(&image, camera.fraction(mouse)?);
        let color = rgba_at(&image, (x, y))?;
        let side = LOUPE as f32 * LOUPE_CELL;
        // Beside the mouse, on the other side of it where there is no room.
        let place = |at: f32, len: f32, area: f32| if at + 18. + len > area { (at - 18. - len).max(0.) } else { at + 18. };
        let at = camera.local(mouse);
        let (left, top) = (place(at.x, side + 2., camera.area.0), place(at.y, side + LOUPE_TEXT + 2., camera.area.1));
        let (base, alt, border) = (self.color("editorWidget.background"), self.color("scrollbarSlider.background"), self.color("widget.border"));
        let backdrop = self.backdrop;
        let grid = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if alpha {
                    paint_backdrop(bounds, backdrop, base, alt, window);
                }
                // Edges on whole screen pixels, so neighbors touch without gaps.
                let dpr = window.scale_factor();
                let edge = |from: Pixels, i: usize| px(((f32::from(from) + i as f32 * LOUPE_CELL) * dpr).round() / dpr);
                let cell = |i: usize, j: usize| {
                    let (x, y) = (bounds.origin.x, bounds.origin.y);
                    Bounds::from_corners(point(edge(x, i), edge(y, j)), point(edge(x, i + 1), edge(y, j + 1)))
                };
                for (i, j) in (0..LOUPE * LOUPE).map(|n| (n % LOUPE, n / LOUPE)) {
                    let near = |at: usize, i: usize| (at + i).checked_sub(LOUPE / 2);
                    // Nothing beyond the edges of the picture.
                    let color = near(x, i).zip(near(y, j)).and_then(|at| rgba_at(&image, at)).map_or(base, |c| to_color(c).into());
                    window.paint_quad(gpui::fill(cell(i, j), color));
                }
                // Two outlines: one of them shows on any color.
                let middle = cell(LOUPE / 2, LOUPE / 2);
                window.paint_quad(gpui::outline(middle.dilate(px(1.)), gpui::white(), BorderStyle::Solid));
                window.paint_quad(gpui::outline(middle.dilate(px(2.)), gpui::black(), BorderStyle::Solid));
            },
        );
        let text = div().h(px(LOUPE_TEXT)).flex().items_center().justify_center().text_size(px(12.)).child(Format::Hex.text(color));
        Some(div().absolute().left(px(left)).top(px(top)).border_1().border_color(border).bg(base).shadow_md().child(grid.w(px(side)).h(px(side))).child(text))
    }

    /// Card in the corner while the color picker is on: the color taken last, a click on a notation copies it.
    fn picker_card(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.picker.on {
            return None;
        }
        let (muted, border, hover) = (self.color("descriptionForeground"), self.color("widget.border"), self.color("toolbar.hoverBackground"));
        let card = div()
            .id("asset-picker")
            .occlude()
            .absolute()
            .top(px(12.))
            .right(px(12.))
            .p(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(self.color("editorWidget.background"))
            .shadow_md()
            .text_size(px(12.));
        let Some(color) = self.picker.color else {
            return Some(card.px(px(10.)).text_color(muted).child("Click the image to copy a color").into_any_element());
        };
        let rows = Format::ALL.into_iter().enumerate().map(|(i, format)| {
            div()
                .id(("asset-color", i))
                .h(px(24.))
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(self.tip("Copy"))
                .child(div().flex_1().whitespace_nowrap().child(format.text(color)))
                // The one that was copied.
                .child(if self.picker.format == format { icon(Icon::Check, 14., self.color("focusBorder")) } else { icon(Icon::Copy, 14., muted) })
                .on_click(cx.listener(move |this, _, _, cx| this.copy_color(format, cx)))
        });
        let swatch = div().h(px(32.)).mb(px(4.)).rounded(px(5.)).border_1().border_color(border).bg(to_color(color));
        Some(card.w(px(208.)).child(swatch).children(rows).into_any_element())
    }

    /// Slim bar under the picture: what it is and the pixel under the mouse, then how it is shown.
    fn image_bar(&self, image: Option<&Arc<RenderImage>>, alpha: bool, cx: &Context<Self>) -> Div {
        let (muted, fg) = (self.color("descriptionForeground"), self.color("editor.foreground"));
        let (camera, dims) = (self.camera.borrow(), self.native);
        let width = camera.area.0;
        let mut facts: Vec<String> = Vec::new();
        facts.extend(dims.map(|(w, h)| format!("{w} × {h}")));
        facts.push(extension(&self.path).to_uppercase());
        // The size on disk says nothing about unsaved contents.
        facts.extend(self.bytes.filter(|_| self.svg.is_none()).map(format_size));
        let pixel = self.mouse.filter(|_| width >= 720.).and_then(|p| camera.pixel(p)).zip(image).map(|((x, y), image)| {
            // Vector pictures have no pixels to speak of, only positions.
            let color = dims.filter(|_| self.svg.is_none()).and_then(|dims| pixel_color(image, dims, x, y));
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .child(format!("{x}, {y}"))
                .children(color.map(|(color, hex)| {
                    div().flex().items_center().gap(px(6.)).child(div().size(px(12.)).rounded(px(3.)).border_1().border_color(self.color("widget.border")).bg(color)).child(div().text_color(fg).child(hex))
                }))
        });
        let scale = camera.scale();
        let (fitted, actual) = (camera.zoom.is_none(), camera.zoom == Some(1.));
        let hover = self.color("toolbar.hoverBackground");
        let step = |id: &'static str, glyph: Icon, tip: &str, up: bool| {
            self.icon_button(id, glyph, tip).size(px(24.)).rounded(px(5.)).on_click(cx.listener(move |this, _, _, cx| this.zoom_step(up, cx)))
        };
        let mode = |id: &'static str, label: &'static str, tip: &str, on: bool, zoom: Option<f32>| {
            div()
                .id(id)
                .flex_none()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .map(|d| match on {
                    true => d.bg(self.color("toolbar.activeBackground")).text_color(fg),
                    false => d.hover(move |s| s.bg(hover).text_color(fg)),
                })
                .tooltip(self.tip(tip))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.camera.borrow_mut().zoom_to(zoom, None);
                    cx.notify();
                }))
        };
        let wheel = crate::secondary_prefix();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(BAR))
            .pl(px(14.))
            .pr(px(8.))
            .border_t_1()
            .border_color(self.color("widget.border"))
            .text_size(px(12.))
            .text_color(muted)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(14.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(width >= 520., |d| d.children(facts.into_iter().map(|f| div().flex_none().child(f))))
                    .children(pixel),
            )
            .child(
                self.icon_button("asset-pick", Icon::Pipette, "Pick a Color (I)")
                    .size(px(24.))
                    .rounded(px(5.))
                    .when(self.picker.on, |d| d.bg(self.color("toolbar.activeBackground")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.toggle_picker(cx);
                    })),
            )
            // Only pictures with see-through parts have a background to choose.
            .when(alpha, |d| d.child(self.backdrop_picker(cx)))
            .child(self.divider())
            .child(step("asset-zoom-out", Icon::Minus, &format!("Zoom Out (−, {wheel}Scroll)"), false))
            .when(width >= 420., |d| d.child(self.zoom_slider(slider_at(scale), cx)))
            .child(step("asset-zoom-in", Icon::Plus, &format!("Zoom In (+, {wheel}Scroll)"), true))
            .child(div().flex_none().w(px(44.)).text_right().text_color(fg).child(format!("{:.0}%", scale * 100.)))
            .child(self.divider())
            .child(mode("asset-fit", "Fit", "Fit to Tab (0)", fitted, None))
            .child(mode("asset-actual", "1:1", "Actual Size (1)", actual, Some(1.)))
    }

    /// Zoom slider with a mark at 100%.
    fn zoom_slider(&self, at: f32, cx: &Context<Self>) -> Stateful<Div> {
        const KNOB: f32 = 10.;
        let (track, fill): (Hsla, Hsla) = (self.color("scrollbarSlider.background"), self.color("descriptionForeground"));
        let line = |color: Hsla| div().absolute().left_0().top(px(8.5)).h(px(3.)).rounded_full().bg(color);
        let bar = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(line(track).w_full())
            .child(div().absolute().left(gpui::relative(slider_at(1.))).top(px(6.)).w(px(1.)).h(px(8.)).bg(track))
            .child(line(fill).w(gpui::relative(at)))
            .child(div().absolute().left(gpui::relative(at)).ml(px(-KNOB / 2.)).top(px(5.)).size(px(KNOB)).rounded_full().bg(self.color("editor.foreground")));
        slider("asset-zoom", self.zoom_bar.clone(), bar)
            .flex_none()
            .w(px(112.))
            .mx(px(4.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.slide_zoom(e.position, cx);
                }),
            )
            // A drag rather than mouse moves: it goes on when the mouse strays off the slim track.
            .on_drag(ZoomDrag, |_, _, _, cx| cx.new(|_| gpui::Empty))
            .on_drag_move(cx.listener(|this, e: &gpui::DragMoveEvent<ZoomDrag>, _, cx| this.slide_zoom(e.event.position, cx)))
    }

    fn slide_zoom(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(fraction) = fraction_at(self.zoom_bar.get(), position.x) {
            self.camera.borrow_mut().zoom_to(Some(slider_scale(fraction)), None);
            cx.notify();
        }
    }

    fn zoom_step(&mut self, up: bool, cx: &mut Context<Self>) {
        let mut camera = self.camera.borrow_mut();
        // From where the zoom is heading, so quick clicks add up.
        let zoom = next_stop(camera.target(camera.dims), up);
        camera.zoom_to(Some(zoom), None);
        cx.notify();
    }

    /// Keys of the image tab; `true` = handled.
    pub(super) fn image_key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        const STEP: f32 = 80.;
        match e.keystroke.key.as_str() {
            "space" => self.space = true,
            "i" => self.toggle_picker(cx),
            "escape" if self.picker.on => self.toggle_picker(cx),
            "+" | "=" => self.zoom_step(true, cx),
            "-" | "_" => self.zoom_step(false, cx),
            "0" => self.camera.borrow_mut().zoom_to(None, None),
            "1" => self.camera.borrow_mut().zoom_to(Some(1.), None),
            "left" => self.camera.borrow_mut().push(STEP, 0.),
            "right" => self.camera.borrow_mut().push(-STEP, 0.),
            "up" => self.camera.borrow_mut().push(0., STEP),
            "down" => self.camera.borrow_mut().push(0., -STEP),
            _ => return false,
        }
        cx.notify();
        true
    }
}

/// Drag of the zoom slider.
struct ZoomDrag;

fn look_from_map(camera: &mut Camera, map: Bounds<Pixels>, at: Point<Pixels>) {
    let fraction = |at: Pixels, from: Pixels, len: Pixels| (f32::from(at - from) / f32::from(len).max(1.)).clamp(0., 1.);
    camera.look_at(fraction(at.x, map.origin.x, map.size.width), fraction(at.y, map.origin.y, map.size.height));
}

/// Pixel of `image` at a fraction of its size.
fn texel(image: &RenderImage, at: (f32, f32)) -> (usize, usize) {
    let size = image.size(0);
    let pixel = |at: f32, len: i32| ((at * len as f32) as usize).min((len as usize).saturating_sub(1));
    (pixel(at.0, size.width.0), pixel(at.1, size.height.0))
}

/// RGBA of a pixel of `image`; `None` outside it.
fn rgba_at(image: &RenderImage, (x, y): (usize, usize)) -> Option<[u8; 4]> {
    let w = image.size(0).width.0 as usize;
    if x >= w {
        return None;
    }
    let i = (y * w + x) * 4;
    let [b, g, r, a] = *image.as_bytes(0)?.get(i..i + 4)?.first_chunk::<4>()?;
    Some([r, g, b, a])
}

/// Color of picture pixel `x`, `y` and its hex code; `image` may be smaller than the picture (`MAX_SIDE`).
fn pixel_color(image: &RenderImage, dims: (f32, f32), x: u32, y: u32) -> Option<(Rgba, String)> {
    let color = rgba_at(image, texel(image, ((x as f32 + 0.5) / dims.0, (y as f32 + 0.5) / dims.1)))?;
    Some((to_color(color), Format::Hex.text(color)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(16);
    const AREA: (f32, f32) = (1000., 600.);

    fn rest(camera: &mut Camera, dims: (f32, f32)) {
        for _ in 0..400 {
            if !camera.frame(AREA, dims, FRAME, false) {
                return;
            }
        }
        panic!("the camera never comes to rest");
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.6
    }

    #[test]
    fn opens_fitted_and_centered() {
        let mut c = Camera::default();
        let dims = (1904., 1104.);
        rest(&mut c, dims);
        assert!((c.scale() - 0.5).abs() < 1e-3, "{}", c.scale());
        assert!(close(c.offset.x, 24.) && close(c.offset.y, 24.) && !c.overflows());
        // The tab grows: still fitted, without an animation.
        c.frame((1952., 1152.), dims, FRAME, false);
        assert!((c.scale() - 1.).abs() < 1e-3);
        c.pan(500., 0.);
        assert!(close(c.offset.x, 24.), "a picture that fits stays centered");
    }

    #[test]
    fn zoom_keeps_the_point_under_the_mouse_on_every_frame() {
        let mut c = Camera::default();
        let dims = (4000., 3000.);
        c.zoom = Some(1.);
        rest(&mut c, dims);
        let at = point(200., 450.);
        let under = |c: &Camera| ((at.x - c.offset.x) / c.scale(), (at.y - c.offset.y) / c.scale());
        let before = under(&c);
        c.zoom_to(Some(4.), Some(at));
        while c.frame(AREA, dims, FRAME, false) {
            let now = under(&c);
            assert!(close(now.0, before.0) && close(now.1, before.1), "{now:?} {before:?}");
        }
        assert!((c.scale() - 4.).abs() < 1e-3);
        c.zoom_to(None, Some(at));
        rest(&mut c, dims);
        assert!(!c.overflows() && close(c.offset.y, 24.), "back to the whole picture");
    }

    #[test]
    fn panning_follows_the_mouse_flicks_and_stops_at_the_edges() {
        let mut c = Camera::default();
        let dims = (4000., 3000.);
        c.zoom = Some(1.);
        rest(&mut c, dims);
        let (start, mut now) = (c.offset, Instant::now());
        c.drag = Some(Drag { mouse: point(500., 300.), at: now });
        for i in 1..=5 {
            now += FRAME;
            c.drag_to(point(500. - 10. * i as f32, 300.), now);
            c.frame(AREA, dims, FRAME, false);
        }
        assert!(close(c.offset.x, start.x - 50.) && c.offset.y == start.y, "exactly as far as the mouse");
        c.release(now);
        rest(&mut c, dims);
        let flick = start.x - 50. - c.offset.x;
        assert!(flick > 40. && flick < 140., "keeps going a little: {flick}");
        // Held still before letting go: stays there.
        c.drag = Some(Drag { mouse: point(0., 0.), at: now });
        c.drag_to(point(30., 0.), now + FRAME);
        let held = c.offset.x;
        c.release(now + Duration::from_millis(200));
        rest(&mut c, dims);
        assert_eq!(c.offset.x, held);
        c.look_at(0., 1.);
        assert_eq!((c.offset.x, c.offset.y), (0., 600. - 3000.), "edges");
    }

    #[test]
    fn a_pinch_follows_the_fingers_at_once() {
        let mut c = Camera::default();
        let dims = (4000., 3000.);
        rest(&mut c, dims);
        let at = point(300., 250.);
        c.pinch(8., at);
        let under = |c: &Camera| ((at.x - c.offset.x) / c.scale(), (at.y - c.offset.y) / c.scale());
        let (before, scale) = (under(&c), c.scale());
        for _ in 0..5 {
            c.pinch(1.1, at);
            c.frame(AREA, dims, FRAME, false);
            let now = under(&c);
            assert!(close(now.0, before.0) && close(now.1, before.1), "{now:?} {before:?}");
        }
        assert!((c.scale() / scale - 1.1f32.powi(5)).abs() < 0.01, "no animation behind the fingers");
        let stopped = (c.scale(), c.offset);
        rest(&mut c, dims);
        assert_eq!((c.scale(), c.offset), stopped, "stays where the fingers stopped");
        for _ in 0..60 {
            c.pinch(0.8, at);
        }
        assert!((c.scale() - MIN).abs() < 1e-3 && close(c.offset.x, (1000. - 4000. * MIN) / 2.), "smallest, centered");
    }

    #[test]
    fn wheel_notches_add_up() {
        let mut c = Camera::default();
        let dims = (4000., 4000.);
        c.zoom = Some(1.);
        rest(&mut c, dims);
        let start = c.offset.y;
        c.push(0., -72.);
        c.frame(AREA, dims, FRAME, false);
        c.push(0., -72.);
        rest(&mut c, dims);
        assert!((start - 144. - c.offset.y).abs() < 2., "{}", start - c.offset.y);
    }

    #[test]
    fn stops_and_slider() {
        assert_eq!((next_stop(0.51, true), next_stop(1., true), next_stop(1., false), next_stop(32., true), next_stop(0.05, false)), (0.67, 1.5, 0.67, 32., 0.05));
        assert_eq!((slider_at(MIN), slider_at(MAX), slider_scale(slider_at(1.) + 0.01)), (0., 1., 1.));
        assert!((slider_scale(slider_at(8.)) - 8.).abs() < 0.01);
    }

    #[test]
    fn pixels_are_read_and_merged() {
        // 3x2 BGRA: red red blue / clear clear red.
        let (red, blue, clear) = ([0, 0, 255, 255], [255, 0, 0, 255], [0, 0, 0, 0]);
        let bytes: Vec<u8> = [red, red, blue, clear, clear, red].concat();
        assert_eq!(runs(&bytes, 3, 0..3, 0..2).collect::<Vec<_>>(), [(0, 0..2, red), (0, 2..3, blue), (1, 0..2, clear), (1, 2..3, red)]);
        assert_eq!(runs(&bytes, 3, 1..3, 0..1).collect::<Vec<_>>(), [(0, 1..2, red), (0, 2..3, blue)]);
        let image = RenderImage::new(vec![image::Frame::new(image::RgbaImage::from_raw(3, 2, bytes).unwrap())]);
        let hex = |dims, x, y| pixel_color(&image, dims, x, y).unwrap().1;
        assert_eq!((hex((3., 2.), 2, 0), hex((3., 2.), 0, 1), hex((3., 2.), 2, 1)), ("#0000FF".into(), "#00000000".into(), "#FF0000".into()));
        // The picture was scaled down to a third.
        assert_eq!(hex((9., 6.), 8, 1), "#0000FF");
        // Around the edges the loupe finds nothing, not the pixel on the other side.
        assert_eq!((rgba_at(&image, (2, 0)), rgba_at(&image, (3, 0)), rgba_at(&image, (0, 2))), (Some([0, 0, 255, 255]), None, None));
        assert_eq!((texel(&image, (0., 0.)), texel(&image, (0.99, 0.99))), ((0, 0), (2, 1)));
    }

    #[test]
    fn the_picker_finds_the_pixel_under_the_mouse() {
        let mut camera = Camera::default();
        rest(&mut camera, (100., 50.));
        camera.zoom_to(Some(4.), None);
        rest(&mut camera, (100., 50.));
        let corner = camera.picture().origin;
        assert_eq!(camera.fraction(corner + point(px(200.), px(50.))), Some((0.5, 0.25)));
        assert_eq!((camera.fraction(corner - point(px(1.), px(0.))), camera.fraction(corner + point(px(401.), px(10.)))), (None, None));
    }

    #[test]
    fn colors_are_written_like_css() {
        let all = |c| Format::ALL.map(|f| f.text(c));
        assert_eq!(all([69, 85, 108, 255]), ["#45556C", "rgb(69, 85, 108)", "hsl(215, 22%, 35%)"]);
        assert_eq!(all([255, 0, 0, 128]), ["#FF000080", "rgba(255, 0, 0, 0.5)", "hsla(0, 100%, 50%, 0.5)"]);
        assert_eq!(all([255, 255, 255, 255])[2], "hsl(0, 0%, 100%)");
    }
}
