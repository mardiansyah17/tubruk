//! Feedback while a folder from outside Tubruk is dragged over the window: the editor area becomes a stage
//! with a folder that opens under the mouse and shows what is really inside it. With a project already open there are
//! two targets, this window and a new one, so nothing has to be asked after the drop.
//!
//! In an agent tab the composer is one more target (the folder joins the conversation): it draws its own card above
//! the stage, whose targets end where that begins.
//!
//! Purely visual: it doesn't take the mouse, so drops still reach the panes, the explorer (copies the folder),
//! and the composer. `drop_paths` asks [`Workspace::land_folder_drop`] which target was lit.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, BoxShadow, Context, Corners, DevicePixels, Div, DragMoveEvent, ExternalPaths, FontWeight, PathBuilder, Pixels,
    Point, RenderImage, Rgba, SharedString, SvgRenderer, SvgSize, Task, Transformation, TransformationMatrix, Window, canvas, div, linear_color_stop,
    linear_gradient, point, prelude::*, px, size,
};
use project::Project;

use super::{Item, Workspace, plural};
use crate::agent_view::DROP_REACH_SHOWN;
use crate::anim::{self, Glide};
use crate::icons::{FileIcon, Icon, file_icon, folder_icon, icon};

/// How long the stage takes to fade in and out, and a target to light up. The composer's card (`render_drop_hint`)
/// moves along with them.
pub(crate) const FADE: Duration = Duration::from_millis(300);
pub(crate) const HEAT: Duration = Duration::from_millis(420);
/// After the drop the files dive back into the folder. Only then it is opened: that blocks the UI for a moment, which
/// doesn't show while nothing moves.
pub(super) const DIVE: Duration = Duration::from_millis(240);
/// Once opened, the stage fades away over the new project.
const LEAVE: Duration = Duration::from_millis(280);
/// Files looking out of the folder.
const TILES: usize = 5;
/// Narrower than this, the two targets are stacked.
const STACK_BELOW: f32 = 480.;
/// Lower than this, they stay side by side anyway.
const STACK_HEIGHT: f32 = 240.;
/// Size of the folder drawing including the room for the files above it, at scale 1.
const STAGE: (f32, f32) = (150., 124.);
/// Height a target needs besides its drawing.
const TEXT_ROOM: f32 = 128.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Place {
    ThisWindow,
    NewWindow,
}

/// What was found inside the dragged folder(s).
#[derive(Default)]
struct Contents {
    folders: Vec<PathBuf>,
    /// (name, is a folder)
    tiles: Vec<(String, bool)>,
    /// "Git repository · 24 items"
    summary: String,
}

/// Steps per pixel an icon can move by.
const PHASES: f32 = 8.;
/// Icons drawn so far, by path, size and phase. The atlas forgets them by itself once they aren't painted any more.
type Icons = Rc<RefCell<HashMap<(SharedString, i32, i32), Option<Arc<RenderImage>>>>>;

/// Progress since the drop.
#[derive(Default)]
struct Landing {
    /// 0..1 over [`DIVE`], then 0..1 over [`LEAVE`].
    dive: f32,
    leave: f32,
    opened: bool,
    at: Option<Instant>,
}

pub(super) struct FolderDrop {
    paths: Vec<PathBuf>,
    /// Empty until read from disk (`_read`), and when only files are dragged: nothing is shown then.
    contents: Contents,
    /// The project that was open when the drag started: the targets stay the same while landing opens the new one.
    current: Option<String>,
    _read: Task<()>,
    /// Editor area, and the part of it the targets take (see [`stage`]).
    area: Bounds<Pixels>,
    stage: Bounds<Pixels>,
    mouse: Point<Pixels>,
    place: Option<Place>,
    since: Instant,
    /// Clock of the motion that never stops (seconds, `at` = last frame).
    time: f32,
    at: Option<Instant>,
    icons: Icons,
    shown: Glide,
    /// Per [`Place`].
    heat: [Glide; 2],
    landing: Option<Landing>,
}

/// The part of the editor area the targets take: all of it, or what is above the highest composer (their top edges).
fn stage(area: Bounds<Pixels>, composers: impl Iterator<Item = Pixels>) -> Bounds<Pixels> {
    let bottom = composers.map(|top| top - px(DROP_REACH_SHOWN)).fold(area.bottom(), Pixels::min);
    Bounds::from_corners(area.origin, point(area.right(), bottom.max(area.top())))
}

/// The target under the mouse. Without a project the whole window is one target, otherwise each takes half
/// of the `stage`, and of the editor `area` beside a composer; `None` outside it.
fn place_at(area: Bounds<Pixels>, stage: Bounds<Pixels>, mouse: Point<Pixels>, has_project: bool) -> Option<Place> {
    if !has_project {
        return Some(Place::ThisWindow);
    }
    let center = stage.center();
    let first = if stacked(stage) { mouse.y < center.y } else { mouse.x < center.x };
    area.contains(&mouse).then_some(if first { Place::ThisWindow } else { Place::NewWindow })
}

fn stacked(stage: Bounds<Pixels>) -> bool {
    f32::from(stage.size.width) < STACK_BELOW && f32::from(stage.size.height) >= STACK_HEIGHT
}

/// Entries of a folder to show: two folders, then files of different types, then whatever is left.
fn pick_tiles(entries: &[(String, bool)]) -> Vec<(String, bool)> {
    let visible = || entries.iter().filter(|(name, _)| !name.starts_with('.'));
    let mut out: Vec<(String, bool)> = visible().filter(|e| e.1).take(2).cloned().collect();
    let mut types = Vec::new();
    for entry in visible().filter(|e| !e.1) {
        let kind = Path::new(&entry.0).extension().map(|x| x.to_ascii_lowercase());
        if !types.contains(&kind) {
            types.push(kind);
            out.push(entry.clone());
        }
    }
    for entry in visible() {
        if out.len() < TILES && !out.contains(entry) {
            out.push(entry.clone());
        }
    }
    out.truncate(TILES);
    out
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Reads the disk: off the UI thread, the folder may be on a slow drive.
fn read(paths: &[PathBuf]) -> Contents {
    let folders: Vec<PathBuf> = paths.iter().filter(|p| p.is_dir()).cloned().collect();
    let (tiles, summary) = match folders.as_slice() {
        [] => return Contents::default(),
        [folder] => {
            let entries: Vec<(String, bool)> = Project::open(folder.clone()).list_dir(Path::new("")).into_iter().map(|e| (e.name, e.is_dir)).collect();
            let items = if entries.is_empty() { "Empty folder".to_string() } else { plural(entries.len(), "item") };
            let summary = if folder.join(".git").exists() { format!("Git repository · {items}") } else { items };
            (pick_tiles(&entries), summary)
        }
        many => {
            let names: Vec<String> = many.iter().map(|p| name_of(p)).collect();
            let summary = names.join(", ");
            (names.into_iter().take(TILES).map(|n| (n, true)).collect(), summary)
        }
    };
    Contents { folders, tiles, summary }
}

impl Workspace {
    /// Something from outside is dragged anywhere over the window; `e.bounds` is the editor area.
    pub(super) fn folder_drag_move(&mut self, e: &DragMoveEvent<ExternalPaths>, cx: &mut Context<Self>) {
        let same = |d: &FolderDrop, paths: &[PathBuf]| d.landing.is_none() && d.paths == paths;
        if !self.folder_drop.as_ref().is_some_and(|d| same(d, e.drag(cx).paths())) {
            let paths = e.drag(cx).paths().to_vec();
            let reading = cx.background_executor().spawn({
                let paths = paths.clone();
                async move { read(&paths) }
            });
            self.folder_drop = Some(FolderDrop {
                paths,
                contents: Contents::default(),
                current: self.project.as_ref().map(|p| p.name()),
                _read: cx.spawn(async move |this, cx| {
                    let contents = reading.await;
                    this.update(cx, |this, cx| {
                        if let Some(d) = &mut this.folder_drop {
                            (d.contents, d.since) = (contents, Instant::now());
                            cx.notify();
                        }
                    })
                    .ok();
                }),
                area: e.bounds,
                stage: e.bounds,
                mouse: e.event.position,
                place: None,
                since: Instant::now(),
                time: 0.,
                at: None,
                icons: Default::default(),
                shown: Glide::new(0., FADE),
                heat: [Glide::new(0., HEAT); 2],
                landing: None,
            });
        }
        let Some(d) = &mut self.folder_drop else { return };
        if d.mouse != e.event.position || d.area != e.bounds {
            (d.mouse, d.area) = (e.event.position, e.bounds);
            // The target is worked out in `step_folder_drop`: the composers hear about this move after the workspace.
            self.frame.update(cx, |_, cx| cx.notify());
        }
    }

    /// The dragged folders were dropped on the window: the target that was lit, if the stage was showing. The caller
    /// opens them after [`DIVE`] and then calls [`Self::folder_drop_opened`].
    pub(super) fn land_folder_drop(&mut self) -> Option<Place> {
        let d = self.folder_drop.as_mut().filter(|d| !d.contents.folders.is_empty() && d.shown.target() == 1.)?;
        let place = d.place?;
        d.landing = Some(Landing::default());
        Some(place)
    }

    pub(super) fn folder_drop_opened(&mut self, cx: &mut Context<Self>) {
        if let Some(landing) = self.folder_drop.as_mut().and_then(|d| d.landing.as_mut()) {
            landing.opened = true;
            cx.notify();
        }
    }

    /// Agent chats on screen as drop targets: whether the drop would go to them, and the top edge of their composer.
    /// Those in tabs are inside the editor area, the one in the side bar (`None`) isn't.
    fn composer_targets(&self, cx: &gpui::App) -> Vec<(bool, Option<Pixels>)> {
        let tabs = self.panes.iter().filter_map(|p| match p.active_item() {
            Some(Item::Claude(view)) => Some(view),
            _ => None,
        });
        let dock = self.dock(self.dock_agent).filter(|_| self.dock_open > 0.);
        let tabs = tabs.filter_map(|v| v.read(cx).drop_target(cx)).map(|(near, top)| (near, Some(top)));
        tabs.chain(dock.and_then(|v| v.read(cx).drop_target(cx)).map(|(near, _)| (near, None))).collect()
    }

    /// Every render: advance the stage's animations, and drop it once the drag is over and it has faded.
    pub(super) fn step_folder_drop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_drop.is_none() {
            return;
        }
        let composers = self.composer_targets(cx);
        let blocked = self.settings_ui.is_some() || self.picker.is_some() || window.has_active_prompt();
        let (dragging, reduce, frame) = (cx.has_active_drag(), cx.reduce_motion(), self.frame.clone());
        let Some(d) = &mut self.folder_drop else { return };
        if !reduce {
            d.time += anim::frame_step(&mut d.at).as_secs_f32();
        }
        if let Some(landing) = &mut d.landing {
            let dt = anim::frame_step(&mut landing.at).as_secs_f32();
            landing.dive = (landing.dive + dt / DIVE.as_secs_f32()).min(1.);
            if landing.opened {
                landing.leave += dt / LEAVE.as_secs_f32();
            }
            if landing.leave >= 1. || (landing.opened && reduce) {
                self.folder_drop = None;
                return;
            }
            // Waiting for the folder to open: nothing moves.
            if landing.dive < 1. || landing.opened {
                anim::next_frame(window, &frame);
            }
            d.shown.drive(1., reduce, window, &frame);
            for (heat, place) in d.heat.iter_mut().zip([Place::ThisWindow, Place::NewWindow]) {
                heat.drive(if d.place == Some(place) { 1. } else { 0. }, reduce, window, &frame);
            }
            return;
        }
        if dragging {
            d.stage = stage(d.area, composers.iter().filter_map(|c| c.1));
            // Exactly one target is lit: over a composer it is that one.
            d.place = place_at(d.area, d.stage, d.mouse, d.current.is_some()).filter(|_| !composers.iter().any(|c| c.0));
        }
        let show = dragging && !blocked && !d.contents.folders.is_empty();
        let shown = d.shown.drive(if show { 1. } else { 0. }, reduce, window, &frame);
        for (heat, place) in d.heat.iter_mut().zip([Place::ThisWindow, Place::NewWindow]) {
            heat.drive(if show && d.place == Some(place) { 1. } else { 0. }, reduce, window, &frame);
        }
        // Something always moves while folders are held over the window. Every frame, not `AMBIENT_FRAME`: a drag is short.
        if show && !reduce {
            anim::next_frame(window, &frame);
        }
        if !dragging && shown == 0. {
            self.folder_drop = None;
        }
    }

    /// The stage, over the editor area.
    pub(super) fn render_folder_drop(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let d = self.folder_drop.as_ref().filter(|d| !d.contents.folders.is_empty())?;
        let shown = d.shown.value() * d.landing.as_ref().map_or(1., |l| 1. - anim::ease_in_out(l.leave));
        if shown <= 0. {
            return None;
        }
        let (muted, hairline) = (self.color("descriptionForeground"), self.hairline());
        let folders = &d.contents.folders;
        let what = match folders.as_slice() {
            [one] => format!("\"{}\"", name_of(one)),
            many => plural(many.len(), "folder"),
        };
        let many = folders.len() > 1;
        let stack = stacked(d.stage);
        let (width, height) = (f32::from(d.stage.size.width), f32::from(d.stage.size.height));
        // The composer brings its own distance.
        let bottom = if d.stage.bottom() < d.area.bottom() { 0. } else { 12. };

        let targets: Vec<(Place, String, String)> = match &d.current {
            None => {
                let detail = if many { "The first one here, the others in new windows".to_string() } else { d.contents.summary.clone() };
                vec![(Place::ThisWindow, format!("Open {what}"), detail)]
            }
            Some(current) => {
                let here = if many { format!("The first one replaces {current}, the others in new windows") } else { format!("Replaces {current}") };
                let new = if many { "Each in a window of its own".to_string() } else { format!("Keeps {current} open here") };
                vec![(Place::ThisWindow, "Open here".into(), here), (Place::NewWindow, "New window".into(), new)]
            }
        };
        let two = targets.len() == 2;
        let header = two && height > 220.;
        let card_height = (height - 12. - bottom - if header { 44. } else { 0. } - if two && stack { 10. } else { 0. }) / if two && stack { 2. } else { 1. };

        let cards = targets.into_iter().map(|(place, title, detail)| {
            let heat = d.heat[place as usize].value();
            // The other target steps back when one was chosen.
            let chosen = d.landing.as_ref().filter(|_| d.place != Some(place)).map_or(1., |l| 1. - anim::ease_in_out(l.dive));
            let fade = (0.62 + 0.38 * heat) * chosen;
            self.render_drop_target(d, place, title.into(), detail.into(), heat, card_height, cx).opacity(fade)
        });

        Some(
            div()
                .absolute()
                .inset_0()
                .opacity(shown)
                .child(div().absolute().inset_0().rounded(px(super::chrome::CARD_RADIUS)).bg(Rgba { a: 1., ..self.color("editor.background") }))
                .child(
                    div()
                        .relative()
                        // Rises into place.
                        .top(px(10. * (1. - d.shown.value())))
                        .w_full()
                        .h(px(height))
                        .p(px(12.))
                        .pb(px(bottom))
                        .flex()
                        .flex_col()
                        .when(header, |s| {
                            s.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .h(px(44.))
                                    .pb(px(10.))
                                    .px_3()
                                    .text_size(px(13.))
                                    .child(div().flex_none().max_w(px(width * 0.5)).truncate().font_weight(FontWeight::SEMIBOLD).child(format!("Open {what}")))
                                    .child(div().flex_none().size(px(3.)).rounded_full().bg(Rgba { a: 0.6, ..muted }))
                                    .child(div().min_w_0().truncate().text_color(muted).child(d.contents.summary.clone())),
                            )
                        })
                        .child(div().flex_1().min_h_0().flex().when(stack, |s| s.flex_col()).gap(px(10.)).children(cards.map(|card| card.border_color(hairline)))),
                )
                .into_any_element(),
        )
    }

    /// One target, `height` px high. `heat` 0..1: lit by the mouse above it.
    #[allow(clippy::too_many_arguments)]
    fn render_drop_target(&self, d: &FolderDrop, place: Place, title: SharedString, detail: SharedString, heat: f32, height: f32, cx: &Context<Self>) -> Div {
        let scale = ((height - TEXT_ROOM) / STAGE.1).min(1.45);
        let accent = self.color("focusBorder");
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let card = self.color("editorWidget.background");
        let radius = 14.;
        let glow = |alpha: f32, blur: f32| BoxShadow {
            color: Rgba { a: alpha * heat, ..accent }.into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        };
        let layer = || div().absolute().inset_0().rounded(px(radius));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_4()
            .rounded(px(radius))
            .border_1()
            .bg(Rgba { a: 1., ..card })
            .shadow(vec![glow(0.22, 26.)])
            // Light from below, as if it came out of the folder.
            .child(layer().bg(linear_gradient(0., linear_color_stop(Rgba { a: 0.05 + 0.17 * heat, ..accent }, 0.), linear_color_stop(Rgba { a: 0.02 * heat, ..accent }, 0.8))))
            .child(layer().border_1().border_dashed().border_color(Rgba { a: 0.45 * (1. - heat), ..accent }))
            .when(heat > 0.01, |s| s.child(layer().opacity(heat).child(crate::agent_view::ember_border(accent, radius, d.since, cx.reduce_motion()))))
            // Too low for the drawing: only the text.
            .when(scale >= 0.45, |s| s.child(self.render_folder(d, place, heat, scale)))
            .child(div().relative().when(height >= TEXT_ROOM, |s| s.mt(px(12.))).max_w_full().truncate().text_size(px(17.)).line_height(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(title))
            .child(div().relative().mt(px(2.)).max_w_full().truncate().text_size(px(12.5)).line_height(px(18.)).text_color(muted).child(detail))
            // Its room is always kept, so nothing moves when it appears.
            .when(height >= 100., |s| s.child(
                div()
                    .relative()
                    .top(px(6. * (1. - heat)))
                    .opacity(heat * d.landing.as_ref().map_or(1., |l| 1. - anim::ease_in_out(l.dive * 2.)))
                    .mt(px(12.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(12.))
                    .rounded_full()
                    .bg(anim::mix(card, accent, 0.24))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(icon(Icon::ArrowDown, 13., fg).with_transformation(Transformation::translate(point(px(0.), px(1.8 * (d.time * 5.).sin())))))
                    .child("Release to open"),
            ))
    }

    /// The folder: closed while cold; lit, its front tips forward and the files inside fan out. It floats, the files ride
    /// on a wave, the front breathes: all painted as paths and shifted icons, because quads and images only sit on
    /// whole pixels.
    fn render_folder(&self, d: &FolderDrop, place: Place, heat: f32, scale: f32) -> Div {
        let accent = self.color("focusBorder");
        let (card, fg, hairline) = (self.color("editorWidget.background"), self.color("foreground"), self.hairline());
        // After the drop the files dive in, and the folder shuts and swells a little, as if swallowing them.
        let dive = d.landing.as_ref().map_or(0., |l| l.dive);
        let rest = 1. - anim::ease_in_out(dive);
        let gulp = 0.08 * (dive * std::f32::consts::PI).sin();
        let s = scale * (1. + gulp);
        // Livelier when lit; at rest when the folder opens, which blocks the UI. The two targets don't move in step.
        let alive = if d.time == 0. { 0. } else { (0.5 + 0.5 * heat) * rest };
        let time = d.time + 1.7 * place as usize as f32;
        let open = (heat * rest + 0.08 * alive * (time * 2.1 - 0.9).sin()).max(0.);
        let lift = 5. * heat + 3.2 * alive * (time * 2.1).sin();
        // Folder body in the drawing's own units.
        let (x, y, w, h) = (23., 44., 104., 74.);
        let back = anim::mix(accent, gpui::rgba(0x000000ff), 0.3);
        let light = anim::mix(accent, gpui::rgba(0xffffffff), 0.22);
        let paper = anim::mix(card, fg, 0.06);

        let count = d.contents.tiles.len();
        // Center, size 0..1, icon.
        let tiles: Vec<(f32, f32, f32, FileIcon)> = (d.contents.tiles.iter().enumerate())
            .filter_map(|(i, (name, is_dir))| {
                // One after the other, each with a small overshoot; back in without it.
                let p = (heat * rest * (1. + 0.12 * count as f32) - 0.12 * i as f32).clamp(0., 1.);
                let p = if d.landing.is_some() { p } else { anim::ease_out_back(p) };
                if p <= 0.02 {
                    return None;
                }
                let c = i as f32 - (count as f32 - 1.) / 2.;
                let wave = 3.4 * alive * p * (time * 2.8 - 0.9 * i as f32).sin();
                let glyph = if *is_dir { folder_icon(name, false).unwrap_or(FileIcon::Glyph(Icon::Folder, u32::from(accent) >> 8)) } else { file_icon(Path::new(name)) };
                Some((STAGE.0 / 2. + c * 26. * p, y + 41. - (56. - 6. * c * c) * p + wave, (p * 3.).min(1.), glyph))
            })
            .collect();
        let icons = d.icons.clone();

        let drawing = canvas(|_, _, _| (), move |b, _, window, cx| {
            let sf = window.scale_factor();
            let at = |x: f32, y: f32| b.center() + point(px((x - STAGE.0 / 2.) * s), px((y - STAGE.1 / 2. - lift) * s));
            let shape = |corners: &[(f32, f32)], radius: f32, fill: gpui::Background, window: &mut Window| {
                if let Some(path) = rounded_polygon(corners, radius).and_then(|pts| trace(&pts, at)) {
                    window.paint_path(path, fill);
                }
            };
            shape(&[(x, y), (x + 40., y), (x + 50., y + 9.), (x + w, y + 9.), (x + w, y + h), (x, y + h)], 8., back.into(), window);
            let (top, bottom, flare) = (y + 20. + 20. * open, y + h, 9. * open);
            // The files end where the front begins: a target that isn't lit is see-through.
            let above = Bounds::from_corners(b.origin - point(px(200.), px(200.)), point(b.right() + px(200.), at(0., top).y + px(1.)));
            window.with_content_mask(Some(gpui::ContentMask { bounds: above }), |window| {
                for (tx, ty, grown, glyph) in &tiles {
                    let square = |half: f32| [(tx - half, ty - half), (tx + half, ty - half), (tx + half, ty + half), (tx - half, ty + half)];
                    let half = 15. * grown;
                    let center = at(*tx, *ty);
                    let shadow = BoxShadow { color: gpui::hsla(0., 0., 0., 0.22), offset: point(px(0.), px(3.)), blur_radius: px(8.), spread_radius: px(-1.), inset: false };
                    let side = px(2. * half * s);
                    window.paint_drop_shadows(Bounds::centered_at(center, size(side, side)), Corners::all(px(8. * s)), &[shadow]);
                    shape(&square(half), 9. * grown, hairline.into(), window);
                    shape(&square(half - 1. / s), 8. * grown, paper.into(), window);
                    match glyph {
                        FileIcon::Glyph(glyph, color) => paint_glyph(*glyph, 17. * s * grown, center, gpui::rgba(color << 8 | 0xff), window, cx),
                        FileIcon::Image(path) => {
                            let n = (17. * scale * sf).round().max(1.);
                            let shown = n * grown * (s / scale);
                            let (left, top) = (f32::from(center.x) * sf - shown / 2., f32::from(center.y) * sf - shown / 2.);
                            let phase = (top.fract() * PHASES).round() as i32;
                            let draw = || draw_icon(&cx.asset_source().load(path).ok()??, &cx.svg_renderer(), n as i32, phase);
                            let image = icons.borrow_mut().entry((path.clone(), n as i32, phase)).or_insert_with(draw).clone();
                            if let Some(image) = image {
                                let bounds = Bounds::new(point(px(left.round() / sf), px(top.floor() / sf)), size(px(shown / sf), px(shown * (n + 1.) / n / sf)));
                                window.paint_image(bounds, bounds, Corners::default(), image, 0, false).ok();
                            }
                        }
                    }
                }
            });
            let front = linear_gradient(180., linear_color_stop(light, 0.), linear_color_stop(accent, 1.));
            shape(&[(x - flare, top), (x + w + flare, top), (x + w, bottom), (x, bottom)], 9., front, window);
            if place == Place::NewWindow {
                let center = at(x + w - 1., y + h - 4.);
                paint_disc(center, 13. * s, card, window);
                paint_disc(center, 13. * s - 2., fg, window);
                paint_glyph(Icon::Plus, 14. * s, center, card, window, cx);
            }
        });
        div().relative().flex_none().w(px(STAGE.0 * scale)).h(px(STAGE.1 * scale)).child(drawing.absolute().inset_0())
    }
}

/// For each corner of the polygon: where its rounding starts, the corner itself, and where the rounding ends.
/// `None` if two corners coincide.
fn rounded_polygon(corners: &[(f32, f32)], radius: f32) -> Option<Vec<[(f32, f32); 3]>> {
    let n = corners.len();
    let toward = |a: (f32, f32), b: (f32, f32)| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        let k = radius.min(len / 2.) / len;
        (len > 0.).then_some((a.0 + dx * k, a.1 + dy * k))
    };
    (0..n).map(|i| Some([toward(corners[i], corners[(i + n - 1) % n])?, corners[i], toward(corners[i], corners[(i + 1) % n])?])).collect()
}

/// An SVG icon, `n` px wide and moved down by `phase` / [`PHASES`] px (so one row taller): GPUI only paints images
/// on whole pixels, which would make a slow motion jump.
fn draw_icon(bytes: &[u8], renderer: &SvgRenderer, n: i32, phase: i32) -> Option<Arc<RenderImage>> {
    let (data, y, h) = (agent_protocol::base64(bytes), phase as f32 / PHASES, n + 1);
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{n}" height="{h}"><image href="data:image/svg+xml;base64,{data}" y="{y}" width="{n}" height="{n}"/></svg>"#);
    renderer.render_parsed(&renderer.parse_svg(svg.as_bytes()).ok()?, SvgSize::ExactSize(size(DevicePixels(n), DevicePixels(h)))).ok()
}

/// Paint a glyph `n` px wide around `center`, between whole pixels.
fn paint_glyph(glyph: Icon, n: f32, center: Point<Pixels>, color: Rgba, window: &mut Window, cx: &App) {
    let sf = window.scale_factor();
    let snap = |v: Pixels| px((f32::from(v) * sf).round() / sf);
    let bounds = Bounds::centered_at(center, size(px(n), px(n)));
    let origin = bounds.origin.map(snap);
    let rest = TransformationMatrix::unit().translate((bounds.origin - origin).scale(sf));
    window.paint_svg(Bounds::new(origin, bounds.size), glyph.path().into(), None, rest, color.into(), cx).ok();
}

fn paint_disc(center: Point<Pixels>, radius: f32, color: Rgba, window: &mut Window) {
    let (r, side) = (point(px(radius), px(radius)), point(px(radius), px(0.)));
    let mut b = PathBuilder::fill();
    b.move_to(center - side);
    b.arc_to(r, px(0.), false, true, center + side);
    b.arc_to(r, px(0.), false, true, center - side);
    b.close();
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn trace(corners: &[[(f32, f32); 3]], at: impl Fn(f32, f32) -> Point<Pixels>) -> Option<gpui::Path> {
    let mut b = PathBuilder::fill();
    for (i, [from, corner, to]) in corners.iter().enumerate() {
        match i {
            0 => b.move_to(at(from.0, from.1)),
            _ => b.line_to(at(from.0, from.1)),
        }
        b.curve_to(at(to.0, to.1), at(corner.0, corner.1));
    }
    b.close();
    b.build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_move_by_less_than_a_pixel() {
        let icon = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><path fill="white" d="M0 0h8v8H0z"/></svg>"#;
        let renderer = SvgRenderer::new(Arc::new(crate::Assets));
        // Alpha of the first and the last row.
        let rows = |phase| {
            let image = draw_icon(icon, &renderer, 16, phase).unwrap();
            assert_eq!(image.size(0), size(DevicePixels(16), DevicePixels(17)));
            let bytes = image.as_bytes(0).unwrap();
            (bytes[3], bytes[bytes.len() - 1])
        };
        assert_eq!(rows(0), (255, 0));
        let (top, bottom) = rows(4);
        assert!(top.abs_diff(128) < 4 && bottom.abs_diff(128) < 4, "half a pixel down: {top} {bottom}");
        assert_eq!(rows(PHASES as i32), (0, 255));
    }

    fn area(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(300.), px(40.)), size(px(w), px(h)))
    }

    #[test]
    fn the_target_is_the_half_under_the_mouse() {
        let at = |x: f32, y: f32| point(px(x), px(y));
        let wide = area(800., 600.);
        assert_eq!(place_at(wide, wide, at(320., 300.), true), Some(Place::ThisWindow));
        assert_eq!(place_at(wide, wide, at(1000., 300.), true), Some(Place::NewWindow));
        assert_eq!(place_at(wide, wide, at(100., 300.), true), None, "over the explorer: it copies the folder");
        assert_eq!(place_at(wide, wide, at(100., 300.), false), Some(Place::ThisWindow), "no project: anywhere");
        let narrow = area(300., 600.);
        assert_eq!(place_at(narrow, narrow, at(580., 100.), true), Some(Place::ThisWindow), "stacked: upper half");
        assert_eq!(place_at(narrow, narrow, at(310., 600.), true), Some(Place::NewWindow), "stacked: lower half");
    }

    #[test]
    fn targets_end_above_the_composer() {
        let area = area(800., 600.);
        assert_eq!(stage(area, std::iter::empty()), area);
        let above = stage(area, [px(560.), px(500.)].into_iter());
        assert_eq!(above.bottom(), px(500. - DROP_REACH_SHOWN), "the highest one counts");
        assert_eq!(stage(area, [px(10.)].into_iter()).size.height, px(0.), "never negative");
        // Beside the composer the drop still has a target.
        assert_eq!(place_at(area, above, point(px(320.), px(620.)), true), Some(Place::ThisWindow));
        assert_eq!(place_at(area, above, point(px(1090.), px(620.)), true), Some(Place::NewWindow));
    }

    #[test]
    fn tiles_show_folders_and_different_file_types() {
        let entries = |names: &[&str]| names.iter().map(|n| (n.trim_end_matches('/').to_string(), n.ends_with('/'))).collect::<Vec<_>>();
        let names = |e: Vec<(String, bool)>| e.into_iter().map(|e| e.0).collect::<Vec<_>>();
        let project = entries(&[".git/", "a/", "b/", "c/", ".env", "one.rs", "two.rs", "Cargo.toml", "README.md"]);
        assert_eq!(names(pick_tiles(&project)), ["a", "b", "one.rs", "Cargo.toml", "README.md"]);
        assert_eq!(names(pick_tiles(&entries(&["one.rs", "two.rs"]))), ["one.rs", "two.rs"], "filled up with what is left");
        assert!(pick_tiles(&entries(&[".git/"])).is_empty());
    }

    #[test]
    fn only_folders_get_a_stage() {
        let dir = std::env::temp_dir().join(format!("tubruk-folder-drop-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        let found = read(&[dir.clone(), dir.join("a.txt")]);
        let files = read(&[dir.join("a.txt")]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.folders, [dir]);
        assert!(found.summary.starts_with("Git repository · "), "{}", found.summary);
        assert!(found.tiles.contains(&("a.txt".to_string(), false)));
        assert!(files.folders.is_empty());
    }
}
