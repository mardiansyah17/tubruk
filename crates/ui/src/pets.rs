//! Tubruk pets (`tubruk.pets.enabled`, listed in `tubruk.pets.list`): cats, dogs, rabbits,
//! foxes, or blobs living in the editor window. They walk on top of the titlebar, panel card
//! edges, and the window's bottom edge (never out onto the taskbar); components marked [`solid`]
//! (Claude Code input, toasts, command center, buttons) are solid: they can be stood on, jumped over, and
//! bumped into. Pets can be dragged and thrown; they react
//! when the user types, a new error appears, or a file is saved. A pet's name shows when the mouse is over it.
//!
//! Each pet is drawn in a small borderless GPUI window moved every frame via
//! `platform::overlay` (a window owned by the Tubruk window, so it is covered by other apps along with it and
//! disappears when Tubruk is minimized). The logic is in `brain.rs`, the vector drawings in `art.rs`.

mod art;
mod brain;

use gpui::prelude::FluentBuilder;
use gpui::*;
use platform::overlay::{self, Handle, Rect};

pub(crate) use art::Species;
use art::{Seg, Shape};
use brain::{Act, FLOOR, Pet, Solid, Surface, TITLE_BAR, World, card_edge};
use std::cell::RefCell;
use std::collections::HashMap;

/// Size of one `brain` distance unit in logical px of the Tubruk window.
const UNIT: f32 = 3.;
/// Limit on the number of pets (a longer `tubruk.pets.list` is truncated).
pub(crate) const MAX_PETS: usize = 8;
/// Height of the name label above a pet (logical px).
const TAG: f32 = 18.;

/// Pet size choices: `size` value and its label.
pub(crate) const SIZES: [(&str, &str); 3] = [("small", "Small"), ("medium", "Medium"), ("large", "Large")];

/// Logical px per `art` view unit for size `size`.
fn size_scale(size: &str) -> f32 {
    match size {
        "small" => 0.45,
        "large" => 0.85,
        _ => 0.62,
    }
}

/// Pet fur color: `color` if valid, otherwise the species' default color.
pub(crate) fn fur(pet: &settings::Pet) -> u32 {
    art::parse_color(&pet.color).unwrap_or_else(|| Species::from_key(&pet.kind).default_color())
}

/// Draw `shapes` (`art` view coordinates) at `origin` with scale `k` logical px per unit.
pub(crate) fn paint_shapes(shapes: &[Shape], origin: Point<Pixels>, k: f32, window: &mut Window) {
    let at = |p: art::P| point(origin.x + px((p.0 - art::VIEW_X) * k), origin.y + px((p.1 - art::VIEW_Y) * k));
    let trace = |b: &mut PathBuilder, segs: &[Seg]| {
        for s in segs {
            match *s {
                Seg::Move(p) => b.move_to(at(p)),
                Seg::Line(p) => b.line_to(at(p)),
                Seg::Cubic(a, c, p) => b.cubic_bezier_to(at(p), at(a), at(c)),
                Seg::Close => b.close(),
            }
        }
    };
    let color = |rgb: u32, alpha: f32| rgba((rgb << 8) | (alpha.clamp(0., 1.) * 255.) as u32);
    for s in shapes {
        if let Some(fill) = s.fill {
            let mut b = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
            trace(&mut b, &s.segs);
            if let Ok(path) = b.build() {
                window.paint_path(path, color(fill, s.alpha));
            }
        }
        if let Some((line, w)) = s.line {
            let mut b = PathBuilder::stroke(px(w * k)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: w * k,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            }));
            trace(&mut b, &s.segs);
            if let Ok(path) = b.build() {
                window.paint_path(path, color(line, s.alpha));
            }
        }
    }
}

/// Still image of one pet (for the list in the Settings UI): standing, facing right.
pub(crate) fn still(species: Species, fur: u32) -> Vec<Shape> {
    let pose = brain::Pose {
        act: brain::Act::Stand,
        walking: false,
        stride: 0.,
        time: 0.,
        t: 0.,
        eyes_closed: false,
        flip: false,
        squash: 1.,
        effect: None,
    };
    art::draw(species, fur, &pose)
}

/// Component kind and its bounds (window coordinates).
type Solids = Vec<(&'static str, Bounds<Pixels>)>;

thread_local! {
    /// Solid objects drawn this frame, per window.
    static SOLIDS: RefCell<HashMap<WindowId, Solids>> = Default::default();
}

/// Empty element the size of its parent (the parent must be `relative`/`absolute`) that makes the parent
/// a solid object for pets: its top edge can be stood on, its sides block walking and throws.
/// `key` = component kind, so its id stays stable across frames (pets shift along with it).
pub(crate) fn solid(key: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            // Only the visible part (buttons in a list scrolled out of view are excluded).
            let b = bounds.intersect(&window.content_mask().bounds);
            if b.size.width >= px(4.) && b.size.height >= px(4.) {
                SOLIDS.with(|s| s.borrow_mut().entry(window.window_handle().window_id()).or_default().push((key, b)));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Called at the start of the window render: solid objects are re-recorded by [`solid`] this frame.
pub(crate) fn clear_solids(window: &Window) {
    SOLIDS.with(|s| s.borrow_mut().remove(&window.window_handle().window_id()));
}

/// Ledge id of a solid object: from its kind and its order among objects of the same kind.
fn solid_id(key: &str, nth: u32) -> brain::SurfaceId {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (key, nth).hash(&mut h);
    0x8000_0000 | (h.finish() as u32 & 0x7fff_ffff)
}

/// Species body for collisions, in view units: half width (the tail isn't fully counted)
/// and height from the soles of the feet.
fn body(species: Species) -> (f32, f32) {
    let (mut lo, mut hi) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    for s in still(species, 0x808080).iter().filter(|s| s.alpha >= 1.) {
        let (a, b) = s.bounds();
        (lo, hi) = ((lo.0.min(a.0), lo.1.min(a.1)), (hi.0.max(b.0), hi.1.max(b.1)));
    }
    ((hi.0 - lo.0) / 2. * 0.8, art::FOOT.1 - lo.1)
}

/// Size of the `art` drawing box in view units (for the preview size).
pub(crate) const VIEW_SIZE: (f32, f32) = (art::VIEW_W, art::VIEW_H);

struct PetView {
    pet: Pet,
    species: Species,
    fur: u32,
    /// Logical px per view unit.
    k: f32,
    name: SharedString,
    /// The species' [`body`] (view units).
    body: (f32, f32),
    /// Mouse over the pet: the name is shown.
    hover: bool,
    /// Pet drawing last updated (see [`POSE_FRAME`]).
    drawn: std::time::Instant,
}

/// Minimum interval between pet pose redraws (±30 fps). The window position is still moved every tick
/// (cheap, no drawing), so movement stays smooth; redrawing every pet window on
/// every tick burns half a core even when the pet is idle. While held it's still every tick.
const POSE_FRAME: std::time::Duration = std::time::Duration::from_millis(33);
/// Redraw interval while the pet is idle (sitting, sleeping, standing: only breathing/blinking/tail move
/// slowly). One pet window frame is the biggest cost of the pet loop, and pets are idle more often.
const IDLE_FRAME: std::time::Duration = std::time::Duration::from_millis(100);
/// Grid (physical px) for rounding the window region: breathing and tail don't change the region every frame,
/// so `SetWindowRgn` (expensive, synchronous on the UI thread) is rarely called.
const REGION_GRID: f32 = 8.;

impl Render for PetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shapes = art::draw(self.species, self.fur, &self.pet.pose());
        let k = self.k;
        let grabbing = self.pet.is_held();
        div()
            .id("pet")
            .relative()
            .size_full()
            .cursor(if grabbing { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(c) = overlay::cursor() {
                        this.pet.grab(c);
                        cx.notify();
                    }
                }),
            )
            .child(canvas(|_, _, _| {}, move |bounds, _, window, _| paint_shapes(&shapes, bounds.origin, k, window)).size_full())
            .when(self.hover && !grabbing && !self.name.is_empty(), |d| {
                d.child(
                    div().absolute().top_0().left_0().right_0().h(px(TAG)).flex().justify_center().child(
                        div()
                            .px(px(6.))
                            .rounded(px(TAG / 2.))
                            .bg(rgba(0x1e2129e6))
                            .text_color(rgb(0xf2f3f5))
                            .text_size(px(11.))
                            .line_height(px(TAG))
                            .whitespace_nowrap()
                            .child(self.name.clone()),
                    ),
                )
            })
    }
}

/// One pet with its window.
struct PetWindow {
    window: WindowHandle<PetView>,
    overlay: Handle,
    /// Logical px per view unit.
    k: f32,
    /// Scale factor of the pet window at the last tick (DPI of the monitor the pet is on, times zoom).
    scale: f32,
    /// Client area size (physical px) already requested via a deferred resize.
    resizing: Option<(f32, f32)>,
    placed: Option<Rect>,
    shape: Vec<Rect>,
    /// Shape of the previous pose; region = union of the last two poses.
    last_pose: Vec<Rect>,
}

/// A pet's slot in the list. Opening a GPUI window is slow (hundreds of ms, blocking the UI), so new
/// pets are opened one per tick, after the UI has had a chance to draw its changes, and windows that already
/// exist are never reopened (size changed via resize, a disabled pet = hidden).
enum Slot {
    Open(PetWindow),
    /// Waiting to be opened since when.
    Pending { since: std::time::Instant },
    /// Failed to open; not retried until the list changes.
    Failed,
}

/// Delay before a pet window is opened: the UI frame after the click (new row, indicator) is drawn first.
const OPEN_DELAY: std::time::Duration = std::time::Duration::from_millis(120);

/// All pets of one Tubruk window; held by `Workspace`.
pub(crate) struct Pets {
    slots: Vec<Slot>,
    owner: Handle,
    /// List from settings currently applied.
    pub config: Vec<settings::Pet>,
    /// The user typed since the last tick.
    pub typed: bool,
    /// A file was saved manually since the last tick.
    pub saved: bool,
    errors: Option<usize>,
    seed: u64,
    /// `tubruk.pets.enabled`: pet windows are hidden, not closed.
    visible: bool,
}

/// Input from the workspace for one tick.
pub(crate) struct PetInput {
    /// Bounds of visible panel cards (window coordinates): their top and bottom edges become ledges.
    pub cards: Vec<Bounds<Pixels>>,
    /// Text cursor position in the active editor (window coordinates), if visible.
    pub caret: Option<Point<Pixels>>,
    pub errors: usize,
}

fn close_window(p: PetWindow, cx: &mut App) {
    p.window.update(cx, |_, w, _| w.remove_window()).ok();
}

impl Pets {
    /// Pets for window `owner`, none opened yet (see [`Pets::sync`]). `None` on OSes where
    /// overlays aren't supported yet.
    pub fn new(owner_window: &Window) -> Option<Pets> {
        let owner = Handle::of(owner_window)?;
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Some(Pets { slots: Vec::new(), owner, config: Vec::new(), typed: false, saved: false, errors: None, seed, visible: true })
    }

    /// Apply a new pet list. Pets that remain get their species/color/name/size replaced in place
    /// (window size follows in [`Pets::tick`]); new pets enter the open queue.
    pub fn sync(&mut self, config: &[settings::Pet], cx: &mut App) {
        let config = &config[..config.len().min(MAX_PETS)];
        for slot in self.slots.drain(config.len().min(self.slots.len())..) {
            if let Slot::Open(p) = slot {
                close_window(p, cx);
            }
        }
        let now = std::time::Instant::now();
        for (i, c) in config.iter().enumerate() {
            match self.slots.get_mut(i) {
                None => self.slots.push(Slot::Pending { since: now }),
                Some(Slot::Open(p)) => {
                    p.k = size_scale(&c.size);
                    p.window
                        .update(cx, |view, _, cx| {
                            view.species = Species::from_key(&c.kind);
                            view.body = body(view.species);
                            view.fur = fur(c);
                            view.name = c.name.trim().to_string().into();
                            view.k = size_scale(&c.size);
                            cx.notify();
                        })
                        .ok();
                }
                // Pending reads `config` when opened, so it doesn't need updating.
                Some(Slot::Pending { .. }) => {}
                // The list changed: try again.
                Some(slot @ Slot::Failed) => *slot = Slot::Pending { since: now },
            }
        }
        self.config = config.to_vec();
    }

    /// `tubruk.pets.enabled` turned off/on: windows are hidden/shown, not
    /// reopened. While hidden `tick` isn't called, so pets stay put.
    // ponytail: hidden windows still use memory (±2 MB per pet) until the Tubruk window is
    // closed; close them via `close` after being disabled for a while if that becomes a problem.
    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        for slot in &self.slots {
            if let Slot::Open(p) = slot {
                overlay::set_visible(p.overlay, visible);
            }
        }
    }

    /// Number of pets not opened yet (for the indicator in the Settings UI).
    pub fn pending(&self) -> usize {
        self.slots.iter().filter(|s| matches!(s, Slot::Pending { .. })).count()
    }

    /// Open pet window number `i`.
    fn open_slot(&mut self, i: usize, owner_window: &Window, cx: &mut App) {
        if !matches!(self.slots.get(i), Some(Slot::Pending { .. })) {
            return;
        }
        let opened = self.open_window(i, owner_window, cx);
        self.slots[i] = opened.map_or(Slot::Failed, Slot::Open);
    }

    fn open_window(&self, i: usize, owner_window: &Window, cx: &mut App) -> Option<PetWindow> {
        let c = self.config.get(i)?;
        let frame = overlay::frame(self.owner)?;
        let work = overlay::work_area(self.owner)?;
        let unit = (UNIT * owner_window.scale_factor()).round().max(1.);
        // Enter from the top, side by side: fall onto the titlebar (or onto a panel edge if the window
        // fills the screen).
        let x = frame.left + (frame.right - frame.left) * (0.75 - 0.09 * i as f32);
        let y = (frame.top - (40. + 6. * i as f32) * unit).max(work.top + 20. * unit);
        let k = size_scale(&c.size);
        // Created at the corner of the monitor the Tubruk window is on, then immediately moved to the pet's
        // position. Without `display_id` GPUI reads bounds in primary monitor coordinates: on another
        // monitor the position is considered off-screen and the window is created at the default size. A size
        // that's off (zoom, another monitor's DPI) is fixed by `tick` via resize.
        let display = owner_window.display(cx);
        let origin = display.as_ref().map_or(owner_window.bounds().origin, |d| d.bounds().origin);
        let logical = size(px(art::VIEW_W * k), px(art::VIEW_H * k));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, logical))),
            display_id: display.map(|d| d.id()),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            // Pet windows are never active; without this GPUI limits them to ~30 fps.
            inactive_frame_interval: None,
            ..Default::default()
        };
        let view = PetView {
            pet: Pet::new(x, y, self.seed.wrapping_add(i as u64 * 0x9e37_79b9)),
            species: Species::from_key(&c.kind),
            fur: fur(c),
            k,
            name: c.name.trim().to_string().into(),
            body: body(Species::from_key(&c.kind)),
            hover: false,
            drawn: std::time::Instant::now(),
        };
        let window = cx.open_window(options, |_, cx| cx.new(|_| view)).ok()?;
        let Some(handle) = window.update(cx, |_, w, _| Handle::of(w)).ok().flatten() else {
            window.update(cx, |_, w, _| w.remove_window()).ok();
            return None;
        };
        overlay::attach(handle, self.owner);
        Some(PetWindow { window, overlay: handle, k, scale: 0., resizing: None, placed: None, shape: Vec::new(), last_pose: Vec::new() })
    }

    pub fn close(self, cx: &mut App) {
        for slot in self.slots {
            if let Slot::Open(p) = slot {
                close_window(p, cx);
            }
        }
    }

    /// One animation step. `owner_window` = the Tubruk window owning the pets. `false` = pets not
    /// shown (window minimized), the loop may tick rarely.
    pub fn tick(&mut self, dt: f32, owner_window: &Window, input: PetInput, cx: &mut App) -> bool {
        if overlay::is_minimized(self.owner) {
            return false;
        }
        let (Some(frame), Some(work), Some(client)) = (overlay::frame(self.owner), overlay::work_area(self.owner), overlay::client_origin(self.owner)) else {
            return false;
        };
        // One window per tick: each one blocks the UI briefly.
        if let Some(i) = self.slots.iter().position(|s| matches!(s, Slot::Pending { since, .. } if since.elapsed() >= OPEN_DELAY)) {
            self.open_slot(i, owner_window, cx);
        }
        let scale = owner_window.scale_factor();
        let unit = (UNIT * scale).round().max(1.);
        let mut surfaces = Vec::new();
        // On top of the titlebar only if there's still room on screen (window not maximized).
        if frame.top - 40. * unit >= work.top {
            surfaces.push(Surface { id: TITLE_BAR, y: frame.top, left: frame.left, right: frame.right });
        }
        let screen = |v: Pixels, origin: f32| origin + f32::from(v) * scale;
        for (i, b) in input.cards.iter().enumerate() {
            let (left, right) = (screen(b.left(), client.0), screen(b.right(), client.0));
            surfaces.push(Surface { id: card_edge(i, false), y: screen(b.top(), client.1), left, right });
            surfaces.push(Surface { id: card_edge(i, true), y: screen(b.bottom(), client.1), left, right });
        }
        // Floor = window bottom edge, walls = window sides: pets don't go out onto the taskbar or
        // beside the window, since there's nothing there to stand on or interact with.
        let (left, right) = (frame.left, frame.right);
        surfaces.push(Surface { id: FLOOR, y: frame.bottom.min(work.bottom), left, right });
        let mut solids = Vec::new();
        SOLIDS.with(|all| {
            let mut seen: HashMap<&str, u32> = HashMap::new();
            for (key, b) in all.borrow().get(&owner_window.window_handle().window_id()).into_iter().flatten() {
                let nth = seen.entry(key).or_default();
                let id = solid_id(key, *nth);
                *nth += 1;
                let (l, r) = (screen(b.left(), client.0), screen(b.right(), client.0));
                let (t, bottom) = (screen(b.top(), client.1), screen(b.bottom(), client.1));
                surfaces.push(Surface { id, y: t, left: l, right: r });
                solids.push(Solid { id, left: l, top: t, right: r, bottom });
            }
        });
        let cursor = overlay::cursor();
        let world = World { unit, surfaces, solids, left, right, top: work.top, cursor, calm: cx.reduce_motion() };

        let typed = std::mem::take(&mut self.typed);
        let caret = input.caret.filter(|_| typed).map(|p| (screen(p.x, client.0), screen(p.y, client.1)));
        let saved = std::mem::take(&mut self.saved);
        let more_errors = self.errors.is_some_and(|n| input.errors > n);
        self.errors = Some(input.errors);
        let n = self.slots.len();
        let button = overlay::primary_button_down();

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let Slot::Open(p) = slot else { continue };
            let k = p.k;
            let old_scale = p.scale;
            let last_pose = &p.last_pose;
            let result = p.window.update(cx, |view, w, cx| {
                // The pet window's own scale, not the Tubruk window's: the pet may be on another monitor
                // (Tubruk spanning two monitors) and GPUI draws it with that monitor's DPI.
                let pet_scale = w.scale_factor();
                // Current client area size (physical px); compared with the size it should be.
                let view_size = w.viewport_size();
                let actual = (f32::from(view_size.width) * pet_scale, f32::from(view_size.height) * pet_scale);
                // One view unit in physical px; the drawing box is placed with the soles of the feet at (x, y).
                let ks = k * pet_scale;
                let pet = &mut view.pet;
                pet.body = (view.body.0 * ks, view.body.1 * ks);
                if pet.is_held() && !button {
                    pet.release(unit);
                }
                if more_errors {
                    pet.errors();
                }
                if saved {
                    pet.saved();
                }
                // Several pets don't pile up at one point: each pet heads to its own side of the cursor.
                if let Some((x, y)) = caret
                    && pet.notices_typing()
                {
                    pet.typing(x + (i as f32 - (n as f32 - 1.) / 2.) * 22. * unit, y);
                }
                pet.tick(dt, &world);
                let pose = pet.pose();
                let idle = matches!(pose.act, Act::Stand | Act::Sit | Act::Loaf | Act::Sleep) && !pose.walking && pose.effect.is_none();
                let redraw = pet.is_held() || pet_scale != old_scale || view.drawn.elapsed() >= if idle { IDLE_FRAME } else { POSE_FRAME };
                let left = (pet.x - (art::FOOT.0 - art::VIEW_X) * ks).round();
                let top = (pet.y - (art::FOOT.1 - art::VIEW_Y) * ks).round();
                let (w, h) = ((art::VIEW_W * ks).round(), (art::VIEW_H * ks).round());
                // Window shape = bounding box of the pose, so clicks around the pet pass through to the editor.
                // Between two redraws, the shown pose (and its shape) stays the same.
                let shape: Option<Vec<Rect>> = redraw.then(|| {
                    let (lo, hi) = (|v: f32| (v / REGION_GRID).floor() * REGION_GRID, |v: f32| (v / REGION_GRID).ceil() * REGION_GRID);
                    let (mut a, mut b) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
                    for s in art::draw(view.species, view.fur, &pose) {
                        let ((x0, y0), (x1, y1)) = s.bounds();
                        (a, b) = ((a.0.min(x0), a.1.min(y0)), (b.0.max(x1), b.1.max(y1)));
                    }
                    let r = Rect { left: lo((a.0 - art::VIEW_X) * ks), top: lo((a.1 - art::VIEW_Y) * ks), right: hi((b.0 - art::VIEW_X) * ks), bottom: hi((b.1 - art::VIEW_Y) * ks) };
                    vec![r]
                });
                let hover = cursor.is_some_and(|(mx, my)| {
                    let (lx, ly) = (mx - left, my - top);
                    shape.as_ref().unwrap_or(last_pose).iter().any(|r| lx >= r.left && lx < r.right && ly >= r.top && ly < r.bottom)
                });
                // The name appears/disappears immediately, even if the pose isn't due to be drawn yet.
                if redraw || hover != view.hover {
                    view.hover = hover;
                    view.drawn = std::time::Instant::now();
                    cx.notify();
                }
                (Rect { left, top, right: left + w, bottom: top + h }, shape, hover, pet_scale, actual)
            });
            let Ok((rect, pose, hover, pet_scale, actual)) = result else { continue };
            // Window box doesn't match the pet size (zoom changed, created on a monitor with another DPI,
            // pet size changed): resize outside the GPUI update, see `overlay::resize`.
            let want = (rect.right - rect.left, rect.bottom - rect.top);
            let fits = (actual.0 - want.0).abs() <= 1.5 && (actual.1 - want.1).abs() <= 1.5;
            if fits {
                p.resizing = None;
            } else if p.resizing != Some(want) {
                p.resizing = Some(want);
                let handle = p.overlay;
                cx.foreground_executor().spawn(async move { overlay::resize(handle, want.0, want.1) }).detach();
            }
            if p.scale != pet_scale {
                // After `WM_DPICHANGED` the OS has already moved and resized the window to its suggested
                // position: position and region are reapplied.
                p.scale = pet_scale;
                p.placed = None;
                p.shape.clear();
                p.last_pose.clear();
            }
            // The region is set in the tick, the drawing follows in the next frame: merge the previous pose
            // so the pet's edges aren't clipped for a moment when the pose changes. Without a redraw, the pose
            // shown doesn't change: the region stays (unless the name label appears/disappears).
            let tag = Rect { left: 0., top: 0., right: rect.right - rect.left, bottom: (TAG * pet_scale).ceil() };
            let mut shape: Vec<Rect> = match pose {
                Some(pose) => {
                    let mut shape: Vec<Rect> = pose.iter().chain(&p.last_pose).copied().collect();
                    shape.dedup();
                    p.last_pose = pose;
                    shape
                }
                None => p.shape.iter().filter(|r| **r != tag).copied().collect(),
            };
            if hover {
                shape.push(tag);
            }
            if p.shape != shape {
                overlay::set_shape(p.overlay, &shape);
                p.shape = shape;
            }
            if p.placed != Some(rect) {
                overlay::move_to(p.overlay, rect.left, rect.top);
                p.placed = Some(rect);
            }
        }
        true
    }
}
