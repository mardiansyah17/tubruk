//! macOS Dock style "genie" for the Now Playing card: it pours out of its status bar item when opened and
//! is sucked back into it when closed.
//!
//! GPUI can't transform an element subtree, so while moving a stand-in of the card is painted through a
//! [`Warp`]: shapes become paths, album art is cut into thin rows, text and icons scale with the row they
//! are on. The real card is laid out invisibly underneath and takes over once fully open, so the positions
//! in [`Ghost::paint`] must follow `MediaControl::card`.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Background, Bounds, BoxShadow, Corners, Font, FontWeight, Hsla, PathBuilder, Pixels, Point, RenderImage, Rgba, SharedString, TextAlign, TextRun, TransformationMatrix, TruncateFrom, Window,
    linear_color_stop, linear_gradient, point, px, size,
};

use crate::icons::Icon;

/// Full travel between the status bar item and the open card.
const DURATION: Duration = Duration::from_millis(440);
/// Longest step of one frame, so an open after a long idle (or a slow frame) doesn't skip the motion.
const MAX_STEP: Duration = Duration::from_millis(34);

/// Progress (0 = in the status bar, 1 = open) after `elapsed`. Changing direction midway just turns around.
pub(super) fn step(progress: f32, open: bool, elapsed: Duration) -> f32 {
    let d = elapsed.min(MAX_STEP).as_secs_f32() / DURATION.as_secs_f32();
    (progress + if open { d } else { -d }).clamp(0., 1.)
}

/// Opacity of the stand-in: it dissolves into the item only at the very end.
pub(super) fn opacity(progress: f32) -> f32 {
    smooth(progress / 0.18)
}

pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Height (px) of the item's icon `t` (0..1) after the card landed in it: two hops, the second one smaller.
pub(super) fn bounce(t: f32) -> f32 {
    let hop = |t: f32| 4. * t * (1. - t);
    if t < 0.6 { 5. * hop(t / 0.6) } else { 1.8 * hop(((t - 0.6) / 0.4).min(1.)) }
}

/// Album art turning around its vertical axis: `turned` 0 = old cover flat, 0.5 = edge on, 1 = new cover flat.
pub(super) struct Flip {
    pub(super) art: Option<Arc<RenderImage>>,
    pub(super) turned: f32,
    pub(super) back: bool,
    pub(super) placeholder: Rgba,
}

impl Flip {
    /// Offset from the axis and vertical scale of column `u` (-0.5..0.5 of the width), with perspective.
    fn column(&self, u: f32) -> (f32, f32) {
        let half = if self.turned < 0.5 { self.turned } else { self.turned - 1. };
        let angle = half * std::f32::consts::PI * if self.back { -1. } else { 1. };
        let near = 1. / (1. + 0.45 * u * angle.sin());
        (u * angle.cos() * near, near)
    }

    /// Painted as thin columns, each a plain rectangle.
    pub(super) fn paint(&self, frame: Bounds<Pixels>, window: &mut Window) {
        const COLUMNS: usize = 76;
        let (w, h) = (f32::from(frame.size.width), f32::from(frame.size.height));
        let center = frame.center();
        for i in 0..COLUMNS {
            let (u0, u1) = (i as f32 / COLUMNS as f32, (i + 1) as f32 / COLUMNS as f32);
            let ((x0, _), (x1, _)) = (self.column(u0 - 0.5), self.column(u1 - 0.5));
            let middle = (u0 + u1) / 2.;
            let scale = self.column(middle - 0.5).1;
            let y = |y: f32| center.y + px((y - h / 2.) * scale);
            let inset = corner_inset(middle * w, w, 10.);
            let strip = Bounds::from_corners(point(center.x + px(x0 * w), y(inset)), point(center.x + px(x1 * w), y(h - inset)));
            let Some(art) = &self.art else {
                window.paint_quad(gpui::fill(strip, self.placeholder));
                continue;
            };
            let (iw, ih) = cover(art, w, h);
            // Image bounds that put exactly this column's part of the cover inside the strip.
            let stretch = f32::from(strip.size.width) / (w * (u1 - u0));
            let left = strip.left() - px((u0 * w + (iw - w) / 2.) * stretch);
            let image = Bounds::new(point(left, y((h - ih) / 2.)), size(px(iw * stretch), px(ih * scale)));
            window.paint_image(strip, image, Corners::default(), art.clone(), 0, false).ok();
        }
    }
}

/// Size of `art` scaled to cover a `w` x `h` frame.
fn cover(art: &RenderImage, w: f32, h: f32) -> (f32, f32) {
    let natural = art.size(0);
    let (iw, ih) = (natural.width.0.max(1) as f32, natural.height.0.max(1) as f32);
    let scale = (w / iw).max(h / ih);
    (iw * scale, ih * scale)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Maps card coordinates (px from its top left corner) to the window. Horizontal lines stay horizontal.
struct Warp {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    /// Neck the card is sucked into: center x, width, and y.
    neck: (f32, f32, f32),
    /// Sides bending towards the neck, first half of closing.
    bend: f32,
    /// Card sliding down through the funnel, overlapping the bend.
    slide: f32,
}

impl Warp {
    fn new(card: Bounds<Pixels>, target: Bounds<Pixels>, progress: f32) -> Self {
        let closing = 1. - progress;
        let center = target.center();
        Self {
            left: card.origin.x.into(),
            top: card.origin.y.into(),
            width: card.size.width.into(),
            height: card.size.height.into(),
            neck: (center.x.into(), target.size.width.into(), center.y.into()),
            bend: smooth(closing / 0.5),
            slide: smooth((closing - 0.2) / 0.8),
        }
    }

    fn y(&self, y: f32) -> f32 {
        let top = lerp(self.top, self.neck.2, self.slide);
        let bottom = lerp(self.top + self.height, self.neck.2, self.bend);
        lerp(top, bottom, y / self.height)
    }

    /// Left edge and width of the card at row `y`.
    fn row(&self, y: f32) -> (f32, f32) {
        let pull = self.bend * smooth((self.y(y) - self.top) / (self.neck.2 - self.top).max(1.));
        let (neck, neck_width, _) = self.neck;
        (lerp(self.left, neck - neck_width / 2., pull), lerp(self.width, neck_width, pull))
    }

    fn map(&self, x: f32, y: f32) -> Point<Pixels> {
        let (left, width) = self.row(y);
        point(px(left + width * x / self.width), px(self.y(y)))
    }

    /// Uniform scale for things that can't be stretched (text, icons).
    fn scale(&self, y: f32) -> f32 {
        let vertical = (self.y(self.height) - self.y(0.)) / self.height;
        (self.row(y).1 / self.width).min(vertical).clamp(0., 1.)
    }
}

/// Rectangle in card coordinates.
#[derive(Clone, Copy)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn area(x: f32, y: f32, w: f32, h: f32) -> Area {
    Area { x, y, w, h }
}

/// How far the corner arc of radius `r` cuts into row `y` (0..h) of a rounded rectangle.
fn corner_inset(y: f32, h: f32, r: f32) -> f32 {
    let d = (r - y.min(h - y)).clamp(0., r);
    r - (r * r - d * d).sqrt()
}

/// Outline of a rounded rectangle, its sides subdivided so they can bend.
fn outline(a: Area, r: f32) -> Vec<(f32, f32)> {
    let mut rows: Vec<f32> = (0..=6).map(|i| r * (1. - (i as f32 / 6. * std::f32::consts::FRAC_PI_2).cos())).collect();
    let straight = a.h - 2. * r;
    let parts = (straight / 8.).ceil().max(1.) as usize;
    rows.extend((1..parts).map(|i| r + straight * i as f32 / parts as f32));
    rows.extend((0..=6).map(|i| a.h - r + r * (i as f32 / 6. * std::f32::consts::FRAC_PI_2).sin()));
    let right = rows.iter().map(|&y| (a.x + a.w - corner_inset(y, a.h, r), a.y + y));
    let left = rows.iter().rev().map(|&y| (a.x + corner_inset(y, a.h, r), a.y + y));
    right.chain(left).collect()
}

/// Everything shown on the card, with the colors of the real one.
pub(super) struct Ghost {
    pub(super) font: SharedString,
    pub(super) fg: Rgba,
    pub(super) muted: Rgba,
    pub(super) placeholder: Rgba,
    pub(super) background: Rgba,
    pub(super) border: Rgba,
    pub(super) artist_color: Rgba,
    pub(super) accent: Rgba,
    pub(super) accent_fg: Rgba,
    pub(super) ember: Rgba,
    pub(super) glow: Rgba,
    pub(super) track: Rgba,
    pub(super) shadow: Vec<BoxShadow>,
    pub(super) art: Option<Arc<RenderImage>>,
    pub(super) title: SharedString,
    pub(super) artist: SharedString,
    pub(super) album: SharedString,
    pub(super) levels: Vec<f32>,
    /// Played fraction, elapsed and remaining time; `None` when the length is unknown.
    pub(super) timeline: Option<(f32, String, String)>,
    pub(super) playing: bool,
    /// Previous, play/pause, next.
    pub(super) enabled: [bool; 3],
}

impl Ghost {
    pub(super) fn paint(&self, card: Bounds<Pixels>, target: Bounds<Pixels>, progress: f32, window: &mut Window, cx: &mut App) {
        let warp = Warp::new(card, target, progress);
        let (w, h) = (warp.width, warp.height);
        if w <= 0. || h <= 0. {
            return;
        }
        // Shadows can't bend: the resting one fades out as soon as the sides start moving.
        let still = 1. - smooth(warp.bend * 4.);
        let shadow: Vec<_> = self.shadow.iter().map(|s| BoxShadow { color: s.color.opacity(still), ..s.clone() }).collect();
        window.paint_drop_shadows(card, Corners::all(px(12.)), &shadow);

        let whole = outline(area(0., 0., w, h), 12.);
        fill(&warp, [whole.clone()], self.background, window);
        let tint = linear_gradient(180., linear_color_stop(Rgba { a: 0.16, ..self.accent }, 0.), linear_color_stop(Rgba { a: 0., ..self.accent }, 1.));
        // Top part of the outline only: rounded above, straight below.
        let top: Vec<_> = whole.iter().map(|&(x, y)| (x, y.min(97.))).map(|(x, y)| if y >= 97. { (if x > w / 2. { w } else { 0. }, y) } else { (x, y) }).collect();
        fill(&warp, [top], tint, window);
        let mut edge = PathBuilder::stroke(px(1.));
        // Half a pixel in, like a CSS border.
        edge.add_polygon(&outline(area(0.5, 0.5, w - 1., h - 1.), 11.5).iter().map(|&(x, y)| warp.map(x, y)).collect::<Vec<_>>(), true);
        if let Ok(path) = edge.build() {
            window.paint_path(path, self.border);
        }

        self.paint_art(&warp, area(15., 15., 76., 76.), window, cx);
        let lines = [
            (&self.title, 14., FontWeight::BOLD, self.fg),
            (&self.artist, 12., FontWeight::SEMIBOLD, self.artist_color),
            (&self.album, 11., FontWeight::NORMAL, self.muted),
        ];
        let lines: Vec<_> = lines.into_iter().filter(|l| !l.0.is_empty()).collect();
        let block = lines.iter().map(|l| line_height(l.1)).sum::<f32>() + 3. * (lines.len().max(1) - 1) as f32;
        let mut y = 15. + (76. - block) / 2.;
        for (text, font_size, weight, color) in lines {
            self.text(&warp, text.clone(), (105., y), (font_size, weight, color), window, cx);
            y += line_height(font_size) + 3.;
        }

        let bars = self.levels.len().max(1) as f32;
        let bar = (w - 30. - 2. * (bars - 1.)) / bars;
        let row = |height: fn(f32) -> Area| {
            self.levels.iter().enumerate().map(move |(i, &level)| {
                let a = height(2. + 32. * level);
                outline(Area { x: 15. + i as f32 * (bar + 2.), w: bar, ..a }, 1.)
            })
        };
        fill(&warp, row(|h| area(0., 139. - h, 0., h)), linear_gradient(0., linear_color_stop(self.ember, 0.), linear_color_stop(self.accent, 1.)), window);
        // At least 2 px: the outline needs room for its two 1 px corners.
        fill(&warp, row(|h| area(0., 141., 0., (h / 3.).clamp(2., 10.))), Rgba { a: 0.12, ..self.accent }, window);

        if let Some((fraction, elapsed, left)) = &self.timeline {
            let played = (w - 30.) * fraction;
            fill(&warp, [outline(area(15., 169., w - 30., 4.), 2.)], self.track, window);
            if played > 4. {
                fill(&warp, [outline(area(15., 169., played, 4.), 2.)], linear_gradient(90., linear_color_stop(self.ember, 0.), linear_color_stop(self.accent, 1.)), window);
            }
            if played > 0. {
                fill(&warp, [outline(area(15. + played - 4.5, 166.5, 9., 9.), 4.5)], self.glow, window);
            }
            let style = (10.5, FontWeight::NORMAL, self.muted);
            self.text(&warp, elapsed.clone().into(), (15., 183.), style, window, cx);
            self.text(&warp, left.clone().into(), (-(w - 15.), 183.), style, window, cx);
        }

        let (mid, y) = (w / 2., h - 37.);
        let dim = |c: Rgba, on: bool| Rgba { a: if on { c.a } else { c.a * 0.35 }, ..c };
        let [previous, play, next] = self.enabled;
        fill(&warp, [outline(area(mid - 22., y - 22., 44., 44.), 22.)], dim(self.accent, play), window);
        for (glyph, x, y, size, color) in [
            (Icon::SkipBack, mid - 59., y, 16., dim(self.fg, previous)),
            (if self.playing { Icon::Pause } else { Icon::Play }, mid, y, 18., dim(self.accent_fg, play)),
            (Icon::SkipForward, mid + 59., y, 16., dim(self.fg, next)),
            (Icon::X, w - 20., 20., 13., self.muted),
        ] {
            glyph_at(&warp, glyph, (x, y), size, color, window, cx);
        }
    }

    fn paint_art(&self, warp: &Warp, a: Area, window: &mut Window, cx: &mut App) {
        let Some(art) = &self.art else {
            fill(warp, [outline(a, 10.)], self.placeholder, window);
            return glyph_at(warp, Icon::Music, (a.x + a.w / 2., a.y + a.h / 2.), 30., self.muted, window, cx);
        };
        let (iw, ih) = cover(art, a.w, a.h);
        let (ix, iy) = (a.x + (a.w - iw) / 2., a.y + (a.h - ih) / 2.);
        // Rows about 1.5 px tall on screen: each is a plain rectangle, together they follow the curve.
        let rows = ((warp.y(a.y + a.h) - warp.y(a.y)) / 1.5).ceil().max(1.);
        for i in 0..rows as usize {
            let (y0, y1) = (a.h * i as f32 / rows, a.h * (i + 1) as f32 / rows);
            let middle = (y0 + y1) / 2.;
            let inset = corner_inset(middle, a.h, 10.);
            let x = |x: f32| warp.map(x, a.y + middle).x;
            let rect = |left: f32, right: f32, top: f32, bottom: f32| Bounds::from_corners(point(x(left), px(warp.y(top))), point(x(right), px(warp.y(bottom))));
            let strip = rect(a.x + inset, a.x + a.w - inset, a.y + y0, a.y + y1);
            window.paint_image(strip, rect(ix, ix + iw, iy, iy + ih), Corners::default(), art.clone(), 0, false).ok();
        }
    }

    /// One line of text with its top left corner at `at`; a negative x means the text ends at `-x` instead.
    fn text(&self, warp: &Warp, text: SharedString, at: (f32, f32), style: (f32, FontWeight, Rgba), window: &mut Window, cx: &mut App) {
        let (font_size, weight, color) = style;
        let height = line_height(font_size);
        let scale = warp.scale(at.1 + height / 2.);
        if font_size * scale < 2. {
            return;
        }
        let font = Font { weight, ..gpui::font(self.font.clone()) };
        // Titles come from other apps; `shape_line` doesn't accept line breaks.
        let text = if text.contains('\n') { text.replace('\n', " ").into() } else { text };
        let run = |len| TextRun { len, font: font.clone(), color: color.into(), background_color: None, underline: None, strikethrough: None };
        // Truncated at the resting size, so the cut doesn't move while scaling. The width is the title column's; the clocks always fit.
        let max = px(warp.width - 136.);
        let text = window.text_system().line_wrapper(font.clone(), px(font_size)).truncate_line(text.clone(), max, "…", &[run(text.len())], TruncateFrom::End).0;
        let line = window.text_system().shape_line(text.clone(), px(font_size * scale), &[run(text.len())], None);
        let mut origin = warp.map(if at.0 < 0. { -at.0 } else { at.0 }, at.1);
        if at.0 < 0. {
            origin.x -= line.width();
        }
        line.paint(origin, px(height * scale), TextAlign::Left, None, window, cx).ok();
    }
}

/// GPUI's default line height (golden ratio, whole pixels).
fn line_height(font_size: f32) -> f32 {
    (font_size * std::f32::consts::GOLDEN_RATIO).round()
}

fn fill(warp: &Warp, shapes: impl IntoIterator<Item = Vec<(f32, f32)>>, color: impl Into<Background>, window: &mut Window) {
    let mut path = PathBuilder::fill();
    for shape in shapes {
        path.add_polygon(&shape.iter().map(|&(x, y)| warp.map(x, y)).collect::<Vec<_>>(), true);
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn glyph_at(warp: &Warp, glyph: Icon, (x, y): (f32, f32), side: f32, color: Rgba, window: &mut Window, cx: &mut App) {
    let side = px(side * warp.scale(y));
    if side >= px(1.) {
        window.paint_svg(Bounds::centered_at(warp.map(x, y), size(side, side)), glyph.path().into(), None, TransformationMatrix::unit(), Hsla::from(color), cx).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warp(progress: f32) -> Warp {
        let bounds = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        Warp::new(bounds(100., 50., 320., 273.), bounds(280., 330., 14., 20.), progress)
    }

    #[test]
    fn open_card_is_undistorted_and_closed_card_is_inside_the_item() {
        for (x, y) in [(0., 0.), (320., 0.), (160., 100.), (320., 273.)] {
            assert_eq!(warp(1.).map(x, y), point(px(100. + x), px(50. + y)));
            let p = warp(0.).map(x, y);
            assert!((280. ..=294.).contains(&f32::from(p.x)) && (f32::from(p.y) - 340.).abs() < 0.01, "{p:?}");
        }
    }

    #[test]
    fn rows_never_cross_and_the_bottom_narrows_first() {
        for i in 0..=50 {
            let w = warp(i as f32 / 50.);
            let rows: Vec<f32> = (0..=273).map(|y| w.y(y as f32)).collect();
            assert!(rows.windows(2).all(|r| r[1] >= r[0] - 0.001), "progress {i}/50");
        }
        let w = warp(0.7);
        assert!(w.row(273.).1 < w.row(0.).1 * 0.7);
    }

    #[test]
    fn cover_turns_through_edge_on_and_ends_flat() {
        let flip = |turned, back| Flip { art: None, turned, back, placeholder: Rgba::default() };
        for turned in [0., 1.] {
            let (x, scale) = flip(turned, false).column(0.5);
            assert!((x - 0.5).abs() < 0.001 && (scale - 1.).abs() < 0.001);
        }
        assert!(flip(0.5, false).column(0.5).0.abs() < 0.001, "edge on");
        // Never mirrored, and the near side swaps with the direction.
        assert!((0..=20).all(|i| flip(i as f32 / 20., false).column(0.5).0 >= -0.001));
        assert!(flip(0.25, false).column(0.5).1 < 1. && flip(0.25, true).column(0.5).1 > 1.);
        assert!(bounce(0.) == 0. && bounce(1.).abs() < 0.001 && bounce(0.3) > bounce(0.8));
    }

    #[test]
    fn step_reaches_both_ends_and_turns_around() {
        let frame = Duration::from_millis(16);
        let run = |mut p: f32, open, n| {
            (0..n).for_each(|_| p = step(p, open, frame));
            p
        };
        assert_eq!(run(0., true, 60), 1.);
        assert_eq!(run(1., false, 60), 0.);
        let half = run(0., true, 10);
        assert!(step(half, false, frame) < half);
        assert!(step(0., true, Duration::from_secs(9)) < 0.1, "an idle gap doesn't skip the animation");
    }
}
