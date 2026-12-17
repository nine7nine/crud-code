//! The renderer: one shader, one atlas texture, one draw call a frame (in runs, each with its clip
//! and picture).
//!
//! Everything is a quad: glyphs (alpha from the atlas), solid fills (the atlas' white block) and
//! rounded boxes (a signed distance in the fragment shader: the window's glass, tab pills, the
//! traffic lights). Output is premultiplied, so the window is translucent where its glass is and
//! clear outside its rounded corners. Pictures (pics.rs) are textures of their own: each is drawn
//! in a run of its own, with its texture bound beside the atlas.
//!
//! Two backends draw the same quads with the same shader: OpenGL 3.3 (gl.rs), and SDL's GPU API on
//! Vulkan (gpu.rs) when the settings ask for it (`graphics`) and it starts.
//!
//! Each quad goes to the GPU once, as an instance (52 bytes: where, what shape, its colours), not
//! as four vertices: the vertex shader makes its corners. What's built, copied and uploaded each
//! frame is a quarter of what it was.

mod gl;
mod gpu;

use std::sync::OnceLock;

use crate::fonts::{ATLAS, EMOJI_ATLAS, Fonts, Glyph, WHITE_UV};

/// The colour emoji atlas's key among the pictures: bound in every run that has no picture of
/// its own, so emoji draw in the same runs as text.
pub(crate) const EMOJI: u64 = u64::MAX - 0x00e0_0315;
use crate::grid::Grid;

/// Words per quad (an instance), in this order: its middle (2 floats), how far its corners are
/// from it (2), the shape's half size (2: the corners may be a pixel further, for an antialiased
/// edge), corner radius, kind (0 atlas alpha, 1 rounded box, 2 its top corners only rounded, 3 its
/// bottom ones only, 4 + w an outline w wide, -1 a picture), its turn (radians), its atlas or
/// picture uv rectangle (four 16-bit fractions in two words), and its left and right edges'
/// premultiplied colours (8-bit RGBA, a word each).
const QW: usize = 13;

/// Straight-alpha RGBA (0..1) from 0xRRGGBB and an alpha.
pub fn rgba(rgb: u32, a: f32) -> [f32; 4] {
    [((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, a]
}

pub struct Theme {
    /// Default foreground (cells with no colour of their own).
    pub fg: u32,
    /// The conversation's colours for the window's theme.
    pub map: crate::theme::ColourMap,
    /// Which theme this is (see [`generation`]): rows drawn in another aren't reused.
    pub generation: u64,
}

/// A number never handed out before (for what a cached quad depends on: the atlas, the theme).
pub fn generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A grid row drawn before: its cells, and its quads (backgrounds, then characters) as if the row
/// were at (0, 0), so it's copied into place rather than drawn again where it's the same (most of
/// the screen, frame after frame, scrolled or not).
struct Row {
    cells: Vec<crate::grid::Cell>,
    bg: Vec<u32>,
    fg: Vec<u32>,
    /// The frame it was last drawn in.
    used: u64,
}

pub struct Renderer {
    back: Back,
    /// The frame's quads, QW words each.
    v: Vec<u32>,
    size: (u32, u32),
    /// Where clipping or the picture bound changes: (first quad drawn with it, the clip rect
    /// x0,y0,x1,y1 or none, the picture's key).
    cuts: Vec<(usize, Option<[f32; 4]>, Option<u64>)>,
    clip_now: Option<[f32; 4]>,
    /// Pictures uploaded, by pics::tex_key.
    pics: std::collections::HashMap<u64, Picture>,
    frame: u64,
    /// Grid rows drawn before, by a hash of their cells; and what they were drawn for (the
    /// atlas's and the theme's generations, the cell's size).
    rows: std::collections::HashMap<u64, Row, std::hash::BuildHasherDefault<crate::fonts::Quick>>,
    rows_for: (u64, u64, u32, u32),
    /// The GPU has the emoji atlas as it is (it's uploaded again when it changes, or after a
    /// reset).
    emoji_up: bool,
}

enum Back {
    Gl(Box<gl::Gl>),
    Gpu(Box<gpu::Gpu>),
    /// Between a lost Vulkan device and the next (nothing drawn).
    Lost,
    /// None: tests looking at the quads a frame makes.
    #[cfg(test)]
    Quads,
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

/// Pixels between a spinner and the words after it.
const SPIN_GAP: f32 = 2.5;

/// How far a spinner's shape goes from its middle across, as a share of its size: its solid part
/// (a pulse's rings grow on past its dot, fading). What lines it up with the bullets.
fn reach(kind: crate::grid::Spin) -> f32 {
    use crate::grid::Spin;
    match kind {
        Spin::Pulse => 0.5,
        Spin::Infinity | Spin::Petals => 1.0,
        Spin::Atom => 1.02,
        Spin::Orbit => 0.7,
        Spin::Morph => 0.79,
        Spin::Prism => 0.75,
    }
}

/// The distance from (x, y) to the segment a–b, and how far along it (0‥1) the nearest point is.
fn to_segment(a: (f32, f32), b: (f32, f32), x: f32, y: f32) -> (f32, f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let along = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    ((x - a.0 - dx * along).hypot(y - a.1 - dy * along), along)
}

/// The distance from (x, y) to a line through `points`, `half` wide each side at the first of
/// them and thinning to nothing at the last (`taper`), or the same width all along.
fn to_line(points: &[(f32, f32)], x: f32, y: f32, half: f32, taper: bool) -> f32 {
    let n = points.len().saturating_sub(1).max(1) as f32;
    points
        .windows(2)
        .enumerate()
        .map(|(i, s)| {
            let (d, along) = to_segment(s[0], s[1], x, y);
            d - if taper { half * (1.0 - (i as f32 + along) / n) } else { half }
        })
        .fold(f32::MAX, f32::min)
}

/// The signed distance from (x, y) to an equilateral triangle centred on (0, 0), pointing up when
/// `turn` is 0 (radians, clockwise), `reach` from its middle to its corners, its corners rounded
/// `round` of the way to a circle (0‥1).
fn rounded_triangle(x: f32, y: f32, turn: f32, reach: f32, round: f32) -> f32 {
    let k = 3f32.sqrt();
    let (s, c) = turn.sin_cos();
    // Turned back, and up being up.
    let (px, py) = (x * c + y * s, -(-x * s + y * c));
    // Rounding shrinks the corners in by `rho` and grows it back out by as much (its inner
    // circle, the middle of its sides, stays put).
    let inner = reach / 2.0;
    let rho = inner * round.clamp(0.0, 0.95);
    let half = ((inner - rho) * k).max(1e-3);
    let mut px = px.abs() - half;
    let mut py = py + half / k;
    if px + k * py > 0.0 {
        (px, py) = ((px - k * py) / 2.0, (-k * px - py) / 2.0);
    }
    px -= px.clamp(-2.0 * half, 0.0);
    -(px * px + py * py).sqrt() * py.signum() - rho
}

/// A quad's words (see [`QW`]): floats by their bits, the uv rectangle as 16-bit fractions two to
/// a word, colours as 8-bit RGBA, in memory's order (what the backends read them as).
#[allow(clippy::too_many_arguments)]
fn quad_words(mid: [f32; 2], reach: [f32; 2], half: [f32; 2], radius: f32, kind: f32, angle: f32, uv: [f32; 4], [l, r]: [[f32; 4]; 2]) -> [u32; QW] {
    // Rounded by adding a half and cutting (`as` also clamps to the type's range, and takes NaN to
    // 0): f32::round is a call into the runtime on the base x86-64, and this is done for thousands
    // of quads a frame.
    let frac = |v: f32| (v * 65535.0 + 0.5) as u16;
    let pair = |a: f32, b: f32| {
        let ([a0, a1], [b0, b1]) = (frac(a).to_ne_bytes(), frac(b).to_ne_bytes());
        u32::from_ne_bytes([a0, a1, b0, b1])
    };
    let byte = |v: f32| (v * 255.0 + 0.5) as u8;
    let colour = |c: [f32; 4]| u32::from_ne_bytes([byte(c[0]), byte(c[1]), byte(c[2]), byte(c[3])]);
    let f = f32::to_bits;
    [f(mid[0]), f(mid[1]), f(reach[0]), f(reach[1]), f(half[0]), f(half[1]), f(radius), f(kind), f(angle), pair(uv[0], uv[1]), pair(uv[2], uv[3]), colour(l), colour(r)]
}

/// Quads made as if at (0, 0), moved to (dx, dy), added to `v`.
fn place(v: &mut Vec<u32>, quads: &[u32], dx: f32, dy: f32) {
    v.reserve(quads.len());
    for q in quads.as_chunks::<QW>().0 {
        let mut q = *q;
        q[0] = (f32::from_bits(q[0]) + dx).to_bits();
        q[1] = (f32::from_bits(q[1]) + dy).to_bits();
        v.extend_from_slice(&q);
    }
}

/// A key for a row of cells (the cache's; rows are compared whole before one is reused): each
/// cell folded into a word, mixed into one of four lanes (four running at once, not one after
/// another), the lanes mixed at the end.
fn row_key(cells: &[crate::grid::Cell]) -> u64 {
    const K: u64 = 0xf135_7aea_2e62_a9c5;
    let word = |c: &crate::grid::Cell| {
        let a = c.ch as u64 | u64::from(c.styles) << 21 | u64::from(c.wide) << 29 | u64::from(c.fade) << 31;
        a ^ (u64::from(c.fg.bits()) << 32 | u64::from(c.bg.bits())).rotate_left(23)
    };
    let mix = |h: u64, w: u64| (h ^ w).wrapping_mul(K).rotate_left(29);
    let (quads, rest) = cells.as_chunks::<4>();
    let mut h = [cells.len() as u64, 1, 2, 3];
    for q in quads {
        for i in 0..4 {
            h[i] = mix(h[i], word(&q[i]));
        }
    }
    for (i, c) in rest.iter().enumerate() {
        h[i] = mix(h[i], word(c));
    }
    h.into_iter().fold(0, mix)
}

/// A frame for a backend to draw: the quads' vertices, in runs, and the atlas with the rows that
/// changed.
struct Frame<'a> {
    v: &'a [u32],
    size: (u32, u32),
    runs: Vec<Run>,
    atlas: &'a [u8],
    dirty: Option<(usize, usize)>,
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
        Renderer {
            back,
            v: Vec::new(),
            size: (1, 1),
            cuts: Vec::new(),
            clip_now: None,
            pics: std::collections::HashMap::new(),
            frame: 0,
            rows: Default::default(),
            rows_for: (0, 0, 0, 0),
            emoji_up: false,
        }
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

    /// Whether the GPU was reset under it (its Vulkan device lost): `recover` makes it again.
    pub fn lost(&self) -> bool {
        matches!(&self.back, Back::Lost) || matches!(&self.back, Back::Gpu(g) if g.lost)
    }

    /// After the GPU was reset: a new Vulkan device for `window` (None: offscreen, for snapshots),
    /// everything on it uploaded again as it's drawn. Err: not yet (tried again later).
    pub fn recover(&mut self, window: Option<&sdl3::video::Window>) -> Result<(), String> {
        // The old device goes first: it has the window.
        if matches!(self.back, Back::Gpu(_)) {
            self.back = Back::Lost;
            self.pics.clear();
            self.emoji_up = false;
        }
        self.back = Back::Gpu(Box::new(gpu::Gpu::new(gpu::device()?, window)?));
        Ok(())
    }

    /// CRUD_LOSE_GPU=<frame>: as if the GPU were reset after that frame (to try `recover`).
    fn lose_for_testing(&mut self) {
        static AT: OnceLock<Option<u64>> = OnceLock::new();
        if *AT.get_or_init(|| std::env::var("CRUD_LOSE_GPU").ok().and_then(|v| v.parse().ok())) == Some(self.frame)
            && let Back::Gpu(g) = &mut self.back
        {
            eprintln!("crud-code: CRUD_LOSE_GPU: the GPU is lost after frame {}", self.frame);
            g.lost = true;
        }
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
        let at = self.v.len() / QW;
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
            Back::Lost => false,
            #[cfg(test)]
            Back::Quads => false,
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
        self.push([x0 + hw, y0 + hh], [hw, hh], [hw, hh], radius, -1.0, 0.0, [0.0, 0.0, 1.0, 1.0], [[1.0; 4]; 2]);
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
                    Back::Lost => {}
                    #[cfg(test)]
                    Back::Quads => {}
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // the GPU's vertex, spelled out; a struct would only wrap it
    fn quad(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4], c: [f32; 4], shape: Option<f32>) {
        self.quad_lr(x0, y0, x1, y1, uv, [c, c], shape);
    }

    /// One quad, as the GPU takes it (see [`QW`]); colours premultiplied.
    #[allow(clippy::too_many_arguments)]
    fn push(&mut self, mid: [f32; 2], reach: [f32; 2], half: [f32; 2], radius: f32, kind: f32, angle: f32, uv: [f32; 4], lr: [[f32; 4]; 2]) {
        self.v.extend_from_slice(&quad_words(mid, reach, half, radius, kind, angle, uv, lr));
    }

    /// A quad shaded from its left edge's colour to its right's (the GPU blends between them).
    #[allow(clippy::too_many_arguments)]
    fn quad_lr(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4], [l, r]: [[f32; 4]; 2], shape: Option<f32>) {
        let pre = |c: [f32; 4]| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let (radius, kind) = match shape {
            Some(r) => (r.min(hw).min(hh).max(0.0), 1.0),
            None => (0.0, 0.0),
        };
        self.push([x0 + hw, y0 + hh], [hw, hh], [hw, hh], radius, kind, 0.0, uv, [pre(l), pre(r)]);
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
        self.push([x0 + hw, y0 + hh], [hw + 1.0, hh + 1.0], [hw, hh], radius, kind, 0.0, [w[0], w[1], w[0], w[1]], [p, p]);
    }

    /// A line from (x0, y0) to (x1, y1), `w` wide, its ends round.
    pub fn segment(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: [f32; 4]) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let half = w / 2.0;
        self.rounded_turned((x0 + x1) / 2.0, (y0 + y1) / 2.0, dx.hypot(dy) / 2.0 + half, half, half, dy.atan2(dx), c, 1.0);
    }

    /// A rounded box turned `angle` radians about its middle (cx, cy), `hw` by `hh` from it;
    /// `kind` as rounded_kind's (1 filled, 4 + w an outline w pixels wide).
    #[allow(clippy::too_many_arguments)]
    fn rounded_turned(&mut self, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32, angle: f32, c: [f32; 4], kind: f32) {
        let w = WHITE_UV;
        let radius = radius.min(hw).min(hh).max(0.0);
        let p = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        // The corners turn (the vertex shader turns them); the shape's own coordinates, what the
        // fragment shader measures, don't. A pixel of margin for the antialiased edge.
        self.push([cx, cy], [hw + 1.0, hh + 1.0], [hw, hh], radius, kind, angle, [w[0], w[1], w[0], w[1]], [p, p]);
    }

    /// A drawn spinner in the bullets' place: the cell at `left` (`cw` wide), its middle at `cy`,
    /// up to `r` pixels from its middle to its edge, in `rgb`. A new word's morphs out of the last
    /// one's: that one shrinking and fading as this one grows in.
    fn spinner(&mut self, s: &crate::grid::Spinner, left: f32, cy: f32, r: f32, cw: f32, rgb: [f32; 4]) {
        match s.prev {
            Some(prev) if s.mix < 1.0 => {
                let e = 1.0 - (1.0 - s.mix.max(0.0)).powi(3);
                let with = |a: f32| [rgb[0], rgb[1], rgb[2], rgb[3] * a];
                self.spin_placed(prev, s.t, left, cy, r, cw, 1.0 - 0.65 * e, with(1.0 - e));
                self.spin_placed(s.kind, s.t, left, cy, r, cw, 0.35 + 0.65 * e, with(e));
            }
            _ => self.spin_placed(s.kind, s.t, left, cy, r, cw, 1.0, rgb),
        }
    }

    /// One spinner, `scale` of its size, lined up with the bullets above it: no wider than the
    /// bullet's cell and the space after it (short of the words two cells along); where its shape
    /// is no wider than a bullet, centred on it, else its left edge on the bullets' (never out past
    /// them, however big it is).
    #[allow(clippy::too_many_arguments)]
    fn spin_placed(&mut self, kind: crate::grid::Spin, t: f32, left: f32, cy: f32, r: f32, cw: f32, scale: f32, rgb: [f32; 4]) {
        let e = reach(kind);
        let r = r.min((cw - SPIN_GAP / 2.0) / e).min(1.5 * cw - SPIN_GAP) * scale;
        self.spin(kind, t, left + (0.5 * cw).max(e * r), cy, r, rgb);
    }

    /// A shape given by its signed distance from (cx, cy) (pixels; less than 0 inside), drawn a pixel
    /// at a time, its edge antialiased: what rounded boxes can't make (a triangle, drops melting
    /// together, an ellipse's line). `reach`: how far from (cx, cy) it can go.
    fn shape(&mut self, cx: f32, cy: f32, reach: f32, c: [f32; 4], sdf: impl Fn(f32, f32) -> f32) {
        let (x0, x1) = ((cx - reach - 1.0).floor() as i32, (cx + reach + 1.0).ceil() as i32);
        let (y0, y1) = ((cy - reach - 1.0).floor() as i32, (cy + reach + 1.0).ceil() as i32);
        for y in y0..y1 {
            // Whole pixels in a row go as one.
            let mut run: Option<i32> = None;
            for x in x0..=x1 {
                let a = if x < x1 { (0.5 - sdf(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy)).clamp(0.0, 1.0) } else { 0.0 };
                if a >= 0.999 {
                    run.get_or_insert(x);
                    continue;
                }
                if let Some(s) = run.take() {
                    self.rect(s as f32, y as f32, x as f32, y as f32 + 1.0, c);
                }
                if a > 0.004 {
                    self.rect(x as f32, y as f32, x as f32 + 1.0, y as f32 + 1.0, [c[0], c[1], c[2], c[3] * a]);
                }
            }
        }
    }

    /// One spinner of `kind`, `t` seconds in; `rgb`'s alpha fades all of it.
    #[allow(clippy::too_many_arguments)]
    fn spin(&mut self, kind: crate::grid::Spin, t: f32, cx: f32, cy: f32, r: f32, rgb: [f32; 4]) {
        use crate::grid::Spin;
        use std::f32::consts::{PI, TAU};
        if rgb[3] <= 0.004 || r < 0.5 {
            return;
        }
        let c = |a: f32| [rgb[0], rgb[1], rgb[2], (a * rgb[3]).clamp(0.0, 1.0)];
        let ease = |x: f32| 0.5 - 0.5 * (x * PI).cos();
        match kind {
            Spin::Infinity => {
                // Two comets round an ∞ (a loop every 2.2 s), mirrored: they cross in its middle
                // together. The ∞ faint under them; their tails, thinning behind, trace it.
                let a = r * 0.86;
                let at = |u: f32| {
                    let (s, co) = u.sin_cos();
                    let k = 1.0 + s * s;
                    (a * co / k, 1.5 * a * s * co / k)
                };
                let track: Vec<(f32, f32)> = (0..=48).map(|i| at(i as f32 * TAU / 48.0)).collect();
                self.shape(cx, cy, r, c(0.3), |x, y| to_line(&track, x, y, (r * 0.05).max(0.5), false));
                let u = t * TAU / 2.2;
                let head = (r * 0.14).max(1.1);
                let tails = [u, u + PI].map(|h| (0..=18).map(|i| at(h - i as f32 * 0.13)).collect::<Vec<_>>());
                self.shape(cx, cy, r, c(0.9), |x, y| tails.iter().map(|p| to_line(p, x, y, head * 0.85, true)).fold(f32::MAX, f32::min));
                for h in [u, u + PI] {
                    let (hx, hy) = at(h);
                    self.circle(cx + hx, cy + hy, head, c(1.0));
                }
            }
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
                // Two drops going round; every 2.4 s they draw in, melt into one (a little fuller)
                // as they change places, and part again.
                let turn = t * TAU / 1.8;
                let near = (0.5 - 0.5 * ((t / 2.4).fract() * TAU).cos()).powi(3);
                let d = r * 0.46 * (1.0 - near);
                let drop = r * (0.22 + 0.06 * near);
                let (ax, ay) = (turn.cos() * d, turn.sin() * d);
                let k = r * 0.34;
                self.shape(cx, cy, r, c(0.95), |x, y| {
                    let d1 = ((x - ax).powi(2) + (y - ay).powi(2)).sqrt() - drop;
                    let d2 = ((x + ax).powi(2) + (y + ay).powi(2)).sqrt() - drop;
                    let h = (0.5 + 0.5 * (d2 - d1) / k).clamp(0.0, 1.0);
                    d2 + (d1 - d2) * h - k * h * (1.0 - h)
                });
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
            Spin::Atom => {
                // Three orbits a third of a turn apart, the lot turning slowly; an electron round
                // each, a third of the way behind the last; the nucleus beating.
                let (a, b) = (r * 0.9, r * 0.32);
                let spin = t * 0.35;
                let line = (r * 0.08).max(0.9);
                let tilts = [spin, spin + TAU / 3.0, spin + 2.0 * TAU / 3.0];
                self.shape(cx, cy, r, c(0.38), |x, y| {
                    let mut best = f32::MAX;
                    for f in tilts {
                        let (s, co) = f.sin_cos();
                        let (qx, qy) = (x * co + y * s, -x * s + y * co);
                        let k0 = ((qx / a).powi(2) + (qy / b).powi(2)).sqrt();
                        let k1 = ((qx / (a * a)).powi(2) + (qy / (b * b)).powi(2)).sqrt().max(1e-6);
                        best = best.min((k0 * (k0 - 1.0) / k1).abs() - line / 2.0);
                    }
                    best
                });
                for (i, f) in tilts.into_iter().enumerate() {
                    let u = t * TAU / 1.1 + i as f32 * TAU / 3.0;
                    let (s, co) = f.sin_cos();
                    let (ex, ey) = (a * u.cos(), b * u.sin());
                    self.circle(cx + ex * co - ey * s, cy + ex * s + ey * co, (r * 0.12).max(1.2), c(1.0));
                }
                let beat = (0.5 - 0.5 * (t * TAU / 1.6).cos()).powi(2);
                self.circle(cx, cy, r * (0.15 + 0.05 * beat), c(0.9));
            }
            Spin::Prism => {
                // A third of a turn every 1.2 s, easing in and out, its corners melting round and
                // back; inside, a smaller one turning the other way, the other way round.
                let q = t / 1.2;
                let a = (q.floor() + ease(q.fract())) * TAU / 3.0;
                let round = ease((t / 2.4).fract() * 2.0);
                let line = (r * 0.13).max(1.0);
                let outer = r * 0.86;
                self.shape(cx, cy, r, c(0.9), |x, y| {
                    let d = rounded_triangle(x, y, a, outer, 0.12 + 0.72 * round);
                    (d + line / 2.0).abs() - line / 2.0
                });
                let inner = r * 0.36;
                self.shape(cx, cy, inner, c(0.85), |x, y| rounded_triangle(x, y, -a * 1.5, inner, 0.84 - 0.72 * round));
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: [f32; 4]) {
        self.rounded(cx - r, cy - r, cx + r, cy + r, r, c);
    }

    /// A rounded box's outline, `width` pixels wide.
    #[allow(clippy::too_many_arguments)]
    pub fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, width: f32, c: [f32; 4]) {
        self.rounded_kind(x0, y0, x1, y1, radius, c, 4.0 + width.max(0.5));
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
        if g.colour {
            // An emoji: its own colours (faded as the text is), from the emoji atlas.
            let (a, (hw, hh)) = (EMOJI_ATLAS as f32, (tw / 2.0, th / 2.0));
            let (gx, gy) = (x + g.off[0], y + g.off[1]);
            let al = c(gx)[3];
            self.push([gx + hw, gy + hh], [hw, hh], [hw, hh], 0.0, -1.0, 0.0, [tx / a, ty / a, (tx + tw) / a, (ty + th) / a], [[al; 4]; 2]);
            return;
        }
        let a = ATLAS as f32;
        let (gx, gy) = (x + g.off[0], y + g.off[1]);
        self.quad_lr(gx, gy, gx + tw, gy + th, [tx / a, ty / a, (tx + tw) / a, (ty + th) / a], [c(gx), c(gx + tw)], None);
    }

    /// The grid at (x0, y0): backgrounds, then characters.
    pub fn grid(&mut self, grid: &Grid, fonts: &mut Fonts, x0: f32, y0: f32, theme: &Theme) {
        let rows = grid.dim().0;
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
        // The rows: all their backgrounds, then their characters (a row's descenders go over the
        // next one's background). A row drawn before, the same, is copied into place: only those
        // that changed, or have a light on them, are drawn again.
        let ctx = (fonts.generation, theme.generation, cw.to_bits(), ch.to_bits());
        if self.rows_for != ctx {
            self.rows.clear();
            self.rows_for = ctx;
        }
        let frame = self.frame;
        // Each row's characters: kept (by key), or drawn just now.
        let mut chars: Vec<Result<u64, Vec<u32>>> = Vec::with_capacity(rows as usize);
        for r in 0..rows {
            let y = y0 + r as f32 * ch;
            let cells = grid.row(r);
            let key = row_key(cells);
            let lit = grid.sheens().iter().any(|s| s.y == r);
            let hit = !lit
                && match self.rows.get_mut(&key) {
                    Some(row) if row.cells == cells => {
                        row.used = frame;
                        true
                    }
                    _ => false,
                };
            if hit {
                place(&mut self.v, &self.rows[&key].bg, x0, y);
                chars.push(Ok(key));
                continue;
            }
            // (Not kept if it's lit, or another row has its key.)
            let keep = !lit && !self.rows.contains_key(&key);
            let (bg, fg) = self.draw_row(grid, r, fonts, theme, cw, ch);
            place(&mut self.v, &bg, x0, y);
            if keep {
                self.rows.insert(key, Row { cells: cells.to_vec(), bg, fg, used: frame });
                chars.push(Ok(key));
            } else {
                chars.push(Err(fg));
            }
        }
        for (r, kept) in (0..rows).zip(chars) {
            let y = y0 + r as f32 * ch + (grid.nudged(r) * ch).round();
            match kept {
                Ok(key) => place(&mut self.v, &self.rows[&key].fg, x0, y),
                Err(fg) => place(&mut self.v, &fg, x0, y),
            }
        }
        // Rows not seen this frame or the last go, once there are more than a few screenfuls.
        if self.rows.len() > rows as usize * 3 + 64 {
            self.rows.retain(|_, row| row.used + 1 >= frame);
        }
        // Spinners drawn as shapes: where the bullets above are, short of the words two cells along.
        for s in grid.spinners() {
            let (left, cy) = (x0 + s.x as f32 * cw, y0 + s.y as f32 * ch + ch / 2.0 + (grid.nudged(s.y) * ch).round());
            self.spinner(s, left, cy, s.size * ch, cw, rgba(theme.map.fg(s.colour), 1.0));
        }
    }

    /// Row `r`'s quads as if it were at (0, 0): its backgrounds, and its characters.
    #[allow(clippy::too_many_arguments)]
    fn draw_row(&mut self, grid: &Grid, r: i32, fonts: &mut Fonts, theme: &Theme, cw: f32, ch: f32) -> (Vec<u32>, Vec<u32>) {
        let cells = grid.row(r);
        let cols = cells.len();
        let start = self.v.len();
        let mut c = 0;
        while c < cols {
            let Some(bg) = cells[c].bg.get() else {
                c += 1;
                continue;
            };
            let from = c;
            while c < cols && cells[c].bg == cells[from].bg {
                c += 1;
            }
            self.rect(from as f32 * cw, 0.0, c as f32 * cw, ch, rgba(theme.map.bg(bg), 1.0));
        }
        let bg = self.v.split_off(start);
        for (c, cell) in cells.iter().enumerate() {
            if cell.wide == 1 || cell.ch == ' ' {
                continue;
            }
            let x = c as f32 * cw;
            let cells = if cell.wide == 2 { 2 } else { 1 };
            let fg = rgba(theme.map.fg(cell.fg.get().unwrap_or(theme.fg)), 1.0 - cell.fade as f32 / 255.0);
            if let Some(g) = fonts.glyph(cell.ch, cell.styles & (crate::grid::BOLD | crate::grid::ITALIC), cells) {
                match grid.sheens().iter().find(|s| s.y == r && (s.x0..s.x1).contains(&(c as i32))) {
                    // Its colours mapped once each, blended after (the theme sees three). A lit
                    // letter rises (by whole pixels: it stays sharp).
                    Some(s) => {
                        let [lo, mid, hi] = s.ramp.map(|c| rgba(theme.map.fg(c), fg[3]));
                        let mix = |a: [f32; 4], b: [f32; 4], t: f32| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
                        let lift = (s.lift * ch * s.lit(c as f32 + cells as f32 / 2.0)).round();
                        self.glyph_shaded(x, -lift, &g, |px| {
                            let t = s.lit(px / cw);
                            if t < 0.5 { mix(lo, mid, t * 2.0) } else { mix(mid, hi, t * 2.0 - 1.0) }
                        });
                    }
                    None => self.glyph(x, 0.0, &g, fg),
                }
            }
            if cell.styles & crate::grid::UNDERLINE != 0 {
                let (t, uy) = ((ch * 0.06).max(1.0).round(), (ch * 0.86).round());
                self.rect(x, uy, x + cw * cells as f32, uy + t, fg);
            }
        }
        let fg = self.v.split_off(start);
        (bg, fg)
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

    /// Upload what changed in the atlas and draw the frame, cleared to transparent.
    pub fn end(&mut self, fonts: &mut Fonts) {
        // A new emoji drawn: the emoji atlas goes up again (whole: it's rare, and small).
        if (fonts.emoji_dirty || !self.emoji_up) && !fonts.emoji.is_empty() {
            let e = EMOJI_ATLAS as u32;
            self.emoji_up = match &mut self.back {
                Back::Gl(g) => g.add_pic(EMOJI, e, e, &fonts.emoji),
                Back::Gpu(g) => g.add_pic(EMOJI, e, e, &fonts.emoji),
                _ => false,
            };
            fonts.emoji_dirty = false;
        }
        let quads = self.v.len() / QW;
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
        let f = Frame { v: &self.v, size: (w, h), runs, atlas: &fonts.pixels, dirty: fonts.dirty.take() };
        match &mut self.back {
            Back::Gl(g) => g.draw(&f),
            Back::Gpu(g) => g.draw(&f),
            Back::Lost => {}
            #[cfg(test)]
            Back::Quads => {}
        }
        self.lose_for_testing();
    }

    /// The last frame's pixels, RGBA top row first (for --snapshot).
    pub fn read_pixels(&self) -> (u32, u32, Vec<u8>) {
        let (w, h) = self.size;
        let px = match &self.back {
            Back::Gl(g) => g.read_pixels((w, h)),
            Back::Gpu(g) => g.read_pixels().unwrap_or_else(|| vec![0; (w * h * 4) as usize]),
            Back::Lost => vec![0; (w * h * 4) as usize],
            #[cfg(test)]
            Back::Quads => vec![0; (w * h * 4) as usize],
        };
        (w, h, px)
    }

    /// Render offscreen at `w`×`h` from now on (headless snapshots).
    pub fn offscreen(&mut self, w: u32, h: u32) {
        match &mut self.back {
            Back::Gl(g) => g.offscreen(w, h),
            Back::Gpu(g) => g.offscreen(w, h),
            Back::Lost => {}
            #[cfg(test)]
            Back::Quads => {}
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
    fn rows_drawn_from_before_are_what_drawing_them_afresh_makes() {
        use crate::grid::{Grid, Light, Sheen};
        use crate::render::{Back, Renderer, Theme};
        use crate::theme::{ColourMap, Content};
        let mut fonts = crate::desk::test_fonts();
        let theme = |content| Theme { fg: 0xd0d0d0, map: ColourMap::new(content), generation: crate::render::generation() };
        let (dark, light) = (theme(Content::Own), theme(Content::Light));
        let lines = ["first line", "  second, indented", "", "fourth with more words", "fifth", "sixth line", "seventh", "eighth"];
        let draw = |g: &mut Grid, from: usize| {
            g.erase();
            for (y, (i, l)) in lines.iter().enumerate().cycle().skip(from).take(6).enumerate() {
                g.set_fg(0x80a0c0 + i as u32);
                g.put_str_yx(y as i32, 1, l);
            }
            g.set_bg(0x202830);
            g.put_str_yx(5, 0, " a bar with a background ");
        };
        let mut kept = Renderer::with(Back::Quads, String::new());
        let mut frame = |g: &Grid, theme: &Theme, fonts: &mut crate::fonts::Fonts, what: &str| {
            let mut fresh = Renderer::with(Back::Quads, String::new());
            for r in [&mut kept, &mut fresh] {
                r.begin(400, 200);
                r.grid(g, fonts, 3.0, 5.5, theme);
            }
            assert_eq!(kept.v, fresh.v, "{what}: the rows kept aren't the rows drawn afresh");
            kept.rows.len()
        };
        let mut g = Grid::new(6, 30);
        draw(&mut g, 0);
        let first = frame(&g, &dark, &mut fonts, "the first frame");
        assert_eq!(frame(&g, &dark, &mut fonts, "the same again"), first, "nothing new kept for the same rows");
        draw(&mut g, 1);
        assert!(frame(&g, &dark, &mut fonts, "scrolled a line") <= first + 2, "scrolled rows are reused");
        g.paint_fg(1, 2, 5, 0xff0000);
        frame(&g, &dark, &mut fonts, "a word recoloured");
        g.fade(2, 3, 128);
        frame(&g, &dark, &mut fonts, "a letter fading in");
        g.nudge(3, 0.25);
        frame(&g, &dark, &mut fonts, "a row nudged");
        g.sheen(Sheen { y: 0, x0: 1, x1: 8, light: Light::Band { at: 3.0, half: 2.0 }, was: None, lift: 0.1, ramp: [0x404040, 0x808080, 0xffffff] });
        frame(&g, &dark, &mut fonts, "a row lit");
        frame(&g, &light, &mut fonts, "another theme");
    }

    #[test]
    fn rows_differing_in_any_cell_or_way_get_their_own_keys() {
        use crate::grid::{Cell, Ink};
        use crate::render::row_key;
        let row: Vec<Cell> = "the quick brown fox jumps".chars().map(|ch| Cell { ch, ..Cell::BLANK }).collect();
        let key = row_key(&row);
        let mut seen = std::collections::HashSet::from([key]);
        for i in 0..row.len() {
            for change in [
                |c: &mut Cell| c.ch = 'Q',
                |c: &mut Cell| c.fg = Ink::rgb(0x112233),
                |c: &mut Cell| c.bg = Ink::rgb(0),
                |c: &mut Cell| c.styles = 1,
                |c: &mut Cell| c.wide = 2,
                |c: &mut Cell| c.fade = 9,
            ] {
                let mut r = row.clone();
                change(&mut r[i]);
                assert!(seen.insert(row_key(&r)), "cell {i}: a changed row has another's key");
            }
        }
        assert_eq!(row_key(&row), key, "the same row, the same key");
        assert_ne!(row_key(&row[..row.len() - 1]), key, "a shorter row, another key");
    }

    #[test]
    fn a_rounded_triangle_is_measured_from_its_edge() {
        use super::rounded_triangle as tri;
        use std::f32::consts::TAU;
        // Sharp: its corners `reach` from the middle (the top one up), its sides half that.
        assert!(tri(0.0, -10.0, 0.0, 10.0, 0.0).abs() < 1e-3);
        assert!((tri(0.0, 0.0, 0.0, 10.0, 0.0) + 5.0).abs() < 1e-3, "inside: as far as its sides");
        assert!((tri(0.0, 5.0, 0.0, 10.0, 0.0)).abs() < 1e-3, "the bottom side");
        assert!(tri(0.0, 10.0, 0.0, 10.0, 0.0) > 4.9, "below it: out");
        // Turned a third, it's itself again; rounded, the sides stay and the corners come in.
        assert!((tri(3.0, -4.0, TAU / 3.0, 10.0, 0.0) - tri(3.0, -4.0, 0.0, 10.0, 0.0)).abs() < 1e-3);
        assert!(tri(0.0, 5.0, 0.0, 10.0, 0.8).abs() < 1e-3);
        assert!(tri(0.0, -9.0, 0.0, 10.0, 0.8) > 1.0, "a rounded corner is in from where it was");
    }

    #[test]
    fn every_spinner_keeps_to_its_place_and_morphs_into_the_next() {
        use crate::grid::{Spin, Spinner};
        use crate::render::{Back, Renderer};
        let kinds = [Spin::Infinity, Spin::Pulse, Spin::Petals, Spin::Orbit, Spin::Morph, Spin::Atom, Spin::Prism];
        let (cx, cy, r) = (40.0, 30.0, 9.0);
        let drawn = |s: Spinner| {
            let mut re = Renderer::with(Back::Quads, String::new());
            re.begin(100, 60);
            re.spinner(&s, cx - 15.0, cy, r, 30.0, [0.5, 0.6, 0.9, 1.0]);
            // Each quad's middle and its reach: (x, y, w, h, alpha).
            re.v.as_chunks::<{ super::QW }>()
                .0
                .iter()
                .map(|q| {
                    let f = |i: usize| f32::from_bits(q[i]);
                    (f(0), f(1), f(2), f(3), q[11].to_ne_bytes()[3])
                })
                .collect::<Vec<_>>()
        };
        for kind in kinds {
            for t in [0.0, 0.37, 1.1, 1.9, 2.6] {
                let quads = drawn(Spinner { y: 0, x: 0, kind, t, colour: 0, size: 0.4, prev: None, mix: 1.0 });
                assert!(!quads.is_empty(), "{kind:?} at {t}");
                for (x, y, w, h, _) in &quads {
                    // (A quad's reach takes a pixel more, for its antialiased edge.)
                    let far = ((x - cx).abs() + w - 1.0).max((y - cy).abs() + h - 1.0);
                    assert!(far <= r + 2.5, "{kind:?} at {t}: a quad reaches {far} from the middle");
                }
            }
        }
        // Mid-morph, both are there, each faded; done, only the new one.
        let half = drawn(Spinner { y: 0, x: 0, kind: Spin::Prism, t: 0.5, colour: 0, size: 0.4, prev: Some(Spin::Atom), mix: 0.4 });
        let new = drawn(Spinner { y: 0, x: 0, kind: Spin::Prism, t: 0.5, colour: 0, size: 0.4, prev: Some(Spin::Atom), mix: 1.0 });
        let old = drawn(Spinner { y: 0, x: 0, kind: Spin::Atom, t: 0.5, colour: 0, size: 0.4, prev: None, mix: 1.0 });
        assert!(half.len() > new.len() && half.iter().all(|q| q.4 < 255), "{} {}", half.len(), new.len());
        assert!(old.iter().any(|q| q.4 == 255) && new.iter().any(|q| q.4 > 200));
    }

    #[test]
    fn a_spinner_lines_up_with_the_bullets_above_it() {
        use crate::grid::{Spin, Spinner};
        use crate::render::{Back, Renderer};
        let kinds = [Spin::Infinity, Spin::Pulse, Spin::Petals, Spin::Orbit, Spin::Morph, Spin::Atom, Spin::Prism];
        // The solid part's left and right (a pulse's fading rings left out), over a few seconds.
        let across = |s: Spinner, left: f32, cw: f32, ch: f32| {
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for i in 0..80 {
                let mut re = Renderer::with(Back::Quads, String::new());
                re.begin(200, 100);
                re.spinner(&Spinner { t: i as f32 * 0.071, ..s }, left, 50.0, s.size * ch, cw, [1.0; 4]);
                for q in re.v.as_chunks::<{ super::QW }>().0 {
                    let f = |i: usize| f32::from_bits(q[i]);
                    if q[11].to_ne_bytes()[3] < 128 {
                        continue;
                    }
                    // (Its own shape's reach, turned: not the quad's antialiasing margin.)
                    let (hw, hh, rad, turn) = (f(4), f(5), f(6), f(8));
                    let reach = (hw - rad).max(0.0) * turn.cos().abs() + (hh - rad).max(0.0) * turn.sin().abs() + rad;
                    (lo, hi) = (lo.min(f(0) - reach), hi.max(f(0) + reach));
                }
            }
            (lo, hi)
        };
        // Cells as the default font's, a bigger one's, a narrow one's; the band of one row, of two.
        for (cw, ch) in [(10.0, 19.0), (12.5, 24.0), (8.0, 19.0)] {
            let left = 20.0;
            for size in [0.44, 0.62] {
                for kind in kinds {
                    for prev in [None, Some(Spin::Atom), Some(Spin::Pulse)] {
                        let s = Spinner { y: 0, x: 0, kind, t: 0.0, colour: 0, size, prev: prev.filter(|&p| p != kind), mix: 0.5 };
                        let (lo, hi) = across(s, left, cw, ch);
                        let at = format!("{kind:?} (from {prev:?}) at {size} of {ch}, {cw} wide");
                        assert!(lo >= left - 0.75, "{at}: out {} past the bullets", left - lo);
                        assert!(hi <= left + 2.0 * cw - super::SPIN_GAP + 0.75, "{at}: {} into the words", hi - (left + 2.0 * cw - super::SPIN_GAP));
                    }
                    let (lo, hi) = across(Spinner { y: 0, x: 0, kind, t: 0.0, colour: 0, size, prev: None, mix: 1.0 }, left, cw, ch);
                    let at = format!("{kind:?} at {size} of {ch}, {cw} wide");
                    if hi - lo <= cw + 0.5 {
                        assert!(((lo + hi) / 2.0 - (left + cw / 2.0)).abs() <= 1.0, "{at}: no bigger than a bullet, on it ({lo}‥{hi})");
                    } else {
                        assert!(lo <= left + 1.5, "{at}: bigger than a bullet, from where the bullets start ({lo}‥{hi})");
                    }
                }
            }
        }
    }

    #[test]
    fn a_quad_is_thirteen_words_the_backends_read_back() {
        let w = super::quad_words([10.5, 20.0], [5.0, 6.0], [4.0, 5.0], 3.0, 1.0, 0.5, [0.25, 0.5, 0.75, 1.0], [[1.0, 0.5, 0.0, 1.0], [0.2, 0.4, 0.6, 0.8]]);
        assert_eq!(w.len(), super::QW);
        let bytes: &[u8] = bytemuck::cast_slice(&w);
        assert_eq!(bytes.len(), 52, "the stride both backends give");
        let float = |at: usize| f32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
        // The offsets gl.rs' ATTRS and gpu.rs' attributes read them at.
        assert_eq!([float(0), float(4), float(8), float(12), float(16), float(20), float(24), float(28), float(32)], [10.5, 20.0, 5.0, 6.0, 4.0, 5.0, 3.0, 1.0, 0.5]);
        let short = |at: usize| u16::from_ne_bytes(bytes[at..at + 2].try_into().unwrap()) as f32 / 65535.0;
        for (k, want) in [0.25, 0.5, 0.75, 1.0].into_iter().enumerate() {
            assert!((short(36 + 2 * k) - want).abs() < 1.0 / 65535.0, "uv {k}");
        }
        assert_eq!(&bytes[44..48], &[255, 128, 0, 255], "left colour, RGBA");
        assert_eq!(&bytes[48..52], &[51, 102, 153, 204], "right colour");
        // An atlas texel's edge comes back within a sixtieth of a texel: nearest sampling picks it.
        let t = 1234.0 / crate::fonts::ATLAS as f32;
        let back = (t * 65535.0).round() / 65535.0;
        assert!(((back - t) * crate::fonts::ATLAS as f32).abs() < 1.0 / 60.0);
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
}
