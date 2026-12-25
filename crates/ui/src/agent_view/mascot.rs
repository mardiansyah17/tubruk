//! Agent mascot on the composer's top edge: Claude Code (`tubruk.claudeCode.mascot`) a round orange
//! four-legged creature, Codex (`tubruk.codex.mascot`) a small robot with a blue cloud head and a
//! dark visor (cyan eyes, `>_` while working), Gemini (`tubruk.gemini.mascot`) its four-pointed star in Google's colors,
//! with little legs.
//!
//! Behavior: walks while humming now and then, looks around, sits, jumps for joy;
//! nods along with typing, startles then runs while the agent works, jumps happily when the
//! turn finishes, waves when woken, stretches then sleeps (breathing slowly, a floating "z"; frames
//! thinned to `SLEEP_FRAME`) when the chat is left alone. Clicked = petted: jumps with a heart. The behavior logic (`Mascot::step`) is without
//! GPUI so it can be tested.

use std::cell::RefCell;
use std::f32::consts::PI;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::agent::Agent;
use gpui::{Bounds, IntoElement, PathBuilder, Styled, Window, fill, point, px, rgba, size};

/// Claude's body size (logical px): width, height, and leg length; arms stick out `ARM` on each side.
const BODY_W: f32 = 38.;
const BODY_H: f32 = 24.;
const LEG: f32 = 8.;
const ARM: f32 = 6.;
/// Drawing scale: all sizes in this file are in px before being enlarged by `ZOOM`.
const ZOOM: f32 = 1.2;
/// Mascot width.
const WIDTH: f32 = BODY_W + 2. * ARM;
/// Width of the clickable area (logical px).
pub(super) const HIT_WIDTH: f32 = WIDTH * ZOOM;
/// Element height: mascot + room for jumps and emotes above it.
pub(super) const HEIGHT: f32 = 76.;
/// Height of the clickable area, measured up from the composer edge.
const HIT: f32 = 44.;
pub(super) const HIT_HEIGHT: f32 = HIT * ZOOM;
/// Distance from the composer corner, so the mascot doesn't stand on the rounded corner.
pub(super) const MARGIN: f32 = 22.;
const BODY: u32 = 0xD77757;
const EYE: u32 = 0x1F1A17;
/// Codex robot colors: cloud head, body (darker), visor, face glow, chest mark.
const CLOUD: u32 = 0x4A67F5;
const TORSO: u32 = 0x3A55E0;
const VISOR: u32 = 0x18215E;
const GLOW: u32 = 0x7CEBFF;
const CHEST: u32 = 0xE4EAFF;
/// Gemini star: body (and left point), the top, right, and bottom points, and legs and arms.
const STAR: u32 = 0x4C94FF;
const STAR_TIPS: [(f32, u32); 3] = [(0., 0xFF5E50), (1., 0xFFCB2E), (2., 0x4CCB74)];
const LIMB: u32 = 0x2F78EA;
/// Half the star's width and height.
const STAR_SIZE: (f32, f32) = (25., 22.);
/// Blushing cheeks, heart, and sparkle.
const BLUSH: u32 = 0xFF8FA3;
const HEART: u32 = 0xFF5C8A;
const SPARK: u32 = 0xFFD34D;
/// Duration of one jump and of a floating emote (seconds).
const HOP: f32 = 0.45;
const EMOTE: f32 = 1.6;
/// How long it stays awake without focus (seconds): after input is left, petting, or a turn finishes.
const ALERT: f32 = 40.;
/// Nap (seconds, random within this range), then it wakes by itself and plays for `NAP_ALERT` seconds.
const NAP: (f32, f32) = (12., 25.);
const NAP_ALERT: f32 = 20.;
/// Time for one "z" to rise from the head until it vanishes (seconds).
const Z_RISE: f32 = 2.7;
/// Frame interval while sleeping: motion is slow, so 10 fps is enough and cheap.
const SLEEP_FRAME: Duration = Duration::from_millis(100);
pub(super) const CODEX_FRAME: Duration = Duration::from_millis(20);

/// Shared tick interval for the mascot and the embers on the composer edge.
pub(super) fn frame_interval(agent: Agent, moving: bool, sleeping: bool, glowing: bool) -> Option<Duration> {
    match (moving, sleeping, glowing) {
        (true, false, _) if agent == Agent::Codex => Some(CODEX_FRAME),
        (true, true, false) => Some(SLEEP_FRAME),
        (true, _, _) | (_, _, true) => Some(crate::anim::AMBIENT_FRAME),
        _ => None,
    }
}

/// Chat state the mascot reacts to.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Mood {
    pub focused: bool,
    pub busy: bool,
    pub typing: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Walk,
    Stand,
    /// Looking left and right.
    Look,
    Sit,
    /// Jumping around for joy.
    Hop,
    Wave,
    /// Stretching before sleep.
    Stretch,
    Sleep,
    /// Being dragged by the user along the edge.
    Held,
}

/// Symbol floating up above the head.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Emote {
    Love,
    Sparkle,
    Surprise,
    Note,
    Question,
}

pub(super) struct Mascot {
    /// Position along the edge, 0 = left, 1 = right.
    x: f32,
    /// Facing direction: -1 left, 1 right.
    dir: f32,
    act: Act,
    /// Remaining time (seconds) of the current behavior and how long it has been running.
    left: f32,
    act_t: f32,
    /// Animation clock (steps, breathing).
    clock: f32,
    /// Seconds until the next blink; negative = blinking.
    blink: f32,
    /// The emote currently floating and its age.
    emote: Option<(Emote, f32)>,
    /// Remaining seconds to stay awake even when input is not focused.
    alert: f32,
    /// Mood of the previous frame, to detect the agent starting/finishing work.
    prev: Mood,
    rng: u64,
    /// Active drag: mouse distance to the mascot's left, initial mouse x, and whether it has moved yet
    /// (not yet = a plain click, petting).
    drag: Option<(f32, f32, bool)>,
    /// Composer left x (window px) at the last paint, to translate the mouse position.
    origin_x: f32,
    /// Width of the last drawn track (px), for speed in px/second.
    track: f32,
    last: Option<Instant>,
}

impl Mascot {
    pub fn new(seed: u64) -> Self {
        Mascot {
            x: 0.15,
            dir: 1.,
            act: Act::Sleep,
            left: 0.,
            act_t: 0.,
            clock: 0.,
            blink: 3.,
            emote: None,
            alert: 0.,
            drag: None,
            origin_x: 0.,
            prev: Mood::default(),
            rng: seed | 1,
            track: 300.,
            last: None,
        }
    }

    fn random(&mut self) -> f32 {
        // xorshift64, good enough for random behavior.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 24) as f32
    }

    fn set(&mut self, act: Act, secs: f32) {
        (self.act, self.left, self.act_t) = (act, secs, 0.);
    }

    /// Mascot left position (px from the composer's left), for the click area.
    pub fn left_px(&self) -> f32 {
        MARGIN + self.x * self.track.max(0.)
    }

    /// Petted (clicked): jumps for joy with a heart, also wakes it.
    pub fn poke(&mut self) {
        self.set(Act::Hop, 2. * HOP);
        self.emote = Some((Emote::Love, 0.));
        self.alert = ALERT;
        self.last = None;
    }

    /// Mouse pressed over the mascot (`mouse_x` window px): start lifting.
    pub fn grab(&mut self, mouse_x: f32) {
        self.drag = Some((mouse_x - self.origin_x - self.left_px(), mouse_x, false));
        self.set(Act::Held, f32::INFINITY);
        self.alert = ALERT;
        self.last = None;
    }

    /// Mouse moved while lifted: the mascot follows, staying on the composer's top edge.
    /// Picked up by the mouse.
    pub(super) fn held(&self) -> bool {
        self.drag.is_some()
    }

    fn drag_to(&mut self, mouse_x: f32) {
        let Some((offset, start, moved)) = self.drag else { return };
        let x = ((mouse_x - self.origin_x - offset - MARGIN) / self.track.max(1.)).clamp(0., 1.);
        if (x - self.x).abs() > f32::EPSILON {
            self.dir = if x > self.x { 1. } else { -1. };
        }
        self.x = x;
        self.drag = Some((offset, start, moved || (mouse_x - start).abs() > 3.));
    }

    /// Mouse released: put down (landing with a small bounce), or petted if it didn't move.
    fn release(&mut self) {
        match self.drag.take() {
            Some((_, _, true)) => self.set(Act::Hop, HOP),
            Some(_) => self.poke(),
            None => {}
        }
    }

    /// Moving (the last frame still animated it).
    pub fn moving(&self) -> bool {
        self.last.is_some()
    }

    /// Sleeping: redrawing every [`SLEEP_FRAME`] is enough.
    pub fn sleeping(&self) -> bool {
        self.act == Act::Sleep && self.emote.is_none()
    }

    /// Advance `dt` seconds. Returns `true` while the mascot is still moving (needs another frame);
    /// sleep also moves (breathing, "z"), just less often (see [`Self::sleeping`]).
    fn step(&mut self, dt: f32, mood: Mood) -> bool {
        if self.prev.focused && !mood.focused {
            self.alert = ALERT;
        }
        self.alert = (self.alert - dt).max(0.);
        let awake = mood.focused || mood.busy || self.alert > 0.;
        self.clock += dt;
        self.act_t += dt;
        self.left -= dt;
        self.blink -= dt;
        if self.blink < -0.12 {
            self.blink = 2. + 3. * self.random();
        }
        if let Some((_, t)) = &mut self.emote {
            *t += dt;
            if *t > EMOTE {
                self.emote = None;
            }
        }
        let prev = std::mem::replace(&mut self.prev, mood);
        if self.act == Act::Held {
            return true;
        }
        if mood.busy && !prev.busy {
            // Agent started working: startled briefly, then runs.
            self.emote = Some((Emote::Surprise, 0.));
            self.set(Act::Stand, 0.5);
        } else if !mood.busy && prev.busy {
            // Turn finished: happy jump.
            self.emote = Some((Emote::Sparkle, 0.));
            self.set(Act::Hop, 3. * HOP);
            self.alert = ALERT;
        } else if awake && matches!(self.act, Act::Sleep | Act::Stretch) {
            // Woken up: waves.
            self.set(Act::Wave, 1.3);
        } else if !awake && !matches!(self.act, Act::Sleep | Act::Stretch | Act::Hop) && self.left > 1. {
            // Left alone: finish the current behavior shortly, then stretch and sleep.
            self.left = 1.;
        }
        if self.left <= 0. {
            self.next(awake, mood.busy);
        }
        if mood.typing && matches!(self.act, Act::Walk | Act::Stand | Act::Look | Act::Sit) && !(mood.busy && self.act == Act::Walk) {
            // Sits nodding along with typing.
            if self.act != Act::Stand {
                self.set(Act::Stand, 0.4);
            }
            self.left = self.left.max(0.4);
        }
        match self.act {
            Act::Walk => {
                let speed = if mood.busy { 70. } else { 28. };
                self.x += self.dir * speed * dt / self.track.max(1.);
                if !(0. ..=1.).contains(&self.x) {
                    self.x = self.x.clamp(0., 1.);
                    self.dir = -self.dir;
                }
            }
            Act::Look => {
                // Looks around every 0.7 seconds.
                let flips = |t: f32| (t / 0.7) as i32;
                if flips(self.act_t) != flips(self.act_t - dt) {
                    self.dir = -self.dir;
                }
            }
            _ => {}
        }
        true
    }

    /// Pick the next behavior after the current one runs out.
    fn next(&mut self, awake: bool, busy: bool) {
        if self.act == Act::Sleep {
            // Nap over: wakes by itself, waves, then plays for a while.
            self.alert = NAP_ALERT;
            self.set(Act::Wave, 1.3);
            return;
        }
        if !awake {
            if self.act == Act::Stretch {
                let nap = NAP.0 + (NAP.1 - NAP.0) * self.random();
                self.set(Act::Sleep, nap);
            } else {
                self.set(Act::Stretch, 1.2);
            }
            return;
        }
        let r = self.random();
        let secs = 1. + 2.5 * self.random();
        if busy || r < 0.45 {
            self.set(Act::Walk, secs);
            if self.random() < 0.3 {
                self.dir = -self.dir;
            }
            if !busy && self.random() < 0.25 {
                self.emote = Some((Emote::Note, 0.));
            }
        } else if r < 0.63 {
            self.set(Act::Stand, secs);
        } else if r < 0.78 {
            self.set(Act::Look, 2.1);
            if self.random() < 0.4 {
                self.emote = Some((Emote::Question, 0.));
            }
        } else if r < 0.92 {
            self.set(Act::Sit, secs + 1.);
        } else {
            self.set(Act::Hop, 2. * HOP);
            self.emote = Some((Emote::Sparkle, 0.));
        }
    }
}

/// Facial expression.
#[derive(Clone, Copy, PartialEq)]
enum Face {
    Open,
    Closed,
    /// `^ ^`
    Happy,
    /// Heart eyes.
    Love,
    Surprised,
    /// Codex: `>_` prompt.
    Work,
}

/// Painter with squash & stretch: local coordinates (px from the element's top left) are scaled
/// by `sx`/`sy` around the feet's center point.
struct Pen {
    origin: gpui::Point<gpui::Pixels>,
    x0: f32,
    anchor: (f32, f32),
    scale: (f32, f32),
}

// Drawing functions take position, size, and color as loose numbers, like GPUI's quad API.
#[allow(clippy::too_many_arguments)]
impl Pen {
    fn at(&self, x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
        let (ax, ay) = self.anchor;
        let (sx, sy) = self.scale;
        point(self.origin.x + px(self.x0 + (ax + (x - ax) * sx) * ZOOM), self.origin.y + px((ay - (ay - y) * sy) * ZOOM))
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, window: &mut Window) {
        self.rect_a(x, y, w, h, r, c, 1., window);
    }

    fn rect_a(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, alpha: f32, window: &mut Window) {
        let (sx, sy) = self.scale;
        let o = self.at(x, y);
        let q = fill(Bounds::new(o, size(px(w * sx * ZOOM), px(h * sy * ZOOM))), color(c, alpha)).corner_radii(px(r * sx.min(sy) * ZOOM));
        window.paint_quad(q);
    }

    fn line(&self, pts: &[(f32, f32)], w: f32, c: u32, alpha: f32, window: &mut Window) {
        let mut path = PathBuilder::stroke(px(w * ZOOM));
        for (i, &(x, y)) in pts.iter().enumerate() {
            if i == 0 {
                path.move_to(self.at(x, y));
            } else {
                path.line_to(self.at(x, y));
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color(c, alpha));
        }
    }

    /// A heart `s` wide centered at (`cx`, `cy`).
    fn heart(&self, cx: f32, cy: f32, s: f32, c: u32, alpha: f32, window: &mut Window) {
        let p = |x: f32, y: f32| self.at(cx + x * s, cy + y * s);
        let mut b = PathBuilder::fill();
        b.move_to(p(0., 0.45));
        b.cubic_bezier_to(p(-0.5, -0.12), p(-0.1, 0.35), p(-0.5, 0.1));
        b.cubic_bezier_to(p(0., -0.22), p(-0.5, -0.48), p(-0.1, -0.52));
        b.cubic_bezier_to(p(0.5, -0.12), p(0.1, -0.52), p(0.5, -0.48));
        b.cubic_bezier_to(p(0., 0.45), p(0.5, 0.1), p(0.1, 0.35));
        b.close();
        if let Ok(path) = b.build() {
            window.paint_path(path, color(c, alpha));
        }
    }

    /// Fill the polygon `pts`.
    fn polygon(&self, pts: impl Iterator<Item = (f32, f32)>, c: u32, window: &mut Window) {
        let mut b = PathBuilder::fill();
        for (i, (x, y)) in pts.enumerate() {
            match i {
                0 => b.move_to(self.at(x, y)),
                _ => b.line_to(self.at(x, y)),
            }
        }
        b.close();
        if let Ok(path) = b.build() {
            window.paint_path(path, color(c, 1.));
        }
    }

    /// A pair of eyes centered at `cx` (center-to-center distance `gap`), middle row `cy`.
    fn eyes(&self, face: Face, cx: f32, cy: f32, gap: f32, (w, h): (f32, f32), c: u32, window: &mut Window) {
        for ex in [cx - gap / 2., cx + gap / 2.] {
            match face {
                Face::Closed => self.rect(ex - w * 0.6, cy, w * 1.2, 1.8, 0.9, c, window),
                Face::Happy => self.line(&[(ex - w * 0.7, cy + 1.5), (ex, cy - 2.), (ex + w * 0.7, cy + 1.5)], 1.8, c, 1., window),
                Face::Love => self.heart(ex, cy, w * 1.7, HEART, 1., window),
                Face::Surprised => self.rect(ex - w * 0.65, cy - h * 0.6, w * 1.3, h * 1.2, w * 0.65, c, window),
                Face::Open | Face::Work => self.rect(ex - w / 2., cy - h / 2., w, h, w / 2., c, window),
            }
        }
    }
}

/// Outline of the Gemini star around its center at `t`: 0 = top point, then clockwise, one point per whole number.
fn star_point(t: f32) -> (f32, f32) {
    /// How far the sides bulge: 0.5 = straight (a diamond), less = curved inwards. High enough to leave room for a face.
    const BULGE: f32 = 0.27;
    let tips = [(0., -1.), (1., 0.), (0., 1.), (-1., 0.)];
    let (i, k) = (t.rem_euclid(4.) as usize % 4, t.rem_euclid(1.));
    let (a, b) = (tips[i], tips[(i + 1) % 4]);
    let side = 2. * k * (1. - k) * BULGE;
    let at = |a: f32, b: f32| (1. - k) * (1. - k) * a + side * (a + b) + k * k * b;
    (at(a.0, b.0) * STAR_SIZE.0, at(a.1, b.1) * STAR_SIZE.1)
}

fn color(c: u32, alpha: f32) -> gpui::Rgba {
    rgba((c << 8) | (alpha.clamp(0., 1.) * 255.) as u32)
}

/// Mascot element, positioned absolutely inside the composer (`relative`): as wide as the composer, standing on
/// its top edge. The next step is computed at paint and new frames are only requested while the
/// mascot is visible and awake.
pub(super) fn element(agent: Agent, mascot: Rc<RefCell<Mascot>>, mood: Mood, reduce: bool) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window: &mut Window, _| {
            if !window.content_mask().bounds.intersects(&bounds) {
                mascot.borrow_mut().last = None;
                return;
            }
            let mut m = mascot.borrow_mut();
            let now = Instant::now();
            // The limit is above `SLEEP_FRAME` so sleep doesn't slow down.
            let dt = m.last.map_or(0., |t| (now - t).as_secs_f32().min(0.25));
            m.track = f32::from(bounds.size.width) - 2. * MARGIN - HIT_WIDTH;
            let moving = if reduce { false } else { m.step(dt, mood) };
            let started = moving && m.last.is_none();
            m.last = moving.then_some(now);
            // The next frame is scheduled by `AgentView` via `Ticker` while `moving()`;
            // every vsync means the whole chat is re-rendered. When it just starts moving, one frame
            // so the next render sees it.
            if started {
                window.request_animation_frame();
            }
            m.origin_x = f32::from(bounds.origin.x);
            if m.drag.is_some() {
                // While dragged, mouse moves and releases anywhere in the window are tracked.
                let held = mascot.clone();
                window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, _| {
                    if phase == gpui::DispatchPhase::Bubble {
                        held.borrow_mut().drag_to(f32::from(e.position.x));
                        window.refresh();
                    }
                });
                let held = mascot.clone();
                window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, window, _| {
                    if phase == gpui::DispatchPhase::Bubble {
                        held.borrow_mut().release();
                        window.refresh();
                    }
                });
            }
            paint(agent, &m, mood, bounds.origin, window);
        },
    )
    .absolute()
    .left_0()
    .right_0()
    .top(px(-HEIGHT * ZOOM))
    .h(px(HEIGHT * ZOOM))
}

fn paint(agent: Agent, m: &Mascot, mood: Mood, origin: gpui::Point<gpui::Pixels>, window: &mut Window) {
    let act = m.act;
    let held = act == Act::Held;
    // Lifted: legs kick like walking.
    let (walking, sleep, sitting) = (act == Act::Walk || held, act == Act::Sleep, act == Act::Sit);
    // Jump (for joy, or running while working) with squash when landing, stretch in the air.
    let hopping = act == Act::Hop || (mood.busy && act == Act::Walk);
    let (lift, scale) = if held {
        // Hangs slightly stretched, swaying gently.
        (12. + 1.5 * (m.clock * 6.).sin(), (0.94, 1.08))
    } else if hopping {
        let s = (PI * (m.act_t / HOP).fract()).sin();
        (s * if act == Act::Hop { 12. } else { 6. }, (1.14 - 0.18 * s, 0.86 + 0.22 * s))
    } else if act == Act::Stretch {
        let s = (PI * (m.act_t / 1.2).min(1.)).sin();
        (0., (1. - 0.08 * s, 1. + 0.16 * s))
    } else if sleep {
        // Sleep breathing: deep and slow.
        let b = (m.clock * 1.8).sin();
        (0., (1.04 + 0.025 * b, 0.96 - 0.035 * b))
    } else {
        // Slow breathing.
        let b = 0.025 * (m.clock * 2.6).sin();
        (0., (1. - 0.6 * b, 1. + b))
    };
    // Steps and nods while typing.
    let bob = if act == Act::Walk && !hopping {
        (m.clock * 16.).sin().abs() * 1.5
    } else if mood.typing && act == Act::Stand {
        (m.clock * 14.).sin().abs() * 1.8
    } else {
        0.
    };
    let feet = HEIGHT - lift;
    let pen = Pen { origin, x0: m.left_px(), anchor: (WIDTH / 2., feet), scale };
    let emote = m.emote.map(|(e, _)| e);
    let face = if sleep || act == Act::Stretch {
        Face::Closed
    } else if emote == Some(Emote::Love) {
        Face::Love
    } else if held && m.act_t < 0.3 {
        Face::Surprised
    } else if held || act == Act::Hop || emote == Some(Emote::Sparkle) {
        Face::Happy
    } else if emote == Some(Emote::Surprise) {
        Face::Surprised
    } else if mood.busy && agent == Agent::Codex {
        Face::Work
    } else if m.blink < 0. {
        Face::Closed
    } else {
        Face::Open
    };
    let blush = matches!(face, Face::Happy | Face::Love);
    let look = if m.dir > 0. { 2.5 } else { -2.5 };
    let phase = (m.clock * 8.) as i32 % 2 == 1;
    let swing = if walking { (m.clock * 8.).sin() * 2. } else { 0. };
    // Arms: (left y, right y) relative to the shoulder point; waving = the arm on the facing side raised
    // and swaying, stretching = both raised.
    let wave = (m.clock * 14.).sin() * 2.5;
    let arms = |shoulder: f32| -> (f32, f32) {
        match act {
            Act::Stretch => (shoulder - 9., shoulder - 9.),
            Act::Wave if m.dir > 0. => (shoulder + swing, shoulder - 10. + wave),
            Act::Wave => (shoulder - 10. + wave, shoulder - swing),
            Act::Hop | Act::Held => (shoulder - 5., shoulder - 5.),
            _ => (shoulder + swing, shoulder - swing),
        }
    };
    // Top of the head, for emote and "z" positions.
    let head_top;
    match agent {
        Agent::Claude => {
            let body_top = feet - BODY_H - bob - if sleep { 0. } else if sitting { 4. } else { LEG };
            head_top = body_top;
            let bx = ARM;
            if !sleep {
                // Legs: two pairs lifted alternately while walking; sitting = short folded legs.
                for (i, lx) in [5., 12., 21., 28.].into_iter().enumerate() {
                    let lift = if walking && (i % 2 == 0) == phase { 3. } else { 0. };
                    let top = body_top + BODY_H - 4.;
                    pen.rect(bx + lx, top, 5., feet - lift - top, 2.5, BODY, window);
                }
            }
            let (al, ar) = arms(body_top + 9.);
            pen.rect(0., al, ARM + 4., 8., 4., BODY, window);
            pen.rect(bx + BODY_W - 4., ar, ARM + 4., 8., 4., BODY, window);
            pen.rect(bx, body_top, BODY_W, BODY_H, 9., BODY, window);
            let cx = bx + BODY_W / 2. + look;
            pen.eyes(face, cx, body_top + 11., 12., (4.5, 8.), EYE, window);
            if blush {
                pen.rect_a(cx - 15., body_top + 14., 6., 3.5, 1.75, BLUSH, 0.75, window);
                pen.rect_a(cx + 9., body_top + 14., 6., 3.5, 1.75, BLUSH, 0.75, window);
            }
            if face == Face::Surprised {
                pen.rect(cx - 1.5, body_top + 17., 3., 3., 1.5, EYE, window);
            }
        }
        Agent::Gemini => {
            let cy = feet - bob - STAR_SIZE.1 - if sleep || sitting { 0. } else { 4. };
            head_top = cy - STAR_SIZE.1;
            let cx = WIDTH / 2.;
            if !sleep {
                for (i, lx) in [cx - 9.5, cx + 4.5].into_iter().enumerate() {
                    let lift = if walking && (i == 0) == phase { 3. } else { 0. };
                    pen.rect(lx, cy + 6., 5., feet - lift - cy - 6., 2.5, LIMB, window);
                }
                let (al, ar) = arms(cy);
                pen.rect(cx - 16., al, 5., 10., 2.5, LIMB, window);
                pen.rect(cx + 11., ar, 5., 10., 2.5, LIMB, window);
            }
            const STEPS: usize = 12;
            let outline = |from: f32, to: f32| (0..=STEPS).map(move |i| star_point(from + (to - from) * i as f32 / STEPS as f32)).map(move |(x, y)| (cx + x, cy + y));
            pen.polygon((0..4).flat_map(|i| outline(i as f32, i as f32 + 1.)), STAR, window);
            for (tip, c) in STAR_TIPS {
                pen.polygon(outline(tip - 0.32, tip + 0.32), c, window);
            }
            let fx = cx + look * 0.7;
            pen.eyes(face, fx, cy, 10., (4., 7.), EYE, window);
            if blush {
                pen.rect_a(fx - 11.5, cy + 3., 5., 3., 1.5, BLUSH, 0.85, window);
                pen.rect_a(fx + 6.5, cy + 3., 5., 3., 1.5, BLUSH, 0.85, window);
            }
            if face == Face::Surprised {
                pen.rect(fx - 1.5, cy + 5.5, 3., 3., 1.5, EYE, window);
            }
        }
        Agent::Codex => {
            let torso = feet - bob - if sleep { 11. } else if sitting { 13. } else { 17. };
            if !sleep {
                for (i, lx) in [18., 26.].into_iter().enumerate() {
                    let lift = if walking && (i == 0) == phase { 2.5 } else { 0. };
                    pen.rect(lx, torso + 8., 6., feet - lift - torso - 8., 3., TORSO, window);
                }
            }
            let (al, ar) = arms(torso + 1.);
            pen.rect(12., al, 5., 9., 2.5, TORSO, window);
            pen.rect(33., ar, 5., 9., 2.5, TORSO, window);
            pen.rect(16., torso, 18., 12., 5., TORSO, window);
            pen.line(&[(20.5, torso + 3.5), (23., torso + 6.), (20.5, torso + 8.5)], 1.7, CHEST, 1., window);
            pen.line(&[(25., torso + 8.5), (29.5, torso + 8.5)], 1.7, CHEST, 1., window);
            // Cloud head: round body + bumps around it; dips slightly when nodding.
            let ht = torso - 25.;
            head_top = ht;
            pen.rect(9., ht + 6., 32., 22., 10., CLOUD, window);
            for (x, y, d) in [(8., 3., 14.), (16., 0., 16.), (27., 2., 14.), (34., 7., 12.), (6., 12., 12.), (32., 15., 12.)] {
                pen.rect(x, ht + y, d, d, d / 2., CLOUD, window);
            }
            let fx = 25. + look;
            pen.rect(fx - 12., ht + 10., 24., 14., 5., VISOR, window);
            let fy = ht + 17.;
            if face == Face::Work {
                // Working: `>_` prompt with a blinking cursor.
                pen.line(&[(fx - 7., fy - 3.5), (fx - 3.5, fy), (fx - 7., fy + 3.5)], 1.8, GLOW, 1., window);
                if (m.clock * 3.) as i32 % 2 == 0 {
                    pen.rect(fx, fy + 2.2, 6., 1.8, 0.9, GLOW, window);
                }
            } else {
                pen.eyes(face, fx, fy, 10.5, (3.5, 7.), GLOW, window);
            }
            if blush {
                pen.rect_a(fx - 16., fy + 3., 5., 3., 1.5, BLUSH, 0.8, window);
                pen.rect_a(fx + 11., fy + 3., 5., 3., 1.5, BLUSH, 0.8, window);
            }
        }
    }
    let accent = match agent {
        Agent::Claude => BODY,
        Agent::Codex => CLOUD,
        Agent::Gemini => STAR,
    };
    // Emotes and "z" are drawn without squash, on the facing side.
    let plain = Pen { origin, x0: m.left_px(), anchor: (0., 0.), scale: (1., 1.) };
    let side = if m.dir > 0. { WIDTH - 4. } else { 4. };
    if sleep {
        // Three "z"s rise in turn from the head, growing, swaying, then fading.
        let (zx, away) = if m.dir > 0. { (WIDTH - 2., 1.) } else { (-6., -1.) };
        for i in 0..3 {
            let k = (m.clock / Z_RISE + i as f32 / 3.).fract();
            let s = 3.5 + 4. * k;
            let x = zx + away * 8. * k + 1.5 * (k * 2. * PI).sin() - if away < 0. { s - 5. } else { 0. };
            let y = head_top - 4. - 18. * k - s;
            let alpha = 0.8 * (k * 5.).min(1.) * (1. - k);
            plain.line(&[(x, y), (x + s, y), (x, y + s), (x + s, y + s)], 1.5, accent, alpha, window);
        }
    }
    if let Some((e, t)) = m.emote {
        let k = t / EMOTE;
        let alpha = (1. - k).min(k * 6.).min(1.);
        let (x, y) = (side, head_top - 6. - 14. * k);
        match e {
            Emote::Love => {
                plain.heart(x, y, 9., HEART, alpha, window);
                plain.heart(WIDTH - x, y + 6. - 8. * k, 6., HEART, alpha * 0.8, window);
            }
            Emote::Sparkle => {
                for (dx, dy, s) in [(0., 0., 1.), (-9., 5., 0.6)] {
                    plain.rect_a(x + dx - 0.8, y + dy - 4.5 * s, 1.6, 9. * s, 0.8, SPARK, alpha, window);
                    plain.rect_a(x + dx - 4.5 * s, y + dy - 0.8, 9. * s, 1.6, 0.8, SPARK, alpha, window);
                }
            }
            Emote::Surprise => {
                plain.rect_a(x - 1.2, y - 7., 2.4, 7., 1.2, SPARK, alpha, window);
                plain.rect_a(x - 1.2, y + 1.5, 2.4, 2.4, 1.2, SPARK, alpha, window);
            }
            Emote::Question => {
                plain.line(&[(x - 3., y - 4.), (x - 1.5, y - 6.5), (x + 1.5, y - 6.5), (x + 3., y - 4.), (x, y - 1.), (x, y + 0.5)], 1.8, accent, alpha, window);
                plain.rect_a(x - 1., y + 2.5, 2., 2., 1., accent, alpha, window);
            }
            Emote::Note => {
                let x = x + 3. * (k * PI * 3.).sin();
                plain.rect_a(x - 4., y + 2., 5., 4., 2., accent, alpha, window);
                plain.rect_a(x, y - 6., 1.4, 10., 0.7, accent, alpha, window);
                plain.line(&[(x + 0.7, y - 6.), (x + 4., y - 3.5)], 1.6, accent, alpha, window);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_targets_50_fps_while_awake() {
        for glowing in [false, true] {
            assert_eq!(frame_interval(Agent::Codex, true, false, glowing), Some(Duration::from_millis(20)));
            assert_eq!(frame_interval(Agent::Claude, true, false, glowing), Some(crate::anim::AMBIENT_FRAME));
        }
        assert_eq!(frame_interval(Agent::Codex, true, true, false), Some(Duration::from_millis(100)));
        assert_eq!(frame_interval(Agent::Codex, true, true, true), Some(crate::anim::AMBIENT_FRAME));
        assert_eq!(frame_interval(Agent::Codex, false, false, true), Some(crate::anim::AMBIENT_FRAME));
        assert_eq!(frame_interval(Agent::Codex, false, false, false), None);
    }

    #[test]
    fn gemini_star_has_four_points_and_room_for_a_face() {
        let (w, h) = STAR_SIZE;
        assert_eq!([0., 1., 2., 3.].map(star_point), [(0., -h), (w, 0.), (0., h), (-w, 0.)]);
        for side in [0.5, 1.5, 2.5, 3.5] {
            let (x, y) = star_point(side);
            let r = (x.abs() / w, y.abs() / h);
            assert!((r.0 - r.1).abs() < 1e-4 && r.0 < 0.5, "sides curve inwards: {r:?}");
            assert!(x.abs() > 9. && y.abs() > 7., "the eyes fit inside: {x} {y}");
        }
    }

    fn run(m: &mut Mascot, secs: f32, mood: Mood) -> bool {
        let mut moving = true;
        for _ in 0..(secs * 60.) as usize {
            moving = m.step(1. / 60., mood);
        }
        moving
    }

    const FOCUSED: Mood = Mood { focused: true, busy: false, typing: false };

    #[test]
    fn stretches_then_sleeps_when_left_alone_and_waves_on_focus() {
        let mut m = Mascot::new(7);
        assert!(run(&mut m, 2., FOCUSED), "focused: awake");
        let mut stretched = false;
        for _ in 0..600 {
            m.step(1. / 60., Mood::default());
            stretched |= m.act == Act::Stretch;
        }
        assert!(m.act != Act::Sleep, "just left alone: still playing");
        for _ in 0..(60 * 45) {
            m.step(1. / 60., Mood::default());
            stretched |= m.act == Act::Stretch;
        }
        assert!(stretched, "stretches before sleeping");
        assert!(m.sleeping(), "left alone long: sleeps");
        let clock = m.clock;
        assert!(m.step(0.1, Mood::default()), "sleep still breathes");
        assert!(m.clock > clock);
        assert!(m.step(1. / 60., FOCUSED), "focused again: wakes up");
        assert_eq!(m.act, Act::Wave);
    }

    #[test]
    fn stays_on_track_and_walks_while_busy() {
        let mut m = Mascot::new(3);
        let busy = Mood { busy: true, ..Mood::default() };
        let start = m.x;
        let mut moved = false;
        for _ in 0..1200 {
            m.step(1. / 60., busy);
            assert!((0. ..=1.).contains(&m.x));
            moved |= (m.x - start).abs() > 0.1;
        }
        assert!(moved, "working: walks");
    }

    #[test]
    fn stands_still_while_typing() {
        let mut m = Mascot::new(11);
        run(&mut m, 1., FOCUSED);
        let typing = Mood { typing: true, ..FOCUSED };
        m.step(1. / 60., typing);
        let x = m.x;
        run(&mut m, 2., typing);
        assert_eq!(m.x, x);
        assert_eq!(m.act, Act::Stand);
    }

    #[test]
    fn reacts_to_turns_and_pokes() {
        let mut m = Mascot::new(5);
        run(&mut m, 1., FOCUSED);
        m.step(1. / 60., Mood { busy: true, ..FOCUSED });
        assert_eq!(m.emote.map(|e| e.0), Some(Emote::Surprise), "starts working: startled");
        run(&mut m, 2., Mood { busy: true, ..FOCUSED });
        m.step(1. / 60., FOCUSED);
        assert_eq!((m.act, m.emote.map(|e| e.0)), (Act::Hop, Some(Emote::Sparkle)), "finished: happy jump");
        m.poke();
        assert_eq!((m.act, m.emote.map(|e| e.0)), (Act::Hop, Some(Emote::Love)));
        assert!(run(&mut m, 20., Mood::default()), "petted without focus: stays awake and plays");
    }

    #[test]
    fn drags_along_the_edge_and_click_is_a_poke() {
        let mut m = Mascot::new(2);
        (m.track, m.origin_x) = (200., 100.);
        m.grab(100. + m.left_px() + 10.);
        assert_eq!(m.act, Act::Held);
        assert!(m.step(1. / 60., Mood::default()), "lifted: not sleeping");
        m.drag_to(10_000.);
        assert_eq!((m.x, m.dir), (1., 1.), "stops at the right end of the edge");
        m.drag_to(-10_000.);
        assert_eq!((m.x, m.dir), (0., -1.), "stops at the left end of the edge");
        m.release();
        assert_eq!((m.act, m.emote), (Act::Hop, None), "put down: lands");
        m.grab(100. + m.left_px());
        m.release();
        assert_eq!(m.emote.map(|e| e.0), Some(Emote::Love), "click without moving: petted");
    }

    #[test]
    fn naps_then_wakes_up_on_its_own() {
        let mut m = Mascot::new(9);
        for _ in 0..(60 * 120) {
            m.step(1. / 60., Mood::default());
            if m.act == Act::Sleep {
                break;
            }
        }
        assert_eq!(m.act, Act::Sleep);
        assert!(m.left <= NAP.1, "a nap, not forever");
        for _ in 0..(10 * 30) {
            m.step(0.1, Mood::default());
            if m.act != Act::Sleep {
                break;
            }
        }
        assert_eq!(m.act, Act::Wave);
    }
}
