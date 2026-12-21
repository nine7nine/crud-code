//! The desktop half of Crud-Code's look. The conversation is a terminal-style grid; Crud-Code's own
//! pages (the new-tab launcher, the folder browser, settings) are drawn like a desktop app, in the
//! family of the user's W365 (libadwaita): proportional text, boxed-list cards of rows (a title,
//! a grey line under it, the control at the right), switches, buttons, framed fields.
//!
//! A page draws into a [`Desk`], which records drawing ops (main plays them onto the renderer) and
//! measures text with the fonts; so pages draw and lay out the same way in tests, without GL.
//! Where things can be clicked is the page's own business (it keeps the rects it drew).

use crate::fonts::Fonts;
use crate::render::{Renderer, rgba};
use crate::scroll::{Bar, BarId, Hand, Lit};
use crate::theme::Palette;

/// Text sizes, in points.
pub const SMALL: f32 = 9.0;
pub const BODY: f32 = 10.5;
pub const BIG: f32 = 12.5;
pub const TITLE: f32 = 17.0;

/// The colour work things are marked with (tabs, account dots).
pub const WORK: u32 = 0xe5a24a;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w: w.max(0.0), h: h.max(0.0) }
    }
    pub fn r(&self) -> f32 {
        self.x + self.w
    }
    pub fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w - 2.0 * dx, self.h - 2.0 * dy)
    }
    /// The part of this rect inside `o`.
    pub fn and(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        Rect::new(x, y, self.r().min(o.r()) - x, self.b().min(o.b()) - y)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Fill {
        r: Rect,
        rad: f32,
        c: u32,
        a: f32,
    },
    /// Text with its baseline at `base`.
    Text {
        x: f32,
        base: f32,
        s: String,
        pt: f32,
        bold: bool,
        c: u32,
        a: f32,
    },
    Clip(Option<Rect>),
    /// A ring: its centre, outer radius and width.
    Ring {
        cx: f32,
        cy: f32,
        r: f32,
        w: f32,
        c: u32,
        a: f32,
    },
    /// A line, its ends round.
    Seg {
        a: [f32; 2],
        b: [f32; 2],
        w: f32,
        c: u32,
        al: f32,
    },
    /// Text in the terminal's cell font, one character per cell (two for wide ones), with the
    /// row's top at `top`.
    Mono {
        x: f32,
        top: f32,
        s: String,
        c: u32,
        /// crate::grid's BOLD and ITALIC.
        st: u8,
    },
}

/// The page's colours, from the window's theme: the fg mixed into the background at the
/// strengths libadwaita uses (cards 4.5%, their lines 10%, separators 7%…).
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub fg: u32,
    pub bg: u32,
    pub accent: u32,
    /// Text on an accent fill.
    pub on_accent: u32,
    pub card: u32,
    pub card_line: u32,
    pub sep: u32,
    pub hover: u32,
    pub field: u32,
    pub field_line: u32,
    /// Secondary text (subtitles), and fainter still (hints, placeholders).
    pub dim: u32,
    pub faint: u32,
    /// A selected row: the accent washed into the card.
    pub sel: u32,
    pub switch_off: u32,
    pub ok: u32,
    pub warn: u32,
    pub err: u32,
    pub work: u32,
    pub light: bool,
}

/// Crud-Code's colours besides the accent, for things told apart by colour (the working line's
/// words, the keys' sections). None of them red: that's for trouble.
pub mod hue {
    pub const PINK: u32 = 0xe08aa6;
    pub const VIOLET: u32 = 0xb69cee;
    pub const BLUE: u32 = 0x86a8f0;
    pub const TEAL: u32 = 0x5cc4b8;
    pub const GREEN: u32 = 0x92cc84;
    pub const SAND: u32 = 0xd8b46e;
    pub const SKY: u32 = 0x74bce8;
    pub const ORCHID: u32 = 0xcc8ee0;
    pub const MINT: u32 = 0x7ad2a8;
}

pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |c: u32, s: u32| ((c >> s) & 0xff) as f32;
    let m = |s: u32| ((ch(a, s) + (ch(b, s) - ch(a, s)) * t).round().clamp(0.0, 255.0) as u32) << s;
    m(16) | m(8) | m(0)
}

impl Look {
    /// One of the [`hue`]s, soft on this page: a little toward the text on a dark one, deepened
    /// on a light one (where the pale ones wouldn't read).
    pub fn soft(&self, h: u32) -> u32 {
        if self.light { mix(h, 0x000000, 0.42) } else { mix(mix(h, self.fg, 0.16), self.bg, 0.08) }
    }

    pub fn new(p: &Palette) -> Look {
        let light = crate::theme::is_light(p.background);
        let (bg, fg) = (p.background, p.fg);
        let on = |t: f32| mix(bg, fg, t);
        let accent = if light { mix(p.accent, 0x000000, 0.1) } else { p.accent };
        Look {
            fg,
            bg,
            accent,
            on_accent: if crate::theme::is_light(accent) { 0x16181d } else { 0xffffff },
            // Light: white-ish cards on the tinted window, as libadwaita's light theme.
            card: if light { mix(bg, 0xffffff, 0.7) } else { on(0.045) },
            card_line: on(if light { 0.13 } else { 0.10 }),
            sep: on(if light { 0.09 } else { 0.07 }),
            hover: on(if light { 0.06 } else { 0.075 }),
            field: if light { 0xffffff } else { on(0.02) },
            field_line: on(0.17),
            dim: on(0.62),
            faint: on(0.42),
            sel: mix(on(0.045), accent, if light { 0.20 } else { 0.30 }),
            switch_off: on(0.22),
            ok: if light { 0x2a8a3e } else { 0x6fcf87 },
            warn: if light { 0x9a6a00 } else { 0xe6c25a },
            err: if light { 0xc0313f } else { 0xf38ba8 },
            work: if light { 0xb86e10 } else { WORK },
            light,
        }
    }
}

/// Button looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Btn {
    Normal,
    /// The page's main action: accent text and outline.
    Suggested,
    /// Filled with the accent (or a colour of its own).
    Filled(u32),
    Danger,
    /// No frame until hovered (icon-like).
    Flat,
}

pub struct Desk<'a> {
    pub ops: Vec<Op>,
    pub fonts: &'a mut Fonts,
    pub look: Look,
    /// Display scale: logical pixels → physical.
    pub s: f32,
    /// Text sizes × this (Crud-Code's own tools in the conversation: their text near the
    /// conversation's, their bars and paddings as they were).
    pub z: f32,
    /// The pointer, as the scrollbars see it; and those drawn, for taking hold of.
    pub hand: Hand,
    pub bars: Vec<Bar>,
    /// The conversation's block a panel is drawn for (whose list a scrollbar in it is).
    pub block: usize,
}

impl<'a> Desk<'a> {
    pub fn new(fonts: &'a mut Fonts, look: Look, scale: f32) -> Desk<'a> {
        Desk { ops: Vec::new(), fonts, look, s: scale, z: 1.0, hand: Hand::default(), bars: Vec::new(), block: 0 }
    }

    pub fn with(self, hand: Hand) -> Desk<'a> {
        Desk { hand, ..self }
    }

    /// Logical pixels to physical.
    pub fn u(&self, v: f32) -> f32 {
        (v * self.s).round()
    }

    pub fn fill(&mut self, r: Rect, rad: f32, c: u32) {
        self.fill_a(r, rad, c, 1.0);
    }

    pub fn fill_a(&mut self, r: Rect, rad: f32, c: u32, a: f32) {
        if r.w > 0.0 && r.h > 0.0 && a > 0.0 {
            self.ops.push(Op::Fill { r, rad, c, a });
        }
    }

    /// A rounded box with a 1-pixel line around it.
    pub fn frame(&mut self, r: Rect, rad: f32, fill: u32, line: u32) {
        let t = self.u(1.0).max(1.0);
        self.fill(r, rad, line);
        self.fill(r.inset(t, t), (rad - t).max(0.0), fill);
    }

    /// A ring around (cx, cy): outer radius `r`, `w` wide (its middle shows what's under it).
    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, w: f32, c: u32) {
        self.ring_a(cx, cy, r, w, c, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ring_a(&mut self, cx: f32, cy: f32, r: f32, w: f32, c: u32, a: f32) {
        if a > 0.0 {
            self.ops.push(Op::Ring { cx, cy, r, w, c, a });
        }
    }

    /// A line from `a` to `b`, `w` wide, at `al` opacity.
    pub fn segment_a(&mut self, a: [f32; 2], b: [f32; 2], w: f32, c: u32, al: f32) {
        if al > 0.0 {
            self.ops.push(Op::Seg { a, b, w, c, al });
        }
    }

    pub fn clip(&mut self, r: Option<Rect>) {
        self.ops.push(Op::Clip(r));
    }

    /// The clip in force now (the last set).
    pub fn clip_now(&self) -> Option<Rect> {
        self.ops.iter().rev().find_map(|o| if let Op::Clip(c) = o { Some(*c) } else { None }).flatten()
    }

    /// A soft shadow under `r` (popovers, dialogs).
    pub fn shadow(&mut self, r: Rect, rad: f32) {
        for (k, a) in [(1.0f32, 0.16f32), (3.0, 0.10), (6.0, 0.06), (10.0, 0.035)] {
            let d = self.u(k);
            self.fill_a(Rect::new(r.x - d, r.y - d + self.u(k / 2.0), r.w + 2.0 * d, r.h + 2.0 * d), rad + d, 0x000000, a);
        }
    }

    /// The terminal font's cell: (width, height) in pixels.
    pub fn cell(&self) -> (f32, f32) {
        (self.fonts.m.cw.max(1) as f32, self.fonts.m.ch.max(1) as f32)
    }

    /// Text in the cell font at (x, top). Tabs and control characters take no room: the caller
    /// lays the text out (crate::textarea::width).
    pub fn mono(&mut self, x: f32, top: f32, s: &str, c: u32) {
        self.mono_st(x, top, s, c, 0);
    }

    /// As [`Desk::mono`], in crate::grid's styles `st` (BOLD, ITALIC).
    pub fn mono_st(&mut self, x: f32, top: f32, s: &str, c: u32, st: u8) {
        if !s.trim().is_empty() {
            self.ops.push(Op::Mono { x: x.round(), top: top.round(), s: s.to_string(), c, st });
        }
    }

    pub fn width(&mut self, s: &str, pt: f32, bold: bool) -> f32 {
        self.fonts.ui_width_at(s, pt * self.z, bold)
    }

    /// Text vertically centred on `cy`; its width.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, x: f32, cy: f32, s: &str, pt: f32, bold: bool, c: u32) -> f32 {
        self.text_a(x, cy, s, pt, bold, c, 1.0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text_a(&mut self, x: f32, cy: f32, s: &str, pt: f32, bold: bool, c: u32, a: f32) -> f32 {
        let (asc, desc) = self.fonts.ui_metrics_at(pt * self.z, bold);
        let base = (cy + (asc + desc) / 2.0).round();
        let w = self.width(s, pt, bold);
        if !s.is_empty() {
            self.ops.push(Op::Text { x: x.round(), base, s: s.to_string(), pt: pt * self.z, bold, c, a });
        }
        w
    }

    /// Text ending at `right`; its left edge.
    pub fn text_right(&mut self, right: f32, cy: f32, s: &str, pt: f32, bold: bool, c: u32) -> f32 {
        let w = self.width(s, pt, bold);
        self.text(right - w, cy, s, pt, bold, c);
        right - w
    }

    /// The height of a line of text at `pt`.
    pub fn line_h(&mut self, pt: f32) -> f32 {
        let (a, d) = self.fonts.ui_metrics_at(pt * self.z, false);
        (a - d).ceil()
    }

    /// `s` cut to `max` pixels with an ellipsis at the end.
    pub fn fit(&mut self, s: &str, pt: f32, bold: bool, max: f32) -> String {
        if self.width(s, pt, bold) <= max {
            return s.to_string();
        }
        let ell = self.width("…", pt, bold);
        let mut out = String::new();
        let mut w = 0.0;
        for ch in s.chars() {
            let cw = self.width(ch.encode_utf8(&mut [0; 4]), pt, bold);
            if w + cw + ell > max {
                break;
            }
            w += cw;
            out.push(ch);
        }
        out.push('…');
        out
    }

    /// `s` cut to `max` pixels from the start ("…the/end"), for paths.
    pub fn fit_start(&mut self, s: &str, pt: f32, bold: bool, max: f32) -> String {
        if self.width(s, pt, bold) <= max {
            return s.to_string();
        }
        let ell = self.width("…", pt, bold);
        let mut tail: Vec<char> = Vec::new();
        let mut w = 0.0;
        for ch in s.chars().rev() {
            let cw = self.width(ch.encode_utf8(&mut [0; 4]), pt, bold);
            if w + cw + ell > max {
                break;
            }
            w += cw;
            tail.push(ch);
        }
        let mut out = String::from("…");
        out.extend(tail.iter().rev());
        out
    }

    /// "label · path" cut to `max` pixels: the label kept whole, the path shortened from its
    /// start, a folder at a time ("personal · …/Github/ingen", "personal · …/ingen"), then within
    /// its last name. Without a " · ", or with no room left for a path, as `fit_start` and `fit`.
    pub fn fit_path(&mut self, s: &str, pt: f32, bold: bool, max: f32) -> String {
        if self.width(s, pt, bold) <= max {
            return s.to_string();
        }
        let Some((label, path)) = s.split_once(" · ") else {
            return self.fit_start(s, pt, bold, max);
        };
        let head = format!("{label} · ");
        let room = max - self.width(&head, pt, bold);
        if room < self.width("…/ab", pt, bold) {
            return self.fit(s, pt, bold, max);
        }
        for (i, _) in path.match_indices('/') {
            let tail = format!("…{}", &path[i..]);
            if self.width(&tail, pt, bold) <= room {
                return head + &tail;
            }
        }
        head + &self.fit_start(path, pt, bold, room)
    }

    /// Lines of `s` wrapped to `max` pixels.
    pub fn wrap(&mut self, s: &str, pt: f32, bold: bool, max: f32) -> Vec<String> {
        let mut out = Vec::new();
        for para in s.split('\n') {
            let mut line = String::new();
            for word in para.split(' ') {
                let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
                if !line.is_empty() && self.width(&cand, pt, bold) > max {
                    out.push(std::mem::take(&mut line));
                    line = word.to_string();
                } else {
                    line = cand;
                }
            }
            out.push(line);
        }
        out
    }

    // ------------------------------------------------------------------------- widgets ---

    /// A boxed list's card.
    pub fn card(&mut self, r: Rect) {
        let rad = self.u(12.0);
        let (fill, line) = (self.look.card, self.look.card_line);
        self.frame(r, rad, fill, line);
    }

    /// The line between two rows of a card.
    pub fn row_line(&mut self, x0: f32, x1: f32, y: f32) {
        let t = self.u(1.0).max(1.0);
        let c = self.look.sep;
        self.fill(Rect::new(x0, y, x1 - x0, t), 0.0, c);
    }

    /// A switch with its right edge at `right`, centred on `cy`; `t` 0 off … 1 on (animation).
    pub fn switch(&mut self, right: f32, cy: f32, t: f32, enabled: bool) -> Rect {
        let (w, h) = (self.u(46.0), self.u(26.0));
        let r = Rect::new(right - w, (cy - h / 2.0).round(), w, h);
        let track = mix(self.look.switch_off, self.look.accent, t.clamp(0.0, 1.0));
        let a = if enabled { 1.0 } else { 0.45 };
        self.fill_a(r, h / 2.0, track, a);
        let k = self.u(20.0);
        let pad = (h - k) / 2.0;
        let kx = r.x + pad + (w - k - 2.0 * pad) * t.clamp(0.0, 1.0);
        let knob = Rect::new(kx, r.y + pad, k, k);
        self.fill_a(Rect::new(knob.x, knob.y + self.u(1.0), k, k), k / 2.0, 0x000000, 0.25 * a);
        self.fill_a(knob, k / 2.0, 0xffffff, a);
        r
    }

    pub fn button_w(&mut self, label: &str) -> f32 {
        self.width(label, BODY, true) + self.u(32.0)
    }

    /// A button filling `r`; `hot`: under the mouse (or focused).
    pub fn button(&mut self, r: Rect, label: &str, kind: Btn, hot: bool) {
        let rad = self.u(8.0);
        let l = self.look;
        let (fill, line, text) = match kind {
            Btn::Normal => (if hot { l.hover } else { l.card }, l.card_line, l.fg),
            Btn::Suggested => (if hot { mix(l.card, l.accent, 0.18) } else { mix(l.card, l.accent, 0.08) }, l.accent, l.accent),
            Btn::Filled(c) => (if hot { mix(c, 0xffffff, 0.12) } else { c }, c, if crate::theme::is_light(c) { 0x16181d } else { 0xffffff }),
            Btn::Danger => (if hot { mix(l.card, l.err, 0.18) } else { l.card }, mix(l.card_line, l.err, 0.5), l.err),
            Btn::Flat => (if hot { l.hover } else { l.bg }, if hot { l.hover } else { l.bg }, l.fg),
        };
        if kind != Btn::Flat || hot {
            self.frame(r, rad, fill, line);
        }
        let tw = self.width(label, BODY, true);
        self.text((r.x + (r.w - tw) / 2.0).round(), r.cy(), label, BODY, true, text);
    }

    /// A text field filling `r`: `text` (or the placeholder), and a caret at char `caret`.
    pub fn field(&mut self, r: Rect, text: &str, placeholder: &str, focused: bool, caret: Option<usize>) {
        let rad = self.u(8.0);
        let l = self.look;
        self.frame(r, rad, l.field, if focused { l.accent } else { l.field_line });
        let pad = self.u(12.0);
        let room = r.w - 2.0 * pad;
        let x = r.x + pad;
        if text.is_empty() {
            let p = self.fit(placeholder, BODY, false, room);
            self.text(x, r.cy(), &p, BODY, false, l.faint);
        } else {
            // Keep the end (where typing happens) in view.
            let shown = self.fit_start(text, BODY, false, room);
            self.text(x, r.cy(), &shown, BODY, false, l.fg);
        }
        if let Some(at) = caret {
            let before: String = if text.is_empty() { String::new() } else { text.chars().take(at).collect() };
            let full = self.width(text, BODY, false);
            let cx = x + if full > room { room - (full - self.width(&before, BODY, false)) } else { self.width(&before, BODY, false) };
            let h = self.u(18.0);
            self.fill(Rect::new(cx.round(), (r.cy() - h / 2.0).round(), self.u(1.5).max(1.0), h), 0.0, l.fg);
        }
    }

    /// A pill: an optional dot, a label; `lit` washes it in `tint`. Returns its rect.
    pub fn chip(&mut self, x: f32, cy: f32, dot: Option<u32>, label: &str, lit: bool, tint: u32) -> Rect {
        let r = self.chip_rect(x, cy, dot.is_some(), label, lit, 0.0);
        self.chip_in(r, dot, label, lit, tint);
        r
    }

    /// Where a chip goes, `room` wider on its right (for a button of its own there).
    pub fn chip_rect(&mut self, x: f32, cy: f32, dot: bool, label: &str, lit: bool, room: f32) -> Rect {
        let h = self.u(30.0);
        let dw = if dot { self.u(16.0) } else { 0.0 };
        let w = self.u(14.0) * 2.0 + dw + self.width(label, BODY, lit) + room;
        Rect::new(x, (cy - h / 2.0).round(), w, h)
    }

    /// A chip filling `r`, its label at the start.
    pub fn chip_in(&mut self, r: Rect, dot: Option<u32>, label: &str, lit: bool, tint: u32) {
        let (h, pad, dw) = (r.h, self.u(14.0), self.u(16.0));
        let l = self.look;
        if lit {
            self.frame(r, h / 2.0, mix(l.card, tint, 0.22), tint);
        } else {
            self.frame(r, h / 2.0, l.card, l.card_line);
        }
        let mut tx = r.x + pad;
        if let Some(c) = dot {
            self.fill(Rect::new(tx, r.cy() - self.u(4.0), self.u(8.0), self.u(8.0)), self.u(4.0), c);
            tx += dw;
        }
        self.text(tx, r.cy(), label, BODY, lit, if lit { l.fg } else { l.dim });
    }

    /// An × centred on (cx, cy), from short steps (the renderer draws axis-aligned rects).
    pub fn cross(&mut self, cx: f32, cy: f32, c: u32) {
        let (arm, th) = (self.u(3.5), self.u(1.4).max(1.0));
        let steps = (arm * 2.0).ceil() as i32;
        for k in 0..=steps {
            let f = -arm + k as f32 * (2.0 * arm / steps as f32);
            self.fill(Rect::new(cx + f - th / 2.0, cy + f - th / 2.0, th, th), 0.0, c);
            self.fill(Rect::new(cx + f - th / 2.0, cy - f - th / 2.0, th, th), 0.0, c);
        }
    }

    /// A small downward triangle centred at (cx, cy).
    pub fn chevron_down(&mut self, cx: f32, cy: f32, c: u32) {
        let n = self.u(4.0) as i32;
        let t = 1.0f32.max(self.s.round());
        for k in 0..n {
            let half = (n - k) as f32 * t;
            self.fill(Rect::new(cx - half, cy - n as f32 * t / 2.0 + k as f32 * t, half * 2.0, t), 0.0, c);
        }
    }

    /// The keyboard focus around `r` (corner radius `rad`), on a surface of colour `under`. Drawn
    /// before the widget: an accent ring is a rounded rect with the surface inset over it.
    pub fn focus_ring(&mut self, r: Rect, rad: f32, under: u32) {
        let t = self.u(2.0).max(1.0);
        let g = self.u(2.0);
        let c = self.look.accent;
        let gap = Rect::new(r.x - g, r.y - g, r.w + 2.0 * g, r.h + 2.0 * g);
        let o = Rect::new(gap.x - t, gap.y - t, gap.w + 2.0 * t, gap.h + 2.0 * t);
        self.fill(o, rad + g + t, c);
        self.fill(gap, rad + g, under);
    }

    /// A thin overlay scrollbar in `track` for content `total` high, `view` shown from `offset`:
    /// wider under the pointer, where it can be taken hold of (App does the dragging).
    pub fn scrollbar(&mut self, id: BarId, track: Rect, total: f32, view: f32, offset: f32) {
        if total <= view + 0.5 {
            return;
        }
        let mut bar = Bar { id, track, total, view, offset, least: self.u(30.0), grip: Rect::default() };
        let (y, h) = bar.thumb();
        let (y, h) = (y.round(), h.round());
        let around = self.u(4.0);
        bar.grip = Rect::new(track.r() - self.u(16.0), y - around, self.u(16.0), h + 2.0 * around);
        let (w, a) = match self.hand.lit(&bar) {
            Lit::Rest => (self.u(5.0), 0.32),
            Lit::Over => (self.u(10.0), 0.45),
            Lit::Held => (self.u(10.0), 0.6),
        };
        let c = self.look.fg;
        self.fill_a(Rect::new(track.r() - w - self.u(3.0), y, w, h), w / 2.0, c, a);
        self.bars.push(bar);
    }

    /// A key name drawn as a keycap ("Enter", "Tab", "Ctrl+O").
    pub fn key_cap(&mut self, x: f32, cy: f32, k: &str) -> f32 {
        let pad = self.u(6.0);
        let w = self.width(k, SMALL, true) + pad * 2.0;
        let h = self.u(20.0);
        let r = Rect::new(x, (cy - h / 2.0).round(), w, h);
        let l = self.look;
        self.frame(r, self.u(5.0), l.card, l.card_line);
        self.text(x + pad, cy, k, SMALL, true, l.dim);
        w
    }

    /// A row of key hints: [(key, what it does)], from `x`; its end.
    pub fn key_hints(&mut self, x: f32, cy: f32, hints: &[(&str, &str)], max_x: f32) -> f32 {
        let mut x = x;
        for (k, what) in hints {
            let need = self.width(k, SMALL, true) + self.u(12.0) + self.u(6.0) + self.width(what, SMALL, false) + self.u(18.0);
            if x + need > max_x {
                break;
            }
            x += self.key_cap(x, cy, k) + self.u(6.0);
            let c = self.look.faint;
            x += self.text(x, cy, what, SMALL, false, c) + self.u(18.0);
        }
        x
    }
}

/// Draw a page's ops.
pub fn play(ops: &[Op], r: &mut Renderer, fonts: &mut Fonts) {
    for op in ops {
        match op {
            Op::Fill { r: q, rad, c, a } => {
                if *rad > 0.0 {
                    r.rounded(q.x, q.y, q.r(), q.b(), *rad, rgba(*c, *a));
                } else {
                    r.rect(q.x, q.y, q.r(), q.b(), rgba(*c, *a));
                }
            }
            Op::Text { x, base, s, pt, bold, c, a } => {
                r.text_at(fonts, *x, *base, s, *pt, *bold, rgba(*c, *a));
            }
            Op::Ring { cx, cy, r: rad, w, c, a } => r.ring(*cx, *cy, *rad, *w, rgba(*c, *a)),
            Op::Seg { a, b, w, c, al } => r.segment(a[0], a[1], b[0], b[1], *w, rgba(*c, *al)),
            Op::Clip(c) => r.clip(c.map(|q| [q.x, q.y, q.r(), q.b()])),
            Op::Mono { x, top, s, c, st } => {
                let cw = fonts.m.cw as f32;
                let mut pen = *x;
                for ch in s.chars() {
                    let cells = crate::grid::char_width(ch).clamp(0, 2) as u8;
                    if cells > 0
                        && ch != ' '
                        && let Some(g) = fonts.glyph(ch, *st, cells)
                    {
                        r.glyph(pen, *top, &g, rgba(*c, 1.0));
                    }
                    pen += cw * cells as f32;
                }
            }
        }
    }
    r.clip(None);
}

#[cfg(test)]
pub fn test_fonts() -> Fonts {
    Fonts::new("monospace", 12.0, BODY, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting_text_cuts_with_an_ellipsis_at_either_end() {
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        let full = d.width("~/Github/crud-cli/target/debug", BODY, false);
        let end = d.fit("~/Github/crud-cli/target/debug", BODY, false, full / 2.0);
        assert!(end.ends_with('…') && d.width(&end, BODY, false) <= full / 2.0);
        let start = d.fit_start("~/Github/crud-cli/target/debug", BODY, false, full / 2.0);
        assert!(start.starts_with('…') && start.ends_with("debug"));
        assert_eq!(d.fit("short", BODY, false, 1000.0), "short");
        let sub = "personal · ~/Github/crud-cli/target";
        let w = |d: &mut Desk, s: &str| d.width(s, BODY, false);
        let room = w(&mut d, sub);
        assert_eq!(d.fit_path(sub, BODY, false, room), sub, "what fits stays");
        let room = w(&mut d, "personal · …/crud-cli/target") + 1.0;
        assert_eq!(d.fit_path(sub, BODY, false, room), "personal · …/crud-cli/target", "folders go from the start");
        let room = w(&mut d, "personal · …/target") + 1.0;
        assert_eq!(d.fit_path(sub, BODY, false, room), "personal · …/target");
        let room = w(&mut d, "personal · …/tar");
        let cut = d.fit_path(sub, BODY, false, room);
        assert!(cut.starts_with("personal · …") && cut.ends_with("get"), "{cut}");
        let room = w(&mut d, "pers");
        let cut = d.fit_path(sub, BODY, false, room);
        assert!(cut.starts_with("pe") && cut.ends_with("…") && !cut.contains(" · "), "no room for a path: cut at the end ({cut})");
        let max = d.width("one two three", BODY, false) + 1.0;
        let lines = d.wrap("one two three four five six", BODY, false, max);
        assert_eq!(lines[0], "one two three");
    }
}
