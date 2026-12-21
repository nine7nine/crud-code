//! Bars that open: the look Crud-Code's own tools share (a report's sections, a build's files, a
//! sanitizer's problems, a repository's parts). A header line (its status as a pill, a summary,
//! its buttons at the right), then one card of bars, each washed softly in a hue of its own (as a
//! file's kind tints its page), with a chevron, its title, a count, the worst of its marks while
//! it's closed and a glimpse of what it holds; a click opens it under its bar, or closes it.

use crate::desk::{self, Desk, Rect};
use crate::scroll::{self, BarId, Lit};

/// A card's padding at the sides.
pub const PAD: f32 = 14.0;
/// A bar's height.
pub const BAR: f32 = 36.0;
/// Lines' pitch, × a line's height: close, as the text is as big as the conversation's and the
/// rows no taller than they were.
pub const LINE: f32 = 1.2;
/// Small lines' pitch, × their height.
pub const SMALL_LINE: f32 = 1.3;
/// Bars' colours in turn: hues that don't read as a status.
pub const HUES: [u32; 8] = [0x3e6fd0, 0x1f9488, 0x7b5fd1, 0xb7791f, 0x1d93a8, 0xc93d6a, 0x5f8a6e, 0x9b4fc2];

/// Words in their colours: a header's summary, a bar's tail.
pub type Words = Vec<(String, u32)>;

/// One section's bar.
pub struct Bar<'a> {
    pub title: &'a str,
    /// Dim words after its title (a file's folder).
    pub sub: &'a str,
    /// How many things it holds (shown if more than one).
    pub count: usize,
    /// The worst of its marks, shown while it's closed: the mark and its colour.
    pub worst: Option<(&'a str, u32)>,
    /// Words at its right end, each in its colour ("1 error", "ASan").
    pub tail: &'a [(String, u32)],
    /// What it holds, in short, shown while it's closed.
    pub preview: &'a str,
    pub hue: u32,
    pub open: bool,
    /// It holds something (it opens).
    pub folds: bool,
}

impl Bar<'_> {
    /// Its title, count and mark: how far along the previews start, at least.
    pub fn lead(&self, d: &mut Desk) -> f32 {
        if self.title.is_empty() {
            return 0.0;
        }
        d.width(self.title, desk::BODY, true) + if self.count > 1 { d.u(8.0) + d.width(&self.count.to_string(), desk::SMALL, false) } else { 0.0 } + if self.worst.is_some() { d.u(22.0) } else { 0.0 }
    }
}

/// Where bars' previews start: after the widest of their titles, no further than 40% across.
pub fn lead(d: &mut Desk, bars: &[Bar], w: f32) -> f32 {
    bars.iter().map(|b| b.lead(d)).fold(0.0, f32::max).min((w - 2.0 * d.u(PAD)) * 0.4)
}

/// A bar from `top`, between `x` and `x + w`, its previews from `lead` past its title's start:
/// where it can be clicked, and the y under it.
pub fn bar(d: &mut Desk, b: &Bar, x: f32, top: f32, w: f32, lead: f32, mouse: Option<(f32, f32)>) -> (Rect, f32) {
    let l = d.look;
    let pad = d.u(PAD);
    let (ix, right) = (x + pad, x + w - pad);
    let tx = ix + d.u(18.0);
    // Its words besides its title: softer than it, but as readable on its wash.
    let soft = desk::mix(l.fg, l.dim, 0.3);
    let y = top + d.u(3.0);
    let bh = d.u(BAR);
    let cy = y + bh / 2.0;
    // Washed in its colour (more under the pointer).
    let q = Rect::new(x + d.u(4.0), y + d.u(1.5), w - d.u(8.0), bh - d.u(3.0));
    let hot = b.folds && mouse.is_some_and(|(mx, my)| q.contains(mx, my));
    let wash = if l.light { 0.11 } else { 0.16 } + if hot { 0.08 } else { 0.0 };
    d.frame(q, d.u(8.0), desk::mix(l.card, b.hue, wash), desk::mix(l.card_line, b.hue, 0.4));
    if b.folds {
        let c = desk::mix(b.hue, l.fg, 0.35);
        if b.open {
            d.chevron_down(ix + d.u(5.0), cy, c);
        } else {
            d.text(ix + d.u(2.0), cy, "›", desk::BIG, false, c);
        }
    }
    // Its words at the right end, right to left.
    let mut end = right;
    for (t, c) in b.tail.iter().rev() {
        end = d.text_right(end, cy, t, desk::SMALL, false, *c) - d.u(12.0);
    }
    let own = b.lead(d) - d.width(b.title, desk::BODY, true);
    let title = d.fit(b.title, desk::BODY, true, (lead.max(own + d.u(40.0)) - own).min(end - tx - own).max(d.u(30.0)));
    let mut cx = tx + d.text(tx, cy, &title, desk::BODY, true, l.fg);
    if b.count > 1 {
        cx += d.u(8.0);
        cx += d.text(cx, cy, &b.count.to_string(), desk::SMALL, false, soft);
    }
    if let Some((m, c)) = b.worst.filter(|_| !b.open) {
        badge(d, cx + d.u(15.0), cy, m, c, d.u(7.0), desk::SMALL);
        cx += d.u(22.0);
    }
    // Its folder, then (closed) a glimpse of it, as room allows: as readable as the rest (never
    // faint on its wash).
    if !b.sub.is_empty() && end - cx > d.u(60.0) {
        let s = d.fit_start(b.sub, desk::BODY, false, (end - cx - d.u(12.0)).min(if b.open { f32::MAX } else { d.u(280.0) }));
        cx += d.u(12.0) + d.text(cx + d.u(12.0), cy, &s, desk::BODY, false, soft);
    }
    if !b.open && !b.preview.is_empty() {
        let px = (tx + lead + d.u(24.0)).max(cx + d.u(16.0));
        if end - px > d.u(60.0) {
            let p = d.fit(b.preview, desk::BODY, false, end - px);
            d.text(px, cy, &p, desk::BODY, false, soft);
        }
    }
    (q, y + bh)
}

/// A tool's header line from `top`: its status as a pill (its word and colour), then its summary
/// (pieces in their colours, " · " between them) as far as `right` (where its buttons start),
/// wrapping, or under it all if there's no room beside. The y under it.
pub fn header(d: &mut Desk, x: f32, top: f32, w: f32, right: f32, status: Option<(&str, u32)>, summary: &[(String, u32)]) -> f32 {
    let l = d.look;
    let y = top + d.u(2.0);
    let bh = d.u(30.0);
    let cy = y + bh / 2.0;
    let bp = (d.line_h(desk::BODY) * LINE).round();
    let mut sx = x + d.u(2.0);
    if let Some((word, c)) = status {
        let pw = d.width(word, desk::SMALL, true) + d.u(20.0);
        pill(d, sx + pw, cy, word, c);
        sx += pw + d.u(10.0);
    }
    let mut bottom = y + bh;
    if summary.is_empty() {
        return bottom;
    }
    let room = right - d.u(16.0) - sx;
    let (lx, lw, mut ly) = if room >= d.u(140.0) { (sx, room, cy - bp / 2.0) } else { (x + d.u(2.0), w - d.u(4.0), bottom + d.u(4.0)) };
    // The pieces laid a word at a time, so a long one wraps where a word ends.
    let sep = d.width(" · ", desk::BODY, false);
    let space = d.width(" ", desk::BODY, false);
    let mut px = lx;
    for (k, (t, c)) in summary.iter().enumerate() {
        if k > 0 {
            if px + sep > lx + lw {
                (px, ly) = (lx, ly + bp);
            } else {
                px += d.text(px, ly + bp / 2.0, " · ", desk::BODY, false, l.faint);
            }
        }
        for (j, word) in t.split(' ').enumerate() {
            let ww = d.width(word, desk::BODY, false);
            if px > lx && px + ww > lx + lw {
                (px, ly) = (lx, ly + bp);
            } else if j > 0 {
                px += space;
            }
            let word = if ww > lw { d.fit(word, desk::BODY, false, lw) } else { word.to_string() };
            px += d.text(px, ly + bp / 2.0, &word, desk::BODY, false, *c);
        }
    }
    bottom = bottom.max(ly + bp);
    bottom
}

/// Buttons in a row, the last at `right`, from `y`: (label, lit?) each, with their acts; the x
/// left of them.
pub fn buttons<A: Copy>(d: &mut Desk, right: f32, y: f32, list: &[(&str, A)], mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, A)) -> f32 {
    let mut r = right;
    for &(label, act) in list.iter().rev() {
        let bw = d.width(label, desk::BODY, true) + d.u(26.0);
        let q = Rect::new(r - bw, y, bw, d.u(30.0));
        d.button(q, label, desk::Btn::Normal, mouse.is_some_and(|(mx, my)| q.contains(mx, my)));
        hit(q, act);
        r = q.x - d.u(8.0);
    }
    r
}

/// A rounded label in `c`, its right edge at `right`: its width.
pub fn pill(d: &mut Desk, right: f32, cy: f32, text: &str, c: u32) -> f32 {
    let l = d.look;
    let h = d.u(22.0);
    let w = d.width(text, desk::SMALL, true) + d.u(20.0);
    let r = Rect::new(right - w, (cy - h / 2.0).round(), w, h);
    d.fill(r, h / 2.0, desk::mix(l.card, c, if l.light { 0.14 } else { 0.2 }));
    d.text(r.x + d.u(10.0), cy, text, desk::SMALL, true, c);
    w
}

/// A mark in `c` on a soft disc of it (radius `r`).
pub fn badge(d: &mut Desk, cx: f32, cy: f32, mark: &str, c: u32, r: f32, pt: f32) {
    let l = d.look;
    d.fill(Rect::new((cx - r).round(), (cy - r).round(), 2.0 * r, 2.0 * r), r, desk::mix(l.card, c, if l.light { 0.16 } else { 0.24 }));
    let w = d.width(mark, pt, true);
    d.text(cx - w / 2.0, cy, mark, pt, true, c);
}

/// What was drawn since `mark` put on a card `r` (drawn under it).
pub fn under_card(d: &mut Desk, mark: usize, r: Rect) {
    let over: Vec<desk::Op> = d.ops.drain(mark..).collect();
    d.card(r);
    d.ops.extend(over);
}

/// A "Show N more" row from `y` (at `tx`), between `x` and `x + w`: where it's clicked, the y
/// under it.
pub fn more(d: &mut Desk, said: &str, x: f32, y: f32, w: f32, tx: f32, mouse: Option<(f32, f32)>) -> (Rect, f32) {
    let l = d.look;
    let rh = d.u(32.0);
    let q = Rect::new(x + d.u(5.0), y + d.u(3.0), w - d.u(10.0), rh - d.u(6.0));
    if mouse.is_some_and(|(mx, my)| q.contains(mx, my)) {
        d.fill(q, d.u(7.0), l.hover);
    }
    d.text(tx, y + rh / 2.0, said, desk::BODY, true, l.accent);
    (q, y + rh)
}

/// Whether every bar is open: `starts` says how each starts (its number, and whether open),
/// `flipped` which are turned the other way.
pub fn all_open(starts: &[(usize, bool)], flipped: &[usize]) -> bool {
    starts.iter().all(|&(k, open)| open != flipped.contains(&k))
}

/// Every bar opened, or, if they all are, every one shut.
pub fn all(starts: &[(usize, bool)], flipped: &mut Vec<usize>) {
    let open = !all_open(starts, flipped);
    *flipped = starts.iter().filter(|&&(_, s)| s != open).map(|&(k, _)| k).collect();
}

/// The button opening every bar ("Expand"), or shutting them all ("Collapse"), its
/// right edge at `right`, as long as it stays right of `left` (none for fewer than two bars):
/// the x left of it.
#[allow(clippy::too_many_arguments)]
pub fn all_button(d: &mut Desk, left: f32, right: f32, y: f32, starts: &[(usize, bool)], flipped: &[usize], mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, crate::panel::Act)) -> f32 {
    let label = if all_open(starts, flipped) { "Collapse" } else { "Expand" };
    if starts.len() < 2 || right - d.width(label, desk::BODY, true) - d.u(26.0) < left {
        return right;
    }
    buttons(d, right, y, &[(label, crate::panel::Act::All)], mouse, hit)
}

/// `k` in the set if it wasn't, out of it if it was (a bar's click turning its default round).
pub fn flip(set: &mut Vec<usize>, k: usize) {
    match set.iter().position(|&o| o == k) {
        Some(at) => {
            set.remove(at);
        }
        None => set.push(k),
    }
}

/// How far a wheel's line moves a list (logical pixels).
pub const WHEEL: f32 = 60.0;

/// Long lists scrolled in their windows: each one's (its number, how far down, how far it goes),
/// in logical pixels.
#[derive(Debug, Default)]
pub struct Scrolls(Vec<(usize, f32, f32)>);

impl Scrolls {
    /// List `k`'s offset, in physical pixels at `scale`.
    pub fn off(&self, k: usize, scale: f32) -> f32 {
        self.0.iter().find(|e| e.0 == k).map_or(0.0, |e| (e.1 * scale).round())
    }
    /// How far list `k` can go (physical pixels at `scale`), as it was just drawn: its offset kept
    /// within it.
    pub fn room(&mut self, k: usize, most: f32, scale: f32) {
        let most = (most / scale).max(0.0);
        match self.0.iter_mut().find(|e| e.0 == k) {
            Some(e) => (e.1, e.2) = (e.1.min(most), most),
            None => self.0.push((k, 0.0, most)),
        }
    }
    /// List `k` scrolled to `to` (logical pixels), as far as it goes.
    pub fn to(&mut self, k: usize, to: f32) {
        if let Some(e) = self.0.iter_mut().find(|e| e.0 == k) {
            e.1 = to.clamp(0.0, e.2);
        }
    }
    /// The wheel over list `k` (`lines` up, or down if less than none): whether it moved (at
    /// its end it doesn't, and the conversation scrolls instead).
    pub fn wheel(&mut self, k: usize, lines: f32) -> bool {
        let Some(e) = self.0.iter_mut().find(|e| e.0 == k) else { return false };
        let to = (e.1 - lines * WHEEL).clamp(0.0, e.2);
        let moved = (to - e.1).abs() > 0.01;
        e.1 = to;
        moved
    }
}

/// A long list's window, `win`, onto what was drawn since `mark` (from `win.y - off`, `full`
/// tall): it's clipped to it, with a thumb at its right saying where it is. The clicks gathered
/// while it was drawn (`inner`) go to `hit` as far as they're in it, then the window itself, for
/// the wheel (as list `k`).
#[allow(clippy::too_many_arguments)]
pub fn window(d: &mut Desk, mark: usize, win: Rect, full: f32, off: f32, inner: Vec<(Rect, crate::panel::Act)>, k: u16, hit: &mut dyn FnMut(Rect, crate::panel::Act)) {
    let l = d.look;
    let now = d.clip_now();
    let c = now.map_or(win, |c| win.and(&c));
    d.ops.insert(mark, desk::Op::Clip(Some(c)));
    d.ops.push(desk::Op::Clip(now));
    if full > win.h + 0.5 {
        let mut bar = scroll::Bar { id: BarId::List(d.block, k), track: win, total: full, view: win.h, offset: off, least: d.u(24.0), grip: Rect::default() };
        let (ty, th) = bar.thumb();
        let (ty, th) = (ty.round(), th.round());
        bar.grip = Rect::new(win.r() - d.u(14.0), ty - d.u(3.0), d.u(14.0), th + d.u(6.0)).and(&c);
        let (tw, a) = match d.hand.lit(&bar) {
            Lit::Rest => (d.u(4.0), 0.0),
            Lit::Over => (d.u(9.0), 0.14),
            Lit::Held => (d.u(9.0), 0.28),
        };
        d.fill(Rect::new(win.r() - tw - d.u(3.0), ty, tw, th), tw / 2.0, desk::mix(l.card, l.fg, if l.light { 0.22 } else { 0.28 } + a));
        d.bars.push(bar);
    }
    for (r, a) in inner {
        let r = r.and(&win);
        if r.w > 0.0 && r.h > 0.0 {
            hit(r, a);
        }
    }
    hit(win, crate::panel::Act::Scroll(k));
}
