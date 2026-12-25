//! Small UI animations: values gliding to a target, text cursor blinking, and easing.
//! One-shot animations when an element appears use `gpui::Animation` directly; this module is for
//! values whose target can change midway.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gpui::{Animation, AnimationExt, AnyElement, Context, ElementId, IntoElement, Rgba, SpringConfig, Styled, Task, Window, px};

/// Spring for small transitions (input focus, chevrons): fast, with a little bounce.
pub(crate) const SPRING: SpringConfig = SpringConfig::new(420., 34., 1.);

/// Standard entrance animation duration for small elements (menus, tooltips, pickers).
pub(crate) const ENTER: Duration = Duration::from_millis(160);

/// Step for decorative animations that run continuously/periodically: 20 fps, enough for slow motion.
pub(crate) const LOOP_STEP: Duration = Duration::from_millis(50);

/// [`LOOP_STEP`] rate for `Animation::with_max_fps` (one-shot animations that repeat often).
pub(crate) const LOOP_FPS: f32 = 20.;

/// Repeating animation (`duration` a multiple of [`LOOP_STEP`]) whose phase comes from GPUI's shared clock and
/// advances per step. Each repeating animation wakes its own view, and that view is rebuilt
/// entirely (the chat transcript; for decorations in the chrome even the whole `Workspace` without
/// cache). With a shared clock and the same step they all wake at the same time: once per
/// step, not every vsync. Use this, not `Animation::repeat()`.
pub(crate) fn looped(duration: Duration) -> Animation {
    debug_assert!(duration.as_millis().is_multiple_of(LOOP_STEP.as_millis()), "{duration:?}");
    Animation::new(duration).repeat_synced().with_steps(loop_steps(duration))
}

/// Continuous phase 0..1 of a motion repeating every `period`, for large movements that need every frame
/// (the caller requests them, see [`next_frame`]); small decorations use [`looped`].
pub(crate) fn phase(period: Duration) -> f32 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    phase_at(START.elapsed(), period)
}

fn phase_at(elapsed: Duration, period: Duration) -> f32 {
    // Remainder before the float conversion, so it stays precise after days of uptime.
    (elapsed.as_nanos() % period.as_nanos()) as f32 / period.as_nanos() as f32
}

fn loop_steps(duration: Duration) -> usize {
    (duration.as_millis() / LOOP_STEP.as_millis()).max(1) as usize
}

pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// Ease-out that slightly overshoots the target and comes back (for a "pop" effect).
pub(crate) fn ease_out_back(t: f32) -> f32 {
    let (c1, t) = (1.70158, t.clamp(0., 1.) - 1.);
    1. + (c1 + 1.) * t.powi(3) + c1 * t.powi(2)
}

/// Easing for an `Animation` shared by several elements in sequence (stagger):
/// this element stays still until `delay`, then moves for `span` (both fractions 0..1 of the
/// total animation duration).
pub(crate) fn staggered(delay: f32, span: f32) -> impl Fn(f32) -> f32 {
    move |t| ease_out_cubic((t - delay) / span)
}

/// Mix of two colors; `t` clamped to 0..1 (a spring can slightly overshoot 1).
pub(crate) fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    let lerp = |x: f32, y: f32| x + (y - x) * t;
    Rgba { r: lerp(a.r, b.r), g: lerp(a.g, b.g), b: lerp(a.b, b.b), a: lerp(a.a, b.a) }
}

/// Exit animation duration for popups, dialogs, and the find box.
pub(crate) const EXIT: Duration = Duration::from_millis(150);

/// Exit animation progress `elapsed` since closing: 1 (just closed) down to 0 with
/// acceleration (ease-in), `None` once finished.
pub(crate) fn exit_progress(elapsed: Duration, duration: Duration) -> Option<f32> {
    let p = elapsed.as_secs_f32() / duration.as_secs_f32().max(f32::EPSILON);
    (p < 1.).then_some(1. - p * p)
}

/// Something just closed but still drawn briefly while it exits (GPUI immediately drops
/// elements that are no longer rendered, so the content is kept here until the animation finishes).
pub(crate) struct Closing<T> {
    pub(crate) value: T,
    since: Instant,
}

impl<T> Closing<T> {
    pub(crate) fn new(value: T) -> Self {
        Self { value, since: Instant::now() }
    }

    /// Exit progress for this frame (see [`exit_progress`]); while still running, the next frame
    /// is requested. `reduce_motion` finishes immediately.
    pub(crate) fn progress(&self, reduce_motion: bool, window: &Window) -> Option<f32> {
        let t = exit_progress(self.since.elapsed(), EXIT).filter(|_| !reduce_motion);
        if t.is_some() {
            window.request_animation_frame();
        }
        t
    }

    /// Current exit progress without requesting a frame (the caller requests it via [`Self::progress`]).
    pub(crate) fn now(&self) -> Option<f32> {
        exit_progress(self.since.elapsed(), EXIT)
    }
}

/// `Option` state closed from many places (menus): just observe it every render; when it
/// becomes `None`, its last value is still drawn briefly while exiting.
pub(crate) struct Fade<T> {
    shown: Option<T>,
    closing: Option<Closing<T>>,
}

impl<T> Default for Fade<T> {
    fn default() -> Self {
        Self { shown: None, closing: None }
    }
}

impl<T: Clone> Fade<T> {
    pub(crate) fn observe(&mut self, current: Option<&T>) {
        match current {
            Some(v) => (self.shown, self.closing) = (Some(v.clone()), None),
            None => {
                if let Some(v) = self.shown.take() {
                    self.closing = Some(Closing::new(v));
                }
            }
        }
    }

    /// The value currently exiting and its progress for this frame.
    pub(crate) fn exiting(&self, reduce_motion: bool, window: &Window) -> Option<(&T, f32)> {
        let c = self.closing.as_ref()?;
        Some((&c.value, c.progress(reduce_motion, window)?))
    }
}

/// Small popup (picker, dialog, menu): enters fading in while sliding `dy` px into position;
/// with `exit` (progress from [`Closing`]) the reverse.
pub(crate) fn popup<E: IntoElement + Styled + 'static>(el: E, id: impl Into<ElementId>, dy: f32, exit: Option<f32>) -> AnyElement {
    let slide = move |d: E, t: f32| d.opacity(t).mt(px(dy * (1. - t)));
    match exit {
        None => el.with_animation(id, Animation::new(ENTER).with_easing(ease_out_cubic), slide).into_any_element(),
        Some(t) => slide(el, t).into_any_element(),
    }
}

/// A value moving from its current position to the target within `duration` (ease-out). A new
/// target midway continues from the position at that moment, so it doesn't jump.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
}

impl Tween {
    pub(crate) fn new(value: f32, duration: Duration) -> Self {
        Self { from: value, to: value, start: Instant::now(), duration }
    }

    pub(crate) fn target(&self) -> f32 {
        self.to
    }

    fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.;
        }
        (now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32()).min(1.)
    }

    pub(crate) fn value_at(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * ease_out_cubic(self.progress(now))
    }

    pub(crate) fn is_running(&self, now: Instant) -> bool {
        self.from != self.to && self.progress(now) < 1.
    }

    pub(crate) fn set(&mut self, to: f32, now: Instant) {
        if to != self.to {
            self.from = self.value_at(now);
            self.to = to;
            self.start = now;
        }
    }

    pub(crate) fn jump(&mut self, to: f32) {
        self.from = to;
        self.to = to;
    }

    /// Aim at `target` and return the value for this frame; while still moving, the next frame
    /// is requested. `reduce_motion` jumps straight to the target.
    /// The frame is requested by notifying `wake` (see `next_frame`).
    pub(crate) fn drive<T: 'static>(&mut self, target: f32, reduce_motion: bool, window: &Window, wake: &gpui::Entity<T>) -> f32 {
        if reduce_motion {
            self.jump(target);
            return target;
        }
        let now = Instant::now();
        self.set(target, now);
        if self.is_running(now) {
            next_frame(window, wake);
        }
        self.value_at(now)
    }
}

/// Longest time one frame advances an animation: after a hitch it goes on from where it was, instead of
/// jumping ahead by the time that was lost.
const MAX_STEP: Duration = Duration::from_millis(34);

/// Time since the last frame (`at`), for animations that advance step by step.
pub(crate) fn frame_step(at: &mut Option<Instant>) -> Duration {
    let now = Instant::now();
    at.replace(now).map_or(Duration::ZERO, |at| now - at).min(MAX_STEP)
}

/// Slow start, slow end.
pub(crate) fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// A value following its target like a spring that never overshoots. Unlike [`Tween`] it keeps its speed when the
/// target changes midway, so going back and forth has no jerks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Glide {
    value: f32,
    velocity: f32,
    to: f32,
    /// Per second; settled (within 1 %) after about 6.6 / `rate`.
    rate: f32,
    /// Last step; `None` at rest.
    at: Option<Instant>,
}

impl Glide {
    pub(crate) fn new(value: f32, settle: Duration) -> Self {
        Self { value, velocity: 0., to: value, rate: 6.6 / settle.as_secs_f32(), at: None }
    }

    pub(crate) fn value(&self) -> f32 {
        self.value
    }

    pub(crate) fn target(&self) -> f32 {
        self.to
    }

    /// Be at `value` right away, at rest (something held by the mouse).
    pub(crate) fn jump(&mut self, value: f32) {
        (self.value, self.velocity, self.to, self.at) = (value, 0., value, None);
    }

    pub(crate) fn aim(&mut self, target: f32) {
        self.to = target;
    }

    /// Advance by `dt`, for values that move together in steps of their own ([`Glide::drive`] otherwise).
    pub(crate) fn step(&mut self, dt: Duration) {
        // Exact solution of the critically damped spring, so the result doesn't depend on the frame rate.
        let (dt, x) = (dt.as_secs_f32(), self.value - self.to);
        let (c, decay) = (self.velocity + self.rate * x, (-self.rate * dt).exp());
        self.value = self.to + (x + c * dt) * decay;
        self.velocity = (self.velocity - self.rate * c * dt) * decay;
        if (self.value - self.to).abs() < 0.002 && self.velocity.abs() < 0.05 {
            (self.value, self.velocity, self.at) = (self.to, 0., None);
        }
    }

    /// Aim at `target` and advance to this frame (once per render); while still moving, the next frame is requested by
    /// notifying `wake` (see `next_frame`). `reduce_motion` jumps straight to the target.
    pub(crate) fn drive<T: 'static>(&mut self, target: f32, reduce_motion: bool, window: &Window, wake: &gpui::Entity<T>) -> f32 {
        self.to = target;
        if reduce_motion {
            (self.value, self.velocity, self.at) = (target, 0., None);
        } else if self.value != target || self.velocity != 0. {
            let dt = frame_step(&mut self.at);
            self.step(dt);
            if self.at.is_some() {
                next_frame(window, wake);
            }
        }
        self.value
    }
}

/// Like `Window::request_animation_frame`, but the next frame notifies `wake` instead of the view
/// being rendered. With an empty child view as `wake`, the parent is redrawn without its observers
/// running: for `Workspace` that keeps the pane content cache (`Workspace::embed`) valid.
pub(crate) fn next_frame<T: 'static>(window: &Window, wake: &gpui::Entity<T>) {
    let wake = wake.downgrade();
    window.on_next_frame(move |_, cx| _ = wake.update(cx, |_, cx| cx.notify()));
}

/// Frame of a decorative animation that keeps moving slowly (popup edge embers): ±30 fps is smooth enough.
pub(crate) const AMBIENT_FRAME: Duration = Duration::from_millis(33);

/// Wakes a view every `every` via a timer, for decorative animations that keep running.
/// `request_animation_frame` redraws the whole window (including the `Workspace` render) every
/// vsync; this limits it to a rate sufficient for slow motion.
#[derive(Default)]
pub(crate) struct Ticker(Option<(Instant, Task<()>)>);

impl Ticker {
    /// Call every render while the animation is visible. Renders between two ticks (typing)
    /// don't reschedule.
    /// `every` zero = next frame (follows vsync, for fast motion that must be smooth).
    /// The tick notifies `target` (e.g. a small child view of `V`, so `V` is redrawn as its parent
    /// without calling `V`'s observers).
    pub(crate) fn schedule_to<V: 'static, T: 'static>(&mut self, every: Duration, target: gpui::WeakEntity<T>, window: &mut Window, cx: &mut Context<V>) {
        if every.is_zero() {
            self.0 = None;
            window.on_next_frame(move |_, cx| _ = target.update(cx, |_, cx| cx.notify()));
            return;
        }
        let now = Instant::now();
        // A timer may fire slightly early: anything with less than half the interval left counts
        // as already fired.
        if self.0.as_ref().is_some_and(|(due, _)| due.saturating_duration_since(now) > every / 2) {
            return;
        }
        self.schedule_target_at(now + every, target, window, cx);
    }

    /// Keep the tick schedule while a new image can be shown on the next vsync.
    pub(crate) fn schedule_to_on_cadence<V: 'static, T: 'static>(
        &mut self, every: Duration, target: gpui::WeakEntity<T>, window: &mut Window, cx: &mut Context<V>,
    ) {
        let previous = self.0.as_ref().map(|(due, _)| *due);
        if let Some(due) = next_tick_on_cadence(previous, Instant::now(), every) {
            self.schedule_target_at(due, target, window, cx);
        }
    }

    fn schedule_target_at<V: 'static, T: 'static>(
        &mut self, due: Instant, target: gpui::WeakEntity<T>, window: &mut Window, cx: &mut Context<V>,
    ) {
        let task = cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(due.saturating_duration_since(Instant::now())).await;
            target.update(cx, |_, cx| cx.notify()).ok();
        });
        self.0 = Some((due, task));
    }

    /// The animation is no longer visible: the next tick is cancelled.
    pub(crate) fn stop(&mut self) {
        self.0 = None;
    }
}

fn next_tick_on_cadence(previous: Option<Instant>, now: Instant, every: Duration) -> Option<Instant> {
    match previous {
        Some(due) if due > now && due - now <= every => None,
        Some(due) if due <= now && now - due < every => Some(due + every),
        _ => Some(now + every),
    }
}

/// Duration for the leading edge of the selected-item highlight to glide to its new row; the trailing edge follows
/// more slowly, so the highlight stretches briefly then contracts (like a liquid).
const GLIDE_LEAD: Duration = Duration::from_millis(90);
const GLIDE_TRAIL: Duration = Duration::from_millis(220);
/// Jumps farther than this (rows) are not glided: page moves, wrapping to the other end.
const LIST_GLIDE_MAX: f32 = 6.;

/// Selected-item highlight gliding between rows of a list with uniform row height. Each row
/// being passed draws its own slice of the highlight under its content (see [`glide_slice`];
/// the row is `relative` + `overflow_hidden`), so the list's scroll position need not be known and
/// other rows' text isn't covered. Holds the top and bottom edges (in rows).
#[derive(Default)]
pub(crate) struct ListGlide(Cell<Option<(Tween, Tween)>>);

impl ListGlide {
    /// Highlight range (top and bottom rows touched, fractional) for this frame,
    /// heading to `selected`; `None` without a selection. While still moving, the next frame is requested.
    pub(crate) fn span(&self, selected: Option<usize>, reduce_motion: bool, window: &Window) -> Option<(f32, f32)> {
        let target = selected? as f32;
        let now = Instant::now();
        let (mut top, mut bottom) = match self.0.get() {
            Some((a, b)) if !reduce_motion && (a.target() - target).abs() <= LIST_GLIDE_MAX => (a, b),
            _ => (Tween::new(target, GLIDE_LEAD), Tween::new(target, GLIDE_LEAD)),
        };
        if top.target() != target {
            // The edge in the direction of motion leads, the other edge lags.
            let (t, b) = if target > top.target() { (GLIDE_TRAIL, GLIDE_LEAD) } else { (GLIDE_LEAD, GLIDE_TRAIL) };
            (top, bottom) = (Tween::new(top.value_at(now), t), Tween::new(bottom.value_at(now), b));
            top.set(target, now);
            bottom.set(target, now);
        }
        if top.is_running(now) || bottom.is_running(now) {
            window.request_animation_frame();
        }
        self.0.set(Some((top, bottom)));
        let (a, b) = (top.value_at(now), bottom.value_at(now));
        Some((a.min(b), a.max(b)))
    }

    /// List contents replaced (new query): the next selection is placed immediately, no glide.
    pub(crate) fn reset(&self) {
        self.0.set(None);
    }
}

/// Top offset and height (px, relative to row `row` of height `height`) of the highlight with range
/// `span` if it touches that row; the row clips the rest.
pub(crate) fn glide_slice(span: Option<(f32, f32)>, row: usize, height: f32) -> Option<(f32, f32)> {
    let (a, b) = span?;
    let r = row as f32;
    (a < r + 1. && b + 1. > r).then_some(((a - r) * height, (b - a + 1.) * height))
}

/// Selected-item highlight for row `row` (see [`ListGlide`]): selection background `bg`, a faint
/// `accent` gradient from the left, and a glowing `accent` line on the left edge. `inset` = distance from
/// the row's left and right edges.
pub(crate) fn glide_highlight(span: Option<(f32, f32)>, row: usize, height: f32, inset: f32, radius: f32, bg: Rgba, accent: Rgba) -> Option<gpui::Div> {
    use gpui::{ParentElement, Styled, div, linear_color_stop, linear_gradient};
    let (top, h) = glide_slice(span, row, height)?;
    let wash = linear_gradient(90., linear_color_stop(Rgba { a: 0.16, ..accent }, 0.), linear_color_stop(Rgba { a: 0., ..accent }, 0.7));
    let glow: gpui::Hsla = accent.into();
    Some(
        div()
            .absolute()
            .top(px(top))
            .left(px(inset))
            .right(px(inset))
            .h(px(h))
            .rounded(px(radius))
            .overflow_hidden()
            .bg(bg)
            // GPUI content masks are rectangular: the gradient is rounded by hand so it doesn't leak past the corner.
            .child(div().absolute().top_0().bottom_0().left_0().right_0().rounded(px(radius)).bg(wash))
            .child(div().absolute().left_0().top(px(5.)).bottom(px(5.)).w(px(2.)).rounded_full().bg(accent).shadow(vec![gpui::BoxShadow {
                color: glow.opacity(0.6),
                offset: gpui::point(px(0.), px(0.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            }])),
    )
}

/// How long the text cursor stays fully lit after typing/moving, before it starts blinking (ms).
const BLINK_SOLID: u64 = 600;
const BLINK_VISIBLE: u64 = 500;
const BLINK_HIDDEN: u64 = 300;
const BLINK_FADE: u64 = 160;
/// Fade in a few steps, not every frame, so blinking triggers only a few renders.
const BLINK_STEPS: u64 = 4;
const BLINK_PERIOD: u64 = BLINK_VISIBLE + 2 * BLINK_FADE + BLINK_HIDDEN;

/// Text cursor opacity `elapsed` after the last activity, and when (also counted from the
/// last activity) the opacity changes again. Cycle: lit → fade → off → appear.
/// Computed in whole milliseconds so phase boundaries are exact and the wake time is always ahead.
/// `fade` off (`editor.cursorBlinking: "blink"`): only on/off, waking twice per cycle
/// (it used to wake at every fade step that then got rounded: renders with no change).
pub(crate) fn caret_blink(elapsed: Duration, fade: bool) -> (f32, Duration) {
    let e = elapsed.as_millis() as u64;
    let fade_in = BLINK_VISIBLE + BLINK_FADE + BLINK_HIDDEN;
    // No fade: off in the middle of fading out, on again in the middle of fading in.
    let (off, on) = (BLINK_VISIBLE + BLINK_FADE / 2, fade_in + BLINK_FADE / 2);
    if e < BLINK_SOLID {
        return (1., Duration::from_millis(BLINK_SOLID + if fade { BLINK_VISIBLE } else { off }));
    }
    let base = BLINK_SOLID + (e - BLINK_SOLID) / BLINK_PERIOD * BLINK_PERIOD;
    let p = e - base;
    if !fade {
        let (alpha, next) = match p {
            p if p < off => (1., off),
            p if p < on => (0., on),
            _ => (1., BLINK_PERIOD + off),
        };
        return (alpha, Duration::from_millis(base + next));
    }
    let step = BLINK_FADE / BLINK_STEPS;
    let (alpha, next) = if p < BLINK_VISIBLE {
        (1., BLINK_VISIBLE)
    } else if p < BLINK_VISIBLE + BLINK_FADE {
        let q = (p - BLINK_VISIBLE) / step + 1;
        (1. - q as f32 / BLINK_STEPS as f32, BLINK_VISIBLE + q * step)
    } else if p < fade_in {
        (0., fade_in)
    } else {
        let q = (p - fade_in) / step + 1;
        (q as f32 / BLINK_STEPS as f32, fade_in + q * step)
    };
    (ease_out_cubic(alpha), Duration::from_millis(base + next))
}

/// Occasional shine on primary buttons: a bright band sweeps for `SHINE_SWEEP` every `SHINE_EVERY`.
const SHINE_EVERY: u64 = 7000;
const SHINE_SWEEP: u64 = 900;

/// Shared shine clock, so all buttons shine together (one wake for all of them).
static SHINE_EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// Sweep progress (0..1) if one is in progress, and when its owner needs to be woken again:
/// every frame while sweeping (`Duration::ZERO`, see [`Ticker::schedule_to`]; it used to be 20 fps and
/// the band looked choppy), afterwards straight to the next sweep (no frames).
fn shine_at(elapsed: Duration) -> (Option<f32>, Duration) {
    let ms = elapsed.as_millis() as u64 % SHINE_EVERY;
    match ms < SHINE_SWEEP {
        true => (Some(ms as f32 / SHINE_SWEEP as f32), Duration::ZERO),
        false => (None, Duration::from_millis(SHINE_EVERY - ms)),
    }
}

pub(crate) fn shine() -> (Option<f32>, Duration) {
    shine_at(SHINE_EPOCH.elapsed())
}

/// Shine strength: rises then falls along the sweep, so the band appears and disappears softly.
fn shine_alpha(t: f32, peak: f32) -> Rgba {
    Rgba { r: 1., g: 1., b: 1., a: peak * (t * std::f32::consts::PI).sin() }
}

/// Shine band for a pill button of height `h` px (its parent is `relative` + `overflow_hidden`). The band
/// is `h` wide with faded edges and stays inside the pill, so it doesn't poke out at its rounded corners.
pub(crate) fn shine_band(t: f32, h: f32) -> gpui::Div {
    use gpui::{ParentElement, div, linear_color_stop, linear_gradient, relative};
    let (clear, lit) = (Rgba { r: 1., g: 1., b: 1., a: 0. }, shine_alpha(t, 0.34));
    let half = |from, to| div().flex_1().h_full().bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)));
    let band = div().absolute().top_0().bottom_0().left(relative(ease_in_out(t))).w(px(h)).flex().child(half(clear, lit)).child(half(lit, clear));
    div().absolute().top_0().bottom_0().left_0().right(px(h)).child(band)
}

/// Flash for round buttons: a diagonal light that flares up then fades.
pub(crate) fn shine_glint(t: f32) -> gpui::Div {
    use gpui::{div, linear_color_stop, linear_gradient};
    let clear = Rgba { r: 1., g: 1., b: 1., a: 0. };
    div().absolute().top_0().left_0().size_full().rounded_full().bg(linear_gradient(135., linear_color_stop(shine_alpha(t, 0.5), 0.), linear_color_stop(clear, 0.75)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glide_keeps_its_speed_and_never_overshoots() {
        let frame = Duration::from_millis(8);
        let mut g = Glide::new(0., Duration::from_millis(400));
        (g.to, g.at) = (1., Some(Instant::now()));
        let mut steps = Vec::new();
        for _ in 0..10 {
            let before = g.value;
            g.step(frame);
            steps.push(g.value - before);
        }
        assert!(steps[0] < steps[3], "starts slowly");
        // Turned around midway: it still moves forward for a moment, slowing down.
        let before = g.value;
        g.to = 0.;
        g.step(Duration::from_millis(1));
        assert!(g.value > before);
        // The same path at any frame rate.
        let mut coarse = g;
        (0..4).for_each(|_| g.step(frame));
        coarse.step(frame * 4);
        assert!((g.value - coarse.value).abs() < 1e-4);
        for _ in 0..200 {
            g.step(frame);
            assert!(g.value >= 0.);
        }
        assert_eq!((g.value, g.at), (0., None), "at rest");
    }

    #[test]
    fn cadence_targets_50_updates_across_60_display_frames() {
        let start = Instant::now();
        let every = Duration::from_millis(20);
        let mut due = next_tick_on_cadence(None, start, every);
        let mut updates = 0;
        for frame in 1..=60 {
            let now = start + Duration::from_micros(frame * 1_000_000 / 60);
            if due.is_some_and(|due| due <= now) {
                updates += 1;
                due = next_tick_on_cadence(due, now, every);
            }
        }
        assert_eq!(updates, 50);
    }

    #[test]
    fn shine_sweeps_briefly_then_sleeps_until_next() {
        let ms = Duration::from_millis;
        assert_eq!(shine_at(ms(0)), (Some(0.), Duration::ZERO), "starts sweeping");
        assert!(matches!(shine_at(ms(450)), (Some(t), d) if (t - 0.5).abs() < 1e-6 && d.is_zero()));
        assert_eq!(shine_at(ms(SHINE_SWEEP)), (None, ms(SHINE_EVERY - SHINE_SWEEP)), "done: sleep until the next sweep");
        assert_eq!(shine_at(ms(SHINE_EVERY + 100)).1, Duration::ZERO, "repeats every period");
        assert_eq!(shine_alpha(0., 1.).a, 0.);
    }

    #[test]
    fn phase_moves_every_frame_even_after_days() {
        let (period, frame) = (Duration::from_millis(1400), Duration::from_micros(16_667));
        let days = period * 500_000;
        assert_eq!(phase_at(days, period), 0.);
        let step = phase_at(days + frame * 2, period) - phase_at(days + frame, period);
        assert!((step - 0.0119).abs() < 1e-4, "one 60 Hz frame of progress ({step})");
    }

    #[test]
    fn looped_steps_land_on_the_shared_grid() {
        // Step boundaries for each duration fall on multiples of `LOOP_STEP`, so they all wake together.
        for ms in [1050, 1100, 1300, 1800, 2400] {
            let d = Duration::from_millis(ms);
            assert_eq!(d / loop_steps(d) as u32, LOOP_STEP, "{ms}");
        }
    }

    #[test]
    fn tween_retargets_from_current_value() {
        let now = Instant::now();
        let mut t = Tween::new(0., Duration::from_millis(100));
        assert!(!t.is_running(now));
        t.set(100., now);
        assert_eq!(t.value_at(now), 0.);
        let mid = now + Duration::from_millis(50);
        let v = t.value_at(mid);
        assert!(v > 50. && v < 100., "ease-out: more than halfway at half time ({v})");
        t.set(0., mid);
        assert_eq!(t.value_at(mid), v, "new target starts from the current position");
        assert_eq!(t.value_at(mid + Duration::from_millis(100)), 0.);
        assert!(!t.is_running(mid + Duration::from_millis(100)));
    }

    #[test]
    fn glide_slice_touches_only_overlapped_rows() {
        assert_eq!(glide_slice(Some((3., 3.)), 3, 20.), Some((0., 20.)), "at rest: exactly on its row");
        assert_eq!(glide_slice(Some((3., 3.)), 2, 20.), None);
        assert_eq!(glide_slice(Some((3., 3.)), 4, 20.), None);
        // Halfway from 2 to 3: its top is in row 2 (down 10 px), its bottom in row 3.
        assert_eq!(glide_slice(Some((2.5, 2.5)), 2, 20.), Some((10., 20.)));
        assert_eq!(glide_slice(Some((2.5, 2.5)), 3, 20.), Some((-10., 20.)));
        // Stretched from 2 to 3: two rows tall, drawn in both.
        assert_eq!(glide_slice(Some((2., 3.)), 2, 20.), Some((0., 40.)));
        assert_eq!(glide_slice(Some((2., 3.)), 3, 20.), Some((-20., 40.)));
        assert_eq!(glide_slice(Some((2., 3.)), 4, 20.), None);
        assert_eq!(glide_slice(None, 0, 20.), None);
    }

    #[test]
    fn caret_stays_solid_then_blinks_with_future_wakeups() {
        for fade in [true, false] {
            assert_eq!(caret_blink(Duration::ZERO, fade).0, 1.);
            assert_eq!(caret_blink(Duration::from_millis(590), fade).0, 1., "fully lit after activity");
            let hidden = BLINK_SOLID + BLINK_VISIBLE + BLINK_FADE + 100;
            assert_eq!(caret_blink(Duration::from_millis(hidden), fade).0, 0.);
            let mut seen_partial = false;
            for ms in 0..5000 {
                let e = Duration::from_millis(ms);
                let (alpha, next) = caret_blink(e, fade);
                assert!((0. ..=1.).contains(&alpha));
                assert!(next > e, "next wake time is always in the future ({ms} ms)");
                assert!(next - e <= Duration::from_millis(BLINK_SOLID + BLINK_VISIBLE + BLINK_FADE), "doesn't sleep too long");
                seen_partial |= alpha > 0. && alpha < 1.;
            }
            assert_eq!(seen_partial, fade, "fade phase only with fade");
        }
    }

    #[test]
    fn blink_without_fade_wakes_only_when_caret_toggles() {
        // Follow the wake chain like the editor timer: every wake must change the opacity.
        let (mut alpha, mut at) = caret_blink(Duration::ZERO, false);
        let mut wakes = 0;
        while at < Duration::from_millis(BLINK_SOLID + 10 * BLINK_PERIOD) {
            let (next_alpha, next_at) = caret_blink(at, false);
            assert_ne!(next_alpha, alpha, "wake without change at {at:?}");
            (alpha, at, wakes) = (next_alpha, next_at, wakes + 1);
        }
        assert!(wakes <= 2 * 10 + 1, "two wakes per cycle ({wakes})");
    }

    #[test]
    fn exit_runs_from_one_down_and_then_ends() {
        let d = Duration::from_millis(100);
        assert_eq!(exit_progress(Duration::ZERO, d), Some(1.));
        let mid = exit_progress(Duration::from_millis(50), d).unwrap();
        assert!(mid > 0.5 && mid < 1., "ease-in: still more than half at half time ({mid})");
        assert_eq!(exit_progress(d, d), None);
        assert_eq!(exit_progress(Duration::from_secs(5), d), None);
    }

    #[test]
    fn fade_keeps_last_value_only_after_close() {
        let mut f = Fade::default();
        f.observe(None);
        assert!(f.closing.is_none(), "never opened: nothing exits");
        f.observe(Some(&1));
        f.observe(Some(&2));
        assert!(f.closing.is_none(), "changing the value (switching menus) is not a close");
        f.observe(None);
        assert_eq!(f.closing.as_ref().map(|c| c.value), Some(2), "the last value is what exits");
        f.observe(None);
        assert!(f.closing.is_some(), "the next render doesn't restart it");
        f.observe(Some(&3));
        assert!(f.closing.is_none(), "opened again: the exiting remainder is dropped");
    }

    #[test]
    fn easing_ends_and_mix_clamps() {
        assert_eq!(ease_out_cubic(0.), 0.);
        assert_eq!(ease_out_cubic(1.), 1.);
        assert!(ease_out_back(0.7) > 1., "overshoots the target");
        assert!((ease_out_back(1.) - 1.).abs() < 1e-6);
        let f = staggered(0.5, 0.5);
        assert_eq!((f(0.2), f(1.)), (0., 1.));
        let (a, b) = (Rgba { r: 0., g: 0., b: 0., a: 1. }, Rgba { r: 1., g: 1., b: 1., a: 1. });
        assert_eq!(mix(a, b, 2.).r, 1.);
        assert_eq!(mix(a, b, 0.5).g, 0.5);
    }
}
