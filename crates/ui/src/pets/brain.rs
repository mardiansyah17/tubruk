//! Pet brain: physics (gravity, throwing, landing), everyday behavior (walking, sitting, licking
//! fur, sleeping), and reactions to the editor and mouse. No GPUI so it can be tested.
//!
//! Coordinates in physical screen pixels. `x` = body center, `y` = soles of the feet. Speeds and
//! distances are written in "units" (3 logical px), so behavior is the same at every DPI.

/// Surface id, stable across ticks so the pet moves along with what it stands on.
pub type SurfaceId = u32;
/// Top edge of the window (outside the window, above the titlebar).
pub const TITLE_BAR: SurfaceId = 0;
/// Floor: bottom edge of the Tubruk window; a pet falling below it is pulled back here.
pub const FLOOR: SurfaceId = 1;
/// Top and bottom edges of card `i`.
pub fn card_edge(i: usize, bottom: bool) -> SurfaceId {
    2 + 2 * i as SurfaceId + bottom as SurfaceId
}

/// Horizontal line a pet can stand on.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub id: SurfaceId,
    pub y: f32,
    pub left: f32,
    pub right: f32,
}

/// A UI component that is solid to pets (Claude Code input, toast, button, ...): its top edge can
/// be stood on (also registered as a [`Surface`] with the same id), its sides block walking and
/// throws, its bottom bumps heads.
#[derive(Clone, Copy, Debug)]
pub struct Solid {
    pub id: SurfaceId,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// The pet's surroundings in one tick.
pub struct World {
    /// Size of one distance unit (physical px).
    pub unit: f32,
    pub surfaces: Vec<Surface>,
    pub solids: Vec<Solid>,
    /// Roaming bounds: left/right walls and ceiling (physical px).
    pub left: f32,
    pub right: f32,
    pub top: f32,
    /// Mouse position on screen.
    pub cursor: Option<(f32, f32)>,
    /// `workbench.reduceMotion`: the pet does not wander around on its own.
    pub calm: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Stand,
    /// Walking (or running) to `Pet::target`.
    Walk,
    Sit,
    Groom,
    Loaf,
    Sleep,
    Stretch,
    /// In the air: falling, thrown, or jumping.
    Fall,
    Held,
    /// Sitting and watching the mouse.
    Watch,
    Worried,
    Petted,
    /// Crouching before jumping to another surface.
    Crouch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Heart,
    Zzz,
    Sweat,
    Alert,
}

/// What gets drawn: result of [`Pet::pose`]; `art.rs` turns it into angles for each body part.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub act: Act,
    /// Currently stepping (not just an `Act::Walk` that just started).
    pub walking: bool,
    /// Step count; one leg cycle = 4.
    pub stride: f32,
    /// Pet age (seconds), for repeating motion like breathing and the tail.
    pub time: f32,
    /// Age of the current behavior (seconds).
    pub t: f32,
    pub eyes_closed: bool,
    /// Facing left (drawing is mirrored).
    pub flip: bool,
    /// Relative height (< 1 squashed, > 1 stretched); width = 2 - squash.
    pub squash: f32,
    /// Effect above the head: kind and its age (seconds).
    pub effect: Option<(Effect, f32)>,
}

// Constants in units per second.
const GRAVITY: f32 = 600.;
const WALK: f32 = 14.;
const RUN: f32 = 48.;
const WALK_ACCEL: f32 = 40.;
const RUN_ACCEL: f32 = 160.;
const HOP: f32 = 110.;
const MAX_THROW: f32 = 900.;
/// Distance covered by one step frame.
const STRIDE: f32 = 3.;
/// A mouse this close (units) attracts attention.
const NOTICE_X: f32 = 45.;
const NOTICE_Y: f32 = 30.;
/// Seconds without stimulus before getting sleepy.
const BORED: f32 = 40.;
/// Gap between same-height surfaces that is small enough to cross by walking.
const CROSS_GAP: f32 = 5.;
/// Jump reach: highest rise and farthest horizontal distance.
const MAX_UP: f32 = 110.;
const MAX_ACROSS: f32 = 170.;
/// Safe distance from the end of a surface.
const EDGE: f32 = 8.;
/// Stopping distance in front of a solid (jump crouch).
const RUN_UP: f32 = 2.;

struct Grab {
    /// Offset of the pet from the mouse when picked up.
    dx: f32,
    dy: f32,
    last: (f32, f32),
    vel: (f32, f32),
    moved: f32,
    age: f32,
    /// Ground it was picked up from: used again if it turns out to be just a click (pet).
    from: Option<(SurfaceId, f32)>,
}

pub struct Pet {
    pub x: f32,
    pub y: f32,
    vx: f32,
    vy: f32,
    facing_left: bool,
    pub act: Act,
    /// Age and duration of the current behavior (seconds).
    t: f32,
    len: f32,
    /// Walk destination (screen x), also used after waking up.
    target: Option<f32>,
    /// Destination surface if on a different chain: walk to the nearest point and then jump.
    dest: Option<SurfaceId>,
    /// Text cursor height not yet mapped to a surface (mapped on the next tick).
    aim_y: Option<f32>,
    /// Doing a planned jump to this surface: no air drag and only lands there.
    leap: Option<SurfaceId>,
    run: bool,
    /// Surface and x position relative to its left edge, so it moves when the window is moved.
    ground: Option<(SurfaceId, f32)>,
    squash: f32,
    squash_v: f32,
    stride: f32,
    time: f32,
    blink_at: f32,
    bored: f32,
    last_cursor: Option<(f32, f32)>,
    /// Seconds since the mouse last moved near the pet.
    cursor_still: f32,
    grab: Option<Grab>,
    effect: Option<(Effect, f32)>,
    rng: u64,
    /// Last `World::unit`.
    unit: f32,
    /// Half width and height of the body (physical px) for collisions with [`Solid`]; 0 = point.
    pub body: (f32, f32),
    /// Per-pet temperament, so several pets don't behave in unison: chance of caring about typing,
    /// and seconds of boredom before getting sleepy (rerolled on every wake-up).
    curiosity: f32,
    sleepy_after: f32,
    /// Delay before considering typing again; currently chasing the text cursor.
    typing_cooldown: f32,
    chasing: bool,
}

impl Pet {
    /// New pet floating at (x, y), immediately falls to the nearest surface below it.
    pub fn new(x: f32, y: f32, seed: u64) -> Pet {
        let mut pet = Pet {
            x,
            y,
            vx: 0.,
            vy: 0.,
            facing_left: true,
            act: Act::Fall,
            t: 0.,
            len: 0.,
            target: None,
            dest: None,
            aim_y: None,
            leap: None,
            run: false,
            ground: None,
            squash: 1.,
            squash_v: 0.,
            stride: 0.,
            time: 0.,
            blink_at: 2.,
            bored: 0.,
            last_cursor: None,
            cursor_still: f32::MAX,
            grab: None,
            effect: None,
            rng: splitmix(seed) | 1,
            unit: 1.,
            body: (0., 0.),
            curiosity: 0.,
            sleepy_after: BORED,
            typing_cooldown: 0.,
            chasing: false,
        };
        pet.curiosity = pet.between(0.3, 0.85);
        pet.sleepy_after = pet.between(0.6, 1.6) * BORED;
        pet
    }

    fn random(&mut self) -> f32 {
        // xorshift64: good enough for random behavior, without dependencies.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 24) as f32
    }

    fn between(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.random()
    }

    pub fn is_held(&self) -> bool {
        self.grab.is_some()
    }

    fn set(&mut self, act: Act, len: f32) {
        self.act = act;
        self.t = 0.;
        self.len = len;
    }

    fn set_rand(&mut self, act: Act, lo: f32, hi: f32) {
        let len = self.between(lo, hi);
        self.set(act, len);
    }

    fn show(&mut self, effect: Effect) {
        self.effect = Some((effect, 0.));
    }

    fn grounded(&self) -> bool {
        self.ground.is_some() && self.grab.is_none()
    }

    /// The pet's body standing at `y` is at the height of solid `s` (not above or below it).
    fn level_with(&self, s: &Solid, y: f32) -> bool {
        s.top < y - 0.5 && s.bottom > y - self.body.1
    }

    /// The pet's body at `x` overlaps `s` horizontally.
    fn across(&self, s: &Solid, x: f32) -> bool {
        x + self.body.0 > s.left && x - self.body.0 < s.right
    }

    /// Push `x` out of solids blocking the pet's body on surface `s`, to the nearest
    /// side still on the surface. `None` if there is no free spot.
    fn free_x(&self, w: &World, s: &Surface, x: f32) -> Option<f32> {
        let (lo, hi) = (s.left + EDGE * w.unit, s.right - EDGE * w.unit);
        if lo > hi {
            return None;
        }
        let mut x = x.clamp(lo, hi);
        let pad = self.body.0 + RUN_UP * w.unit;
        // Several rounds: avoiding one solid can land on the solid next to it.
        for _ in 0..4 {
            let Some(b) = w.solids.iter().find(|b| b.id != s.id && self.level_with(b, s.y) && self.across(b, x)) else {
                return Some(x);
            };
            let (l, r) = (b.left - pad, b.right + pad);
            x = match (l >= lo, r <= hi) {
                (true, true) => if x - l < r - x { l } else { r },
                (true, false) => l,
                (false, true) => r,
                (false, false) => return None,
            };
        }
        None
    }

    /// Wake up if sleeping; `true` if it was asleep (wake up first, react later).
    fn wake(&mut self) -> bool {
        self.bored = 0.;
        self.sleepy_after = self.between(0.6, 1.6) * BORED;
        if matches!(self.act, Act::Sleep | Act::Loaf) {
            self.effect = None;
            self.set(Act::Stretch, 1.1);
            return true;
        }
        false
    }

    // ---- Stimuli from the editor ----

    /// The user types; (`x`, `y`) = text cursor on screen. The pet heads to the nearest panel edge
    /// below it, walking or jumping.
    /// The user types: whether this pet cares. One already chasing the cursor keeps following it; the
    /// others consider it now and then (random delay) per their temperament, so not all pets run in unison.
    pub fn notices_typing(&mut self) -> bool {
        if self.chasing && self.target.is_some() {
            return true;
        }
        self.chasing = false;
        if self.typing_cooldown > 0. {
            return false;
        }
        self.typing_cooldown = self.between(4., 12.);
        self.chasing = self.random() < self.curiosity;
        self.chasing
    }

    pub fn typing(&mut self, x: f32, y: f32) {
        // A new error almost always shows up while typing: keep chasing the cursor while sweating.
        if !self.grounded() || matches!(self.act, Act::Petted | Act::Crouch) {
            return;
        }
        self.target = Some(x);
        self.aim_y = Some(y);
        if !self.wake() && self.act != Act::Stretch {
            self.walk_to_target();
        }
    }

    /// The error count went up.
    pub fn errors(&mut self) {
        self.bored = 0.;
        self.show(Effect::Sweat);
        // Heading to the cursor (the error usually appeared because of that typing): carry on while sweating.
        if !self.grounded() || self.target.is_some() || self.act == Act::Crouch {
            return;
        }
        self.vx = 0.;
        self.set(Act::Worried, 2.4);
    }

    /// File saved: jump happily.
    pub fn saved(&mut self) {
        self.wake();
        if !self.grounded() {
            return;
        }
        self.ground = None;
        self.vy = -HOP * self.unit;
        self.vx = 0.;
        self.set(Act::Fall, 0.);
        self.show(Effect::Heart);
    }

    // ---- Mouse ----

    /// Picked up with the mouse at `cursor`.
    pub fn grab(&mut self, cursor: (f32, f32)) {
        self.bored = 0.;
        self.grab = Some(Grab {
            dx: self.x - cursor.0,
            dy: self.y - cursor.1,
            last: cursor,
            vel: (0., 0.),
            moved: 0.,
            age: 0.,
            from: self.ground,
        });
        self.target = None;
        self.dest = None;
        self.leap = None;
        self.effect = None;
    }

    /// Released: thrown with the last mouse velocity, or petted if it was just a click.
    pub fn release(&mut self, unit: f32) {
        let Some(g) = self.grab.take() else { return };
        if g.moved < 2. * unit && g.age < 0.4 && g.from.is_some() {
            self.ground = g.from;
            self.set(Act::Petted, 1.6);
            self.show(Effect::Heart);
            return;
        }
        let cap = MAX_THROW * unit;
        self.vx = g.vel.0.clamp(-cap, cap);
        self.vy = g.vel.1.clamp(-cap, cap);
        self.ground = None;
        self.set(Act::Fall, 0.);
    }

    // ---- Tick ----

    pub fn tick(&mut self, dt: f32, w: &World) {
        let dt = dt.min(0.1);
        let u = w.unit;
        self.unit = u;
        self.time += dt;
        self.t += dt;
        self.typing_cooldown = (self.typing_cooldown - dt).max(0.);
        if let Some((_, age)) = &mut self.effect {
            *age += dt;
        }
        if self.effect.is_some_and(|(e, age)| age > if e == Effect::Zzz { 2.4 } else { 1.4 }) {
            self.effect = (self.act == Act::Sleep).then_some((Effect::Zzz, 0.));
        }
        if self.time >= self.blink_at {
            self.blink_at = self.time + self.between(2., 6.);
        }
        // Squash & stretch spring.
        let k = 260.;
        self.squash_v += ((1. - self.squash) * k - self.squash_v * 14.) * dt;
        self.squash += self.squash_v * dt;

        self.watch_cursor(dt, w);

        if let Some(g) = &mut self.grab {
            let Some(c) = w.cursor else { return };
            let v = ((c.0 - g.last.0) / dt, (c.1 - g.last.1) / dt);
            // Moving average: the throw follows the last direction of motion, not one random frame.
            g.vel = (g.vel.0 * 0.6 + v.0 * 0.4, g.vel.1 * 0.6 + v.1 * 0.4);
            g.moved += (c.0 - g.last.0).abs() + (c.1 - g.last.1).abs();
            g.age += dt;
            g.last = c;
            self.x = c.0 + g.dx;
            self.y = c.1 + g.dy;
            if g.vel.0.abs() > 30. * u {
                self.facing_left = g.vel.0 < 0.;
            }
            self.act = Act::Held;
            return;
        }

        match self.ground {
            Some((ground, rel)) => self.tick_ground(dt, w, ground, rel),
            None => self.tick_air(dt, w),
        }
    }

    fn watch_cursor(&mut self, dt: f32, w: &World) {
        let Some(c) = w.cursor else { return };
        let moved = self.last_cursor.is_some_and(|l| (l.0 - c.0).abs() + (l.1 - c.1).abs() > 1.5);
        self.last_cursor = Some(c);
        let near = (c.0 - self.x).abs() < NOTICE_X * w.unit && (self.y - c.1) < NOTICE_Y * w.unit && c.1 < self.y + 4. * w.unit;
        if moved && near {
            self.cursor_still = 0.;
        } else {
            self.cursor_still += dt;
        }
    }

    fn walk_to_target(&mut self) {
        let Some(tx) = self.target else { return };
        self.run = (tx - self.x).abs() > 30. * self.unit;
        self.set(Act::Walk, f32::MAX);
    }

    fn tick_ground(&mut self, dt: f32, w: &World, ground: SurfaceId, rel: f32) {
        let u = w.unit;
        // Follow the surface (the window can be moved, panels resized).
        let Some(mut s) = w.surfaces.iter().find(|s| s.id == ground).copied() else {
            return self.fall();
        };
        self.x = s.left + rel;
        self.y = s.y;
        if self.x < s.left - CROSS_GAP * u || self.x > s.right + CROSS_GAP * u {
            return self.fall();
        }
        let chain = chain(w, &s);
        let (mut lo, mut hi) = (chain.lo.max(w.left) + EDGE * u, chain.hi.min(w.right) - EDGE * u);
        // A solid at body height becomes a wall. One already covering the pet (e.g. a toast that just appeared
        // over it) is not a wall: the pet moves out from under it.
        let (mut wall_l, mut wall_r, mut inside) = (None, None, false);
        for b in w.solids.iter().filter(|b| self.level_with(b, s.y)) {
            if self.across(b, self.x) {
                inside = true;
            } else if b.right <= self.x {
                let edge = b.right + self.body.0 + RUN_UP * u;
                if edge > lo {
                    (lo, wall_l) = (edge, Some(*b));
                }
            } else {
                let edge = b.left - self.body.0 - RUN_UP * u;
                if edge < hi {
                    (hi, wall_r) = (edge, Some(*b));
                }
            }
        }
        if lo > hi {
            (lo, hi) = (self.x, self.x);
        }
        if let Some(y) = self.aim_y.take()
            && let Some(tx) = self.target
        {
            self.dest = surface_for(w, tx, y).filter(|d| !chain.ids.contains(d));
        }
        if inside
            && !matches!(self.act, Act::Walk | Act::Crouch)
            && let Some(tx) = self.free_x(w, &s, self.x)
        {
            self.target = Some(tx);
            self.dest = None;
            self.run = true;
            self.show(Effect::Alert);
            self.set(Act::Walk, f32::MAX);
        }

        // Mouse moving nearby: turn the head, come closer, then sit and watch.
        let interested = !matches!(self.act, Act::Worried | Act::Petted | Act::Stretch | Act::Sleep);
        if let Some(c) = w.cursor.filter(|_| self.cursor_still < 1.5 && interested) {
            self.bored = 0.;
            let dx = c.0 - self.x;
            // Blocked by a solid that is too tall: just watch from here.
            let blocked = |wall: Option<Solid>, at: bool| at && wall.is_some_and(|b| !hoppable(w, &b, s.y));
            let blocked = if dx > 0. { blocked(wall_r, self.x >= hi - 1.5 * u) } else { blocked(wall_l, self.x <= lo + 1.5 * u) };
            if dx.abs() > 14. * u && !w.calm && !blocked {
                self.target = Some(c.0 - dx.signum() * 9. * u);
                self.dest = None;
                if self.act != Act::Walk {
                    self.walk_to_target();
                }
                self.run = dx.abs() > 30. * u;
            } else if self.act != Act::Watch && self.act != Act::Walk {
                self.facing_left = dx < 0.;
                self.vx = 0.;
                self.set(Act::Watch, f32::MAX);
            } else if self.act == Act::Watch && dx.abs() > 2. * u {
                self.facing_left = dx < 0.;
            }
        } else if self.cursor_still >= 1.5 && self.cursor_still < 1.5 + dt * 1.5 && self.act == Act::Watch {
            // Mouse gone or still: back to normal activity shortly.
            self.len = self.t + self.between(1., 3.);
        } else if self.act == Act::Sleep && self.cursor_still < 0.2 {
            self.wake();
        }

        // Walking: smooth acceleration and deceleration, stopping gently at the destination.
        let mut want = 0.;
        if self.act == Act::Walk {
            match self.target {
                Some(tx) => {
                    let wall = if tx > hi + u { wall_r } else if tx < lo - u { wall_l } else { None };
                    let tx = tx.clamp(lo, hi);
                    let dx = tx - self.x;
                    let speed = if self.run { RUN } else { WALK } * u;
                    // Running at a solid too tall to jump over: no braking, crash into it.
                    let slam = self.run && self.dest.is_none() && wall.is_some_and(|b| !hoppable(w, &b, s.y));
                    if dx.abs() < u * 1.5 && (self.vx.abs() < speed * 0.5 || slam) {
                        if self.dest.is_some() {
                            // At the nearest end of this chain: crouch then jump.
                            self.vx = 0.;
                            self.squash_v = -2.5;
                            self.set(Act::Crouch, 0.22);
                        } else if let Some(b) = wall {
                            self.meet(w, b, &chain);
                        } else {
                            self.vx = 0.;
                            self.target = None;
                            // Arrived: sometimes sit, sometimes just stand.
                            if self.random() < 0.5 { self.set_rand(Act::Sit, 2., 5.) } else { self.set_rand(Act::Stand, 1., 3.) }
                        }
                    } else {
                        // Slow down before arriving: v = sqrt(2·a·distance).
                        let accel = if self.run { RUN_ACCEL } else { WALK_ACCEL } * u;
                        want = dx.signum() * if slam { speed } else { speed.min((2. * accel * dx.abs()).sqrt()) };
                    }
                }
                None => self.set(Act::Stand, 1.),
            }
        }
        let accel = if self.run { RUN_ACCEL } else { WALK_ACCEL } * u;
        self.vx += (want - self.vx).clamp(-accel * dt * 2., accel * dt * 2.);
        if self.vx.abs() > 0.5 * u {
            self.facing_left = self.vx < 0.;
        }
        self.x = (self.x + self.vx * dt).clamp(lo.min(self.x), hi.max(self.x));
        self.stride += self.vx.abs() * dt / (STRIDE * u);
        // Crossing a narrow gap: move to the neighboring surface as soon as the feet are over it.
        if (self.x < s.left || self.x > s.right)
            && let Some(n) = w.surfaces.iter().find(|n| chain.ids.contains(&n.id) && self.x >= n.left && self.x <= n.right)
        {
            s = *n;
            self.y = s.y;
        }
        self.ground = Some((s.id, self.x - s.left));

        if self.act == Act::Crouch && self.t >= self.len {
            return self.leap(w);
        }
        if self.act != Act::Walk && self.act != Act::Watch {
            self.bored += dt;
        }
        if self.t >= self.len {
            self.next_idle(w, &chain, lo, hi);
        }
    }

    /// Arrived in front of solid `b` blocking `target`: jump over it or climb on
    /// top if low enough, otherwise crash into it (running) or touch it and turn around.
    fn meet(&mut self, w: &World, b: Solid, chain: &Chain) {
        let u = w.unit;
        let tx = self.target.unwrap_or(self.x);
        self.facing_left = b.left < self.x;
        if hoppable(w, &b, self.y) && !w.calm {
            let top = w.surfaces.iter().find(|t| t.id == b.id && t.right - t.left > 2. * EDGE * u + u).map(|t| t.id);
            let far = w
                .surfaces
                .iter()
                .find(|t| chain.ids.contains(&t.id) && tx >= t.left && tx <= t.right && self.free_x(w, t, tx).is_some())
                .map(|t| t.id);
            let dest = if self.random() < 0.4 { top.or(far) } else { far.or(top) };
            if let Some(d) = dest {
                self.vx = 0.;
                self.dest = Some(d);
                self.squash_v = -2.5;
                return self.set(Act::Crouch, 0.22);
            }
        }
        self.target = None;
        if self.vx.abs() > RUN * u * 0.5 {
            // Crash: bounce back a little, startled.
            self.vx = -self.vx.signum() * 10. * u;
            self.squash_v = -4.;
            self.show(Effect::Alert);
            self.set(Act::Stand, 1.4);
        } else {
            // Touch it and watch it for a moment, then go back to other activities.
            self.vx = 0.;
            self.set_rand(Act::Watch, 1.2, 2.5);
        }
    }

    /// Jump to `dest`: parabolic path with the apex slightly above the highest point, horizontal
    /// velocity computed so it lands at `target`.
    fn leap(&mut self, w: &World) {
        let u = w.unit;
        let dest = self.dest.take();
        let Some(d) = dest.and_then(|id| w.surfaces.iter().find(|s| s.id == id).copied()) else {
            self.target = None;
            return self.set(Act::Stand, 0.5);
        };
        let tx = self.target.take().unwrap_or(self.x).clamp(d.left + EDGE * u, (d.right - EDGE * u).max(d.left + EDGE * u));
        let tx = self.free_x(w, &d, tx).unwrap_or(tx);
        let g = GRAVITY * u;
        let mut apex = self.y.min(d.y) - (12. * u + 0.15 * (tx - self.x).abs());
        // Apex above the solids passed over, so the body doesn't go through them.
        let (a, z) = (self.x.min(tx) - self.body.0, self.x.max(tx) + self.body.0);
        for s in w.solids.iter().filter(|s| s.id != d.id && s.right > a && s.left < z && self.level_with(s, self.y.max(d.y))) {
            apex = apex.min(s.top - 6. * u);
        }
        let vy = -(2. * g * (self.y - apex)).sqrt();
        let time = -vy / g + (2. * (d.y - apex) / g).sqrt();
        self.vx = (tx - self.x) / time;
        self.vy = vy;
        self.leap = Some(d.id);
        self.facing_left = self.vx < 0.;
        self.ground = None;
        self.set(Act::Fall, 0.);
    }

    fn fall(&mut self) {
        self.ground = None;
        self.set(Act::Fall, 0.);
    }

    fn tick_air(&mut self, dt: f32, w: &World) {
        let u = w.unit;
        let (before, before_x) = (self.y, self.x);
        self.vy += GRAVITY * u * dt;
        if self.leap.is_none() {
            self.vx *= (1. - 0.6 * dt).max(0.);
        }
        self.x += self.vx * dt;
        self.y += self.vy * dt;
        // Bounce gently off walls and ceiling.
        let (lo, hi) = (w.left + 6. * u, w.right - 6. * u);
        if self.x < lo || self.x > hi {
            self.x = self.x.clamp(lo, hi);
            self.vx = -self.vx * 0.4;
        }
        let ceiling = w.top + 4. * u;
        if self.y < ceiling {
            self.y = ceiling;
            self.vy = self.vy.abs() * 0.3;
        }
        // Solids: bounce off their sides, bump the head on their bottoms. A planned jump
        // already clears them (apex above the solid), and landing on top is handled below.
        if self.leap.is_none() {
            for b in &w.solids {
                if !(self.across(b, self.x) && self.y > b.top + 0.5 && self.y - self.body.1 < b.bottom) {
                    continue;
                }
                if before <= b.top + 0.5 && self.x >= b.left && self.x <= b.right {
                    continue;
                }
                if self.vx.abs().max(self.vy.abs()) > 250. * u {
                    self.show(Effect::Alert);
                }
                if before - self.body.1 >= b.bottom - 0.5 {
                    self.y = b.bottom + self.body.1;
                    self.vy = self.vy.abs() * 0.3;
                } else {
                    self.x = if before_x < (b.left + b.right) / 2. { b.left - self.body.0 } else { b.right + self.body.0 };
                    self.vx = -self.vx * 0.4;
                }
            }
        }
        if self.vx.abs() > 20. * u {
            self.facing_left = self.vx < 0.;
        }
        // Stretch while flying, according to speed.
        self.squash = 1. + (self.vy.abs() / (900. * u)).min(0.18);
        self.squash_v = 0.;
        if self.vy <= 0. {
            return;
        }
        // A planned jump that went far past its destination (panel closed, etc.): fall normally.
        if let Some(d) = self.leap
            && w.surfaces.iter().find(|s| s.id == d).is_none_or(|s| self.y > s.y + 40. * u)
        {
            self.leap = None;
        }
        // Land on the first surface passed from above (when jumping: only at the destination).
        let land = w
            .surfaces
            .iter()
            .filter(|s| self.leap.is_none_or(|d| d == s.id))
            .filter(|s| self.x >= s.left && self.x <= s.right && before <= s.y + 0.5 && self.y >= s.y)
            .min_by(|a, b| a.y.total_cmp(&b.y))
            .copied();
        // Safety net: never fall through the floor.
        let land = land.or_else(|| w.surfaces.iter().find(|s| s.id == FLOOR && self.y > s.y).copied());
        if let Some(s) = land {
            let impact = self.vy / u;
            self.y = s.y;
            self.x = self.x.clamp(s.left, s.right);
            self.ground = Some((s.id, self.x - s.left));
            let planned = self.leap.take().is_some();
            self.vy = 0.;
            self.vx *= 0.3;
            self.squash = 1.;
            self.squash_v = -(impact / 180.).min(4.);
            let shaken = impact > 350. && !planned;
            if shaken {
                self.show(Effect::Alert);
            }
            if self.target.is_some() {
                self.walk_to_target();
            } else {
                self.set(Act::Stand, if shaken { 1.2 } else { 0.5 });
            }
        }
    }

    /// Pick the next activity. Natural order: wandering, sitting, licking fur, lying down,
    /// sleeping when bored, stretching after waking up.
    fn next_idle(&mut self, w: &World, chain: &Chain, lo: f32, hi: f32) {
        let (calm, u) = (w.calm, w.unit);
        if self.target.is_some() {
            return self.walk_to_target();
        }
        // New activity = no longer chasing the text cursor.
        self.chasing = false;
        let r = self.random();
        // Explore now and then: jump to another reachable panel edge.
        if !calm && matches!(self.act, Act::Stand | Act::Sit) && r < 0.2 {
            let reachable: Vec<Surface> = w
                .surfaces
                .iter()
                .filter(|s| !chain.ids.contains(&s.id) && s.right - s.left > 2. * EDGE * u + u)
                .filter(|s| self.y - s.y < MAX_UP * u && gap_x(s, self.x) < MAX_ACROSS * u)
                .filter(|s| self.free_x(w, s, (s.left + s.right) / 2.).is_some())
                .copied()
                .collect();
            if !reachable.is_empty() {
                let s = reachable[(self.random() * reachable.len() as f32) as usize % reachable.len()];
                let tx = self.between(s.left + EDGE * u, s.right - EDGE * u);
                let tx = self.free_x(w, &s, tx).unwrap_or(tx);
                self.target = Some(tx);
                self.dest = Some(s.id);
                self.run = false;
                return self.set(Act::Walk, f32::MAX);
            }
        }
        match self.act {
            Act::Sleep => {
                // Stay asleep until woken up; Zzz keeps appearing.
                self.set(Act::Sleep, 4.);
                if self.effect.is_none() {
                    self.show(Effect::Zzz);
                }
            }
            Act::Loaf if self.bored > self.sleepy_after => {
                self.set(Act::Sleep, 4.);
                self.show(Effect::Zzz);
            }
            Act::Sit | Act::Groom | Act::Loaf if self.bored > self.sleepy_after * 0.7 => self.set_rand(Act::Loaf, 4., 8.),
            Act::Sit if r < 0.45 => self.set_rand(Act::Groom, 2., 4.),
            Act::Groom => self.set_rand(Act::Sit, 2., 4.),
            Act::Loaf if r < 0.6 => self.set(Act::Stretch, 1.1),
            _ if calm => self.set_rand(if r < 0.5 { Act::Sit } else { Act::Loaf }, 4., 8.),
            _ if r < 0.5 => {
                let dist = self.between(15., 60.) * u * if self.random() < 0.5 { -1. } else { 1. };
                let mut tx = self.x + dist;
                if tx < lo || tx > hi {
                    tx = self.x - dist;
                }
                self.target = Some(tx.clamp(lo, hi));
                self.dest = None;
                self.run = false;
                self.set(Act::Walk, f32::MAX);
            }
            _ if r < 0.7 => self.set_rand(Act::Sit, 3., 7.),
            _ if r < 0.85 => self.set_rand(Act::Stand, 1.5, 3.),
            _ => self.set_rand(Act::Loaf, 4., 8.),
        }
    }

    // ---- Drawing ----

    pub fn pose(&self) -> Pose {
        // Eyes closed briefly before the next scheduled blink.
        let blink = self.blink_at - self.time < 0.12;
        // Breathe slowly while sleeping.
        let breathe = if self.act == Act::Sleep { 0.03 * (self.time * 2.2).sin() } else { 0. };
        // Licking fur: eyes closed every time the head goes down.
        let licking = self.act == Act::Groom && (self.time / 0.5).fract() < 0.5;
        Pose {
            act: self.act,
            walking: self.act == Act::Walk && self.vx.abs() > 1.,
            stride: self.stride,
            time: self.time,
            t: self.t,
            eyes_closed: blink || licking || self.act == Act::Sleep,
            flip: self.facing_left,
            squash: self.squash + breathe,
            effect: self.effect,
        }
    }
}

/// Mix the seed (splitmix64): nearby seeds (pet 0, 1, ...) become uncorrelated random
/// sequences; xorshift alone carries seed similarity into its first numbers.
fn splitmix(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Same-height surfaces connected by narrow gaps: can be traversed by walking.
struct Chain {
    ids: Vec<SurfaceId>,
    lo: f32,
    hi: f32,
}

fn chain(w: &World, start: &Surface) -> Chain {
    let mut c = Chain { ids: vec![start.id], lo: start.left, hi: start.right };
    loop {
        let next = w.surfaces.iter().find(|s| {
            !c.ids.contains(&s.id)
                && (s.y - start.y).abs() <= 1.5 * w.unit
                && s.left <= c.hi + CROSS_GAP * w.unit
                && s.right >= c.lo - CROSS_GAP * w.unit
        });
        let Some(s) = next else { return c };
        c.ids.push(s.id);
        c.lo = c.lo.min(s.left);
        c.hi = c.hi.max(s.right);
    }
}

/// Solid `b` is low enough to jump over or climb onto from a surface at height `y`.
fn hoppable(w: &World, b: &Solid, y: f32) -> bool {
    y - b.top < MAX_UP * w.unit * 0.8
}

/// Horizontal distance from `x` to the surface (0 if above it).
fn gap_x(s: &Surface, x: f32) -> f32 {
    (s.left - x).max(x - s.right).max(0.)
}

/// Surface for the text cursor at (x, y): the nearest edge below it that covers x, or the
/// nearest above it if there is none.
fn surface_for(w: &World, x: f32, y: f32) -> Option<SurfaceId> {
    let over: Vec<&Surface> = w.surfaces.iter().filter(|s| x >= s.left && x <= s.right).collect();
    over.iter()
        .filter(|s| s.y >= y)
        .min_by(|a, b| a.y.total_cmp(&b.y))
        .or_else(|| over.iter().max_by(|a, b| a.y.total_cmp(&b.y)))
        .map(|s| s.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: f32 = 3.;

    fn world(cursor: Option<(f32, f32)>) -> World {
        World {
            unit: U,
            surfaces: vec![
                Surface { id: TITLE_BAR, y: 200., left: 300., right: 1300. },
                Surface { id: FLOOR, y: 1000., left: 0., right: 1600. },
            ],
            solids: Vec::new(),
            left: 0.,
            right: 1600.,
            top: 0.,
            cursor,
            calm: false,
        }
    }

    fn run(pet: &mut Pet, w: &World, secs: f32) {
        for _ in 0..(secs * 60.) as usize {
            pet.tick(1. / 60., w);
        }
    }

    #[test]
    fn falls_and_lands_on_the_first_surface_below() {
        let w = world(None);
        let mut pet = Pet::new(800., 50., 1);
        run(&mut pet, &w, 2.);
        assert_eq!(pet.ground.map(|g| g.0), Some(TITLE_BAR));
        assert_eq!(pet.y, 200.);
        // Out of the titlebar's reach: keep falling to the floor.
        let mut pet = Pet::new(100., 50., 1);
        run(&mut pet, &w, 3.);
        assert_eq!(pet.ground.map(|g| g.0), Some(FLOOR));
        assert_eq!(pet.y, 1000.);
    }

    #[test]
    fn rides_along_when_the_window_moves_and_falls_when_it_disappears() {
        let mut w = world(None);
        let mut pet = Pet::new(800., 150., 1);
        run(&mut pet, &w, 1.);
        pet.set(Act::Sit, 100.);
        pet.vx = 0.;
        let x = pet.x;
        w.surfaces[0].left += 50.;
        w.surfaces[0].right += 50.;
        w.surfaces[0].y += 20.;
        pet.tick(1. / 60., &w);
        assert_eq!((pet.x, pet.y), (x + 50., 220.));
        w.surfaces.remove(0);
        run(&mut pet, &w, 3.);
        assert_eq!(pet.ground.map(|g| g.0), Some(FLOOR));
    }

    #[test]
    fn typing_makes_it_run_to_the_cursor_and_stop_there() {
        let w = world(None);
        let mut pet = Pet::new(500., 990., 7);
        run(&mut pet, &w, 1.);
        pet.typing(1200., 990.);
        assert_eq!(pet.act, Act::Walk);
        run(&mut pet, &w, 0.3);
        assert!(pet.vx > 0. && !pet.facing_left, "moving right");
        run(&mut pet, &w, 8.);
        assert!((pet.x - 1200.).abs() < 2. * U, "reached the cursor, x = {}", pet.x);
    }

    /// Two side-by-side cards (2-unit gap) and one taller card on the right.
    fn panels() -> World {
        let mut w = world(None);
        w.surfaces.push(Surface { id: card_edge(0, true), y: 900., left: 100., right: 700. });
        w.surfaces.push(Surface { id: card_edge(1, true), y: 900., left: 706., right: 1300. });
        w.surfaces.push(Surface { id: card_edge(2, false), y: 600., left: 900., right: 1500. });
        w
    }

    /// Floor with one solid at x 700..900 spanning `top`..995 (its top edge is a surface).
    fn with_solid(top: f32) -> World {
        let mut w = world(None);
        w.surfaces.push(Surface { id: 99, y: top, left: 700., right: 900. });
        w.solids.push(Solid { id: 99, left: 700., top, right: 900., bottom: 995. });
        w
    }

    /// A pet with a body (half width 30, height 80) already standing on the floor.
    fn body_pet(x: f32, w: &World) -> Pet {
        let mut pet = Pet::new(x, 990., 9);
        pet.body = (30., 80.);
        run(&mut pet, w, 1.);
        pet
    }

    #[test]
    fn runs_into_a_tall_solid_without_passing_through() {
        let w = with_solid(500.);
        let mut pet = body_pet(400., &w);
        pet.typing(1200., 990.);
        let mut bumped = false;
        for _ in 0..8 * 60 {
            pet.tick(1. / 60., &w);
            assert!(pet.x + 30. <= 700.5, "went through, x = {}", pet.x);
            bumped |= pet.effect.is_some_and(|e| e.0 == Effect::Alert);
        }
        assert!(bumped, "crashed");
    }

    #[test]
    fn hops_over_or_onto_a_low_solid() {
        let w = with_solid(940.);
        let mut pet = body_pet(400., &w);
        pet.typing(1200., 990.);
        let mut airborne = false;
        let mut done = false;
        for _ in 0..10 * 60 {
            pet.tick(1. / 60., &w);
            airborne |= pet.act == Act::Fall;
            done = pet.ground.is_some_and(|g| g.0 == 99) || (pet.ground.is_some() && pet.x - 30. >= 900.);
            if done {
                break;
            }
            if pet.ground.is_some_and(|g| g.0 == FLOOR) {
                assert!(pet.x + 30. <= 700.5 || pet.x - 30. >= 899.5, "standing inside, x = {}", pet.x);
            }
        }
        assert!(airborne && done, "x = {}, ground = {:?}", pet.x, pet.ground);
    }

    #[test]
    fn a_throw_bounces_off_a_solid_and_moves_out_from_under_one() {
        let w = with_solid(500.);
        let mut pet = body_pet(400., &w);
        pet.ground = None;
        pet.set(Act::Fall, 0.);
        (pet.y, pet.vx, pet.vy) = (900., 2000., -300.);
        run(&mut pet, &w, 3.);
        assert!(pet.x + 30. <= 700.5 && pet.ground.is_some(), "x = {}", pet.x);
        // A solid appears on top of the pet: the pet moves out.
        let mut pet = body_pet(800., &world(None));
        run(&mut pet, &with_solid(940.), 3.);
        assert!(pet.x + 30. <= 700.5 || pet.x - 30. >= 899.5, "x = {}", pet.x);
    }

    #[test]
    fn walks_across_a_narrow_gap_between_panels() {
        let w = panels();
        let mut pet = Pet::new(300., 850., 4);
        run(&mut pet, &w, 1.);
        assert_eq!(pet.ground.map(|g| g.0), Some(card_edge(0, true)));
        pet.typing(1100., 880.);
        run(&mut pet, &w, 8.);
        assert_eq!(pet.ground.map(|g| g.0), Some(card_edge(1, true)), "moved to the next card without falling");
        assert_eq!(pet.y, 900.);
        assert!((pet.x - 1100.).abs() < 2. * U, "x = {}", pet.x);
    }

    #[test]
    fn jumps_up_to_another_panel_edge_and_lands_on_target() {
        let w = panels();
        let mut pet = Pet::new(300., 850., 4);
        run(&mut pet, &w, 1.);
        // Cursor above the tall card's edge: nearest surface below it = top edge of card 2.
        pet.typing(1200., 560.);
        let mut airborne = false;
        for _ in 0..(10. * 60.) as usize {
            pet.tick(1. / 60., &w);
            airborne |= pet.act == Act::Fall;
        }
        assert!(airborne, "jumped");
        assert_eq!(pet.ground.map(|g| g.0), Some(card_edge(2, false)));
        assert_eq!(pet.y, 600.);
    }

    #[test]
    fn hops_down_from_a_panel_top_to_its_bottom_edge() {
        let mut w = world(None);
        w.surfaces.push(Surface { id: card_edge(0, false), y: 300., left: 100., right: 1300. });
        w.surfaces.push(Surface { id: card_edge(0, true), y: 900., left: 100., right: 1300. });
        let mut pet = Pet::new(1000., 250., 6);
        run(&mut pet, &w, 1.);
        assert_eq!(pet.ground.map(|g| g.0), Some(card_edge(0, false)));
        pet.typing(600., 500.);
        for _ in 0..8 * 60 {
            pet.tick(1. / 60., &w);
            if pet.ground.is_some_and(|g| g.0 == card_edge(0, true)) {
                break;
            }
        }
        assert_eq!(pet.ground.map(|g| g.0), Some(card_edge(0, true)), "not caught by the top edge again");
        assert!((pet.x - 600.).abs() < 2. * U, "landed right below the cursor, x = {}", pet.x);
    }

    #[test]
    fn wanders_onto_other_panel_edges_by_itself() {
        let w = panels();
        let mut pet = Pet::new(300., 850., 21);
        let mut visited = std::collections::HashSet::new();
        for _ in 0..(180. * 60.) as usize {
            pet.tick(1. / 60., &w);
            if let Some((id, _)) = pet.ground {
                visited.insert(id);
            }
            pet.bored = 0.;
        }
        assert!(visited.len() >= 3, "{visited:?}");
    }

    #[test]
    fn typing_wakes_a_sleeping_pet_which_stretches_first() {
        let w = world(None);
        let mut pet = Pet::new(500., 990., 3);
        run(&mut pet, &w, 1.);
        pet.set(Act::Sleep, 4.);
        pet.typing(900., 990.);
        assert_eq!(pet.act, Act::Stretch);
        run(&mut pet, &w, 1.2);
        assert_eq!(pet.act, Act::Walk);
    }

    #[test]
    fn a_fast_drag_throws_and_a_click_pets() {
        let w0 = world(Some((500., 980.)));
        let mut pet = Pet::new(500., 990., 5);
        run(&mut pet, &w0, 1.);
        // Click without moving = petted, stays on the ground.
        pet.grab((pet.x, pet.y - 10.));
        pet.tick(1. / 60., &world(Some((pet.x, pet.y - 10.))));
        pet.release(U);
        assert_eq!(pet.act, Act::Petted);
        assert!(pet.ground.is_some());
        // Fast drag to the upper right then release = thrown.
        let (x, y) = (pet.x, pet.y - 10.);
        pet.grab((x, y));
        for i in 1..=10 {
            pet.tick(1. / 60., &world(Some((x + i as f32 * 20., y - i as f32 * 10.))));
        }
        pet.release(U);
        assert_eq!(pet.act, Act::Fall);
        assert!(pet.vx > 0. && pet.vy < 0.);
        run(&mut pet, &world(None), 4.);
        assert!(pet.ground.is_some(), "landed again");
    }

    #[test]
    fn gets_sleepy_when_left_alone() {
        let w = world(None);
        let mut pet = Pet::new(500., 990., 11);
        run(&mut pet, &w, 240.);
        assert!(matches!(pet.act, Act::Sleep | Act::Stretch | Act::Loaf), "{:?}", pet.act);
    }

    #[test]
    fn walking_advances_the_stride() {
        let w = world(None);
        let mut pet = Pet::new(300., 990., 2);
        run(&mut pet, &w, 1.);
        pet.typing(1400., 990.);
        let start = pet.pose().stride;
        let mut walked = false;
        for _ in 0..120 {
            pet.tick(1. / 60., &w);
            walked |= pet.pose().walking;
        }
        assert!(walked && pet.pose().stride - start > 4., "{:?}", pet.pose());
    }

    #[test]
    fn pets_do_not_act_in_lockstep() {
        // Seeds like `Pets::open_window`: close together.
        let mut pets: Vec<Pet> = (0..8).map(|i| Pet::new(500., 990., 12345u64.wrapping_add(i * 0x9e37_79b9))).collect();
        let sleepy: Vec<f32> = pets.iter().map(|p| p.sleepy_after).collect();
        assert!(sleepy.iter().any(|&s| (s - sleepy[0]).abs() > 5.), "{sleepy:?}");
        let noticed: Vec<bool> = pets.iter_mut().map(|p| p.notices_typing()).collect();
        assert!(noticed.contains(&true) && noticed.contains(&false), "{noticed:?}");
        // Ones that don't care don't reconsider on the next tick; ones chasing keep chasing.
        for (p, &n) in pets.iter_mut().zip(&noticed) {
            if n {
                p.target = Some(900.);
            }
            assert_eq!(p.notices_typing(), n);
        }
    }
}
