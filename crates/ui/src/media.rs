//! "Now Playing" status bar item (`tubruk.media.enabled`): the song from any app playing media
//! (Spotify, browser, ...) via `platform::media`, prev/play-pause/next buttons, and a small card with
//! album art and a timeline that can be clicked to seek.
//!
//! Its own entity so the per-second polling only redraws this item, not the whole workspace.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::{
    Anchor, Animation, AnimationExt, BoxShadow, Bounds, Hsla, Context, Div, ElementId, FontWeight, Stateful, Transformation, Image, ImageFormat, IntoElement, MouseButton, MouseDownEvent, ObjectFit, Pixels, Render, Rgba, SharedString,
    Window, anchored, canvas, deferred, div, img, linear_color_stop, linear_gradient, prelude::*, point, px, relative, rgba, size,
};
use platform::audio::{Source, Tap};
use platform::media::{self, Command, NowPlaying};
use theme::Theme;

use crate::anim;
use crate::icons::{Icon, icon};
use crate::workspace::tooltip;

/// Media session polling interval; the position between two polls is computed by `NowPlaying::position_at`.
// ponytail: 1-second polling (one local WinRT call), not SMTC events. Song changes/pauses from another app
// show up only up to 1 second later; upgrade: subscribe to `SessionsChanged`/`PlaybackInfoChanged`.
const POLL: Duration = Duration::from_secs(1);
/// How many times album art is retried: player apps often fill the thumbnail after the title changes.
const ART_TRIES: u8 = 3;

/// Now Playing card palette (`tubruk.media.palette`): card background, accent, second accent (gradient base of
/// the spectrum and timeline). Names match the choices in `settings::MEDIA_PALETTES`.
pub(crate) struct Palette {
    name: &'static str,
    background: &'static str,
    accent: &'static str,
    second: &'static str,
}

const PALETTES: &[Palette] = &[
    Palette { name: "cyberLime", background: "#0c0f06", accent: "#c6ff1a", second: "#00e1ff" },
    Palette { name: "electricBlue", background: "#070c22", accent: "#2f6bff", second: "#ffd60a" },
    Palette { name: "magentaPop", background: "#14060e", accent: "#ff2d95", second: "#ffe81a" },
    Palette { name: "blazingOrange", background: "#150c05", accent: "#ff6a00", second: "#ffc61a" },
    Palette { name: "neonPurple", background: "#130822", accent: "#ff2bd6", second: "#7df4ff" },
    Palette { name: "tropicalTeal", background: "#04171a", accent: "#18e6c6", second: "#ff5470" },
    Palette { name: "rubyRed", background: "#170507", accent: "#ff2d4b", second: "#ffb020" },
    Palette { name: "goldenYellow", background: "#151005", accent: "#ffd000", second: "#ff5fa8" },
    Palette { name: "auroraGreen", background: "#04150b", accent: "#00f07a", second: "#7c5cff" },
    Palette { name: "skyBlue", background: "#05131f", accent: "#38c8ff", second: "#ff8a3d" },
];

/// The `random` palette changes every this interval.
const PALETTE_ROTATION: Duration = Duration::from_secs(5 * 60);

/// Current `PALETTE_ROTATION` interval number (Unix seconds / interval).
fn palette_slot() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs() / PALETTE_ROTATION.as_secs()
}

/// Palette for a setting value; `random` is picked from the interval number `slot`, never the same as the previous
/// interval's palette so the change is always visible. `None` = theme colors.
fn palette(setting: &str, slot: u64) -> Option<&'static Palette> {
    let pick = |slot: u64| (slot.wrapping_mul(0x9e3779b97f4a7c15) >> 33) as usize % PALETTES.len();
    match setting {
        "random" => {
            let i = pick(slot);
            Some(&PALETTES[if i == pick(slot.wrapping_sub(1)) { (i + 1) % PALETTES.len() } else { i }])
        }
        name => PALETTES.iter().find(|p| p.name == name),
    }
}

pub(crate) struct MediaControl {
    /// User theme; `theme` = this theme with the `tubruk.media.*` keys overridden by the chosen palette.
    base_theme: Theme,
    theme: Theme,
    palette_setting: String,
    palette: Option<&'static Palette>,
    /// `palette_slot()` when the palette was last chosen; for `random`, a different interval = change palette.
    slot: u64,
    font: SharedString,
    enabled: bool,
    now: Option<NowPlaying>,
    art: Option<Arc<Image>>,
    /// `art` has been drawn, so its decoded result is in the asset cache and the GPUI atlas.
    art_shown: bool,
    /// Album art of previous songs not yet dropped from the cache (needs `Window`, so done in `render`).
    /// Without this every song leaves a decoded image in memory until the editor is closed.
    stale_art: Vec<Arc<Image>>,
    art_key: String,
    art_tries: u8,
    open: bool,
    /// Timeline bar bounds from the last frame, to turn a click into a seek position.
    bar: Rc<Cell<Bounds<Pixels>>>,
    /// System audio tap for the spectrum; only alive while the card is open and a song is playing.
    tap: Option<Tap>,
}

impl MediaControl {
    pub(crate) fn new(theme: &Theme, font: SharedString, enabled: bool, palette: &str, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(enabled) = this.read_with(cx, |this, _| this.enabled) else { break };
                if enabled {
                    let now = cx.background_spawn(async { media::now_playing() }).await;
                    if this.update(cx, |this, cx| this.set_now(now, cx)).is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(POLL).await;
            }
        })
        .detach();
        let slot = palette_slot();
        let (palette_setting, (media_theme, palette)) = (palette.to_string(), themed(theme, palette, slot));
        Self { base_theme: theme.clone(), theme: media_theme, palette_setting, palette, slot, font, enabled, now: None, art: None, art_shown: false, stale_art: Vec::new(), art_key: String::new(), art_tries: 0, open: false, bar: Default::default(), tap: None }
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.base_theme = theme.clone();
        self.apply_palette(cx);
    }

    pub(crate) fn set_palette(&mut self, setting: &str, cx: &mut Context<Self>) {
        if self.palette_setting != setting {
            self.palette_setting = setting.to_string();
            self.apply_palette(cx);
        }
    }

    /// Rebuild `theme` from the user theme + the palette for the setting and the current time interval.
    fn apply_palette(&mut self, cx: &mut Context<Self>) {
        self.slot = palette_slot();
        (self.theme, self.palette) = themed(&self.base_theme, &self.palette_setting, self.slot);
        cx.notify();
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.set_now(None, cx);
        }
    }

    fn set_now(&mut self, now: Option<NowPlaying>, cx: &mut Context<Self>) {
        let key = now.as_ref().map(NowPlaying::track_key).unwrap_or_default();
        if key != self.art_key {
            self.art_key = key;
            if let Some(old) = self.art.take().filter(|_| self.art_shown) {
                self.stale_art.push(old);
            }
            self.art_shown = false;
            self.art_tries = 0;
        }
        // Called on each poll (1 second), so the random palette changes at most 1 second after its interval ends.
        if self.palette_setting == "random" && palette_slot() != self.slot {
            self.apply_palette(cx);
        }
        if now.is_some() && self.art.is_none() && self.art_tries < ART_TRIES {
            self.art_tries += 1;
            let key = self.art_key.clone();
            cx.spawn(async move |this, cx| {
                let bytes = cx.background_spawn(async { media::thumbnail() }).await;
                let art = bytes.and_then(|b| Some(Arc::new(Image::from_bytes(image_format(&b)?, b))));
                this.update(cx, |this, cx| {
                    if this.art_key == key && art.is_some() {
                        this.art = art;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        if now.is_none() {
            self.open = false;
        }
        if self.now != now {
            self.now = now;
            cx.notify();
        }
    }

    /// Send a command to the player app, then reread its session so the display follows immediately.
    pub(crate) fn send(&mut self, command: Command, cx: &mut Context<Self>) {
        // Optimistic: the play/pause button and seek show immediately, corrected by the next poll.
        if let Some(now) = &mut self.now {
            let t = SystemTime::now();
            match command {
                Command::PlayPause => (now.position, now.playing) = (now.position_at(t), !now.playing),
                Command::Seek(pos) => now.position = pos,
                Command::Next | Command::Previous => {}
            }
            now.updated = t;
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let now = cx
                .background_spawn(async move {
                    media::send(command);
                    // The player app needs a moment before reporting its new song/position.
                    std::thread::sleep(Duration::from_millis(250));
                    media::now_playing()
                })
                .await;
            this.update(cx, |this, cx| this.set_now(now, cx)).ok();
        })
        .detach();
    }

    fn color(&self, key: &str) -> Rgba {
        rgba(self.theme.color(key))
    }

    fn button(&self, id: &'static str, glyph: Icon, size: f32, tip: &'static str, command: Command, cx: &Context<Self>) -> impl IntoElement {
        let hover = self.color("statusBarItem.hoverBackground");
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(size + 8.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.7))
            .child(icon(glyph, size, self.color("statusBar.foreground")))
            .tooltip(tooltip(tip.into(), self.font.clone(), &self.theme))
            .on_click(cx.listener(move |this, _, _, cx| this.send(command, cx)))
    }

    /// Card above the status bar item: album art, title, timeline, and controls.
    fn card(&self, now: &NowPlaying, window: &mut Window, cx: &Context<Self>) -> Stateful<Div> {
        let (fg, muted) = (self.color("foreground"), self.color("descriptionForeground"));
        let hover = self.color("toolbar.hoverBackground");
        let accent = self.color("tubruk.media.accent");
        // Palette: tinted dark background, border and outer glow from the accent, light text on a dark background.
        let (fg, muted, hover, card_bg, border) = match self.palette {
            Some(p) => (rgba(0xffffffff), rgba(0xffffffa6), rgba(0xffffff1a), rgba(parse(p.background)), Rgba { a: 0.45, ..accent }),
            None => (fg, muted, hover, self.color("editorWidget.background"), self.color("widget.border")),
        };
        let artist = if self.palette.is_some() { accent } else { fg };
        let (btn_bg, btn_fg, btn_hover) = (accent, self.color("tubruk.media.accentForeground"), self.color("tubruk.media.glow"));
        let reduce = cx.reduce_motion();
        let position = now.position_at(SystemTime::now());
        let fraction = match now.duration.as_secs_f32() {
            0. => 0.,
            d => (position.as_secs_f32() / d).clamp(0., 1.),
        };
        if now.playing && (now.duration > Duration::ZERO || !reduce) {
            // The timeline moves smoothly only while the card is open and a song is playing.
            window.request_animation_frame();
        }
        let art = match &self.art {
            Some(image) => div()
                .size_full()
                // GPUI's content mask is rectangular: the frame corners (10 px) are rounded in the image itself.
                .child(img(image.clone()).size_full().object_fit(ObjectFit::Cover).rounded(px(10.)))
                .with_animation(
                    ElementId::Name(format!("media-art-{}", self.art_key).into()),
                    Animation::new(Duration::from_millis(420)).with_easing(anim::ease_out_cubic),
                    |d, t| d.opacity(t),
                )
                .into_any_element(),
            None => icon(Icon::Music, 30., muted).into_any_element(),
        };
        // Running seconds for time-based animations (play button pulse, timeline embers).
        let live = now.playing && !reduce;
        // Truncated per 1000 seconds: whole Unix seconds in f32 are too coarse for animation.
        let t = (SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() % 1_000_000) as f32 / 1000.;
        let control = |id: &'static str, glyph: Icon, size: f32, enabled: bool, command: Command| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(34.))
                .rounded_full()
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.7)))
                .when(!enabled, |d| d.opacity(0.35))
                .child(icon(glyph, size, fg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if enabled {
                        this.send(command, cx)
                    }
                }))
        };
        let play = {
            let enabled = now.can_play_pause;
            let glyph = icon(if now.playing { Icon::Pause } else { Icon::Play }, 18., btn_fg).with_animation(
                ElementId::Name(format!("media-play-pop-{}", now.playing).into()),
                Animation::new(Duration::from_millis(300)).with_easing(anim::ease_out_back),
                |svg, t| {
                    let s = 0.55 + 0.45 * t;
                    svg.with_transformation(Transformation::scale(size(s, s)))
                },
            );
            // Two rings that expand and fade alternately while a song is playing.
            let rings = [0., 0.5].map(|offset: f32| {
                let p = (t * 0.7 + offset).fract();
                let d = 44. + 22. * p;
                div()
                    .absolute()
                    .top(px((44. - d) / 2.))
                    .left(px((44. - d) / 2.))
                    .size(px(d))
                    .rounded_full()
                    .border_2()
                    .border_color(Rgba { a: 0.5 * (1. - p), ..btn_bg })
            });
            let button = div()
                .id("media-play")
                .flex()
                .items_center()
                .justify_center()
                .size(px(44.))
                .rounded_full()
                .bg(btn_bg)
                .shadow(vec![glow_shadow(accent, if live { 10. + 6. * flicker(t) } else { 6. }, 0.45)])
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(btn_hover)).active(|s| s.opacity(0.8)))
                .when(!enabled, |d| d.opacity(0.35))
                .child(glyph)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if enabled {
                        this.send(Command::PlayPause, cx)
                    }
                }));
            div().relative().size(px(44.)).when(live, |d| d.children(rings)).child(button)
        };
        let bar = self.bar.clone();
        let (seekable, duration) = (now.can_seek, now.duration);
        let text = |s: &str, fallback: &str| SharedString::from(if s.is_empty() { fallback.to_string() } else { s.to_string() });
        div()
            .id("media-card")
            .relative()
            .w(px(320.))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .rounded(px(12.))
            .border_1()
            .border_color(border)
            .bg(card_bg)
            .when(self.palette.is_none(), |d| d.shadow_2xl())
            .when(self.palette.is_some(), |d| d.shadow(vec![glow_shadow(accent, 28., 0.35)]))
            .text_color(fg)
            .text_size(px(12.))
            .font_family(self.font.clone())
            .occlude()
            // A faint accent tint at the top of the card.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(96.))
                    .rounded_t(px(12.))
                    .bg(linear_gradient(180., linear_color_stop(Rgba { a: 0.16, ..accent }, 0.), linear_color_stop(Rgba { a: 0., ..accent }, 1.))),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("media-track-{}", self.art_key).into()))
                    .pr(px(18.))
                    .flex()
                    .gap(px(14.))
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(76.))
                            .rounded(px(10.))
                            .overflow_hidden()
                            .shadow_lg()
                            .bg(hover)
                            .child(art),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::BOLD).child(text(&now.title, "Unknown title")))
                            .when(!now.artist.is_empty(), |d| d.child(div().truncate().text_color(artist).font_weight(FontWeight::SEMIBOLD).child(now.artist.clone())))
                            .when(!now.album.is_empty(), |d| d.child(div().truncate().text_size(px(11.)).text_color(muted).child(now.album.clone()))),
                    )
                    .with_animation(
                        ElementId::Name(format!("media-track-in-{}", self.art_key).into()),
                        Animation::new(Duration::from_millis(380)).with_easing(anim::ease_out_cubic),
                        |d, t| d.opacity(t).ml(px(14. * (1. - t))),
                    ),
            )
            .child(spectrum(&self.theme, &spectrum_levels(self.tap.as_ref(), t, live), 34.))
            .when(duration > Duration::ZERO, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("media-timeline")
                                .relative()
                                .h(px(12.))
                                .flex()
                                .items_center()
                                .when(seekable, |d| d.cursor_pointer())
                                .child(ember_track(&self.theme, fraction, t, live))
                                .child(canvas(move |bounds, _, _| bar.set(bounds), |_, _, _, _| {}).absolute().size_full())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                        let b = this.bar.get();
                                        if seekable && b.size.width > px(0.) {
                                            let t = ((e.position.x - b.origin.x) / b.size.width).clamp(0., 1.);
                                            this.send(Command::Seek(duration.mul_f32(t)), cx);
                                        }
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_size(px(10.5))
                                .text_color(muted)
                                .child(clock(position))
                                .child(format!("-{}", clock(duration.saturating_sub(position)))),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .gap_5()
                    .child(control("media-prev", Icon::SkipBack, 16., now.can_previous, Command::Previous))
                    .child(play)
                    .child(control("media-next", Icon::SkipForward, 16., now.can_next, Command::Next)),
            )
            // The card is only closed via this button or by clicking the status bar item again, not by clicking outside.
            .child(
                div()
                    .id("media-close")
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded_full()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .child(icon(Icon::X, 13., muted))
                    .tooltip(tooltip("Close".into(), self.font.clone(), &self.theme))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open = false;
                        cx.notify();
                    })),
            )
    }
}

impl Render for MediaControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = self.now.clone().filter(|_| self.enabled);
        for old in self.stale_art.drain(..) {
            if let Some(image) = old.clone().get_render_image(window, cx) {
                cx.drop_image(image, Some(window));
            }
            old.remove_asset(cx);
        }
        self.art_shown |= self.open && self.art.is_some();
        let listen = self.open && now.as_ref().is_some_and(|n| n.playing) && !cx.reduce_motion();
        if listen != self.tap.is_some() {
            self.tap = listen.then(|| Tap::new(Source::System, BANDS));
        }
        let Some(now) = now else { return div().into_any_element() };
        let (fg, hover) = (self.color("statusBar.foreground"), self.color("statusBarItem.hoverBackground"));
        let label = match now.artist.is_empty() {
            true => now.title.clone(),
            false => format!("{} — {}", now.title, now.artist),
        };
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h_full()
            .min_w_0()
            .child(
                div()
                    .id("sb-media")
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h_full()
                    .px_2()
                    .min_w_0()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .child(icon(Icon::Music, 13., fg))
                    .child(div().max_w(px(220.)).truncate().child(label))
                    .tooltip(tooltip("Show Media Controls".into(), self.font.clone(), &self.theme))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open = !this.open;
                        cx.notify();
                    })),
            )
            .when(now.can_previous, |d| d.child(self.button("sb-media-prev", Icon::SkipBack, 12., "Previous Track", Command::Previous, cx)))
            .when(now.can_play_pause, |d| {
                let (glyph, tip) = if now.playing { (Icon::Pause, "Pause") } else { (Icon::Play, "Play") };
                d.child(self.button("sb-media-play", glyph, 12., tip, Command::PlayPause, cx))
            })
            .when(now.can_next, |d| d.child(self.button("sb-media-next", Icon::SkipForward, 12., "Next Track", Command::Next, cx)))
            .when(self.open, |d| {
                // Anchor point at the item's top right corner; the card grows up-left from there. The spacing uses
                // padding, not margin: `anchored` positions the child's bounds, margin outside the bounds is ignored.
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .child(deferred(anchored().anchor(Anchor::BottomRight).snap_to_window().child(div().pb_1().pr(px(40.)).child(anim::popup(self.card(&now, window, cx), "media-card-in", 10., None)))).with_priority(2)),
                )
            })
            .into_any_element()
    }
}

/// Glowing ember timeline: fill grading from ember red → orange that glows and flickers, its tip
/// a hot spot, and ember sparks rising from the filled part. All computed from time `t`.
/// Used by the Now Playing card and the player in the asset tab.
pub(crate) fn ember_track(theme: &Theme, fraction: f32, t: f32, live: bool) -> Div {
    let color = |key: &str| rgba(theme.color(key));
    let (accent, ember, glow) = (color("tubruk.media.accent"), color("tubruk.media.ember"), color("tubruk.media.glow"));
    let heat = if live { flicker(t) } else { 0.3 };
    let layer = || div().absolute().top_0().left_0().h_full().w(relative(fraction)).rounded_full();
    let track = div()
        .relative()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .bg(color("scrollbarSlider.background"))
        .child(
            layer()
                .bg(linear_gradient(90., linear_color_stop(ember, 0.), linear_color_stop(accent, 1.)))
                .shadow(vec![glow_shadow(accent, 5. + 7. * heat, 0.3 + 0.4 * heat)]),
        )
        // The hottest part near the tip, its brightness follows the flicker.
        .child(layer().bg(linear_gradient(90., linear_color_stop(Rgba { a: 0., ..glow }, 0.55), linear_color_stop(Rgba { a: 0.9 * heat, ..glow }, 1.))));
    if fraction <= 0. {
        return track;
    }
    let tip = 8. + 2. * heat;
    let track = track.child(
        div()
            .absolute()
            .top(px(2. - tip / 2.))
            .left(relative(fraction))
            .ml(px(-tip / 2.))
            .size(px(tip))
            .rounded_full()
            .bg(glow)
            .shadow(vec![glow_shadow(glow, 3., 0.9), glow_shadow(accent, 8. + 6. * heat, 0.7), glow_shadow(ember, 16. + 8. * heat, 0.2 + 0.4 * heat)]),
    );
    if !live {
        return track;
    }
    // Sparks: each particle lives `life` seconds, position and direction re-randomized each cycle.
    track.children((0..SPARKS).map(|i| {
        let life = 0.8 + 0.9 * hash(i * 7 + 1);
        let cycle = t / life + hash(i * 13 + 5);
        let (n, p) = (cycle.floor() as u32, cycle.fract());
        let x = fraction * (0.45 + 0.55 * hash(i * 31 + n * 97));
        let rise = 6. + 14. * hash(i * 17 + n * 53);
        let drift = (hash(i * 41 + n * 29) - 0.5) * 12. * p;
        let size = 1.5 + 1.5 * hash(i * 59 + n * 11);
        let color = if p < 0.35 { glow } else if p < 0.7 { accent } else { ember };
        div()
            .absolute()
            .top(px(1. - rise * p))
            .left(relative(x))
            .ml(px(drift))
            .size(px(size * (1. - 0.5 * p)))
            .rounded_full()
            .bg(Rgba { a: 1. - p, ..color })
            .shadow(vec![glow_shadow(color, 4., 0.8 * (1. - p))])
    }))
}

/// Spectrum bar heights: from the audio tapped by `tap`; a synthetic wave (`spectrum_level`)
/// if the tap failed (other OS, old Windows); flat when not `live`.
pub(crate) fn spectrum_levels(tap: Option<&Tap>, t: f32, live: bool) -> Vec<f32> {
    match tap {
        _ if !live => vec![0.; BANDS],
        Some(tap) if tap.error().is_none() => tap.levels(),
        _ => (0..BANDS).map(|i| spectrum_level(i as u32, t)).collect(),
    }
}

/// Ember-style spectrum bars `height` px tall: bars grading red → yellow with a glow,
/// plus a faint reflection below them. `levels` per bar 0..1 (`spectrum_levels`). Used by the
/// Now Playing card and the audio tab.
pub(crate) fn spectrum(theme: &Theme, levels: &[f32], height: f32) -> Div {
    let color = |key: &str| rgba(theme.color(key));
    let (accent, ember, glow) = (color("tubruk.media.accent"), color("tubruk.media.ember"), color("tubruk.media.glow"));
    // Sizes derived from the Now Playing card height (34 px): reflection 10/34, gap and corners scale up too.
    let (reflection, gap) = (height * 10. / 34., (height / 17.).max(2.));
    let row = |reflect: bool| {
        div().flex().gap(px(gap)).h(px(if reflect { reflection } else { height })).when(!reflect, |d| d.items_end()).children(levels.iter().map(move |&level| {
            let h = 2. + (height - 2.) * level;
            let bar = div().flex_1().rounded(px(gap * 0.75));
            if reflect {
                // Reflection: only a third of the height, fading downwards.
                bar.h(px((h / 3.).min(reflection))).bg(linear_gradient(180., linear_color_stop(Rgba { a: 0.28, ..accent }, 0.), linear_color_stop(Rgba { a: 0., ..accent }, 1.)))
            } else {
                let top = if level > 0.75 { glow } else { accent };
                let blur = (4. + 6. * level) * height / 34.;
                bar.h(px(h)).bg(linear_gradient(0., linear_color_stop(ember, 0.), linear_color_stop(top, 1.))).shadow(vec![glow_shadow(accent, blur.min(18.), 0.15 + 0.45 * level)])
            }
        }))
    };
    div().flex().flex_col().gap(px(gap)).child(row(false)).child(row(true))
}

/// Number of ember sparks on the timeline.
const SPARKS: u32 = 12;

/// Glow without offset around the element.
pub(crate) fn glow_shadow(color: Rgba, blur: f32, alpha: f32) -> BoxShadow {
    BoxShadow { color: Hsla::from(color).opacity(alpha), offset: point(px(0.), px(0.)), blur_radius: px(blur), spread_radius: px(0.), inset: false }
}

/// Number of spectrum bars.
pub(crate) const BANDS: usize = 36;

/// Height of spectrum bar `i` (0..1) at second `t`: a higher bass envelope, a ±120 BPM beat
/// felt most in the bass, and a few sines per bar with pseudo-random frequencies.
fn spectrum_level(i: u32, t: f32) -> f32 {
    let x = i as f32 / (BANDS - 1) as f32;
    let envelope = 0.95 - 0.55 * x;
    let beat = (-(t * 2.).fract() * 5.).exp() * (1. - x).powi(2);
    let wobble = (0..3).map(|k| (t * (2. + 9. * hash(i * 3 + k)) + 6.3 * hash(i * 7 + k * 13)).sin() * 0.5 + 0.5).sum::<f32>() / 3.;
    (envelope * (0.25 + 0.55 * wobble) + 0.35 * beat).clamp(0., 1.)
}

/// Fire flicker 0..1: three incommensurate sines so the pattern doesn't feel repetitive.
pub(crate) fn flicker(t: f32) -> f32 {
    (0.55 + 0.25 * (t * 11.).sin() + 0.12 * (t * 23.7 + 1.3).sin() + 0.08 * (t * 5.3 + 0.7).sin()).clamp(0., 1.)
}

/// Pseudo-random number 0..1 from `n` (integer bit mixer), so sparks need no state.
/// User theme with the `tubruk.media.*` keys overridden by the palette for the setting and interval `slot`.
/// Also used when the entity is created, so the saved palette applies right from app start.
fn themed(base: &Theme, setting: &str, slot: u64) -> (Theme, Option<&'static Palette>) {
    let mut theme = base.clone();
    let palette = palette(setting, slot);
    if let Some(p) = palette {
        let glow = anim::mix(rgba(parse(p.accent)), rgba(0xffffffff), 0.45);
        let hex = |c: Rgba| format!("#{:02x}{:02x}{:02x}", (c.r * 255.).round() as u8, (c.g * 255.).round() as u8, (c.b * 255.).round() as u8);
        for (key, value) in [
            ("tubruk.media.accent", p.accent.to_string()),
            ("tubruk.media.ember", p.second.to_string()),
            ("tubruk.media.glow", hex(glow)),
            ("tubruk.media.accentForeground", p.background.to_string()),
        ] {
            theme.set_color(key, value);
        }
    }
    (theme, palette)
}

/// Palette `#rrggbb` → `0xRRGGBBAA`; the `PALETTES` table is checked by a test, so this never fails.
fn parse(hex: &str) -> u32 {
    theme::parse_hex(hex).unwrap_or(0xff00ffff)
}

fn hash(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    (x & 0xFF_FFFF) as f32 / 16_777_216.
}

/// `83 s` → `1:23`, `3723 s` → `1:02:03`.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// Album art format from its byte signature; player apps don't always state the content type.
fn image_format(bytes: &[u8]) -> Option<ImageFormat> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', ..] => Some(ImageFormat::Gif),
        [b'B', b'M', ..] => Some(ImageFormat::Bmp),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ember_noise_stays_in_range() {
        let hashes: Vec<f32> = (0..1000).map(hash).collect();
        assert!(hashes.iter().all(|h| (0. ..1.).contains(h)));
        assert!(hashes.windows(2).any(|w| w[0] != w[1]), "not constant");
        assert!((0..1000).map(|i| flicker(i as f32 * 0.037)).all(|f| (0. ..=1.).contains(&f)));
    }

    #[test]
    fn spectrum_levels_move_and_stay_in_range() {
        let frames: Vec<Vec<f32>> = (0..60).map(|f| (0..BANDS as u32).map(|i| spectrum_level(i, f as f32 / 30.)).collect()).collect();
        assert!(frames.iter().flatten().all(|l| (0. ..=1.).contains(l)));
        assert_ne!(frames[0], frames[30], "bars move");
        let avg = |r: std::ops::Range<usize>| frames.iter().map(|f| f[r.clone()].iter().sum::<f32>() / r.len() as f32).sum::<f32>();
        assert!(avg(0..6) > avg(30..36), "bass higher than treble");
        // Without a tap: a synthetic wave while playing, flat while paused.
        assert!(spectrum_levels(None, 1., true).iter().any(|&l| l > 0.));
        assert_eq!(spectrum_levels(None, 1., false), vec![0.; BANDS]);
    }

    #[test]
    fn palettes_match_the_setting_choices() {
        let names: Vec<&str> = settings::MEDIA_PALETTES.iter().map(|(n, _)| *n).filter(|n| !matches!(*n, "theme" | "random")).collect();
        assert_eq!(names, PALETTES.iter().map(|p| p.name).collect::<Vec<_>>());
        for p in PALETTES {
            assert!([p.background, p.accent, p.second].iter().all(|h| theme::parse_hex(h).is_some()), "{}", p.name);
        }
        assert!(palette("theme", 7).is_none());
        assert_eq!(palette("rubyRed", 7).unwrap().name, "rubyRed");
        // Random: stays within one interval, always changes in the next interval, and uses many palettes.
        let random = |slot| palette("random", slot).unwrap().name;
        assert_eq!(random(1000), random(1000));
        assert!((1000..1100).all(|slot| random(slot) != random(slot + 1)));
        let picked: std::collections::HashSet<_> = (0..100).map(random).collect();
        assert_eq!(picked.len(), PALETTES.len());
    }

    #[test]
    fn saved_palette_overrides_the_theme_colors() {
        let base = Theme::default_dark();
        let (theme, palette) = themed(&base, "rubyRed", 0);
        assert_eq!(palette.unwrap().name, "rubyRed");
        assert_eq!(theme.color("tubruk.media.accent"), parse("#ff2d4b"));
        let (theme, palette) = themed(&base, "theme", 0);
        assert!(palette.is_none());
        assert_eq!(theme.color("tubruk.media.accent"), base.color("tubruk.media.accent"));
    }

    #[test]
    fn clock_formats_minutes_and_hours() {
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn image_format_is_sniffed_from_bytes() {
        assert_eq!(image_format(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageFormat::Jpeg));
        assert_eq!(image_format(b"\x89PNG\r\n"), Some(ImageFormat::Png));
        assert_eq!(image_format(b"nope"), None);
    }
}
