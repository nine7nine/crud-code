//! The OpenGL renderer: one shader, one atlas texture, one draw call a frame.
//!
//! Everything is a quad: glyphs (alpha from the atlas), solid fills (the atlas' white block) and
//! rounded boxes (a signed distance in the fragment shader: the window's glass, tab pills, the
//! traffic lights). Output is premultiplied, so the window is translucent where its glass is and
//! clear outside its rounded corners. Pictures (pics.rs) are textures of their own: each is drawn
//! in a run of its own, with its texture bound beside the atlas.

use glow::HasContext;

use crate::fonts::{ATLAS, Fonts, Glyph, WHITE_UV};
use crate::grid::Grid;

/// Floats per vertex: position (2), atlas uv (2), premultiplied colour (4), the box's local
/// position (2), half size (2), corner radius (1), kind (1: 0 atlas alpha, 1 rounded box, 2 its top
/// corners only rounded, 3 its bottom ones only, 4 + w an outline w wide, -1 a picture).
const VF: usize = 14;

const VS: &str = r#"#version 330 core
layout(location = 0) in vec2 pos;
layout(location = 1) in vec2 uv;
layout(location = 2) in vec4 col;
layout(location = 3) in vec2 local;
layout(location = 4) in vec2 half_size;
layout(location = 5) in float radius;
layout(location = 6) in float kind;
uniform vec2 screen;
out vec2 v_uv; out vec4 v_col; out vec2 v_local; flat out vec2 v_half; flat out float v_radius; flat out float v_kind;
void main() {
    v_uv = uv; v_col = col; v_local = local; v_half = half_size; v_radius = radius; v_kind = kind;
    gl_Position = vec4(pos.x / screen.x * 2.0 - 1.0, 1.0 - pos.y / screen.y * 2.0, 0.0, 1.0);
}
"#;

const FS: &str = r#"#version 330 core
in vec2 v_uv; in vec4 v_col; in vec2 v_local; flat in vec2 v_half; flat in float v_radius; flat in float v_kind;
uniform sampler2D atlas;
uniform sampler2D pics;
out vec4 frag;
void main() {
    float a;
    if (v_kind < -0.5) {
        // A picture (premultiplied), its corners rounded.
        vec2 q = abs(v_local) - v_half + vec2(v_radius);
        float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - v_radius;
        frag = texture(pics, v_uv) * (v_col.a * clamp(0.5 - d, 0.0, 1.0));
        return;
    }
    if (v_kind < 0.5) {
        a = texture(atlas, v_uv).r;
    } else {
        float r = v_radius;
        if ((v_kind > 1.5 && v_kind < 2.5 && v_local.y > 0.0) || (v_kind > 2.5 && v_kind < 3.5 && v_local.y < 0.0)) r = 0.0;
        vec2 q = abs(v_local) - v_half + vec2(r);
        float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
        a = clamp(0.5 - d, 0.0, 1.0);
        // 4 + w: only the outline, w pixels wide.
        if (v_kind > 3.5) a *= clamp(0.5 + d + (v_kind - 4.0), 0.0, 1.0);
    }
    frag = v_col * a;
}
"#;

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
    gl: glow::Context,
    prog: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    tex: glow::Texture,
    u_screen: Option<glow::UniformLocation>,
    v: Vec<f32>,
    idx_quads: usize,
    size: (u32, u32),
    /// Where clipping or the picture bound changes: (first quad drawn with it, the clip rect
    /// x0,y0,x1,y1 or none, the picture's texture).
    cuts: Vec<(usize, Option<[f32; 4]>, Option<glow::Texture>)>,
    clip_now: Option<[f32; 4]>,
    /// Pictures uploaded, by pics::tex_key.
    pics: std::collections::HashMap<u64, Picture>,
    frame: u64,
}

struct Picture {
    tex: glow::Texture,
    w: u32,
    h: u32,
    /// The frame it was last drawn in, and when.
    used: u64,
    seen: std::time::Instant,
}

/// Pictures kept on the GPU past this are let go, least recently drawn first (down to 3/4 of it).
const PICS_BUDGET: u64 = 128 << 20;
/// A picture not drawn for this long is let go anyway (made again if it's scrolled back to).
const PICS_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

impl Renderer {
    pub fn new(gl: glow::Context) -> Renderer {
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            let prog = link(&gl, VS, FS);
            let vao = gl.create_vertex_array().expect("vao");
            let vbo = gl.create_buffer().expect("vbo");
            let ebo = gl.create_buffer().expect("ebo");
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
            let stride = (VF * 4) as i32;
            let mut off = 0;
            for (loc, n) in [(0u32, 2i32), (1, 2), (2, 4), (3, 2), (4, 2), (5, 1), (6, 1)] {
                gl.enable_vertex_attrib_array(loc);
                gl.vertex_attrib_pointer_f32(loc, n, glow::FLOAT, false, stride, off);
                off += n * 4;
            }
            let tex = gl.create_texture().expect("texture");
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::R8 as i32, ATLAS as i32, ATLAS as i32, 0, glow::RED, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let u_screen = gl.get_uniform_location(prog, "screen");
            gl.use_program(Some(prog));
            gl.uniform_1_i32(gl.get_uniform_location(prog, "atlas").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(prog, "pics").as_ref(), 1);
            Renderer { gl, prog, vao, vbo, ebo, tex, u_screen, v: Vec::new(), idx_quads: 0, size: (1, 1), cuts: Vec::new(), clip_now: None, pics: std::collections::HashMap::new(), frame: 0 }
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
    fn cut(&mut self, pic: Option<glow::Texture>) {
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
        let gl = &self.gl;
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the texture is this renderer's own, and `px` holds w×h RGBA pixels (checked above).
        let tex = unsafe {
            let Ok(tex) = gl.create_texture() else { return };
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(px)));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.active_texture(glow::TEXTURE0);
            tex
        };
        if let Some(old) = self.pics.insert(key, Picture { tex, w, h, used: self.frame, seen: std::time::Instant::now() }) {
            // SAFETY: as above; the texture replaced is this renderer's and no longer drawn.
            unsafe { self.gl.delete_texture(old.tex) };
        }
    }

    /// Draw the picture uploaded as `key` into (x0, y0)–(x1, y1), its corners rounded by `radius`.
    pub fn pic(&mut self, key: u64, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let Some(p) = self.pics.get_mut(&key) else { return };
        (p.used, p.seen) = (self.frame, std::time::Instant::now());
        let tex = p.tex;
        self.cut(Some(tex));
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
                // SAFETY: GL call on the context current on this thread; the texture is ours and no longer drawn.
                unsafe { self.gl.delete_texture(p.tex) };
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // the GPU's vertex, spelled out; a struct would only wrap it
    fn quad(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, uv: [f32; 4], c: [f32; 4], shape: Option<f32>) {
        let p = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
        let (radius, kind) = match shape {
            Some(r) => (r.min(hw).min(hh).max(0.0), 1.0),
            None => (0.0, 0.0),
        };
        for (x, y, u, v) in [(x0, y0, uv[0], uv[1]), (x1, y0, uv[2], uv[1]), (x1, y1, uv[2], uv[3]), (x0, y1, uv[0], uv[3])] {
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

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: [f32; 4]) {
        self.rounded(cx - r, cy - r, cx + r, cy + r, r, c);
    }

    /// A circle's outline, `width` pixels wide.
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, c: [f32; 4]) {
        self.rounded_kind(cx - r, cy - r, cx + r, cy + r, r, c, 4.0 + width.max(0.5));
    }

    /// A glyph whose cell (or pen position, for UI text) is at (x, y).
    pub fn glyph(&mut self, x: f32, y: f32, g: &Glyph, c: [f32; 4]) {
        let [tx, ty, tw, th] = g.tex.map(|v| v as f32);
        let a = ATLAS as f32;
        let (gx, gy) = (x + g.off[0], y + g.off[1]);
        self.quad(gx, gy, gx + tw, gy + th, [tx / a, ty / a, (tx + tw) / a, (ty + th) / a], c, None);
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
            let y = y0 + r as f32 * ch;
            for c in 0..cols {
                let cell = grid.cell(r, c);
                if cell.wide == 1 || cell.ch == ' ' {
                    continue;
                }
                let cells = if cell.wide == 2 { 2 } else { 1 };
                let fg = rgba(theme.map.fg(cell.fg.unwrap_or(theme.fg)), 1.0);
                if let Some(g) = fonts.glyph(cell.ch, cell.styles & (crate::grid::BOLD | crate::grid::ITALIC), cells) {
                    self.glyph(x0 + c as f32 * cw, y, &g, fg);
                }
                if cell.styles & crate::grid::UNDERLINE != 0 {
                    let (x, t) = (x0 + c as f32 * cw, (ch * 0.06).max(1.0).round());
                    let uy = (y + ch * 0.86).round();
                    self.rect(x, uy, x + cw * cells as f32, uy + t, fg);
                }
            }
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
        let gl = &self.gl;
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
            if let Some((y0, y1)) = fonts.dirty.take() {
                let rows = &fonts.pixels[y0 * ATLAS..y1 * ATLAS];
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, y0 as i32, ATLAS as i32, (y1 - y0) as i32, glow::RED, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(rows)));
            }
            let (w, h) = self.size;
            gl.viewport(0, 0, w as i32, h as i32);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(self.prog));
            gl.uniform_2_f32(self.u_screen.as_ref(), w as f32, h as f32);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&self.v), glow::STREAM_DRAW);
            let quads = self.v.len() / (VF * 4);
            if quads > self.idx_quads {
                let n = quads.next_power_of_two().max(1024);
                let mut idx: Vec<u32> = Vec::with_capacity(n * 6);
                for q in 0..n as u32 {
                    let b = q * 4;
                    idx.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
                }
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.ebo));
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytemuck::cast_slice(&idx), glow::STATIC_DRAW);
                self.idx_quads = n;
            }
            // In runs, each with its clip (a scissor box; GL's y runs up) and picture.
            let mut cuts: Vec<(usize, Option<[f32; 4]>, Option<glow::Texture>)> = vec![(0, None, None)];
            cuts.extend(self.cuts.iter().copied());
            for k in 0..cuts.len() {
                let (from, clip, pic) = cuts[k];
                let to = cuts.get(k + 1).map_or(quads, |c| c.0).min(quads);
                if to <= from {
                    continue;
                }
                match clip {
                    Some([x0, y0, x1, y1]) => {
                        gl.enable(glow::SCISSOR_TEST);
                        let (x0, y0) = (x0.floor().max(0.0) as i32, y0.floor().max(0.0) as i32);
                        let (x1, y1) = (x1.ceil() as i32, y1.ceil() as i32);
                        gl.scissor(x0, h as i32 - y1, (x1 - x0).max(0), (y1 - y0).max(0));
                    }
                    None => gl.disable(glow::SCISSOR_TEST),
                }
                if pic.is_some() {
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(glow::TEXTURE_2D, pic);
                    gl.active_texture(glow::TEXTURE0);
                }
                gl.draw_elements(glow::TRIANGLES, ((to - from) * 6) as i32, glow::UNSIGNED_INT, (from * 6 * 4) as i32);
            }
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// The last frame's pixels, RGBA top row first (for --snapshot).
    pub fn read_pixels(&self) -> (u32, u32, Vec<u8>) {
        let (w, h) = self.size;
        let mut px = vec![0u8; (w * h * 4) as usize];
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own. px holds w×h×4 bytes, as RGBA bytes need.
        unsafe {
            self.gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
        }
        let row = (w * 4) as usize;
        let mut flipped = Vec::with_capacity(px.len());
        for y in (0..h as usize).rev() {
            flipped.extend_from_slice(&px[y * row..(y + 1) * row]);
        }
        (w, h, flipped)
    }

    /// Render into an offscreen framebuffer of `w`×`h` from now on (headless snapshots).
    pub fn offscreen(&mut self, w: u32, h: u32) {
        // SAFETY: GL calls on the context that is current on this thread (the main thread); the objects are this renderer's own.
        unsafe {
            let gl = &self.gl;
            let fbo = gl.create_framebuffer().expect("fbo");
            let rb = gl.create_renderbuffer().expect("renderbuffer");
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, w as i32, h as i32);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb));
        }
    }
}

unsafe fn link(gl: &glow::Context, vs: &str, fs: &str) -> glow::Program {
    // SAFETY: the caller's: GL is current on this thread.
    unsafe {
        let prog = gl.create_program().expect("program");
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let s = gl.create_shader(kind).expect("shader");
            gl.shader_source(s, src);
            gl.compile_shader(s);
            assert!(gl.get_shader_compile_status(s), "shader: {}", gl.get_shader_info_log(s));
            gl.attach_shader(prog, s);
            shaders.push(s);
        }
        gl.link_program(prog);
        assert!(gl.get_program_link_status(prog), "link: {}", gl.get_program_info_log(prog));
        for s in shaders {
            gl.detach_shader(prog, s);
            gl.delete_shader(s);
        }
        prog
    }
}
