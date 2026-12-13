//! The renderer: one shader, one atlas texture, one draw call a frame (in runs, each with its clip
//! and picture).
//!
//! Everything is a quad: glyphs (alpha from the atlas), solid fills (the atlas' white block) and
//! rounded boxes (a signed distance in the fragment shader: the window's glass, tab pills, the
//! traffic lights). Output is premultiplied, so the window is translucent where its glass is and
//! clear outside its rounded corners. Pictures (pics.rs) are textures of their own: each is drawn
//! in a run of its own, with its texture bound beside the atlas.
//!
//! Two backends draw the same quads with the same shader: SDL's GPU API on Vulkan (gpu.rs), and
//! OpenGL 3.3 (gl.rs) where Vulkan can't start or the settings ask for it (`graphics`).

mod gl;
mod gpu;

use std::sync::OnceLock;

use crate::fonts::{ATLAS, Fonts, Glyph, WHITE_UV};
use crate::grid::Grid;

/// Floats per vertex: position (2), atlas uv (2), premultiplied colour (4), the box's local
/// position (2), half size (2), corner radius (1), kind (1: 0 atlas alpha, 1 rounded box, 2 its top
/// corners only rounded, 3 its bottom ones only, 4 + w an outline w wide, -1 a picture).
const VF: usize = 14;

/// Straight-alpha RGBA (0..1) from 0xRRGGBB and an alpha.
pub fn rgba(rgb: u32, a: f32) -> [f32; 4] {
    [((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, a]
}

pub struct Theme {
    /// Default foreground (cells with no colour of their own).
    pub fg: u32,
    /// The conversation's colours for the window's theme.
    pub map: crate::theme::ColourMap,
}

pub struct Renderer {
    back: Back,
    v: Vec<f32>,
    size: (u32, u32),
    /// Where clipping or the picture bound changes: (first quad drawn with it, the clip rect
    /// x0,y0,x1,y1 or none, the picture's key).
    cuts: Vec<(usize, Option<[f32; 4]>, Option<u64>)>,
    clip_now: Option<[f32; 4]>,
    /// Pictures uploaded, by pics::tex_key.
    pics: std::collections::HashMap<u64, Picture>,
    frame: u64,
}

enum Back {
    Gl(Box<gl::Gl>),
    Gpu(Box<gpu::Gpu>),
}

struct Picture {
    w: u32,
    h: u32,
    /// The frame it was last drawn in, and when.
    used: u64,
    seen: std::time::Instant,
}

/// A run of quads drawn alike: the first, the end, the clip in whole pixels x0,y0,x1,y1 (none: the
/// whole frame) and the picture's key.
type Run = (usize, usize, Option<[i32; 4]>, Option<u64>);

/// A frame for a backend to draw: the quads' vertices, in runs, and the atlas with the rows that
/// changed.
struct Frame<'a> {
    v: &'a [f32],
    quads: usize,
    size: (u32, u32),
    runs: Vec<Run>,
    atlas: &'a [u8],
    dirty: Option<(usize, usize)>,
}

/// The index buffer for `quads` quads or more (two triangles each), in powers of two.
fn indices(quads: usize) -> Vec<u32> {
    let n = quads.next_power_of_two().max(1024);
    let mut idx: Vec<u32> = Vec::with_capacity(n * 6);
    for q in 0..n as u32 {
        let b = q * 4;
        idx.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
    }
    idx
}

/// What draws this window, as Settings says it ("Vulkan", or "OpenGL" and why), once known.
static NOW: OnceLock<String> = OnceLock::new();

pub fn now() -> Option<&'static str> {
    NOW.get().map(String::as_str)
}

/// A GPU device for the Vulkan backend, or why there isn't one.
pub fn gpu_device() -> Result<sdl3::gpu::Device, String> {
    gpu::device()
}

/// Pictures kept on the GPU past this are let go, least recently drawn first (down to 3/4 of it).
const PICS_BUDGET: u64 = 128 << 20;
/// A picture not drawn for this long is let go anyway (made again if it's scrolled back to).
const PICS_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

impl Renderer {
    fn with(back: Back, now: String) -> Renderer {
        let _ = NOW.set(now);
        Renderer { back, v: Vec::new(), size: (1, 1), cuts: Vec::new(), clip_now: None, pics: std::collections::HashMap::new(), frame: 0 }
    }

    /// Drawing with OpenGL (its context current on this thread); `why`: why not Vulkan.
    pub fn opengl(gl: glow::Context, why: Option<&str>) -> Renderer {
        let now = match why {
            Some(w) => format!("OpenGL ({w})"),
            None => "OpenGL".to_string(),
        };
        Renderer::with(Back::Gl(Box::new(gl::Gl::new(gl))), now)
    }

    /// Drawing with Vulkan into `window` (None: offscreen, for snapshots).
    pub fn vulkan(dev: sdl3::gpu::Device, window: Option<&sdl3::video::Window>) -> Result<Renderer, String> {
        Ok(Renderer::with(Back::Gpu(Box::new(gpu::Gpu::new(dev, window)?)), "Vulkan".to_string()))
    }

    /// Show the frame drawn (OpenGL swaps; Vulkan's shows by itself once the GPU is done).
    pub fn present(&self, window: &sdl3::video::Window) {
        if let Back::Gl(_) = self.back {
            window.gl_swap_window();
        }
    }

    pub fn begin(&mut self, w: u32, h: u32) {
        self.v.clear();
        self.cuts.clear();
        self.clip_now = None;
        self.size = (w.max(1), h.max(1));
        self.frame += 1;
        self.trim_pics();
    }

    /// Clip what's drawn from now on to (x0, y0, x1, y1); None: no clipping.
    pub fn clip(&mut self, r: Option<[f32; 4]>) {
        self.clip_now = r;
        self.cut(None);
    }

    /// From the next quad on: the clip as it is now, and `pic` bound.
    fn cut(&mut self, pic: Option<u64>) {
        let at = self.v.len() / (VF * 4);
        if let Some(last) = self.cuts.last_mut()
            && last.0 == at
        {
            *last = (at, self.clip_now, pic);
            return;
        }
        self.cuts.push((at, self.clip_now, pic));
    }

    /// The size of the picture uploaded as `key`, if it is (and it's kept a while longer).
    pub fn pic_size(&mut self, key: u64) -> Option<(u32, u32)> {
        let p = self.pics.get_mut(&key)?;
        (p.used, p.seen) = (self.frame, std::time::Instant::now());
        Some((p.w, p.h))
    }

    /// Upload a picture (premultiplied RGBA, `w`×`h`) as `key`.
    pub fn add_pic(&mut self, key: u64, w: u32, h: u32, px: &[u8]) {
        if px.len() != (w as usize) * (h as usize) * 4 || w == 0 || h == 0 {
            return;
        }
        let made = match &mut self.back {
            Back::Gl(g) => g.add_pic(key, w, h, px),
            Back::Gpu(g) => g.add_pic(key, w, h, px),
        };
        if made {
            self.pics.insert(key, Picture { w, h, used: self.frame, seen: std::time::Instant::now() });
        }
    }

    /// Draw the picture uploaded as `key` into (x0, y0)–(x1, y1), its corners rounded by `radius`.
    pub fn pic(&mut self, key: u64, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let Some(p) = self.pics.get_mut(&key) else { return };
        (p.used, p.seen) = (self.frame, std::time::Instant::now());
        self.cut(Some(key));
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let radius = radius.min(hw).min(hh).max(0.0);
        let (cx, cy) = (x0 + hw, y0 + hh);
        for (x, y, u, v) in [(x0, y0, 0.0, 0.0), (x1, y0, 1.0, 0.0), (x1, y1, 1.0, 1.0), (x0, y1, 0.0, 1.0)] {
            self.v.extend_from_slice(&[x, y, u, v, 1.0, 1.0, 1.0, 1.0, x - cx, y - cy, hw, hh, radius, -1.0]);
        }
        self.cut(None);
    }

    /// Let go of pictures not drawn for a while, and over budget of those drawn least recently
    /// (never this frame's or the last's).
    fn trim_pics(&mut self) {
        let size = |p: &Picture| p.w as u64 * p.h as u64 * 4;
        let mut total: u64 = self.pics.values().map(size).sum();
        let stale = |p: &Picture| p.seen.elapsed() > PICS_KEEP;
        if total <= PICS_BUDGET && !self.pics.values().any(stale) {
            return;
        }
        let mut old: Vec<(u64, u64)> = self.pics.iter().filter(|(_, p)| p.used + 1 < self.frame).map(|(k, p)| (p.used, *k)).collect();
        old.sort_unstable();
        for (_, k) in old {
            if total <= PICS_BUDGET / 4 * 3 && !self.pics.get(&k).is_some_and(stale) {
                continue;
            }
            if let Some(p) = self.pics.remove(&k) {
                total -= size(&p);
                match &mut self.back {
                    Back::Gl(g) => g.drop_pic(k),
                    Back::Gpu(g) => g.drop_pic(k),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // the GPU's vertex, spelled out; a struct would only wrap it
    fn quad(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4], c: [f32; 4], shape: Option<f32>) {
        self.quad_lr(x0, y0, x1, y1, uv, [c, c], shape);
    }

    /// A quad shaded from its left edge's colour to its right's (the GPU blends between them).
    #[allow(clippy::too_many_arguments)]
    fn quad_lr(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4], [l, r]: [[f32; 4]; 2], shape: Option<f32>) {
        let pre = |c: [f32; 4]| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let (l, r) = (pre(l), pre(r));
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let (radius, kind) = match shape {
            Some(r) => (r.min(hw).min(hh).max(0.0), 1.0),
            None => (0.0, 0.0),
        };
        for (x, y, u, v, p) in [(x0, y0, uv[0], uv[1], l), (x1, y0, uv[2], uv[1], r), (x1, y1, uv[2], uv[3], r), (x0, y1, uv[0], uv[3], l)] {
            let local = [x - (x0 + hw), y - (y0 + hh)];
            self.v.extend_from_slice(&[x, y, u, v, p[0], p[1], p[2], p[3], local[0], local[1], hw, hh, radius, kind]);
        }
    }

    /// A solid rectangle.
    pub fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4]) {
        let w = WHITE_UV;
        self.quad(x0, y0, x1, y1, [w[0], w[1], w[0], w[1]], c, None);
    }

    /// A rounded box (antialiased edge).
    pub fn rounded(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, c: [f32; 4]) {
        self.rounded_kind(x0, y0, x1, y1, radius, c, 1.0);
    }

    /// A box with only its top corners rounded.
    pub fn rounded_top(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, c: [f32; 4]) {
        self.rounded_kind(x0, y0, x1, y1, radius, c, 2.0);
    }

    /// A box with only its bottom corners rounded.
    pub fn rounded_bottom(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, c: [f32; 4]) {
        self.rounded_kind(x0, y0, x1, y1, radius, c, 3.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn rounded_kind(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, c: [f32; 4], kind: f32) {
        // A pixel of margin so the antialiased edge isn't clipped by the quad.
        let w = WHITE_UV;
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let radius = radius.min(hw).min(hh).max(0.0);
        let p = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let (cx, cy) = (x0 + hw, y0 + hh);
        let (ex0, ey0, ex1, ey1) = (x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0);
        for (x, y) in [(ex0, ey0), (ex1, ey0), (ex1, ey1), (ex0, ey1)] {
            self.v.extend_from_slice(&[x, y, w[0], w[1], p[0], p[1], p[2], p[3], x - cx, y - cy, hw, hh, radius, kind]);
        }
    }

    /// A rounded box turned `angle` radians about its middle (cx, cy), `hw` by `hh` from it;
    /// `kind` as rounded_kind's (1 filled, 4 + w an outline w pixels wide).
    #[allow(clippy::too_many_arguments)]
    fn rounded_turned(&mut self, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32, angle: f32, c: [f32; 4], kind: f32) {
        let w = WHITE_UV;
        let radius = radius.min(hw).min(hh).max(0.0);
        let p = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let (sin, cos) = angle.sin_cos();
        // The corners turn; the shape's own coordinates (what the shader measures) don't. A pixel
        // of margin for the antialiased edge, as rounded_kind.
        for (lx, ly) in [(-hw - 1.0, -hh - 1.0), (hw + 1.0, -hh - 1.0), (hw + 1.0, hh + 1.0), (-hw - 1.0, hh + 1.0)] {
            let (x, y) = (cx + lx * cos - ly * sin, cy + lx * sin + ly * cos);
            self.v.extend_from_slice(&[x, y, w[0], w[1], p[0], p[1], p[2], p[3], lx, ly, hw, hh, radius, kind]);
        }
    }

    /// A drawn spinner around (cx, cy), `r` pixels from its middle to its edge, in `rgb`.
    fn spinner(&mut self, s: &crate::grid::Spinner, cx: f32, cy: f32, r: f32, rgb: [f32; 4]) {
        use crate::grid::Spin;
        use std::f32::consts::{PI, TAU};
        let c = |a: f32| [rgb[0], rgb[1], rgb[2], a.clamp(0.0, 1.0)];
        let t = s.t;
        let ease = |x: f32| 0.5 - 0.5 * (x * PI).cos();
        match s.kind {
            Spin::Pulse => {
                // Every 1.6 s the dot swells and settles; rings leave it, growing and fading.
                let p = (t / 1.6).fract();
                let swell = (p * PI).sin().powi(2);
                self.circle(cx, cy, r * (0.34 + 0.12 * swell), c(0.7 + 0.3 * swell));
                for k in 0..2 {
                    let q = (p + k as f32 * 0.5).fract();
                    let grow = 1.0 - (1.0 - q).powi(2);
                    self.ring(cx, cy, r * (0.38 + 0.62 * grow), (r * 0.12).max(1.0), c(0.6 * (1.0 - q).powf(1.6)));
                }
            }
            Spin::Petals => {
                // Six petals, each blooming a moment after the last, the flower slowly turning.
                for i in 0..6 {
                    let a = t * 0.8 + i as f32 * TAU / 6.0;
                    let bloom = 0.5 + 0.5 * (t * TAU / 1.4 - i as f32 * TAU / 6.0).sin();
                    let (inner, len, half) = (r * 0.16, r * (0.36 + 0.48 * bloom), r * 0.14);
                    let d = inner + len / 2.0;
                    self.rounded_turned(cx + a.cos() * d, cy + a.sin() * d, len / 2.0, half, half, a, c(0.4 + 0.6 * bloom), 1.0);
                }
            }
            Spin::Orbit => {
                // Two comets round a faint track, tails fading behind them.
                let track = r * 0.68;
                self.ring(cx, cy, track, (r * 0.07).max(0.8), c(0.16));
                for k in 0..2 {
                    let head = t * TAU / 1.2 + k as f32 * PI;
                    for j in 0..7 {
                        let (a, f) = (head - j as f32 * 0.24, 1.0 - j as f32 / 7.0);
                        self.circle(cx + a.cos() * track, cy + a.sin() * track, r * (0.08 + 0.16 * f), c(f * f));
                    }
                }
            }
            Spin::Morph => {
                // A quarter turn every 1.2 s, easing in and out, its corners melting round and
                // back; inside, a smaller square turning the other way, the other way round.
                let q = t / 1.2;
                let a = (q.floor() + ease(q.fract())) * PI / 2.0;
                let round = ease((t / 2.4).fract() * 2.0);
                let h = r * 0.66;
                self.rounded_turned(cx, cy, h, h, h * (0.2 + 0.8 * round), a, c(0.9), 4.0 + (r * 0.13).max(1.0));
                let h2 = r * 0.28;
                self.rounded_turned(cx, cy, h2, h2, h2 * (1.0 - 0.8 * round), -a * 1.5, c(0.85), 1.0);
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: [f32; 4]) {
        self.rounded(cx - r, cy - r, cx + r, cy + r, r, c);
    }

    /// A circle's outline, `width` pixels wide.
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, c: [f32; 4]) {
        self.rounded_kind(cx - r, cy - r, cx + r, cy + r, r, c, 4.0 + width.max(0.5));
    }

    /// A glyph whose cell (or pen position, for UI text) is at (x, y).
    pub fn glyph(&mut self, x: f32, y: f32, g: &Glyph, c: [f32; 4]) {
        self.glyph_shaded(x, y, g, |_| c);
    }

    /// A glyph coloured by `c` at each pixel column (x), blended across it.
    fn glyph_shaded(&mut self, x: f32, y: f32, g: &Glyph, c: impl Fn(f32) -> [f32; 4]) {
        let [tx, ty, tw, th] = g.tex.map(|v| v as f32);
        let a = ATLAS as f32;
        let (gx, gy) = (x + g.off[0], y + g.off[1]);
        self.quad_lr(gx, gy, gx + tw, gy + th, [tx / a, ty / a, (tx + tw) / a, (ty + th) / a], [c(gx), c(gx + tw)], None);
    }

    /// The grid at (x0, y0): backgrounds, then characters.
    pub fn grid(&mut self, grid: &Grid, fonts: &mut Fonts, x0: f32, y0: f32, theme: &Theme) {
        let (rows, cols) = grid.dim();
        let (cw, ch) = (fonts.m.cw as f32, fonts.m.ch as f32);
        // Panels first, under everything: a soft shadow, the border, the fill.
        let px = (ch / 19.0).max(1.0);
        for p in grid.panels() {
            let (ax, ay) = ((x0 + p.x0 * cw).round(), (y0 + p.y0 * ch).round());
            let (bx, by) = ((x0 + p.x1 * cw).round(), (y0 + p.y1 * ch).round());
            if bx <= ax || by <= ay {
                continue;
            }
            let rad = (p.radius * ch).min((by - ay) / 2.0).max(0.0);
            let fill = theme.map.bg(p.fill);
            if p.shadow {
                for i in 1..=5 {
                    let o = i as f32 * 2.0 * px;
                    self.rounded(ax - o * 0.6, ay - o * 0.2, bx + o * 0.6, by + o, rad + o, [0.0, 0.0, 0.0, 0.055]);
                }
            }
            match p.border {
                Some(b) => {
                    self.rounded(ax, ay, bx, by, rad, rgba(theme.map.bg(b), 1.0));
                    self.rounded(ax + px, ay + px, bx - px, by - px, (rad - px).max(0.0), rgba(fill, 1.0));
                }
                None => self.rounded(ax, ay, bx, by, rad, rgba(fill, 1.0)),
            }
        }
        for r in 0..rows {
            let y = y0 + r as f32 * ch;
            let mut c = 0;
            while c < cols {
                let Some(bg) = grid.cell(r, c).bg else {
                    c += 1;
                    continue;
                };
                let start = c;
                while c < cols && grid.cell(r, c).bg == Some(bg) {
                    c += 1;
                }
                self.rect(x0 + start as f32 * cw, y, x0 + c as f32 * cw, y + ch, rgba(theme.map.bg(bg), 1.0));
            }
        }
        for r in 0..rows {
            let y = y0 + r as f32 * ch + (grid.nudged(r) * ch).round();
            for c in 0..cols {
                let cell = grid.cell(r, c);
                if cell.wide == 1 || cell.ch == ' ' {
                    continue;
                }
                let cells = if cell.wide == 2 { 2 } else { 1 };
                let fg = rgba(theme.map.fg(cell.fg.unwrap_or(theme.fg)), 1.0 - cell.fade as f32 / 255.0);
                if let Some(g) = fonts.glyph(cell.ch, cell.styles & (crate::grid::BOLD | crate::grid::ITALIC), cells) {
                    match grid.sheens().iter().find(|s| s.y == r && (s.x0..s.x1).contains(&c)) {
                        // Its colours mapped once each, blended after (the theme sees three). A lit
                        // letter rises (by whole pixels: it stays sharp).
                        Some(s) => {
                            let [lo, mid, hi] = s.ramp.map(|c| rgba(theme.map.fg(c), fg[3]));
                            let mix = |a: [f32; 4], b: [f32; 4], t: f32| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
                            let lift = (s.lift * ch * s.lit(c as f32 + cells as f32 / 2.0)).round();
                            self.glyph_shaded(x0 + c as f32 * cw, y - lift, &g, |px| {
                                let t = s.lit((px - x0) / cw);
                                if t < 0.5 { mix(lo, mid, t * 2.0) } else { mix(mid, hi, t * 2.0 - 1.0) }
                            });
                        }
                        None => self.glyph(x0 + c as f32 * cw, y, &g, fg),
                    }
                }
                if cell.styles & crate::grid::UNDERLINE != 0 {
                    let (x, t) = (x0 + c as f32 * cw, (ch * 0.06).max(1.0).round());
                    let uy = (y + ch * 0.86).round();
                    self.rect(x, uy, x + cw * cells as f32, uy + t, fg);
                }
            }
        }
        // Spinners drawn as shapes: centred where a character in their cell would be (lined up with
        // the bullets above), short of the words two cells along.
        for s in grid.spinners() {
            let (cx, cy) = (x0 + (s.x as f32 + 0.5) * cw, y0 + s.y as f32 * ch + ch / 2.0 + (grid.nudged(s.y) * ch).round());
            self.spinner(s, cx, cy, (s.size * ch).min(1.5 * cw - 2.5), rgba(theme.map.fg(s.colour), 1.0));
        }
    }

    /// UI text at `points` with its baseline at `y`; returns its width.
    #[allow(clippy::too_many_arguments)]
    pub fn text_at(&mut self, fonts: &mut Fonts, x: f32, y: f32, s: &str, points: f32, bold: bool, c: [f32; 4]) -> f32 {
        let mut pen = x;
        for ch in s.chars() {
            let (g, adv) = fonts.ui_glyph_at(ch, points, bold);
            if let Some(g) = g {
                self.glyph(pen.round(), y.round(), &g, c);
            }
            pen += adv;
        }
        pen - x
    }

    /// UI text (proportional, the desktop's sans) with its baseline at `y`; returns its width.
    pub fn text(&mut self, fonts: &mut Fonts, x: f32, y: f32, s: &str, bold: bool, c: [f32; 4]) -> f32 {
        let mut pen = x;
        for ch in s.chars() {
            let (g, adv) = fonts.ui_glyph(ch, bold);
            if let Some(g) = g {
                self.glyph(pen.round(), y, &g, c);
            }
            pen += adv;
        }
        pen - x
    }

    /// Upload what changed in the atlas and draw the frame, cleared to transparent.
    pub fn end(&mut self, fonts: &mut Fonts) {
        let quads = self.v.len() / (VF * 4);
        let (w, h) = self.size;
        let mut cuts: Vec<(usize, Option<[f32; 4]>, Option<u64>)> = vec![(0, None, None)];
        cuts.extend(self.cuts.iter().copied());
        let mut runs = Vec::with_capacity(cuts.len());
        for (k, &(from, clip, pic)) in cuts.iter().enumerate() {
            let to = cuts.get(k + 1).map_or(quads, |c| c.0).min(quads);
            if to <= from {
                continue;
            }
            // Whole pixels, covering the clip.
            let clip = clip.map(|[x0, y0, x1, y1]| {
                let (x0, y0) = (x0.floor().max(0.0) as i32, y0.floor().max(0.0) as i32);
                [x0, y0, (x1.ceil() as i32).max(x0), (y1.ceil() as i32).max(y0)]
            });
            runs.push((from, to, clip, pic));
        }
        let f = Frame { v: &self.v, quads, size: (w, h), runs, atlas: &fonts.pixels, dirty: fonts.dirty.take() };
        match &mut self.back {
            Back::Gl(g) => g.draw(&f),
            Back::Gpu(g) => g.draw(&f),
        }
    }

    /// The last frame's pixels, RGBA top row first (for --snapshot).
    pub fn read_pixels(&self) -> (u32, u32, Vec<u8>) {
        let (w, h) = self.size;
        let px = match &self.back {
            Back::Gl(g) => g.read_pixels((w, h)),
            Back::Gpu(g) => g.read_pixels().unwrap_or_else(|| vec![0; (w * h * 4) as usize]),
        };
        (w, h, px)
    }

    /// Render offscreen at `w`×`h` from now on (headless snapshots).
    pub fn offscreen(&mut self, w: u32, h: u32) {
        match &mut self.back {
            Back::Gl(g) => g.offscreen(w, h),
            Back::Gpu(g) => g.offscreen(w, h),
        }
    }
}

#[cfg(test)]
mod tests {
    /// From `void main()` on, without comments, in one line of single spaces.
    fn body(src: &str) -> String {
        let at = src.find("void main()").expect("a main");
        src[at..].lines().map(|l| l.split("//").next().unwrap_or("")).collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn both_backends_draw_with_the_same_shader() {
        let [vs, fs] = super::gl::SHADERS;
        assert_eq!(body(vs), body(include_str!("render/quad.vert")));
        assert_eq!(body(fs), body(include_str!("render/quad.frag")));
    }

    #[test]
    fn the_vulkan_shaders_are_spir_v() {
        for spv in [&include_bytes!("render/quad.vert.spv")[..], &include_bytes!("render/quad.frag.spv")[..]] {
            assert!(spv.len() > 20 && spv.len() % 4 == 0);
            assert_eq!(u32::from_le_bytes(spv[..4].try_into().unwrap()), 0x0723_0203, "SPIR-V's magic number");
        }
    }

    #[test]
    fn indices_make_two_triangles_a_quad() {
        let idx = super::indices(3);
        assert_eq!(idx.len(), 1024 * 6);
        assert_eq!(&idx[6..12], &[4, 5, 6, 4, 6, 7]);
        assert_eq!(super::indices(1500).len(), 2048 * 6);
    }
}
