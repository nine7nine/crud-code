//! Fonts, cell metrics and the glyph atlas.
//!
//! The grid is drawn in one monospace family (default: the desktop's fixed font, Hack 12) in four
//! faces. Characters the family lacks come from fallback fonts found through fontconfig, scaled
//! down if they would spill past their cells. Box-drawing and block characters are drawn by code
//! (sprites.rs) at the exact cell size, as terminals do, so borders and the sprite join seamlessly.
//!
//! Glyphs are rasterised on demand (ab_glyph) into one R8 atlas the renderer samples. The atlas
//! keeps a white block for solid fills, so everything draws with one texture and one shader
//! (CodeName's src/text.rs approach). Emoji come in colour from a colour emoji font's pictures
//! (Noto Color Emoji's PNGs), shrunk to their cells into a small RGBA atlas of their own, made
//! when the first one is drawn; the renderer draws them as it draws pictures.

use ab_glyph::{Font, FontRef, GlyphId, PxScale, point};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, Once, OnceLock};

use crate::grid::{BOLD, ITALIC};
use crate::sprites;

pub const ATLAS: usize = 2048;
/// The colour emoji atlas's side (RGBA): a few hundred emoji at text sizes.
pub const EMOJI_ATLAS: usize = 512;
/// The white block for solid fills sits at the atlas origin.
pub const WHITE_UV: [f32; 2] = [1.5 / ATLAS as f32, 1.5 / ATLAS as f32];
const PAD: usize = 1;

#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    /// Atlas rectangle, in texels (x, y, w, h).
    pub tex: [u16; 4],
    /// Offset of the bitmap's top-left from the cell's top-left, in pixels.
    pub off: [f32; 2],
    /// In the colour emoji atlas (premultiplied RGBA, drawn as it is), not the R8 one.
    pub colour: bool,
}

/// Cell size and baseline in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cw: i32,
    pub ch: i32,
    pub baseline: f32,
}

struct Face {
    font: FontRef<'static>,
    /// The PxScale that gives this font the configured em size.
    scale: f32,
    em: f32,
}

impl Face {
    fn load(path: &str, index: u32, em_px: f32) -> Option<Face> {
        let font = FontRef::try_from_slice_and_index(file(path)?, index).ok()?;
        let upem = font.units_per_em().unwrap_or(1000.0);
        let scale = em_px * font.height_unscaled() / upem;
        Some(Face { font, scale, em: em_px })
    }
    fn k(&self) -> f32 {
        self.scale / self.font.height_unscaled()
    }
    fn has(&self, ch: char) -> bool {
        self.font.glyph_id(ch) != GlyphId(0)
    }
}

/// Slots in the ASCII table: 128 characters × 4 styles × 1 or 2 cells.
const ASCII_SLOTS: usize = 128 * 8;

/// A quick hash for small keys we make ourselves (no one can choose them to collide): a multiply,
/// turned so the bits the table picks buckets by depend on all of the key's.
#[derive(Default)]
pub(crate) struct Quick(u64);

impl std::hash::Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0xf135_7aea_2e62_a9c5);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    /// (face index, glyph id, cells, styles that were synthesised)
    Glyph(u16, u16, u8),
    Sprite(char, u8),
    /// UI text: (face index, glyph id).
    Ui(u16, u16),
    /// A colour emoji: (char, cells).
    Emoji(char, u8),
}

pub struct Fonts {
    /// The family's faces, then fallbacks as they are found.
    faces: Vec<Face>,
    /// Which face draws each style: regular, bold, italic, bold italic.
    style_face: [usize; 4],
    /// The UI's proportional faces (the desktop's sans): regular, bold.
    ui_face: [usize; 2],
    /// Where those come from, and the same faces at other sizes ((tenths of a point, bold) → face),
    /// for the desktop-style pages' titles and captions.
    ui_src: [Option<(String, u32)>; 2],
    ui_sized: HashMap<(u32, bool), usize>,
    /// For UI text, the face that draws a character the UI face lacks: (char, UI face) → face.
    ui_fallback: HashMap<(char, usize), usize>,
    /// Pixels per point at this display scale.
    px_per_pt: f32,
    paths: HashMap<(String, u32), usize>,
    /// Which face draws a character that the family lacks (None: nothing does).
    fallback: HashMap<char, Option<usize>>,
    em_px: f32,
    pub m: Metrics,
    glyphs: HashMap<Key, Option<Glyph>>,
    /// What a cell's character drew last time, so a frame's cells needn't ask the fonts again (a
    /// screenful is thousands a frame): ASCII in a table, by (char, style, cells), the rest by a
    /// quick hash of the same.
    ascii: Vec<Option<Option<Glyph>>>,
    quick: HashMap<u32, Option<Glyph>, std::hash::BuildHasherDefault<Quick>>,
    pub pixels: Vec<u8>,
    /// Rows changed since the last upload (y0..y1), if any.
    pub dirty: Option<(usize, usize)>,
    shelf_x: usize,
    shelf_y: usize,
    shelf_h: usize,
    /// The atlas filled up and was cleared mid-frame: the caller draws the frame again.
    pub overflowed: bool,
    /// What the atlas holds (a new number each time it's cleared, unique to these fonts): quads
    /// kept from frames before point into it only while it's the same.
    pub generation: u64,
    /// A character was drawn without its fallback font, the fonts not listed yet.
    missed_early: bool,
    /// The colour emoji atlas (EMOJI_ATLAS² RGBA; empty until an emoji is drawn), whether it
    /// changed since it was last uploaded, and its shelf (x, y, height).
    pub emoji: Vec<u8>,
    pub emoji_dirty: bool,
    emoji_shelf: [usize; 3],
}

type Bytes = &'static [u8];
/// A font: its file and the index of the face in it.
type Pick = (String, u32);

/// A font file's bytes, read once a run and kept (fonts are made again when the scale or zoom
/// changes; a fallback font can be tens of MB).
fn file(path: &str) -> Option<&'static [u8]> {
    static FILES: OnceLock<Mutex<HashMap<String, Option<Bytes>>>> = OnceLock::new();
    let mut files = FILES.get_or_init(Default::default).lock().ok()?;
    *files.entry(path.to_string()).or_insert_with(|| std::fs::read(path).ok().map(|d| &*Box::leak(d.into_boxed_slice())))
}

/// fontconfig's pick for a pattern (file, index), asked once a run (it's a process, 15–30 ms).
fn fc_match(pattern: &str) -> Option<(String, u32)> {
    static MATCHED: OnceLock<Mutex<HashMap<String, Option<Pick>>>> = OnceLock::new();
    if let Some(hit) = MATCHED.get_or_init(Default::default).lock().ok()?.get(pattern) {
        return hit.clone();
    }
    let hit = Command::new("fc-match")
        .args(["-f", "%{file}|%{index}\n", pattern])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().next().and_then(|l| l.rsplit_once('|').map(|(f, i)| (f.to_string(), i.trim().parse().unwrap_or(0)))));
    if let Ok(mut m) = MATCHED.get_or_init(Default::default).lock() {
        m.insert(pattern.to_string(), hit.clone());
    }
    hit
}

/// A font fontconfig has, and the characters it has (ranges, in order).
struct Listed {
    file: String,
    index: u32,
    has: Vec<(u32, u32)>,
}

impl Listed {
    fn covers(&self, ch: char) -> bool {
        let c = ch as u32;
        match self.has.binary_search_by(|&(a, _)| a.cmp(&c)) {
            Ok(_) => true,
            Err(0) => false,
            Err(i) => c <= self.has[i - 1].1,
        }
    }
}

/// What a character the fonts lack is looked for in: these patterns' fonts, best first.
const LISTS: [&str; 2] = ["monospace", "sans-serif"];
static LISTED: OnceLock<[Vec<Listed>; 2]> = OnceLock::new();

/// fontconfig's fonts for the fallback patterns, with what each has, asked once a run on a thread
/// of its own (a quarter of a second): drawing never waits on fontconfig. `wake` once they're in.
pub fn start_listing(wake: Option<crate::engine::Waker>) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("fonts".into()).spawn(move || {
            let _ = LISTED.set(LISTS.map(list));
            if let Some(w) = wake {
                w();
            }
        });
    });
}

fn list(pattern: &str) -> Vec<Listed> {
    let Ok(o) = Command::new("fc-match").args(["-s", "-f", "%{file}|%{index}|%{charset}\n", pattern]).output() else { return Vec::new() };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '|');
            let (file, index, set) = (it.next()?, it.next()?, it.next()?);
            let hex = |h: &str| u32::from_str_radix(h, 16).ok();
            let has = set
                .split_whitespace()
                .filter_map(|r| match r.split_once('-') {
                    Some((a, b)) => Some((hex(a)?, hex(b)?)),
                    None => hex(r).map(|c| (c, c)),
                })
                .collect();
            Some(Listed { file: file.to_string(), index: index.trim().parse().unwrap_or(0), has })
        })
        .collect()
}

impl Fonts {
    /// `family` in `points` at `scale` (the window's display scale; 12 pt is 16 px at 1.0).
    /// UI text in the desktop's sans at `ui_points`.
    pub fn new(family: &str, points: f32, ui_points: f32, scale: f32) -> Fonts {
        let em_px = (points * 96.0 / 72.0 * scale).max(4.0);
        let mut f = Fonts {
            faces: Vec::new(),
            style_face: [0; 4],
            ui_face: [0; 2],
            ui_src: [None, None],
            ui_sized: HashMap::new(),
            ui_fallback: HashMap::new(),
            px_per_pt: 96.0 / 72.0 * scale,
            paths: HashMap::new(),
            fallback: HashMap::new(),
            em_px,
            m: Metrics { cw: 8, ch: 16, baseline: 12.0 },
            glyphs: HashMap::new(),
            ascii: vec![None; ASCII_SLOTS],
            quick: HashMap::default(),
            pixels: vec![0; ATLAS * ATLAS],
            dirty: None,
            shelf_x: 0,
            shelf_y: 0,
            shelf_h: 0,
            overflowed: false,
            generation: crate::render::generation(),
            missed_early: false,
            emoji: Vec::new(),
            emoji_dirty: false,
            emoji_shelf: [0; 3],
        };
        // What fontconfig picks for each face, asked all at once (each is a process): the first
        // frame waits for the slowest, not for all of them in turn.
        let patterns: Vec<String> =
            ["Regular", "Bold", "Italic", "Bold Italic"].iter().map(|st| format!("{family}:style={st}")).chain(["Regular", "Bold"].iter().map(|st| format!("sans-serif:style={st}"))).collect();
        std::thread::scope(|sc| {
            for p in &patterns {
                sc.spawn(move || fc_match(p));
            }
        });
        let mut slots = [None; 4];
        for (n, style) in ["Regular", "Bold", "Italic", "Bold Italic"].iter().enumerate() {
            let pat = format!("{family}:style={style}");
            slots[n] = fc_match(&pat).and_then(|(p, i)| f.face_at(&p, i));
        }
        let regular = slots[0].or_else(|| f.face_at("/usr/share/fonts/TTF/DejaVuSansMono.ttf", 0)).unwrap_or_else(|| panic!("no usable monospace font (fc-match {family})"));
        // A style the family lacks is drawn in its regular face.
        f.style_face = slots.map(|s| s.unwrap_or(regular));
        let ui_em = (ui_points * 96.0 / 72.0 * scale).max(4.0);
        let mut ui = [regular; 2];
        for (n, style) in ["Regular", "Bold"].iter().enumerate() {
            let pat = format!("sans-serif:style={style}");
            if let Some((p, idx)) = fc_match(&pat)
                && let Some(i) = f.face_at_em(&p, idx, ui_em)
            {
                ui[n] = i;
                f.ui_src[n] = Some((p, idx));
            }
        }
        f.ui_face = ui;
        let tenths = (ui_points * 10.0).round() as u32;
        f.ui_sized.insert((tenths, false), ui[0]);
        f.ui_sized.insert((tenths, true), ui[1]);
        let r = &f.faces[regular];
        let k = r.k();
        let adv = r.font.h_advance_unscaled(r.font.glyph_id('M')) * k;
        let (asc, desc, gap) = (r.font.ascent_unscaled() * k, r.font.descent_unscaled() * k, r.font.line_gap_unscaled() * k);
        let cw = adv.round().max(1.0) as i32;
        let ch = (asc - desc + gap).round().max(1.0) as i32;
        let baseline = (asc + (ch as f32 - (asc - desc)) / 2.0).round();
        f.m = Metrics { cw, ch, baseline };
        f.reset();
        f
    }

    /// Load (or find) the face at `path`; its index in `faces`.
    fn face_at(&mut self, path: &str, index: u32) -> Option<usize> {
        self.face_at_em(path, index, self.em_px)
    }

    /// The face at `path` scaled to `em` pixels (faces are per size: the grid's and the UI's).
    fn face_at_em(&mut self, path: &str, index: u32, em: f32) -> Option<usize> {
        let key = (format!("{path}@{em}"), index);
        if let Some(&i) = self.paths.get(&key) {
            return Some(i);
        }
        let face = Face::load(path, index, em)?;
        self.faces.push(face);
        let i = self.faces.len() - 1;
        self.paths.insert(key, i);
        Some(i)
    }

    /// The UI face at `points` (bold or not), loaded the first time it's asked for.
    fn ui_at(&mut self, points: f32, bold: bool) -> usize {
        let key = ((points * 10.0).round() as u32, bold);
        if let Some(&i) = self.ui_sized.get(&key) {
            return i;
        }
        let em = (points * self.px_per_pt).max(4.0);
        let i = self.ui_src[usize::from(bold)].clone().and_then(|(p, idx)| self.face_at_em(&p, idx, em)).unwrap_or(self.ui_face[usize::from(bold)]);
        self.ui_sized.insert(key, i);
        i
    }

    /// Ascent and descent (negative) of UI text at `points`, in pixels.
    pub fn ui_metrics_at(&mut self, points: f32, bold: bool) -> (f32, f32) {
        let fi = self.ui_at(points, bold);
        let f = &self.faces[fi];
        (f.font.ascent_unscaled() * f.k(), f.font.descent_unscaled() * f.k())
    }

    /// Width of UI text at `points`, in pixels.
    pub fn ui_width_at(&mut self, s: &str, points: f32, bold: bool) -> f32 {
        let fi = self.ui_at(points, bold);
        s.chars()
            .map(|c| {
                let k = self.ui_face_for(c, fi);
                let f = &self.faces[k];
                f.font.h_advance_unscaled(f.font.glyph_id(c)) * f.k()
            })
            .sum()
    }

    /// The face that draws `ch` for UI face `fi`: itself, else a sans (then any) font that has
    /// it, at the same size (the desktop's sans often lacks arrows, dots, ✎…).
    fn ui_face_for(&mut self, ch: char, fi: usize) -> usize {
        if self.faces[fi].has(ch) || ch.is_control() {
            return fi;
        }
        if let Some(&f) = self.ui_fallback.get(&(ch, fi)) {
            return f;
        }
        let Some(lists) = LISTED.get() else {
            // (Not listed yet: drawn when it is.)
            self.missed_early = true;
            return fi;
        };
        let em = self.faces[fi].em;
        let mut hit = fi;
        'look: for l in lists[1].iter().chain(&lists[0]).filter(|l| l.covers(ch)) {
            let Some(i) = self.face_at_em(&l.file, l.index, em) else { continue };
            let f = &self.faces[i];
            let id = f.font.glyph_id(ch);
            if id != GlyphId(0) && f.font.outline(id).is_some() {
                hit = i;
                break 'look;
            }
        }
        self.ui_fallback.insert((ch, fi), hit);
        hit
    }

    /// A UI glyph at `points` and its advance.
    pub fn ui_glyph_at(&mut self, ch: char, points: f32, bold: bool) -> (Option<Glyph>, f32) {
        let fi = self.ui_at(points, bold);
        self.ui_glyph_face(ch, fi)
    }

    fn ui_glyph_face(&mut self, ch: char, fi: usize) -> (Option<Glyph>, f32) {
        let fi = self.ui_face_for(ch, fi);
        let (id, adv) = {
            let f = &self.faces[fi];
            let id = f.font.glyph_id(ch);
            (id, f.font.h_advance_unscaled(id) * f.k())
        };
        let key = Key::Ui(fi as u16, id.0);
        if let Some(g) = self.glyphs.get(&key) {
            return (*g, adv);
        }
        let g = {
            let f = &self.faces[fi];
            f.font.outline_glyph(id.with_scale_and_position(PxScale::from(f.scale), point(0.0, 0.0))).map(|o| {
                let b = o.px_bounds();
                let (w, h) = (b.width().ceil() as usize + 1, b.height().ceil() as usize + 1);
                let mut bmp = vec![0u8; w * h];
                o.draw(|x, y, c| {
                    let (x, y) = (x as usize, y as usize);
                    if x < w && y < h {
                        bmp[y * w + x] = (c.clamp(0.0, 1.0) * 255.0) as u8;
                    }
                });
                (bmp, w, h, [b.min.x.round(), b.min.y.round()])
            })
        };
        let g = g.and_then(|(bmp, w, h, off)| self.place(&bmp, w, h, off));
        self.glyphs.insert(key, g);
        (g, adv)
    }

    /// Before a frame: once the fallback fonts are listed, what was drawn without them is drawn
    /// again with them.
    pub fn catch_up(&mut self) {
        if self.missed_early && LISTED.get().is_some() {
            self.missed_early = false;
            self.fallback.clear();
            self.ui_fallback.clear();
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.pixels.fill(0);
        for y in 0..4 {
            for x in 0..4 {
                self.pixels[y * ATLAS + x] = 255;
            }
        }
        self.glyphs.clear();
        self.generation = crate::render::generation();
        self.ascii.fill(None);
        self.quick.clear();
        self.shelf_x = 4 + PAD;
        self.shelf_y = 0;
        self.shelf_h = 4;
        self.dirty = Some((0, ATLAS));
        if !self.emoji.is_empty() {
            self.emoji.fill(0);
            self.emoji_dirty = true;
        }
        self.emoji_shelf = [0; 3];
    }

    /// The colour font that has `ch` as a picture, if one is installed.
    fn colour_face_for(&mut self, ch: char) -> Option<usize> {
        let Some(lists) = LISTED.get() else {
            self.missed_early = true;
            return None;
        };
        for l in lists[0].iter().chain(&lists[1]).filter(|l| l.covers(ch)) {
            let Some(i) = self.face_at(&l.file, l.index) else { continue };
            let f = &self.faces[i];
            let id = f.font.glyph_id(ch);
            if id != GlyphId(0) && f.font.glyph_raster_image2(id, 64).is_some_and(|g| matches!(g.format, ab_glyph::GlyphImageFormat::Png)) {
                return Some(i);
            }
        }
        None
    }

    /// `ch`'s picture from colour font `fi`, shrunk to fit `cells` cells (centred), into the
    /// emoji atlas.
    fn colour_glyph(&mut self, fi: usize, ch: char, cells: u8) -> Option<Glyph> {
        let (w, h) = (self.m.cw as usize * cells as usize, self.m.ch as usize);
        let f = &self.faces[fi];
        let img = f.font.glyph_raster_image2(f.font.glyph_id(ch), h as u16)?;
        let (iw, ih, px) = crate::pics::png_rgba(img.data).ok()?;
        let k = (w as f32 / iw as f32).min(h as f32 * 0.9 / ih as f32);
        let (tw, th) = (((iw as f32 * k).round() as usize).clamp(1, w), ((ih as f32 * k).round() as usize).clamp(1, h));
        let bmp = crate::pics::shrink(iw as usize, ih as usize, &px, tw, th);
        let off = [((w - tw) / 2) as f32, ((h - th) / 2) as f32];
        self.place_colour(&bmp, tw, th, off, true)
    }

    /// Copy a premultiplied RGBA bitmap into the emoji atlas (made now if it isn't yet); a full
    /// atlas starts every atlas over.
    fn place_colour(&mut self, bmp: &[u8], w: usize, h: usize, off: [f32; 2], again: bool) -> Option<Glyph> {
        const E: usize = EMOJI_ATLAS;
        if w + PAD >= E || h + PAD >= E {
            return None;
        }
        if self.emoji.is_empty() {
            self.emoji = vec![0; E * E * 4];
        }
        let [mut x, mut y, mut sh] = self.emoji_shelf;
        if x + w + PAD > E {
            (x, y, sh) = (0, y + sh + PAD, 0);
        }
        if y + h + PAD > E {
            if !again {
                return None;
            }
            self.reset();
            self.overflowed = true;
            return self.place_colour(bmp, w, h, off, false);
        }
        for r in 0..h {
            let at = ((y + r) * E + x) * 4;
            self.emoji[at..at + w * 4].copy_from_slice(&bmp[r * w * 4..(r + 1) * w * 4]);
        }
        self.emoji_shelf = [x + w + PAD, y, sh.max(h)];
        self.emoji_dirty = true;
        Some(Glyph { tex: [x as u16, y as u16, w as u16, h as u16], off, colour: true })
    }

    /// The face that draws `ch` in `styles`: the family's styled face, else its regular one, else
    /// a fallback font.
    fn face_for(&mut self, ch: char, styles: u8) -> Option<usize> {
        let styled = self.style_face[usize::from(styles & BOLD != 0) + 2 * usize::from(styles & ITALIC != 0)];
        if self.faces[styled].has(ch) {
            return Some(styled);
        }
        if self.faces[self.style_face[0]].has(ch) {
            return Some(self.style_face[0]);
        }
        if let Some(&hit) = self.fallback.get(&ch) {
            return hit;
        }
        let Some(lists) = LISTED.get() else {
            // (Not listed yet: drawn when it is.)
            self.missed_early = true;
            return None;
        };
        let mut hit = None;
        for l in lists[0].iter().filter(|l| l.covers(ch)) {
            let Some(i) = self.face_at(&l.file, l.index) else { continue };
            // Bitmap-only fonts (colour emoji) have no outline to rasterise: skip them.
            let f = &self.faces[i];
            let id = f.font.glyph_id(ch);
            if id != GlyphId(0) && f.font.outline(id).is_some() {
                hit = Some(i);
                break;
            }
        }
        self.fallback.insert(ch, hit);
        hit
    }

    /// The glyph for a cell's character spanning `cells` cells, rasterised now if needed.
    pub fn glyph(&mut self, ch: char, styles: u8, cells: u8) -> Option<Glyph> {
        let style = usize::from(styles & BOLD != 0) + 2 * usize::from(styles & ITALIC != 0);
        if ch.is_ascii() && (1..=2).contains(&cells) {
            let slot = ch as usize * 8 + style * 2 + usize::from(cells - 1);
            if let Some(g) = self.ascii[slot] {
                return g;
            }
            let g = self.glyph_of(ch, styles, cells);
            self.ascii[slot] = Some(g);
            return g;
        }
        let key = (ch as u32) << 8 | (style as u32) << 6 | u32::from(cells.min(63));
        if let Some(g) = self.quick.get(&key) {
            return *g;
        }
        let g = self.glyph_of(ch, styles, cells);
        self.quick.insert(key, g);
        g
    }

    /// The glyph for a cell's character, from the fonts (the cache of what's been drawn, else
    /// rasterised now).
    fn glyph_of(&mut self, ch: char, styles: u8, cells: u8) -> Option<Glyph> {
        if sprites::is_sprite(ch) {
            let key = Key::Sprite(ch, cells);
            if let Some(g) = self.glyphs.get(&key) {
                return *g;
            }
            let (w, h) = (self.m.cw as usize * cells as usize, self.m.ch as usize);
            let g = sprites::draw(ch, w, h).and_then(|bmp| self.place(&bmp, w, h, [0.0, 0.0]));
            self.glyphs.insert(key, g);
            return g;
        }
        // An emoji: in colour, if a colour font has it.
        if is_emoji(ch) {
            let key = Key::Emoji(ch, cells);
            if let Some(&g) = self.glyphs.get(&key) {
                return g;
            }
            if let Some(g) = self.colour_face_for(ch).and_then(|fi| self.colour_glyph(fi, ch, cells)) {
                self.glyphs.insert(key, Some(g));
                return Some(g);
            }
        }
        let Some(fi) = self.face_for(ch, styles) else {
            // No installed font has it: a box, as terminals show.
            let key = Key::Sprite('\u{fffd}', cells);
            if let Some(g) = self.glyphs.get(&key) {
                return *g;
            }
            let (w, h) = (self.m.cw as usize * cells as usize, self.m.ch as usize);
            let g = self.place(&sprites::tofu(w, h), w, h, [0.0, 0.0]);
            self.glyphs.insert(key, g);
            return g;
        };
        let id = self.faces[fi].font.glyph_id(ch);
        let key = Key::Glyph(fi as u16, id.0, cells);
        if let Some(g) = self.glyphs.get(&key) {
            return *g;
        }
        let g = self.rasterise(fi, id, cells);
        self.glyphs.insert(key, g);
        g
    }

    fn rasterise(&mut self, fi: usize, id: GlyphId, cells: u8) -> Option<Glyph> {
        let span = (self.m.cw * cells as i32) as f32;
        let family = self.style_face.contains(&fi);
        let face = &self.faces[fi];
        let mut scale = face.scale;
        let mut adv = face.font.h_advance_unscaled(id) * face.k();
        // A fallback glyph wider than its cells shrinks to fit, and centres (never the family's own).
        if !family && adv > span * 1.05 {
            scale *= span / adv;
            adv = span;
        }
        let dx = if family { 0.0 } else { ((span - adv) / 2.0).max(0.0) };
        let outlined = face.font.outline_glyph(id.with_scale_and_position(PxScale::from(scale), point(0.0, 0.0)))?;
        let b = outlined.px_bounds();
        let (w, h) = (b.width().ceil() as usize + 1, b.height().ceil() as usize + 1);
        let mut bmp = vec![0u8; w * h];
        outlined.draw(|x, y, c| {
            let (x, y) = (x as usize, y as usize);
            if x < w && y < h {
                bmp[y * w + x] = (c.clamp(0.0, 1.0) * 255.0) as u8;
            }
        });
        let off = [(dx + b.min.x).round(), self.m.baseline + b.min.y.round()];
        self.place(&bmp, w, h, off)
    }

    /// Copy a bitmap into the atlas (shelf packing); a full atlas starts over.
    fn place(&mut self, bmp: &[u8], w: usize, h: usize, off: [f32; 2]) -> Option<Glyph> {
        if w == 0 || h == 0 || w + PAD >= ATLAS || h + PAD >= ATLAS {
            return None;
        }
        if self.shelf_x + w + PAD > ATLAS {
            self.shelf_y += self.shelf_h + PAD;
            self.shelf_x = 0;
            self.shelf_h = 0;
        }
        if self.shelf_y + h + PAD > ATLAS {
            self.reset();
            self.overflowed = true;
            return self.place(bmp, w, h, off);
        }
        let (x0, y0) = (self.shelf_x, self.shelf_y);
        for y in 0..h {
            let row = (y0 + y) * ATLAS + x0;
            self.pixels[row..row + w].copy_from_slice(&bmp[y * w..(y + 1) * w]);
        }
        self.shelf_x += w + PAD;
        self.shelf_h = self.shelf_h.max(h);
        self.dirty = Some(match self.dirty {
            Some((a, z)) => (a.min(y0), z.max(y0 + h)),
            None => (y0, y0 + h),
        });
        Some(Glyph { tex: [x0 as u16, y0 as u16, w as u16, h as u16], off, colour: false })
    }
}

/// Whether `ch` shows as an emoji unless asked otherwise (Unicode's Emoji_Presentation, closely):
/// the pictographs, and the older symbols that are emoji by default (✅ ❌ ⭐ ⚡…), not those that
/// are text (✓ ⚠ ★).
pub fn is_emoji(ch: char) -> bool {
    const BMP: &[(u32, u32)] = &[
        (0x231A, 0x231B),
        (0x23E9, 0x23EC),
        (0x23F0, 0x23F0),
        (0x23F3, 0x23F3),
        (0x25FD, 0x25FE),
        (0x2614, 0x2615),
        (0x2648, 0x2653),
        (0x267F, 0x267F),
        (0x2693, 0x2693),
        (0x26A1, 0x26A1),
        (0x26AA, 0x26AB),
        (0x26BD, 0x26BE),
        (0x26C4, 0x26C5),
        (0x26CE, 0x26CE),
        (0x26D4, 0x26D4),
        (0x26EA, 0x26EA),
        (0x26F2, 0x26F3),
        (0x26F5, 0x26F5),
        (0x26FA, 0x26FA),
        (0x26FD, 0x26FD),
        (0x2705, 0x2705),
        (0x270A, 0x270B),
        (0x2728, 0x2728),
        (0x274C, 0x274C),
        (0x274E, 0x274E),
        (0x2753, 0x2755),
        (0x2757, 0x2757),
        (0x2795, 0x2797),
        (0x27B0, 0x27B0),
        (0x27BF, 0x27BF),
        (0x2B1B, 0x2B1C),
        (0x2B50, 0x2B50),
        (0x2B55, 0x2B55),
    ];
    const WIDE: &[(u32, u32)] = &[
        (0x1F004, 0x1F004),
        (0x1F0CF, 0x1F0CF),
        (0x1F18E, 0x1F18E),
        (0x1F191, 0x1F19A),
        (0x1F1E6, 0x1F1FF),
        (0x1F201, 0x1F201),
        (0x1F21A, 0x1F21A),
        (0x1F22F, 0x1F22F),
        (0x1F232, 0x1F236),
        (0x1F238, 0x1F23A),
        (0x1F250, 0x1F251),
        (0x1F300, 0x1F64F),
        (0x1F680, 0x1F6FF),
        (0x1F7E0, 0x1F7EB),
        (0x1F7F0, 0x1F7F0),
        (0x1F90C, 0x1F9FF),
        (0x1FA70, 0x1FAFF),
    ];
    let c = ch as u32;
    let table = if c < 0x10000 { BMP } else { WIDE };
    c >= 0x231A && table.iter().any(|&(a, b)| (a..=b).contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a colour emoji font installed: an emoji comes in colour, from the emoji atlas, inside
    /// its cells; text and text-style symbols don't.
    #[test]
    fn emoji_come_in_colour() {
        let _ = LISTED.set(LISTS.map(list));
        let mut f = Fonts::new("monospace", 12.0, 10.5, 1.0);
        assert!(f.glyph('a', 0, 1).is_some_and(|g| !g.colour));
        assert!(!is_emoji('✓') && !is_emoji('⚠') && !is_emoji('a') && is_emoji('✅') && is_emoji('👍') && is_emoji('🟢'));
        let Some(g) = f.glyph('👍', 0, 2).filter(|g| g.colour) else {
            eprintln!("no colour emoji font here");
            return;
        };
        let [x, y, w, h] = g.tex.map(usize::from);
        assert!(w <= 2 * f.m.cw as usize && h <= f.m.ch as usize && f.emoji_dirty);
        let lit = (y..y + h).flat_map(|r| (x..x + w).map(move |c| (r, c))).filter(|&(r, c)| f.emoji[(r * EMOJI_ATLAS + c) * 4 + 3] > 0).count();
        assert!(lit > w * h / 3, "{lit} of {}", w * h);
        // Asked again: the same, from the cache.
        assert_eq!(f.glyph('👍', BOLD, 2).map(|g| g.tex), Some(g.tex));
        f.reset();
        assert!(f.emoji.iter().all(|&b| b == 0) && f.emoji_dirty);
    }

    #[test]
    fn a_cells_glyph_is_the_same_asked_again_or_after_the_atlas_fills() {
        let mut f = Fonts::new("monospace", 12.0, 10.5, 1.0);
        let same = |a: Option<Glyph>, b: Option<Glyph>| a.map(|g| (g.tex, g.off.map(f32::to_bits))) == b.map(|g| (g.tex, g.off.map(f32::to_bits)));
        let chars = ['a', 'Z', ' ', '~', 'é', '─', '⏺', '中', '✻'];
        for &ch in &chars {
            for styles in [0, BOLD, ITALIC, BOLD | ITALIC] {
                for cells in [1, 2] {
                    let first = f.glyph(ch, styles, cells);
                    // From the quick cache now: what the fonts themselves say.
                    assert!(same(f.glyph(ch, styles, cells), first), "{ch:?} {styles} {cells}");
                    assert!(same(f.glyph_of(ch, styles, cells), first), "{ch:?} {styles} {cells}");
                }
            }
        }
        assert!(f.glyph('a', 0, 1).is_some());
        // The atlas cleared: nothing old is handed out (its place may hold another glyph now).
        f.reset();
        assert!(f.ascii.iter().all(Option::is_none) && f.quick.is_empty());
        let b = f.glyph('b', 0, 1);
        assert!(same(f.glyph('b', 0, 1), b));
    }
}
