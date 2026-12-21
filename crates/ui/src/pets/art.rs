//! Pet vector art: the shapes of each species (ellipse, rounded rect, SVG path), a rig per body part
//! (legs, head, ears, tail have their own hinges), and effects above the head. No GPUI:
//! the result is a list of [`Shape`] (path segments + color) in 120×100 "view" coordinates where the
//! feet are at (60, 90); `pets.rs` scales it to px and draws it with `paint_path`.

use std::f32::consts::PI;
use std::sync::OnceLock;

use super::brain::{Act, Effect, Pose};

/// Drawing box in view coordinates: room above for effects, below for the shadow.
pub const VIEW_X: f32 = -10.;
pub const VIEW_Y: f32 = -38.;
pub const VIEW_W: f32 = 140.;
pub const VIEW_H: f32 = 138.;
/// Foot point (= `Pet::x`, `Pet::y`).
pub const FOOT: (f32, f32) = (60., 90.);

pub type P = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(P),
    Line(P),
    Cubic(P, P, P),
    Close,
}

/// One shape ready to draw: fill then outline (like SVG: the stroke is centered on the edge).
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub segs: Vec<Seg>,
    pub fill: Option<u32>,
    /// Stroke color and width (in view units).
    pub line: Option<(u32, f32)>,
    pub alpha: f32,
}

impl Shape {
    /// Bounding box of its points (control points included, so slightly larger than the curve).
    pub fn bounds(&self) -> (P, P) {
        let mut lo = (f32::MAX, f32::MAX);
        let mut hi = (f32::MIN, f32::MIN);
        let mut add = |p: P| {
            lo = (lo.0.min(p.0), lo.1.min(p.1));
            hi = (hi.0.max(p.0), hi.1.max(p.1));
        };
        for s in &self.segs {
            match *s {
                Seg::Move(p) | Seg::Line(p) => add(p),
                Seg::Cubic(a, b, p) => {
                    add(a);
                    add(b);
                    add(p);
                }
                Seg::Close => {}
            }
        }
        let pad = self.line.map_or(0., |(_, w)| w / 2.);
        ((lo.0 - pad, lo.1 - pad), (hi.0 + pad, hi.1 + pad))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Species {
    Cat,
    Dog,
    Rabbit,
    Fox,
    Blob,
}

impl Species {
    pub const ALL: [Species; 5] = [Species::Cat, Species::Dog, Species::Rabbit, Species::Fox, Species::Blob];

    /// `kind` value in `tubruk.pets.list`; unknown ones become a cat.
    pub fn from_key(key: &str) -> Species {
        Species::ALL.into_iter().find(|s| s.key() == key).unwrap_or(Species::Cat)
    }

    pub fn key(self) -> &'static str {
        match self {
            Species::Cat => "cat",
            Species::Dog => "dog",
            Species::Rabbit => "rabbit",
            Species::Fox => "fox",
            Species::Blob => "blob",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Species::Cat => "Cat",
            Species::Dog => "Dog",
            Species::Rabbit => "Rabbit",
            Species::Fox => "Fox",
            Species::Blob => "Blob",
        }
    }

    pub fn default_name(self) -> &'static str {
        match self {
            Species::Cat => "Mochi",
            Species::Dog => "Bean",
            Species::Rabbit => "Cotton",
            Species::Fox => "Dusk",
            Species::Blob => "Grain",
        }
    }

    /// Fur color choices in the UI; the first = default.
    pub fn swatches(self) -> &'static [u32] {
        match self {
            Species::Cat => &[0xf4a259, 0x9aa3ad, 0x3d3c45, 0xf1ece4, 0xc8a27a, 0xb7a6d6],
            Species::Dog => &[0xe7c08f, 0x8a5a35, 0xf4f1ea, 0x4a4a52, 0xd9a066, 0xb9b2a6],
            Species::Rabbit => &[0xf3eee8, 0xc9a27e, 0x9b9ea6, 0x5a4a42, 0xf6d6b8, 0xe3c8e8],
            Species::Fox => &[0xec7a3c, 0xd9d4cc, 0x8f5b3a, 0xe8b04a, 0x6b6f78, 0xc4452e],
            Species::Blob => &[0x7fd8be, 0x9bb8ff, 0xffb38a, 0xc9a0ff, 0xffd66b, 0xff8fa3],
        }
    }

    pub fn default_color(self) -> u32 {
        self.swatches()[0]
    }

    fn art(self) -> &'static Art {
        static ARTS: OnceLock<Vec<Art>> = OnceLock::new();
        &ARTS.get_or_init(|| Species::ALL.into_iter().map(build).collect())[self as usize]
    }
}

/// `#rrggbb` (or `rrggbb`) → 0xRRGGBB.
pub fn parse_color(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
    (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok()).flatten()
}

fn scale(c: u32, k: f32) -> u32 {
    let ch = |s: u32| (((c >> s) & 0xff) as f32 * k).round().clamp(0., 255.) as u32;
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

fn luma(c: u32) -> f32 {
    let ch = |s: u32| ((c >> s) & 0xff) as f32 / 255.;
    0.299 * ch(16) + 0.587 * ch(8) + 0.114 * ch(0)
}

// ---------- shapes ----------

/// Body part a shape is attached to; each part has its own hinge and angle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Body,
    Tail,
    Head,
    EarL,
    EarR,
    /// 0 = far back, 1 = far front, 2 = near back, 3 = near front.
    Leg(usize),
    EyeOpen,
    EyeShut,
    EyeHappy,
}

#[derive(Clone, Copy, Debug)]
enum Ink {
    Fur,
    Shade,
    Stripe,
    Dark,
    Deep,
    Line,
    Eye,
    Light,
    Accent,
    Extra,
    White,
}

struct Item {
    slot: Slot,
    segs: Vec<Seg>,
    fill: Option<Ink>,
    line: Option<(Ink, f32)>,
    alpha: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gait {
    Walk,
    Hop,
    Ooze,
}

struct Art {
    items: Vec<Item>,
    tail: P,
    head: P,
    ear_l: P,
    ear_r: P,
    legs: [P; 4],
    /// Effect point (above the head) for a pet facing right.
    fx: P,
    gait: Gait,
    light: u32,
    accent: u32,
    extra: u32,
}

fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<Seg> {
    const K: f32 = 0.552_284_8;
    let (kx, ky) = (rx * K, ry * K);
    vec![
        Seg::Move((cx + rx, cy)),
        Seg::Cubic((cx + rx, cy + ky), (cx + kx, cy + ry), (cx, cy + ry)),
        Seg::Cubic((cx - kx, cy + ry), (cx - rx, cy + ky), (cx - rx, cy)),
        Seg::Cubic((cx - rx, cy - ky), (cx - kx, cy - ry), (cx, cy - ry)),
        Seg::Cubic((cx + kx, cy - ry), (cx + rx, cy - ky), (cx + rx, cy)),
        Seg::Close,
    ]
}

fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<Seg> {
    const K: f32 = 0.552_284_8;
    let r = r.min(w / 2.).min(h / 2.);
    let k = r * (1. - K);
    let (x1, y1) = (x + w, y + h);
    vec![
        Seg::Move((x + r, y)),
        Seg::Line((x1 - r, y)),
        Seg::Cubic((x1 - k, y), (x1, y + k), (x1, y + r)),
        Seg::Line((x1, y1 - r)),
        Seg::Cubic((x1, y1 - k), (x1 - k, y1), (x1 - r, y1)),
        Seg::Line((x + r, y1)),
        Seg::Cubic((x + k, y1), (x, y1 - k), (x, y1 - r)),
        Seg::Line((x, y + r)),
        Seg::Cubic((x, y + k), (x + k, y), (x + r, y)),
        Seg::Close,
    ]
}

/// Simple SVG path: `M L H V C Q Z` (lowercase = relative). Q is converted to cubic.
fn path(d: &str) -> Vec<Seg> {
    let mut tokens = Vec::new();
    let b = d.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphabetic() {
            tokens.push(Err(c));
            i += 1;
        } else if c == b'-' || c == b'.' || c.is_ascii_digit() {
            let start = i;
            i += 1;
            let mut dot = c == b'.';
            while i < b.len() && (b[i].is_ascii_digit() || (b[i] == b'.' && !dot)) {
                dot |= b[i] == b'.';
                i += 1;
            }
            tokens.push(Ok(d[start..i].parse::<f32>().expect("path number")));
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    let (mut cur, mut start) = ((0., 0.), (0., 0.));
    let mut cmd = b'M';
    let mut it = tokens.into_iter().peekable();
    let num = |it: &mut std::iter::Peekable<std::vec::IntoIter<Result<f32, u8>>>| match it.next() {
        Some(Ok(v)) => v,
        t => panic!("path {d:?}: expected a number, got {t:?}"),
    };
    while let Some(t) = it.peek().copied() {
        if let Err(c) = t {
            cmd = c;
            it.next();
            if c == b'z' || c == b'Z' {
                out.push(Seg::Close);
                cur = start;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let pt = |x: f32, y: f32, cur: P| if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let p = pt(num(&mut it), num(&mut it), cur);
                out.push(Seg::Move(p));
                cur = p;
                start = p;
                // Number pairs after M = L.
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let p = pt(num(&mut it), num(&mut it), cur);
                out.push(Seg::Line(p));
                cur = p;
            }
            b'H' => {
                let v = num(&mut it);
                cur = (if rel { cur.0 + v } else { v }, cur.1);
                out.push(Seg::Line(cur));
            }
            b'V' => {
                let v = num(&mut it);
                cur = (cur.0, if rel { cur.1 + v } else { v });
                out.push(Seg::Line(cur));
            }
            b'C' => {
                let a = pt(num(&mut it), num(&mut it), cur);
                let b = pt(num(&mut it), num(&mut it), cur);
                let p = pt(num(&mut it), num(&mut it), cur);
                out.push(Seg::Cubic(a, b, p));
                cur = p;
            }
            b'Q' => {
                let q = pt(num(&mut it), num(&mut it), cur);
                let p = pt(num(&mut it), num(&mut it), cur);
                let a = (cur.0 + (q.0 - cur.0) * 2. / 3., cur.1 + (q.1 - cur.1) * 2. / 3.);
                let b = (p.0 + (q.0 - p.0) * 2. / 3., p.1 + (q.1 - p.1) * 2. / 3.);
                out.push(Seg::Cubic(a, b, p));
                cur = p;
            }
            c => panic!("path {d:?}: command {} not supported", c as char),
        }
    }
    out
}

const OUTLINE: f32 = 2.4;

/// Collects the shapes of one species, ordered from back to front.
struct Kit(Vec<Item>);

impl Kit {
    /// Fill + outline.
    fn f(&mut self, slot: Slot, segs: Vec<Seg>, ink: Ink) -> &mut Self {
        self.0.push(Item { slot, segs, fill: Some(ink), line: Some((Ink::Line, OUTLINE)), alpha: 1. });
        self
    }
    /// Fill without outline.
    fn n(&mut self, slot: Slot, segs: Vec<Seg>, ink: Ink, alpha: f32) -> &mut Self {
        self.0.push(Item { slot, segs, fill: Some(ink), line: None, alpha });
        self
    }
    /// Outline only.
    fn s(&mut self, slot: Slot, segs: Vec<Seg>, ink: Ink, w: f32) -> &mut Self {
        self.0.push(Item { slot, segs, fill: None, line: Some((ink, w)), alpha: 1. });
        self
    }
    /// Leg (rounded rect) with its hinge at the top center.
    fn leg(&mut self, i: usize, x: f32, y: f32, w: f32, h: f32, ink: Ink) -> P {
        self.f(Slot::Leg(i), rrect(x, y, w, h, w / 2.), ink);
        (x + w / 2., y + 1.)
    }
    /// Eyes: open (with a glint), closed, and ^^.
    fn eyes(&mut self, pts: &[P], r: f32) {
        for &(x, y) in pts {
            self.n(Slot::EyeOpen, ellipse(x, y, r * 0.8, r), Ink::Eye, 1.);
            self.n(Slot::EyeOpen, ellipse(x + r * 0.28, y - r * 0.4, r * 0.34, r * 0.34), Ink::White, 1.);
            self.s(Slot::EyeShut, path(&format!("M{} {y} q{r} {} {} 0", x - r, r * 0.9, 2. * r)), Ink::Eye, 1.9);
            self.s(Slot::EyeHappy, path(&format!("M{} {} q{r} {} {} 0", x - r, y + r * 0.5, -r * 1.7, 2. * r)), Ink::Eye, 1.9);
        }
    }
}

fn build(species: Species) -> Art {
    use Ink::*;
    use Slot::*;
    let mut k = Kit(Vec::new());
    let mut legs = [(0., 0.); 4];
    let art = |k: Kit, legs, tail, head, ear_l, ear_r, fx, gait, light, accent, extra| Art {
        items: k.0,
        tail,
        head,
        ear_l,
        ear_r,
        legs,
        fx,
        gait,
        light,
        accent,
        extra,
    };
    match species {
        Species::Cat => {
            k.s(Tail, path("M41 70 C22 72 12 60 17 41"), Line, 10.5)
                .s(Tail, path("M41 70 C22 72 12 60 17 41"), Fur, 5.4)
                .s(Tail, path("M15.5 48 l5.4 .6 M18 57 l5 -1.6"), Stripe, 2.2);
            legs[0] = k.leg(0, 45., 71., 10., 19., Shade);
            legs[1] = k.leg(1, 77., 71., 10., 19., Shade);
            k.f(Body, ellipse(59., 69., 27., 14.), Fur)
                .n(Body, path("M50 77 C56 82 70 82 76 77 Z"), Light, 1.)
                .s(Body, path("M47 57 q3 5 0 10 M55 56 q3 5 0 10 M63 56 q2.5 4 0 8"), Stripe, 2.6);
            legs[2] = k.leg(2, 37., 72., 10., 18., Fur);
            legs[3] = k.leg(3, 69., 72., 10., 18., Fur);
            k.f(EarL, path("M71 42 L72 19 L88 33 Z"), Fur)
                .n(EarL, path("M74.5 36 L75 26 L82 32 Z"), Accent, 1.)
                .f(EarR, path("M88 33 L103 19 L104 42 Z"), Fur)
                .n(EarR, path("M93 32 L101 25 L101.5 35 Z"), Accent, 1.)
                .f(Head, ellipse(87., 50., 18., 18.), Fur)
                .n(Head, ellipse(93., 57., 9., 6.), Light, 1.)
                .s(Head, path("M84 33 v5 M89.5 32.5 v5"), Stripe, 2.4)
                .n(Head, ellipse(78., 56., 3.4, 2.), Accent, 0.6);
            k.eyes(&[(82., 48.), (96., 48.)], 3.2);
            k.n(Head, path("M94 52.5 h4.4 l-2.2 2.6 z"), Extra, 1.)
                .s(Head, path("M96.2 55.2 q-1.4 2.4 -3.4 .8 M96.2 55.2 q1.4 2.4 3.4 .8"), Line, 1.3);
            art(k, legs, (40., 70.), (80., 62.), (78., 36.), (96., 35.), (90., 26.), Gait::Walk, 0xffe1bf, 0xf6a6b2, 0xe57d8f)
        }
        Species::Dog => {
            k.s(Tail, path("M37 66 C28 62 26 54 30 47"), Line, 9.5).s(Tail, path("M37 66 C28 62 26 54 30 47"), Fur, 4.6);
            legs[0] = k.leg(0, 45., 71., 10., 19., Shade);
            legs[1] = k.leg(1, 76., 71., 10., 19., Shade);
            k.f(Body, ellipse(58., 68., 26., 14.5), Fur).n(Body, ellipse(48., 63., 8., 5.5), Dark, 0.85);
            legs[2] = k.leg(2, 37., 72., 10., 18., Fur);
            legs[3] = k.leg(3, 68., 72., 10., 18., Fur);
            k.f(EarR, path("M90 35 C97 29 106 35 102 47 Z"), Dark)
                .f(Head, ellipse(86., 50., 17., 17.), Fur)
                .f(Head, ellipse(97., 57., 9.5, 7.), Light)
                .n(Head, ellipse(104., 53.5, 3.4, 2.6), Line, 1.)
                .s(Head, path("M101 60 q-3 2.6 -6 .4"), Line, 1.4);
            k.eyes(&[(84., 47.), (95., 47.)], 3.);
            k.f(EarL, path("M79 35 C68 34 64 50 69 61 C75 61 80 50 82 40 Z"), Dark)
                .s(Body, path("M70 61 q9 7 21 3"), Accent, 4.)
                .f(Body, ellipse(82., 66.5, 2.6, 2.6), Extra);
            art(k, legs, (36., 66.), (78., 62.), (78., 36.), (94., 36.), (90., 28.), Gait::Walk, 0xfff4e3, 0xe05a4f, 0xffd166)
        }
        Species::Rabbit => {
            k.f(Tail, ellipse(33., 66., 7., 7.), White);
            legs[0] = k.leg(0, 44., 77., 17., 13., Shade);
            legs[1] = k.leg(1, 75., 73., 7., 17., Shade);
            k.f(Body, ellipse(55., 70., 22., 16.), Fur);
            legs[2] = k.leg(2, 36., 78., 18., 12., Fur);
            legs[3] = k.leg(3, 69., 74., 8., 16., Fur);
            k.f(EarR, path("M83 39 C84 22 91 9 97 11 C102 15 94 30 89 41 Z"), Shade)
                .f(EarL, path("M72 40 C66 22 68 7 74 5 C80 7 81 24 79 39 Z"), Fur)
                .n(EarL, path("M73.5 34 C70.5 22 71 12 74 10 C77 12 77.5 24 77 34 Z"), Accent, 1.)
                .f(Head, ellipse(81., 52., 16., 16.), Fur)
                .n(Head, ellipse(76., 58., 3.2, 2.), Accent, 0.7);
            k.eyes(&[(79., 50.), (91., 50.)], 3.);
            k.n(Head, path("M92.5 55 h3.6 l-1.8 2.2 z"), Extra, 1.)
                .s(Head, path("M94.3 57.4 v1.6 M94.3 59 q-1.6 1.6 -3 0 M94.3 59 q1.6 1.6 3 0"), Line, 1.2);
            art(k, legs, (36., 68.), (74., 64.), (76., 38.), (86., 38.), (84., 6.), Gait::Hop, 0xffffff, 0xf4a7b9, 0xef8aa3)
        }
        Species::Fox => {
            k.f(Tail, path("M39 64 C20 70 4 60 9 40 C13 29 23 32 23 42 C24 53 31 58 40 58 Z"), Fur)
                .f(Tail, path("M9 40 C12 30 22 31 23 40 C18 43 13 44 9 40 Z"), Light);
            legs[0] = k.leg(0, 45., 71., 9., 19., Deep);
            legs[1] = k.leg(1, 76., 71., 9., 19., Deep);
            k.f(Body, ellipse(58., 67., 26., 13.5), Fur).n(Body, ellipse(74., 71., 8., 8.), Light, 1.);
            legs[2] = k.leg(2, 37., 72., 9., 18., Dark);
            legs[3] = k.leg(3, 68., 72., 9., 18., Dark);
            k.f(EarL, path("M73 40 L76 16 L89 32 Z"), Fur)
                .n(EarL, path("M76.5 34 L77.5 23 L84 31 Z"), Deep, 1.)
                .f(EarR, path("M88 33 L98 16 L101 38 Z"), Fur)
                .f(Head, path("M72 47 C72 35 81 30 90 32 C98 34 104 43 111 51 C105 58 93 62 84 60 C76 58 72 53 72 47 Z"), Fur)
                .n(Head, path("M85 59.6 C93 61.5 105 58 111 51 C103 49.6 93 50 86 54 Z"), Light, 1.)
                .n(Head, ellipse(110.5, 51., 2.6, 2.6), Line, 1.);
            k.eyes(&[(86., 44.), (97., 45.)], 2.8);
            art(k, legs, (38., 64.), (76., 60.), (80., 34.), (95., 33.), (92., 22.), Gait::Walk, 0xfff3e6, 0, 0)
        }
        Species::Blob => {
            k.s(EarL, path("M60 46 C60 40 61 35 64 31"), Line, OUTLINE)
                .f(EarL, path("M64 31 C66 24 75 22 79 25 C76 31 69 34 64 31 Z"), Extra)
                .f(Body, path("M22 90 C19 66 34 45 60 45 C86 45 101 66 98 90 Z"), Fur)
                .s(Body, path("M30 88 C30 80 34 76 40 76"), Shade, 3.)
                .n(Body, ellipse(43., 59., 5.4, 3.6), White, 0.5)
                .n(Head, ellipse(50., 75., 4., 2.4), Accent, 0.75)
                .n(Head, ellipse(78., 75., 4., 2.4), Accent, 0.75);
            k.eyes(&[(56., 68.), (72., 68.)], 3.6);
            k.s(Head, path("M61 75 q3 3 6 0"), Line, 1.6);
            art(k, legs, (60., 80.), (62., 80.), (60., 46.), (60., 46.), (60., 26.), Gait::Ooze, 0xffffff, 0xffb3c1, 0x9be38a)
        }
    }
}

// ---------- rig ----------

#[derive(Clone, Copy, Debug, PartialEq)]
struct Affine([f32; 6]);

impl Affine {
    const ID: Affine = Affine([1., 0., 0., 1., 0., 0.]);

    /// Rotate by `r` degrees and scale around hinge `p`, then translate (`tx`, `ty`).
    fn about(p: P, r: f32, sx: f32, sy: f32, tx: f32, ty: f32) -> Affine {
        let (s, c) = (r * PI / 180.).sin_cos();
        let (a, b, cc, d) = (c * sx, s * sx, -s * sy, c * sy);
        Affine([a, b, cc, d, p.0 + tx - (a * p.0 + cc * p.1), p.1 + ty - (b * p.0 + d * p.1)])
    }

    /// `self ∘ o`: `o` is applied first.
    fn then(self, o: Affine) -> Affine {
        let [a, b, c, d, e, f] = self.0;
        let [na, nb, nc, nd, ne, nf] = o.0;
        Affine([a * na + c * nb, b * na + d * nb, a * nc + c * nd, b * nc + d * nd, a * ne + c * nf + e, b * ne + d * nf + f])
    }

    fn apply(self, p: P) -> P {
        let [a, b, c, d, e, f] = self.0;
        (a * p.0 + c * p.1 + e, b * p.0 + d * p.1 + f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Eyes {
    Open,
    Shut,
    Happy,
}

/// Angle and scale of each part for one pose.
struct Rig {
    tx: f32,
    ty: f32,
    rot: f32,
    sx: f32,
    sy: f32,
    head: f32,
    head_y: f32,
    tail: f32,
    ear: f32,
    legs: [f32; 4],
    leg_len: [f32; 4],
    eyes: Eyes,
}

fn rig(art: &Art, pose: &Pose) -> Rig {
    let t = pose.time;
    let legged = art.gait != Gait::Ooze;
    let br = (t * 2.4).sin();
    let mut r = Rig {
        tx: 0.,
        ty: 0.,
        rot: 0.,
        sx: 1. - br * 0.008,
        sy: 1. + br * 0.018,
        head: (t * 0.8).sin() * 2.5,
        head_y: 0.,
        tail: (t * 1.7).sin() * 7.,
        ear: if (t * 1.3).sin() > 0.985 { 12. } else { 0. },
        legs: [0.; 4],
        leg_len: [1.; 4],
        eyes: if pose.eyes_closed { Eyes::Shut } else { Eyes::Open },
    };
    let sit = |r: &mut Rig| {
        if legged {
            r.rot = -11.;
            r.ty = -1.;
            r.leg_len = [0.5, 1.25, 0.5, 1.25];
            r.legs = [-20., 0., -20., 0.];
            r.head = 8. + (t * 0.6).sin() * 3.;
            r.tail = 18. + (t * 1.2).sin() * 10.;
        } else {
            r.sx *= 1.06;
            r.sy *= 0.94;
        }
    };
    let lie = |r: &mut Rig| {
        let b = (t * 1.3).sin();
        r.sy = 0.8 + b * 0.03;
        r.sx = 1.12 - b * 0.015;
        r.leg_len = [0.3; 4];
        r.head = if legged { 12. } else { 0. };
        r.head_y = if legged { 5. } else { 2. };
        r.ty = if legged { 5. } else { 0. };
        r.tail = -28.;
        r.ear = -8.;
    };
    match pose.act {
        _ if pose.walking => match art.gait {
            Gait::Walk => {
                let ph = pose.stride / 4. * 2. * PI;
                let s = ph.sin();
                r.legs = [-s * 24., s * 24., s * 24., -s * 24.];
                r.ty = -ph.cos().abs() * 1.4;
                r.tail = (ph * 0.5).sin() * 12.;
                r.head += (ph * 2.).sin() * 1.2;
            }
            Gait::Hop => {
                let ph = pose.stride / 4. * 2. * PI;
                let (h, g) = (ph.sin().max(0.), (-ph.sin()).max(0.));
                r.ty = -h * 13.;
                r.sy *= 1. + h * 0.06 - g * 0.1;
                r.sx *= 1. - h * 0.03 + g * 0.07;
                r.legs = [h * 45., -h * 30., h * 45., -h * 30.];
                r.ear = h * 18.;
                r.tail = h * 10.;
            }
            Gait::Ooze => {
                let s = (pose.stride / 4. * 2. * PI).sin();
                r.sx *= 1. + s * 0.1;
                r.sy *= 1. - s * 0.1;
                r.ear = s * 14.;
            }
        },
        Act::Sit | Act::Watch => sit(&mut r),
        Act::Groom => {
            sit(&mut r);
            r.head = 16. + (t * 8.).sin() * 5.;
            r.head_y = 2.;
        }
        Act::Petted => {
            sit(&mut r);
            r.eyes = Eyes::Happy;
            r.tail = (t * 20.).sin() * 22.;
            r.head = (t * 7.).sin() * 5.;
        }
        Act::Sleep | Act::Loaf => lie(&mut r),
        Act::Stretch if pose.t < 0.85 => {
            r.rot = 9.;
            r.legs = [10., -35., 10., -35.];
            r.leg_len = [1.1, 0.8, 1.1, 0.8];
            r.head = -6.;
            r.tail = 25.;
        }
        Act::Worried => {
            r.tx = (t * 50.).sin() * 0.6;
            r.ear = 26.;
            r.head = 7.;
            r.head_y = 1.;
            r.tail = -30. + (t * 3.).sin() * 4.;
        }
        Act::Crouch => {
            let k = (pose.t / 0.25).min(1.);
            r.leg_len = [1. - 0.25 * k; 4];
            r.tail = -10. * k;
            r.ear = 10. * k;
            r.head = 4. * k;
        }
        Act::Fall => {
            r.legs = [38., -32., 38., -32.];
            r.tail = 25.;
            r.ear = 22.;
        }
        Act::Held => {
            // Held by the scruff: legs dangling, tail down, body swaying gently.
            r.rot = (t * 3.).sin() * 4.;
            r.leg_len = [1.15; 4];
            r.legs = [6., -6., 6., -6.];
            r.tail = -35.;
            r.ear = 14.;
        }
        _ => {}
    }
    // Squash & stretch from physics (landing, wind-up, jump).
    let sq = pose.squash.clamp(0.6, 1.4);
    r.sy *= sq;
    r.sx *= (2. - sq).clamp(0.7, 1.3);
    r
}

/// Final color of each ink for fur `fur`.
fn ink(art: &Art, fur: u32, i: Ink) -> u32 {
    let dark_fur = luma(fur) < 0.32;
    match i {
        Ink::Fur => fur,
        Ink::Shade => scale(fur, 0.86),
        Ink::Stripe => if dark_fur { scale(fur, 1.6) } else { scale(fur, 0.78) },
        Ink::Dark => scale(fur, 0.58),
        Ink::Deep => scale(fur, 0.32),
        Ink::Line => scale(fur, if dark_fur { 0.45 } else { 0.24 }),
        // Dark fur: yellow eyes so they stay visible.
        Ink::Eye => if dark_fur { 0xf5d76e } else { scale(fur, 0.16) },
        Ink::Light => art.light,
        Ink::Accent => art.accent,
        Ink::Extra => art.extra,
        Ink::White => 0xffffff,
    }
}

/// Draw `species` with fur `fur` in `pose`, in view coordinates (see `VIEW_*`).
pub fn draw(species: Species, fur: u32, pose: &Pose) -> Vec<Shape> {
    let art = species.art();
    let r = rig(art, pose);
    let flip = if pose.flip { Affine([-1., 0., 0., 1., 2. * FOOT.0, 0.]) } else { Affine::ID };
    let root = flip.then(Affine::about(FOOT, r.rot, r.sx, r.sy, r.tx, r.ty));
    let head = root.then(Affine::about(art.head, r.head, 1., 1., 0., r.head_y));
    let mut out = Vec::new();

    // Shadow on the ground, shrinking as the body lifts; none while airborne/held.
    if !matches!(pose.act, Act::Fall | Act::Held) {
        let lift = (-r.ty).max(0.);
        let w = 27. * (1. - lift / 70.).max(0.35);
        out.push(Shape { segs: ellipse(FOOT.0, FOOT.1 + 0.5, w, 3.4), fill: Some(0), line: None, alpha: 0.2 * (1. - lift / 90.).max(0.2) });
    }

    for item in &art.items {
        let m = match item.slot {
            Slot::Body => root,
            Slot::Tail => root.then(Affine::about(art.tail, r.tail, 1., 1., 0., 0.)),
            Slot::Head => head,
            Slot::EarL => head.then(Affine::about(art.ear_l, -r.ear, 1., 1., 0., 0.)),
            Slot::EarR => head.then(Affine::about(art.ear_r, -r.ear, 1., 1., 0., 0.)),
            Slot::Leg(i) => root.then(Affine::about(art.legs[i], r.legs[i], 1., r.leg_len[i], 0., 0.)),
            Slot::EyeOpen | Slot::EyeShut | Slot::EyeHappy => {
                let want = match item.slot {
                    Slot::EyeOpen => Eyes::Open,
                    Slot::EyeShut => Eyes::Shut,
                    _ => Eyes::Happy,
                };
                if want != r.eyes {
                    continue;
                }
                head
            }
        };
        out.push(Shape {
            segs: transform(&item.segs, m),
            fill: item.fill.map(|i| ink(art, fur, i)),
            line: item.line.map(|(i, w)| (ink(art, fur, i), w)),
            alpha: item.alpha,
        });
    }

    if let Some((effect, age)) = pose.effect {
        let fx = if pose.flip { 2. * FOOT.0 - art.fx.0 } else { art.fx.0 };
        let fx = root.apply((fx, art.fx.1)).0.clamp(VIEW_X + 10., VIEW_X + VIEW_W - 10.);
        let fy = (art.fx.1 + r.ty).min(art.fx.1);
        effects(&mut out, effect, age, pose.time, (fx, fy), if pose.flip { -1. } else { 1. });
    }
    out
}

fn transform(segs: &[Seg], m: Affine) -> Vec<Seg> {
    segs.iter()
        .map(|s| match *s {
            Seg::Move(p) => Seg::Move(m.apply(p)),
            Seg::Line(p) => Seg::Line(m.apply(p)),
            Seg::Cubic(a, b, p) => Seg::Cubic(m.apply(a), m.apply(b), m.apply(p)),
            Seg::Close => Seg::Close,
        })
        .collect()
}

fn effects(out: &mut Vec<Shape>, effect: Effect, age: f32, time: f32, (ax, ay): P, dir: f32) {
    static HEART: OnceLock<Vec<Seg>> = OnceLock::new();
    static DROP: OnceLock<Vec<Seg>> = OnceLock::new();
    static ZED: OnceLock<Vec<Seg>> = OnceLock::new();
    let heart = HEART.get_or_init(|| path("M0 3 C-6 -2 -4 -7.5 0 -4 C4 -7.5 6 -2 0 3 Z"));
    let drop = DROP.get_or_init(|| path("M0 -4.5 C2 -1.5 3.2 .8 3.2 2.4 C3.2 6.6 -3.2 6.6 -3.2 2.4 C-3.2 .8 -2 -1.5 0 -4.5 Z"));
    let zed = ZED.get_or_init(|| path("M-2.5 -2.5 L2.5 -2.5 L-2.5 2.5 L2.5 2.5"));
    let fade = |u: f32, inn: f32| if u < inn { u / inn } else { 1. - (u - inn) / (1. - inn) };
    let put = |segs: &[Seg], x: f32, y: f32, s: f32| transform(segs, Affine([s, 0., 0., s, x, y]));
    match effect {
        Effect::Heart => {
            for i in 0..3 {
                let u = (age / 1.4 - i as f32 * 0.18).clamp(0., 1.);
                if u <= 0. {
                    continue;
                }
                let x = ax + (i as f32 - 1.) * 8. + (u * 8. + i as f32).sin() * 2.;
                out.push(Shape { segs: put(heart, x, ay + 6. - u * 24., 0.8 + u * 0.5), fill: Some(0xff6b8b), line: None, alpha: fade(u, 0.15) });
            }
        }
        Effect::Zzz => {
            for i in 0..3 {
                let u = (time * 0.45 + i as f32 / 3.).fract();
                let x = ax + dir * u * 14. + (u * 6.).sin() * 2.;
                out.push(Shape { segs: put(zed, x, ay + 8. - u * 22., 0.8 + u * 0.9), fill: None, line: Some((0x9fb3ff, 1.6)), alpha: fade(u, 0.2) });
            }
        }
        Effect::Sweat => {
            let u = (age * 1.2).fract();
            out.push(Shape { segs: put(drop, ax - dir * 12., ay + 10. + u * 7., 0.9), fill: Some(0x8fd3ff), line: Some((0x3b7ea8, 0.8)), alpha: 1. - u * 0.8 });
        }
        Effect::Alert => {
            let a = fade((age / 1.4).min(1.), 0.1);
            out.push(Shape { segs: rrect(ax - 1.8, ay - 12., 3.6, 10., 1.8), fill: Some(0xffd54a), line: Some((0x8a6d10, 1.)), alpha: a });
            out.push(Shape { segs: ellipse(ax, ay + 2., 2., 2.), fill: Some(0xffd54a), line: Some((0x8a6d10, 1.)), alpha: a });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(act: Act) -> Pose {
        Pose { act, walking: false, stride: 0., time: 1., t: 0.3, eyes_closed: false, flip: false, squash: 1., effect: None }
    }

    #[test]
    fn path_parser_handles_relative_and_quadratic() {
        assert_eq!(path("M1 2 h3 v4 l-1 -1 z"), vec![Seg::Move((1., 2.)), Seg::Line((4., 2.)), Seg::Line((4., 6.)), Seg::Line((3., 5.)), Seg::Close]);
        let q = path("M0 0 Q3 3 6 0");
        assert_eq!(q[1], Seg::Cubic((2., 2.), (4., 2.), (6., 0.)));
        let Seg::Cubic(_, b, p) = path("M0 0 q1 .5 -2.5 .8")[1] else { panic!() };
        assert!((b.0 + 1. / 6.).abs() < 1e-5 && (b.1 - 0.6).abs() < 1e-5 && p == (-2.5, 0.8), "{b:?} {p:?}");
    }

    #[test]
    fn every_pose_of_every_species_fits_the_view() {
        let acts = [Act::Stand, Act::Sit, Act::Groom, Act::Loaf, Act::Sleep, Act::Stretch, Act::Fall, Act::Held, Act::Watch, Act::Worried, Act::Petted, Act::Crouch];
        for s in Species::ALL {
            for act in acts {
                for (walking, flip, effect) in [(false, false, None), (true, true, Some((Effect::Heart, 1.))), (false, true, Some((Effect::Zzz, 2.)))] {
                    let p = Pose { walking, flip, effect, stride: 1.3, ..pose(act) };
                    let shapes = draw(s, s.default_color(), &p);
                    assert!(shapes.len() > 8, "{s:?} {act:?}");
                    for sh in &shapes {
                        let (lo, hi) = sh.bounds();
                        assert!(lo.0 >= VIEW_X && lo.1 >= VIEW_Y && hi.0 <= VIEW_X + VIEW_W && hi.1 <= VIEW_Y + VIEW_H, "{s:?} {act:?} {lo:?} {hi:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn flip_mirrors_around_the_feet() {
        let a = draw(Species::Fox, 0xec7a3c, &pose(Act::Stand));
        let b = draw(Species::Fox, 0xec7a3c, &Pose { flip: true, ..pose(Act::Stand) });
        let ((lo, hi), (lo2, hi2)) = (a[1].bounds(), b[1].bounds());
        assert!((lo.0 - (120. - hi2.0)).abs() < 1e-3 && (hi.0 - (120. - lo2.0)).abs() < 1e-3);
        assert_eq!(lo.1, lo2.1);
    }

    #[test]
    fn eyes_follow_the_pose_and_fur_color() {
        let open = draw(Species::Cat, 0xf4a259, &pose(Act::Stand)).len();
        let shut = draw(Species::Cat, 0xf4a259, &Pose { eyes_closed: true, ..pose(Act::Stand) }).len();
        // Open eye = ellipse + glint per eye; closed = one line per eye.
        assert_eq!(open - shut, 2);
        let fills = |fur| draw(Species::Cat, fur, &pose(Act::Stand)).iter().filter_map(|s| s.fill).collect::<Vec<_>>();
        assert!(fills(0x9aa3ad).contains(&0x9aa3ad) && !fills(0x9aa3ad).contains(&0xf4a259));
        assert_eq!(parse_color("#F4a259"), Some(0xf4a259));
        assert_eq!(parse_color("nope"), None);
    }
}
