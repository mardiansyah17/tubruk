//! Agent chat tab: Claude Code (CLI `claude`, crate `claude`) or Codex (crate `codex`, see
//! `agent.rs`), mimicking the extension panel of
//! VS Code. User messages, streaming markdown answers, thinking, expandable tool calls
//! with their results (edits shown as a diff), permission cards, permission mode, model, prompt
//! cache time left, subscription quota, effort, the `+` menu (attach/mention a file) and `/` (actions + slash
//! commands). One tab = one CLI session; a dead session is resumed (`--resume`) when the user
//! sends the next message.

use std::cell::RefCell;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_protocol::{Decision, Event, McpTool, ModelInfo, PermissionRequest, Scope, SessionInfo, SlashCommand, ToolCall, Usage, Window as UsageWindow};
use futures::{FutureExt, StreamExt};
use gpui::{
    KeyDownEvent, ListAlignment, ListOffset, ListState, Animation, AnimationExt, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    ClipboardEntry, ClipboardItem, ExternalPaths, InteractiveText, Image, ImageFormat, MouseButton, MouseDownEvent, PathPromptOptions, Rgba, ScrollHandle, SharedString, Stateful, StyledText, Subscription, Task,
    ObjectFit, SpringAnimation, Transformation, WeakEntity, Window, div, img, prelude::*, px, radians, relative, rgba,
};
use serde_json::{Value, json};
use settings::Settings;
use theme::Theme;

use crate::EditorView;
use crate::workspace::{ExplorerDrag, folder_drop};
use crate::anim;
use crate::editor_view::{CollapseCursors, Copy, MoveDown, MoveUp, Newline, Paste, SelectAll, Tab};
use crate::icons::{self, Icon, icon};
use crate::markdown::{self, Block as Md, Inline};
use crate::markdown_preview::{Spot, selected_range};

mod agent;
mod claude_chat;
mod claude_manage;
mod codex_chat;
mod gemini_chat;
mod aside;
mod cli_update;
mod dialog;
mod edit_diff;
mod mascot;
mod setup;
mod tasks;
use edit_diff::EditDiff;
use std::ops::Range;
use std::rc::Rc;
pub(crate) use agent::Agent;
pub(crate) use claude_chat::worktrees;
pub(crate) use cli_update::{CliUpdateEvent, installed_version, on_thread};
pub(crate) use gemini_chat::{spawn_detached as spawn_detached_gemini, split_archived, usage as gemini_usage};
use agent::Session;
use claude_manage::Page;
use dialog::{DIALOG_COMMANDS, Dialog};
use tasks::{TaskPanel, is_agent};

/// Selectable modes: value for the CLI, label, description, and icon.
type Mode = (&'static str, &'static str, &'static str, Icon);
/// Effort level names for the UI (Claude, and Codex reasoning effort).
const EFFORTS: &[(&str, &str)] = &[
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
    ("ultra", "Ultra"),
];
/// Editor actions in the `/` menu (above the CLI slash commands), same as the VS Code extension's `/` menu:
/// action, label, icon, slash name that also runs it (`/resume`). CLI slash commands with
/// the same name are hidden (the CLI's `/clear` does not clear the chat here).
const ACTIONS: &[(Action, &str, Icon, &[&str])] = &[
    (Action::Attach, "Attach file", Icon::Paperclip, &[]),
    (Action::Mention, "Mention file", Icon::At, &[]),
    (Action::Clear, "Clear session", Icon::Trash, &["clear"]),
    (Action::NewSession, "New session", Icon::Plus, &["new"]),
    (Action::History, "Past conversations", Icon::History, &["resume", "continue"]),
    (Action::Rewind, "Rewind", Icon::Restart, &["rewind", "checkpoint", "undo"]),
    (Action::Export, "Export session", Icon::NewFile, &["export"]),
    (Action::Copy, "Copy last response", Icon::Copy, &["copy"]),
    (Action::Review, "Review changes", Icon::Check, &["review"]),
    (Action::Compact, "Compact conversation", Icon::Archive, &["compact"]),
    (Action::Model, "Switch model", Icon::Sparkle, &["model"]),
    (Action::Thinking, "Thinking", Icon::Zap, &["thinking"]),
    (Action::Fast, "Fast mode", Icon::Zap, &["fast"]),
    (Action::Instructions, "Instructions (CLAUDE.md)", Icon::FileText, &["instructions"]),
    (Action::Permissions, "Permissions", Icon::Lock, &["permissions", "allowed-tools"]),
    (Action::Hooks, "Hooks", Icon::Code, &["hooks"]),
    (Action::Plugins, "Manage plugins", Icon::Extensions, &["plugin", "plugins", "marketplace"]),
    (Action::Config, "General config", Icon::Settings, &["config", "settings"]),
    (Action::Login, "Switch account", Icon::Refresh, &["login"]),
    (Action::Logout, "Sign out", Icon::Stop, &["logout"]),
];
/// Prompt suggestions on the start screen: icon, title, and text filled into the composer.
const SUGGESTIONS: &[(Icon, &str, &str)] = &[
    (Icon::Search, "Explain this codebase", "Give me an overview of this codebase: its structure, the main components, and how they fit together."),
    (Icon::Debug, "Find and fix a bug", "Look for bugs in this project and fix the most important one you find."),
    (Icon::Check, "Write tests", "Find the code with the weakest test coverage and add tests for it."),
    (Icon::Git, "Review my changes", "Review my uncommitted changes and point out bugs or anything that could be simpler."),
];
/// Number of recent sessions shown on the start screen (the rest via the history menu).
const RECENT_LIMIT: usize = 5;
/// CLI prompt cache lifetime for subscriptions (1 hour since the last reply).
const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Claude panel accent color (modern orange), same for all themes. Non-agent components use the theme's `focusBorder`.
pub(crate) const ACCENT: u32 = 0xFF9362FF;

/// Agent signature colors: a bright accent + two ends of a decorative gradient in one color family (lines, bars,
/// glows, icons), and two ends of the fill gradient for buttons/tiles labeled in `on_accent` (white).
/// Button fills are deliberately saturated (saturation ±0.9) and dark enough for white text, not the accent
/// mixed with black: the black mix (saturation 0.4..0.6) used before made them look dull.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Palette {
    pub accent: u32,
    pub gradient: (u32, u32),
    pub fill: (u32, u32),
    pub on_accent: u32,
    /// Several signature colors instead of one family: rings, bars, and tiles go through all of them.
    pub spectrum: Option<Spectrum>,
}

/// Four colors in order around a ring: bright for lines and glows, darker as a tile behind a white icon.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Spectrum {
    pub bright: [u32; 4],
    pub fill: [u32; 4],
}

impl Spectrum {
    /// Color at `t` (0..1 = once around). Each color holds for a while before it blends into the next, so the four stay
    /// recognizable.
    fn at(&self, t: f32) -> Rgba {
        let x = t.rem_euclid(1.) * 4.;
        let i = x as usize % 4;
        let k = ((x.fract() - 0.5) * 2.).clamp(0., 1.);
        anim::mix(rgba(self.bright[i]), rgba(self.bright[(i + 1) % 4]), k * k * (3. - 2. * k))
    }
}

impl Palette {
    /// Palette from a single theme accent color (`focusBorder`) for non-agent components: gradient ends
    /// = the accent lightened and darkened.
    pub(crate) fn from_accent(accent: Rgba) -> Self {
        let pack = |c: Rgba| [c.r, c.g, c.b, c.a].iter().fold(0u32, |n, v| (n << 8) | (v.clamp(0., 1.) * 255.).round() as u32);
        let shade = |c: Rgba, k: f32| pack(Rgba { a: 1., ..anim::mix(c, rgba(0x000000FF), k) });
        let light = anim::mix(accent, rgba(0xFFFFFFFF), 0.35);
        Palette { accent: pack(Rgba { a: 1., ..accent }), gradient: (pack(Rgba { a: 1., ..light }), shade(accent, 0.3)), fill: (shade(accent, 0.3), shade(accent, 0.44)), on_accent: 0xFFFFFFFF, spectrum: None }
    }
}

/// Claude: bright coral-orange accent (amber to coral); button fill burnt orange to red-orange.
pub(crate) const CLAUDE_PALETTE: Palette = Palette { accent: ACCENT, gradient: (0xFFC27AFF, 0xFF6E55FF), fill: (0xCC4A08FF, 0xDC3309FF), on_accent: 0xFFFFFFFF, spectrum: None };
/// Codex: bright periwinkle accent (cyan to violet, its mascot's color); button fill blue to violet.
pub(crate) const CODEX_PALETTE: Palette = Palette { accent: 0x8FA7FFFF, gradient: (0x9BE7FFFF, 0x8C7BFFFF), fill: (0x3B6CF5FF, 0x6A4CF0FF), on_accent: 0xFFFFFFFF, spectrum: None };
/// Gemini: Google's blue, red, yellow, and green. Single-color parts are Google blue, two-color ones blue to green.
pub(crate) const GEMINI_PALETTE: Palette = Palette {
    accent: 0x62A4FFFF,
    gradient: (0x4C94FFFF, 0x4CCB74FF),
    fill: (0x1A66E0FF, 0x1557C0FF),
    on_accent: 0xFFFFFFFF,
    spectrum: Some(Spectrum { bright: [0x4C94FFFF, 0xFF5E50FF, 0xFFCB2EFF, 0x4CCB74FF], fill: [0x1A73E8FF, 0xD93025FF, 0xE37400FF, 0x1E8E3EFF] }),
};

/// WCAG relative luminance.
fn luminance(c: Rgba) -> f32 {
    let ch = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}
/// WCAG contrast ratio of two colors.
pub(crate) fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

fn transcript_selection_style(theme: &theme::Theme) -> gpui::HighlightStyle {
    let background = Rgba { a: 1., ..rgba(theme.color("editor.selectionBackground")) };
    let mut foreground = Rgba { a: 1., ..rgba(theme.color("editor.foreground")) };
    if contrast(foreground, background) < 4.5 {
        let white = rgba(0xFFFFFFFF);
        let black = rgba(0x000000FF);
        foreground = if contrast(white, background) >= contrast(black, background) { white } else { black };
    }
    gpui::HighlightStyle { color: Some(foreground.into()), background_color: Some(background.into()), ..Default::default() }
}

/// Override the color over the selected range after the other highlights are merged, while keeping
/// the font style. `combine_highlights` does not guarantee the order of overlapping styles.
fn apply_transcript_selection(
    highlights: impl Iterator<Item = (Range<usize>, gpui::HighlightStyle)>,
    selection: Range<usize>,
    style: gpui::HighlightStyle,
) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
    let mut result = Vec::new();
    let mut cursor = selection.start;
    for (range, original) in highlights {
        let overlap = range.start.max(selection.start)..range.end.min(selection.end);
        let gap_end = range.start.min(selection.end);
        if cursor < gap_end {
            result.push((cursor..gap_end, style));
            cursor = gap_end;
        }
        if overlap.is_empty() {
            result.push((range, original));
            continue;
        }
        if range.start < overlap.start {
            result.push((range.start..overlap.start, original));
        }
        cursor = overlap.end;
        result.push((overlap, original.highlight(style)));
        if cursor < range.end {
            result.push((cursor..range.end, original));
        }
    }
    if cursor < selection.end {
        result.push((cursor..selection.end, style));
    }
    result
}
/// Primary button background (first end of the fill); its text is `on_accent`.
pub(crate) fn strong_accent(p: Palette) -> Rgba {
    rgba(p.fill.0)
}
/// Second end of the button fill gradient.
fn deep_accent(p: Palette) -> Rgba {
    rgba(p.fill.1)
}

/// Decorative gradient with alpha `a` (1 = full, small = faint background); `angle` in degrees, CSS style.
pub(crate) fn accent_gradient(p: Palette, angle: f32, a: f32) -> gpui::Background {
    let stop = |c: u32, at| gpui::linear_color_stop(Rgba { a, ..rgba(c) }, at);
    gpui::linear_gradient(angle, stop(p.gradient.0, 0.), stop(p.gradient.1, 1.))
}

/// `d` filled with the accent gradient from left to right, for bars (fully rounded).
pub(crate) fn accent_bar(d: Div, p: Palette) -> Div {
    let Some(s) = p.spectrum else { return d.bg(accent_gradient(p, 90., 1.)) };
    d.flex().children(spectrum_parts(s.bright))
}

/// Look of a main button for a palette with several colors, under the label of a `relative()` pill: a ring through all of
/// them around `inside` (text on the bright colors themselves would be hard to read). `None` = use `button_gradient`.
pub(crate) fn button_ring(p: Palette, inside: Rgba) -> Option<Div> {
    let layer = || div().absolute().rounded_full();
    let ring = layer().top_0().bottom_0().left_0().right_0().flex().children(spectrum_parts(p.spectrum?.bright));
    Some(ring.child(layer().top(px(2.)).bottom(px(2.)).left(px(2.)).right(px(2.)).bg(inside)))
}

/// Gradients only have two stops: one part between each pair of colors. The ends are rounded here because a rounded
/// parent does not clip its children.
fn spectrum_parts(colors: [u32; 4]) -> impl Iterator<Item = Div> {
    (0..3).map(move |i| {
        let stop = |c: u32, at| gpui::linear_color_stop(rgba(c), at);
        let part = div().h_full().flex_1().bg(gpui::linear_gradient(90., stop(colors[i], 0.), stop(colors[i + 1], 1.)));
        part.when(i == 0, |d| d.rounded_l_full()).when(i == 2, |d| d.rounded_r_full())
    })
}

/// A color that drifts slowly along the accent gradient (amber → orange → brick red → back);
/// `t` 0..1 is one full cycle.
fn flow_color(p: Palette, t: f32) -> Rgba {
    if let Some(s) = p.spectrum {
        return s.at(t);
    }
    let stops = [rgba(p.gradient.0), rgba(p.accent), rgba(p.gradient.1), rgba(p.accent)];
    let x = t.rem_euclid(1.) * stops.len() as f32;
    let i = x.floor() as usize % stops.len();
    anim::mix(stops[i], stops[(i + 1) % stops.len()], x.fract())
}

/// Accented border style at phase `t` (0..1 one color cycle); `strength` 0..1 = how
/// bright (dim for decoration, full for things that need attention).
fn border_style(p: Palette, d: Div, t: f32, strength: f32) -> Div {
    let color = flow_color(p, t);
    let pulse = 0.5 + 0.5 * (t * std::f32::consts::TAU * 2.).sin();
    let glow: gpui::Hsla = color.into();
    d.border_color(Rgba { a: 0.35 + 0.65 * strength, ..color }).shadow(vec![gpui::BoxShadow {
        color: glow.opacity((0.12 + 0.14 * pulse) * strength),
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(8. + 6. * pulse),
        spread_radius: px(0.),
        inset: false,
    }])
}

/// Border layer stacked over the parent element's border (`relative()`); does not capture the mouse.
fn border_overlay(radius: f32) -> Div {
    div().absolute().top(px(-1.)).left(px(-1.)).right(px(-1.)).bottom(px(-1.)).rounded(px(radius)).border_1()
}

/// Border whose color flows at a constant speed (cards waiting for an answer).
fn flowing_border(p: Palette, id: impl Into<gpui::ElementId>, radius: f32, strength: f32, reduce: bool) -> impl IntoElement {
    border_overlay(radius).with_animation(id, anim::looped(Duration::from_millis(4200)), move |d, t| {
        border_style(p, d, if reduce { 0.25 } else { t }, strength)
    })
}

/// Ember heat on the composer border (0..1): out without focus, glowing slowly when focused/working,
/// hottest while typing.
const EMBER_IDLE: f32 = 0.55;

/// The user is in the composer: the input is focused and its window is active. Input focus stays recorded
/// when the user switches to another app, so without the active window condition the ember edge and mascot
/// keep animating (±20% CPU) in a window nobody is looking at.
fn attended(input_focused: bool, window_active: bool) -> bool {
    input_focused && window_active
}

fn composer_border_speed(focused: bool, busy: bool, typing: bool) -> f32 {
    match (typing, focused || busy) {
        (true, _) => 1.,
        (false, true) => EMBER_IDLE,
        (false, false) => 0.,
    }
}


/// Ember brightness (0..1) at point `s` px along the perimeter at time `time`: a few slow waves
/// shifting in opposite directions, so hot spots flare up and die in place without visibly rotating.
fn ember_heat(s: f32, time: f32) -> f32 {
    let wave = 0.5 * (s * 0.021 + time * 0.7).sin() + 0.3 * (s * 0.047 - time * 1.1 + 2.).sin() + 0.2 * (s * 0.093 + time * 1.9 + 4.).sin();
    (0.5 + 0.5 * wave).clamp(0., 1.)
}

/// Point on the perimeter of a rounded rectangle `w`×`h` (radius `r`) at `s` px clockwise from
/// the left end of the top side; `s` outside 0..perimeter wraps around.
fn rounded_rect_point(w: f32, h: f32, r: f32, s: f32) -> (f32, f32) {
    use std::f32::consts::FRAC_PI_2;
    let (sw, sh, arc) = ((w - 2. * r).max(0.), (h - 2. * r).max(0.), FRAC_PI_2 * r);
    let mut s = s.rem_euclid(2. * (sw + sh) + 4. * arc);
    // Straight sides then corners, in order: top, top-right, right, bottom-right, bottom, ...
    let corners = [(w - r, r), (w - r, h - r), (r, h - r), (r, r)];
    let edges = [((r, 0.), (1., 0.), sw), ((w, r), (0., 1.), sh), ((w - r, h), (-1., 0.), sw), ((0., h - r), (0., -1.), sh)];
    for i in 0..4 {
        let ((x, y), (dx, dy), len) = edges[i];
        if s <= len {
            return (x + dx * s, y + dy * s);
        }
        s -= len;
        if s <= arc {
            let a = -FRAC_PI_2 + i as f32 * FRAC_PI_2 + s / r.max(0.001);
            return (corners[i].0 + r * a.cos(), corners[i].1 + r * a.sin());
        }
        s -= arc;
    }
    (r, 0.)
}

/// Sizes of an [`ember_ring`]: line thickness, and the glow at the hottest points (opacity, blur).
#[derive(Clone, Copy)]
struct Ember {
    line: f32,
    glow_alpha: f32,
    glow_blur: f32,
}

const COMPOSER_EMBER: Ember = Ember { line: 2., glow_alpha: 0.75, glow_blur: 5. };
/// Popup: a hairline with a wider glow.
const POPUP_EMBER: Ember = Ember { line: 1., glow_alpha: 0.9, glow_blur: 7. };

/// Glowing ember border of the parent element (`relative()`, radius `radius`): each perimeter point lights up
/// according to `ember_heat` with a soft glow at the hottest points. `heat` 0..1 = heat (0 = at rest: an even warm
/// line without hot spots, used when the composer is not focused).
///
/// GPUI rounds quads to whole pixels, so a line built from many small quads shows steps and beads. The line is
/// therefore one rounded border, painted once per slice of [`ring_slices`] in that slice's color and clipped to it:
/// the shape is always the same smooth ring, only the color changes along it.
fn ember_ring(p: Palette, radius: f32, time: f32, heat: f32, e: Ember) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let r = radius.min(w / 2.).min(h / 2.);
            let perimeter = 2. * (w + h - 4. * r) + std::f32::consts::TAU * r;
            let hot = anim::mix(rgba(p.gradient.0), rgba(0xFFFFFFFF), 0.55);
            // How alive the ember is: 0 = at rest (even, still), 1 = fully glowing when focused.
            let k = (heat / EMBER_IDLE).min(1.);
            // Overall breathing, slow; only while alive.
            let level = 1. - 0.15 * k * (0.5 + 0.5 * (time * 1.3).sin());
            // Perimeter point `s`: color and brightness `n`.
            let sample = |s: f32| {
                let n = 0.4 + (ember_heat(s, time) - 0.4) * k;
                let color = if let Some(spectrum) = p.spectrum {
                    // The colors travel slowly around the border; hot spots only get lighter.
                    anim::mix(spectrum.at(s / perimeter - time * 0.04), rgba(0xFFFFFFFF), 0.45 * ((n - 0.6) / 0.4).max(0.))
                } else if n < 0.6 { anim::mix(rgba(p.gradient.1), rgba(p.accent), n / 0.6) } else { anim::mix(rgba(p.accent), hot, (n - 0.6) / 0.4) };
                (color, n)
            };
            // Glow: blurred spots closer together than their blur, so they melt into one band.
            let mut s = 0.;
            while s < perimeter {
                let (c, n) = sample(s);
                let glow = ((n - 0.5) / 0.5).max(0.) * k;
                if glow > 0.02 {
                    let (x, y) = rounded_rect_point(w, h, r, s);
                    let (center, half) = (bounds.origin + gpui::point(px(x), px(y)), px(EMBER_GLOW_STEP / 2.));
                    let spot = gpui::Bounds::from_corners(center - gpui::point(half, half), center + gpui::point(half, half));
                    let color = Rgba { a: e.glow_alpha * glow * level, ..c };
                    window.paint_drop_shadows(spot, gpui::Corners::default(), &[gpui::BoxShadow { color: color.into(), offset: gpui::point(px(0.), px(0.)), blur_radius: px(e.glow_blur), spread_radius: px(0.), inset: false }]);
                }
                s += EMBER_GLOW_STEP;
            }
            // GPUI rounds clip rectangles outward, which would paint a pixel at every seam twice (visible as dots):
            // round the edges here, then stay a quarter pixel inside so that they round back to the same pixel.
            let scale = window.scale_factor();
            let edge = |v: gpui::Pixels, inward: f32| px(((f32::from(v) * scale).round() + inward) / scale);
            for (x, y, sw, sh, s) in ring_slices(w, h, r, e.line) {
                let (c, n) = sample(s);
                let (from, to) = (bounds.origin + gpui::point(px(x), px(y)), bounds.origin + gpui::point(px(x + sw), px(y + sh)));
                let slice = gpui::Bounds::from_corners(gpui::point(edge(from.x, 0.25), edge(from.y, 0.25)), gpui::point(edge(to.x, -0.25), edge(to.y, -0.25)));
                let color = Rgba { a: (0.3 + 0.7 * n) * level, ..c };
                window.with_content_mask(Some(gpui::ContentMask { bounds: slice }), |window| {
                    window.paint_quad(gpui::quad(bounds, px(r), gpui::transparent_black(), px(e.line), color, gpui::BorderStyle::Solid));
                });
            }
        },
    )
    .absolute()
    .top(px(-1.))
    .left(px(-1.))
    .right(px(-1.))
    .bottom(px(-1.))
}

/// Length of one color along the straight sides of the ember border, and the cell size in its corners (px).
const EMBER_SLICE: f32 = 4.;
const EMBER_CORNER_SLICE: f32 = 2.;
/// Size of a glow spot of the ember border and the distance to the next one (px).
const EMBER_GLOW_STEP: f32 = 6.;

/// Rectangles `(x, y, width, height, s)` that together cover the border (thickness `line`) of a rounded rectangle
/// `w`×`h` without overlapping; `s` = the perimeter position (as in [`rounded_rect_point`]) at the middle of each.
fn ring_slices(w: f32, h: f32, r: f32, line: f32) -> Vec<(f32, f32, f32, f32, f32)> {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    let (sw, sh, arc) = ((w - 2. * r).max(0.), (h - 2. * r).max(0.), FRAC_PI_2 * r);
    // One extra pixel for the antialiased inner edge.
    let deep = line + 1.;
    let mut out = Vec::new();
    let steps = |len: f32, step: f32| (0..(len / step).ceil() as usize).map(move |i| (i as f32 * step, step.min(len - i as f32 * step)));
    for (a, len) in steps(sw, EMBER_SLICE) {
        let mid = a + len / 2.;
        out.push((r + a, 0., len, deep, mid));
        out.push((r + a, h - deep, len, deep, 2. * sw + sh + 2. * arc - mid));
    }
    for (a, len) in steps(sh, EMBER_SLICE) {
        let mid = a + len / 2.;
        out.push((w - deep, r + a, deep, len, sw + arc + mid));
        out.push((0., r + a, deep, len, 2. * (sw + sh) + 3. * arc - mid));
    }
    // Corners: the cells of each `r`×`r` square that the arc passes through. (center, square, perimeter start, start angle)
    let corners = [((w - r, r), (w - r, 0.), sw, -FRAC_PI_2), ((w - r, h - r), (w - r, h - r), sw + sh + arc, 0.), ((r, h - r), (0., h - r), 2. * sw + sh + 2. * arc, FRAC_PI_2), ((r, r), (0., 0.), 2. * (sw + sh) + 3. * arc, PI)];
    for ((cx, cy), (x0, y0), start, from) in corners {
        for (dx, cw) in steps(r, EMBER_CORNER_SLICE) {
            for (dy, ch) in steps(r, EMBER_CORNER_SLICE) {
                let (x, y) = (x0 + dx + cw / 2. - cx, y0 + dy + ch / 2. - cy);
                let distance = x.hypot(y);
                if distance > r - deep - EMBER_CORNER_SLICE && distance < r + EMBER_CORNER_SLICE {
                    let angle = (y.atan2(x) - from).rem_euclid(TAU);
                    out.push((x0 + dx, y0 + dy, cw, ch, start + angle * r));
                }
            }
        }
    }
    out
}

/// Y point (0..1 of the height) of the model-switch divider wave at `x` px at time `time` seconds;
/// its crests flow to the right.
fn wave_y(x: f32, time: f32) -> f32 {
    0.5 + 0.35 * (x * 0.35 - time * 4.).sin()
}

/// Orange wave line beside the model-switch label, fading towards `towards_right`
/// (`false` = left side, fading to the left). The animation only runs while the line is visible in the
/// scroll area: the next tick (every [`anim::LOOP_STEP`]) is requested from paint, so when off screen
/// (or the panel is closed) there are no extra frames.
fn model_wave(p: Palette, towards_right: bool, reduce: bool) -> impl IntoElement {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let visible = window.content_mask().bounds.intersects(&bounds);
            if !visible {
                return;
            }
            let time = if reduce { 0. } else { START.get_or_init(Instant::now).elapsed().as_secs_f32() };
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            // A few segments with different alpha: fading towards the outer end.
            const SEGMENTS: usize = 12;
            for seg in 0..SEGMENTS {
                let (a, b) = (w * seg as f32 / SEGMENTS as f32, w * (seg + 1) as f32 / SEGMENTS as f32);
                let outer = if towards_right { 1. - b / w } else { a / w };
                let mut path = gpui::PathBuilder::stroke(px(1.3));
                let mut x = a;
                path.move_to(gpui::point(bounds.origin.x + px(x), bounds.origin.y + px(h * wave_y(x, time))));
                while x < b {
                    x = (x + 1.5).min(b);
                    path.line_to(gpui::point(bounds.origin.x + px(x), bounds.origin.y + px(h * wave_y(x, time))));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, Rgba { a: 0.25 + 0.75 * outer.clamp(0., 1.).sqrt(), ..rgba(p.accent) });
                }
            }
            // Not every vsync: this line lives in the transcript, which is rebuilt on every wake.
            if !reduce {
                let view = window.current_view();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(anim::LOOP_STEP).await;
                        cx.update(|_, cx| cx.notify(view)).ok();
                    })
                    .detach();
            }
        },
    )
    .flex_1()
    .h(px(8.))
}

/// Popup border heat (picker, completion) once lit: faintly warm, far below the composer.
const POPUP_HEAT: f32 = 0.4;
/// How long the popup border takes to light from cold to fully hot.
const POPUP_IGNITE: f32 = 0.45;

/// Glowing border for a popup that is showing (picker, completion): lights up from a cold line
/// when opened (`opened`), then glows calmly. Its parent is `relative()` with radius `radius`.
/// The owner redraws via [`anim::Ticker`] while it is showing (not every vsync); with
/// reduce motion only a still warm line remains. Its color comes from the theme's `accent` (`focusBorder`).
pub(crate) fn ember_border(accent: Rgba, radius: f32, opened: std::time::Instant, reduce: bool) -> impl IntoElement {
    let p = Palette::from_accent(accent);
    if reduce {
        return ember_ring(p, radius, 0., 0., POPUP_EMBER);
    }
    let t = opened.elapsed().as_secs_f32();
    let heat = POPUP_HEAT * anim::ease_out_cubic(t / POPUP_IGNITE);
    ember_ring(p, radius, t * (0.4 + 1.6 * POPUP_HEAT), heat, POPUP_EMBER)
}

/// Background of a button labeled in `on_accent`: its whole gradient has AA contrast with that text.
pub(crate) fn button_gradient(p: Palette) -> gpui::Background {
    gpui::linear_gradient(135., gpui::linear_color_stop(strong_accent(p), 0.), gpui::linear_color_stop(deep_accent(p), 1.))
}
/// Output/diff lines shown before truncation.
const MAX_LINES: usize = 40;
/// Spacing between chat entries; the timeline line crosses it.
const ENTRY_GAP: f32 = 20.;
/// Center of the timeline dot from the top of the entry: aligned with the first text line or the tool header.
const TIMELINE_DOT_Y: f32 = 10.5;

/// Agent answer entry shown on the timeline (dot + line), like the VS Code extension.
fn on_timeline(entry: &Entry) -> bool {
    matches!(entry, Entry::Text { .. } | Entry::Thinking(_) | Entry::Tool(_) | Entry::Error(_))
}

/// Timeline entry state: determines the color of the dot, the line, and its motion.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    Text,
    Thinking,
    Running,
    Waiting,
    Done,
    Failed,
}

fn entry_status(entry: &Entry) -> Status {
    match entry {
        Entry::Tool(t) => match (&t.result, t.waiting()) {
            (_, true) => Status::Waiting,
            (Some((_, true)), _) => Status::Failed,
            (Some(_), _) => Status::Done,
            (None, false) => Status::Running,
        },
        Entry::Error(_) => Status::Failed,
        Entry::Thinking(_) => Status::Thinking,
        _ => Status::Text,
    }
}

/// Add streamed answer text: to the last entry if it is an answer still `open`, otherwise as a new
/// entry. Returns the entry's index; its `blocks` are stale until parsed again.
/// Values computed from a (language, text) pair, kept while they are in use: when `FULL`, what was
/// not asked for since the last time it filled up is dropped (a streaming code block adds a value per
/// chunk; the blocks on screen are asked for every frame and stay).
// ponytail: keyed by a 64-bit hash plus the length instead of the text itself (a copy of every code
// block per frame); two texts with the same key would share colors.
struct Recent<V> {
    new: HashMap<(u64, usize), V>,
    old: HashMap<(u64, usize), V>,
}

impl<V> Default for Recent<V> {
    fn default() -> Self {
        Self { new: HashMap::new(), old: HashMap::new() }
    }
}

impl<V> Recent<V> {
    const FULL: usize = 256;

    fn get(&mut self, lang: &str, text: &str, compute: impl FnOnce() -> V) -> &V {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (lang, text).hash(&mut hasher);
        let key = (hasher.finish(), text.len());
        if !self.new.contains_key(&key) {
            if self.new.len() >= Self::FULL {
                self.old = std::mem::take(&mut self.new);
            }
            let value = self.old.remove(&key).unwrap_or_else(compute);
            self.new.insert(key, value);
        }
        &self.new[&key]
    }

    fn clear(&mut self) {
        (self.new, self.old) = (HashMap::new(), HashMap::new());
    }
}

fn push_text(entries: &mut Vec<Entry>, open: bool, text: String) -> usize {
    match entries.last_mut().filter(|_| open) {
        Some(Entry::Text { text: t, .. }) => t.push_str(&text),
        _ => entries.push(Entry::Text { text, blocks: Vec::new() }),
    }
    entries.len() - 1
}

/// GitHub-style diffstat boxes (5 boxes): (green, red), the rest neutral. Small changes fill
/// as many as their lines; additions and deletions that are both present each get at least one.
fn diffstat_blocks(added: usize, removed: usize) -> (usize, usize) {
    let total = added + removed;
    if total == 0 {
        return (0, 0);
    }
    let shown = total.min(5);
    let mut green = ((shown * added) as f32 / total as f32).round() as usize;
    if added > 0 && green == 0 {
        green = 1;
    }
    if removed > 0 && green == shown {
        green = shown - 1;
    }
    (green, shown - green)
}

/// Small icon in front of a tool header that does not point to a file.
fn tool_glyph(name: &str) -> Icon {
    match name {
        n if is_shell(n) => Icon::Terminal,
        "Grep" | "Glob" | "WebSearch" | "ToolSearch" => Icon::Search,
        "Read" | "NotebookRead" => Icon::FileText,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "Delete" | "Patch" => Icon::FileCode,
        "WebFetch" => Icon::Preview,
        "Task" | "Agent" => Icon::Sparkle,
        "Workflow" | "ListAgents" => Icon::ListTree,
        "Wait" => Icon::Clock,
        "TodoWrite" => Icon::ListFlat,
        "ExitPlanMode" => Icon::Lightbulb,
        "AskUserQuestion" => Icon::Info,
        n if n.starts_with("mcp__") => Icon::Extensions,
        _ => Icon::Zap,
    }
}
/// Maximum height of the input box (lines); the rest scrolls.
const MAX_INPUT_LINES: usize = 8;
/// Height above the composer where dragged files already count as dropped on it (px).
const DROP_REACH: f32 = 72.;
/// The same while the composer is shown as a drop target from the start of the drag ([`DragOver::external`]): just
/// around that card.
pub(crate) const DROP_REACH_SHOWN: f32 = 36.;
/// How far the drop target card rises out of the composer (px).
const DROP_RISE: f32 = 24.;

/// Files are being dragged somewhere over the window while this chat is on screen.
#[derive(Clone, Copy, PartialEq)]
struct DragOver {
    /// Close enough to the composer to join the conversation.
    near: bool,
    /// From outside Tubruk. Then the composer shows that it is a target right away; files moved around in the
    /// explorer mostly stay there, so for those only once they are near.
    external: bool,
    /// Top edge of the composer in the window.
    top: gpui::Pixels,
}
/// File suggestion in the @-mention popup and session in the history list.
const MAX_MENTIONS: usize = 8;
const MAX_HISTORY: usize = 12;

/// Suggestion popup that follows typing: `@file` or `/command` at the start of the input.
#[derive(Clone)]
struct Mention {
    /// Char position of `@`/`/` in the input.
    start: usize,
    matches: Vec<Pick>,
    selected: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Pick {
    /// Project-relative path (using `/`).
    File(String),
    Action(Action),
    Command(SlashCommand),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Attach,
    Mention,
    Clear,
    NewSession,
    Model,
    History,
    Rewind,
    Export,
    Copy,
    /// Codex: review uncommitted changes.
    Review,
    /// Codex: compact the conversation.
    Compact,
    Thinking,
    /// Codex: "Fast" service tier.
    Fast,
    Instructions,
    Permissions,
    Hooks,
    Plugins,
    Config,
    Login,
    Logout,
}

/// Choice popup above the input box opened via a chip.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Mode,
    Model,
    History,
    /// The `+` menu: attach or mention a file.
    Add,
}

/// Dialog or management page currently leaving (closing animation).
enum Overlay {
    Dialog(Dialog),
    Page(Page),
    Tasks(TaskPanel),
}

/// Image viewed full-size along with its original size (pixels; `None` if the format is unknown).
struct Preview {
    image: Arc<Image>,
    size: Option<(u32, u32)>,
}

enum Entry {
    /// User text, attached files (`@path` in front of the sent message), context label sent
    /// along (`main.rs:3-5`), pasted images, and the message's uuid in the CLI (rewind point; arrives
    /// via the message echo after sending).
    User { text: String, files: Vec<String>, context: Option<String>, images: Vec<Arc<Image>>, uuid: Option<String> },
    /// Small note from the editor (e.g. rewind result).
    Notice(String),
    /// The model switched to this model: a flowing orange wave line.
    ModelSwitch(String),
    /// Agent answer; `blocks` = markdown parse result of `text`, updated after each burst of deltas
    /// (`AgentView::parse_pending`).
    Text { text: String, blocks: Vec<Md> },
    Thinking(String),
    Tool(Box<Tool>),
    Error(String),
}

struct Tool {
    id: String,
    name: String,
    input: Value,
    /// Result content and whether it is an error.
    result: Option<(String, bool)>,
    /// Unanswered permission request.
    permission: Option<PermissionRequest>,
    open: bool,
    /// Opened/closed by the user: not auto-closed when a new card appears.
    touched: bool,
    /// `AskUserQuestion`: index of the selected option per question; the index after the last option =
    /// "Other" with free text in `other` (created when first selected).
    picked: Vec<Vec<usize>>,
    other: Vec<Option<Entity<EditorView>>>,
    /// `AskUserQuestion`: the question currently showing; questions are answered one at a time.
    step: usize,
    /// `ExitPlanMode`: its plan; subagent: its final report; already parsed as markdown.
    plan: Vec<Md>,
    /// Tools called by this tool's subagent (`Agent`/`Task`).
    children: Vec<Tool>,
    /// File content before Edit/Write ran (from the CLI), for the diff.
    original: Option<String>,
    /// Output streaming while the tool runs (Codex shell command), replaced by its final result.
    live: String,
    /// Diff of the Edit/Write card, computed once per tool state (`diff_key`).
    diff: RefCell<Option<(u8, Rc<EditDiff>)>>,
}

impl Tool {
    fn new(id: String, name: String, input: Value, permission: Option<PermissionRequest>) -> Self {
        let questions = input["questions"].as_array().map_or(0, Vec::len);
        let plan = match name.as_str() {
            "ExitPlanMode" => markdown::parse(input["plan"].as_str().unwrap_or_default()),
            _ => Vec::new(),
        };
        // Diffs and shell commands are visible immediately like in the extension; other tools are opened manually.
        let open = matches!(name.as_str(), "Edit" | "MultiEdit" | "Write" | "Patch") || is_shell(&name);
        Self { id, name, input, result: None, permission, open, touched: false, picked: vec![Vec::new(); questions], other: vec![None; questions], step: 0, plan, children: Vec::new(), original: None, live: String::new(), diff: RefCell::default() }
    }

    fn finish(&mut self, content: String, is_error: bool, original: Option<String>) {
        if is_agent(&self.name) && !is_error && !content.trim().is_empty() {
            self.plan = markdown::parse(&content);
        }
        self.result = Some((content, is_error));
        self.original = original;
    }

    /// Edit/MultiEdit/Write diff for the chat card. Real line numbers if the file content is known:
    /// the original content from the CLI (already ran) or the current file content (not run yet); otherwise only
    /// the edit text snippets without numbers.
    fn edit_diff(&self) -> Option<Rc<EditDiff>> {
        if !matches!(self.name.as_str(), "Edit" | "MultiEdit" | "Write") {
            return None;
        }
        let key = self.original.is_some() as u8 | (self.result.is_some() as u8) << 1 | (self.permission.is_some() as u8) << 2;
        if let Some((k, diff)) = &*self.diff.borrow()
            && *k == key
        {
            return Some(diff.clone());
        }
        // The current file is only read before the tool runs; afterwards its content has already changed.
        let current = || self.result.is_none().then(|| std::fs::read_to_string(self.input["file_path"].as_str()?).ok()).flatten();
        let diff = match diff_texts(&self.name, &self.input, self.original.as_deref(), current) {
            Some((before, after)) => EditDiff::new(&before, &after, true, MAX_LINES),
            None => {
                let pair = |e: &Value| EditDiff::new(e["old_string"].as_str().unwrap_or_default(), e["new_string"].as_str().unwrap_or_default(), false, MAX_LINES);
                match self.name.as_str() {
                    "MultiEdit" => EditDiff::concat(self.input["edits"].as_array()?.iter().map(pair), MAX_LINES),
                    _ => pair(&self.input),
                }
            }
        };
        let diff = Rc::new(diff);
        *self.diff.borrow_mut() = Some((key, diff.clone()));
        Some(diff)
    }

    fn find(&self, id: &str) -> Option<&Tool> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().rev().find_map(|c| c.find(id))
    }

    /// `AskUserQuestion` waiting for an answer in this tool or its subagent; its card is shown
    /// in place of the composer.
    fn asking(&self) -> Option<&Tool> {
        if self.name == "AskUserQuestion" && self.permission.is_some() {
            return Some(self);
        }
        self.children.iter().find_map(Tool::asking)
    }

    /// This tool or a subagent tool below it with id `id`.
    fn find_mut(&mut self, id: &str) -> Option<&mut Tool> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter_mut().rev().find_map(|c| c.find_mut(id))
    }

    /// A file change that can be opened as a diff: an Edit/Write waiting for permission, or one that
    /// succeeded and whose original content the CLI sent.
    fn has_diff(&self) -> bool {
        matches!(self.name.as_str(), "Edit" | "MultiEdit" | "Write")
            && (self.permission.is_some() || (self.original.is_some() && self.result.as_ref().is_some_and(|(_, error)| !error)))
    }

    /// There is still a permission waiting for an answer in this tool or its subagent.
    fn waiting(&self) -> bool {
        self.permission.is_some() || self.children.iter().any(Tool::waiting)
    }
}

/// Content of the composer slot. When its content changes (composer ↔ question card) the old one leaves first
/// (`leaving`), then the new one enters with an animation whose id uses `generation`.
#[derive(Default)]
struct Dock {
    /// Id of the `AskUserQuestion` shown; `None` = composer.
    shown: Option<String>,
    leaving: Option<anim::Closing<Option<String>>>,
    generation: usize,
}

/// File and editor selection sent along with the message, like the VS Code extension.
#[derive(Debug, PartialEq)]
struct IdeContext {
    path: PathBuf,
    /// Start and end lines (1-based) with the selected text.
    selection: Option<(usize, usize, String)>,
}

impl IdeContext {
    /// Text block for the CLI, in the same format as the VS Code extension.
    fn block(&self) -> String {
        let path = self.path.display();
        match &self.selection {
            Some((start, end, text)) => format!(
                "<ide_selection>The user selected the lines {start} to {end} from {path}:\n{text}\n\nThis may or may not be related to the current task.</ide_selection>"
            ),
            None => format!(
                "<ide_opened_file>The user opened the file {path} in the IDE. This may or may not be related to the current task.</ide_opened_file>"
            ),
        }
    }

    /// Short label: `main.rs`, `main.rs:3`, `main.rs:3-5`.
    fn label(&self) -> String {
        let name = self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into());
        match self.selection {
            Some((start, end, _)) if start == end => format!("{name}:{start}"),
            Some((start, end, _)) => format!("{name}:{start}-{end}"),
            None => name,
        }
    }
}

/// Ask the workspace to open a diff tab for a file change from an Edit/Write tool.
pub(crate) struct OpenDiff {
    /// Tool id; a tab already open for the same tool is just activated.
    pub(crate) key: String,
    pub(crate) path: PathBuf,
    pub(crate) before: String,
    pub(crate) after: String,
    /// Right side label.
    pub(crate) label: &'static str,
    /// The edit is still waiting for permission: the diff tab offers Accept/Reject buttons and closes itself
    /// once the permission is answered.
    pub(crate) pending: bool,
}

/// Ask the workspace to open a file from a link in the chat; `line`/`column` are 1-based.
pub(crate) struct OpenFile {
    pub(crate) path: PathBuf,
    pub(crate) line: Option<usize>,
    pub(crate) column: Option<usize>,
}

/// Ask the workspace to open a new chat tab for the same agent.
pub(crate) struct NewSession;

/// Ask the workspace to open the Settings dialog filtered to the `claudeCode.*` settings ("General
/// config" in the VS Code extension).
pub(crate) struct OpenClaudeSettings;

/// Resume in the bar of a previewed session (see [`AgentView::preview_session`]).
pub(crate) struct ResumePreview(pub(crate) SessionInfo);

/// Ask the workspace to run this shell line in a new terminal.
pub(crate) struct RunInTerminal(pub(crate) String);

/// Ask the user whether the project folder is trusted.
pub(crate) struct AskTrust;

/// The agent account changed (Codex login/logout, or its CLI was just installed): the sessions side bar rereads the
/// account and its quota.
pub(crate) struct AccountChanged;

impl EventEmitter<OpenDiff> for AgentView {}
impl EventEmitter<ToolCall> for AgentView {}
impl EventEmitter<OpenFile> for AgentView {}
impl EventEmitter<NewSession> for AgentView {}
impl EventEmitter<OpenClaudeSettings> for AgentView {}
impl EventEmitter<AccountChanged> for AgentView {}
impl EventEmitter<ResumePreview> for AgentView {}
impl EventEmitter<RunInTerminal> for AgentView {}
impl EventEmitter<AskTrust> for AgentView {}
impl EventEmitter<CliUpdateEvent> for AgentView {}

pub(crate) struct AgentView {
    /// Claude Code or Codex; fixed for the tab's lifetime.
    agent: Agent,
    input: Entity<EditorView>,
    /// Last active editor in the workspace: source of the file/selection context.
    context_editor: Option<WeakEntity<EditorView>>,
    _context_watch: Option<Subscription>,
    /// File and selection of the context editor whose chip was last drawn.
    context_key: Option<(Option<std::path::PathBuf>, std::ops::Range<usize>)>,
    /// The user turned off the context via the chip in the composer.
    share_context: bool,
    /// Images pasted into the composer, sent with the next message.
    images: Vec<Arc<Image>>,
    /// Attached files (project-relative path, `/`) shown as cards in the composer and
    /// sent as `@path` in front of the next message.
    attached: Vec<String>,
    /// Image currently viewed full-size (thumbnail click).
    preview: Option<Preview>,
    /// Size of the image area in the full view on the last frame (filled by `canvas` during layout),
    /// to compute a frame that fits the image.
    preview_area: std::rc::Rc<std::cell::Cell<gpui::Size<gpui::Pixels>>>,
    /// Content of the just-closed popup/dialog, drawn briefly while leaving.
    closing_overlay: Option<anim::Closing<Overlay>>,
    closing_menu: Option<anim::Closing<Menu>>,
    closing_mention: Option<anim::Closing<Mention>>,
    closing_preview: Option<anim::Closing<Preview>>,
    /// Popup on the previous frame, to recognize one that just closed.
    prev_menu: Option<Menu>,
    prev_mention: Option<Mention>,
    /// For creating a new input (the "Other" field in the question card).
    settings: Settings,
    /// Incremented each time the CLI is restarted; events from the old process are ignored.
    generation: u64,
    /// Saved sessions for the start screen.
    history: Vec<SessionInfo>,
    /// Project files for @-mention, reloaded each time the popup opens.
    files: Vec<String>,
    mention: Option<Mention>,
    mention_scroll: ScrollHandle,
    /// Position of the `@` whose popup was closed with Esc (not reopened for that `@`).
    mention_dismissed: Option<usize>,
    menu: Option<Menu>,
    /// Models from the `initialize` answer.
    models: Vec<ModelInfo>,
    /// `value` of the model chosen by the user; reused when the CLI is restarted.
    model_choice: Option<String>,
    /// Slash commands from the `initialize` answer.
    commands: Vec<SlashCommand>,
    /// Effort used by the CLI (`get_settings`) and the one chosen by the user (reused on restart).
    effort: Option<String>,
    effort_choice: Option<String>,
    /// Extended thinking is on (CLI default); sent again when the CLI is restarted.
    thinking: bool,
    /// Codex: fast mode (service tier `priority`).
    fast: bool,
    /// Command dialog (`/context`, `/usage`, ...) currently open over the chat.
    dialog: Option<Dialog>,
    /// Management page (account, permissions, hooks, plugins) currently open over the chat.
    page: Option<Page>,
    /// Focus moved on the next render (for actions without access to `Window`).
    focus_next: Option<FocusHandle>,
    theme: Theme,
    /// Code font (`chat.editor.fontFamily`) and message font (`chat.fontFamily`).
    mono: SharedString,
    chat_font: SharedString,
    /// Text size multiplier from `chat.fontSize` / `chat.editor.fontSize` relative to its base size.
    text_scale: f32,
    code_scale: f32,
    line_height: f32,
    cwd: PathBuf,
    session: Option<Session>,
    /// The CLI is not installed: the chat offers to install it and waits for it.
    setup: Option<setup::Setup>,
    /// The project folder is trusted. The CLIs don't ask themselves when another program runs them, and a hook of the
    /// project runs as soon as they start.
    trusted: bool,
    /// A newer version of the CLI is available or being installed.
    cli_update: Option<cli_update::CliUpdate>,
    _update_watch: Option<Task<()>>,
    session_id: Option<String>,
    /// Conversation rewind: the next process resumes the session only up to this entry.
    resume_at: Option<String>,
    /// Index of the user message whose rewind choice is open.
    rewinding: Option<usize>,
    /// The copy button just clicked (its icon becomes a check mark briefly).
    copied: Option<SharedString>,
    /// Response to look for once the history finishes loading (bookmark opened from the Sessions view).
    reveal: Option<String>,
    /// Whether inline code text (`main.rs:42`) points to an existing file; checked once per text.
    file_spans: RefCell<HashMap<String, bool>>,
    /// Transcript focus (Ctrl+C / Ctrl+A for its text selection).
    transcript_focus: FocusHandle,
    /// Transcript text selection `(anchor, head)`, `Spot` = (text segment, byte).
    text_selection: Option<(Spot, Spot)>,
    selecting: bool,
    /// Selectable text segments per id (`item * SEGMENT_STRIDE + order within the item`, so ordered
    /// as on screen), refilled on each transcript render, for hit testing and copying.
    segments: RefCell<BTreeMap<usize, (gpui::TextLayout, String)>>,
    /// List items painted this frame: only these items' segments have been prepainted (have
    /// bounds); other items in the list are only measured or not rendered.
    painted: Rc<RefCell<HashSet<usize>>>,
    /// The item being rendered and the next segment number (see [`Self::selectable`]).
    seg_cursor: Cell<Option<(usize, usize)>>,
    /// Search from the workspace find bar (Ctrl+F in an agent tab), `None` = find bar closed.
    search: Option<editor::Query>,
    /// Matches per entry (entry, order within the entry), recomputed when the transcript changes
    /// (key: number of entries and text length of the last, still streaming entry).
    search_hits: RefCell<SearchHits>,
    /// Selected match (F3/Enter): (entry, order within the entry).
    search_at: Option<(usize, usize)>,
    /// Matches already drawn in the item being rendered (order for `search_at`).
    search_seen: Cell<usize>,
    /// `painted` of the previous render: entries that stay visible may animate, ones that just scrolled
    /// back in may not (see [`Self::appear`]).
    painted_before: RefCell<HashSet<usize>>,
    /// The entry being rendered has settled: its appear animation jumps straight to the final state.
    settled: Cell<bool>,
    /// Syntax colors of code blocks per (language, content); computed once, not every frame.
    code_colors: RefCell<Recent<Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>>>,
    /// Tool cards just closed: their content is still drawn briefly while fading out.
    closing_tools: HashMap<String, anim::Closing<()>>,
    /// Composer slot: the composer or the question card replacing it (see `render_composer`).
    dock: RefCell<Dock>,
    entries: Vec<Entry>,
    /// Messages sent while the agent is working and not yet consumed by the CLI; moved into `entries` by
    /// [`take_started`] or on [`consumes_queue`].
    queued: Vec<Queued>,
    busy: bool,
    /// An old session is loading: a conversation skeleton replaces the welcome screen.
    loading: bool,
    status: Option<String>,
    model: Option<String>,
    mode: usize,
    title: Option<String>,
    /// The saved session shown is only looked at: no process runs, and [`AgentView::render_preview_bar`] stands in for the
    /// composer.
    previewing: Option<SessionInfo>,
    /// Codex: the session being resumed goes on with its own mode, not known yet.
    keep_mode: bool,
    /// Codex: there may be an answer nobody has seen; marked as read once this view is on screen.
    unread: bool,
    account: Option<String>,
    /// The CLI has answered `initialize` (account status is known).
    initialized: bool,
    usage: Usage,
    /// Context window usage of the main conversation after the last response: (model, tokens).
    context: Option<(String, u64)>,
    /// Context window size per model, from the end-of-turn summary.
    context_windows: HashMap<String, u64>,
    last_reply: Option<Instant>,
    /// Ember on the composer border: its animation time (seconds, sped up when hot), current heat
    /// (smoothed towards the target), last frame time, and the text + time of the last keystroke for
    /// typing detection.
    border_phase: f32,
    border_speed: f32,
    border_tick: Option<Instant>,
    /// Where dragged files are; forgotten when the drag ends.
    drag_over: Option<DragOver>,
    /// The composer's drop target card: visible, and lit because the files are near, and since when it is shown.
    drop_hint: (anim::Glide, anim::Glide, std::time::Instant),
    typed: (String, Option<Instant>),
    /// Mascot on the top edge of the composer (`tubruk.claudeCode.mascot` / `tubruk.codex.mascot` / `tubruk.gemini.mascot`).
    mascot: std::rc::Rc<RefCell<mascot::Mascot>>,
    /// The last turn has finished: the next text becomes a new entry.
    sealed: bool,
    /// Answer entry whose `text` grew since its `blocks` were parsed (see [`Self::parse_pending`]).
    unparsed: Option<usize>,
    /// Subagents, background commands, and workflows of this conversation, in the order they started.
    tasks: Vec<agent_protocol::TaskUpdate>,
    /// Dialog with the agent map or the details of one task.
    task_panel: Option<TaskPanel>,
    /// Side chat (`/btw`) next to the conversation.
    aside: aside::Aside,
    /// Width of the chat at the last render (see [`Self::measure`]); 0 = not laid out yet.
    width: f32,
    /// Ticks every second for the running time of tasks in the composer pill and the task dialog.
    clock: anim::Ticker,
    /// Animation ticks for the composer border and mascot, to `pulse`.
    ambient: anim::Ticker,
    /// Ticks for the occasional shine on the lit send button ([`anim::shine`]).
    shine: anim::Ticker,
    /// Conversation content as a cached view; notified each time `AgentView` is notified.
    transcript: Entity<Transcript>,
    /// The last transcript render included the "Working…" indicator (which wakes it every step).
    transcript_ticking: bool,
    /// Notifying this redraws `AgentView` (composer, decorations) without rebuilding the
    /// transcript: `AgentView` becomes dirty as its parent, but its observers are not called.
    pulse: Entity<Pulse>,
    /// The CLI's guess of the next prompt (`prompt_suggestion`): input placeholder, Tab = use it.
    suggestion: Option<String>,
    /// Virtualized transcript (only visible items are laid out): one item per entry,
    /// then queued messages, the working indicator (while `busy`), and a spacer (see [`Self::follow_transcript`]).
    list: ListState,
    /// Generation, entry count, and item count last reported to `list`.
    list_synced: (u64, usize, usize),
    /// Incremented each time the conversation is replaced (`reset_chat`): `list` is rebuilt from scratch.
    list_generation: u64,
    /// Height of the spacer at the end of the list: the last prompt and what follows is at least a screen tall, so
    /// a newly sent prompt rises to the top and its answer grows below it.
    list_spacer: f32,
    /// Entries below this index (loaded all at once) are not animated in; the time each new entry
    /// first appeared, so its animation is not replayed when the entry scrolls back in.
    entry_born: RefCell<(usize, HashMap<usize, Instant>)>,
    /// Dragging the transcript scroll bar thumb.
    scroll_drag: crate::scrollbar::Drag,
    /// The transcript follows the bottom. Only changed by user scrolling (stopping at the bottom = follow again),
    /// sending a message, and the jump button; not by the distance to the bottom on each render, because content
    /// growing between two renders also moves the bottom away.
    follow: bool,
    /// Set by the `list` scroll handler when the user scrolls with the wheel/touchpad.
    wheeled: Rc<Cell<bool>>,
    _tasks: Vec<Task<()>>,
}

impl AgentView {
    pub(crate) fn new(agent: Agent, cwd: PathBuf, trusted: bool, settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        crate::bookmarks::ensure(cx);
        let input = cx.new(|cx| {
            let mut v = EditorView::multiline_input(settings, theme, cx);
            v.set_placeholder(default_placeholder(agent), cx);
            v
        });
        cx.observe(&input, |this, input, cx| {
            // Notifies also come from cursor blinking; only text changes count as typing.
            let text = input.read(cx).text();
            if text != this.typed.0 {
                this.typed = (text, Some(Instant::now()));
            }
            this.update_mention(cx);
            this.refresh(cx);
        })
        .detach();
        // Every change to `AgentView` (agent event, click in a card, ...) rebuilds the transcript.
        // Except while the "Working…" indicator is shown and moving: it already wakes the transcript
        // every `anim::LOOP_STEP`, so streaming text is picked up at that step and does not
        // add rebuilds (expensive for long chats) outside the schedule.
        cx.observe_self(|this, cx| {
            this.aside.changed(cx);
            if !(this.transcript_ticking && this.busy && !cx.reduce_motion()) {
                this.transcript.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
        let saved = platform::config_dir().map(|d| load_choices(&d, agent.choices_file())).unwrap_or_default();
        let saved_text = |key: &str| saved[key].as_str().map(str::to_string);
        // Prompt cache minutes left and quota reset time count down even without events.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(30)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let me = cx.weak_entity();
        let transcript = cx.new(|_| Transcript { agent: me });
        let aside = aside::Aside::new(["aside_width", "aside_height"].map(|key| saved[key].as_str()?.parse().ok()), settings, theme, cx);
        let wheeled = Rc::new(Cell::new(false));
        let mut this = Self {
            agent,
            input,
            context_editor: None,
            _context_watch: None,
            context_key: None,
            share_context: true,
            images: Vec::new(),
            attached: Vec::new(),
            preview: None,
            preview_area: Default::default(),
            closing_overlay: None,
            closing_menu: None,
            closing_mention: None,
            closing_preview: None,
            prev_menu: None,
            prev_mention: None,
            settings: settings.clone(),
            generation: 0,
            history: Vec::new(),
            files: Vec::new(),
            mention: None,
            mention_scroll: ScrollHandle::new(),
            mention_dismissed: None,
            menu: None,
            models: Vec::new(),
            model_choice: saved_text("model"),
            commands: Vec::new(),
            effort: None,
            effort_choice: saved_text("effort"),
            thinking: true,
            fast: saved["fast"] == "on",
            dialog: None,
            page: None,
            focus_next: None,
            theme: theme.clone(),
            mono: settings.chat_code_font().to_string().into(),
            chat_font: chat_font(settings),
            text_scale: text_scale(settings),
            code_scale: code_scale(settings),
            line_height: (settings.font_size * 1.5).round(),
            cwd,
            session: None,
            setup: None,
            trusted,
            cli_update: None,
            _update_watch: None,
            session_id: None,
            resume_at: None,
            rewinding: None,
            copied: None,
            reveal: None,
            file_spans: RefCell::default(),
            transcript_focus: cx.focus_handle(),
            text_selection: None,
            selecting: false,
            segments: RefCell::default(),
            painted: Default::default(),
            seg_cursor: Cell::new(None),
            search: None,
            search_hits: RefCell::new(((usize::MAX, 0), Vec::new())),
            search_at: None,
            search_seen: Cell::new(0),
            painted_before: Default::default(),
            settled: Cell::new(false),
            code_colors: RefCell::default(),
            closing_tools: HashMap::new(),
            dock: RefCell::default(),
            entries: Vec::new(),
            queued: Vec::new(),
            busy: false,
            loading: false,
            status: None,
            model: None,
            mode: saved_mode(agent, &saved),
            title: None,
            previewing: None,
            keep_mode: false,
            unread: false,
            account: None,
            initialized: false,
            usage: Usage::default(),
            context: None,
            context_windows: HashMap::new(),
            last_reply: None,
            border_phase: 0.,
            border_speed: 0.,
            border_tick: None,
            drag_over: None,
            drop_hint: (anim::Glide::new(0., folder_drop::FADE), anim::Glide::new(0., folder_drop::HEAT), std::time::Instant::now()),
            typed: (String::new(), None),
            ambient: anim::Ticker::default(),
            shine: anim::Ticker::default(),
            tasks: Vec::new(),
            task_panel: None,
            aside,
            width: 0.,
            sealed: false,
            unparsed: None,
            clock: anim::Ticker::default(),
            transcript,
            transcript_ticking: false,
            pulse: cx.new(|_| Pulse),
            mascot: std::rc::Rc::new(RefCell::new(mascot::Mascot::new(SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)))),
            suggestion: None,
            list: {
                let list = ListState::new(0, ListAlignment::Top, px(800.));
                let wheeled = wheeled.clone();
                list.set_scroll_handler(move |_, _, _| wheeled.set(true));
                list
            },
            list_synced: (0, 0, 0),
            list_generation: 0,
            list_spacer: 0.,
            entry_born: Default::default(),
            scroll_drag: Default::default(),
            follow: true,
            wheeled,
            _tasks: vec![tick],
        };
        this.start(cx);
        // After `start`: Codex history is read through the newly started process.
        this.reload_history(cx);
        this
    }

    pub(crate) fn agent(&self) -> Agent {
        self.agent
    }

    /// A new conversation starts with the user's last choices, not with the model and mode of the session that was
    /// resumed in this tab.
    fn use_saved_choices(&mut self) {
        let saved = platform::config_dir().map(|d| load_choices(&d, self.agent.choices_file())).unwrap_or_default();
        self.model_choice = saved["model"].as_str().map(str::to_string);
        self.effort_choice = saved["effort"].as_str().map(str::to_string);
        self.model = None;
        self.mode = saved_mode(self.agent, &saved);
    }

    fn modes(&self) -> &'static [Mode] {
        let modes = self.agent.modes();
        match self.agent == Agent::Claude && !self.settings.claude_allow_bypass {
            true => &modes[..modes.len() - 1],
            false => modes,
        }
    }

    /// The mode to start with; empty = the resumed session's own.
    fn wanted_mode(&self) -> &'static str {
        if self.keep_mode { "" } else { self.modes()[self.mode].0 }
    }

    fn remember(&self, key: &str, value: &str) {
        remember_choice(self.agent.choices_file(), key, value);
    }

    /// Id of the CLI session currently open (`None` before the first message).
    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Full session title (not truncated like [`Self::title`]).
    pub(crate) fn session_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Session `id` is open here, or only looked at.
    pub(crate) fn shows_session(&self, id: &str) -> bool {
        self.session_id() == Some(id) || self.previewing.as_ref().is_some_and(|p| p.id == id)
    }

    pub(crate) fn set_title(&mut self, title: String, cx: &mut Context<Self>) {
        if let Some(info) = &mut self.previewing {
            info.title = title.clone();
        }
        self.title = Some(title);
        cx.notify();
    }

    /// Take over the title the open session has in `history`: Claude Code and Gemini think of one during the first turn,
    /// and a session can be renamed elsewhere (Codex: only that, its own list shows the first prompt too).
    pub(crate) fn sync_title(&mut self, history: &[SessionInfo], cx: &mut Context<Self>) {
        if let Some(title) = newer_title(history, self.session_id(), self.session_title()) {
            self.set_title(title.to_string(), cx);
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy
    }

    /// Full session title (the tab uses the truncated version [`Self::title`]).
    pub(crate) fn full_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Tooltip where [`Self::title`] is shown.
    pub(crate) fn title_tip(&self) -> String {
        title_tip(self.title.as_deref().unwrap_or(self.agent.name()))
    }

    pub(crate) fn title(&self) -> SharedString {
        match &self.title {
            Some(t) if t.chars().count() > 32 => format!("{}…", t.chars().take(31).collect::<String>()).into(),
            Some(t) => t.clone().into(),
            None => self.agent.name().into(),
        }
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.theme = theme.clone();
        self.code_colors.get_mut().clear();
        self.input.update(cx, |v, cx| v.set_theme(theme, cx));
        self.aside.input.update(cx, |v, cx| v.set_theme(theme, cx));
        cx.notify();
    }

    /// Text size `n` (designed for the default `chat.fontSize`) scaled to the user setting.
    fn fs(&self, n: f32) -> gpui::Pixels {
        px((n * self.text_scale * 2.).round() / 2.)
    }

    /// Code text size `n` (designed for the default `chat.editor.fontSize`) scaled.
    fn code_fs(&self, n: f32) -> gpui::Pixels {
        px((n * self.code_scale * 2.).round() / 2.)
    }

    pub(crate) fn set_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.settings = settings.clone();
        if self.mode >= self.modes().len() {
            // No longer allowed.
            self.set_mode(self.agent.default_mode(), cx);
        }
        self.mono = settings.chat_code_font().to_string().into();
        self.chat_font = chat_font(settings);
        (self.text_scale, self.code_scale) = (text_scale(settings), code_scale(settings));
        self.line_height = (settings.font_size * 1.5).round();
        self.input.update(cx, |v, cx| v.set_settings(settings, cx));
        self.aside.input.update(cx, |v, cx| v.set_settings(settings, cx));
        cx.notify();
    }

    /// Use `editor` as the context source; the chip in the composer changes when its selection changes.
    pub(crate) fn set_context_editor(&mut self, editor: &Entity<EditorView>, cx: &mut Context<Self>) {
        if self.context_editor.as_ref().is_some_and(|e| e == &editor.downgrade()) {
            return;
        }
        self.context_editor = Some(editor.downgrade());
        // The editor also notifies on every cursor blink frame. Its context is only shown in the
        // composer chip, so only the composer is redrawn (`refresh`, transcript reused),
        // and only if the file or selection changed.
        self._context_watch = Some(cx.observe(editor, |this, editor, cx| {
            let editor = &editor.read(cx).editor;
            let key = Some((editor.path(), editor.primary().range()));
            if key != this.context_key {
                this.context_key = key;
                this.refresh(cx);
            }
        }));
        cx.notify();
    }

    /// The context source editor, to return to it from the chat (Ctrl+Esc).
    pub(crate) fn context_editor(&self) -> Option<Entity<EditorView>> {
        self.context_editor.as_ref()?.upgrade()
    }

    /// Alt+K: insert `@file#line` from the context editor into the input, like the VS Code extension's
    /// `insertAtMention`. `false` if the editor has no file.
    pub(crate) fn insert_context_mention(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.ide_context(cx) else { return false };
        let path = c.path.strip_prefix(&self.cwd).unwrap_or(&c.path).to_string_lossy().replace('\\', "/");
        self.insert_at_cursor(&at_mention(&path, c.selection.map(|(start, end, _)| (start, end))), cx);
        cx.notify();
        true
    }

    fn ide_context(&self, cx: &App) -> Option<IdeContext> {
        let view = self.context_editor.as_ref()?.upgrade()?;
        let editor = &view.read(cx).editor;
        let path = editor.path()?;
        let sel = editor.primary();
        let selection = (!sel.is_empty()).then(|| {
            let r = sel.range();
            let buffer = editor.buffer();
            let (start, _) = buffer.offset_to_point(r.start);
            let (mut end, col) = buffer.offset_to_point(r.end);
            // A full-line selection ends at column 0 of the next line: that line is not included.
            if col == 0 && end > start {
                end -= 1;
            }
            (start + 1, end + 1, buffer.slice(r.start, r.end))
        });
        Some(IdeContext { path, selection })
    }

    /// Run the CLI (resuming the previous session if any) and stream its events to the view.
    fn start(&mut self, cx: &mut Context<Self>) {
        if !self.trusted {
            self.loading = false;
            return cx.notify();
        }
        self.generation += 1;
        self.suggestion = None;
        // Tasks belong to the process that ran them.
        tasks::stop(&mut self.tasks, tasks::now_ms(), |_| true);
        let generation = self.generation;
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let send = move |e| {
            let _ = tx.unbounded_send(e);
        };
        let mode = self.wanted_mode().to_string();
        let model = self.model_choice.clone().filter(|m| m != "default");
        let spawned = match self.agent {
            Agent::Claude => self.spawn_claude(mode, model, send),
            Agent::Codex => self.spawn_codex(mode, model, send),
            Agent::Gemini => self.spawn_gemini(mode, model, send),
        };
        let name = self.agent.name();
        let (session, init) = match spawned {
            Ok(s) => s,
            Err(_) if !self.agent.is_installed() => return self.begin_setup(cx),
            Err(e) => return self.entries.push(Entry::Error(format!("Could not start {name}: {e}"))),
        };
        self.setup = None;
        self.watch_updates(cx);
        let usage = session.usage();
        self.session = Some(session);
        self._tasks.push(cx.spawn(async move |this, cx| {
            let init = init.await;
            let usage = usage.await;
            this.update(cx, |this, cx| {
                match init {
                    Ok(init) => {
                        this.account = init["account"]["email"].as_str().map(str::to_string);
                        this.initialized = true;
                        this.models = ModelInfo::list(&init);
                        this.commands = SlashCommand::list(&init);
                        this.refresh_effort(cx);
                        this.refresh_gemini_usage(cx);
                        if !this.thinking {
                            this.apply_thinking(cx);
                        }
                    }
                    Err(e) if this.generation == generation => this.entries.push(Entry::Error(format!("{name} did not start: {e}"))),
                    Err(_) => {}
                }
                if let Ok(usage) = usage {
                    this.usage = usage;
                }
                cx.notify();
            })
            .ok();
        }));
        self._tasks.push(cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                // A burst of deltas is merged into one render.
                let mut batch = vec![first];
                while let Ok(e) = rx.try_recv() {
                    batch.push(e);
                }
                let applied = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        batch.into_iter().for_each(|e| match e {
                            // Answered by the workspace, the owner of the editor data (see `answer`).
                            Event::ToolCall(call) => cx.emit(call),
                            e => {
                                let account = matches!(&e, Event::Other(v) if v["type"] == "account");
                                if account {
                                    cx.emit(AccountChanged);
                                }
                                let ended = matches!(e, Event::TurnEnd { .. });
                                let spent = account || ended;
                                this.on_event(e);
                                if ended {
                                    // For the title, see `sync_title`.
                                    this.reload_history(cx);
                                }
                                if spent {
                                    this.refresh_gemini_usage(cx);
                                }
                            }
                        });
                        this.parse_pending();
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        }));
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut Tool> {
        self.entries.iter_mut().rev().find_map(|e| match e {
            Entry::Tool(t) => t.find_mut(id),
            _ => None,
        })
    }

    /// Parse the answer that grew in this burst of deltas. Once per burst instead of per delta: each
    /// parse reads the whole message, so per delta a long answer costs its length squared.
    fn parse_pending(&mut self) {
        if let Some(Entry::Text { text, blocks }) = self.unparsed.take().and_then(|i| self.entries.get_mut(i)) {
            *blocks = markdown::parse(text);
        }
    }

    fn on_event(&mut self, event: Event) {
        self.follow_task();
        // Claude tells which message it starts on; the rest of its queue is only shown if it stops.
        let whole = self.agent != Agent::Claude || matches!(event, Event::Exited { .. });
        let flush = whole && consumes_queue(&event, self.busy);
        self.entries.extend(take_started(&mut self.queued, &event));
        self.apply(event);
        if flush {
            self.entries.extend(self.queued.drain(..).map(|q| q.entry));
        }
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::Init { session_id, model, permission_mode } => {
                if self.session_id.as_ref() != Some(&session_id) {
                    self.session_id = Some(session_id);
                    self.carry_aside();
                }
                // A turn started by the CLI itself (background task finished, queued message): keeps
                // showing as working until `TurnEnd`.
                if self.agent == Agent::Claude {
                    self.busy = true;
                }
                // Model changed from the CLI side (e.g. `/model`); the session's first turn does not count.
                if self.model.as_ref().is_some_and(|m| *m != model) && !model.is_empty() {
                    self.entries.push(Entry::ModelSwitch(model.clone()));
                }
                self.model = Some(model);
                if let Some(i) = self.modes().iter().position(|m| m.0 == permission_mode) {
                    self.mode = i;
                }
                self.keep_mode = false;
            }
            Event::Status(status) => {
                // A message queued while the agent was working can become a new turn after `result`.
                self.busy |= status.is_some();
                self.status = status;
            }
            // The echo of a message sent from here gives its entry a uuid; otherwise it is old session content.
            // ponytail: images in the transcript are not shown again when an old session is opened.
            Event::User { text, uuid } => {
                if !attach_uuid(self.entries.iter_mut().chain(self.queued.iter_mut().map(|q| &mut q.entry)), &text, &uuid) {
                    let (files, text) = split_mentions(&text);
                    self.entries.push(Entry::User { text, files, context: None, images: Vec::new(), uuid: Some(uuid) });
                }
            }
            // Subagent text is not streamed by the CLI; its steps show as tools under the `Agent` tool.
            // A new turn without a user message (after a background task finished) does not continue
            // the previous turn's text.
            Event::TextDelta { parent: None, text } => {
                let open = !self.entries.is_empty() && !std::mem::take(&mut self.sealed);
                if !matches!(self.entries.last(), Some(Entry::Text { .. }) if open) {
                    self.parse_pending();
                }
                self.unparsed = Some(push_text(&mut self.entries, open, text));
            }
            Event::ThinkingDelta { parent: None, text } => match self.entries.last_mut() {
                Some(Entry::Thinking(t)) => t.push_str(&text),
                _ => self.entries.push(Entry::Thinking(text)),
            },
            Event::ToolUse { parent, id, name, input } => {
                let tool = Tool::new(id, name, input, None);
                match parent.and_then(|p| self.tool_mut(&p)) {
                    Some(agent) => agent.children.push(tool),
                    None => self.push_tool(tool),
                }
            }
            Event::ToolResult { tool_use_id, content, is_error, original, .. } => {
                if let Some(t) = self.tool_mut(&tool_use_id) {
                    t.finish(content, is_error, original);
                }
            }
            Event::Permission(request) => match self.tool_mut(&request.tool_use_id) {
                Some(t) => t.permission = Some(request),
                None => {
                    let (id, name, input) = (request.tool_use_id.clone(), request.tool_name.clone(), request.input.clone());
                    self.push_tool(Tool::new(id, name, input, Some(request)))
                }
            },
            Event::PermissionMode(mode) => {
                if let Some(i) = self.modes().iter().position(|m| m.0 == mode) {
                    self.mode = i;
                }
            }
            // Codex: new account after login finished.
            // Codex: the history of the resumed thread has fully arrived.
            Event::Other(v) if v["type"] == "history_loaded" => {
                self.loading = false;
                self.unread = true;
                tasks::stop(&mut self.tasks, tasks::now_ms(), |_| true);
            }
            Event::Other(v) if v["type"] == "unread" => self.unread = true,
            Event::Task(update) => {
                // In a saved session only this tells that a new turn follows: a task that ended woke the agent.
                self.sealed |= !self.busy && !update.is_working();
                self.on_task(*update);
            }
            Event::TasksRunning(running) => tasks::sync_running(&mut self.tasks, running, tasks::now_ms()),
            Event::Other(v) if v["type"] == "prompt_suggestion" => {
                self.suggestion = v["suggestion"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            }
            Event::Other(v) if v["type"] == "tool_output" => {
                if let Some(t) = v["id"].as_str().and_then(|id| self.tool_mut(id)) {
                    t.live.push_str(v["text"].as_str().unwrap_or_default());
                }
            }
            Event::Other(v) if v["type"] == "notice" => {
                let text = v["text"].as_str().unwrap_or_default().to_string();
                self.entries.push(if v["error"] == true { Entry::Error(text) } else { Entry::Notice(text) });
            }
            Event::Other(v) if v["type"] == "account" => {
                self.account = v["email"].as_str().map(str::to_string);
                if v["models"].as_array().is_some_and(|m| !m.is_empty()) {
                    self.models = ModelInfo::list(&v);
                }
            }
            Event::Other(v) if v["type"] == "agent_options" => {
                self.models = ModelInfo::list(&v);
                self.commands = SlashCommand::list(&v);
                self.effort = v["effort"].as_str().map(str::to_string);
            }
            Event::PermissionCancelled { request_id } => self.clear_permissions(Some(&request_id)),
            Event::RateLimit(usage) => {
                self.usage.five_hour = usage.five_hour.or(self.usage.five_hour);
                self.usage.seven_day = usage.seven_day.or(self.usage.seven_day);
            }
            Event::Context { parent: None, model, tokens } => self.context = Some((model, tokens)),
            Event::Context { parent: Some(tool), model, tokens } => tasks::set_context(&mut self.tasks, &tool, model, tokens),
            // Without this `/compact` finishes without a trace: the CLI sends no answer text.
            Event::Compacted { pre, post } => {
                let sizes = match (pre, post) {
                    (Some(pre), Some(post)) => format!(" ({} → {} tokens)", token_count(pre), token_count(post)),
                    _ => String::new(),
                };
                self.entries.push(Entry::Notice(format!("Conversation compacted{sizes}")));
                if let (Some((_, tokens)), Some(post)) = (&mut self.context, post) {
                    *tokens = post;
                }
            }
            Event::ContextWindow { model, size } => {
                self.context_windows.insert(model, size);
            }
            Event::TurnEnd { is_error, text, .. } => {
                self.busy = false;
                self.sealed = true;
                self.status = None;
                self.last_reply = Some(Instant::now());
                // Agents the turn was waiting for ended with it (interrupted).
                tasks::stop(&mut self.tasks, tasks::now_ms(), |t| t.background != Some(true) && t.parent.is_none());
                // A CLI error is sometimes already shown as a `<synthetic>` message with the same text.
                let shown = matches!(self.entries.last(), Some(Entry::Text { text: t, .. }) if t.trim() == text.trim());
                if is_error && !shown {
                    self.entries.push(Entry::Error(text));
                }
            }
            Event::Exited { stderr } => {
                self.session = None;
                self.busy = false;
                self.loading = false;
                self.status = None;
                self.clear_permissions(None);
                tasks::stop(&mut self.tasks, tasks::now_ms(), |_| true);
                let name = self.agent.name();
                self.entries.push(Entry::Error(match stderr.is_empty() {
                    true => format!("{name} stopped. Send a message to continue this session."),
                    false => format!("{name} stopped: {stderr}"),
                }));
            }
            _ => {}
        }
    }

    /// Close the permission card `request_id` (or all of them).
    fn clear_permissions(&mut self, request_id: Option<&str>) {
        for e in &mut self.entries {
            if let Entry::Tool(t) = e {
                clear_permission(t, request_id);
            }
        }
    }

    /// Open a saved session: show its content, then resume the session in the agent process.
    pub(crate) fn resume(&mut self, info: SessionInfo, cx: &mut Context<Self>) {
        self.reset_chat();
        self.loading = true;
        match self.agent {
            Agent::Claude => self.resume_claude(info, cx),
            // Both get the old conversation from the process that resumes it.
            Agent::Codex | Agent::Gemini => self.resume_in_process(info, cx),
        }
    }

    /// Clear the displayed conversation (the old session stays in the history).
    fn reset_chat(&mut self) {
        self.list_generation += 1;
        self.entries.clear();
        self.queued.clear();
        self.tasks.clear();
        self.task_panel = None;
        self.aside.reset();
        self.rewinding = None;
        self.busy = false;
        self.status = None;
        self.last_reply = None;
        self.context = None;
        self.previewing = None;
    }

    pub(crate) fn is_previewing(&self) -> bool {
        self.previewing.is_some()
    }

    /// Show saved session `info` without going on with it, like Space in the CLI's session picker.
    pub(crate) fn preview_session(&mut self, info: SessionInfo, cx: &mut Context<Self>) {
        self.reset_chat();
        self.generation += 1;
        self.loading = true;
        self.session = None;
        self.session_id = None;
        self.title = Some(info.title.clone());
        match self.agent {
            Agent::Claude => self.preview_claude(&info, cx),
            Agent::Codex => self.preview_codex(&info, cx),
            Agent::Gemini => self.preview_gemini(&info, cx),
        }
        self.previewing = Some(info);
        cx.notify();
    }

    fn preview_loaded(&mut self, cx: &mut Context<Self>) {
        self.loading = false;
        self.parse_pending();
        self.follow_end();
        cx.notify();
    }

    /// What stands in for the composer while saved session `info` is only looked at.
    fn render_preview_bar(&self, info: &SessionInfo, cx: &Context<Self>) -> Div {
        let muted = self.color("descriptionForeground");
        let facts = [Some("Preview".to_string()), Some(format!("last active {}", ago(info.modified))), info.branch.clone()];
        let hover = self.color("button.hoverBackground");
        div().flex().justify_center().px_4().pb_3().pt_1().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .w_full()
                .max_w(px(820.))
                .px_3()
                .py_2()
                .rounded(px(10.))
                .border_1()
                .border_color(self.faint("widget.border", 0.6))
                .child(icon(Icon::Preview, 15., muted))
                .child(div().flex_1().min_w_0().truncate().text_size(self.fs(12.5)).text_color(muted).child(facts.into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ")))
                .child(
                    div()
                        .id("preview-resume")
                        .flex_none()
                        .px_3()
                        .py_1()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .bg(self.color("button.background"))
                        .hover(move |s| s.bg(hover))
                        .text_size(self.fs(12.5))
                        .text_color(self.color("button.foreground"))
                        .child("Resume")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(info) = this.previewing.clone() {
                                cx.emit(ResumePreview(info));
                            }
                        })),
                ),
        )
    }

    /// Answer an editor tool called by the agent (requested via a [`ToolCall`] event).
    pub(crate) fn answer(&self, call: &ToolCall, result: Result<String, String>) {
        if let Some(session) = &self.session {
            session.answer(call, result);
        }
    }

    /// Go back to before user message `index`: files changed by Claude since that message (`code`),
    /// the conversation (`conversation`, the message goes back to the input box for editing), or both.
    fn rewind(&mut self, index: usize, code: bool, conversation: bool, cx: &mut Context<Self>) {
        self.rewinding = None;
        let Some(Entry::User { uuid: Some(uuid), text, .. }) = self.entries.get(index) else { return };
        let (uuid, text) = (uuid.clone(), text.clone());
        if self.session.is_none() {
            self.start(cx);
        }
        match self.agent {
            Agent::Claude => self.rewind_claude(index, uuid, text, code, conversation, cx),
            Agent::Codex => self.rewind_codex(index, uuid, text, cx),
            // The rewind buttons are hidden ([`Agent::supports`]).
            Agent::Gemini => {}
        }
    }

    /// Drop message `index` and everything after it, then restart the CLI as a session branch that
    /// ends at `parent` (`None` = first message: start a new session). That message's text goes back to the
    /// input box.
    fn restart_at(&mut self, index: usize, parent: Option<String>, text: String, cx: &mut Context<Self>) {
        self.entries.truncate(index);
        self.prune_tasks();
        self.queued.clear();
        self.session = None;
        if parent.is_none() {
            self.session_id = None;
            self.title = None;
            // Nothing left to resume, so the CLI no longer knows which model this conversation was on.
            self.model_choice = self.model_choice.take().or_else(|| self.model.clone());
        }
        self.resume_at = parent;
        self.last_reply = None;
        self.input.update(cx, |v, cx| v.set_text(&text, cx));
        self.start(cx);
    }

    /// Open or close the `menu` popup. The history is reloaded so sessions from the terminal show up too.
    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = (self.menu != Some(menu)).then_some(menu);
        if self.menu == Some(Menu::History) {
            self.reload_history(cx);
        }
        cx.notify();
    }

    /// Use model `value` from the next turn on.
    fn choose_model(&mut self, value: String, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(session) = &self.session {
            let request = session.set_model(&value);
            cx.spawn(async move |this, cx| {
                let result = request.await;
                this.update(cx, |this, cx| {
                    match result {
                        Ok(model) => {
                            if !model.is_empty() && this.model.as_ref() != Some(&model) {
                                this.entries.push(Entry::ModelSwitch(model.clone()));
                                this.model = Some(model);
                            }
                            // Another model may have other effort levels (the CLI lowers unsupported ones).
                            this.refresh_effort(cx);
                        }
                        Err(e) => this.entries.push(Entry::Error(format!("Could not change model: {e}"))),
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        self.remember("model", &value);
        self.model_choice = Some(value);
        cx.notify();
    }

    /// Read the effort actually used by the CLI.
    fn refresh_effort(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let request = session.effort();
        cx.spawn(async move |this, cx| {
            if let Ok(effort) = request.await {
                this.update(cx, |this, cx| {
                    this.effort = effort;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Use effort `level` from the next turn on.
    fn set_effort(&mut self, level: String, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            let request = session.set_effort(&level);
            cx.spawn(async move |this, cx| {
                let result = request.await;
                this.update(cx, |this, cx| match result {
                    Ok(_) => this.refresh_effort(cx),
                    Err(e) => {
                        this.entries.push(Entry::Error(format!("Could not change effort: {e}")));
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        self.remember("effort", &level);
        self.effort = Some(level.clone());
        self.effort_choice = Some(level);
        cx.notify();
    }

    /// Open, update, or close the suggestion popup (`@file` or `/command`) based on the text before the cursor.
    fn update_mention(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let (text, cursor) = (input.text(), input.cursor());
        let found = match mention_query(&text, cursor) {
            Some((start, query)) => Some((start, query, false)),
            None => slash_query(&text, cursor).map(|query| (0, query, true)),
        };
        let Some((start, query, slash)) = found.filter(|(s, ..)| Some(*s) != self.mention_dismissed) else {
            self.mention = None;
            return;
        };
        if !slash && self.mention.as_ref().is_none_or(|m| m.start != start) {
            // New popup: reload the file list so newly created files show up too.
            let project = project::Project::open(self.cwd.clone());
            cx.spawn(async move |this, cx| {
                let files = cx.background_executor().spawn(async move { project.files() }).await;
                this.update(cx, |this, cx| {
                    this.files = files.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
                    this.update_mention(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let matches = match slash {
            true => slash_matches(self.agent, &self.commands, &query),
            false => mention_matches(&self.files, &query).into_iter().map(Pick::File).collect(),
        };
        let selected = self.mention.as_ref().filter(|m| m.start == start).map_or(0, |m| m.selected);
        self.mention = Some(Mention { start, selected: selected.min(matches.len().saturating_sub(1)), matches });
    }

    fn move_mention(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(m) = self.mention.as_mut().filter(|m| !m.matches.is_empty()) {
            m.selected = (m.selected as isize + delta).rem_euclid(m.matches.len() as isize) as usize;
            self.mention_scroll.scroll_to_item(m.selected);
            cx.notify();
        }
    }

    /// Apply suggestion `index`: the `@word`/`/word` being typed is replaced by a path or command name;
    /// editor actions delete it and then run.
    fn accept_mention(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(m) = self.mention.take() else { return };
        let Some(pick) = m.matches.get(index) else { return };
        let text = match pick {
            Pick::File(path) => mention_text(path),
            Pick::Command(c) => format!("/{} ", c.name),
            Pick::Action(_) => String::new(),
        };
        let end = self.input.read(cx).cursor();
        self.input.update(cx, |v, cx| v.replace_range(m.start..end, &text, cx));
        self.mention = None;
        if let Pick::Action(action) = pick {
            self.run_action(*action, cx);
        }
        cx.notify();
    }

    fn run_action(&mut self, action: Action, cx: &mut Context<Self>) {
        self.menu = None;
        // Answered by the CLI; the chat already shows what it is waiting for.
        if self.held_back() && matches!(action, Action::Permissions | Action::Hooks | Action::Plugins | Action::Login | Action::Logout) {
            return cx.notify();
        }
        match action {
            Action::Attach => self.attach_files(cx),
            Action::Mention => self.insert_at_cursor("@", cx),
            Action::Clear => self.clear_session(cx),
            Action::NewSession => cx.emit(NewSession),
            Action::Model => self.menu = Some(Menu::Model),
            Action::History => self.toggle_menu(Menu::History, cx),
            // Rewind choice for the last message (other messages via the button on the message).
            Action::Rewind => match self.entries.iter().rposition(|e| matches!(e, Entry::User { uuid: Some(_), .. })) {
                Some(i) if !self.busy && self.previewing.is_none() => self.rewinding = Some(i),
                _ => self.entries.push(Entry::Notice("Nothing to rewind yet.".into())),
            },
            Action::Export => self.export(cx),
            Action::Copy => match self.entries.iter().rev().find_map(|e| match e {
                Entry::Text { text, .. } => Some(text.clone()),
                _ => None,
            }) {
                Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                None => self.entries.push(Entry::Notice("No response to copy yet.".into())),
            },
            Action::Thinking => {
                self.thinking = !self.thinking;
                self.apply_thinking(cx);
            }
            Action::Fast => {
                self.fast = !self.fast;
                if let Some(s) = self.codex() {
                    s.set_fast(self.fast);
                }
                self.remember("fast", if self.fast { "on" } else { "off" });
            }
            Action::Review => self.codex_turn("reviewing", "Could not start the review", cx, codex::Session::review),
            // Thread without turns: Codex starts a compact that never finishes.
            Action::Compact if !self.entries.iter().any(|e| matches!(e, Entry::User { .. })) => self.entries.push(Entry::Notice("Nothing to compact yet.".into())),
            Action::Compact => self.codex_turn("compacting", "Could not compact the conversation", cx, codex::Session::compact),
            Action::Instructions => {
                // Like `/init`, the project instruction file is created empty if it does not exist yet.
                let path = self.cwd.join(self.agent.instructions());
                if path.is_file() || std::fs::write(&path, "").is_ok() {
                    cx.emit(OpenFile { path, line: None, column: None });
                }
            }
            Action::Permissions => self.open_permissions(cx),
            Action::Hooks => self.open_hooks(cx),
            Action::Plugins => self.open_plugins(cx),
            Action::Config => cx.emit(OpenClaudeSettings),
            Action::Login => self.open_sign_in(cx),
            Action::Logout => match self.agent {
                Agent::Claude => self.sign_out(cx),
                Agent::Codex => self.codex_sign_out(cx),
                Agent::Gemini => self.gemini_sign_out(cx),
            },
        }
        cx.notify();
    }

    /// "Sign in"/`/login`: the Claude Code account page, or Codex ChatGPT login in the browser.
    fn open_sign_in(&mut self, cx: &mut Context<Self>) {
        match self.agent {
            Agent::Claude => self.open_account(),
            Agent::Codex => self.codex_sign_in(cx),
            Agent::Gemini => self.gemini_sign_in(cx),
        }
    }

    /// Save the conversation as Markdown to a file chosen by the user.
    fn export(&mut self, cx: &mut Context<Self>) {
        let text = export_text(self.agent, self.title.as_deref(), &self.entries, &self.cwd);
        let file = match self.agent {
            Agent::Claude => "claude-session.md",
            Agent::Codex => "codex-session.md",
            Agent::Gemini => "gemini-session.md",
        };
        let rx = cx.prompt_for_new_path(&self.cwd, Some(file));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            if let Err(e) = std::fs::write(&path, text) {
                this.update(cx, |this, cx| {
                    this.entries.push(Entry::Error(format!("Could not export the session: {e}")));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Terminal output into the input as a code block; the user writes the question themselves.
    pub(crate) fn insert_terminal_output(&mut self, text: &str, cx: &mut Context<Self>) {
        self.insert_at_cursor(&terminal_block(text), cx);
        cx.notify();
    }

    /// Insert `text` at the cursor, with a separating space if it touches the previous word.
    fn insert_at_cursor(&mut self, text: &str, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let cursor = input.cursor();
        let glued = cursor > 0 && input.text().chars().nth(cursor - 1).is_some_and(|c| !c.is_whitespace());
        let text = if glued { format!(" {text}") } else { text.to_string() };
        self.mention_dismissed = None;
        self.input.update(cx, |v, cx| v.replace_range(cursor..cursor, &text, cx));
    }

    /// Pick a file via a dialog, then insert it as `@path` (project-relative if inside it).
    fn attach_files(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            // Same as dropped files: images become image attachments, the rest file cards.
            this.update(cx, |this, cx| this.drop_paths(&paths, cx)).ok();
        })
        .detach();
    }

    /// Attach `paths` as file cards in the composer (project-relative if inside it).
    fn add_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for p in paths {
            let path = p.strip_prefix(&self.cwd).unwrap_or(p).to_string_lossy().replace('\\', "/");
            if !self.attached.contains(&path) {
                self.attached.push(path);
            }
        }
        cx.notify();
    }

    /// Close the open dialog or management page; its content leaves with an animation.
    fn close_overlay(&mut self) -> bool {
        let closed = match (self.dialog.take(), self.page.take(), self.task_panel.take()) {
            (Some(d), ..) => Overlay::Dialog(d),
            (None, Some(p), _) => Overlay::Page(p),
            (None, None, Some(t)) => Overlay::Tasks(t),
            (None, None, None) => return false,
        };
        self.closing_overlay = Some(anim::Closing::new(closed));
        true
    }

    fn open_preview(&mut self, image: Arc<Image>, cx: &mut Context<Self>) {
        // The original size is read from the image header only (no full decode).
        let size = image::ImageReader::new(std::io::Cursor::new(&image.bytes)).with_guessed_format().ok().and_then(|r| r.into_dimensions().ok());
        self.preview = Some(Preview { image, size });
        self.closing_preview = None;
        cx.notify();
    }

    fn close_preview(&mut self) -> bool {
        let Some(image) = self.preview.take() else { return false };
        self.closing_preview = Some(anim::Closing::new(image));
        true
    }

    /// Files dropped on the composer (from outside or the explorer): images become attachments (like
    /// pasted), other files and folders become file cards.
    fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut mentions = Vec::new();
        for path in paths {
            match image_format(path).and_then(|format| std::fs::read(path).ok().map(|bytes| (format, bytes))) {
                Some((format, bytes)) => self.images.push(Arc::new(Image::from_bytes(format, bytes))),
                None => mentions.push(path.clone()),
            }
        }
        self.add_files(&mentions, cx);
    }

    /// Start a new conversation in this tab; the old one stays in the history.
    /// Reload the session list (start screen, History popup), e.g. after a session is deleted/archived.
    pub(crate) fn reload_history(&mut self, cx: &mut Context<Self>) {
        let history = match self.agent {
            Agent::Claude => {
                let root = self.cwd.clone();
                let list = move || {
                    let worktrees: Vec<_> = claude_chat::worktrees(&root).into_iter().map(|w| w.path).collect();
                    claude::list_sessions(&root, &worktrees, Scope::Project)
                };
                cx.background_executor().spawn(async move { anyhow::Ok(list()) }).boxed()
            }
            // Codex history is read via the running process (`thread/list`).
            Agent::Codex => match self.codex() {
                Some(s) => s.list_sessions(),
                None => return,
            },
            Agent::Gemini => match self.gemini() {
                Some(s) => gemini_chat::split_archived(s.list_sessions(false)).map(|lists| Ok(lists?.0)).boxed(),
                None => return,
            },
        };
        cx.spawn(async move |this, cx| {
            let Ok(mut history) = history.await else { return };
            this.update(cx, |this, cx| {
                this.sync_title(&history, cx);
                history.truncate(MAX_HISTORY);
                this.history = history;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn clear_session(&mut self, cx: &mut Context<Self>) {
        self.session_id = None;
        self.title = None;
        self.keep_mode = false;
        if self.agent != Agent::Gemini {
            self.use_saved_choices();
        }
        self.reset_chat();
        self.switch_thread(None, cx);
        // The start screen appears again; the conversation just left is included in its list.
        self.reload_history(cx);
    }

    /// Start a new conversation (or continue `resume`). Codex and Gemini use the already running process
    /// (a new thread on the same connection); Claude Code, and the others when their process has stopped,
    /// are restarted (`resume` = `session_id`).
    fn switch_thread(&mut self, resume: Option<String>, cx: &mut Context<Self>) {
        let request = match &self.session {
            Some(agent::Session::Codex(s)) => s.open_thread(resume, self.wanted_mode(), self.model_choice.clone().filter(|m| m != "default"), self.effort_choice.clone()),
            Some(agent::Session::Gemini(s)) => s.open_session(resume),
            _ => {
                self.session = None;
                return self.start(cx);
            }
        };
        let name = self.agent.name();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.refresh_effort(cx),
                    Err(e) => {
                        this.loading = false;
                        this.entries.push(Entry::Error(format!("{name} did not start: {e}")));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        // While there is a question, the composer is replaced by its card: no prompt is sent.
        if self.question().is_some() {
            return;
        }
        let text = self.input.read(cx).text().trim().to_string();
        if text.is_empty() && self.images.is_empty() && self.attached.is_empty() {
            return;
        }
        if self.session.is_none() && !self.held_by_update() {
            self.start(cx);
        }
        // The message stays in the composer until there is an agent to send it to.
        if self.held_back() || self.held_by_update() {
            return cx.notify();
        }
        if let Some(subtype) = dialog::command_request(&text).filter(|s| self.agent.supports_dialog(s)) {
            return self.open_dialog(subtype, cx);
        }
        if let Some(question) = aside::question(&text).filter(|_| self.agent == Agent::Claude) {
            if question.is_empty() {
                self.open_aside(cx);
            } else if !self.ask_aside(question.to_string(), cx) {
                return;
            }
            return self.input.update(cx, |v, cx| v.set_text("", cx));
        }
        if let Some(action) = slash_action(self.agent, &text) {
            self.input.update(cx, |v, cx| v.set_text("", cx));
            return self.run_action(action, cx);
        }
        if self.session.is_none() {
            return cx.notify();
        }
        let images = std::mem::take(&mut self.images);
        let files = std::mem::take(&mut self.attached);
        self.input.update(cx, |v, cx| v.set_text("", cx));
        self.mention_dismissed = None;
        self.send_prompt(text, files, images, cx);
    }

    /// Send a message from outside the composer (e.g. "Fix with Claude" in Quick Fix); the draft in the input and
    /// its attachments are not touched.
    pub(crate) fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        if self.session.is_none() && !self.held_by_update() {
            self.start(cx);
        }
        if self.held_back() || self.held_by_update() {
            if self.input.read(cx).text().trim().is_empty() {
                self.input.update(cx, |v, cx| v.set_text(&text, cx));
            }
            return cx.notify();
        }
        self.send_prompt(text, Vec::new(), Vec::new(), cx);
    }

    fn send_prompt(&mut self, text: String, files: Vec<String>, images: Vec<Arc<Image>>, cx: &mut Context<Self>) {
        let context = self.ide_context(cx).filter(|_| self.share_context);
        let Some(session) = &self.session else { return cx.notify() };
        let prepared: Vec<_> = images.iter().filter_map(|i| prepare_image(i.format, &i.bytes)).collect();
        let blocks: Vec<(&str, &[u8])> = prepared.iter().map(|(mime, data)| (*mime, data.as_slice())).collect();
        let prompt = user_prompt(&files, &text);
        let sent = session.send_message(&prompt, &context.iter().map(IdeContext::block).collect::<Vec<_>>(), &blocks);
        self.title.get_or_insert_with(|| prompt.lines().next().unwrap_or_default().to_string());
        let entry = Entry::User { text, files, context: context.map(|c| c.label()), images, uuid: None };
        if self.busy { self.queued.push(Queued { entry, sent, sending: false }) } else { self.entries.push(entry) }
        self.busy = true;
        self.suggestion = None;
        self.follow_end();
        cx.notify();
    }

    /// Request the command dialog data from the CLI, then show it; the input is cleared like a sent message.
    fn open_dialog(&mut self, subtype: &'static str, cx: &mut Context<Self>) {
        self.input.update(cx, |v, cx| v.set_text("", cx));
        let Some(session) = self.session.as_ref() else { return };
        let request = session.request(subtype, Value::Null);
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(v) => this.dialog = Some(dialog::build(subtype, &v, unix_now())),
                    Err(e) => this.entries.push(Entry::Error(format!("Could not load this information: {e}"))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Tool `tool_id` is still waiting for permission.
    pub(crate) fn awaiting(&self, tool_id: &str) -> bool {
        self.entries.iter().any(|e| matches!(e, Entry::Tool(t) if t.find(tool_id).is_some_and(|t| t.permission.is_some())))
    }

    /// Open the file change of tool `tool_id` as a diff tab in the workspace.
    fn open_diff(&mut self, tool_id: &str, cx: &mut Context<Self>) {
        let Some(tool) = self.shown_tool_mut(tool_id) else { return };
        let (name, input, original, pending) = (tool.name.clone(), tool.input.clone(), tool.original.clone(), tool.permission.is_some());
        let Some(path) = input["file_path"].as_str().map(|p| self.cwd.join(p)) else { return };
        let current = || std::fs::read_to_string(&path).ok();
        match diff_texts(&name, &input, original.as_deref(), current) {
            Some((before, after)) => {
                let label = match (pending, self.agent) {
                    (true, _) => "Proposed changes",
                    (false, Agent::Claude) => "Claude's changes",
                    (false, Agent::Codex) => "Codex's changes",
                    (false, Agent::Gemini) => "Gemini's changes",
                };
                cx.emit(OpenDiff { key: tool_id.to_string(), path, before, after, label, pending });
            }
            None => self.entries.push(Entry::Error(format!("Could not build a diff for {}: the file changed since this edit.", path.display()))),
        }
        cx.notify();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_ref().filter(|_| self.busy) {
            let request = session.interrupt();
            cx.spawn(async move |_, _| {
                let _ = request.await;
            })
            .detach();
        }
    }

    fn set_mode(&mut self, mode: usize, cx: &mut Context<Self>) {
        self.mode = mode;
        self.keep_mode = false;
        self.menu = None;
        let value = self.modes()[mode].0;
        // Chosen again every time.
        if value != claude_chat::BYPASS {
            self.remember("mode", value);
        }
        if let Some(session) = &self.session {
            let request = session.set_mode(value);
            cx.spawn(async move |this, cx| {
                if let Err(e) = request.await {
                    this.update(cx, |this, cx| {
                        this.entries.push(Entry::Error(format!("Could not change permission mode: {e}")));
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn decide(&mut self, tool_id: &str, allow: bool, remember: bool, cx: &mut Context<Self>) {
        self.respond(tool_id, cx, |_, request| {
            Some(match allow {
                true => Decision::Allow {
                    input: request.input.clone(),
                    remember: if remember { request.suggestions.clone() } else { Vec::new() },
                },
                false => Decision::Deny { message: "The user declined this action.".into() },
            })
        })
    }

    /// Answer the permission of tool `tool_id` with the decision from `decision` (`None` = cannot be answered yet).
    fn respond(&mut self, tool_id: &str, cx: &mut Context<Self>, decision: impl FnOnce(&Tool, &PermissionRequest) -> Option<Decision>) {
        let Some(tool) = self.tool_mut(tool_id) else { return };
        let Some(decision) = tool.permission.as_ref().and_then(|p| decision(tool, p)) else { return };
        let Some(request) = tool.permission.take() else { return };
        // Approved input (e.g. an `AskUserQuestion` answer) stays visible on its card.
        if let Decision::Allow { input, .. } = &decision {
            tool.input = input.clone();
        }
        if let Some(session) = &self.session {
            session.respond(&request.request_id, &decision);
        }
        // A mode change allowed along with it (e.g. "don't ask again" = acceptEdits) shows immediately
        // in the mode chip, before the CLI confirms it via status.
        if let Decision::Allow { remember, .. } = &decision
            && let Some(mode) = remember.iter().find(|s| s["type"] == "setMode").and_then(|s| s["mode"].as_str())
            && let Some(i) = self.modes().iter().position(|m| m.0 == mode)
        {
            self.mode = i;
        }
        cx.notify();
    }

    /// Select option `option` in question `question` of an `AskUserQuestion` card. Returns the
    /// "Other" field that needs focus if that option was just selected.
    fn pick(&mut self, tool_id: &str, question: usize, option: usize, cx: &mut Context<Self>) -> Option<Entity<EditorView>> {
        let tool = self.tool_mut(tool_id)?;
        let multi = tool.input["questions"][question]["multiSelect"] == true;
        let is_other = tool.input["questions"][question]["options"].as_array().is_some_and(|o| o.len() == option);
        let picked = tool.picked.get_mut(question)?;
        match (multi, picked.iter().position(|&o| o == option)) {
            (true, Some(i)) => _ = picked.remove(i),
            (true, None) => picked.push(option),
            (false, _) => *picked = vec![option],
        }
        let chosen = picked.contains(&option);
        // A single choice (not "Other") goes straight to the next question, after a short
        // pause so the choice is briefly visible.
        if !multi && !is_other && question + 1 < tool.picked.len() {
            let id = tool_id.to_string();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(260)).await;
                this.update(cx, |this, cx| {
                    if let Some(tool) = this.tool_mut(&id).filter(|t| t.step == question && t.permission.is_some()) {
                        tool.step += 1;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        if is_other && chosen && tool.other.get(question).is_some_and(Option::is_none) {
            let (settings, theme) = (self.settings.clone(), self.theme.clone());
            let input = cx.new(|cx| {
                let mut v = EditorView::input(&settings, &theme, cx);
                v.set_placeholder("Type your answer…".into(), cx);
                v
            });
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            if let Some(tool) = self.tool_mut(tool_id) {
                tool.other[question] = Some(input);
            }
        }
        cx.notify();
        self.tool_mut(tool_id).and_then(|t| t.other.get(question).cloned().flatten()).filter(|_| is_other && chosen)
    }

    /// Content of each question's "Other" box (empty if not created yet).
    fn other_answers(&self, tool: &Tool, cx: &App) -> Vec<String> {
        tool.other.iter().map(|o| o.as_ref().map(|e| e.read(cx).text()).unwrap_or_default()).collect()
    }

    /// Move to question `step` of an `AskUserQuestion` card.
    fn go_step(&mut self, tool_id: &str, step: usize, cx: &mut Context<Self>) {
        if let Some(tool) = self.tool_mut(tool_id).filter(|t| step < t.picked.len()) {
            tool.step = step;
            cx.notify();
        }
    }

    /// Next/Enter in an `AskUserQuestion` card: continue if this question has been answered, or
    /// send all answers on the last question.
    fn advance(&mut self, tool_id: &str, cx: &mut Context<Self>) {
        let Some(tool) = self.tool_mut(tool_id) else { return };
        let step = tool.step;
        if step + 1 >= tool.picked.len() {
            return self.submit_answers(tool_id, cx);
        }
        let other = tool.other[step].as_ref().map(|e| e.read(cx).text()).unwrap_or_default();
        if question_answer(&tool.input["questions"][step], &tool.picked[step], &other).is_some() {
            tool.step += 1;
            cx.notify();
        }
    }

    /// Send the answers of an `AskUserQuestion` card (if all questions have been answered).
    fn submit_answers(&mut self, tool_id: &str, cx: &mut Context<Self>) {
        let Some(other) = self.tool_mut(tool_id).map(|t| t.other.clone()) else { return };
        let texts: Vec<String> = other.iter().map(|o| o.as_ref().map(|e| e.read(cx).text()).unwrap_or_default()).collect();
        self.respond(tool_id, cx, |tool, _| Some(Decision::Allow { input: answered_input(&tool.input, &tool.picked, &texts)?, remember: Vec::new() }));
    }

    /// Answer an `ExitPlanMode` plan: approve with mode `mode` afterwards, or keep planning.
    fn decide_plan(&mut self, tool_id: &str, mode: Option<&'static str>, cx: &mut Context<Self>) {
        self.respond(tool_id, cx, |_, request| {
            Some(match mode {
                Some(mode) => Decision::Allow {
                    input: request.input.clone(),
                    remember: vec![json!({"type": "setMode", "mode": mode, "destination": "session"})],
                },
                None => Decision::Deny { message: "The user wants to keep planning. Ask what they would like to change.".into() },
            })
        })
    }

    // ---------- render ----------

    fn color(&self, key: &str) -> Rgba {
        rgba(self.theme.color(key))
    }

    /// Theme color `key` tinted slightly with the agent accent color (`amount` 0..1); base for surfaces
    /// that "belong to the agent" (user bubble, active choice, permission card) in all themes.
    fn palette(&self) -> Palette {
        self.agent.palette()
    }

    fn tint(&self, key: &str, amount: f32) -> Rgba {
        let p = self.palette();
        anim::mix(self.color(key), rgba(p.accent), amount)
    }

    /// Color `key` with alpha multiplied by `alpha` (subtler lines and backgrounds).
    /// Shape of a conversation being loaded: user bubbles on the right, answer lines, and tool
    /// cards, pulsing slowly (still with reduce motion).
    fn render_skeleton(&self, cx: &Context<Self>) -> Div {
        let reduce = cx.reduce_motion();
        let fill = self.faint("foreground", 0.08);
        let bar = move |w: f32, h: f32| div().w(relative(w)).h(px(h)).rounded(px(6.)).bg(fill);
        let pulse = |i: usize, el: Div| {
            el.with_animation(
                ("skeleton", i),
                anim::looped(Duration::from_millis(1400)),
                move |d, t| d.opacity(if reduce { 0.8 } else { 0.45 + 0.55 * (1. - (2. * t - 1.).abs()) }),
            )
        };
        let user = |i: usize, w: f32| pulse(i, div().flex().justify_end().child(bar(w, 38.).rounded(px(12.))));
        let reply = |i: usize, widths: &[f32]| pulse(i, div().flex().flex_col().gap_2().children(widths.iter().map(|w| bar(*w, 12.))));
        let tool = |i: usize| pulse(i, div().child(bar(1., 36.).rounded(px(9.))));
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(user(0, 0.4))
            .child(reply(1, &[0.92, 0.86, 0.6]))
            .child(tool(2))
            .child(user(3, 0.3))
            .child(reply(4, &[0.88, 0.7]))
    }

    fn faint(&self, key: &str, alpha: f32) -> Rgba {
        let mut c = self.color(key);
        c.a *= alpha;
        c
    }

    fn chip(&self, id: impl Into<gpui::ElementId>, cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(26.))
            .px(px(7.))
            .rounded(px(8.))
            .cursor_pointer()
            .text_color(self.color("descriptionForeground"))
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                on_click(this, cx);
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    /// Button colors: primary uses the agent accent, secondary a neutral surface with a thin border.
    fn button_colors(&self, primary: bool) -> (Rgba, Rgba, Rgba, Rgba) {
        let p = self.palette();
        match primary {
            true => {
                let accent = strong_accent(p);
                (accent, rgba(p.on_accent), deep_accent(p), accent)
            }
            false => (self.color("toolbar.activeBackground"), self.color("foreground"), self.color("toolbar.hoverBackground"), self.faint("widget.border", 0.8)),
        }
    }

    fn button(&self, id: impl Into<gpui::ElementId>, label: &'static str, primary: bool, cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let p = self.palette();
        let (bg, fg, hover, border) = self.button_colors(primary);
        let glow: gpui::Hsla = rgba(p.accent).into();
        div()
            .id(id)
            .relative()
            .child(crate::pets::solid("agent-button"))
            .flex_none()
            .px(px(12.))
            .py(px(5.))
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .bg(bg)
            .text_color(fg)
            .text_size(self.fs(12.5))
            .font_weight(FontWeight::MEDIUM)
            // Primary button: orange gradient with a faint colored shadow. `hover` may only be used
            // once per element (GPUI panics in debug builds).
            .map(|d| if primary { d.hover(|s| s.bg(button_gradient(p)).opacity(0.92)) } else { d.hover(move |s| s.bg(hover)) })
            .when(primary, |d| {
                d.bg(button_gradient(p)).shadow(vec![gpui::BoxShadow {
                    color: glow.opacity(0.28),
                    offset: gpui::point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                    inset: false,
                }])
            })
            .active(|s| s.opacity(0.85))
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                on_click(this, cx);
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    /// Base chat card (tool, plan, question, permission): rounded corners, subtle border.
    fn card(&self) -> Div {
        div().flex().flex_col().rounded(px(10.)).border_1().border_color(self.faint("widget.border", 0.9)).bg(self.color("editorWidget.background"))
    }

    /// Card waiting for the user's answer: accent border and a soft glow around it.
    fn attention_card(&self) -> Div {
        let p = self.palette();
        let glow: gpui::Hsla = rgba(p.accent).into();
        self.card().border_color(self.tint("widget.border", 0.7)).bg(self.tint("editorWidget.background", 0.05)).shadow(vec![gpui::BoxShadow {
            color: glow.opacity(0.18),
            offset: gpui::point(px(0.), px(0.)),
            blur_radius: px(10.),
            spread_radius: px(0.),
            inset: false,
        }])
    }

    fn thumbnail(&self, image: Arc<Image>, height: f32) -> Div {
        div()
            .flex_none()
            .rounded_md()
            .overflow_hidden()
            .border_1()
            .border_color(self.color("widget.border"))
            .child(img(image).h(px(height)).max_w(px(height * 2.)).rounded(px(5.)))
    }

    /// Ctrl+V in the composer: an image on the clipboard (screenshot, image copied from a browser)
    /// becomes an attachment; files copied from Explorer are treated as dropped (images
    /// attached, the rest `@path`); otherwise plain text is pasted.
    fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else { return false };
        let image = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::Image(i) => Some(Arc::new(i.clone())),
            _ => None,
        });
        if let Some(image) = image {
            self.images.push(image);
            cx.notify();
            return true;
        }
        let files = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::ExternalPaths(p) if !p.paths().is_empty() => Some(p.paths().to_vec()),
            _ => None,
        });
        let Some(files) = files else { return false };
        self.drop_paths(&files, cx);
        true
    }

    /// Inline code text pointing to an existing file (`main.rs:42`, `src/lib.rs`).
    fn is_file_span(&self, text: &str) -> bool {
        if text.len() > 260 || text.contains(char::is_whitespace) {
            return false;
        }
        *self
            .file_spans
            .borrow_mut()
            .entry(text.to_string())
            .or_insert_with(|| file_target(text, &self.cwd).is_some_and(|(path, ..)| path.is_file()))
    }

    /// Text of one block; markdown links, bare URLs, and inline code that is a file path are clickable.
    /// `id` is unique per block (click state belongs to GPUI).
    fn styled(&self, id: SharedString, inline: &Inline, cx: &Context<Self>) -> AnyElement {
        // Inline code: faint accent background + text leaning towards the accent, so it stands out in dark
        // and light themes alike (it used to be the widget background, nearly the same as the chat background).
        let accent = rgba(self.palette().accent);
        let code = (Rgba { a: 0.16, ..accent }.into(), Some(self.tint("foreground", 0.55).into()));
        let link = self.color("textLink.foreground");
        let mut targets = inline.links.clone();
        targets.extend(markdown::bare_urls(inline));
        let code_files = inline.runs.iter().filter(|(r, s)| s.code && self.is_file_span(&inline.text[r.clone()]));
        targets.extend(code_files.map(|(r, _)| (r.clone(), inline.text[r.clone()].to_string())));
        let highlights = markdown::highlights(inline, &targets, code, link.into());
        let text = self.selectable(inline.text.clone(), highlights);
        if targets.is_empty() {
            return text.into_any_element();
        }
        let view = cx.weak_entity();
        let (ranges, targets): (Vec<_>, Vec<_>) = targets.into_iter().unzip();
        InteractiveText::new(id, text)
            .on_click(ranges, move |i, _, cx| {
                view.update(cx, |this, cx| this.open_target(&targets[i], cx)).ok();
            })
            .into_any_element()
    }

    /// One-shot appear animation in the entry content. List items that scroll back in are rendered
    /// with new element state, so their animation would replay (and request a frame every vsync);
    /// entries that have settled (`settled`) are drawn straight in the final state.
    fn appear<E: IntoElement + 'static>(&self, el: E, id: impl Into<gpui::ElementId>, animation: Animation, animator: impl Fn(E, f32) -> E + 'static) -> AnyElement {
        match self.settled.get() {
            true => animator(el, 1.).into_any_element(),
            false => el.with_animation(id, animation, animator).into_any_element(),
        }
    }

    /// Selectable transcript text: recorded as the next segment of the list item
    /// being rendered and given a selection background if covered. Outside a list item (no
    /// `seg_cursor`) the text is plain.
    fn selectable(&self, text: String, highlights: Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>) -> StyledText {
        let Some((item, k)) = self.seg_cursor.get() else { return StyledText::new(text).with_highlights(highlights) };
        self.seg_cursor.set(Some((item, k + 1)));
        let id = item * SEGMENT_STRIDE + k;
        let mut segments = self.segments.borrow_mut();
        let selected = self.text_selection.and_then(|s| selected_range(s, id, text.len()));
        let found = self.search_highlights(item, &text);
        let highlights = gpui::combine_highlights(highlights, found);
        let styled = StyledText::new(text.clone());
        let styled = if let Some(range) = selected.filter(|r| !r.is_empty()) {
            styled.with_highlights(apply_transcript_selection(highlights, range, transcript_selection_style(&self.theme)))
        } else {
            styled.with_highlights(highlights)
        };
        segments.insert(id, (styled.layout().clone(), text));
        styled
    }

    /// Search match highlights in segment `text` of item `item`; the selected match
    /// is stronger.
    fn search_highlights(&self, item: usize, text: &str) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
        let Some(query) = &self.search else { return Vec::new() };
        let style = |key: &str| gpui::HighlightStyle { background_color: Some(self.color(key).into()), ..Default::default() };
        let (other, current) = (style("editor.findMatchHighlightBackground"), style("editor.findMatchBackground"));
        query
            .find(text)
            .map(|r| {
                let nth = self.search_seen.get();
                self.search_seen.set(nth + 1);
                (r, if self.search_at == Some((item, nth)) { current } else { other })
            })
            .collect()
    }

    /// The workspace find bar changed: highlight `query` in the transcript (`None` = closed).
    pub(crate) fn set_search(&mut self, query: Option<editor::Query>, cx: &mut Context<Self>) {
        self.search = query;
        self.search_at = None;
        *self.search_hits.borrow_mut() = ((usize::MAX, 0), Vec::new());
        cx.notify();
    }

    /// All matches (entry, order within the entry), from each entry's plain text.
    // ponytail: computed from `entry_plain_text` (raw markdown, tool summaries), not the drawn
    // text; tool cards that show more (diffs, output) are not
    // counted, and "n of m" may be off from the highlights in those cards. Upgrade: plain text per
    // entry that exactly matches the `selectable` segments.
    fn search_hits(&self) -> std::cell::Ref<'_, SearchHits> {
        let key = (self.entries.len(), self.entries.last().map_or(0, |e| entry_plain_text(e, &self.cwd).len()));
        if self.search_hits.borrow().0 != key {
            let hits = match &self.search {
                Some(q) => self.entries.iter().enumerate().flat_map(|(i, e)| (0..q.find(&entry_plain_text(e, &self.cwd)).count()).map(move |k| (i, k))).collect(),
                None => Vec::new(),
            };
            *self.search_hits.borrow_mut() = (key, hits);
        }
        self.search_hits.borrow()
    }

    /// Find bar status: index of the selected match and the total count.
    pub(crate) fn match_status(&self) -> (Option<usize>, usize) {
        let hits = self.search_hits();
        (self.search_at.and_then(|at| hits.1.iter().position(|h| *h == at)), hits.1.len())
    }

    /// F3/Enter: next (or previous) match, wrapping at the ends; without a selection starts from
    /// the topmost visible entry. The entry is scrolled into view.
    pub(crate) fn select_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top().item_ix;
        let Some(at) = next_hit(&self.search_hits().1, self.search_at, top, forward) else { return };
        self.search_at = Some(at);
        self.follow = false;
        self.list.scroll_to_reveal_item(at.0);
        cx.notify();
    }

    /// Syntax colors of ```` ```lang ```` code blocks, from the active theme.
    fn code_highlights(&self, lang: &str, text: &str) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        self.code_colors
            .borrow_mut()
            .get(lang, text, || {
                let spans = syntax::highlight_text(lang, text);
                spans
                    .into_iter()
                    .filter_map(|(range, scope)| {
                        let style = self.theme.token_style(scope);
                        let style = gpui::HighlightStyle {
                            color: style.foreground.map(|c| rgba(c).into()),
                            font_weight: style.bold.then_some(FontWeight::BOLD),
                            font_style: style.italic.then_some(gpui::FontStyle::Italic),
                            ..Default::default()
                        };
                        (style != gpui::HighlightStyle::default()).then_some((range, style))
                    })
                    .collect()
            })
            .clone()
    }

    /// Text segment under the mouse: the one containing it directly, otherwise the first segment
    /// whose bottom is below the mouse (in a gap: the start of that segment), or the end of the last one.
    /// Only segments of items painted (prepainted) in the last frame.
    fn hit(&self, position: gpui::Point<gpui::Pixels>) -> Option<Spot> {
        let segments = self.segments.borrow();
        let painted = self.painted.borrow();
        let shown: Vec<(usize, &(gpui::TextLayout, String))> = segments.iter().filter(|(id, _)| painted.contains(&(**id / SEGMENT_STRIDE))).map(|(id, s)| (*id, s)).collect();
        let at = |i: usize, layout: &gpui::TextLayout| (i, layout.index_for_position(position).unwrap_or_else(|i| i));
        if let Some((i, (layout, _))) = shown.iter().find(|(_, (l, _))| l.bounds().contains(&position)) {
            return Some(at(*i, layout));
        }
        for (i, (layout, _)) in &shown {
            let bounds = layout.bounds();
            if position.y < bounds.top() {
                return Some((*i, 0));
            }
            if position.y <= bounds.bottom() {
                return Some(at(*i, layout));
            }
        }
        shown.last().map(|(i, (_, text))| (*i, text.len()))
    }

    /// Selected text. Painted items use their text segments (exactly what is selected);
    /// items off screen (never rendered, e.g. after Ctrl+A) are copied whole from their entry.
    pub(crate) fn selected_text(&self) -> String {
        let Some(selection) = self.text_selection else { return String::new() };
        let (a, b) = if selection.0 <= selection.1 { selection } else { (selection.1, selection.0) };
        let items = self.queue_start() + self.queued.len();
        let Some(last) = items.checked_sub(1) else { return String::new() };
        let segments = self.segments.borrow();
        let painted = self.painted.borrow();
        let mut parts = Vec::new();
        for item in a.0 / SEGMENT_STRIDE..=(b.0 / SEGMENT_STRIDE).min(last) {
            if painted.contains(&item) {
                let range = item * SEGMENT_STRIDE..(item + 1) * SEGMENT_STRIDE;
                parts.extend(segments.range(range).filter_map(|(id, (_, text))| Some(text.get(selected_range(selection, *id, text.len())?)?.to_string())));
            } else if let Some(entry) = self.entries.get(item).or_else(|| Some(&self.queued.get(item.checked_sub(self.queue_start())?)?.entry)) {
                parts.push(entry_plain_text(entry, &self.cwd));
            }
        }
        parts.retain(|p| !p.is_empty());
        parts.join("\n")
    }

    /// Open a link target: URL in the browser, path in the editor (at its line if any).
    fn open_target(&mut self, target: &str, cx: &mut Context<Self>) {
        if ["https://", "http://", "mailto:"].iter().any(|p| target.starts_with(p)) {
            return cx.open_url(target);
        }
        match file_target(target, &self.cwd) {
            Some((path, line, column)) if path.is_file() => cx.emit(OpenFile { path, line, column }),
            _ => {
                self.entries.push(Entry::Error(format!("Could not open {target}: file not found.")));
                cx.notify();
            }
        }
    }

    /// Response bookmark button: appears on hover like copy, stays visible (accent-filled) if
    /// this response is saved. Needs a session id; responses before the session exists cannot be saved.
    fn bookmark_button(&self, id: SharedString, group: &'static str, text: &str, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let session = self.session_id.clone()?;
        let saved = crate::bookmarks::is_saved(self.agent.key(), &session, text, cx);
        let color = if saved { rgba(self.palette().accent) } else { self.color("descriptionForeground") };
        let tip = crate::workspace::tooltip(if saved { "Remove bookmark" } else { "Bookmark this response" }.into(), platform::default_ui_font().into(), &self.theme);
        let text = text.to_string();
        Some(
            div()
                .id(id)
                .p_1()
                .rounded(px(4.))
                .when(!saved, |d| d.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                .cursor_pointer()
                .hover(|s| s.bg(self.color("list.hoverBackground")))
                .child(icon(if saved { Icon::BookmarkFilled } else { Icon::Bookmark }, 14., color))
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if let Err(e) = crate::bookmarks::toggle(this.agent.key(), &session, &this.cwd, &text, cx) {
                        this.entries.push(Entry::Error(e));
                    }
                    cx.notify();
                })),
        )
    }

    /// Scroll to response `text` once the session history finishes loading (see `follow_transcript`).
    pub(crate) fn reveal(&mut self, text: String, cx: &mut Context<Self>) {
        self.reveal = Some(text);
        cx.notify();
    }

    /// Small copy button that appears when `group` is hovered; its icon becomes a check mark briefly
    /// after a click.
    fn copy_button(&self, id: SharedString, group: &'static str, text: String, cx: &Context<Self>) -> Stateful<Div> {
        let muted = self.color("descriptionForeground");
        let done = self.copied.as_ref() == Some(&id);
        let tip = crate::workspace::tooltip(if done { "Copied" } else { "Copy" }.into(), platform::default_ui_font().into(), &self.theme);
        div()
            .id(id.clone())
            .p_1()
            .rounded(px(4.))
            .when(!done, |d| d.opacity(0.).group_hover(group, |s| s.opacity(1.)))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
            .child(icon(if done { Icon::Check } else { Icon::Copy }, 14., muted))
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                this.copied = Some(id.clone());
                let id = id.clone();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(1500)).await;
                    this.update(cx, |this, cx| {
                        if this.copied.as_ref() == Some(&id) {
                            this.copied = None;
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
                cx.notify();
            }))
    }

    fn code_box(&self, text: impl IntoElement) -> Div {
        div()
            .rounded(px(8.))
            .border_1()
            .border_color(self.faint("widget.border", 0.7))
            .bg(self.color("editorWidget.background"))
            .px_3()
            .py_2()
            .font_family(self.mono.clone())
            .text_size(self.code_fs(12.5))
            .child(text)
    }

    /// `id` is unique per caller (e.g. `text-3`), the base id for clickable elements inside it.
    fn render_markdown(&self, id: &str, blocks: &[Md], cx: &Context<Self>) -> Div {
        let muted = self.color("descriptionForeground");
        let border = self.color("widget.border");
        div().flex().flex_col().gap_2().cursor(gpui::CursorStyle::IBeam).children(blocks.iter().enumerate().map(|(b, block)| -> AnyElement {
            let key = |part: &str| SharedString::from(format!("{id}-{b}{part}"));
            match block {
                Md::Heading(level, inline) => div()
                    .mt_1()
                    .font_weight(FontWeight::BOLD)
                    .text_size(self.fs(match level {
                        1 => 19.,
                        2 => 16.5,
                        3 => 15.,
                        _ => 14.,
                    }))
                    .child(self.styled(key(""), inline, cx))
                    .into_any_element(),
                Md::Paragraph(inline) => div().child(self.styled(key(""), inline, cx)).into_any_element(),
                Md::Item { depth, marker, body } => div()
                    .flex()
                    .gap_2()
                    .pl(px(*depth as f32 * 18. + 4.))
                    .child(div().flex_none().min_w(px(14.)).text_color(muted).child(marker.clone()))
                    .child(div().flex_1().min_w_0().child(self.styled(key(""), body, cx)))
                    .into_any_element(),
                Md::Quote(inline) => div()
                    .border_l_2()
                    .border_color(self.tint("widget.border", 0.5))
                    .pl_3()
                    .py_0p5()
                    .text_color(muted)
                    .child(self.styled(key(""), inline, cx))
                    .into_any_element(),
                // Code block: a title bar with the language and a copy button, then its content.
                Md::Code { lang, text } => div()
                    .group("code-block")
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(self.faint("widget.border", 0.7))
                    .bg(self.color("editorWidget.background"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(28.))
                            .pl_3()
                            .pr_1()
                            .border_b_1()
                            .border_color(self.faint("widget.border", 0.5))
                            .bg(self.faint("toolbar.activeBackground", 0.5))
                            .rounded_t(px(9.))
                            .cursor(gpui::CursorStyle::Arrow)
                            .text_size(self.fs(11.5))
                            .text_color(muted)
                            .child(div().flex_1().child(if lang.is_empty() { "code".to_string() } else { lang.clone() }))
                            .child(self.copy_button(key("-copy"), "code-block", text.clone(), cx)),
                    )
                    .child(div().px_3().py_2().font_family(self.mono.clone()).text_size(self.code_fs(12.5)).child(self.selectable(text.clone(), self.code_highlights(lang, text))))
                    .into_any_element(),
                Md::Table(rows) => div()
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(border)
                    .children(rows.iter().enumerate().map(|(i, row)| {
                        div()
                            .flex()
                            .when(i > 0, |d| d.border_t_1().border_color(border))
                            .when(i == 0, |d| d.font_weight(FontWeight::BOLD).bg(self.color("editorWidget.background")).rounded_t(px(7.)))
                            .when(i == 0 && rows.len() == 1, |d| d.rounded_b(px(7.)))
                            .children(row.iter().enumerate().map(|(c, cell)| {
                                div().flex_1().min_w_0().px_2().py_1().child(self.styled(key(&format!("-{i}-{c}")), cell, cx))
                            }))
                    }))
                    .into_any_element(),
                Md::Rule => div().h(px(1.)).bg(border).into_any_element(),
                Md::Image { url, alt } => {
                    let text = if alt.is_empty() { url.clone() } else { alt.clone() };
                    let inline = Inline { links: vec![(0..text.len(), url.clone())], text, ..Default::default() };
                    div().child(self.styled(key(""), &inline, cx)).into_any_element()
                }
            }
        }))
    }

    /// Tool call card. `nested` = a subagent step inside its parent card (without a frame).
    fn render_tool(&self, tool: &Tool, nested: bool, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let muted = self.color("descriptionForeground");
        let reduce = cx.reduce_motion();
        let task = self.task_of(&tool.id);
        // A task goes on after its tool call returned (background) and after the turn ended.
        let running = tool.result.is_none() || task.is_some_and(|t| t.is_working());
        let agent = is_agent(&tool.name);
        let pulse = |color: Rgba, key: &str| -> AnyElement {
            let dot = div().size(px(7.)).rounded_full().bg(color);
            if !self.busy {
                return dot.into_any_element();
            }
            dot
                .with_animation(
                    SharedString::from(format!("{key}-{}", tool.id)),
                    anim::looped(Duration::from_millis(1100)),
                    move |d, t| d.opacity(if reduce { 1. } else { 0.3 + 0.7 * (1. - (2. * t - 1.).abs()) }),
                )
                .into_any_element()
        };
        // Status: pulsing while running/waiting for permission, check or cross afterwards.
        let status = match (&tool.result, &tool.permission) {
            (_, Some(_)) => pulse(self.color("editorWarning.foreground"), "tool-wait"),
            (Some(_), _) if running => pulse(rgba(p.accent), "tool-run"),
            (Some(_), _) if task.is_some_and(|t| t.state == Some(agent_protocol::TaskState::Stopped)) => icon(Icon::Stop, 11., muted).into_any_element(),
            (Some(_), _) if task.is_some_and(|t| t.state == Some(agent_protocol::TaskState::Failed)) => icon(Icon::X, 12., self.color("errorForeground")).into_any_element(),
            (Some((_, true)), _) => icon(Icon::X, 12., self.color("errorForeground")).into_any_element(),
            (Some(_), _) => icon(Icon::Check, 12., self.color("gitDecoration.addedResourceForeground")).into_any_element(),
            (None, None) => pulse(rgba(p.accent), "tool-run"),
        };
        let id = tool.id.clone();
        // A just-closed card still shows its content while fading out (`exit` = progress).
        let exit = self.closing_tools.get(&tool.id).and_then(|c| c.now()).filter(|_| !tool.open && !reduce);
        let open = tool.open || exit.is_some();
        let chevron = icon(Icon::ChevronRight, 12., muted).with_spring(
            SharedString::from(format!("tool-chevron-{}", tool.id)),
            SpringAnimation::new(anim::SPRING).to(tool.open),
            |svg, phase| svg.with_transformation(Transformation::rotate(radians(phase.0 * std::f32::consts::FRAC_PI_2))),
        );
        let diff = tool.edit_diff();
        // Tools on the timeline (not subagent steps) are shown like the VS Code extension.
        let shell = !nested && is_shell(&tool.name);
        let header = if !nested { self.tool_header(tool, task, diff.as_deref(), cx) } else { div()
            .id(SharedString::from(format!("tool-{}", tool.id)))
            .flex()
            .items_center()
            .gap_2()
            .py(px(3.)).px_1().rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(self.faint("list.hoverBackground", 0.7)))
            .child(div().flex().flex_none().items_center().justify_center().size(px(14.)).child(status))
            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(tool.name.clone()))
            .child(div().flex_1().min_w_0().truncate().text_size(self.fs(12.5)).text_color(muted).child(tool_summary(&tool.input, &self.cwd)))
        };
        let header = header
            .children(self.task_links(&tool.id, cx))
            .when(!tool.children.is_empty() && !running && !tool.open && task.is_none(), |d| {
                let n = tool.children.len();
                d.child(div().flex_none().text_size(self.fs(12.)).text_color(muted).child(format!("{n} tool use{}", if n == 1 { "" } else { "s" })))
            })
            .when(tool.has_diff(), |d| {
                let id = tool.id.clone();
                let link = self.color("textLink.foreground");
                d.child(
                    div()
                        .id(SharedString::from(format!("diff-{}", tool.id)))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .px(px(7.))
                        .py(px(2.))
                        .rounded_full()
                        .text_size(self.fs(11.5))
                        .text_color(link)
                        .bg(self.faint("textLink.foreground", 0.1))
                        .cursor_pointer()
                        .hover(|s| s.bg(self.faint("textLink.foreground", 0.2)))
                        .child(icon(Icon::Code, 11., link))
                        .child("Diff")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_diff(&id, cx);
                        })),
                )
            })
            // On the timeline the chevron is faint and lights up when the header is hovered; open = visible.
            .child(div().flex_none().when(!nested, |d| {
                d.opacity(if tool.open { 0.75 } else { 0.3 }).group_hover(SharedString::from(format!("tool-head-{}", tool.id)), |s| s.opacity(1.))
            }).child(chevron))
            .on_click(cx.listener(move |this, _, _, cx| {
                let Some(t) = this.shown_tool_mut(&id) else { return };
                t.open = !t.open;
                t.touched = true;
                match t.open {
                    true => this.closing_tools.remove(&id),
                    false => this.closing_tools.insert(id.clone(), anim::Closing::new(())),
                };
                cx.notify();
            }));
        // A successful Edit/Write result is represented by its diff; shell output is in its card.
        let result = tool.result.as_ref().filter(|(_, error)| open && !shell && (diff.is_none() || *error)).and_then(|(text, error)| {
            // A subagent's report reads like an answer, not like tool output.
            if !tool.plan.is_empty() && agent {
                return Some(self.card().p_3().child(self.render_markdown(&format!("report-{}", tool.id), &tool.plan, cx)));
            }
            let failure = task.filter(|_| text.trim().is_empty()).map(|t| t.error.as_deref().filter(|_| !running));
            let (text, error) = match failure {
                Some(failure) => (failure?, true),
                None => (text.as_str(), *error),
            };
            let text = clip_lines(if text.is_empty() { "(no output)" } else { text });
            Some(self.code_box(text).when(error, |d| d.text_color(self.color("errorForeground"))))
        });
        // The start of the report while the card is closed.
        let report = (agent && !open && !running && !nested).then(|| tool.result.as_ref().filter(|(text, error)| !error && !text.trim().is_empty()).map(|(text, _)| text.as_str()).or(task.and_then(|t| t.report.as_deref()))).flatten();
        let preview_line = report.map(|r| div().truncate().text_size(self.fs(12.5)).text_color(muted).child(tasks::preview_line(r)));
        // Output of a still-running command shows even when its card is closed: just the tail.
        let streaming = tool.result.is_none() && !tool.live.trim().is_empty();
        let live = (streaming && !shell).then(|| self.code_box(tail_lines(&tool.live, LIVE_LINES)));
        // Tools shown specially like in the extension: task list, plan, and question.
        let special = match tool.name.as_str() {
            "TodoWrite" => Some(self.render_todos(&tool.id, &tool.input)),
            "ExitPlanMode" => Some(self.render_plan(tool, cx)),
            // Its card is shown in the composer slot; here just a pointer to it.
            "AskUserQuestion" if tool.permission.is_some() => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .pl(px(15.))
                    .text_size(self.fs(12.5))
                    .text_color(muted)
                    .child(icon(Icon::ArrowDown, 12., muted))
                    .child("Answer below"),
            ),
            "AskUserQuestion" if tool.input["answers"].is_object() => Some(self.render_answers(&tool.input)),
            _ => None,
        };
        // A subagent's input is its prompt; its type and description are in the header.
        let prompt = agent.then(|| tool.input["prompt"].as_str().unwrap_or_default());
        let show_input = special.is_none() && prompt.is_none_or(|p| !p.is_empty()) && (open || tool.permission.is_some() || (shell && streaming));
        let detail = show_input.then(|| match (&diff, shell) {
            (Some(d), _) => self.render_diff_card(tool, d, cx),
            (None, true) => self.shell_card(tool, cx),
            (None, false) => self.code_box(prompt.map_or_else(|| input_text(&tool.input), |p| clip_lines_to(p, SHELL_LINES))),
        });
        let permission = tool.permission.as_ref().filter(|_| special.is_none()).map(|p| {
            let (allow, always, deny) = (tool.id.clone(), tool.id.clone(), tool.id.clone());
            // On the timeline a permission shows as its own glowing card; in a subagent step as
            // the bottom of its card.
            let frame = match nested {
                true => div().pt_2().border_t_1().border_color(self.faint("widget.border", 0.6)),
                false => self.attention_card().relative().p_3().child(flowing_border(self.palette(), SharedString::from(format!("ask-border-{}", tool.id)), 10., 1., reduce)),
            };
            let el = frame
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(Icon::Lock, 13., rgba(self.palette().accent)))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("Allow {} to use {}?", self.agent.short(), p.tool_name))),
                )
                .when(!p.description.is_empty(), |d| d.child(div().text_size(self.fs(12.5)).text_color(muted).child(p.description.clone())))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.button(SharedString::from(format!("allow-{}", tool.id)), "Allow", true, cx, move |this, cx| {
                            this.decide(&allow, true, false, cx)
                        }))
                        .when(!p.suggestions.is_empty(), |d| {
                            d.child(self.button(
                                SharedString::from(format!("always-{}", tool.id)),
                                // ACP agents may keep it in their settings.
                                if self.agent == Agent::Gemini { "Always allow" } else { "Allow for this session" },
                                false,
                                cx,
                                move |this, cx| this.decide(&always, true, true, cx),
                            ))
                        })
                        .child(self.button(SharedString::from(format!("deny-{}", tool.id)), "Deny", false, cx, move |this, cx| {
                            this.decide(&deny, false, false, cx)
                        })),
                );
            self.appear(
                el,
                SharedString::from(format!("permission-in-{}", tool.id)),
                Animation::new(Duration::from_millis(240)).with_easing(anim::ease_out_cubic),
                |d, t| d.opacity(t).mt(px(6. * (1. - t))),
            )
        });
        // Subagent steps are visible while running (the latest, and any that wait for permission); after
        // finishing only when its card is opened.
        let steps = (!tool.children.is_empty() && (open || running)).then(|| {
            let from = if agent && !open { tool.children.len().saturating_sub(LIVE_STEPS) } else { 0 };
            let hidden = tool.children[..from].iter().filter(|c| !c.waiting()).count();
            let shown = tool.children.iter().enumerate().filter(move |(i, c)| *i >= from || c.waiting()).map(|(_, c)| c);
            div()
                .flex()
                .flex_col()
                .map(|d| if tool.name == "Patch" { d.gap(px(12.)).pt_1() } else { d.gap_0p5() })
                .ml(px(6.))
                .pl(px(8.))
                .border_l_1()
                .border_color(self.faint("widget.border", 0.8))
                // Per-file edits in a Codex `Patch` are shown like a normal Edit (header + diff card).
                .when(hidden > 0, |d| d.child(div().pl_1().text_size(self.fs(12.)).text_color(muted).child(format!("+{hidden} earlier step{}", if hidden == 1 { "" } else { "s" }))))
                .children(shown.map(|c| self.render_tool(c, tool.name != "Patch", cx)))
        });
        // Images created by the agent are shown to the user too, even when the card is closed.
        let preview = tool_image(&tool.name, &tool.input, tool.result.as_ref(), &self.cwd).map(|path| {
            let open = path.clone();
            div()
                .id(SharedString::from(format!("tool-image-{}", tool.id)))
                .flex()
                .when(nested, |d| d.pt_1())
                .child(
                    div()
                        .p_1()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(self.faint("widget.border", 0.7))
                        .bg(self.color("editor.background"))
                        .cursor_pointer()
                        .hover(|s| s.border_color(self.color("focusBorder")))
                        .child(img(path).max_w_full().max_h(px(TOOL_IMAGE_HEIGHT)).object_fit(ObjectFit::Contain).rounded(px(5.))),
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(OpenFile { path: open.clone(), line: None, column: None });
                }))
        });
        // On the timeline the task list/plan/question are in their own card; those waiting for
        // the user's answer glow.
        let docked = tool.name == "AskUserQuestion" && tool.permission.is_some();
        let special = special.map(|s| match (nested, tool.waiting()) {
            (true, _) => s,
            _ if docked => s,
            (false, true) => self.attention_card().relative().p_3().child(flowing_border(p, SharedString::from(format!("ask-border-{}", tool.id)), 10., 1., reduce)).child(s),
            (false, false) => self.card().p_3().child(s),
        });
        let has_body =
            special.is_some() || preview_line.is_some() || detail.is_some() || steps.is_some() || result.is_some() || live.is_some() || permission.is_some() || preview.is_some();
        let body = has_body.then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(!nested, |d| d.pt(px(6.)))
                .when(nested, |d| d.pl(px(22.)).pb_1())
                .children(special)
                .children(preview_line)
                .children(preview)
                .children(detail)
                .children(steps)
                .children(result)
                .children(live)
                .children(permission)
        });
        // Card content fades in while moving down slightly; the reverse when closing.
        let body_id = SharedString::from(format!("tool-body-{}", tool.id));
        let body = body.map(|b| anim::popup(b, body_id, -6., exit));
        div().flex().flex_col().child(header).children(body)
    }

    /// Tool header on the timeline, like the VS Code extension: `Edit` **file.rs** `folder` on the left,
    /// summary (`+5 -1`, `No output`) on the right. The file name opens the file.
    fn tool_header(&self, tool: &Tool, task: Option<&agent_protocol::TaskUpdate>, diff: Option<&EditDiff>, cx: &Context<Self>) -> Stateful<Div> {
        let muted = self.color("descriptionForeground");
        let (mut primary, secondary, file) = tool_title(&tool.name, &tool.input, &self.cwd);
        // A workflow's input is its script; its task knows the name.
        if let Some(name) = task.and_then(|t| t.description.clone()).filter(|_| primary.is_empty()) {
            primary = name;
        }
        // File icon (icon theme) for tools with a file, tool kind icon for the others.
        let glyph = match &file {
            Some(path) => icons::file_icon(path).element(13.),
            None => icon(tool_glyph(&tool.name), 12., muted).into_any_element(),
        };
        let primary = match file {
            Some(path) => div()
                .id(SharedString::from(format!("tool-file-{}", tool.id)))
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.color("textLink.foreground"))
                .cursor_pointer()
                .hover(|s| s.underline())
                .child(primary)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(OpenFile { path: path.clone(), line: None, column: None });
                }))
                .into_any_element(),
            None => div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(primary).into_any_element(),
        };
        let (added, removed) = (self.color("gitDecoration.addedResourceForeground"), self.color("gitDecoration.deletedResourceForeground"));
        let reduce = cx.reduce_motion();
        let meta = match (diff, &tool.result) {
            // The +/- numbers and diffstat boxes lighting up one by one.
            (Some(d), _) if d.added + d.removed > 0 => {
                let (green, red) = diffstat_blocks(d.added, d.removed);
                let neutral = self.faint("foreground", 0.15);
                Some(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .font_family(self.mono.clone())
                        .when(d.added > 0, |e| e.child(div().text_color(added).child(format!("+{}", d.added))))
                        .when(d.removed > 0, |e| e.child(div().text_color(removed).child(format!("-{}", d.removed))))
                        .child(div().flex().gap(px(1.5)).ml(px(2.)).children((0..5).map(|i| {
                            let color = if i < green { added } else if i < green + red { removed } else { neutral };
                            self.appear(
                                div().size(px(7.)).rounded(px(2.)).bg(color),
                                SharedString::from(format!("diffstat-{}-{i}", tool.id)),
                                Animation::new(Duration::from_millis(520)).with_easing(anim::staggered(i as f32 * 0.1, 0.5)),
                                move |d, t| if reduce { d } else { d.opacity(t).mt(px(4. * (1. - t))) },
                            )
                        }))),
                )
            }
            _ if let Some(task) = task => {
                let failed = task.state == Some(agent_protocol::TaskState::Failed);
                let mut note = div();
                // The title is worth more than the numbers when space is short.
                note.style().flex_shrink = Some(12.);
                Some(note.min_w_0().truncate().text_color(if failed { self.color("errorForeground") } else { muted }).child(tasks::card_note(task)))
            }
            (None, Some((text, false))) if is_shell(&tool.name) && text.trim().is_empty() => Some(div().flex_none().text_color(muted).child("No output")),
            _ => None,
        };
        // Tool name as a badge.
        let fg = self.color("foreground");
        let failed = matches!(tool.result, Some((_, true)));
        let badge = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .h(px(19.))
            .px(px(6.))
            .rounded(px(6.))
            .text_size(self.fs(11.5))
            .font_weight(FontWeight::MEDIUM)
            .bg(if failed { self.faint("errorForeground", 0.14) } else { self.faint("foreground", 0.07) })
            .text_color(if failed { self.color("errorForeground") } else { fg })
            .child(glyph)
            .child(tool.name.clone());
        div()
            .id(SharedString::from(format!("tool-{}", tool.id)))
            .group(SharedString::from(format!("tool-head-{}", tool.id)))
            .flex()
            .items_center()
            .gap(px(7.))
            .min_h(px(23.))
            .mx(px(-5.))
            .px(px(5.))
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|s| s.bg(self.faint("list.hoverBackground", 0.6)))
            .active(|s| s.opacity(0.8))
            .child(badge)
            .child(primary)
            .when(!secondary.is_empty(), |d| d.child(div().min_w_0().truncate().text_size(self.fs(12.)).text_color(muted).child(secondary)))
            .child(div().flex_1())
            .children(meta.map(|m| m.text_size(self.fs(12.))))
    }

    /// Shell command card: an `IN` line (`$ command`, copy button on hover) and `OUT`
    /// (the output, or the tail of the streaming output); while running its border flows and a block
    /// cursor blinks at the end of the output.
    fn shell_card(&self, tool: &Tool, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let reduce = cx.reduce_motion();
        let running = tool.result.is_none();
        let output = match &tool.result {
            Some((text, error)) => Some((clip_lines_to(text.trim_end(), SHELL_LINES), *error)),
            None if !tool.live.trim().is_empty() => Some((tail_lines(&tool.live, LIVE_LINES), false)),
            None => None,
        }
        .filter(|(text, _)| !text.trim().is_empty());
        let label = |text: &'static str| div().flex_none().w(px(30.)).pt(px(2.)).text_size(self.fs(10.)).font_weight(FontWeight::BOLD).text_color(self.faint("descriptionForeground", 0.8)).child(text);
        let row = || div().flex().items_start().px_3().py(px(7.));
        let command = input_text(&tool.input);
        let caret = (running && self.busy && tool.permission.is_none() && !reduce).then(|| {
            div().flex_none().w(px(7.)).h(px(15.)).mt(px(1.)).rounded(px(1.)).bg(rgba(p.accent)).with_animation(
                SharedString::from(format!("shell-caret-{}", tool.id)),
                anim::looped(Duration::from_millis(1050)),
                |d, t| d.opacity(if t < 0.55 { 0.9 } else { 0.15 }),
            )
        });
        let has_out = output.is_some() || caret.is_some();
        let out = match output {
            Some((text, error)) => div()
                .flex()
                .flex_col()
                .gap_1()
                .text_color(if error { self.color("errorForeground") } else { self.color("editor.foreground") })
                .child(self.selectable(text, Vec::new()))
                .children(caret)
                .into_any_element(),
            // No output yet: just the cursor (running), or no OUT line.
            None => match caret {
                Some(c) => c.into_any_element(),
                None => div().into_any_element(),
            },
        };
        div()
            .group("shell-card")
            .relative()
            .rounded(px(10.))
            .overflow_hidden()
            .border_1()
            // While running its border is accented (static: an animated border layer would overlay the card content
            // with its shadow and force a re-render every frame).
            .border_color(if running && tool.permission.is_none() { Rgba { a: 0.55, ..rgba(p.accent) } } else { self.faint("widget.border", 0.7) })
            .bg(self.color("editorWidget.background"))
            .font_family(self.mono.clone())
            .text_size(self.code_fs(12.5))
            .child(
                // GPUI's content mask is rectangular: backgrounds touching the card border are rounded themselves
                // (card radius - border width), otherwise the corners stick out of the curve.
                row()
                    .bg(self.faint("foreground", 0.025))
                    .rounded_t(px(9.))
                    .when(!has_out, |d| d.rounded_b(px(9.)))
                    .child(label("IN"))
                    .child(div().flex_none().pr(px(7.)).text_color(rgba(p.accent)).font_weight(FontWeight::BOLD).child("$"))
                    .child(div().flex_1().min_w_0().child(self.selectable(clip_lines_to(&command, SHELL_LINES), Vec::new())))
                    .child(div().flex_none().mt(px(-3.)).mr(px(-6.)).child(self.copy_button(SharedString::from(format!("shell-copy-{}", tool.id)), "shell-card", command.clone(), cx))),
            )
            .when(has_out, |d| d.child(row().border_t_1().border_color(self.faint("widget.border", 0.5)).child(label("OUT")).child(div().flex_1().min_w_0().child(out))))
    }

    /// Edit/Write diff card: line numbers, +/- signs, syntax colors, and highlighting of changed
    /// words. Hunks that only add/delete use one column, replacements are side by side.
    /// Diff card: changed lines have a colored bar on the left edge, lines enter in sequence when the card
    /// appears, the separator between hunks names its line number, and a floating toolbar (open file, open
    /// diff) appears when the card is hovered. Truncated lines can be opened in full in the diff.
    fn render_diff_card(&self, tool: &Tool, diff: &EditDiff, cx: &Context<Self>) -> Div {
        let path = tool.input["file_path"].as_str().unwrap_or_default();
        let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
        let reduce = cx.reduce_motion();
        let border = self.faint("widget.border", 0.7);
        let muted = self.color("editorLineNumber.foreground");
        let hover = self.faint("list.hoverBackground", 0.55);
        let last = diff.hunks.iter().flat_map(|h| &h.rows).filter_map(|r| r.new.as_ref().or(r.old.as_ref())).map(|c| c.line + 1).max().unwrap_or(1);
        let number_w = px((last.ilog10() + 1) as f32 * 7.6 + 12.);
        // (line background, word background, sign, edge bar) per line kind.
        let added = ("diffEditor.insertedLineBackground", "diffEditor.insertedTextBackground", "+", "gitDecoration.addedResourceForeground");
        let removed = ("diffEditor.removedLineBackground", "diffEditor.removedTextBackground", "-", "gitDecoration.deletedResourceForeground");
        let half = |cell: Option<&edit_diff::Cell>, syntax: Vec<(Range<usize>, gpui::HighlightStyle)>, changed: bool, kind: (&'static str, &'static str, &'static str, &'static str)| -> Div {
            let Some(cell) = cell else { return div().flex_1().min_w_0().bg(self.color("diffEditor.diagonalFill")) };
            let (line_bg, text_bg, sign, bar) = kind;
            let marks = cell.marks.iter().map(|r| (r.clone(), gpui::HighlightStyle { background_color: Some(self.color(text_bg).into()), ..Default::default() }));
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .flex()
                .py(px(0.5))
                .map(|d| if changed { d.bg(self.color(line_bg)) } else { d.hover(|s| s.bg(hover)) })
                .when(changed, |d| d.child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(self.color(bar))))
                .child(div().flex_none().w(number_w).pr_2().text_right().text_color(muted).when(diff.numbered, |d| d.child((cell.line + 1).to_string())))
                .child(div().flex_none().w(px(14.)).text_color(if changed { self.color(bar) } else { muted }).child(if changed { sign } else { "" }))
                .child(div().flex_1().min_w_0().pr_2().child(self.selectable(cell.text.replace('\t', " "), gpui::combine_highlights(syntax, marks).collect())))
        };
        // Line order across the whole card, for the staggered entry delay (capped so long
        // cards don't wait long).
        let mut order = 0usize;
        let hunks: Vec<Div> = diff
            .hunks
            .iter()
            .enumerate()
            .map(|(h, hunk)| {
                let old = self.line_highlights(&ext, hunk.rows.iter().map(|r| r.old.as_ref()));
                let new = self.line_highlights(&ext, hunk.rows.iter().map(|r| r.new.as_ref()));
                let rows: Vec<AnyElement> = hunk
                    .rows
                    .iter()
                    .zip(old.into_iter().zip(new))
                    .enumerate()
                    .map(|(i, (r, (o, n)))| {
                        let row = match hunk.split {
                            true => div()
                                .flex()
                                .child(half(r.old.as_ref(), o, r.changed, removed))
                                .child(div().flex_none().w(px(1.)).bg(border))
                                .child(half(r.new.as_ref(), n, r.changed, added)),
                            // One column: new lines (additions/context), or deleted old lines.
                            false => match &r.new {
                                Some(_) => div().flex().child(half(r.new.as_ref(), n, r.changed, added)),
                                None => div().flex().child(half(r.old.as_ref(), o, r.changed, removed)),
                            },
                        };
                        let delay = order as f32 * 0.035;
                        order += 1;
                        match reduce || order > 12 {
                            true => row.into_any_element(),
                            false => self.appear(
                                row,
                                SharedString::from(format!("diff-row-{}-{h}-{i}", tool.id)),
                                Animation::new(Duration::from_millis(760)).with_easing(anim::staggered(delay, 0.4)),
                                |d, t| d.opacity(t),
                            ),
                        }
                    })
                    .collect();
                // Hunk separator: a dotted line with the starting line number of the next hunk.
                let first = hunk.rows.iter().find_map(|r| r.new.as_ref().or(r.old.as_ref())).map(|c| c.line + 1);
                let separator = (h > 0).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(20.))
                        .px_3()
                        .border_t_1()
                        .border_b_1()
                        .border_color(self.faint("widget.border", 0.5))
                        .bg(self.faint("foreground", 0.03))
                        .text_size(self.fs(11.))
                        .text_color(self.color("descriptionForeground"))
                        .child("⋯")
                        .when(diff.numbered, |d| d.children(first.map(|l| format!("line {l}"))))
                });
                div().flex().flex_col().children(separator).children(rows)
            })
            .collect();
        // Floating toolbar in the top right corner, appears when the card is hovered.
        let group = SharedString::from(format!("diff-card-{}", tool.id));
        let tool_button = |key: &str, glyph: Icon, tip: &str| {
            div()
                .id(SharedString::from(format!("diff-{key}-{}", tool.id)))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
                .active(|s| s.opacity(0.7))
                .child(icon(glyph, 13., self.color("foreground")))
                .tooltip(crate::workspace::tooltip(tip.to_string().into(), platform::default_ui_font().into(), &self.theme))
        };
        let file = (!path.is_empty()).then(|| Path::new(path).to_path_buf());
        let open_file = file.clone().map(|path| {
            tool_button("open", Icon::File, "Open File").on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(OpenFile { path: path.clone(), line: None, column: None });
            }))
        });
        let open_diff = tool.has_diff().then(|| {
            let id = tool.id.clone();
            tool_button("open-diff", Icon::Split, "Open Diff").on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_diff(&id, cx);
            }))
        });
        let toolbar = (open_file.is_some() || open_diff.is_some()).then(|| {
            div()
                .absolute()
                .top(px(5.))
                .right(px(5.))
                .flex()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(8.))
                .border_1()
                .border_color(self.faint("widget.border", 0.8))
                .bg(self.color("editorWidget.background"))
                .shadow(vec![gpui::BoxShadow {
                    color: gpui::black().opacity(0.25),
                    offset: gpui::point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .opacity(0.)
                .group_hover(group.clone(), |s| s.opacity(1.))
                .children(open_file)
                .children(open_diff)
        });
        // Truncated lines: a link to open the full diff (if any).
        let footer = (diff.hidden > 0).then(|| {
            let text = format!("{} more lines", diff.hidden);
            let link = self.color("textLink.foreground");
            let base = div()
                .id(SharedString::from(format!("diff-more-{}", tool.id)))
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .py(px(5.))
                .border_t_1()
                .border_color(border)
                .bg(self.faint("foreground", 0.03))
                .rounded_b(px(9.))
                .font_family(self.chat_font.clone())
                .text_size(self.fs(12.))
                .text_color(self.color("descriptionForeground"));
            match tool.has_diff() {
                true => {
                    let id = tool.id.clone();
                    base.cursor_pointer()
                        .hover(move |s| s.text_color(link).bg(self.faint("textLink.foreground", 0.08)))
                        .child(icon(Icon::ChevronDown, 12., self.color("descriptionForeground")))
                        .child(format!("Show {text} in diff"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_diff(&id, cx);
                        }))
                }
                false => base.child(format!("… {text}")),
            }
        });
        div()
            .group(group)
            .relative()
            .child(
                div()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(border)
                    .bg(self.color("editor.background"))
                    .font_family(self.mono.clone())
                    .text_size(self.code_fs(12.5))
                    // 6 px: the first/last line (background + edge bar) sits under the corner
                    // curve (remainder < 1 px), because GPUI's content mask is rectangular.
                    .child(div().py(px(6.)).children(hunks))
                    .children(footer),
            )
            .children(toolbar)
    }

    /// Syntax colors per line for consecutive line slices (empty lines for `None`),
    /// colored as one block so multi-line constructs stay readable.
    fn line_highlights<'a>(&self, ext: &str, cells: impl Iterator<Item = Option<&'a edit_diff::Cell>>) -> Vec<Vec<(Range<usize>, gpui::HighlightStyle)>> {
        let lines: Vec<String> = cells.map(|c| c.map_or_else(String::new, |c| c.text.replace('\t', " "))).collect();
        let highlights = if ext.is_empty() { Vec::new() } else { self.code_highlights(ext, &lines.join("\n")) };
        edit_diff::split_by_line(&lines, highlights)
    }

    /// `TodoWrite` task list: empty circle, in progress, or done (struck through).
    fn render_todos(&self, id: &str, input: &Value) -> Div {
        let muted = self.color("descriptionForeground");
        let (done, active) = (self.color("gitDecoration.addedResourceForeground"), self.color("focusBorder"));
        let check = self.color("button.foreground");
        let todos = input["todos"].as_array().cloned().unwrap_or_default();
        let finished = todos.iter().filter(|t| t["status"] == "completed").count();
        let progress = if todos.is_empty() { 0. } else { finished as f32 / todos.len() as f32 };
        // Progress bar: its width slides to the new value each time the list is updated.
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(self.fs(12.))
            .text_color(muted)
            .child(div().flex_1().h(px(4.)).rounded_full().bg(self.color("toolbar.activeBackground")).child(
                div().h_full().rounded_full().bg(done).with_spring(
                    SharedString::from(format!("todo-progress-{id}")),
                    SpringAnimation::new(anim::SPRING).to(progress),
                    |d, p| d.w(relative(p.clamp(0., 1.))),
                ),
            ))
            .child(format!("{finished}/{}", todos.len()));
        div().flex().flex_col().gap_1().child(bar).children(todos.into_iter().map(|todo| {
            let status = todo["status"].as_str().unwrap_or_default();
            let marker = div().flex().flex_none().items_center().justify_center().size(px(15.)).rounded_full();
            let marker = match status {
                "completed" => marker.bg(done).child(icon(Icon::Check, 10., check)),
                "in_progress" => marker.border_2().border_color(active).child(div().size(px(4.)).rounded_full().bg(active)),
                _ => marker.border_1().border_color(muted),
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(marker)
                .child(
                    div()
                        .min_w_0()
                        .child(todo["content"].as_str().unwrap_or_default().to_string())
                        .text_size(self.fs(13.))
                        .when(status == "completed", |d| d.text_color(muted).line_through())
                        .when(status == "in_progress", |d| d.font_weight(FontWeight::BOLD)),
                )
        }))
    }

    /// `ExitPlanMode` plan as markdown, plus follow-up choices if still waiting for an answer.
    fn render_plan(&self, tool: &Tool, cx: &Context<Self>) -> Div {
        let plan = div()
            .rounded(px(8.))
            .border_1()
            .border_color(self.faint("widget.border", 0.6))
            .bg(self.color("editor.background"))
            .px_4()
            .py_3()
            .child(self.render_markdown(&format!("plan-{}", tool.id), &tool.plan, cx));
        // Mode after the plan is approved: Codex "Agent" edits without asking, "Read only" asks for permission.
        let (auto, manual) = match self.agent {
            Agent::Claude => ("acceptEdits", "default"),
            Agent::Codex => (codex::MODE_AUTO, codex::MODE_READ_ONLY),
            Agent::Gemini => (gemini_chat::MODE_ACCEPT_EDITS, gemini_chat::MODE_DEFAULT),
        };
        let choices: [(&str, &'static str, Option<&'static str>); 3] = [
            ("auto", "Yes, and auto-accept edits", Some(auto)),
            ("manual", "Yes, and manually approve edits", Some(manual)),
            ("keep", "No, keep planning", None),
        ];
        let ask = tool.permission.is_some().then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Would you like to proceed with this plan?"))
                .child(div().flex().flex_wrap().gap_2().children(choices.into_iter().enumerate().map(|(i, (key, label, mode))| {
                    let id = tool.id.clone();
                    self.button(SharedString::from(format!("plan-{key}-{}", tool.id)), label, i == 0, cx, move |this, cx| {
                        this.decide_plan(&id, mode, cx)
                    })
                })))
        });
        div().flex().flex_col().gap_2().child(plan).children(ask)
    }

    /// Unanswered `AskUserQuestion` card: one question per step (stepper on top
    /// to jump/see progress), its options (single or multiple choice), then Back/Next/Submit.
    fn render_questions(&self, tool: &Tool, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let muted = self.color("descriptionForeground");
        let (border, focus, hover) = (self.faint("widget.border", 0.7), self.color("focusBorder"), self.color("list.hoverBackground"));
        let (fill, check) = (rgba(p.accent), rgba(p.on_accent));
        let (selected_border, selected_bg) = (self.tint("widget.border", 0.75), self.tint("editorWidget.background", 0.1));
        let (badge_bg, badge_fg) = (self.tint("badge.background", 0.6), self.color("badge.foreground"));
        let track = self.color("toolbar.activeBackground");
        let reduce = cx.reduce_motion();
        let questions = tool.input["questions"].as_array().cloned().unwrap_or_default();
        let total = questions.len();
        let step = tool.step.min(total.saturating_sub(1));
        let others = self.other_answers(tool, cx);
        let answered: Vec<bool> = questions
            .iter()
            .enumerate()
            .map(|(qi, q)| question_answer(q, tool.picked.get(qi).map_or(&[][..], Vec::as_slice), &others[qi]).is_some())
            .collect();
        let ready = answered.iter().all(|&a| a);
        let last = step + 1 >= total;
        let Some(q) = questions.get(step) else { return div() };

        // Stepper: one segment per question, gradient-filled if answered; the active one
        // is elongated. Clicking a segment = jump to that question.
        let stepper = (total > 1).then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex().flex_1().gap_1().children((0..total).map(|i| {
                    let id = tool.id.clone();
                    let current = i == step;
                    div()
                        .id(SharedString::from(format!("q-seg-{}-{i}", tool.id)))
                        .flex_1()
                        .py(px(4.))
                        .cursor_pointer()
                        .child(
                            div()
                                .h(px(3.))
                                .rounded_full()
                                .bg(track)
                                .overflow_hidden()
                                .when(answered[i] || current, |d| {
                                    d.child(div().h_full().rounded_full().bg(accent_gradient(p, 90., if answered[i] { 1. } else { 0.45 })).with_spring(
                                        SharedString::from(format!("q-seg-fill-{}-{i}", tool.id)),
                                        SpringAnimation::new(anim::SPRING).to(if answered[i] { 1. } else { 0.4 }),
                                        move |d, t| d.w(gpui::relative(if reduce { 1. } else { t.clamp(0., 1.) })),
                                    ))
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.go_step(&id, i, cx)))
                })))
                .child(div().flex_none().text_size(self.fs(11.)).text_color(muted).child(format!("{} / {total}", step + 1)))
        });

        let multi = q["multiSelect"] == true;
        let picked = tool.picked.get(step).cloned().unwrap_or_default();
        let mut options = q["options"].as_array().cloned().unwrap_or_default();
        // Like the CLI and the extension: there is always an own-answer option.
        let other_index = options.len();
        options.push(json!({"label": "Other", "description": "Type your own answer"}));
        let other_input = tool.other.get(step).cloned().flatten().filter(|_| picked.contains(&other_index));
        let submit_other = tool.id.clone();
        let qi = step;
        let body = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(q["header"].as_str().map(|h| {
                        div().flex_none().px_1p5().rounded(px(4.)).bg(badge_bg).text_color(badge_fg).text_size(self.fs(11.)).child(h.to_string())
                    }))
                    .child(div().min_w_0().font_weight(FontWeight::BOLD).child(q["question"].as_str().unwrap_or_default().to_string())),
            )
            .when(multi, |d| d.child(div().text_size(self.fs(12.)).text_color(muted).child("Select all that apply")))
            .children(options.iter().enumerate().map(|(oi, o)| {
                let on = picked.contains(&oi);
                let id = tool.id.clone();
                let marker = div().flex().flex_none().items_center().justify_center().mt(px(3.)).size(px(14.)).border_1();
                let marker = if multi { marker.rounded(px(3.)) } else { marker.rounded_full() };
                let marker = match on {
                    true => marker.border_color(fill).bg(fill).child(icon(Icon::Check, 10., check)),
                    false => marker.border_color(muted),
                };
                let row = div()
                    .id(SharedString::from(format!("q-{}-{qi}-{oi}", tool.id)))
                    .flex()
                    .items_start()
                    .gap_2()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if on { selected_border } else { border })
                    .when(on, |d| {
                        d.bg(selected_bg).shadow(vec![gpui::BoxShadow {
                            color: Rgba { a: 0.18, ..fill }.into(),
                            offset: gpui::point(px(0.), px(1.)),
                            blur_radius: px(6.),
                            spread_radius: px(0.),
                            inset: false,
                        }])
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover).border_color(selected_border))
                    .active(|s| s.opacity(0.85))
                    .child(marker)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(o["label"].as_str().unwrap_or_default().to_string())
                            .children(o["description"].as_str().filter(|t| !t.is_empty()).map(|t| div().text_size(self.fs(12.)).text_color(muted).child(t.to_string()))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(input) = this.pick(&id, qi, oi, cx) {
                            window.focus(&input.focus_handle(cx), cx);
                        }
                    }));
                // Options enter in sequence each time the question changes.
                let delay = (oi as f32 * 0.09).min(0.5);
                self.appear(
                    row,
                    SharedString::from(format!("q-in-{}-{qi}-{oi}", tool.id)),
                    Animation::new(Duration::from_millis(380)).with_easing(anim::staggered(delay, 0.5)),
                    move |d, t| if reduce { d } else { d.opacity(t).ml(px(10. * (1. - t))) },
                )
            }))
            .children(other_input.map(|input| {
                div()
                    .ml(px(22.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(focus)
                    .bg(self.color("input.background"))
                    // Enter in this field continues/sends the answers, not the message in the composer.
                    .on_action(cx.listener(move |this, _: &Newline, _, cx| {
                        cx.stop_propagation();
                        this.advance(&submit_other, cx);
                    }))
                    .child(div().h(px(self.line_height)).overflow_hidden().child(input))
            }));
        let body = self.appear(
            body,
            SharedString::from(format!("q-step-{}-{qi}", tool.id)),
            Animation::new(Duration::from_millis(240)).with_easing(anim::ease_out_cubic),
            move |d, t| if reduce { d } else { d.opacity(t).pl(px(14. * (1. - t))) },
        );

        let (back, next, skip, cancel) = (tool.id.clone(), tool.id.clone(), tool.id.clone(), tool.id.clone());
        let next_ready = if last { ready } else { answered[step] };
        // Close = cancel the question and stop the agent's turn (Skip only declines to answer).
        let close = div()
            .id(SharedString::from(format!("q-close-{}", tool.id)))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
            .active(|s| s.opacity(0.7))
            .child(icon(Icon::X, 14., muted))
            .tooltip(crate::workspace::tooltip(format!("Cancel and stop {}", self.agent.short()).into(), platform::default_ui_font().into(), &self.theme))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.decide(&cancel, false, false, cx);
                this.interrupt(cx);
            }));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().items_center().gap_2().child(div().flex_1().children(stepper)).child(close))
            .child(body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(step > 0, |d| {
                        d.child(self.button(SharedString::from(format!("back-{}", tool.id)), "Back", false, cx, move |this, cx| this.go_step(&back, step - 1, cx)))
                    })
                    .child(self.button(SharedString::from(format!("next-{}", tool.id)), if last { "Submit" } else { "Next" }, next_ready, cx, move |this, cx| {
                        this.advance(&next, cx)
                    }))
                    .child(div().flex_1())
                    .child(self.button(SharedString::from(format!("skip-{}", tool.id)), "Skip", false, cx, move |this, cx| {
                        this.decide(&skip, false, false, cx)
                    })),
            )
    }

    /// Answered `AskUserQuestion` card: each question with its answer.
    fn render_answers(&self, input: &Value) -> Div {
        let muted = self.color("descriptionForeground");
        let (badge_bg, badge_fg) = (self.color("badge.background"), self.color("badge.foreground"));
        let answered = self.color("gitDecoration.addedResourceForeground");
        div().flex().flex_col().gap_2().pl(px(15.)).children(input["questions"].as_array().into_iter().flatten().map(|q| {
            let question = q["question"].as_str().unwrap_or_default();
            let answer = input["answers"][question].as_str().unwrap_or("(no answer)");
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .children(q["header"].as_str().map(|h| {
                            div().flex_none().px_1p5().rounded(px(4.)).bg(badge_bg).text_color(badge_fg).text_size(self.fs(11.)).child(h.to_string())
                        }))
                        .child(div().min_w_0().text_color(muted).child(question.to_string())),
                )
                .child(div().flex().items_center().gap_1p5().child(icon(Icon::Check, 12., answered)).child(answer.to_string()))
        }))
    }

    /// Rewind button in the corner of user message `index` (appears on hover) and its choices.
    fn render_rewind(&self, index: usize, cx: &Context<Self>) -> (Stateful<Div>, Option<Div>) {
        let muted = self.color("descriptionForeground");
        let button = div()
            .id(SharedString::from(format!("rewind-{index}")))
            .absolute()
            .top(px(6.))
            .right(px(6.))
            .p_1()
            .rounded(px(4.))
            .opacity(0.)
            .group_hover("user-message", |s| s.opacity(1.))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("list.hoverBackground")))
            .child(icon(Icon::History, 14., muted))
            .tooltip(crate::workspace::tooltip("Rewind to before this message".into(), platform::default_ui_font().into(), &self.theme))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.rewinding = (this.rewinding != Some(index)).then_some(index);
                cx.notify();
            }));
        let options = (self.rewinding == Some(index)).then(|| {
            let row = |name: &str, title: &str, detail: &str, code: bool, conversation: bool| {
                self.menu_row(format!("rewind-{name}-{index}").into(), false, None, (title.into(), detail.into()), cx, move |this, cx| {
                    this.rewind(index, code, conversation, cx)
                })
            };
            // Codex does not store file checkpoints: only the conversation can be restored.
            let code = self.agent == Agent::Claude;
            self.popup()
                .when(code, |d| d.child(row("both", "Rewind conversation and code", "Restore files and remove this message and everything after it", true, true)))
                .child(row("chat", "Rewind conversation only", "Keep files as they are now", false, true))
                .when(code, |d| d.child(row("code", "Restore code only", "Keep the conversation", true, false)))
        });
        (button, options)
    }

    /// `index` = position in `entries` (`None` for a still-queued message).
    /// Status dot of a timeline entry: text dim, tool green/red after finishing, pulsing
    /// while running (agent accent) or waiting for permission (yellow).
    fn status_color(&self, status: Status) -> Rgba {
        match status {
            Status::Text => self.faint("foreground", 0.75),
            Status::Thinking => self.faint("descriptionForeground", 0.8),
            Status::Running => rgba(self.palette().accent),
            Status::Waiting => self.color("editorWarning.foreground"),
            Status::Done => self.color("gitDecoration.addedResourceForeground"),
            Status::Failed => self.color("errorForeground"),
        }
    }

    /// Status dot of a timeline entry (`key` = stable entry id). Running/waiting while the agent
    /// works: a breathing core with one radar ring; done/failed: the dot "pops" once (failed
    /// glows red); thinking: an empty ring, breathing while `live` (streaming).
    /// Repeating animations force a re-render of the whole chat every frame, so only while `busy`.
    fn timeline_dot(&self, key: &str, status: Status, live: bool, cx: &Context<Self>) -> AnyElement {
        const D: f32 = 7.;
        let color = self.status_color(status);
        let reduce = cx.reduce_motion();
        let id = |part: &str| SharedString::from(format!("dot-{part}-{key}"));
        // Round element in the center of the dot box with diameter `s`.
        let centered = |d: Div, s: f32| {
            let o = (D - s) / 2.;
            d.top(px(o)).left(px(o)).size(px(s.max(0.)))
        };
        let breath = move |d: Div, t: f32| d.opacity(if reduce { 1. } else { 0.5 + 0.5 * (1. - (2. * t - 1.).abs()) });
        let active = matches!(status, Status::Running | Status::Waiting) && self.busy;
        let ping = (active && !reduce).then(|| {
            div().absolute().rounded_full().border_1().border_color(color).with_animation(
                id("ping"),
                anim::looped(Duration::from_millis(1800)).with_easing(anim::staggered(0., 0.6)),
                move |d, t| centered(d, D + 12. * t).opacity(0.75 * (1. - t)),
            )
        });
        let core = div().absolute().rounded_full();
        let core = match status {
            Status::Done | Status::Failed => {
                let glow: gpui::Hsla = color.into();
                let core = core.bg(color).when(status == Status::Failed, |d| {
                    d.shadow(vec![gpui::BoxShadow { color: glow.opacity(0.55), offset: gpui::point(px(0.), px(0.)), blur_radius: px(6.), spread_radius: px(0.), inset: false }])
                });
                self.appear(core, id("pop"), Animation::new(Duration::from_millis(420)), move |d, t| centered(d, if reduce { D } else { D * anim::ease_out_back(t) }))
            }
            Status::Thinking => {
                let ring = centered(core, D).border_1().border_color(color);
                match live {
                    true => ring.with_animation(id("think"), anim::looped(Duration::from_millis(1400)), breath).into_any_element(),
                    false => ring.into_any_element(),
                }
            }
            _ => {
                let dot = centered(core, D).bg(color);
                match active {
                    true => dot.with_animation(id("breath"), anim::looped(Duration::from_millis(1600)), breath).into_any_element(),
                    false => dot.into_any_element(),
                }
            }
        };
        div().relative().flex_none().size(px(D)).children(ping).child(core).into_any_element()
    }

    /// Timeline row: dot on the left, content on the right. The line connects to the dot before (`prev`)
    /// and after (`next` = color of the next dot + whether that tool is running), with
    /// a small gap around the dot. The segment to the next dot is a gradient from this dot's color to
    /// that dot's color; if that dot is running, a flash of light flows down to it.
    /// `entries` = the list `entry` is in: the chat, or the steps of a subagent.
    fn timeline_row(&self, entries: &[Entry], i: usize, entry: &Entry, body: AnyElement, cx: &Context<Self>) -> Div {
        const GAP: f32 = 5.5;
        let status = self.status_of(entry);
        let key = &match entry {
            Entry::Tool(t) => t.id.clone(),
            _ => i.to_string(),
        };
        let prev = i > 0 && entries.get(i - 1).is_some_and(on_timeline);
        let next = entries.get(i + 1).filter(|n| on_timeline(n)).map(|n| {
            let s = self.status_of(n);
            (self.status_color(s), s == Status::Running)
        });
        let live = self.busy && i + 1 == entries.len();
        let (color, dot) = (self.status_color(status), self.timeline_dot(key, status, live, cx));
        let reduce = cx.reduce_motion();
        let soft = |c: Rgba| Rgba { a: c.a * 0.45, ..c };
        let rail = || div().absolute().left(px(3.)).w(px(1.)).rounded_full();
        let upper = prev.then(|| rail().top_0().h(px(TIMELINE_DOT_Y - GAP)).bg(soft(color)));
        let lower = next.map(|(to, _)| {
            rail()
                .top(px(TIMELINE_DOT_Y + GAP))
                .bottom(px(-ENTRY_GAP))
                .bg(gpui::linear_gradient(180., gpui::linear_color_stop(soft(color), 0.), gpui::linear_color_stop(soft(to), 1.)))
        });
        let comet = next.filter(|(_, flow)| *flow && self.busy && !reduce).map(|(to, _)| {
            let glow: gpui::Hsla = to.into();
            div().absolute().left(px(1.5)).w(px(4.)).top(px(TIMELINE_DOT_Y + GAP)).bottom(px(-(ENTRY_GAP + TIMELINE_DOT_Y - GAP))).overflow_hidden().child(
                div()
                    .absolute()
                    .left(px(1.5))
                    .w(px(1.))
                    .h(px(22.))
                    .rounded_full()
                    .bg(gpui::linear_gradient(180., gpui::linear_color_stop(Rgba { a: 0., ..to }, 0.), gpui::linear_color_stop(to, 1.)))
                    .shadow(vec![gpui::BoxShadow { color: glow.opacity(0.8), offset: gpui::point(px(0.), px(0.)), blur_radius: px(3.), spread_radius: px(0.), inset: false }])
                    .with_animation(SharedString::from(format!("comet-{key}")), anim::looped(Duration::from_millis(1300)).with_easing(anim::ease_out_cubic), |d, t| {
                        d.top(relative(-0.4 + 1.4 * t))
                    }),
            )
        });
        div()
            .relative()
            .flex()
            .gap(px(10.))
            .children(upper)
            .children(lower)
            .children(comet)
            .child(div().flex_none().w(px(7.)).h(px(2. * TIMELINE_DOT_Y)).flex().items_center().child(dot))
            .child(div().flex_1().min_w_0().child(body))
    }

    fn render_entry(&self, index: Option<usize>, entry: &Entry, cx: &Context<Self>) -> AnyElement {
        let p = self.palette();
        match entry {
            Entry::User { text, files, context, images, uuid } => {
                let rewind = index.filter(|_| uuid.is_some() && !self.busy && self.previewing.is_none() && self.agent.supports(Action::Rewind)).map(|i| self.render_rewind(i, cx));
                let (button, options) = rewind.map_or((None, None), |(b, o)| (Some(b), o));
                // A box as wide as the chat column with an accent tint, text on the left (like the VS Code extension).
                let bubble = div()
                    .relative()
                    .group("user-message")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px(px(14.))
                    .py(px(9.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(self.tint("input.border", 0.25))
                    .bg(self.tint("input.background", 0.09))
                    .children(context.clone().map(|label| {
                        let muted = self.color("descriptionForeground");
                        div().flex().items_center().gap_1().text_size(self.fs(12.)).text_color(muted).child(icon(Icon::File, 12., muted)).child(label)
                    }))
                    .when(!files.is_empty(), |d| {
                        let key = format!("sent-file-{}", index.unwrap_or(usize::MAX));
                        d.child(div().flex().flex_wrap().gap_1p5().py(px(3.)).children(files.iter().map(|f| self.file_chip(&key, f, None, cx))))
                    })
                    .when(!images.is_empty(), |d| {
                        let at = index.unwrap_or(usize::MAX);
                        d.child(div().flex().flex_wrap().gap_2().children(images.iter().enumerate().map(|(i, image)| self.image_button(SharedString::from(format!("sent-image-{at}-{i}")), image, 96., cx))))
                    })
                    .when(!text.is_empty(), |d| d.child(div().pr_6().cursor(gpui::CursorStyle::IBeam).child(self.selectable(text.clone(), Vec::new()))))
                    .children(button);
                div().flex().flex_col().gap_1().child(bubble).children(options.map(|o| o.w_full())).into_any_element()
            }
            Entry::ModelSwitch(model) => div()
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .child(model_wave(p, false, cx.reduce_motion()))
                .child(div().flex_none().text_size(self.fs(12.)).text_color(rgba(p.accent)).child(format!("Switched to {model}")))
                .child(model_wave(p, true, cx.reduce_motion()))
                .into_any_element(),
            Entry::Notice(text) => div()
                .flex()
                .justify_center()
                .child(
                    // Long text (Codex warnings) wraps within the chat width.
                    div()
                        .max_w_full()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded(px(11.))
                        .bg(self.faint("toolbar.activeBackground", 0.7))
                        .text_size(self.fs(12.))
                        .text_color(self.color("descriptionForeground"))
                        .child(text.clone()),
                )
                .into_any_element(),
            Entry::Text { text, blocks } => {
                let id = format!("text-{}", index.unwrap_or(usize::MAX));
                // The action row appears on hover, except while the answer is still streaming.
                let streaming = self.busy && index.is_some_and(|i| i + 1 == self.entries.len());
                div()
                    .group("assistant-message")
                    .flex()
                    .flex_col()
                    .child(self.render_markdown(&id, blocks, cx))
                    .when(!streaming, |d| {
                        d.child(
                            div()
                                .flex()
                                .justify_end()
                                // Only answers in the chat can be found again.
                                .children(index.and_then(|_| self.bookmark_button(format!("{id}-bookmark").into(), "assistant-message", text, cx)))
                                .child(self.copy_button(format!("{id}-copy").into(), "assistant-message", text.clone(), cx)),
                        )
                    })
                    .into_any_element()
            }
            Entry::Thinking(text) => {
                let muted = self.color("descriptionForeground");
                let reduce = cx.reduce_motion();
                // Shimmering label while the thinking is still streaming (last entry while working).
                let live = self.busy && index.is_some_and(|i| i + 1 == self.entries.len());
                let label = div().flex().items_center().gap_1p5().text_size(self.fs(11.5)).font_weight(FontWeight::MEDIUM).text_color(muted).child(icon(Icon::Zap, 11., muted)).child("Thinking");
                let label = match live && !reduce {
                    true => label
                        .with_animation(SharedString::from(format!("thinking-{}", index.unwrap_or(usize::MAX))), anim::looped(Duration::from_millis(2000)), move |d, t| {
                            d.text_color(anim::mix(muted, flow_color(p, t), 0.8 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos())))
                        })
                        .into_any_element(),
                    false => label.into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label)
                    .child(div().text_size(self.fs(12.5)).italic().text_color(muted).cursor(gpui::CursorStyle::IBeam).child(self.selectable(text.clone(), Vec::new())))
                    .into_any_element()
            }
            Entry::Tool(tool) => self.render_tool(tool, false, cx).into_any_element(),
            Entry::Error(text) => {
                let error = self.color("errorForeground");
                let reduce = cx.reduce_motion();
                let card = div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(self.faint("errorForeground", 0.45))
                    .bg(self.faint("errorForeground", 0.08))
                    .child(div().pt(px(2.)).child(icon(Icon::CircleX, 14., error)))
                    .child(div().flex_1().min_w_0().text_color(error).cursor(gpui::CursorStyle::IBeam).child(self.selectable(text.clone(), Vec::new())));
                // Shakes once when it appears so it gets noticed.
                self.appear(card, SharedString::from(format!("error-shake-{}", index.unwrap_or(usize::MAX))), Animation::new(Duration::from_millis(480)), move |d, t| {
                    let x = if reduce { 0. } else { (t * std::f32::consts::TAU * 3.).sin() * 5. * (1. - t) };
                    d.ml(px(x)).mr(px(-x))
                })
            }
        }
    }

    /// Start screen: logo, account, prompt suggestions, quota, and recent sessions in this project. Each section
    /// enters in turn (stagger).
    fn render_welcome(&self, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let accent = rgba(p.accent);
        let glow = |a: f32| Rgba { a, ..accent };
        let reduce = cx.reduce_motion();
        let now = unix_now();
        let enter = |id: &'static str, delay: f32, el: Div| {
            el.with_animation(id, Animation::new(Duration::from_millis(720)).with_easing(anim::staggered(delay, 0.45)), move |d, t| {
                let t = if reduce { 1. } else { t };
                d.opacity(t).mt(px(12. * (1. - t)))
            })
        };
        // Agent logo on a bright gradient tile (same as the primary button) with a halo behind it.
        // The logo itself is not rotated/changed so it stays as the original.
        let halo: gpui::Hsla = accent.into();
        let logo = div()
            .relative()
            .size(px(84.))
            .flex()
            .items_center()
            .justify_center()
            // Static halo (it used to breathe endlessly = 20 frames/second for the whole window while idle).
            .child(div().absolute().top(px(10.)).left(px(10.)).size(px(64.)).rounded(px(22.)).bg(accent_gradient(p, 135., 0.20)).shadow(vec![gpui::BoxShadow {
                color: halo.opacity(0.34),
                offset: gpui::point(px(0.), px(4.)),
                blur_radius: px(23.),
                spread_radius: px(2.),
                inset: false,
            }]))
            .child(
                div()
                    .size(px(60.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(18.))
                    .border_1()
                    .border_color(glow(0.55))
                    .bg(self.color("editor.background"))
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(18.))
                            .bg(Rgba { a: 0.10, ..rgba(p.accent) })
                            .child(self.agent.color_logo(32.)),
                    ),
            );
        let hero = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .child(logo)
            .child(div().pt_1().text_size(self.fs(21.)).font_weight(FontWeight::BOLD).text_color(fg).child(self.agent.name()))
            .child(div().text_color(muted).child(match &self.account {
                Some(a) => a.clone(),
                None => "Your AI pair programmer, right in the editor.".into(),
            }))
            .when(self.account.is_none() && self.initialized, |d| {
                d.child(div().pt_2().child(self.button("welcome-signin", "Sign in", true, cx, |this, cx| this.open_sign_in(cx))))
            });
        // Prompt suggestions: a click fills the composer (can be edited before sending).
        let (border, hover_border) = (self.faint("widget.border", 0.8), self.tint("widget.border", 0.75));
        let (card_bg, hover_bg) = (self.color("editorWidget.background"), self.tint("editorWidget.background", 0.07));
        let suggestions = div().w_full().flex().flex_wrap().gap_2().children(SUGGESTIONS.iter().enumerate().map(|(i, (glyph, title, prompt))| {
            div()
                .id(("suggestion", i))
                .flex_1()
                .min_w(px(200.))
                .flex()
                .items_center()
                .gap_2p5()
                .px_3()
                .py(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .cursor_pointer()
                .hover(move |s| s.border_color(hover_border).bg(hover_bg))
                .active(|s| s.opacity(0.85))
                .child(div().flex().flex_none().items_center().justify_center().size(px(28.)).rounded(px(8.)).map(|d| match p.spectrum {
                    Some(s) => d.bg(rgba(s.fill[i % 4])),
                    None => d.bg(button_gradient(p)),
                }).child(icon(*glyph, 14., rgba(p.on_accent))))
                .child(div().min_w_0().text_color(fg).text_size(self.fs(13.)).child(*title))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.input.update(cx, |v, cx| v.set_text(prompt, cx));
                    window.focus(&this.input.focus_handle(cx), cx);
                }))
        }));
        // Subscription quota as a meter that fills when it appears; yellow/red when nearly used up.
        let meter = |id: &'static str, label: &str, w: Option<UsageWindow>| {
            w.map(|w| {
                // A reset time that has already passed shows 0% right away.
                let percent = w.percent_at(now);
                let part = (percent as f32 / 100.).clamp(0., 1.);
                let bar = match percent {
                    p if p >= 90. => div().bg(self.color("errorForeground")),
                    p if p >= 75. => div().bg(self.color("editorWarning.foreground")),
                    _ => accent_bar(div(), p),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().flex_1().text_color(fg).child(label.to_string()))
                            .child(div().text_size(self.fs(12.)).text_color(muted).child(format!("resets {}", reset_time(w.resets_at, now))))
                            .child(div().w(px(38.)).flex().justify_end().font_weight(FontWeight::SEMIBOLD).text_color(fg).child(format!("{percent:.0}%"))),
                    )
                    .child(div().h(px(6.)).rounded_full().bg(self.color("toolbar.activeBackground")).child(bar.h_full().rounded_full().with_animation(
                        id,
                        Animation::new(Duration::from_millis(900)).with_easing(anim::ease_out_cubic),
                        move |d, t| d.w(relative(part * if reduce { 1. } else { t })),
                    )))
            })
        };
        let meters: Vec<Div> = [meter("usage-5h", "Session (5 hr)", self.usage.five_hour), meter("usage-7d", "Weekly (7 day)", self.usage.seven_day)].into_iter().flatten().collect();
        let usage = (!meters.is_empty()).then(|| div().w_full().flex().flex_col().gap_3().p_4().rounded(px(12.)).border_1().border_color(border).bg(card_bg).children(meters));
        let section = |title: &'static str| div().px_1().pb_1().text_size(self.fs(11.)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child(title.to_uppercase());
        let row_hover = self.faint("list.hoverBackground", 0.8);
        let recent = (!self.history.is_empty()).then(|| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(section("Recent conversations"))
                .children(self.history.iter().take(RECENT_LIMIT).map(|info| {
                    let session = info.clone();
                    div()
                        .id(SharedString::from(format!("history-{}", info.id)))
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_2()
                        .py(px(7.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(row_hover))
                        .child(icon(Icon::History, 14., muted))
                        .child(div().flex_1().min_w_0().truncate().text_color(fg).child(info.title.clone()))
                        .child(div().flex_none().text_size(self.fs(12.)).text_color(muted).child(ago(info.modified)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.resume(session.clone(), cx);
                            window.focus(&this.input.focus_handle(cx), cx);
                        }))
                }))
                .when(self.history.len() > RECENT_LIMIT, |d| {
                    d.child(
                        div()
                            .id("history-all")
                            .px_2()
                            .py(px(6.))
                            .rounded(px(8.))
                            .text_size(self.fs(12.5))
                            .text_color(self.color("textLink.foreground"))
                            .cursor_pointer()
                            .hover(move |s| s.bg(row_hover))
                            .child(format!("View all {} conversations", self.history.len()))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_menu(Menu::History, cx);
                                window.focus(&this.input.focus_handle(cx), cx);
                            })),
                    )
                })
        });
        div()
            .w_full()
            .max_w(px(600.))
            .mx_auto()
            .flex()
            .flex_col()
            .items_center()
            .gap_5()
            .pt(px(28.))
            .pb_2()
            .child(enter("welcome-hero", 0., hero))
            .child(match self.render_setup(cx) {
                Some(setup) => enter("welcome-setup", 0.15, setup),
                None => enter("welcome-suggest", 0.15, div().w_full().flex().flex_col().child(section("Get started")).child(suggestions)),
            })
            .children(usage.map(|u| enter("welcome-usage", 0.3, u)))
            .children(recent.map(|r| enter("welcome-recent", 0.42, r)))
    }

    /// Suggestions for the `@file` or `/command` being typed, above the input box.
    fn render_mention(&self, m: &Mention, cx: &Context<Self>) -> Option<Div> {
        let p = self.palette();
        let m = Some(m).filter(|m| !m.matches.is_empty())?;
        let (muted, fg) = (self.color("descriptionForeground"), self.color("foreground"));
        let (selected_bg, hover) = (self.tint("editorWidget.background", 0.12), self.faint("list.hoverBackground", 0.9));
        let accent = rgba(p.accent);
        let rows = m.matches.iter().enumerate().map(|(i, pick)| {
            let selected = i == m.selected;
            // Selected row: accented background and a small accent line on the left.
            let row = div()
                .id(SharedString::from(format!("mention-{i}")))
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .pl(px(10.))
                .pr_2()
                .py(px(5.))
                .rounded(px(7.))
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(selected_bg).child(div().absolute().left(px(3.)).top(px(7.)).bottom(px(7.)).w(px(2.)).rounded_full().bg(accent))
                })
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.accept_mention(i, cx);
                    window.focus(&this.input.focus_handle(cx), cx);
                }));
            match pick {
                Pick::File(path) => {
                    let (dir, name) = path.rsplit_once('/').map_or(("", path.as_str()), |(d, n)| (d, n));
                    let glyph = icons::file_icon(Path::new(path));
                    row.child(glyph.element(13.))
                        .child(div().flex_none().child(name.to_string()))
                        .child(div().min_w_0().truncate().text_color(muted).child(dir.to_string()))
                }
                Pick::Action(action) => {
                    let (_, _, glyph, names) = ACTIONS.iter().find(|a| a.0 == *action).copied().unwrap_or(ACTIONS[0]);
                    let state = match action {
                        Action::Thinking => Some(self.thinking),
                        Action::Fast => Some(self.fast),
                        _ => None,
                    };
                    let state = state.map(|on| if on { "On" } else { "Off" });
                    row.child(icon(glyph, 14., if selected { accent } else { muted }))
                        .child(div().flex_none().text_color(fg).child(action_label(self.agent, *action)))
                        .children(state.map(|s| div().flex_none().text_color(muted).child(s)))
                        .children(names.first().map(|n| div().min_w_0().truncate().text_color(muted).child(format!("/{n}"))))
                }
                Pick::Command(c) => row
                    .child(icon(Icon::Slash, 14., if selected { accent } else { muted }))
                    .child(div().flex_none().text_color(fg).child(c.name.clone()))
                    .when(!c.argument_hint.is_empty(), |d| d.child(div().flex_none().text_color(muted).child(c.argument_hint.clone())))
                    .child(div().min_w_0().truncate().text_color(muted).child(c.description.clone())),
            }
        });
        Some(
            self.popup().child(
                div()
                    .id("mention-list")
                    .flex()
                    .flex_col()
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .track_scroll(&self.mention_scroll)
                    .children(rows),
            ),
        )
    }

    /// Popup box above the input (@-mention suggestions, model choice, history).
    fn popup(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .p(px(5.))
            .mb_1p5()
            .rounded(px(12.))
            .border_1()
            .border_color(self.faint("widget.border", 0.9))
            .bg(self.color("editorWidget.background"))
            .text_size(self.fs(12.5))
            .shadow_lg()
    }

    /// One popup row: icon (optional), title, small description below it, check mark on the right
    /// for the active choice.
    fn menu_row(&self, id: SharedString, checked: bool, glyph: Option<Icon>, (title, detail): (String, String), cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let p = self.palette();
        let (muted, hover) = (self.color("descriptionForeground"), self.faint("list.hoverBackground", 0.9));
        let accent = rgba(p.accent);
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(5.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(checked, |d| d.bg(self.tint("editorWidget.background", 0.1)))
            .hover(move |s| s.bg(hover))
            .children(glyph.map(|g| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(7.))
                    .bg(if checked { Rgba { a: 0.16, ..accent } } else { self.faint("toolbar.activeBackground", 0.8) })
                    .child(icon(g, 14., if checked { accent } else { muted }))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_size(self.fs(13.5)).child(title))
                    .when(!detail.is_empty(), |d| d.child(div().truncate().text_size(self.fs(12.)).text_color(muted).child(detail))),
            )
            .children(checked.then(|| icon(Icon::Check, 15., accent)))
            .on_click(cx.listener(move |this, _, window, cx| {
                on_click(this, cx);
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    fn render_menu(&self, menu: Menu, cx: &Context<Self>) -> Div {
        let rows: Vec<Stateful<Div>> = match menu {
            Menu::Mode => self
                .modes()
                .iter()
                .enumerate()
                .map(|(i, (value, label, detail, glyph))| {
                    let id = SharedString::from(format!("mode-{value}"));
                    self.menu_row(id, i == self.mode, Some(*glyph), (label.to_string(), detail.to_string()), cx, move |this, cx| {
                        this.set_mode(i, cx)
                    })
                })
                .collect(),
            Menu::Model => {
                let chosen = self.chosen_model().map(|m| m.value.clone());
                self.models
                    .iter()
                    .map(|m| {
                        let value = m.value.clone();
                        let id = SharedString::from(format!("model-{}", m.value));
                        self.menu_row(id, Some(&m.value) == chosen.as_ref(), None, (m.display_name.clone(), m.description.clone()), cx, move |this, cx| {
                            this.choose_model(value.clone(), cx)
                        })
                    })
                    .collect()
            }
            Menu::Add => [(Action::Attach, "Attach file", Icon::Paperclip), (Action::Mention, "Mention file", Icon::At)]
                .into_iter()
                .map(|(action, label, glyph)| {
                    let id = SharedString::from(format!("add-{label}"));
                    self.menu_row(id, false, Some(glyph), (label.into(), String::new()), cx, move |this, cx| this.run_action(action, cx))
                })
                .collect(),
            Menu::History => self
                .history
                .iter()
                .filter(|s| self.session_id.as_ref() != Some(&s.id))
                .map(|s| {
                    let info = s.clone();
                    let id = SharedString::from(format!("past-{}", s.id));
                    let when = match ago(s.modified) {
                        now if now == "now" => now,
                        a => format!("{a} ago"),
                    };
                    self.menu_row(id, false, None, (s.title.clone(), when), cx, move |this, cx| {
                        this.menu = None;
                        this.resume(info.clone(), cx);
                    })
                })
                .collect(),
        };
        let muted = self.color("descriptionForeground");
        let header = match menu {
            Menu::Mode => "Mode",
            Menu::Model => "Select a model",
            Menu::History => "Past conversations",
            Menu::Add => "Add context",
        };
        let empty = rows.is_empty().then(|| {
            div().px_2().py_1().text_color(self.color("descriptionForeground")).child(match menu {
                Menu::Model => format!("Models appear once {} has started.", self.agent.name()),
                _ => "No other conversations in this project yet.".into(),
            })
        });
        self.popup()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .pt_1()
                    .pb(px(2.))
                    .text_size(self.fs(11.5))
                    .text_color(muted)
                    .child(div().flex_1().child(header))
                    .when(menu == Menu::Mode, |d| d.child("Shift+Tab to switch")),
            )
            .children(empty)
            .child(div().id("agent-menu").flex().flex_col().max_h(px(320.)).overflow_y_scroll().children(rows))
            .children(matches!(menu, Menu::Mode | Menu::Model).then(|| self.render_effort(cx)).flatten())
    }

    /// Effort levels of the chosen model (empty if that model doesn't use effort).
    fn effort_levels(&self) -> &[String] {
        self.chosen_model().map_or(&[], |m| &m.effort_levels)
    }

    /// The user's chosen model; without a choice the `default` alias, or the model in use if
    /// the agent has no such alias (Codex).
    fn chosen_model(&self) -> Option<&ModelInfo> {
        let chosen = self.model_choice.as_deref().unwrap_or("default");
        let current = self.model.as_deref().filter(|_| self.model_choice.is_none());
        self.models.iter().find(|m| m.value == chosen).or_else(|| self.models.iter().find(|m| Some(m.resolved.as_str()) == current))
    }

    /// "Effort (High)" row with a pill slider on its right (below the mode/model menu): one dot
    /// per level, the left part up to the round knob filled with the accent color.
    fn render_effort(&self, cx: &Context<Self>) -> Option<Div> {
        let p = self.palette();
        let levels = self.effort_levels();
        if levels.is_empty() {
            return None;
        }
        let current = self.effort.as_deref().and_then(|e| levels.iter().position(|l| l == e));
        let (on, off) = (rgba(p.accent), self.color("toolbar.activeBackground"));
        let (knob, muted) = (rgba(p.on_accent), self.color("descriptionForeground"));
        let tip = |text: &str| crate::workspace::tooltip(text.to_string().into(), platform::default_ui_font().into(), &self.theme);
        let slider = div().flex().flex_none().h(px(18.)).rounded_full().bg(off).children(levels.iter().enumerate().map(|(i, level)| {
            let value = level.clone();
            let filled = current.is_some_and(|c| i <= c);
            let mark = match current == Some(i) {
                true => div().size(px(14.)).rounded_full().bg(knob).shadow_sm(),
                false => div().size(px(4.)).rounded_full().bg(if filled { knob } else { muted }).opacity(0.6),
            };
            div()
                .id(SharedString::from(format!("effort-{level}")))
                .w(px(19.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(filled, |d| d.bg(on))
                .when(filled && i == 0, |d| d.rounded_l_full())
                .when(current == Some(i), |d| d.rounded_r_full())
                .child(mark)
                .tooltip(tip(&effort_name(level)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_effort(value.clone(), cx);
                    window.focus(&this.input.focus_handle(cx), cx);
                }))
        }));
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .pt_1()
                .pb(px(2.))
                .text_size(self.fs(13.5))
                .child("Effort")
                .children(self.effort.as_deref().map(|e| div().text_color(muted).child(format!("({})", effort_name(e)))))
                .child(div().flex_1())
                .child(slider),
        )
    }

    /// Command dialog in the middle of the tab, over a dark backdrop; clicking the backdrop or Esc closes it.
    fn render_dialog(&self, d: &Dialog, exit: Option<f32>, cx: &Context<Self>) -> Div {
        let (fg, muted, border) = (self.color("foreground"), self.color("descriptionForeground"), self.color("widget.border"));
        let swatch = |key: &str| div().flex_none().size(px(10.)).rounded(px(2.)).bg(self.color(key));
        let bar = (!d.bar.is_empty()).then(|| {
            div()
                .flex()
                .h(px(8.))
                .my_2()
                .rounded_full()
                .overflow_hidden()
                .bg(self.color("toolbar.activeBackground"))
                .children(d.bar.iter().enumerate().map(|(i, (part, key))| {
                    div().h_full().w(relative(part.clamp(0., 1.))).bg(self.color(key)).when(i == 0, |s| s.rounded_l_full()).when(i + 1 == d.bar.len(), |s| s.rounded_r_full())
                }))
        });
        let table = |t: &dialog::Table| {
            let key_value = t.columns.is_empty();
            // The first column stretches; number columns are right-aligned with a fixed width.
            let cells = |cells: &[String], swatch_key: Option<&'static str>, color: Rgba| {
                div().flex().items_center().gap_3().py(px(5.)).border_b_1().border_color(border).children(cells.iter().enumerate().map(|(i, c)| {
                    let cell = div().text_color(if i == 0 { color } else { muted });
                    match (i, key_value) {
                        (0, true) => cell.flex_none().w(px(170.)).truncate().child(c.clone()),
                        (0, false) => cell
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(swatch_key.map(swatch))
                            .child(div().truncate().child(c.clone())),
                        (_, true) => cell.flex_1().min_w_0().truncate().child(c.clone()),
                        (_, false) => cell.flex_none().w(px(90.)).flex().justify_end().child(c.clone()),
                    }
                }))
            };
            div()
                .flex()
                .flex_col()
                .mt_3()
                .children(t.title.clone().map(|title| div().pb_1().text_size(self.fs(11.5)).font_weight(FontWeight::BOLD).text_color(muted).child(title.to_uppercase())))
                .when(t.columns.iter().any(|c| !c.is_empty()), |d| d.child(cells(&t.columns.iter().map(|c| c.to_uppercase()).collect::<Vec<_>>(), None, muted).text_size(self.fs(11.5))))
                .children(t.rows.iter().map(|r| cells(&r.cells, r.swatch, fg)))
        };
        let content = div()
            .flex()
            .flex_col()
            .min_h_0()
            .children(d.lines.iter().map(|l| div().child(l.clone())))
            .children(bar)
            .child(div().id("dialog-body").flex().flex_col().min_h_0().overflow_y_scroll().children(d.tables.iter().map(table)));
        self.overlay(d.title.clone().into(), content, exit, cx)
    }

    /// Image viewed full-size over the panel (click anywhere or Esc closes it), in a frame
    /// with rounded corners, a border, and a shadow so its bounds are clear even when its content resembles
    /// the background (editor screenshot). Enters with a "zoom" effect, leaves the reverse way.
    fn render_preview(&self, preview: &Preview, exit: Option<f32>, cx: &Context<Self>) -> AnyElement {
        let p = self.palette();
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let area = self.preview_area.get();
        // Frame size = the image scaled down until it fits (not scaled up); before the area is known
        // (first frame) or if its size can't be read, the frame fills the area.
        let fitted = preview.size.filter(|_| area.width > px(0.)).map(|(w, h)| fit_size((w as f32, h as f32), (f32::from(area.width), f32::from(area.height)), 1.));
        let image = img(preview.image.clone()).size_full().object_fit(ObjectFit::Contain).rounded(px(9.));
        let shadow: gpui::Hsla = self.color("widget.shadow").into();
        let frame = div()
            .flex_none()
            .rounded(px(10.))
            .border_1()
            .border_color(anim::mix(self.color("widget.border"), self.color("foreground"), 0.25))
            .bg(self.color("editorWidget.background"))
            .shadow(vec![
                gpui::BoxShadow { color: shadow.opacity(0.9), offset: gpui::point(px(0.), px(12.)), blur_radius: px(40.), spread_radius: px(0.), inset: false },
                gpui::BoxShadow { color: Rgba { a: 0.35, ..rgba(p.accent) }.into(), offset: gpui::point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(1.), inset: false },
            ])
            .map(|d| match fitted {
                Some((w, h)) => d.w(px(w)).h(px(h)),
                None => d.size_full(),
            })
            .child(image);
        let measure = gpui::canvas(
            {
                let area = self.preview_area.clone();
                move |bounds, _, _| area.set(bounds.size)
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let caption = preview.size.map(|(w, h)| format!("{w} × {h}"));
        let view = div()
            .id("image-preview")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .flex_col()
            .bg(Rgba { a: 0.96, ..self.color("editor.background") })
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                this.close_preview();
                window.focus(&this.input.focus_handle(cx), cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .child(icon(Icon::Image, 14., muted))
                    .child(div().flex_1().text_size(self.fs(12.5)).text_color(muted).children(caption))
                    .child(div().flex().items_center().justify_center().size(px(30.)).rounded_full().bg(self.color("toolbar.activeBackground")).child(icon(Icon::X, 15., fg))),
            )
            .child(
                div()
                    .id("image-preview-frame")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(measure)
                    .child(frame),
            )
            .child(div().flex().flex_none().justify_center().py_2().text_size(self.fs(12.)).text_color(muted).child("Click anywhere or press Esc to close"));
        let zoom = |d: Stateful<Div>, t: f32| d.opacity(t.clamp(0., 1.)).px(px(24. + 40. * (1. - t))).pb(px(8. + 30. * (1. - t)));
        match exit {
            Some(t) => zoom(view, t).into_any_element(),
            None => view.with_animation("image-preview-in", Animation::new(Duration::from_millis(220)).with_easing(anim::ease_out_cubic), zoom).into_any_element(),
        }
    }

    /// Where dragged files join the conversation: the composer and the space around it. Not mounted under a
    /// dialog; everything outside it is left to the pane, which opens the files.
    fn render_drop_zone(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        if self.page.is_some() || self.dialog.is_some() || self.task_panel.is_some() || self.preview.is_some() {
            return None;
        }
        // Sides and bottom: the composer's own margins, so the zone stays inside the chat.
        let reach = if self.drag_over.is_some_and(|d| d.external) { DROP_REACH_SHOWN } else { DROP_REACH };
        let zone = div().absolute().top(px(-reach)).left(px(-16.)).right(px(-16.)).bottom(px(-12.));
        let over = move |bounds: gpui::Bounds<gpui::Pixels>, mouse, external| DragOver { near: bounds.contains(&mouse), external, top: bounds.top() + px(reach) };
        Some(
            zone.on_drag_move(cx.listener(move |this, e: &gpui::DragMoveEvent<ExternalPaths>, _, cx| this.dragged_over(over(e.bounds, e.event.position, true), cx)))
                .on_drag_move(cx.listener(move |this, e: &gpui::DragMoveEvent<ExplorerDrag>, _, cx| this.dragged_over(over(e.bounds, e.event.position, false), cx)))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.drop_in_composer(paths.paths(), window, cx)))
                .on_drop(cx.listener(|this, drag: &ExplorerDrag, window, cx| this.drop_in_composer(&drag.0, window, cx))),
        )
    }

    /// While files from outside are dragged over the window: whether a drop would join the conversation now, and the
    /// top edge of the composer.
    pub(crate) fn drop_target(&self, cx: &App) -> Option<(bool, gpui::Pixels)> {
        self.drag_over.filter(|d| d.external && cx.has_active_drag()).map(|d| (d.near, d.top))
    }

    fn dragged_over(&mut self, over: DragOver, cx: &mut Context<Self>) {
        if self.drag_over != Some(over) {
            self.drag_over = Some(over);
            self.refresh(cx);
        }
    }

    fn drop_in_composer(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.drag_over = None;
        self.drop_paths(paths, cx);
        window.focus(&self.input.focus_handle(cx), cx);
    }

    /// The composer as a drop target while files are dragged: a card over it, dashed until the files are near.
    /// Painted above the stage the workspace shows for a dragged folder (`workspace/folder_drop.rs`), so it stays
    /// visible as one of the targets. Does not capture the mouse, so the drop still reaches the zone.
    fn render_drop_hint(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let (shown, lit) = (self.drop_hint.0.value(), self.drop_hint.1.value());
        if shown == 0. {
            return None;
        }
        let time = if cx.reduce_motion() { 0. } else { self.drop_hint.2.elapsed().as_secs_f32() };
        let accent = rgba(self.palette().accent);
        let muted = self.color("descriptionForeground");
        let title = |text: &'static str, opacity: f32| div().truncate().text_size(self.fs(14.)).font_weight(FontWeight::SEMIBOLD).opacity(opacity.max(0.)).child(text);
        let text = div()
            .min_w_0()
            .child(
                // One after the other, so the two texts are never readable on top of each other.
                div()
                    .relative()
                    .text_color(anim::mix(muted, self.color("foreground"), 0.45 + 0.55 * lit))
                    .child(title("Release to add to the conversation", 2. * lit - 1.))
                    .child(div().absolute().inset_0().child(title("Add to the conversation", 1. - 2. * lit))),
            )
            .child(div().truncate().text_size(self.fs(12.)).text_color(muted).child("Images are attached, other files and folders are mentioned"));
        let badge = div().flex().flex_none().items_center().justify_center().size(px(36.)).rounded_full().bg(Rgba { a: 0.16, ..accent }).child(
            // Swings like something hanging on a hook, wider when lit.
            icon(Icon::Paperclip, 18., accent).with_transformation(gpui::Transformation::rotate(gpui::radians((0.12 + 0.12 * lit) * (time * 3.2).sin()))),
        );
        let edge = |alpha: f32| div().absolute().inset_0().rounded(px(14.)).border_2().border_color(Rgba { a: alpha, ..accent });
        let card = div()
            .absolute()
            .left(px(-1.))
            .right(px(-1.))
            .bottom(px(-1.))
            // It rises a little out of the composer.
            .top(px(-1. - DROP_RISE * shown))
            .opacity(shown)
            .rounded(px(14.))
            .bg(anim::mix(Rgba { a: 1., ..self.color("input.background") }, Rgba { a: 1., ..accent }, 0.04 + 0.12 * lit))
            .flex()
            .items_center()
            .justify_center()
            .gap_3()
            .px_4()
            .child(edge((0.42 - 0.16 * (time * 2.4).cos()) * (1. - lit)).border_dashed())
            .child(edge(0.5 * lit))
            .when(lit > 0.01, |s| s.child(div().absolute().inset_0().rounded(px(14.)).opacity(lit).child(ember_border(accent, 14., self.drop_hint.2, cx.reduce_motion()))))
            .child(badge)
            .child(text);
        Some(div().absolute().inset_0().child(gpui::deferred(div().absolute().inset_0().child(card)).with_priority(1)))
    }

    /// Card in the middle of the tab over a dark backdrop (command dialog and management page): title, close
    /// button, then `content`. Clicking the backdrop, the close button, or Esc closes it.
    /// `exit` = progress of the leave animation (1 → 0) while the card is closing.
    fn overlay(&self, title: SharedString, content: Div, exit: Option<f32>, cx: &Context<Self>) -> Div {
        self.overlay_sized(title, None, 600., content, exit, cx)
    }

    /// [`Self::overlay`] of another width; `back` = button in front of the title.
    fn overlay_sized(&self, title: SharedString, back: Option<AnyElement>, width: f32, content: Div, exit: Option<f32>, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let (fg, muted, border) = (self.color("foreground"), self.color("descriptionForeground"), self.color("widget.border"));
        let close = div()
            .id("dialog-close")
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
            .child(icon(Icon::X, 15., muted))
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_overlay();
                window.focus(&this.input.focus_handle(cx), cx);
                cx.notify();
            }));
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("dialog-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .bg(self.color("editor.background"))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        // The second press of a double click on the button that opened this card lands here.
                        if e.click_count == 1 {
                            this.close_overlay();
                            cx.notify();
                        }
                    }))
                    // The chat behind is dimmed so the card in front gets the focus.
                    .map(|d| match exit {
                        Some(t) => d.opacity(0.72 * t).into_any_element(),
                        None => d
                            .with_animation("agent-backdrop-in", Animation::new(Duration::from_millis(200)).with_easing(anim::ease_out_cubic), |d, t| d.opacity(0.72 * t))
                            .into_any_element(),
                    }),
            )
            .child(
                div()
                    .id("agent-dialog")
                    .occlude()
                    .w(px(width))
                    .max_w(relative(0.94))
                    .max_h(relative(0.86))
                    .flex()
                    .flex_col()
                    .rounded(px(14.))
                    .border_1()
                    .border_color(border)
                    .bg(self.color("editorWidget.background"))
                    .text_color(fg)
                    .text_size(self.fs(13.5))
                    .shadow_2xl()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2p5()
                            .pl_5()
                            .pr_3()
                            .py_3()
                            .border_b_1()
                            .border_color(self.faint("widget.border", 0.6))
                            .children(back)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(26.))
                                    .rounded(px(8.))
                                    .bg(Rgba { a: 0.14, ..rgba(p.accent) })
                                    .child(self.agent.color_logo(14.)),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_size(self.fs(16.)).font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(close),
                    )
                    .child(div().flex().flex_col().min_h_0().px_5().pt_3().pb_5().child(content))
                    // Enters with a slight "pop": drops from above and bounces gently; leaves
                    // fading out while rising slightly.
                    .map(|d| match exit {
                        Some(t) => d.opacity(t).mt(px(-12. * (1. - t))).into_any_element(),
                        None => d
                            .with_animation(
                                "agent-dialog-in",
                                Animation::new(Duration::from_millis(260)).with_easing(anim::ease_out_back),
                                |d, t| d.opacity(t.clamp(0., 1.)).mt(px(-18. * (1. - t))),
                            )
                            .into_any_element(),
                    }),
            )
    }

    /// Small round delete button in the corner of an attachment.
    fn remove_badge(&self, id: impl Into<gpui::ElementId>, cx: &Context<Self>, on_click: impl Fn(&mut Self) + 'static) -> Stateful<Div> {
        let fg = self.color("foreground");
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(18.))
            .rounded_full()
            .cursor_pointer()
            .hover(|s| s.bg(self.color("toolbar.hoverBackground")))
            .child(icon(Icon::X, 10., fg))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this);
                cx.notify();
            }))
    }

    /// Attached file card: file type icon, name, folder (dim). `remove` = index in
    /// `self.attached` for the delete button (composer); without it the card opens the file (in a message).
    fn file_chip(&self, key: &str, path: &str, remove: Option<usize>, cx: &Context<Self>) -> Stateful<Div> {
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let full = self.cwd.join(path);
        let (glyph, color) = match full.is_dir() {
            true => (Icon::Folder, 0xdcb67aff),
            false => icons::file_glyph(Path::new(path)),
        };
        let tone = Rgba { a: 0.16, ..icons::color(color).into() };
        let trimmed = path.trim_end_matches('/');
        let (dir, name) = trimmed.rsplit_once('/').map_or(("", trimmed), |(d, n)| (d, n));
        div()
            .id(SharedString::from(format!("{key}-{path}")))
            .flex()
            .flex_none()
            .max_w(px(280.))
            .items_center()
            .gap(px(9.))
            // A file without a folder is as tall as one with it (two lines of text, padding, border).
            .min_h(self.fs(31.5) + px(14.))
            .py(px(6.))
            .pl(px(7.))
            .pr(px(if remove.is_some() { 6. } else { 12. }))
            .rounded(px(9.))
            .border_1()
            .border_color(self.faint("widget.border", 0.9))
            // In a message the card takes on the bubble's tint instead of standing out as a dark box.
            .bg(if remove.is_some() { self.color("editorWidget.background") } else { self.faint("foreground", 0.06) })
            .hover(|s| s.border_color(self.tint("widget.border", 0.6)))
            .child(div().flex().flex_none().items_center().justify_center().size(px(28.)).rounded(px(7.)).bg(tone).child(icon(glyph, 15., icons::color(color))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    // Not the line height of the chat text: two of those don't fit a small card.
                    .line_height(gpui::relative(1.35))
                    .child(div().truncate().text_size(self.fs(12.5)).font_weight(FontWeight::MEDIUM).text_color(fg).child(name.to_string()))
                    .when(!dir.is_empty(), |d| d.child(div().truncate().text_size(self.fs(10.5)).text_color(muted).child(dir.to_string()))),
            )
            .map(|d| match remove {
                Some(i) => d.child(self.remove_badge(SharedString::from(format!("remove-file-{path}")), cx, move |this| {
                    if i < this.attached.len() {
                        this.attached.remove(i);
                    }
                })),
                None => d.cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(OpenFile { path: full.clone(), line: None, column: None });
                })),
            })
    }

    /// Image thumbnail that opens the full view when clicked.
    fn image_button(&self, id: impl Into<gpui::ElementId>, image: &Arc<Image>, height: f32, cx: &Context<Self>) -> Stateful<Div> {
        let open = image.clone();
        div()
            .id(id)
            .flex_none()
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .child(self.thumbnail(image.clone(), height))
            // Focus stays in the composer so Esc reaches the panel and closes the full view.
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.open_preview(open.clone(), cx);
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    /// Composer attachments: images (click = view full-size) and file cards, each deletable;
    /// newly added ones appear with a small animation.
    fn render_attachments(&self, cx: &Context<Self>) -> Option<Div> {
        if self.images.is_empty() && self.attached.is_empty() {
            return None;
        }
        let pop = |id: SharedString, el: AnyElement| {
            div().child(el).with_animation(id, Animation::new(Duration::from_millis(220)).with_easing(anim::ease_out_back), |d, t| d.opacity(t.clamp(0., 1.)).mt(px(6. * (1. - t))))
        };
        let images = self.images.iter().enumerate().map(|(i, image)| {
            let thumb = div()
                .relative()
                .child(self.image_button(("composer-image", i), image, 56., cx))
                .child(
                    div().absolute().top(px(-6.)).right(px(-6.)).rounded_full().bg(self.color("editorWidget.background")).border_1().border_color(self.faint("widget.border", 0.9)).child(
                        self.remove_badge(("remove-image", i), cx, move |this| {
                            if i < this.images.len() {
                                this.images.remove(i);
                            }
                        }),
                    ),
                );
            pop(SharedString::from(format!("image-in-{i}-{}", image.id)), thumb.into_any_element())
        });
        let files = self.attached.iter().enumerate().map(|(i, path)| pop(SharedString::from(format!("file-in-{path}")), self.file_chip("composer-file", path, Some(i), cx).into_any_element()));
        Some(div().flex().flex_wrap().items_end().gap_2().pt_1().pb_2().children(images).children(files))
    }

    /// The `AskUserQuestion` currently waiting for an answer (the newest).
    fn question(&self) -> Option<&Tool> {
        self.entries.iter().rev().find_map(|e| match e {
            Entry::Tool(t) => t.asking(),
            _ => None,
        })
    }

    /// Composer slot: the composer, or the question card waiting for an answer so the user focuses on
    /// answering and cannot send a prompt. On a switch, the old one drops while fading
    /// (`anim::EXIT`), then the new one rises in.
    fn render_composer(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let reduce = cx.reduce_motion();
        let current = self.question().map(|t| t.id.clone());
        let (leaving, generation) = {
            let mut dock = self.dock.borrow_mut();
            if dock.shown != current {
                let old = std::mem::replace(&mut dock.shown, current.clone());
                dock.leaving = Some(anim::Closing::new(old));
                dock.generation += 1;
            }
            let leaving = dock.leaving.as_ref().and_then(|c| Some((c.value.clone(), c.progress(reduce, window)?)));
            if leaving.is_none() {
                dock.leaving = None;
            }
            (leaving, dock.generation)
        };
        let slot = |id: &Option<String>| -> Option<Div> {
            match id {
                None => Some(self.render_input(window, cx)),
                Some(id) => {
                    let tool = self.entries.iter().rev().find_map(|e| match e {
                        Entry::Tool(t) => t.find(id),
                        _ => None,
                    })?;
                    let card = self
                        .attention_card()
                        .relative()
                        .p_3()
                        .child(flowing_border(self.palette(), SharedString::from(format!("dock-border-{id}")), 10., 1., reduce))
                        .child(self.render_questions(tool, cx));
                    Some(div().flex().justify_center().px_4().pb_3().pt_1().child(div().w_full().max_w(px(820.)).child(card)))
                }
            }
        };
        if let Some((old, t)) = &leaving
            && let Some(el) = slot(old)
        {
            let t = *t;
            return el.relative().opacity(t).top(px(14. * (1. - t))).into_any_element();
        }
        let el = slot(&current).unwrap_or_else(|| self.render_input(window, cx));
        // The composer is not animated when the view is first opened; only after alternating with a card.
        match generation {
            0 => el.into_any_element(),
            _ => el
                .relative()
                .with_animation(
                    SharedString::from(format!("dock-in-{generation}")),
                    Animation::new(Duration::from_millis(280)).with_easing(anim::ease_out_cubic),
                    move |d, t| if reduce { d } else { d.opacity(t).top(px(18. * (1. - t))) },
                )
                .into_any_element(),
        }
    }

    fn render_input(&self, window: &Window, cx: &Context<Self>) -> Div {
        let p = self.palette();
        let muted = self.color("descriptionForeground");
        let focused = self.input.focus_handle(cx).is_focused(window);
        let empty = self.input.read(cx).text().trim().is_empty() && self.images.is_empty() && self.attached.is_empty();
        let lines = self.input.read(cx).row_count(cx).clamp(1, MAX_INPUT_LINES);
        let context = self.ide_context(cx).map(|c| {
            let share = self.share_context;
            let glyph = icons::file_icon(&c.path);
            self.chip("context", cx, |this, cx| {
                this.share_context = !this.share_context;
                cx.notify();
            })
            .when(!share, |d| d.opacity(0.5).line_through())
            // The only chip that shrinks (truncated with `…`) when the chat is narrow, e.g. in the side bar.
            .flex_shrink(1.)
            .min_w_0()
            .child(glyph.element(12.))
            .child(div().min_w_0().truncate().child(match &c.selection {
                Some((start, end, _)) => format!("{} ({} lines selected)", c.label(), end - start + 1),
                None => c.label(),
            }))
        });
        // Prompt cache lifetime is only known for Claude subscriptions.
        let cache = self.last_reply.filter(|_| self.agent == Agent::Claude).and_then(|t| CACHE_TTL.checked_sub(t.elapsed())).map(|left| left.as_secs().div_ceil(60));
        // While the agent works, typed text is sent (queued by the CLI); empty input = stop button.
        let stop = self.busy && empty;
        // Round send button: gray when empty, lights up orange (spring) as soon as there is something to send.
        let (off, on_fg) = (self.color("toolbar.activeBackground"), rgba(p.on_accent));
        let lit = stop || !empty;
        // The lit gradient over the gray background; its opacity follows the spring.
        let lit_fill = div().absolute().top_0().left_0().size_full().rounded_full().bg(button_gradient(p)).with_spring(
            "send-lit",
            SpringAnimation::new(anim::SPRING).to(lit),
            move |d, p| d.opacity(p.0.clamp(0., 1.)),
        );
        let send = div()
            .id("send")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_full()
            .cursor_pointer()
            .bg(off)
            .active(|s| s.opacity(0.8))
            .child(lit_fill)
            .children(anim::shine().0.filter(|_| lit && !cx.reduce_motion()).map(anim::shine_glint))
            .child(icon(if stop { Icon::Stop } else { Icon::ArrowUp }, 15., if lit { on_fg } else { muted }))
            .on_click(cx.listener(move |this, _, _, cx| if stop { this.interrupt(cx) } else { this.send(cx) }));
        // The task pill and the side chat button need the space of the effort, the cache timer and the context meter in
        // a narrow panel; the model menu and the agent map still show the effort and the context.
        let room = self.roomy() || (self.tasks.is_empty() && !self.aside.in_use());
        let model = model_label(&self.models, self.model_choice.as_deref(), self.model.as_deref()).map(|label| {
            // Effort is shown in the chip like the extension ("Opus 5.5 High").
            let effort = self.effort.as_deref().filter(|_| room && !self.effort_levels().is_empty()).map(effort_name);
            self.chip("model", cx, |this, cx| this.toggle_menu(Menu::Model, cx))
                .child(label)
                .children(effort.map(|e| div().text_color(muted).opacity(0.8).child(e)))
                .child(icon(Icon::ChevronDown, 11., muted))
        });
        let tip = |text: String| crate::workspace::tooltip(text.into(), platform::default_ui_font().into(), &self.theme);
        let history = self
            .chip("history", cx, |this, cx| this.toggle_menu(Menu::History, cx))
            .child(icon(Icon::History, 14., muted))
            .tooltip(tip("Past conversations".into()));
        // Not a button: remaining prompt cache lifetime, like the clock indicator in the VS Code extension.
        let cache = cache.filter(|_| room).map(|m| {
            div()
                .id("cache")
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .text_color(muted)
                .child(icon(Icon::Clock, 13., muted))
                .child(format!("{m}m"))
                .tooltip(tip(format!("Prompt cache warm, about {m} min left.")))
        });
        // Context window usage: a small meter + percent (token count only while the window size is
        // unknown, e.g. an old session before the first turn); yellow/red when nearly full.
        let context_meter = self.context.as_ref().filter(|_| room).map(|(model, tokens)| {
            let size = self.context_windows.get(model).or_else(|| self.context_windows.iter().find(|(m, _)| m.starts_with(model.as_str())).map(|(_, s)| s));
            let (label, text, percent) = context_usage(self.agent, *tokens, size.copied());
            let color = match percent {
                Some(p) if p >= 90 => self.color("errorForeground"),
                Some(p) if p >= 75 => self.color("editorWarning.foreground"),
                _ => muted,
            };
            div()
                .id("context-usage")
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .text_color(color)
                .children(percent.map(|p| {
                    let track = div().w(px(18.)).h(px(4.)).rounded_full().bg(self.faint("descriptionForeground", 0.3));
                    track.child(div().h_full().rounded_full().w(px(18. * p.min(100) as f32 / 100.)).bg(color))
                }))
                .child(label)
                .tooltip(tip(text))
        });
        // A click outside the composer closes the model/history popup; clicking its own chip closes it via toggle.
        let column = div()
            .w_full()
            .max_w(px(820.))
            .flex()
            .flex_col()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                if this.menu.take().is_some() {
                    cx.notify();
                }
            }))
            ;
        let (idle, ring) = (self.color("input.border"), self.tint("input.border", 0.65));
        let glow: gpui::Hsla = strong_accent(p).into();
        let drop: gpui::Hsla = self.color("widget.shadow").into();
        let reduce = cx.reduce_motion();
        // The ember always replaces the normal border (as a calm warm line when not focused),
        // except with reduce motion: then the normal border is shown.
        let ember = if reduce { 0. } else { 1. };
        div().flex().justify_center().px_4().pb_3().pt_1().child(column
            // Popups enter fading in while rising; a just-closed one leaves fading out while dropping.
            .children(self.mention.as_ref().and_then(|m| self.render_mention(m, cx)).map(|p| {
                p.with_animation("mention-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t).mt(px(8. * (1. - t))))
            }))
            .children(self.menu.filter(|_| self.mention.is_none()).map(|menu| {
                self.render_menu(menu, cx).with_animation("menu-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t).mt(px(8. * (1. - t))))
            }))
            .children(self.closing_mention.as_ref().and_then(|c| {
                let t = c.progress(reduce, window)?;
                Some(self.render_mention(&c.value, cx)?.opacity(t).mt(px(8. * (1. - t))))
            }))
            .children(self.closing_menu.as_ref().filter(|_| self.mention.is_none()).and_then(|c| {
                let t = c.progress(reduce, window)?;
                Some(self.render_menu(c.value, cx).opacity(t).mt(px(8. * (1. - t))))
            }))
            .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pl(px(14.))
                .pr(px(8.))
                .pt(px(10.))
                .pb(px(7.))
                .rounded(px(14.))
                .border_1()
                .bg(self.color("input.background"))
                .relative()
                .child(crate::pets::solid("agent-composer"))
                // The mascot stands on the top edge; hidden while a popup sits above the composer.
                .when(self.mascot_enabled() && self.menu.is_none() && self.mention.is_none() && !self.aside.covers_composer(), |d| {
                    let typing = self.typed.1.is_some_and(|t| t.elapsed() < Duration::from_millis(600));
                    // The click area follows the previous frame's position: click = pet it, drag = move it
                    // along the top edge of the composer.
                    let hit = div()
                        .id("mascot")
                        .absolute()
                        .left(px(self.mascot.borrow().left_px()))
                        .top(px(-mascot::HIT_HEIGHT))
                        .w(px(mascot::HIT_WIDTH))
                        .h(px(mascot::HIT_HEIGHT))
                        .cursor(gpui::CursorStyle::OpenHand)
                        .when(self.mascot.borrow().held(), |d| d.child(crate::hold_cursor(gpui::CursorStyle::ClosedHand)))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            // Picked up; released without moving = petted (`Mascot::release`).
                            this.mascot.borrow_mut().grab(f32::from(e.position.x));
                            cx.stop_propagation();
                            cx.notify();
                        }));
                    let focused = attended(focused, window.is_window_active());
                    d.child(mascot::element(self.agent, self.mascot.clone(), mascot::Mood { focused, busy: self.busy, typing }, reduce)).child(hit)
                })
                .children(self.render_attachments(cx))
                .child(div().h(px(self.line_height * lines as f32)).overflow_hidden().child(self.input.clone()))
                // The glowing border follows its heat (focus, typing, working); without focus it becomes
                // a still warm line. After the input, whose background would cut the glow off.
                .when(!reduce, |d| d.child(ember_ring(p, 14., self.border_phase, self.border_speed, COMPOSER_EMBER)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(self.fs(12.))
                        .child(
                            self.chip("add", cx, |this, cx| this.toggle_menu(Menu::Add, cx))
                                .child(icon(Icon::Plus, 14., muted))
                                .tooltip(tip("Add context".into())),
                        )
                        .child(
                            // Same as typing `/` at the start of the input: the command popup opens and the existing text
                            // becomes its argument.
                            self.chip("slash", cx, |this, cx| {
                                this.menu = None;
                                this.mention_dismissed = None;
                                this.input.update(cx, |v, cx| v.replace_range(0..0, "/", cx));
                            })
                            .child(icon(Icon::Slash, 14., muted))
                            .tooltip(tip("Commands".into())),
                        )
                        .child(
                            self.chip("mode", cx, |this, cx| this.toggle_menu(Menu::Mode, cx))
                                .child(icon(self.modes()[self.mode].3, 13., muted))
                                .child(self.modes()[self.mode].1),
                        )
                        .children(context)
                        .child(div().flex_1())
                        .children(context_meter)
                        .children(self.render_task_pill(cx))
                        .children(self.render_aside_chip(cx))
                        .children(cache)
                        .children(model)
                        .child(history)
                        .child(send),
                )
                .children(self.render_drop_hint(cx))
                .children(self.render_drop_zone(cx))
                // An accented focus ring that lights up and dims with a spring; while the ember glows
                // this border and ring fade out so the edge doesn't look doubled.
                .with_spring("composer-focus", SpringAnimation::new(anim::SPRING).to(focused), move |d, phase| {
                    let t = phase.0.clamp(0., 1.);
                    let shadow = |color: gpui::Hsla, y: f32, blur: f32, spread: f32| gpui::BoxShadow { color, offset: gpui::point(px(0.), px(y)), blur_radius: px(blur), spread_radius: px(spread), inset: false };
                    let border = anim::mix(idle, ring, t);
                    d.border_color(Rgba { a: border.a * (1. - ember), ..border })
                        .shadow(vec![shadow(drop.opacity(0.35), 4., 14., 0.), shadow(glow.opacity(0.22 * t * (1. - ember)), 0., 0., 3. * t)])
                }),
        ))
    }
}

impl AgentView {
    /// Focus is in this view's composer, side chat or transcript.
    pub(crate) fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).contains_focused(window, cx) || self.aside.input.focus_handle(cx).contains_focused(window, cx) || self.transcript_focus.contains_focused(window, cx)
    }
}

impl Focusable for AgentView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

/// Title of session `id` in `history`, if it is not `current` already and not just a stand-in for a missing one.
fn newer_title<'a>(history: &'a [SessionInfo], id: Option<&str>, current: Option<&str>) -> Option<&'a str> {
    let saved = history.iter().find(|h| Some(h.id.as_str()) == id)?;
    let title = Some(saved.title.as_str()).filter(|t| !matches!(*t, "Untitled" | "(session)"))?;
    (Some(title) != current).then_some(title)
}

/// Session title for a tooltip: whole, unless it is a pasted prompt.
pub(crate) fn title_tip(title: &str) -> String {
    match title.char_indices().nth(300) {
        Some((end, _)) => format!("{}…", &title[..end]),
        None => title.to_string(),
    }
}

fn default_placeholder(agent: Agent) -> String {
    format!("Ask {} to edit, explain, or run something… (Shift+Enter for a new line)", agent.short())
}

impl AgentView {
    /// The prompt suggestion currently offered: only while the agent is idle and the input is empty.
    fn offered_suggestion(&self, cx: &App) -> Option<&str> {
        self.suggestion.as_deref().filter(|_| !self.busy && self.input.read(cx).text().is_empty())
    }

    fn mascot_enabled(&self) -> bool {
        match self.agent {
            Agent::Claude => self.settings.claude_mascot,
            Agent::Codex => self.settings.codex_mascot,
            Agent::Gemini => self.settings.gemini_mascot,
        }
    }

    /// Bottom padding of the transcript: the mascot stands above the composer and covers the bottom of the scroll area.
    fn transcript_bottom_pad(&self) -> f32 {
        16. + if self.mascot_enabled() { mascot::HIT_HEIGHT } else { 0. }
    }
}

/// Conversation content as its own cached view. `AgentView` decoration animations (mascot, composer
/// border) and typing only redraw the composer; the transcript is reused from the previous
/// frame as long as `AgentView` is not notified. Its render borrows `AgentView`, so listeners
/// and state still belong to `AgentView`; animations inside it request frames for this view.
pub(crate) struct Transcript {
    agent: WeakEntity<AgentView>,
}

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.agent.upgrade() {
            Some(agent) => agent.update(cx, |a, cx| a.render_transcript(window, cx)).into_any_element(),
            None => div().into_any_element(),
        }
    }
}

/// An empty child view as a notify target: GPUI redraws its parent without notifying that parent
/// entity. `AgentView` uses it to redraw without the transcript (`AgentView::refresh`),
/// `EditorView` for cosmetic ticks without triggering `Workspace` observers (`EditorView::animate`).
pub(crate) struct Pulse;

impl Render for Pulse {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl AgentView {
    /// Redraw the composer and decorations without rebuilding the transcript (typing, focus).
    fn refresh(&self, cx: &mut Context<Self>) {
        self.pulse.update(cx, |_, cx| cx.notify());
    }

    /// The last user prompt that has scrolled past the top, stuck above the transcript as a strip
    /// as wide as the chat: a blurred editor background (fading downwards, so text scrolling under it
    /// passes smoothly) holding the same bubble as the prompt bubble in the conversation. Scrolling
    /// up to the previous prompt replaces it; the next prompt rising up pushes it out
    /// (like a sticky header). Click = scroll to that prompt.
    fn render_sticky_prompt(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let prompts: Vec<usize> = self.entries.iter().enumerate().filter(|(_, e)| matches!(e, Entry::User { .. })).map(|(i, _)| i).collect();
        let top = self.list.logical_scroll_top().item_ix;
        let viewport_top = self.list.viewport_bounds().top();
        let top_of = |ix: usize| self.list.bounds_for_item(ix).map(|b| f32::from(b.top() - viewport_top));
        let (index, push) = sticky_prompt(&prompts, top, top_of, STICKY_BAND_HEIGHT)?;
        let Some(Entry::User { text, files, .. }) = self.entries.get(index) else { return None };
        let prompt = user_prompt(files, text);
        let line = prompt.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().to_string();
        let list = self.list.clone();
        let p = self.palette();
        let background = self.color("editor.background");
        let muted = self.color("descriptionForeground");
        // The prompt bubble color (may be translucent in the theme) composited over the editor background.
        let over = self.tint("input.background", 0.09);
        let bubble_bg = anim::mix(background, Rgba { a: 1., ..over }, over.a);
        let bubble = div()
            .id(("sticky-prompt", index))
            .group("sticky-prompt")
            .occlude()
            .w_full()
            .min_w_0()
            .h(px(STICKY_BUBBLE_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .px(px(14.))
            .rounded(px(14.))
            .border_1()
            .border_color(self.tint("input.border", 0.25))
            .bg(bubble_bg)
            .cursor_pointer()
            .hover(move |s| s.border_color(rgba(p.accent)))
            .child(div().flex_1().min_w_0().truncate().child(line))
            // Action hint, only on hover.
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(self.fs(11.5))
                    .text_color(muted)
                    .opacity(0.)
                    .group_hover("sticky-prompt", |s| s.opacity(1.))
                    .child(icon(Icon::ArrowUp, 11., muted))
                    .child("Jump"),
            )
            // The bubble shows one line: hovering shows the whole prompt.
            .hoverable_tooltip(crate::workspace::long_tooltip(prompt.into(), platform::default_ui_font().into(), STICKY_BUBBLE_HEIGHT, &self.theme))
            .on_click(cx.listener(move |this, _, _, cx| {
                // At the bottom the transcript follows its end, which would undo the jump.
                this.follow = false;
                list.scroll_to(ListOffset { item_ix: index, offset_in_item: px(0.) });
                cx.notify();
            }));
        // A changed bubble (another prompt) fades in; the strip itself stays still.
        let bubble = match cx.reduce_motion() {
            true => bubble.into_any_element(),
            false => bubble.with_animation(("sticky-prompt-in", index), Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t)).into_any_element(),
        };
        let fade = gpui::linear_gradient(180., gpui::linear_color_stop(background, 0.), gpui::linear_color_stop(Rgba { a: 0., ..background }, 1.));
        Some(
            div()
                .absolute()
                .top(px(push))
                .left_0()
                // The scroll bar stays visible on the right.
                .right(px(14.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(STICKY_BAND_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_4()
                        .bg(background)
                        .child(div().w_full().max_w(px(820.)).flex().child(bubble)),
                )
                .child(div().h(px(16.)).bg(fade)),
        )
    }

    /// "Working…" indicator at the end of the transcript while the agent works.
    fn render_working(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette();
        let muted = self.color("descriptionForeground");
            let label: SharedString = match self.status.as_deref() {
                Some("compacting") => "Compacting conversation…".into(),
                Some("rewinding") => "Rewinding…".into(),
                Some("reviewing") => "Reviewing changes…".into(),
                // Codex retries a dropped connection ("Reconnecting... 2/5").
                Some(s) if s.starts_with("Reconnecting") => s.to_string().into(),
                _ if self.entries.iter().any(|e| matches!(e, Entry::Tool(t) if t.waiting())) => "Waiting for your answer…".into(),
                _ if cx.reduce_motion() => "Working…".into(),
                _ => format!("{}…", working_verb(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs())).into(),
            };
            let reduce = cx.reduce_motion();
            let accent = rgba(p.accent);
            // Three dots hopping in turn, with a slowly spinning sparkle in front.
            let dots = div().flex().items_center().gap(px(3.)).h(px(14.)).children((0..3usize).map(move |i| {
                div().size(px(5.)).rounded_full().bg(p.spectrum.map_or(accent, |s| rgba(s.bright[i + 1]))).with_animation(
                    ("working-dot", i),
                    anim::looped(Duration::from_millis(1100)),
                    move |d, t| {
                        let phase = ((t - i as f32 * 0.16).rem_euclid(1.) * 2.).min(1.);
                        let lift = if reduce { 0. } else { (phase * std::f32::consts::PI).sin() };
                        d.relative().top(px(-3.5 * lift)).opacity(0.45 + 0.55 * lift)
                    },
                )
            }));
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(self.fs(12.5))
                .text_color(muted)
                .child(icon(self.agent.logo(), 14., accent).with_animation(
                    "working",
                    anim::looped(Duration::from_millis(2400)),
                    move |svg, t| {
                        let svg = svg.with_transformation(Transformation::rotate(radians(if reduce { 0. } else { t * std::f32::consts::TAU })));
                        if reduce { svg } else { svg.text_color(flow_color(p, t)) }
                    },
                ))
                // Shimmering text: its color waves slowly between dim and accent.
                .child(div().child(label).with_animation("working-label", anim::looped(Duration::from_millis(2400)), move |d, t| {
                    let wave = if reduce { 0. } else { 0.5 - 0.5 * (t * std::f32::consts::TAU).cos() };
                    d.text_color(anim::mix(muted, flow_color(p, t), 0.75 * wave))
                }))
                .child(dots)
                .with_animation("working-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t))
        
    }

    /// Sync `list` with the entries (new items, conversation replaced), compute the spacer, and follow
    /// the bottom while the user is there (or has just sent a message). Result: whether at the bottom.
    /// Add a tool card. A card that opened by itself (diff, shell) closes the previous card that
    /// also opened by itself, so only the last one is open; ones opened by the user or still
    /// waiting for permission stay.
    fn push_tool(&mut self, tool: Tool) {
        if tool.open {
            for id in collapse_auto_open(&mut self.entries) {
                if !self.loading {
                    self.closing_tools.insert(id, anim::Closing::new(()));
                }
            }
        }
        self.entries.push(Entry::Tool(Box::new(tool)));
    }

    fn follow_transcript(&mut self) -> bool {
        let n = self.entries.len();
        let total = n + self.queued.len() + usize::from(self.busy) + 1;
        let (generation, old_n, old_total) = self.list_synced;
        if generation != self.list_generation || n < old_n {
            self.list.reset(total);
            self.follow = true;
            let born = self.entry_born.get_mut();
            born.1.clear();
            // Entries that already exist when the conversation is loaded are not animated in.
            born.0 = n;
        } else if total != old_total || n != old_n {
            // Items after the entries (indicator, queue, spacer) are replaced, new entries are added.
            self.list.splice(old_n..old_total, total - old_n);
            // History loaded all at once after an empty screen.
            if (old_n == 0 && n > 1) || self.loading {
                self.entry_born.get_mut().0 = n;
            }
        }
        self.list_synced = (self.list_generation, n, total);
        // Spacer: from the last prompt to the end is at least a screen tall. Item heights from the last
        // layout; ones not yet measured count as 0 (a just-sent prompt rises to the top right away).
        let last_prompt = self.entries.iter().rposition(|e| matches!(e, Entry::User { .. }));
        let fill = f32::from(self.list.viewport_bounds().size.height) - 16. - self.transcript_bottom_pad();
        self.list_spacer = match last_prompt {
            Some(p) if self.list.item_is_above_viewport(p) != Some(true) => {
                let tail: f32 = (p..total - 1).filter_map(|ix| self.list.bounds_for_item(ix)).map(|b| f32::from(b.size.height)).sum();
                (fill - tail).max(0.)
            }
            _ => 0.,
        };
        // `max_offset_for_scrollbar` excludes the list padding (`pt_4` + `pb`), yet scrolling reaches
        // there: without the padding, a user scrolling up less than ±100 px is pulled back to the bottom.
        let max = crate::scrollbar::list_max(&self.list, self.transcript_padding());
        let top = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
        let at_bottom = max - top < 4.;
        // Only user scrolling changes the follow state: stopping at the bottom = follow again.
        if self.wheeled.take() || self.list.is_scrollbar_dragging() {
            self.follow = at_bottom;
        }
        if n > 0 && self.follow {
            match last_prompt {
                // There is a spacer: anchor to the prompt (not the end), so an answer growing
                // below it doesn't shift the screen even though the spacer only shrinks the next frame.
                Some(p) if self.list_spacer > 0. => self.list.scroll_to(ListOffset { item_ix: p, offset_in_item: px(0.) }),
                _ => self.list.scroll_to_end(),
            }
        }
        // An opened bookmark: scroll to its response once, after the full history is loaded (not
        // found = forgotten, e.g. the conversation has been rewound).
        if !self.loading
            && let Some(text) = self.reveal.take()
            && let Some(ix) = self.entries.iter().position(|e| matches!(e, Entry::Text { text: x, .. } if *x == text))
        {
            self.follow = false;
            self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
            return false;
        }
        self.follow || at_bottom
    }

    /// Scroll to the bottom and follow again (send message, jump button, session loaded).
    fn follow_end(&mut self) {
        self.follow = true;
        self.list.scroll_to_end();
    }

    /// Top + bottom padding of the transcript list (see `render_transcript`).
    fn transcript_padding(&self) -> f32 {
        16. + self.transcript_bottom_pad()
    }

    /// First list item for queued messages: after the entries and the working indicator. The indicator is above
    /// the queue, because what is being worked on is the previous turn, not the queued message.
    fn queue_start(&self) -> usize {
        self.entries.len() + usize::from(self.busy)
    }

    /// A queued message, dimmed, with its state below it and a button to send it without waiting.
    fn render_queued(&self, q: &Queued, cx: &Context<Self>) -> AnyElement {
        let muted = self.color("descriptionForeground");
        let accent = rgba(self.palette().accent);
        let hover = self.color("toolbar.hoverBackground");
        let send_now = q.uuid().filter(|_| !q.sending).map(|uuid| {
            let id = uuid.to_string();
            div()
                .id(SharedString::from(format!("send-now-{uuid}")))
                .flex()
                .items_center()
                .gap_1()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(6.))
                .text_color(accent)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.8))
                .child(icon(Icon::ArrowUp, 11., accent))
                .child("Send now")
                .tooltip(crate::workspace::tooltip(
                    "Send without waiting: a running command moves to the background, a reply being written stops".into(),
                    platform::default_ui_font().into(),
                    &self.theme,
                ))
                .on_click(cx.listener(move |this, _, _, cx| this.send_now(id.clone(), cx)))
        });
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(div().w_full().opacity(0.6).child(self.render_entry(None, &q.entry, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(self.fs(11.5))
                    .text_color(muted)
                    .child(icon(Icon::Clock, 11., muted))
                    .child(if q.sending { "Sending…" } else { "Queued" })
                    .children(send_now),
            )
            .into_any_element()
    }

    /// One transcript list item (see `list`): entry `ix`, the working indicator, a queued message, or
    /// the spacer. Its text segments are recorded with this item's number (`seg_cursor`), and painted
    /// items are marked in `painted`.
    fn render_item(&self, ix: usize, window: &mut Window, cx: &Context<Self>) -> AnyElement {
        let n = self.entries.len();
        self.seg_cursor.set(Some((ix, 0)));
        self.search_seen.set(0);
        let body = if let Some(e) = self.entries.get(ix) {
            // Settled: loaded all at once, or just scrolled back in (not painted by the previous
            // render) and appeared long ago. Entries that stay visible keep animating.
            let settled = {
                let born = self.entry_born.borrow();
                // Not recorded yet = rendered for the first time: its appear animation plays.
                let old = born.1.get(&ix).is_some_and(|t| t.elapsed() > Duration::from_millis(1500));
                ix < born.0 || (old && !self.painted_before.borrow().contains(&ix))
            };
            self.settled.set(settled);
            let body = self.render_entry(Some(ix), e, cx);
            self.settled.set(false);
            let row = match on_timeline(e) {
                true => self.timeline_row(&self.entries, ix, e, body, cx),
                false => div().child(body),
            };
            // New entries appear fading in and rising slightly (once, when first shown).
            let mut born = self.entry_born.borrow_mut();
            let t = match ix >= born.0 && !cx.reduce_motion() {
                true => born.1.entry(ix).or_insert_with(Instant::now).elapsed().as_secs_f32() / 0.26,
                false => 1.,
            };
            match t < 1. {
                true => {
                    window.request_animation_frame();
                    let t = anim::ease_out_cubic(t);
                    row.opacity(t).mt(px(10. * (1. - t))).into_any_element()
                }
                false => row.into_any_element(),
            }
        } else if self.busy && ix == n {
            self.render_working(cx).into_any_element()
        } else if let Some(q) = ix.checked_sub(self.queue_start()).and_then(|i| self.queued.get(i)) {
            self.render_queued(q, cx)
        } else {
            return div().h(px(self.list_spacer)).into_any_element();
        };
        self.seg_cursor.set(None);
        let painted = self.painted.clone();
        // Item layout root: without `w_full` its width shrinks to the content.
        div()
            .relative()
            .w_full()
            .flex()
            .justify_center()
            .px_4()
            .child(div().w_full().max_w(px(820.)).pb(px(ENTRY_GAP)).child(body))
            // Painted: its text segments have been prepainted (safe for selection hit testing).
            .child(gpui::canvas(|_, _, _| (), move |_, _, _, _| {
                painted.borrow_mut().insert(ix);
            }).absolute().size_0())
            .into_any_element()
    }

    /// Conversation content (rendered by the cached `Transcript` view): a virtualized list holding
    /// the entries, text selection, bottom following, scroll bar, sticky prompt, and jump-to-bottom button.
    fn render_transcript(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // ponytail: closing a tool card only fades it, its height shrinks only at the end (GPUI doesn't
        // know the content height before layout); animating the height needs measuring content via a custom element.
        let reduce = cx.reduce_motion();
        self.closing_tools.retain(|_, c| c.progress(reduce, window).is_some());
        let at_bottom = self.follow_transcript();
        // Jump-to-bottom button when the user scrolls up; above the mascot so it isn't covered.
        let jump = (!self.entries.is_empty() && !at_bottom).then(|| {
            let reduce = cx.reduce_motion();
            let p = self.palette();
            // The agent is writing below: an accented button, its arrow nods, and a ring
            // radiates, inviting a return to the bottom.
            let fresh = self.busy && !reduce;
            let accent = rgba(p.accent);
            let arrow = icon(Icon::ArrowDown, 13., if self.busy { accent } else { self.color("descriptionForeground") });
            let arrow = match fresh {
                true => arrow
                    .with_animation("jump-bob", anim::looped(Duration::from_millis(1200)), |svg, t| {
                        let y = (t * std::f32::consts::TAU).sin().max(0.) * 2.5;
                        svg.with_transformation(Transformation::translate(gpui::point(px(0.), px(y))))
                    })
                    .into_any_element(),
                false => arrow.into_any_element(),
            };
            let ring = fresh.then(|| {
                div().absolute().rounded_full().border_1().border_color(accent).with_animation(
                    "jump-ping",
                    anim::looped(Duration::from_millis(1800)).with_easing(anim::staggered(0., 0.6)),
                    |d, t| {
                        let o = -7. * t;
                        d.top(px(o)).left(px(o)).right(px(o)).bottom(px(o)).opacity(0.6 * (1. - t))
                    },
                )
            });
            div().absolute().left_0().right_0().bottom(px(self.transcript_bottom_pad() - 8.)).flex().justify_center().child(
                div()
                    .id("jump-to-bottom")
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    // Like the VS Code extension: a small circle with a thin border above the chat content.
                    .size(px(26.))
                    .rounded_full()
                    .border_1()
                    .border_color(if self.busy { Rgba { a: 0.6, ..accent } } else { self.faint("foreground", 0.3) })
                    .bg(self.faint("editorWidget.background", 0.92))
                    .shadow(vec![gpui::BoxShadow { color: gpui::black().opacity(0.22), offset: gpui::point(px(0.), px(3.)), blur_radius: px(10.), spread_radius: px(0.), inset: false }])
                    .cursor_pointer()
                    .hover(|s| s.bg(self.color("toolbar.hoverBackground")).border_color(self.faint("foreground", 0.6)))
                    .active(|s| s.opacity(0.75))
                    .children(ring)
                    .child(arrow)
                    .tooltip(crate::workspace::tooltip("Jump to bottom".into(), platform::default_ui_font().into(), &self.theme))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.follow_end();
                        cx.notify();
                    }))
                    // Slides up from below with a slight bounce.
                    .with_animation("jump-in", Animation::new(Duration::from_millis(320)), move |d, t| {
                        let t = if reduce { 1. } else { t };
                        d.opacity(anim::ease_out_cubic(t * 1.6)).mb(px(-10. * (1. - anim::ease_out_back(t))))
                    }),
            )
        });
        // Refilled by the items rendered/painted this frame.
        self.segments.get_mut().clear();
        *self.painted_before.get_mut() = std::mem::take(&mut *self.painted.borrow_mut());
        let sticky = self.render_sticky_prompt(cx);
        self.transcript_ticking = self.busy && !self.entries.is_empty();
        let bottom_pad = self.transcript_bottom_pad();
        let content = match (self.entries.is_empty(), self.loading) {
            (true, loading) => {
                let page = if loading { self.render_skeleton(cx) } else { self.render_welcome(cx) };
                div()
                    .id("agent-welcome")
                    .size_full()
                    .overflow_y_scroll()
                    .child(div().flex().justify_center().px_4().pt_4().pb(px(bottom_pad)).child(div().w_full().max_w(px(820.)).child(page)))
                    .into_any_element()
            }
            (false, _) => {
                let agent = cx.weak_entity();
                gpui::list(self.list.clone(), move |ix, window, cx| {
                    agent.update(cx, |this, cx| this.render_item(ix, window, cx)).unwrap_or_else(|_| div().into_any_element())
                })
                .size_full()
                .pt_4()
                .pb(px(bottom_pad))
                .into_any_element()
            }
        };
        // `overflow_hidden`: a sticky prompt pushed out must not be drawn over the tab bar.
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("agent-scroll")
                    .flex_1()
                    .min_h_0()
                    // Transcript text selection: drag to select, Ctrl+C / Ctrl+A.
                    .track_focus(&self.transcript_focus)
                    .key_context("ClaudeTranscript")
                    .on_action(cx.listener(|this, _: &Copy, _, cx| {
                        let text = this.selected_text();
                        if !text.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                        // From the start of the first entry to the end of the last entry (including unpainted ones).
                        this.text_selection = Some(((0, 0), (usize::MAX, usize::MAX)));
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            window.focus(&this.transcript_focus, cx);
                            let Some((id, at)) = this.hit(e.position) else {
                                this.text_selection = None;
                                return cx.notify();
                            };
                            // Double click: word; triple click: the whole segment (paragraph/block).
                            let range = match e.click_count {
                                1 => at..at,
                                n => {
                                    let segments = this.segments.borrow();
                                    let Some((_, text)) = segments.get(&id) else { return };
                                    if n == 2 { editor::word_range(text, at) } else { 0..text.len() }
                                }
                            };
                            this.text_selection = Some(((id, range.start), (id, range.end)));
                            this.selecting = e.click_count == 1;
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        if this.selecting && e.pressed_button == Some(MouseButton::Left)
                            && let (Some((anchor, _)), Some(head)) = (this.text_selection, this.hit(e.position))
                        {
                            this.text_selection = Some((anchor, head));
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| this.selecting = false))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| this.selecting = false))
                    .child(content),
            )
            .when(!self.entries.is_empty(), |d| {
                d.child(crate::scrollbar::vertical(
                    self.list.clone(),
                    self.scroll_drag.clone(),
                    self.transcript_padding(),
                    crate::scrollbar::Colors {
                        thumb: self.color("scrollbarSlider.background"),
                        hover: self.color("scrollbarSlider.hoverBackground"),
                        active: self.color("scrollbarSlider.activeBackground"),
                    },
                    |_, _| {},
                ))
            })
            // After the scroll area so it is drawn over its text.
            .children(sticky)
            .children(jump)
    }
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let placeholder = self.offered_suggestion(cx).map_or_else(|| default_placeholder(self.agent), |s| format!("{s}   (Tab to use)"));
        let placeholder = match self.trusted {
            false => "Trust this folder to send messages…".into(),
            true if self.setup.is_some() => format!("Install {} to send messages…", self.agent.cli()),
            true => placeholder,
        };
        self.input.update(cx, |v, cx| v.set_placeholder(placeholder, cx));
        if let Some(handle) = self.focus_next.take() {
            window.focus(&handle, cx);
        }
        if self.unread && self.previewing.is_none() && window.is_window_active() {
            self.unread = false;
            if let (Some(agent::Session::Codex(session)), Some(id)) = (&self.session, &self.session_id) {
                session.mark_read(id);
            }
        }
        if !cx.has_active_drag() {
            self.drag_over = None;
        }
        let over = self.drag_over.filter(|d| d.near || d.external);
        if self.drop_hint.0.value() == 0. {
            self.drop_hint.2 = std::time::Instant::now();
        }
        // It keeps moving while files are held over the window.
        if over.is_some() && !cx.reduce_motion() {
            anim::next_frame(window, &self.pulse);
        }
        self.drop_hint.0.drive(if over.is_some() { 1. } else { 0. }, cx.reduce_motion(), window, &self.pulse);
        // Leaving after a drop, it stays lit.
        if over.is_some() || self.drop_hint.0.value() == 0. {
            self.drop_hint.1.drive(if over.is_some_and(|d| d.near) { 1. } else { 0. }, cx.reduce_motion(), window, &self.pulse);
        }
        // A just-closed popup (wherever it was closed) is kept for the leave animation;
        // reopening it cancels that, ones that finished leaving are dropped.
        let reduce = cx.reduce_motion();
        if self.menu.is_none() && let Some(menu) = self.prev_menu.take() {
            self.closing_menu = Some(anim::Closing::new(menu));
        }
        if self.mention.is_none() && let Some(m) = self.prev_mention.take() {
            self.closing_mention = Some(anim::Closing::new(m));
        }
        (self.prev_menu, self.prev_mention) = (self.menu, self.mention.clone());
        let done = |c: Option<f32>| c.is_none();
        if self.menu.is_some() || self.closing_menu.as_ref().is_some_and(|c| done(c.progress(reduce, window))) {
            self.closing_menu = None;
        }
        if self.mention.is_some() || self.closing_mention.as_ref().is_some_and(|c| done(c.progress(reduce, window))) {
            self.closing_mention = None;
        }
        if self.dialog.is_some() || self.page.is_some() || self.task_panel.is_some() || self.closing_overlay.as_ref().is_some_and(|c| done(c.progress(reduce, window))) {
            self.closing_overlay = None;
        }
        if self.preview.is_some() || self.closing_preview.as_ref().is_some_and(|c| done(c.progress(reduce, window))) {
            self.closing_preview = None;
        }
        // The composer border color phase advances by speed, which glides smoothly to its target.
        let now = Instant::now();
        let focused = attended(self.input.focus_handle(cx).is_focused(window), window.is_window_active());
        let typing = self.typed.1.is_some_and(|t| now - t < Duration::from_millis(600));
        let target = if reduce { 0. } else { composer_border_speed(focused, self.busy, typing) };
        let dt = self.border_tick.map_or(0., |t| (now - t).as_secs_f32().min(0.1));
        self.border_speed += (target - self.border_speed) * (dt * 5.).min(1.);
        // The hotter the ember, the faster its flicker.
        self.border_phase = (self.border_phase + dt * (0.4 + 1.6 * self.border_speed)) % 1000.;
        let glowing = target > 0. || self.border_speed > 0.002;
        if glowing {
            self.border_tick = Some(now);
        } else {
            (self.border_speed, self.border_tick) = (0., None);
        }
        // Not `request_animation_frame`: every vsync would mean rebuilding the whole chat, while
        // only small decorations move.
        self.measure(cx);
        self.sync_task_panel();
        // The running time of tasks ticks up every second (without rebuilding the transcript).
        match self.tasks_working() {
            false => self.clock.stop(),
            true => self.clock.schedule_to(Duration::from_secs(1), self.pulse.downgrade(), window, cx),
        }
        let (moving, sleeping) = {
            let m = self.mascot.borrow();
            // In an inactive window the sleeping mascot stays still, without frames; activating the window
            // redraws every view (`Window::refresh`), which schedules it again.
            let unseen = m.sleeping() && !self.busy && !window.is_window_active();
            (self.mascot_enabled() && m.moving() && !unseen, m.sleeping())
        };
        // Behind the task dialog the decorations stand still: each of their frames would redraw its steps too.
        match mascot::frame_interval(self.agent, moving, sleeping, glowing).filter(|_| self.task_panel.is_none()) {
            Some(mascot::CODEX_FRAME) => self.ambient.schedule_to_on_cadence(mascot::CODEX_FRAME, self.pulse.downgrade(), window, cx),
            Some(every) => self.ambient.schedule_to(every, self.pulse.downgrade(), window, cx),
            None => self.ambient.stop(),
        }
        // The lit send button shines occasionally; there are no frames between shines.
        let empty = self.input.read(cx).text().trim().is_empty() && self.images.is_empty() && self.attached.is_empty();
        match !reduce && (self.busy || !empty) {
            true => self.shine.schedule_to(anim::shine().1, self.pulse.downgrade(), window, cx),
            false => self.shine.stop(),
        }
        let (column, sheet) = match self.render_aside(window, cx) {
            Some((true, el)) => (Some(el), None),
            Some((false, el)) => (None, Some(el)),
            None => (None, None),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .bg(self.color("editor.background"))
            .text_color(self.color("editor.foreground"))
            .font_family(self.chat_font.clone())
            .text_size(self.fs(13.5))
            // Start screen: a faint accent light from the top fading into the background. Static: it used to breathe
            // (opacity 0.65..1) at 20 frames/second for the whole window, endlessly.
            .when(self.entries.is_empty(), |d| {
                let glow = rgba(p.accent);
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(280.))
                        .bg(gpui::linear_gradient(
                            180.,
                            gpui::linear_color_stop(Rgba { a: 0.082, ..glow }, 0.),
                            gpui::linear_color_stop(Rgba { a: 0., ..glow }, 1.),
                        )),
                )
            })
            // The @-mention popup uses ↑/↓/Enter/Tab/Esc while open; ↑/↓ are caught before
            // reaching the multi-line input (which uses them to move the cursor).
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.mention.is_some() {
                    this.move_mention(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.mention.is_some() {
                    this.move_mention(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                // Images go to the composer; the side chat only takes text.
                if !this.aside.input.focus_handle(cx).is_focused(window) && this.paste_image(cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Newline, _, cx| match &this.mention {
                // Enter in a management page field saves its value.
                _ if this.page.is_some() => this.page_enter(cx),
                Some(m) if !m.matches.is_empty() => {
                    // Enter on a slash command without arguments sends immediately (like the CLI); ones that
                    // need arguments are just completed so the argument can be typed. Tab always completes.
                    let send = matches!(&m.matches[m.selected], Pick::Command(c) if c.argument_hint.is_empty());
                    this.accept_mention(m.selected, cx);
                    if send {
                        this.send(cx);
                    }
                }
                _ => this.send(cx),
            }))
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let k = &e.keystroke;
                if k.key == "tab" && k.modifiers.shift && !k.modifiers.control && !k.modifiers.alt {
                    this.set_mode((this.mode + 1) % this.modes().len(), cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Tab, _, cx| {
                if let Some(m) = &this.mention {
                    this.accept_mention(m.selected, cx);
                } else if let Some(s) = this.offered_suggestion(cx).map(str::to_string) {
                    this.insert_at_cursor(&s, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CollapseCursors, _, cx| {
                if this.close_preview() || this.task_back(cx) || this.page_back(cx) || this.close_overlay() || this.rewinding.take().is_some() {
                } else if let Some(m) = this.mention.take() {
                    this.mention_dismissed = Some(m.start);
                } else if this.menu.take().is_none() {
                    this.interrupt(cx);
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| this.drag_aside(e, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.drop_aside(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.drop_aside(cx)))
            .child(self.measure_aside())
            // Decoration tick target (`Pulse`); takes no space.
            .child(div().absolute().child(self.pulse.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    // Conversation content: its own cached view (see `Transcript`).
                    .child(self.transcript.clone().cached(gpui::StyleRefinement::default().flex_1().min_h_0()))
                    .children(sheet)
                    .children(self.render_cli_notice(cx))
                    .child(match &self.previewing {
                        Some(info) => self.render_preview_bar(info, cx).into_any_element(),
                        None => self.render_composer(window, cx),
                    }),
            )
            .children(column)
            .children(self.dialog.as_ref().map(|d| self.render_dialog(d, None, cx)))
            .children(self.page.as_ref().map(|p| self.render_page(p, None, cx)))
            .children(self.task_panel.as_ref().map(|p| self.render_tasks(p, None, cx)))
            .children(self.closing_overlay.as_ref().and_then(|c| {
                let t = c.progress(reduce, window)?;
                Some(match &c.value {
                    Overlay::Dialog(d) => self.render_dialog(d, Some(t), cx),
                    Overlay::Page(p) => self.render_page(p, Some(t), cx),
                    Overlay::Tasks(p) => self.render_tasks(p, Some(t), cx),
                })
            }))
            .children(self.preview.as_ref().map(|i| self.render_preview(i, None, cx)))
            .children(self.closing_preview.as_ref().and_then(|c| Some(self.render_preview(&c.value, Some(c.progress(reduce, window)?), cx))))
    }
}

/// Link targets that are files: `src/a.rs`, `src/a.rs#L42`, `#L42-L50`, `#L42C5`, `a.rs:42`,
/// `a.rs:42:5`, `file:///…`. Paths are relative to `cwd`. File existence is not checked.
/// Maximum height of image previews in tool cards.
const TOOL_IMAGE_HEIGHT: f32 = 260.;

/// Image files produced by `ImageGeneration` (path of the saved file) from tools that finished without
/// error. Images only viewed by the agent (`Read`, `ViewImage`, e.g. test screenshots) are not
/// shown: they flood the transcript, and the file name on the card is enough.
fn tool_image(name: &str, _input: &Value, result: Option<&(String, bool)>, cwd: &Path) -> Option<PathBuf> {
    let (text, false) = result? else { return None };
    let path = match name {
        "ImageGeneration" => text.trim(),
        _ => return None,
    };
    let path = cwd.join(path);
    (crate::asset_view::kind(&path) == Some(crate::asset_view::Kind::Image) && path.is_file()).then_some(path)
}

fn file_target(target: &str, cwd: &Path) -> Option<(PathBuf, Option<usize>, Option<usize>)> {
    let number = |s: &str| s.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0);
    let (path, line, column) = match target.split_once('#') {
        Some((path, anchor)) => {
            let anchor = anchor.strip_prefix('L')?;
            (path, number(anchor), anchor.split_once('C').and_then(|(_, c)| number(c)))
        }
        None => {
            // Suffix `:line` or `:line:column` (the drive letter colon does not count).
            let mut parts = target.rsplitn(3, ':');
            let (last, mid) = (parts.next()?, parts.next());
            match (number(last).filter(|_| last.chars().all(|c| c.is_ascii_digit())), mid) {
                (Some(n), Some(mid)) if !mid.is_empty() && mid.chars().all(|c| c.is_ascii_digit()) => {
                    (&target[..target.len() - last.len() - mid.len() - 2], number(mid), Some(n))
                }
                (Some(n), Some(_)) => (&target[..target.len() - last.len() - 1], Some(n), None),
                _ => (target, None, None),
            }
        }
    };
    if path.is_empty() || path.contains("://") && !path.starts_with("file://") {
        return None;
    }
    let path = match path.starts_with("file://") {
        true => lsp::uri_to_path(path)?,
        false => cwd.join(path.replace("%20", " ")),
    };
    Some((path, line, column))
}

/// Tools the editor provides to the agent (answered by `Workspace::agent_tool`), like the MCP server
/// of the VS Code IDE extension.
fn editor_tools() -> Vec<McpTool> {
    let tool = |name: &str, description: &str, input_schema: Value| McpTool { name: name.into(), description: description.into(), input_schema };
    let file = json!({"type": "string", "description": "File path: absolute, relative to the workspace root, or a file:// URI. The file does not need to be open in the editor."});
    // Position: line is required, then `symbol` (easier for the model than counting columns) or `column`.
    let position = |extra: Value| {
        let mut properties = json!({
            "file": file,
            "line": {"type": "integer", "minimum": 1, "description": "1-based line number."},
            "symbol": {"type": "string", "description": "Identifier on that line to query (its first whole-word occurrence). Preferred over column."},
            "column": {"type": "integer", "minimum": 1, "description": "1-based character column, used when symbol is not given."},
        });
        if let (Some(p), Value::Object(extra)) = (properties.as_object_mut(), extra) {
            p.extend(extra);
        }
        json!({"type": "object", "properties": properties, "required": ["file", "line"]})
    };
    vec![
        tool(
            "getDiagnostics",
            "Get language diagnostics (errors, warnings) from the editor's language servers. \
             Without a uri, returns diagnostics for every file that has them.",
            json!({
                "type": "object",
                "properties": {"uri": {"type": "string", "description": "Optional file URI (file:///...) or path to get diagnostics for."}},
            }),
        ),
        tool(
            "goToDefinition",
            "Find where the symbol at a position is defined, using the language server (semantic, not text search). \
             kind selects definition (default), declaration, typeDefinition, or implementation (implementations of a \
             trait/interface/abstract method). Returns {count, results: [{file, line, column, text}]}.",
            position(json!({"kind": {"type": "string", "enum": ["definition", "declaration", "typeDefinition", "implementation"]}})),
        ),
        tool(
            "findReferences",
            "Find every reference to the symbol at a position across the project, using the language server. More precise \
             than grep: it resolves the actual symbol, so unrelated identifiers with the same name are excluded. \
             Returns {count, results: [{file, line, column, text}]}.",
            position(json!({"includeDeclaration": {"type": "boolean", "description": "Include the declaration itself (default true)."}})),
        ),
        tool(
            "hover",
            "Get the language server's hover information for the symbol at a position: its type or signature and \
             documentation (markdown).",
            position(json!({})),
        ),
        tool(
            "documentSymbols",
            "Outline of a file: its classes, functions, methods, fields, etc. with kind and 1-based line ranges (nested in \
             children). Uses the language server, or a tree-sitter outline when no server is available.",
            json!({"type": "object", "properties": {"file": file}, "required": ["file"]}),
        ),
        tool(
            "callHierarchy",
            "Who calls the function/method at a position (direction incoming, default) or what it calls (outgoing), one              level deep, using the language server. Use it to see the impact of changing a function. Returns {symbol,              direction, count, results: [{name, kind, detail, file, line, callLines}]}; callLines are the 1-based lines              of the call sites (in the caller's file for incoming, in the symbol's own file for outgoing).",
            position(json!({"direction": {"type": "string", "enum": ["incoming", "outgoing"]}})),
        ),
        tool(
            "workspaceSymbols",
            "Search symbols (types, functions, ...) by name across the whole project through the running language servers. \
             Returns {count, results: [{name, kind, container, file, line}]}. rust-analyzer searches only types unless \
             the query ends with #.",
            json!({"type": "object", "properties": {"query": {"type": "string", "description": "Symbol name or fragment."}}, "required": ["query"]}),
        ),
    ]
}

/// Give a `uuid` to the oldest user message that has none and whose text is `text` (a message sent
/// from here, echoed by the CLI). `false` if nothing matches. A message that already has this `uuid` (see
/// [`take_started`]) matches whatever its text: the CLI joins messages it takes together in one echo.
fn attach_uuid<'a>(entries: impl IntoIterator<Item = &'a mut Entry>, text: &str, uuid: &str) -> bool {
    let mut entries: Vec<_> = entries.into_iter().filter(|e| matches!(e, Entry::User { .. })).collect();
    if entries.iter().any(|e| matches!(e, Entry::User { uuid: Some(id), .. } if id == uuid)) {
        return true;
    }
    let pending = entries.iter_mut().find_map(|e| match e {
        Entry::User { text: t, files, uuid: id @ None, .. } if user_prompt(files, t) == text => Some(id),
        _ => None,
    });
    pending.map(|id| *id = Some(uuid.to_string())).is_some()
}

/// The `@word` being typed right before the cursor: (char position of `@`, the word after it). `@`
/// must be at the start of the text or after a space, so email addresses don't open the popup.
fn mention_query(text: &str, cursor: usize) -> Option<(usize, String)> {
    let before: Vec<char> = text.chars().take(cursor).collect();
    let at = before.iter().rposition(|c| *c == '@' || c.is_whitespace())?;
    if before[at] != '@' || (at > 0 && !before[at - 1].is_whitespace()) {
        return None;
    }
    Some((at, before[at + 1..].iter().collect()))
}

/// `/word` at the start of the input before the cursor (no space yet): the word after `/`.
fn slash_query(text: &str, cursor: usize) -> Option<String> {
    let before: String = text.chars().take(cursor).collect();
    let query = before.strip_prefix('/')?;
    (!query.contains(char::is_whitespace)).then(|| query.to_string())
}

/// `/` menu content matching `query`, best match first; if `query` is empty, editor actions
/// then CLI slash commands in their order. Hidden commands (`_...`) and ones replaced by editor
/// actions are skipped.
fn slash_matches(agent: Agent, commands: &[SlashCommand], query: &str) -> Vec<Pick> {
    let supported = || ACTIONS.iter().filter(move |a| agent.supports(a.0));
    // Actions match by label or slash name, whichever is higher.
    let actions = supported().filter_map(|a| {
        let label = action_label(agent, a.0);
        let score = std::iter::once(label.as_str()).chain(a.3.iter().copied()).filter_map(|name| project::fuzzy_score(query, name)).max()?;
        Some((score, Pick::Action(a.0)))
    });
    let replaced = |name: &str| supported().any(|a| a.3.contains(&name));
    // Dialog commands not advertised by the CLI (`/status`, `/memory`, ...) can still be chosen.
    let dialogs: Vec<SlashCommand> = DIALOG_COMMANDS
        .iter()
        .filter(|d| agent.supports_dialog(d.2))
        .filter(|d| !commands.iter().any(|c| c.name == d.0))
        .map(|d| SlashCommand { name: d.0.into(), description: d.1.into(), argument_hint: String::new() })
        .chain((agent == Agent::Claude).then(aside::command))
        .collect();
    let commands = commands
        .iter()
        .chain(&dialogs)
        .filter(|c| !c.name.starts_with('_') && !replaced(&c.name))
        .filter_map(|c| Some((project::fuzzy_score(query, &c.name)?, Pick::Command(c.clone()))));
    let mut scored: Vec<(i64, Pick)> = actions.chain(commands).collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, pick)| pick).collect()
}

/// Editor action for input that is exactly `/name` (e.g. `/login`, `/resume`).
fn slash_action(agent: Agent, text: &str) -> Option<Action> {
    let name = text.trim().strip_prefix('/')?;
    ACTIONS.iter().find(|a| agent.supports(a.0) && a.3.contains(&name)).map(|a| a.0)
}

/// Action label in the `/` menu; the instruction file follows the agent.
fn action_label(agent: Agent, action: Action) -> String {
    match action {
        Action::Instructions => format!("Instructions ({})", agent.instructions()),
        _ => ACTIONS.iter().find(|a| a.0 == action).map_or("", |a| a.1).to_string(),
    }
}

/// The conversation as Markdown for Export session: user messages, agent answers, tool summaries.
fn export_text(agent: Agent, title: Option<&str>, entries: &[Entry], cwd: &Path) -> String {
    let mut out = format!("# {}\n\n", title.map_or_else(|| format!("{} session", agent.name()), str::to_string));
    for entry in entries {
        match entry {
            Entry::User { text, files, .. } => out += &format!("## You\n\n{}\n\n", user_prompt(files, text)),
            Entry::Text { text, .. } => out += &format!("## {}\n\n{text}\n\n", agent.short()),
            Entry::Tool(t) => out += &format!("> {} {}\n\n", t.name, tool_summary(&t.input, cwd)),
            Entry::Error(text) => out += &format!("> Error: {text}\n\n"),
            Entry::Notice(_) | Entry::ModelSwitch(_) | Entry::Thinking(_) => {}
        }
    }
    out
}

/// Size of `image` scaled down (proportionally) until it fits in `area`, at most `max_scale` times
/// its original size.
fn fit_size(image: (f32, f32), area: (f32, f32), max_scale: f32) -> (f32, f32) {
    let scale = (area.0 / image.0.max(1.)).min(area.1 / image.1.max(1.)).min(max_scale).max(0.);
    (image.0 * scale, image.1 * scale)
}

/// Image format from the extension of an attachable file (see [`prepare_image`]).
fn image_format(path: &Path) -> Option<ImageFormat> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        "bmp" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

/// Height of the sticky prompt bubble (same as a one-line prompt bubble in the conversation) and its background
/// strip.
const STICKY_BUBBLE_HEIGHT: f32 = 38.;
const STICKY_BAND_HEIGHT: f32 = STICKY_BUBBLE_HEIGHT + 16.;

/// Verb of the working indicator label, changing every 4 seconds (wall clock seconds `secs`), like the
/// VS Code extension. Step 7 is coprime with 24, so every word gets a turn before repeating.
fn working_verb(secs: u64) -> &'static str {
    const VERBS: [&str; 24] = [
        "Working", "Thinking", "Pondering", "Brewing", "Tinkering", "Mulling", "Crafting", "Cooking",
        "Weaving", "Untangling", "Sketching", "Wrangling", "Noodling", "Puzzling", "Conjuring", "Assembling",
        "Polishing", "Simmering", "Musing", "Churning", "Forging", "Sifting", "Juggling", "Percolating",
    ];
    VERBS[(secs / 4 * 7 % VERBS.len() as u64) as usize]
}

/// Sticky prompt: the last prompt (entry index in `prompts`, sorted) that has passed the top of the viewport
/// (before the topmost item `top_item`), along with the strip's upward shift (≤ 0) as the next prompt
/// (its top from the top of the viewport: `top_of`, `None` if not visible) approaches from below.
fn sticky_prompt(prompts: &[usize], top_item: usize, top_of: impl Fn(usize) -> Option<f32>, height: f32) -> Option<(usize, f32)> {
    let at = prompts.iter().rposition(|&i| i < top_item)?;
    let push = prompts.get(at + 1).and_then(|&next| top_of(next)).map_or(0., |t| (t - height - 16.).min(0.));
    Some((prompts[at], push))
}

/// Text segment id stride between list items (id = item * this + segment order within the item).
const SEGMENT_STRIDE: usize = 1 << 20;

/// Key (entry count, last entry length) and matches (entry, order within the entry).
type SearchHits = ((usize, usize), Vec<(usize, usize)>);

/// Next/previous match from `at` (wrapping at the ends); without `at` starts from entry `top`.
fn next_hit(hits: &[(usize, usize)], at: Option<(usize, usize)>, top: usize, forward: bool) -> Option<(usize, usize)> {
    let from = at.unwrap_or((top, 0));
    match (forward, at.is_some()) {
        (true, true) => hits.iter().find(|h| **h > from),
        (true, false) => hits.iter().find(|h| **h >= from),
        (false, _) => hits.iter().rev().find(|h| **h < from),
    }
    .or(if forward { hits.first() } else { hits.last() })
    .copied()
}

/// Plain text of an entry for copying when the entry is not painted (e.g. Ctrl+A in a long chat).
fn entry_plain_text(entry: &Entry, cwd: &Path) -> String {
    match entry {
        Entry::User { text, files, .. } => user_prompt(files, text),
        Entry::Text { text, .. } | Entry::Thinking(text) | Entry::Error(text) | Entry::Notice(text) => text.clone(),
        Entry::Tool(t) => format!("{} {}", t.name, tool_summary(&t.input, cwd)),
        Entry::ModelSwitch(model) => format!("Switched to {model}"),
    }
}

/// Text sent to the CLI for a user message: `@path` for each attached file, then the message.
fn user_prompt(files: &[String], text: &str) -> String {
    let mut out: String = files.iter().map(|f| mention_text(f)).collect();
    out.push_str(text);
    out.trim_end().to_string()
}

/// Inverse of [`user_prompt`]: consecutive `@path` at the start of the message become the file list, the rest is text.
fn split_mentions(text: &str) -> (Vec<String>, String) {
    let mut files = Vec::new();
    let mut rest = text;
    while let Some(after) = rest.strip_prefix('@') {
        let (path, tail) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some((path, tail)) => (path, tail),
                None => break,
            },
            None => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
        };
        if path.is_empty() || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            break;
        }
        files.push(path.to_string());
        rest = tail.trim_start();
    }
    (files, rest.to_string())
}

/// Mention text for `path`; quoted if it has spaces.
fn mention_text(path: &str) -> String {
    match path.contains(char::is_whitespace) {
        true => format!("@\"{path}\" "),
        false => format!("@{path} "),
    }
}

/// `@path`, `@path#5`, or `@path#5-10` for a selection of lines 5–10 (VS Code extension format).
fn at_mention(path: &str, lines: Option<(usize, usize)>) -> String {
    match lines {
        Some((start, end)) if start == end => mention_text(&format!("{path}#{start}")),
        Some((start, end)) => mention_text(&format!("{path}#{start}-{end}")),
        None => mention_text(path),
    }
}

/// "Fix with Claude" prompt for diagnostics in `path` (project-relative, `/`): 1-based line and
/// its text (`error: message (source code)`).
pub(crate) fn fix_prompt(path: &str, problems: &[(usize, String)]) -> String {
    let first = problems.iter().map(|p| p.0).min().unwrap_or(1);
    let last = problems.iter().map(|p| p.0).max().unwrap_or(first);
    let at = at_mention(path, Some((first, last)));
    match problems {
        [(_, text)] => format!("Fix this problem in {}: {text}", at.trim_end()),
        _ => {
            let list: Vec<String> = problems.iter().map(|(line, text)| format!("- line {line}: {text}")).collect();
            format!("Fix these problems in {}:\n{}", at.trim_end(), list.join("\n"))
        }
    }
}

/// Code block of terminal output for a prompt; its fence is longer than any backtick run in its content.
fn terminal_block(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("Terminal output:\n{fence}\n{}\n{fence}\n", text.trim_end())
}

/// Compact token count: `950`, `36k`, `1.5M`.
fn token_count(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{}M", format!("{:.1}", n as f64 / 1e6).trim_end_matches(".0")),
        n if n >= 1000 => format!("{}k", (n + 500) / 1000),
        n => n.to_string(),
    }
}

/// Context window meter: label, tooltip, and percent (`None` if the window size is not known yet).
fn context_usage(agent: Agent, tokens: u64, window: Option<u64>) -> (String, String, Option<u64>) {
    let used = token_count(tokens);
    match window.filter(|w| *w > 0) {
        Some(w) => {
            let percent = tokens * 100 / w;
            let text = format!("Context window: {used} of {} tokens used. {} compacts the conversation automatically when it fills up.", token_count(w), agent.name());
            (format!("{percent}%"), text, Some(percent))
        }
        None => (used.clone(), format!("Context window: {used} tokens used."), None),
    }
}

/// The user's last choices in the composer (`mode`, `model`, `effort`, ...) are saved in `<dir>/<file>`
/// (one file per agent, [`Agent::choices_file`]) and reused by the next new chats,
/// and by reopened old sessions except in Claude (they keep their own model and mode). An empty object if missing or corrupt.
fn load_choices(dir: &Path, file: &str) -> Value {
    std::fs::read(dir.join(file)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// Index of the mode in `saved` choices ([`load_choices`]), or the agent's default.
fn saved_mode(agent: Agent, saved: &Value) -> usize {
    saved["mode"].as_str().and_then(|m| agent.modes().iter().position(|x| x.0 == m && m != claude_chat::BYPASS)).unwrap_or(agent.default_mode())
}

/// Save one choice; other keys are left alone (they may be written by other tabs/windows).
fn save_choice(dir: &Path, file: &str, key: &str, value: &str) -> std::io::Result<()> {
    let mut choices = load_choices(dir, file);
    choices[key] = json!(value);
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&dir.join(file), choices.to_string().as_bytes())
}

fn remember_choice(file: &str, key: &str, value: &str) {
    if let Some(dir) = platform::config_dir() {
        // ponytail: write failures are ignored; all that's lost is the next tab's default choice.
        save_choice(&dir, file, key, value).ok();
    }
}

/// Effort level name for the UI (`xhigh` → `Extra high`).
fn effort_name(level: &str) -> String {
    EFFORTS.iter().find(|e| e.0 == level).map_or_else(|| level.to_string(), |e| e.1.to_string())
}

/// Best files for `query` (fuzzy, like Go to File).
fn mention_matches(files: &[String], query: &str) -> Vec<String> {
    let mut scored: Vec<(i64, &String)> = files.iter().filter_map(|f| Some((project::fuzzy_score(query, f)?, f))).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
    scored.into_iter().take(MAX_MENTIONS).map(|(_, f)| f.clone()).collect()
}

/// Model chip label: the name of the user's chosen model, if none chosen the name of the model
/// in use by the CLI (`claude-opus-5-5` → `Opus 5.5`), if unknown the id as is.
fn model_label(models: &[ModelInfo], choice: Option<&str>, current: Option<&str>) -> Option<String> {
    // Before the first message the CLI hasn't named its model: use the `default` alias result.
    let current = current.or_else(|| models.iter().find(|m| m.value == "default").map(|m| m.resolved.as_str()));
    let named = match choice {
        Some(choice) => models.iter().find(|m| m.value == choice),
        // The `default` alias is skipped so the label names the model, not "Default".
        None => models.iter().find(|m| Some(m.resolved.as_str()) == current && m.value != "default"),
    };
    named.map(|m| m.display_name.clone()).or_else(|| current.map(str::to_string))
}

/// Close tool cards that opened by themselves (untouched by the user, not waiting for permission); their ids
/// are returned for the close animation.
fn collapse_auto_open(entries: &mut [Entry]) -> Vec<String> {
    let mut closed = Vec::new();
    for entry in entries {
        if let Entry::Tool(t) = entry
            && t.open
            && !t.touched
            && t.permission.is_none()
        {
            t.open = false;
            closed.push(t.id.clone());
        }
    }
    closed
}

/// Default size of `chat.fontSize` / `chat.editor.fontSize`: text sizes in the agent tab are written for these.
const BASE_TEXT: f32 = 13.5;
const BASE_CODE: f32 = 12.5;

fn text_scale(settings: &Settings) -> f32 {
    settings.chat_font_size.clamp(8., 32.) / BASE_TEXT
}

fn code_scale(settings: &Settings) -> f32 {
    settings.chat_editor_font_size.clamp(6., 32.) / BASE_CODE
}

fn chat_font(settings: &Settings) -> SharedString {
    settings.chat_font().unwrap_or(platform::default_ui_font()).to_string().into()
}

/// Compact relative time for the history list: `now`, `5m`, `3h`, `2d`.
pub(crate) fn ago(time: SystemTime) -> String {
    let s = SystemTime::now().duration_since(time).map_or(0, |d| d.as_secs());
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Quota reset time in the user's local clock (see [`clock_time`]).
pub(crate) fn reset_time(at: i64, now: i64) -> String {
    clock_time(at, now, platform::utc_offset_seconds())
}

/// Time `at` (Unix seconds) in local clock relative to `now`: `today 14:30`,
/// `tomorrow 09:00`, `Mon 10:00` within the next week, `next Mon 10:00` exactly a week ahead.
fn clock_time(at: i64, now: i64, offset: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let local = at + offset;
    let (day, minute) = (local.div_euclid(86400), local.rem_euclid(86400) / 60);
    let clock = format!("{:02}:{:02}", minute / 60, minute % 60);
    // January 1, 1970 was a Thursday.
    let weekday = DAYS[(day + 4).rem_euclid(7) as usize];
    match day - (now + offset).div_euclid(86400) {
        ..=0 => format!("today {clock}"),
        1 => format!("tomorrow {clock}"),
        2..=6 => format!("{weekday} {clock}"),
        _ => format!("next {weekday} {clock}"),
    }
}

/// Short note beside the tool name: path (relative to the project), command, pattern, etc.
/// Shell command tool: its card is `$ command` + output.
fn is_shell(name: &str) -> bool {
    matches!(name, "Bash" | "PowerShell" | "Shell")
}

/// Tool header title on the timeline: (bold main text, dim note, file opened when the main
/// text is clicked). File: file name + its folder; Bash: its description; search: pattern + its folder.
fn tool_title(name: &str, input: &Value, cwd: &Path) -> (String, String, Option<PathBuf>) {
    let relative = |p: &str| {
        let p = Path::new(p);
        p.strip_prefix(cwd).unwrap_or(p).display().to_string()
    };
    if let Some(pattern) = input["pattern"].as_str() {
        return (pattern.to_string(), input["path"].as_str().map(relative).unwrap_or_default(), None);
    }
    for key in ["file_path", "notebook_path", "path"] {
        if let Some(p) = input[key].as_str() {
            let path = cwd.join(p);
            let file = path.file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().into_owned());
            let folder = Path::new(&relative(p)).parent().map(|d| d.display().to_string()).unwrap_or_default();
            return (file, folder, Some(path));
        }
    }
    match input["description"].as_str().filter(|_| is_shell(name)) {
        Some(description) => (description.to_string(), String::new(), None),
        None => (tool_summary(input, cwd), String::new(), None),
    }
}

/// The command inside the shell call Codex wraps it in (`"C:\\...\\powershell.exe" -Command 'ls'`), for titles.
fn plain_command(command: &str) -> &str {
    let inner = [" -Command '", " -lc '", " -c '"].iter().find_map(|flag| {
        let (shell, rest) = command.split_once(flag)?;
        let shell = shell.trim_matches('"').rsplit(['/', '\\']).next()?.trim_end_matches(".exe");
        rest.strip_suffix('\'').filter(|_| matches!(shell, "powershell" | "pwsh" | "bash" | "zsh" | "sh"))
    });
    inner.filter(|c| !c.trim().is_empty()).unwrap_or(command)
}

fn tool_summary(input: &Value, cwd: &Path) -> String {
    for key in ["file_path", "notebook_path", "path"] {
        if let Some(p) = input[key].as_str() {
            let p = Path::new(p);
            return p.strip_prefix(cwd).unwrap_or(p).display().to_string();
        }
    }
    if let Some(todos) = input["todos"].as_array() {
        let done = todos.iter().filter(|t| t["status"] == "completed").count();
        return format!("{done} of {} done", todos.len());
    }
    if let Some(question) = input["questions"][0]["question"].as_str() {
        return question.to_string();
    }
    ["command", "pattern", "url", "query", "description", "prompt"]
        .iter()
        .find_map(|k| input[k].as_str())
        .map(|s| plain_command(s).lines().next().unwrap_or_default().to_string())
        .unwrap_or_default()
}

/// `AskUserQuestion` input plus `answers` (question text -> selected label, multiple labels
/// joined with `, ` in option order), the format the CLI reads. `None` if any is unanswered.
/// Image for the API: PNG/JPEG/GIF/WebP are sent as is if not too large (API limit
/// 5 MB after base64); otherwise (BMP from the Windows clipboard, large images) converted to PNG
/// with the longest side at most 1568 px, the size the API recommends.
fn prepare_image(format: ImageFormat, bytes: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    const MAX_BYTES: usize = 3_750_000;
    const MAX_SIDE: u32 = 1568;
    let direct = match format {
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::Webp => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = direct
        && bytes.len() <= MAX_BYTES
    {
        return Some((mime, bytes.to_vec()));
    }
    let decoder = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        // ponytail: large WebP/TIFF/SVG and icons are skipped; add the `image` feature if needed.
        _ => return None,
    };
    let mut decoded = image::load_from_memory_with_format(bytes, decoder).ok()?;
    if decoded.width().max(decoded.height()) > MAX_SIDE {
        decoded = decoded.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    }
    let mut png = Vec::new();
    decoded.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(("image/png", png))
}

/// File content before and after an Edit/Write tool. `original` = original content from the CLI (the tool has
/// run); if absent, the current file content from `current` (the tool is still waiting for permission).
/// `None` if the text replaced by Edit is not in the file.
fn diff_texts(name: &str, input: &Value, original: Option<&str>, current: impl FnOnce() -> Option<String>) -> Option<(String, String)> {
    let before = original.map(str::to_string).or_else(current).unwrap_or_default();
    let after = match name {
        "Write" => input["content"].as_str()?.to_string(),
        "Edit" => apply_edit(&before, input)?,
        // Edits applied in sequence on the previous edit's result (Codex: one edit per hunk).
        "MultiEdit" => input["edits"].as_array()?.iter().try_fold(before.clone(), |text, edit| apply_edit(&text, edit))?,
        _ => return None,
    };
    Some((before, after))
}

/// `before` with `old_string` replaced by `new_string` (once, or all if `replace_all`).
fn apply_edit(before: &str, input: &Value) -> Option<String> {
    let (old, new) = (input["old_string"].as_str()?, input["new_string"].as_str()?);
    // CRLF file: `\n` in the CLI input matches `\r\n` in the file.
    let crlf = (!before.contains(old) && before.contains("\r\n")).then(|| (old.replace('\n', "\r\n"), new.replace('\n', "\r\n")));
    let (old, new) = crlf.as_ref().map_or((old, new), |(o, n)| (o.as_str(), n.as_str()));
    if old.is_empty() || !before.contains(old) {
        return None;
    }
    Some(match input["replace_all"].as_bool().unwrap_or(false) {
        true => before.replace(old, new),
        false => before.replacen(old, new, 1),
    })
}

/// Compact running duration: `45s`, `3m 12s`, `1h 05m`.
fn elapsed_label(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs / 60 % 60),
    }
}

/// A message sent while the agent was working, not consumed yet.
struct Queued {
    entry: Entry,
    /// The message as the CLI got it; only Claude can give one back (see `AgentView::send_now`).
    sent: Option<claude::Sent>,
    /// "Send now" was clicked.
    sending: bool,
}

impl Queued {
    fn uuid(&self) -> Option<&str> {
        self.sent.as_ref().map(claude::Sent::uuid)
    }
}

/// The queued message Claude reports to have started on, by uuid: one at a time, because after "Send now"
/// the others stay queued. The echo of the message counts too, should a CLI not report the start.
fn take_started(queued: &mut Vec<Queued>, event: &Event) -> Option<Entry> {
    let started = match event {
        Event::Other(v) if v["type"] == "command_lifecycle" && v["state"] == "started" => v["command_uuid"].as_str()?,
        Event::User { uuid, .. } => uuid,
        _ => return None,
    };
    let at = queued.iter().position(|q| q.uuid() == Some(started))?;
    let mut entry = queued.remove(at).entry;
    if let Entry::User { uuid, .. } = &mut entry {
        *uuid = Some(started.to_string());
    }
    Some(entry)
}

/// Event marking that the CLI has consumed all queued messages, for agents that don't tell which ones (all
/// but Claude) and for a stopped process: the message is inserted along with the next tool
/// result in the main conversation, or becomes a new turn (`init` after the previous turn
/// finished; the first turn's `init` arrives while `busy`). If the process stops, the message is still
/// shown in the chat.
fn consumes_queue(event: &Event, busy: bool) -> bool {
    match event {
        Event::Init { .. } => !busy,
        Event::ToolResult { parent, .. } => parent.is_none(),
        Event::Exited { .. } => true,
        _ => false,
    }
}

/// Release permission `request_id` (or all of them) from `tool` and its subagents.
fn clear_permission(tool: &mut Tool, request_id: Option<&str>) {
    if tool.permission.as_ref().is_some_and(|p| request_id.is_none_or(|id| p.request_id == id)) {
        tool.permission = None;
    }
    tool.children.iter_mut().for_each(|c| clear_permission(c, request_id));
}

/// `AskUserQuestion` input with `answers` (question text → selected label, joined with ", ").
/// The "Other" choice (index after the last option) uses that question's `other` field. `None`
/// if any question is unanswered or its "Other" field is empty.
fn answered_input(input: &Value, picked: &[Vec<usize>], other: &[String]) -> Option<Value> {
    let questions = input["questions"].as_array().filter(|q| q.len() == picked.len())?;
    let mut answers = serde_json::Map::new();
    for (qi, (q, picked)) in questions.iter().zip(picked).enumerate() {
        let answer = question_answer(q, picked, other.get(qi).map_or("", String::as_str))?;
        answers.insert(q["question"].as_str()?.to_string(), answer.into());
    }
    let mut input = input.clone();
    input["answers"] = answers.into();
    Some(input)
}

/// Answer to one `AskUserQuestion` question: selected labels joined with ", " (the `other` field for
/// the "Other" choice). `None` if unanswered or its "Other" field is empty.
fn question_answer(q: &Value, picked: &[usize], other: &str) -> Option<String> {
    let options = q["options"].as_array()?;
    let mut labels: Vec<&str> = options.iter().enumerate().filter(|(i, _)| picked.contains(i)).filter_map(|(_, o)| o["label"].as_str()).collect();
    if picked.contains(&options.len()) {
        labels.push(Some(other.trim()).filter(|t| !t.is_empty())?);
    }
    (!labels.is_empty()).then(|| labels.join(", "))
}


/// Tool input as text: Bash command as is, otherwise pretty JSON.
fn input_text(input: &Value) -> String {
    match input["command"].as_str().or(input["script"].as_str()) {
        Some(command) => clip_lines(command),
        None => clip_lines(&serde_json::to_string_pretty(input).unwrap_or_default()),
    }
}

/// Lines of streaming output shown in the tool card.
const LIVE_LINES: usize = 12;
/// Latest steps of a running subagent shown while its card is closed.
const LIVE_STEPS: usize = 4;

/// The last `n` lines of `text` (without trailing empty lines), preceded by the number hidden.
fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let hidden = lines.len().saturating_sub(n);
    let tail = lines[hidden..].join("\n");
    match hidden {
        0 => tail,
        _ => format!("… {hidden} earlier lines\n{tail}"),
    }
}

fn clip_lines(text: &str) -> String {
    clip_lines_to(text, MAX_LINES)
}

/// Command and output lines shown in the shell card.
const SHELL_LINES: usize = 12;

fn clip_lines_to(text: &str, max: usize) -> String {
    let total = text.lines().count();
    let mut out = text.lines().take(max).collect::<Vec<_>>().join("\n");
    if total > max {
        out.push_str(&format!("\n… {} more lines", total - max));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_session_takes_over_its_saved_title() {
        let history = [SessionInfo::new("a", "Other", UNIX_EPOCH), SessionInfo::new("b", "AI title", UNIX_EPOCH)];
        assert_eq!(newer_title(&history, Some("b"), Some("first prompt")), Some("AI title"));
        assert_eq!(newer_title(&history, Some("b"), Some("AI title")), None, "nothing to redraw");
        assert_eq!(newer_title(&history, Some("c"), Some("first prompt")), None, "not saved yet: keeps the prompt");
        assert_eq!(newer_title(&history, None, None), None, "a new chat");
        let unnamed = [SessionInfo::new("b", "Untitled", UNIX_EPOCH)];
        assert_eq!(newer_title(&unnamed, Some("b"), Some("first prompt")), None, "the prompt says more");
    }

    #[test]
    fn only_the_newest_auto_opened_tool_stays_open() {
        let tool = |id: &str, name: &str| Tool::new(id.into(), name.into(), json!({}), None);
        let (mut touched, read) = (tool("b", "Bash"), tool("r", "Read"));
        touched.touched = true;
        let mut entries = vec![Entry::Tool(Box::new(tool("a", "Bash"))), Entry::Tool(Box::new(touched)), Entry::Tool(Box::new(read)), Entry::Tool(Box::new(tool("e", "Edit")))];
        assert_eq!(collapse_auto_open(&mut entries), ["a", "e"]);
        let open: Vec<bool> = entries.iter().map(|e| matches!(e, Entry::Tool(t) if t.open)).collect();
        assert_eq!(open, [false, true, false, false], "the one opened by the user stays; Read is closed anyway");
    }

    #[test]
    fn chat_font_settings_scale_from_defaults() {
        let mut s = Settings::default();
        assert_eq!((text_scale(&s), code_scale(&s)), (1., 1.), "default = old look");
        assert_eq!(chat_font(&s).as_ref(), platform::default_ui_font());
        (s.chat_font_size, s.chat_editor_font_size, s.chat_font_family) = (27., 25., "Inter".into());
        assert_eq!((text_scale(&s), code_scale(&s), chat_font(&s).as_ref()), (2., 2., "Inter"));
        s.chat_font_size = 0.;
        assert!(text_scale(&s) > 0.5, "unreasonable size is clamped");
    }

    use super::*;

    #[test]
    fn tool_image_only_for_generated_images() {
        let dir = std::env::temp_dir().join(format!("tubruk-tool-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), b"x").unwrap();
        std::fs::write(dir.join("a.rs"), b"x").unwrap();
        let ok = Some(&(String::new(), false));
        let read = |p: &str| json!({"file_path": p});
        assert_eq!(tool_image("Read", &read("a.png"), ok, &dir), None, "images only read by the agent are not shown");
        assert_eq!(tool_image("ViewImage", &read("a.png"), ok, &dir), None);
        assert_eq!(tool_image("Read", &read("a.rs"), ok, &dir), None);
        assert_eq!(tool_image("Read", &read("a.png"), None, &dir), None); // not finished yet
        assert_eq!(tool_image("Read", &read("a.png"), Some(&(String::new(), true)), &dir), None);
        assert_eq!(tool_image("Read", &read("missing.png"), ok, &dir), None);
        assert_eq!(tool_image("ImageGeneration", &json!({}), Some(&("a.png\n".into(), false)), &dir), Some(dir.join("a.png")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn attached_files_round_trip_through_the_prompt() {
        let files = vec!["src/main.rs".to_string(), "My Docs/a b.txt".to_string()];
        let prompt = user_prompt(&files, "explain these");
        assert_eq!(prompt, "@src/main.rs @\"My Docs/a b.txt\" explain these");
        assert_eq!(split_mentions(&prompt), (files.clone(), "explain these".to_string()));
        assert_eq!(user_prompt(&files[..1], ""), "@src/main.rs");
        assert_eq!(split_mentions("@src/main.rs"), (vec!["src/main.rs".to_string()], String::new()));
        // An `@` in the middle or an email is not treated as an attachment.
        assert_eq!(split_mentions("mail me@x.com"), (Vec::new(), "mail me@x.com".to_string()));
        assert_eq!(split_mentions("@ hello"), (Vec::new(), "@ hello".to_string()));
    }

    #[test]
    fn preview_frame_fits_the_image_without_upscaling() {
        assert_eq!(fit_size((1920., 1080.), (960., 960.), 1.), (960., 540.));
        assert_eq!(fit_size((1000., 2000.), (800., 500.), 1.), (250., 500.));
        assert_eq!(fit_size((100., 50.), (800., 600.), 1.), (100., 50.), "small image is not enlarged");
    }

    #[test]
    fn dropped_images_are_recognized_by_extension() {
        assert_eq!(image_format(Path::new("shot.PNG")), Some(ImageFormat::Png));
        assert_eq!(image_format(Path::new("a/photo.jpeg")), Some(ImageFormat::Jpeg));
        assert_eq!(image_format(Path::new("src/main.rs")), None);
        assert_eq!(image_format(Path::new("Makefile")), None);
    }

    #[test]
    fn text_on_accent_buttons_meets_aa_contrast() {
        // Agent palettes only: the theme palette (`from_accent`) is not used for buttons.
        for p in [CLAUDE_PALETTE, CODEX_PALETTE, GEMINI_PALETTE] {
            assert_eq!(p.on_accent, 0xFFFFFFFF, "white button text");
            for bg in [strong_accent(p), deep_accent(p)] {
                let ratio = contrast(rgba(p.on_accent), bg);
                assert!(ratio >= 4.5, "button text contrast {bg:?}: {ratio:.2}:1");
                let hsla: gpui::Hsla = bg.into();
                assert!(hsla.s >= 0.75, "button fill is saturated, not accent mixed with black (dull): {bg:?} s={:.2}", hsla.s);
            }
            assert!(luminance(rgba(p.accent)) > 0.35, "decoration accent stays bright");
            for fill in p.spectrum.iter().flat_map(|s| s.fill) {
                let ratio = contrast(rgba(p.on_accent), rgba(fill));
                assert!(ratio >= 3., "icon on tile {fill:x}: {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn transcript_selection_overrides_inline_code_colors() {
        let code = gpui::HighlightStyle {
            color: Some(rgba(0x8FA7FFFF).into()),
            background_color: Some(rgba(0x8FA7FF29).into()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        for theme in theme::Theme::builtin() {
            let selection = transcript_selection_style(&theme);
            let foreground = selection.color.unwrap();
            let background = selection.background_color.unwrap();
            assert!(contrast(foreground.into(), background.into()) >= 4.5);
            let result = apply_transcript_selection([(2..8, code), (10..16, code)].into_iter(), 5..13, selection);
            let selected_code = gpui::HighlightStyle { font_weight: code.font_weight, ..selection };
            assert_eq!(result, vec![(2..5, code), (5..8, selected_code), (8..10, selection), (10..13, selected_code), (13..16, code)]);
        }
    }

    #[test]
    fn mention_query_before_cursor() {
        assert_eq!(mention_query("look at @src/ma", 15), Some((8, "src/ma".into())));
        assert_eq!(mention_query("@", 1), Some((0, String::new())));
        assert_eq!(mention_query("mail me@x.com", 13), None, "@ in the middle of a word");
        assert_eq!(mention_query("@a.rs done", 10), None, "cursor is already past the space");
        assert_eq!(mention_query("@a.rs and @b", 5), Some((0, "a.rs".into())), "only text before the cursor");
        let files = ["src/main.rs", "crates/x/src/lib.rs", "README.md"].map(String::from);
        assert_eq!(mention_matches(&files, "main")[0], "src/main.rs");
        assert_eq!(mention_matches(&files, "zzz"), Vec::<String>::new());
        assert_eq!(mention_matches(&files, "").len(), 3);
    }

    #[test]
    fn slash_menu_lists_actions_then_commands() {
        assert_eq!(slash_query("/comp", 5).as_deref(), Some("comp"));
        assert_eq!(slash_query("/compact now", 12), None, "after a space it is already an argument");
        assert_eq!(slash_query("a /x", 4), None, "only at the start of the input");
        let command = |name: &str| SlashCommand { name: name.into(), description: String::new(), argument_hint: String::new() };
        let commands = [command("compact"), command("clear"), command("__hidden"), command("review"), command("context")];
        let claude = Agent::Claude;
        let all = slash_matches(claude, &commands, "");
        let actions = ACTIONS.iter().filter(|a| claude.supports(a.0)).count();
        // `context` from the CLI; other dialog commands are added even if not advertised by the CLI.
        assert_eq!(all.len(), actions + 3 + DIALOG_COMMANDS.len() - 1 + 1, "`/btw` added, clear replaced by an editor action, __hidden not shown");
        assert_eq!(all[0], Pick::Action(Action::Attach));
        assert_eq!(all[actions], Pick::Command(command("compact")), "the CLI's /compact is not replaced by a Codex-specific action");
        assert_eq!(slash_matches(claude, &commands, "rev"), vec![Pick::Command(command("review"))]);
        assert!(slash_matches(claude, &commands, "clear").contains(&Pick::Action(Action::Clear)));
        assert_eq!(slash_matches(claude, &commands, "contex")[0], Pick::Command(command("context")), "better match than Past conversations");
        // Action slash names are matched too; CLI commands with the same name are hidden.
        assert_eq!(slash_matches(claude, &commands, "login")[0], Pick::Action(Action::Login));
        assert_eq!(slash_matches(claude, &commands, "resume")[0], Pick::Action(Action::History));
        assert!(!slash_matches(claude, &[command("config")], "config").contains(&Pick::Command(command("config"))));
        assert_eq!(slash_action(claude, " /logout "), Some(Action::Logout));
        assert_eq!(slash_action(claude, "/undo"), Some(Action::Rewind));
        assert_eq!(slash_action(claude, "/login now"), None);
        assert_eq!(slash_action(claude, "/compact"), None);
    }

    #[test]
    fn live_output_shows_the_tail() {
        assert_eq!(tail_lines("a\nb\n", 5), "a\nb");
        let many: String = (1..=20).map(|i| format!("{i}\n")).collect();
        assert_eq!(tail_lines(&many, 3), "… 17 earlier lines\n18\n19\n20");
    }

    #[test]
    fn gemini_menu_offers_only_what_acp_can_do() {
        let gemini = Agent::Gemini;
        let usage = SlashCommand { name: "usage".into(), description: String::new(), argument_hint: String::new() };
        let all = slash_matches(gemini, std::slice::from_ref(&usage), "");
        for action in [Action::Rewind, Action::Review, Action::Compact, Action::Fast, Action::Thinking, Action::Hooks] {
            assert!(!all.contains(&Pick::Action(action)), "{action:?}");
        }
        assert!(all.contains(&Pick::Action(Action::Login)) && all.contains(&Pick::Command(usage)));
        assert_eq!(dialog::command_request("/usage").filter(|s| gemini.supports_dialog(s)), None, "answered by the CLI in the chat");
        assert_eq!(gemini.modes()[gemini.default_mode()].0, gemini_chat::MODE_DEFAULT);
        assert_eq!(Agent::from_key("gemini"), Some(gemini));
    }

    #[test]
    fn codex_menu_drops_claude_only_actions_and_adds_its_own() {
        let codex = Agent::Codex;
        let all = slash_matches(codex, &[], "");
        for action in [Action::Thinking, Action::Permissions, Action::Hooks, Action::Plugins, Action::Config] {
            assert!(!all.contains(&Pick::Action(action)), "{action:?} is Claude-only");
        }
        for action in [Action::Review, Action::Compact, Action::Fast, Action::Rewind, Action::Login] {
            assert!(all.contains(&Pick::Action(action)), "{action:?} exists in Codex");
        }
        let dialogs: Vec<&str> = all.iter().filter_map(|p| if let Pick::Command(c) = p { Some(c.name.as_str()) } else { None }).collect();
        assert_eq!(dialogs, ["mcp", "skills"], "only dialogs Codex can answer");
        assert_eq!(dialog::command_request("/mcp").filter(|s| codex.supports_dialog(s)), Some("mcp_status"));
        assert_eq!(dialog::command_request("/context").filter(|s| codex.supports_dialog(s)), None);
        assert_eq!(slash_action(codex, "/compact"), Some(Action::Compact));
        assert_eq!(slash_action(codex, "/review"), Some(Action::Review));
        assert_eq!(slash_action(codex, "/hooks"), None);
        assert_eq!(action_label(codex, Action::Instructions), "Instructions (AGENTS.md)");
        assert_eq!(action_label(Agent::Claude, Action::Instructions), "Instructions (CLAUDE.md)");
        assert_eq!(codex.modes()[codex.default_mode()].0, codex::MODE_AUTO);
    }

    #[test]
    fn multi_edit_diff_applies_each_hunk() {
        let edits = json!({"edits": [{"old_string": "a", "new_string": "A"}, {"old_string": "c", "new_string": "C"}]});
        assert_eq!(diff_texts("MultiEdit", &edits, Some("a\nb\nc\n"), || None), Some(("a\nb\nc\n".into(), "A\nb\nC\n".into())));
        assert_eq!(diff_texts("MultiEdit", &edits, Some("x"), || None), None, "hunk does not match");
    }

    #[test]
    fn export_lists_messages_and_tools() {
        let entries = [
            Entry::User { text: "fix it".into(), files: Vec::new(), context: None, images: Vec::new(), uuid: None },
            Entry::Thinking("hmm".into()),
            Entry::Tool(Box::new(Tool::new("t1".into(), "Read".into(), json!({"file_path": "src/main.rs"}), None))),
            Entry::Text { text: "Done.".into(), blocks: Vec::new() },
        ];
        let text = export_text(Agent::Claude, Some("Fix"), &entries, Path::new("."));
        assert_eq!(text, "# Fix\n\n## You\n\nfix it\n\n> Read src/main.rs\n\n## Claude\n\nDone.\n\n");
        assert!(export_text(Agent::Codex, None, &entries, Path::new(".")).starts_with("# Codex session\n\n"));
    }

    #[test]
    fn choices_survive_reload() {
        let dir = std::env::temp_dir().join(format!("ce-claude-choices-{}", std::process::id()));
        let file = Agent::Claude.choices_file();
        assert_eq!(load_choices(&dir, file), json!({}), "no file yet");
        save_choice(&dir, file, "mode", "plan").unwrap();
        save_choice(&dir, file, "effort", "high").unwrap();
        save_choice(&dir, file, "mode", "acceptEdits").unwrap();
        assert_eq!(load_choices(&dir, file), json!({"mode": "acceptEdits", "effort": "high"}), "other keys are not overwritten");
        assert_eq!(load_choices(&dir, Agent::Codex.choices_file()), json!({}), "Codex choices are separate");
        std::fs::write(dir.join(file), b"broken").unwrap();
        assert_eq!(load_choices(&dir, file), json!({}), "corrupt file: start empty");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mention_text_and_effort_names() {
        assert_eq!(mention_text("src/main.rs"), "@src/main.rs ");
        assert_eq!(mention_text("My Docs/a.txt"), "@\"My Docs/a.txt\" ");
        assert_eq!(effort_name("xhigh"), "Extra high");
        assert_eq!(effort_name("turbo"), "turbo");
        assert_eq!(at_mention("src/a.rs", None), "@src/a.rs ");
        assert_eq!(at_mention("src/a.rs", Some((5, 5))), "@src/a.rs#5 ");
        assert_eq!(at_mention("src/a.rs", Some((5, 10))), "@src/a.rs#5-10 ");
    }

    #[test]
    fn model_label_names_the_model() {
        let model = |value: &str, resolved: &str, name: &str| ModelInfo {
            value: value.into(),
            resolved: resolved.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: Vec::new(),
        };
        let models = [model("default", "claude-opus-5-5", "Default (recommended)"), model("opus", "claude-opus-5-5", "Opus 5.5")];
        assert_eq!(model_label(&models, None, Some("claude-opus-5-5")).as_deref(), Some("Opus 5.5"));
        assert_eq!(model_label(&models, Some("default"), Some("claude-opus-5-5")).as_deref(), Some("Default (recommended)"));
        assert_eq!(model_label(&models, None, Some("claude-x")).as_deref(), Some("claude-x"));
        assert_eq!(model_label(&models, None, None).as_deref(), Some("Opus 5.5"));
        assert_eq!(model_label(&[], None, None), None);
    }

    #[test]
    fn context_label_and_block() {
        let file = IdeContext { path: PathBuf::from("src").join("main.rs"), selection: None };
        assert_eq!(file.label(), "main.rs");
        assert!(file.block().starts_with("<ide_opened_file>The user opened the file "));
        let one = IdeContext { selection: Some((3, 3, "x".into())), ..file };
        assert_eq!(one.label(), "main.rs:3");
        let many = IdeContext { selection: Some((3, 5, "a\nb".into())), ..one };
        assert_eq!(many.label(), "main.rs:3-5");
        assert!(many.block().contains("selected the lines 3 to 5 from "));
        assert!(many.block().contains(":\na\nb\n\nThis may or may not"));
    }

    #[test]
    fn fix_prompts_mention_the_lines() {
        let one = fix_prompt("src/a.rs", &[(12, "error: mismatched types (rustc E0308)".into())]);
        assert_eq!(one, "Fix this problem in @src/a.rs#12: error: mismatched types (rustc E0308)");
        let many = fix_prompt("src/a.rs", &[(14, "warning: unused".into()), (12, "error: x".into())]);
        assert_eq!(many, "Fix these problems in @src/a.rs#12-14:\n- line 14: warning: unused\n- line 12: error: x");
    }

    #[test]
    fn terminal_output_becomes_fenced_block() {
        assert_eq!(terminal_block("$ cargo build\nerror\n"), "Terminal output:\n```\n$ cargo build\nerror\n```\n");
        assert!(terminal_block("a ```` b").contains("\n`````\n"), "fence longer than its content");
    }

    #[test]
    fn context_meter_labels() {
        assert_eq!(token_count(950), "950");
        assert_eq!(token_count(35_645), "36k");
        assert_eq!(token_count(1_000_000), "1M");
        assert_eq!(token_count(1_500_000), "1.5M");
        let (label, text, percent) = context_usage(Agent::Claude, 350_000, Some(1_000_000));
        assert_eq!((label.as_str(), percent), ("35%", Some(35)));
        assert!(text.contains("350k of 1M"));
        assert_eq!(context_usage(Agent::Claude, 35_645, None).0, "36k", "window not known yet: token count only");
    }

    #[test]
    fn working_verb_changes_and_visits_every_word() {
        assert_eq!(working_verb(0), working_verb(3), "stays for 4 seconds");
        assert_ne!(working_verb(3), working_verb(4));
        let seen: std::collections::HashSet<_> = (0..24).map(|k| working_verb(k * 4)).collect();
        assert_eq!(seen.len(), 24);
    }

    #[test]
    fn sticky_prompt_is_the_last_one_scrolled_past() {
        // Prompts at entries 0, 3, 7; the top of entry 7 (from the top of the viewport) if visible.
        let prompts = [0, 3, 7];
        let far = |_| None;
        assert_eq!(sticky_prompt(&prompts, 0, far, 54.), None, "none has passed yet");
        assert_eq!(sticky_prompt(&prompts, 2, far, 54.), Some((0, 0.)));
        // The second prompt has passed: it is the one stuck; scrolling back restores the first.
        assert_eq!(sticky_prompt(&prompts, 5, far, 54.), Some((3, 0.)));
        // The next prompt is only 30 px from the top of the viewport: the strip is pushed up.
        assert_eq!(sticky_prompt(&prompts, 5, |i| (i == 7).then_some(30.), 54.), Some((3, 30. - 54. - 16.)));
        // Still far below: not pushed.
        assert_eq!(sticky_prompt(&prompts, 5, |i| (i == 7).then_some(400.), 54.), Some((3, 0.)));
    }

    #[test]
    fn model_wave_flows_right_within_bounds() {
        for i in 0..200 {
            let y = wave_y(i as f32 * 0.7, i as f32 * 0.05);
            assert!((0. ..=1.).contains(&y));
        }
        // The shape at x at t equals the shape at x - v·dt at t + dt (v = 4 / 0.35 px/second).
        let dt = 0.1;
        assert!((wave_y(20., 0.) - wave_y(20. + 4. / 0.35 * dt, dt)).abs() < 1e-4);
    }

    #[test]
    fn durations_are_compact() {
        // Thursday Jan 1 1970 08:00 WIB as "now".
        let (wib, now) = (7 * 3600, 3600);
        assert_eq!(clock_time(now + 6 * 3600 + 30 * 60, now, wib), "today 14:30");
        assert_eq!(clock_time(86400 + 2 * 3600, now, wib), "tomorrow 09:00");
        assert_eq!(clock_time(4 * 86400 + 3 * 3600, now, wib), "Mon 10:00");
        assert_eq!(clock_time(7 * 86400 + 3600, now, wib), "next Thu 08:00");
        // The day changes by local clock, not UTC: 23:30 UTC = 06:30 WIB the next day.
        assert_eq!(clock_time(23 * 3600 + 1800, now, wib), "tomorrow 06:30");
    }

    #[test]
    fn summaries_prefer_paths_relative_to_project() {
        let cwd = Path::new("/proj");
        assert_eq!(tool_summary(&json!({"file_path": "/proj/src/a.rs"}), cwd), Path::new("src/a.rs").display().to_string());
        assert_eq!(tool_summary(&json!({"file_path": "/other/b.rs"}), cwd), "/other/b.rs");
        assert_eq!(tool_summary(&json!({"command": "cargo test\n--all"}), cwd), "cargo test");
        assert_eq!(tool_summary(&json!({}), cwd), "");
    }

    #[test]
    fn pasted_images_become_api_formats() {
        let encode = |img: &image::RgbImage, format| {
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), format).unwrap();
            out
        };
        let small = image::RgbImage::new(4, 3);
        let png = encode(&small, image::ImageFormat::Png);
        assert_eq!(prepare_image(ImageFormat::Png, &png), Some(("image/png", png.clone())), "small PNG as is");
        // BMP (Windows clipboard) → PNG with the same size.
        let (mime, out) = prepare_image(ImageFormat::Bmp, &encode(&small, image::ImageFormat::Bmp)).unwrap();
        assert_eq!(mime, "image/png");
        let back = image::load_from_memory_with_format(&out, image::ImageFormat::Png).unwrap();
        assert_eq!((back.width(), back.height()), (4, 3));
        // A large image is scaled down to 1568 px on the longest side.
        let big = encode(&image::RgbImage::new(3136, 100), image::ImageFormat::Bmp);
        let back = image::load_from_memory(&prepare_image(ImageFormat::Bmp, &big).unwrap().1).unwrap();
        assert_eq!((back.width(), back.height()), (1568, 50));
        assert_eq!(prepare_image(ImageFormat::Svg, b"<svg/>"), None);
    }

    #[test]
    fn diff_texts_apply_edits() {
        let none = || None;
        let edit = json!({"file_path": "a", "old_string": "b\n", "new_string": "B\n"});
        // Waiting for permission: current file content + edit.
        assert_eq!(diff_texts("Edit", &edit, None, || Some("a\nb\nb\n".into())), Some(("a\nb\nb\n".into(), "a\nB\nb\n".into())));
        // Already ran: original content from the CLI, not the current file.
        assert_eq!(diff_texts("Edit", &edit, Some("b\n"), || Some("B\n".into())), Some(("b\n".into(), "B\n".into())));
        let all = json!({"old_string": "b", "new_string": "c", "replace_all": true});
        assert_eq!(diff_texts("Edit", &all, Some("bab"), none).unwrap().1, "cac");
        assert_eq!(diff_texts("Edit", &edit, Some("x\r\nb\r\n"), none).unwrap().1, "x\r\nB\r\n", "CRLF file");
        assert_eq!(diff_texts("Edit", &edit, Some("zzz"), none), None, "old text missing");
        assert_eq!(diff_texts("Write", &json!({"content": "new"}), None, none), Some((String::new(), "new".into())), "new file");
        assert_eq!(diff_texts("Read", &json!({}), None, none), None);
    }

    #[test]
    fn link_targets_become_file_locations() {
        let cwd = Path::new("/proj");
        let at = |t: &str| file_target(t, cwd);
        assert_eq!(at("src/a.rs"), Some((cwd.join("src/a.rs"), None, None)));
        assert_eq!(at("src/a.rs#L42"), Some((cwd.join("src/a.rs"), Some(42), None)));
        assert_eq!(at("src/a.rs#L42-L50"), Some((cwd.join("src/a.rs"), Some(42), None)));
        assert_eq!(at("src/a.rs#L42C5"), Some((cwd.join("src/a.rs"), Some(42), Some(5))));
        assert_eq!(at("a.rs:42"), Some((cwd.join("a.rs"), Some(42), None)));
        assert_eq!(at("a.rs:42:5"), Some((cwd.join("a.rs"), Some(42), Some(5))));
        assert_eq!(at("my%20file.rs"), Some((cwd.join("my file.rs"), None, None)));
        assert_eq!(at("C:\\x\\a.rs:7").map(|t| t.1), Some(Some(7)), "drive colon is not a line number");
        assert_eq!(at("C:\\x\\a.rs").map(|t| t.0), Some(cwd.join("C:\\x\\a.rs")));
        assert_eq!(at("file:///C:/x/a.rs#L3").map(|t| t.1), Some(Some(3)));
        assert_eq!(at("https://example.com"), None);
        assert_eq!(at("#section"), None, "document anchor, not a file");
    }

    #[test]
    fn echoed_messages_get_their_uuid() {
        let user = |text: &str, uuid: Option<&str>| Entry::User { text: text.into(), files: Vec::new(), context: None, images: Vec::new(), uuid: uuid.map(str::to_string) };
        let uuid_of = |e: &Entry| match e {
            Entry::User { uuid, .. } => uuid.clone(),
            _ => None,
        };
        let mut entries = vec![user("hi", Some("u0")), user("fix", None), user("hi", None), user("fix", None)];
        assert!(attach_uuid(&mut entries, "fix", "u1"));
        assert!(attach_uuid(&mut entries, "hi", "u2"), "messages that already have a uuid are skipped");
        assert!(attach_uuid(&mut entries, "fix", "u3"));
        assert_eq!(entries.iter().map(uuid_of).collect::<Vec<_>>(), [Some("u0"), Some("u1"), Some("u2"), Some("u3")].map(|u| u.map(str::to_string)));
        assert!(!attach_uuid(&mut entries, "fix", "u4"), "all filled: new entry (old session content)");
        assert!(attach_uuid(&mut entries, "hi\nfix", "u3"), "joined echo of a message already shown");
    }

    #[test]
    fn claude_messages_leave_the_queue_one_by_one() {
        let queued = |text: &str| Queued {
            entry: Entry::User { text: text.into(), files: Vec::new(), context: None, images: Vec::new(), uuid: None },
            sent: Some(claude::Sent::new(text, &[], &[])),
            sending: false,
        };
        let mut queue = vec![queued("a"), queued("b"), queued("c")];
        let ids: Vec<String> = queue.iter().map(|q| q.uuid().unwrap().to_string()).collect();
        let lifecycle = |id: &str, state: &str| Event::Other(json!({"type": "command_lifecycle", "command_uuid": id, "state": state}));
        assert!(take_started(&mut queue, &lifecycle(&ids[1], "queued")).is_none());
        assert!(take_started(&mut queue, &lifecycle("other", "started")).is_none());
        // Sent right away: the ones queued before it stay.
        let taken = take_started(&mut queue, &lifecycle(&ids[1], "started"));
        assert!(matches!(&taken, Some(Entry::User { text, uuid: Some(id), .. }) if text == "b" && *id == ids[1]));
        // Taken together with "a": the echo has both texts.
        let taken = take_started(&mut queue, &Event::User { text: "a\nc".into(), uuid: ids[2].clone() });
        assert!(matches!(&taken, Some(Entry::User { text, .. }) if text == "c"));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn queue_flushes_when_cli_takes_it() {
        let result = |parent: Option<&str>| Event::ToolResult {
            parent: parent.map(str::to_string),
            tool_use_id: "t".into(),
            content: String::new(),
            is_error: false,
            original: None,
        };
        let init =Event::Init { session_id: "s".into(), model: "m".into(), permission_mode: "default".into() };
        assert!(consumes_queue(&result(None), true));
        assert!(!consumes_queue(&result(Some("agent")), true));
        assert!(consumes_queue(&init, false));
        assert!(!consumes_queue(&init, true));
        assert!(!consumes_queue(&Event::TextDelta { parent: None, text: "x".into() }, true));
        assert!(!consumes_queue(&Event::TurnEnd { is_error: false, text: String::new(), session_id: String::new(), cost_usd: 0. }, true));
    }

    #[test]
    fn subagent_tools_nest_under_agent() {
        let request = |id: &str| PermissionRequest {
            request_id: format!("req-{id}"),
            tool_name: "Bash".into(),
            tool_use_id: id.into(),
            input: json!({}),
            description: String::new(),
            suggestions: vec![],
        };
        let mut agent = Tool::new("agent".into(), "Agent".into(), json!({}), None);
        agent.children.push(Tool::new("ls".into(), "Bash".into(), json!({}), None));
        assert!(agent.find_mut("nope").is_none());
        assert_eq!(agent.find("ls").map(|t| t.name.as_str()), Some("Bash"));
        agent.find_mut("ls").unwrap().permission = Some(request("ls"));
        assert!(agent.waiting());
        clear_permission(&mut agent, Some("req-other"));
        assert!(agent.waiting());
        clear_permission(&mut agent, Some("req-ls"));
        assert!(!agent.waiting());
        assert_eq!(agent.find_mut("agent").unwrap().name, "Agent");
    }

    #[test]
    fn pending_question_is_found_in_subagents() {
        let request = PermissionRequest {
            request_id: "req-q".into(),
            tool_name: "AskUserQuestion".into(),
            tool_use_id: "q".into(),
            input: json!({}),
            description: String::new(),
            suggestions: vec![],
        };
        let mut agent = Tool::new("agent".into(), "Agent".into(), json!({}), None);
        agent.children.push(Tool::new("q".into(), "AskUserQuestion".into(), json!({}), None));
        // Not waiting for an answer yet = the composer stays visible.
        assert!(agent.asking().is_none());
        agent.find_mut("q").unwrap().permission = Some(request);
        assert_eq!(agent.asking().map(|t| t.id.as_str()), Some("q"));
        // Another tool's permission is not a question.
        let mut bash = Tool::new("b".into(), "Bash".into(), json!({}), None);
        bash.permission = agent.find_mut("q").unwrap().permission.take();
        assert!(bash.asking().is_none() && agent.asking().is_none());
    }

    #[test]
    fn ring_slices_cover_the_border_once() {
        let (w, h, r) = (101., 53., 14.);
        let slices = ring_slices(w, h, r, 2.);
        let perimeter = 2. * (w + h - 4. * r) + std::f32::consts::TAU * r;
        for i in 0..2000 {
            // A point in the middle of the line (1 px inside the edge).
            let (x, y) = rounded_rect_point(w - 2., h - 2., r - 1., i as f32 * 0.137);
            let (x, y) = (x + 1., y + 1.);
            let hits: Vec<_> = slices.iter().filter(|(sx, sy, sw, sh, _)| x >= *sx && x < sx + sw && y >= *sy && y < sy + sh).collect();
            assert_eq!(hits.len(), 1, "exactly one slice at {x},{y}");
            // Its color comes from the nearby part of the perimeter.
            let near = rounded_rect_point(w, h, r, hits[0].4);
            assert!((near.0 - x).hypot(near.1 - y) < 4., "slice {:?} is far from {x},{y}", hits[0]);
            assert!((0. ..=perimeter).contains(&hits[0].4));
        }
    }

    #[test]
    fn ember_heat_stays_in_range_and_varies_along_border() {
        let samples: Vec<f32> = (0..400).map(|i| ember_heat(i as f32 * 5., 3.7)).collect();
        assert!(samples.iter().all(|h| (0. ..=1.).contains(h)));
        let (lo, hi) = samples.iter().fold((1f32, 0f32), |(lo, hi), &h| (lo.min(h), hi.max(h)));
        assert!(hi - lo > 0.5, "there are hot and cold spots, not even");
    }

    #[test]
    fn point_walks_the_rounded_border() {
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
        let (w, h, r) = (100., 40., 10.);
        let perimeter = 2. * (w + h - 4. * r) + std::f32::consts::TAU * r;
        assert!(near(rounded_rect_point(w, h, r, 0.), (10., 0.)), "starts on the top side");
        assert!(near(rounded_rect_point(w, h, r, 40.), (50., 0.)));
        assert!(near(rounded_rect_point(w, h, r, 80. + std::f32::consts::FRAC_PI_2 * r + 10.), (100., 20.)), "right side");
        assert!(near(rounded_rect_point(w, h, r, perimeter), (10., 0.)), "one cycle returns");
        assert!(near(rounded_rect_point(w, h, r, -40.), rounded_rect_point(w, h, r, perimeter - 40.)), "backwards wraps");
    }

    #[test]
    fn composer_border_speeds_up_while_typing() {
        assert_eq!(composer_border_speed(false, false, false), 0., "still without focus");
        let idle = composer_border_speed(true, false, false);
        assert!(idle > 0.);
        assert!(composer_border_speed(true, false, true) > idle, "typing is hotter");
        assert_eq!(composer_border_speed(false, true, false), idle, "working keeps flowing");
        assert_eq!(composer_border_speed(attended(true, false), false, false), 0., "inactive window: goes out");
        assert_eq!(composer_border_speed(attended(true, true), false, false), idle);
    }

    #[test]
    fn flowing_color_loops_through_gradient() {
        for p in [CLAUDE_PALETTE, CODEX_PALETTE] {
            assert_eq!(flow_color(p, 0.), rgba(p.gradient.0));
            assert_eq!(flow_color(p, 0.5), rgba(p.gradient.1));
            assert_eq!(flow_color(p, 1.), flow_color(p, 0.), "one cycle returns to the start");
        }
        let google = GEMINI_PALETTE.spectrum.unwrap();
        for (i, c) in google.bright.into_iter().enumerate() {
            assert_eq!(flow_color(GEMINI_PALETTE, i as f32 / 4.), rgba(c), "Gemini goes through all four colors");
        }
        assert_eq!(flow_color(GEMINI_PALETTE, 1.), flow_color(GEMINI_PALETTE, 0.));
        assert_eq!(Agent::Codex.palette(), CODEX_PALETTE, "Codex uses its own colors");
    }

    #[test]
    fn theme_palette_follows_focus_border() {
        let p = Palette::from_accent(rgba(0x2F6FDFFF));
        assert_eq!(p.accent, 0x2F6FDFFF);
        let (light, dark, accent) = (rgba(p.gradient.0), rgba(p.gradient.1), rgba(p.accent));
        assert!(light.b > accent.b && dark.b < accent.b, "gradient ends = accent lightened and darkened");
        assert_eq!(Palette::from_accent(Rgba { a: 0.5, ..accent }).accent & 0xFF, 0xFF, "theme alpha does not make the ember transparent");
    }

    #[test]
    fn single_question_answer_for_stepper() {
        let q = json!({"question": "Color?", "multiSelect": true, "options": [{"label": "Red"}, {"label": "Blue"}]});
        assert_eq!(question_answer(&q, &[], ""), None, "not selected yet");
        assert_eq!(question_answer(&q, &[1, 0], "").as_deref(), Some("Red, Blue"));
        assert_eq!(question_answer(&q, &[2], "  "), None, "empty Other");
        assert_eq!(question_answer(&q, &[0, 2], " Teal ").as_deref(), Some("Red, Teal"));
    }

    #[test]
    fn answers_keyed_by_question_text() {
        // The shape accepted by CLI 2.1.336: labels joined with ", " for multiSelect.
        let option = |label: &str| json!({"label": label, "description": ""});
        let input = json!({"questions": [
            {"question": "Color?", "header": "Color", "multiSelect": false, "options": [option("Red"), option("Blue")]},
            {"question": "Fruits?", "header": "Fruit", "multiSelect": true, "options": [option("Apple"), option("Pear"), option("Plum")]},
        ]});
        let none = [String::new(), String::new()];
        assert_eq!(answered_input(&input, &[vec![1], vec![]], &none), None, "second question not answered yet");
        assert_eq!(answered_input(&input, &[vec![1]], &none), None, "number of answers must equal the questions");
        // "Other" = index after the last option; its field must be filled.
        assert_eq!(answered_input(&input, &[vec![2], vec![0]], &none), None, "empty Other field");
        let other = ["  Green ".to_string(), "Kiwi".to_string()];
        let custom = answered_input(&input, &[vec![2], vec![1, 3]], &other).unwrap();
        assert_eq!(custom["answers"], json!({"Color?": "Green", "Fruits?": "Pear, Kiwi"}));
        let answered = answered_input(&input, &[vec![1], vec![2, 0]], &none).unwrap();
        assert_eq!(answered["answers"], json!({"Color?": "Blue", "Fruits?": "Apple, Plum"}), "ordered by option, not click order");
        assert_eq!(answered["questions"], input["questions"]);
        assert_eq!(tool_summary(&input, Path::new("/")), "Color?");
        let todos = json!({"todos": [{"content": "a", "status": "completed"}, {"content": "b", "status": "in_progress"}]});
        assert_eq!(tool_summary(&todos, Path::new("/")), "1 of 2 done");
    }

    #[test]
    fn timeline_status_follows_tool_state() {
        let tool = |result: Option<(&str, bool)>| {
            let mut t = Tool::new("1".into(), "Bash".into(), json!({"command": "ls"}), None);
            t.result = result.map(|(text, error)| (text.to_string(), error));
            Entry::Tool(Box::new(t))
        };
        assert_eq!(entry_status(&tool(None)), Status::Running);
        assert_eq!(entry_status(&tool(Some(("ok", false)))), Status::Done);
        assert_eq!(entry_status(&tool(Some(("boom", true)))), Status::Failed);
        assert_eq!(entry_status(&Entry::Thinking("hm".into())), Status::Thinking);
        assert_eq!(entry_status(&Entry::Error("x".into())), Status::Failed);
    }

    #[test]
    fn elapsed_labels() {
        assert_eq!(elapsed_label(45), "45s");
        assert_eq!(elapsed_label(192), "3m 12s");
        assert_eq!(elapsed_label(3900), "1h 05m");
    }

    #[test]
    fn recent_values_in_use_survive_filling_up() {
        let mut cache = Recent::default();
        let computed = Cell::new(0);
        let get = |cache: &mut Recent<String>, lang: &str, text: &str| {
            cache.get(lang, text, || {
                computed.set(computed.get() + 1);
                format!("{lang}:{text}")
            }).clone()
        };
        // A block on screen is asked for between the chunks of a streaming one.
        for i in 0..3 * Recent::<String>::FULL {
            assert_eq!(get(&mut cache, "rs", "shown"), "rs:shown");
            assert_eq!(get(&mut cache, "rs", &format!("chunk {i}")), format!("rs:chunk {i}"));
        }
        assert_eq!(computed.get(), 3 * Recent::<String>::FULL + 1, "the shown block is computed once");
        assert!(cache.new.len() + cache.old.len() <= 2 * Recent::<String>::FULL);
        assert_eq!(get(&mut cache, "js", "shown"), "js:shown", "the language is part of the key");
    }

    #[test]
    fn streamed_text_joins_the_open_answer_and_marks_it_for_parsing() {
        let mut entries = Vec::new();
        assert_eq!(push_text(&mut entries, false, "# Ti".into()), 0);
        assert_eq!(push_text(&mut entries, true, "tle\n\ntext".into()), 0);
        // A sealed turn, or a tool in between, starts a new answer.
        assert_eq!(push_text(&mut entries, false, "next".into()), 1);
        entries.push(Entry::Notice("n".into()));
        assert_eq!(push_text(&mut entries, true, "last".into()), 3);
        let texts: Vec<&str> = entries.iter().filter_map(|e| if let Entry::Text { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert_eq!(texts, ["# Title\n\ntext", "next", "last"]);
    }

    #[test]
    fn diffstat_has_five_blocks_with_both_colors_when_both_change() {
        assert_eq!(diffstat_blocks(0, 0), (0, 0));
        assert_eq!(diffstat_blocks(2, 0), (2, 0));
        assert_eq!(diffstat_blocks(100, 1), (4, 1));
        assert_eq!(diffstat_blocks(1, 100), (1, 4));
        assert_eq!(diffstat_blocks(10, 10), (3, 2));
    }

    #[test]
    fn tool_glyphs_match_tool_kind() {
        assert_eq!(tool_glyph("PowerShell"), Icon::Terminal);
        assert_eq!(tool_glyph("Grep"), Icon::Search);
        assert_eq!(tool_glyph("mcp__tubruk__hover"), Icon::Extensions);
        assert_eq!(tool_glyph("Whatever"), Icon::Zap);
    }

    #[test]
    fn tool_titles_follow_the_vscode_extension() {
        let cwd = Path::new("/proj");
        let edit = json!({"file_path": "/proj/resources/js/App.vue", "old_string": "a", "new_string": "b"});
        assert_eq!(tool_title("Edit", &edit, cwd), ("App.vue".into(), "resources/js".into(), Some(PathBuf::from("/proj/resources/js/App.vue"))));
        let bash = json!({"command": "ls -la", "description": "List files"});
        assert_eq!(tool_title("Bash", &bash, cwd), ("List files".into(), String::new(), None));
        assert_eq!(tool_title("Bash", &json!({"command": "ls -la\npwd"}), cwd).0, "ls -la", "no description: first line of the command");
        assert_eq!(tool_title("Grep", &json!({"pattern": "fn main", "path": "/proj/src"}), cwd), ("fn main".into(), "src".into(), None));
        let wrapped = json!({"command": r#""C:\\Windows\\v1.0\\powershell.exe" -Command 'ping -n 60 127.0.0.1'"#});
        assert_eq!(tool_title("Shell", &wrapped, cwd).0, "ping -n 60 127.0.0.1");
        assert_eq!(plain_command("grep -c 'x'"), "grep -c 'x'");
        assert!(is_shell("PowerShell") && is_shell("Shell") && !is_shell("Read"));
    }

    #[test]
    fn edit_diff_uses_original_file_for_line_numbers() {
        let mut tool = Tool::new("t".into(), "Edit".into(), json!({"file_path": "/nope/a.rs", "old_string": "b\n", "new_string": "B\n"}), None);
        tool.original = Some("a\nb\nc\nd\n".into());
        tool.result = Some((String::new(), false));
        let diff = tool.edit_diff().unwrap();
        assert!(diff.numbered);
        let changed: Vec<_> = diff.hunks[0].rows.iter().filter(|r| r.changed).map(|r| r.new.as_ref().map(|c| c.line)).collect();
        assert_eq!(changed, vec![Some(1)], "second line of the file");
        // File content unknown: only edit snippets, without line numbers.
        tool.original = None;
        assert!(!tool.edit_diff().unwrap().numbered, "cache is recomputed when the tool state changes");
    }

    #[test]
    fn find_steps_through_hits_and_wraps() {
        let hits = [(1, 0), (1, 1), (4, 0)];
        assert_eq!(next_hit(&hits, None, 2, true), Some((4, 0)), "no selection: from the topmost visible entry");
        assert_eq!(next_hit(&hits, Some((1, 0)), 0, true), Some((1, 1)));
        assert_eq!(next_hit(&hits, Some((4, 0)), 0, true), Some((1, 0)), "wraps to the start");
        assert_eq!(next_hit(&hits, Some((1, 0)), 0, false), Some((4, 0)), "wraps to the end");
        assert_eq!(next_hit(&[], None, 0, true), None);
    }
}
