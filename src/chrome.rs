//! The window's own decorations: a borderless glass window with a title bar holding the window
//! buttons (coloured dots, on the side the desktop puts them), ☰ (the sidebar) and one tab per
//! session, each marked with its account. Move and resize go through SDL's hit-test, so the
//! compositor runs them.
//!
//! Tabs that don't all fit scroll along the bar (the wheel, the ‹ › buttons at its ends, which
//! count the tabs out of sight that way and light up when one of them wants you); the current
//! tab is always brought into view. ☰ draws the tabs into itself, quickly, fading as they go, for
//! the sidebar to show in their place (main.rs); closing it sends them back out.
//!
//! The button layout and hit-test follow CodeName's csd.rs (same owner; it came from
//! teams-sdl-cef's), the look AzVPNlx's title bar.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use sdl3::video::HitTestResult;

use crate::fonts::Fonts;
use crate::render::{Renderer, rgba};
use crate::theme::Palette;

/// Logical sizes (multiplied by the display scale).
pub const BAR_H: f32 = 40.0;
pub const WINDOW_RADIUS: f32 = 10.0;
const RESIZE_BORDER: f32 = 6.0;
const CORNER_GRAB: f32 = 20.0;
const DOT_R: f32 = 7.0;
const DOT_SPACING: f32 = 22.0;
const EDGE_MARGIN: f32 = 18.0;
const TAB_GAP: f32 = 6.0;
pub const TAB_PAD: f32 = 14.0;
/// The terminals' mark (the title bar's button, a tab's terminal button).
pub const TERM_GLYPH: &str = ">_";
const TAB_MAX_W: f32 = 260.0;
/// When they don't all fit, no tab is wider than this.
const TAB_SQUEEZED_W: f32 = 180.0;
/// The ‹ › buttons' width.
const MORE_W: f32 = 44.0;
/// One wheel line along the tabs, and a held tab at an edge's speed (per second).
const WHEEL_PX: f32 = 60.0;
const EDGE_PX: f32 = 700.0;
/// How long the tabs take to go into ☰ (or come back out).
const AWAY_SECS: f32 = 0.14;

const CLOSE: u32 = 0xe0606a;
const MIN: u32 = 0xebcb8b;
const MAX: u32 = 0xa3be8c;

/// The work account's mark; the personal account's is the theme's accent.
pub const WORK_COLOUR: u32 = 0xe0a35a;
/// A scratch chat's colour, in its header (it goes when the tab closes).
pub const SCRATCH_COLOUR: u32 = 0xb59cf0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Close,
    Minimize,
    Maximize,
}

/// What the bar shows for one tab.
pub struct Tab {
    pub title: String,
    /// The account's name ("personal", "work", …).
    pub account: String,
    /// Marked in the work colour rather than the accent.
    pub work: bool,
    /// A scratch tab not kept (deleted when it closes): its mark is a zig-zag.
    pub scratch: bool,
    /// Name the account too: its colour doesn't say which (two accounts of the same kind).
    pub named: bool,
    /// Something happened in it while it wasn't the current tab.
    pub attention: bool,
    /// What its dot shows.
    pub activity: Activity,
    /// The working line's colour while Claude works: the dot takes it.
    pub hue: Option<u32>,
    /// A terminal is open for its account and folder (its terminal button lit).
    pub terminal: bool,
    /// A host's tab: Some(true) another computer's, Some(false) this computer's host's (an
    /// outline says so, fainter for this computer's).
    pub hosted: Option<bool>,
}

/// What a tab's dot shows (the tab bar's and the sidebar's alike).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Activity {
    #[default]
    Still,
    /// Claude is working: the dot breathes, a soft ring leaving it now and then.
    Working,
    /// A question or permission waits, in a tab not in front: rings pulse out of the dot.
    Needs,
    /// Finished (or asking, in front) since it was last looked at: a still ring round the dot.
    Done,
}

impl Activity {
    /// It moves (the window draws often for it).
    pub fn moves(self) -> bool {
        matches!(self, Activity::Working | Activity::Needs)
    }
}

/// One shape of a tab's dot: a disc or a ring (`w` wide) of radius `r`, at `a` opacity; or a
/// scratch tab's zig-zag, its points (from its middle) joined by lines `w` wide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DotPart {
    Disc { r: f32, a: f32 },
    Ring { r: f32, w: f32, a: f32 },
    Zig { pts: [[f32; 2]; 6], w: f32, a: f32 },
}

/// A scratch tab's mark: a scribble, as by hand (uneven, not a letter's shape), small at its ends
/// and big in the middle, `r` from its middle across; its points at `k` of their height (a wave
/// runs through them while Claude works).
fn zig(r: f32, k: [f32; 6], px: f32, a: f32) -> DotPart {
    const SCRIBBLE: [[f32; 2]; 6] = [[-1.2, 0.08], [-0.82, -0.3], [-0.32, 0.64], [0.18, -0.68], [0.68, 0.32], [1.15, -0.06]];
    let mut pts = SCRIBBLE;
    for (p, k) in pts.iter_mut().zip(k) {
        *p = [p[0] * r, p[1] * r * k];
    }
    DotPart::Zig { pts, w: 1.6 * px, a }
}

/// What a mark is: a tab's dot, a hollow one (a session that isn't one of this window's tabs), or
/// a scratch chat's scribble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Dot,
    Hollow,
    Scribble,
}

/// A tab's mark, of radius `r`, showing `act` at `t` seconds on the clock; `px` a pixel at this
/// scale.
pub fn dot_parts(act: Activity, shape: Shape, r: f32, t: f32, px: f32) -> Vec<DotPart> {
    use std::f32::consts::TAU;
    let scratch = shape == Shape::Scribble;
    // A scratch tab's scribble wriggles while Claude works: a wave along it.
    let wave = |i: usize| if act == Activity::Working { 0.55 + 0.45 * (t / 1.1 * TAU - i as f32 * 0.9).sin() } else { 1.0 };
    let body = |r: f32, a: f32| match shape {
        Shape::Dot => DotPart::Disc { r, a },
        Shape::Hollow => DotPart::Ring { r, w: 2.0 * px, a },
        Shape::Scribble => zig(r, [0, 1, 2, 3, 4, 5].map(wave), px, a),
    };
    let out = |q: f32| 1.0 - (1.0 - q).powi(2);
    match act {
        Activity::Still => vec![body(r, 1.0)],
        Activity::Working => {
            let breath = 0.5 + 0.5 * (t / 2.2 * TAU).sin();
            let q = (t / 2.2).fract();
            let (size, a) = if scratch { (r, 1.0) } else { (r * (0.9 + 0.1 * breath), 0.6 + 0.4 * breath) };
            vec![DotPart::Ring { r: r * (1.0 + 0.8 * out(q)), w: 1.2 * px, a: 0.45 * (1.0 - q).powf(1.6) }, body(size, a)]
        }
        Activity::Needs => {
            let q = (t / 1.3).fract();
            vec![DotPart::Ring { r: r * (1.05 + 0.9 * out(q)), w: 1.5 * px, a: 0.75 * (1.0 - q).powf(1.3) }, body(r, 1.0)]
        }
        Activity::Done => vec![DotPart::Ring { r: r * 1.75, w: 1.2 * px, a: 0.55 }, body(r, 1.0)],
    }
}

/// Seconds on the window's clock, for animations that should keep in step wherever they're drawn
/// (a tab's dot in the bar and in the sidebar).
pub fn clock() -> f32 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // (Wrapping once a day keeps an f32's steps small; every period divides it near enough.)
    (START.get_or_init(Instant::now).elapsed().as_secs_f64() % 86_400.0) as f32
}

impl Tab {
    /// What the tab says: its folder, after the account's name only when the colour isn't enough.
    pub fn label(&self) -> String {
        if self.named { format!("{} · {}", self.account, self.title) } else { self.title.clone() }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// What the hit-test callback needs (pixels), refreshed every frame.
#[derive(Default)]
pub struct HitGeom {
    pub w: f32,
    pub h: f32,
    pub bar_h: f32,
    /// Clickable things in the bar: they take clicks, not drags.
    pub controls: Vec<Rect>,
    pub density: f32,
    pub scale: f32,
    pub maximized: bool,
}

pub type SharedGeom = Arc<Mutex<HitGeom>>;

/// What a click in the bar landed on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Button(Button),
    Tab(usize),
    /// A tab's × (its dot, under the pointer).
    CloseTab(usize),
    /// A tab's terminal button.
    TabTerminal(usize),
    NewTab,
    Settings,
    /// The switch for reopening the tabs at start.
    Reopen,
    /// The terminals (shown, or back to the conversation).
    Terminal,
    /// ☰: the sidebar.
    Menu,
    /// ‹ ›: the tabs out of sight that way.
    More(i8),
}

pub struct Chrome {
    /// Its text's size in points (as drawn last).
    pt: f32,
    pub buttons: Vec<Button>,
    pub left: bool,
    /// Reopening the tabs at start is on (its switch, beside the settings button, lit).
    pub reopen: bool,
    /// Your terminals (the home folder's) are shown.
    pub terminal: bool,
    /// Some are open (their button lit).
    pub terminals_open: bool,
    pub hover: Option<Hit>,
    /// A tab being dragged: its index and where its left edge is (it follows the pointer).
    pub drag: Option<(usize, f32)>,
    /// The tabs put away in ☰ (for the sidebar), and how far they've gone (0 here … 1 away).
    away: bool,
    away_t: f32,
    /// The tabs' scroll along the bar (pixels): where it is, where it's going, how far it goes.
    scroll: f32,
    scroll_to: f32,
    scroll_max: f32,
    /// The stretch they scroll in, as last drawn.
    view: (f32, f32),
    /// The bar from ☰ to the terminal button: the wheel scrolls the tabs there.
    strip: Rect,
    /// The current tab and how many there were, as last brought into view.
    shown: Option<(usize, usize)>,
    /// A held tab is at an edge: the way the tabs scroll under it.
    edge: f32,
    /// Each tab's (left, right) as last laid out, in view or not.
    slots: Vec<(f32, f32)>,
    /// The tabs out of sight to the left and the right, as last drawn.
    pub hidden: (usize, usize),
    last: Option<Instant>,
    /// This frame's clickable rectangles.
    hits: Vec<(Rect, Hit)>,
}

/// Where the tabs go along the bar, for tabs `natural` wide from `start` to `limit` (the new-tab
/// button, `plus` wide, included).
#[derive(Clone, Debug)]
pub struct Strip {
    /// Each tab's width, and its left edge from the strip's start (before scrolling).
    pub widths: Vec<f32>,
    pub offsets: Vec<f32>,
    /// What shows of them: the stretch they scroll in.
    pub x0: f32,
    pub x1: f32,
    /// How far they scroll (0: they all fit), and the ‹ › buttons then.
    pub max: f32,
    pub more: Option<(Rect, Rect)>,
    /// The new-tab button's left edge: after the last tab, or at the end when they don't fit.
    pub plus_x: f32,
}

impl Strip {
    pub fn new(natural: &[f32], start: f32, limit: f32, plus: f32, gap: f32, more_w: f32, squeezed: f32) -> Strip {
        let total = |w: &[f32]| w.iter().sum::<f32>() + gap * w.len().saturating_sub(1) as f32;
        let room = limit - start - plus - gap;
        let mut widths = natural.to_vec();
        if total(&widths) > room {
            for w in &mut widths {
                *w = w.min(squeezed);
            }
        }
        let mut offsets = Vec::with_capacity(widths.len());
        let mut at = 0.0;
        for w in &widths {
            offsets.push(at);
            at += w + gap;
        }
        let all = total(&widths);
        if all <= room {
            let plus_x = if widths.is_empty() { start } else { start + all + gap };
            return Strip { widths, offsets, x0: start, x1: start + all, max: 0.0, more: None, plus_x };
        }
        let plus_x = limit - plus;
        let left = Rect { x0: start, y0: 0.0, x1: start + more_w, y1: 0.0 };
        let right = Rect { x0: plus_x - gap - more_w, y0: 0.0, x1: plus_x - gap, y1: 0.0 };
        let (x0, x1) = (left.x1 + gap, right.x0 - gap);
        Strip { widths, offsets, x0, x1, max: (all - (x1 - x0)).max(0.0), more: Some((left, right)), plus_x }
    }

    /// The scroll nearest `scroll` that shows all of tab `i`.
    pub fn reveal(&self, i: usize, scroll: f32) -> f32 {
        let (Some(&a), Some(&w)) = (self.offsets.get(i), self.widths.get(i)) else { return scroll };
        let view = self.x1 - self.x0;
        let s = if a < scroll {
            a
        } else if a + w > scroll + view {
            a + w - view
        } else {
            scroll
        };
        s.clamp(0.0, self.max)
    }
}

impl Chrome {
    pub fn from_system() -> Chrome {
        let (left, buttons) = kde_layout().or_else(gnome_layout).unwrap_or((true, vec![Button::Close, Button::Minimize, Button::Maximize]));
        Chrome {
            pt: 10.5,
            buttons,
            left,
            reopen: false,
            terminal: false,
            terminals_open: false,
            hover: None,
            drag: None,
            away: false,
            away_t: 0.0,
            scroll: 0.0,
            scroll_to: 0.0,
            scroll_max: 0.0,
            view: (0.0, 0.0),
            strip: Rect::default(),
            shown: None,
            edge: 0.0,
            slots: Vec::new(),
            hidden: (0, 0),
            last: None,
            hits: Vec::new(),
        }
    }

    /// Put the tabs away in ☰ (for the sidebar), or bring them back out.
    pub fn put_away(&mut self, away: bool) {
        self.away = away;
        self.hover = None;
    }

    /// Put away already (the window opens with the sidebar shown).
    pub fn put_away_now(&mut self) {
        self.away = true;
        self.away_t = 1.0;
    }

    /// How far the tabs have gone into ☰: 0 here … 1 away.
    pub fn tabs_gone(&self) -> f32 {
        self.away_t
    }

    /// Something is on its way (the tabs going or coming, or scrolling).
    pub fn animating(&self) -> bool {
        self.away_t != if self.away { 1.0 } else { 0.0 } || (self.scroll - self.scroll_to).abs() > 0.5 || self.edge != 0.0
    }

    /// Move what's on its way on to `now` (once a frame, before drawing).
    pub fn tick(&mut self, now: Instant, scale: f32) {
        // A frame's step at most: after a quiet spell, the first frame doesn't jump.
        let dt = self.last.map_or(0.0, |l| now.saturating_duration_since(l).as_secs_f32()).min(1.0 / 30.0);
        self.last = Some(now);
        let target = if self.away { 1.0 } else { 0.0 };
        let step = dt / AWAY_SECS;
        self.away_t = if self.away_t < target { (self.away_t + step).min(target) } else { (self.away_t - step).max(target) };
        if self.edge != 0.0 {
            self.scroll_to = (self.scroll_to + self.edge * EDGE_PX * scale * dt).clamp(0.0, self.scroll_max);
        }
        self.scroll += (self.scroll_to - self.scroll) * (1.0 - (-dt * 16.0).exp());
        if (self.scroll_to - self.scroll).abs() <= 0.5 {
            self.scroll = self.scroll_to;
        }
    }

    /// The wheel over the bar: `down` lines (positive: away, toward the first tab), `across`
    /// (positive: to the right). False when it wasn't over the tabs.
    pub fn wheel(&mut self, x: f32, y: f32, down: f32, across: f32, scale: f32) -> bool {
        if !self.strip.contains(x, y) || self.away {
            return false;
        }
        self.scroll_to = (self.scroll_to + (across - down) * WHEEL_PX * scale).clamp(0.0, self.scroll_max);
        true
    }

    /// ‹ or › (`way` -1 or 1): most of a view along.
    pub fn page(&mut self, way: i8) {
        let view = self.view.1 - self.view.0;
        self.scroll_to = (self.scroll_to + way as f32 * view * 0.8).clamp(0.0, self.scroll_max);
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// The tabs as last laid out, in order, in view or not: each one's (left, right).
    pub fn tab_slots(&self) -> Vec<(f32, f32)> {
        self.slots.clone()
    }

    /// Tab `i` as it shows in the bar (what of it shows), if it does.
    pub fn tab_rect(&self, i: usize) -> Option<Rect> {
        self.hits.iter().find(|h| h.1 == Hit::Tab(i)).map(|h| h.0)
    }

    /// Draw the glass and the title bar for a `w`×`h` window; record what's clickable. `pt`: its
    /// text's size in points, against fonts made for the zoomed contents (so the title bar's text
    /// stays the same size whatever the zoom).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, r: &mut Renderer, fonts: &mut Fonts, p: &Palette, w: f32, h: f32, scale: f32, pt: f32, maximized: bool, tabs: &[Tab], current: usize, side_w: f32) {
        self.pt = pt;
        self.hits.clear();
        let rad = if maximized { 0.0 } else { WINDOW_RADIUS * scale };
        let bar_h = (BAR_H * scale).round();
        // The bar (a little more opaque) and the glass below it, side by side; then a divider.
        r.rounded_top(0.0, 0.0, w, bar_h, rad, rgba(p.bars, p.bars_alpha));
        // With the sidebar shown, its strip of the glass takes the sidebar's tint, as see-through
        // as the rest (each part drawn once, clipped, so neither is doubled).
        if side_w > 0.0 {
            let tint = crate::sidebar::panel(&crate::desk::Look::new(p));
            r.clip(Some([0.0, bar_h, side_w, h]));
            r.rounded_bottom(0.0, bar_h, w, h, rad, rgba(tint, p.body_alpha));
            r.clip(Some([side_w, bar_h, w, h]));
            r.rounded_bottom(0.0, bar_h, w, h, rad, rgba(p.background, p.body_alpha));
            r.clip(None);
        } else {
            r.rounded_bottom(0.0, bar_h, w, h, rad, rgba(p.background, p.body_alpha));
        }
        r.rect(0.0, bar_h, w, bar_h + scale.max(1.0).round(), rgba(p.divider, 0.9));

        // Window buttons.
        let cy = bar_h / 2.0;
        let n = self.buttons.len();
        let mut strip_end = 0.0f32;
        for (i, &b) in self.buttons.iter().enumerate() {
            let cx = if self.left { (EDGE_MARGIN + i as f32 * DOT_SPACING) * scale } else { w - (EDGE_MARGIN + (n - 1 - i) as f32 * DOT_SPACING) * scale };
            let col = match b {
                Button::Close => CLOSE,
                Button::Minimize => MIN,
                Button::Maximize => MAX,
            };
            r.circle(cx, cy, DOT_R * scale, rgba(col, 1.0));
            if self.hover == Some(Hit::Button(b)) {
                r.circle(cx, cy, 2.5 * scale, rgba(0x000000, 0.55));
            }
            let g = (DOT_R + 4.0) * scale;
            self.hits.push((Rect { x0: cx - g, y0: cy - g, x1: cx + g, y1: cy + g }, Hit::Button(b)));
            if self.left {
                strip_end = strip_end.max(cx + DOT_R * scale);
            }
        }

        // ☰, then the tabs: after the buttons (or from the left edge when they're on the right).
        let (asc, desc) = fonts.ui_metrics_at(pt, false);
        let baseline = (cy + (asc + desc) / 2.0).round();
        let x = if self.left { strip_end + 14.0 * scale } else { 12.0 * scale };
        let right_end = if self.left { w - 12.0 * scale } else { w - (EDGE_MARGIN + n as f32 * DOT_SPACING) * scale };
        let pill_h = bar_h - 12.0 * scale;
        let (py0, py1) = (cy - pill_h / 2.0, cy + pill_h / 2.0);
        let menu = Rect { x0: x, y0: py0, x1: x + pill_h, y1: py1 };
        if self.away || self.hover == Some(Hit::Menu) {
            let a = if self.away { 0.12 } else { 0.08 };
            r.rounded(menu.x0, menu.y0, menu.x1, menu.y1, pill_h / 2.0, rgba(p.bars_fg, a));
        }
        {
            let (mcx, half, t) = ((menu.x0 + menu.x1) / 2.0, 6.0 * scale, (1.5 * scale).max(1.0));
            for k in [-1.0f32, 0.0, 1.0] {
                let y = (cy + k * 4.5 * scale).round();
                r.rect(mcx - half, y - t / 2.0, mcx + half, y + t / 2.0, rgba(p.bars_fg, if self.away { 0.95 } else { 0.7 }));
            }
        }
        self.hits.push((menu, Hit::Menu));
        // Settings: a sliders icon at the bar's right end (before the buttons when they're there).
        let gs = bar_h - 14.0 * scale;
        let gear = Rect { x0: right_end - gs, y0: cy - gs / 2.0, x1: right_end, y1: cy + gs / 2.0 };
        if self.hover == Some(Hit::Settings) {
            r.rounded(gear.x0, gear.y0, gear.x1, gear.y1, gs / 2.0, rgba(p.bars_fg, 0.08));
        }
        {
            let (gx, t) = ((gear.x0 + gear.x1) / 2.0, (1.4 * scale).max(1.0));
            let half = 6.0 * scale;
            for (k, knob) in [(-1.0f32, 0.35f32), (0.0, -0.4), (1.0, 0.15)] {
                let y = cy + k * 4.5 * scale;
                r.rect(gx - half, y - t / 2.0, gx + half, y + t / 2.0, rgba(p.bars_fg, 0.7));
                r.circle(gx + knob * half, y, 2.2 * scale, rgba(p.bars_fg, 0.9));
            }
        }
        self.hits.push((gear, Hit::Settings));
        // Reopening the tabs at start: a tab with another behind it, lit when on.
        let rs = gs;
        let reopen = Rect { x0: gear.x0 - 4.0 * scale - rs, y0: gear.y0, x1: gear.x0 - 4.0 * scale, y1: gear.y1 };
        if self.hover == Some(Hit::Reopen) {
            r.rounded(reopen.x0, reopen.y0, reopen.x1, reopen.y1, rs / 2.0, rgba(p.bars_fg, 0.08));
        }
        {
            let (rx, u) = ((reopen.x0 + reopen.x1) / 2.0, scale);
            let t = (1.4 * scale).max(1.0);
            let (front, back) = if self.reopen { (rgba(p.accent, 0.95), rgba(p.accent, 0.7)) } else { (rgba(p.bars_fg, 0.45), rgba(p.bars_fg, 0.35)) };
            // The one behind: its top and left edges, peeking out.
            let (bx0, by0, bx1, by1) = (rx - 6.5 * u, cy - 5.5 * u, rx + 3.0 * u, cy + 3.0 * u);
            r.rect(bx0 + 1.5 * u, by0, bx1, by0 + t, back);
            r.rect(bx0, by0 + 1.5 * u, bx0 + t, by1, back);
            r.rounded(rx - 3.5 * u, cy - 2.5 * u, rx + 6.5 * u, cy + 6.0 * u, 2.0 * u, front);
        }
        self.hits.push((reopen, Hit::Reopen));
        // The terminals: ">_", lit while they're shown.
        let term = Rect { x0: reopen.x0 - 4.0 * scale - rs, y0: gear.y0, x1: reopen.x0 - 4.0 * scale, y1: gear.y1 };
        let hot = self.hover == Some(Hit::Terminal);
        let tw = fonts.ui_width_at(TERM_GLYPH, pt, true);
        let (tx, ty) = (((term.x0 + term.x1 - tw) / 2.0).round(), baseline - (1.0 * scale).round());
        if self.terminals_open {
            // Lit as a tab's is: on a fill of the accent, in a lighter shade of it.
            r.rounded(term.x0, term.y0, term.x1, term.y1, 5.0 * scale, rgba(p.accent, if hot || self.terminal { 0.42 } else { 0.28 }));
            r.text_at(fonts, tx, ty, TERM_GLYPH, pt, true, rgba(crate::desk::mix(p.accent, 0xffffff, 0.55), 1.0));
        } else {
            if hot {
                r.rounded(term.x0, term.y0, term.x1, term.y1, rs / 2.0, rgba(p.bars_fg, 0.08));
            }
            r.text_at(fonts, tx, ty, TERM_GLYPH, pt, true, rgba(p.bars_fg, 0.6));
        }
        self.hits.push((term, Hit::Terminal));

        // Where the tabs go; the current one is brought into view when it changes (or the tabs
        // do), unless one is held.
        let start = menu.x1 + 6.0 * scale;
        let limit = term.x0 - 8.0 * scale;
        let gap = TAB_GAP * scale;
        let natural: Vec<f32> = tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (TAB_PAD * 2.0 * scale + 10.0 * scale + 8.0 * scale + fonts.ui_width_at(&t.label(), pt, i == current) + 9.0 * scale + fonts.ui_width_at(TERM_GLYPH, pt, false)).min(TAB_MAX_W * scale)
            })
            .collect();
        let st = Strip::new(&natural, start, limit, pill_h, gap, MORE_W * scale, TAB_SQUEEZED_W * scale);
        self.view = (st.x0, st.x1);
        self.strip = Rect { x0: menu.x1, y0: 0.0, x1: limit, y1: bar_h };
        self.scroll_max = st.max;
        if self.drag.is_none() && self.shown != Some((current, tabs.len())) {
            self.scroll_to = st.reveal(current, self.scroll_to);
            self.shown = Some((current, tabs.len()));
        }
        self.scroll_to = self.scroll_to.clamp(0.0, st.max);
        self.scroll = self.scroll.clamp(0.0, st.max);
        // A held tab at an edge scrolls them under it.
        self.edge = match self.drag {
            Some((i, at)) if st.max > 0.0 => {
                let tw = st.widths.get(i).copied().unwrap_or(0.0);
                if at < st.x0 && self.scroll_to > 0.0 {
                    -1.0
                } else if at + tw > st.x1 && self.scroll_to < st.max {
                    1.0
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };

        // Put away, the tabs go into ☰, the nearest first, fading as they go; back, they come out.
        let gone = self.tabs_gone();
        let live = gone == 0.0;
        r.clip(Some([if live { st.x0 } else { menu.x1 }, 0.0, st.x1, bar_h]));
        self.slots.clear();
        let (mut hid, mut wants) = ([0usize; 2], [false; 2]);
        let mut lifted: Option<(usize, f32)> = None;
        for (i, t) in tabs.iter().enumerate() {
            let tw = st.widths[i];
            let x0 = st.x0 + st.offsets[i] - self.scroll;
            self.slots.push((x0, x0 + tw));
            for (side, out) in [(0, x0 < st.x0 - 0.5), (1, x0 + tw > st.x1 + 0.5)] {
                if out {
                    hid[side] += 1;
                    wants[side] |= t.attention && i != current;
                }
            }
            if x0 + tw <= st.x0 || x0 >= st.x1 {
                continue;
            }
            // Cut by an edge: fainter the less of it shows.
            let shows = ((x0 + tw).min(st.x1) - x0.max(st.x0)) / tw;
            let mut fade = 0.35 + 0.65 * shows;
            let mut xd = x0;
            if !live {
                let along = ((x0 - st.x0) / (st.x1 - st.x0).max(1.0)).clamp(0.0, 1.0);
                let k = ((gone * 1.5 - 0.5 * along).clamp(0.0, 1.0)).powi(2);
                xd = x0 + (menu.x0 - x0) * k;
                fade *= 1.0 - k;
                if fade <= 0.01 {
                    continue;
                }
            }
            let rect = Rect { x0: xd, y0: py0, x1: xd + tw, y1: py1 };
            if live {
                // Only what shows takes a click.
                self.hits.push((Rect { x0: rect.x0.max(st.x0), x1: rect.x1.min(st.x1), ..rect }, Hit::Tab(i)));
            }
            if self.drag.is_some_and(|d| d.0 == i) {
                // Drawn last, on top, where the pointer has it.
                lifted = Some((i, tw));
                continue;
            }
            self.draw_tab(r, fonts, p, scale, rect, t, i, current, cy, baseline, false, fade, live.then_some((st.x0, st.x1)));
        }
        if let (Some((i, tw)), Some((_, at))) = (lifted, self.drag) {
            let x0 = at.clamp(st.x0, (st.x1 - tw).max(st.x0));
            let rect = Rect { x0, y0: py0, x1: x0 + tw, y1: py1 };
            self.draw_tab(r, fonts, p, scale, rect, &tabs[i], i, current, cy, baseline, true, 1.0, None);
        }
        r.clip(None);
        self.hidden = (hid[0], hid[1]);

        // ‹ › and the new-tab button go with the tabs.
        let a = 1.0 - gone;
        if let Some((l, rt)) = st.more
            && a > 0.01
        {
            for (way, b, k) in [(-1i8, l, 0), (1, rt, 1)] {
                let b = Rect { y0: py0, y1: py1, ..b };
                self.more_button(r, fonts, p, scale, b, way, hid[k], wants[k], a, cy, baseline);
                if live {
                    self.hits.push((b, Hit::More(way)));
                }
            }
        }
        if a > 0.01 {
            let x = st.plus_x;
            let plus = Rect { x0: x, y0: py0, x1: x + pill_h, y1: py1 };
            if live && self.hover == Some(Hit::NewTab) {
                r.rounded(plus.x0, plus.y0, plus.x1, plus.y1, pill_h / 2.0, rgba(p.bars_fg, 0.08));
            }
            let (pcx, arm, t) = (x + pill_h / 2.0, 5.0 * scale, (1.5 * scale).max(1.0));
            r.rect(pcx - arm, cy - t / 2.0, pcx + arm, cy + t / 2.0, rgba(p.bars_fg, 0.7 * a));
            r.rect(pcx - t / 2.0, cy - arm, pcx + t / 2.0, cy + arm, rgba(p.bars_fg, 0.7 * a));
            if live {
                self.hits.push((plus, Hit::NewTab));
            }
        }
    }

    /// ‹ (`way` -1) or › (1), with how many tabs are out of sight that way; in the accent when
    /// one of them wants you, faint when there are none.
    #[allow(clippy::too_many_arguments)]
    fn more_button(&mut self, r: &mut Renderer, fonts: &mut Fonts, p: &Palette, scale: f32, b: Rect, way: i8, n: usize, wants: bool, a: f32, cy: f32, baseline: f32) {
        let pill_h = b.y1 - b.y0;
        if n > 0 && self.hover == Some(Hit::More(way)) {
            r.rounded(b.x0, b.y0, b.x1, b.y1, pill_h / 2.0, rgba(p.bars_fg, 0.08 * a));
        }
        let (col, ca) = if wants {
            (p.accent, 1.0)
        } else if n > 0 {
            (p.bars_fg, 0.8)
        } else {
            (p.bars_fg, 0.25)
        };
        let c = rgba(col, ca * a);
        let num = if n > 0 { n.min(99).to_string() } else { String::new() };
        let nw = fonts.ui_width_at(&num, self.pt, false);
        let arm = 4.0 * scale;
        let gap = if n > 0 { 5.0 * scale } else { 0.0 };
        // The chevron and the count, centred together; the chevron on its own side.
        let total = arm + gap + nw;
        let x0 = (b.x0 + b.x1 - total) / 2.0;
        let (gx, tx) = if way < 0 { (x0 + arm / 2.0, x0 + arm + gap) } else { (x0 + nw + gap + arm / 2.0, x0) };
        let th = (1.6 * scale).max(1.0);
        let steps = (arm * 2.0).ceil() as i32;
        let dir = way as f32;
        for k in 0..=steps {
            let f = k as f32 / steps as f32;
            // From the tip (the side it points to) out to the two ends.
            let x = gx + dir * arm / 2.0 - dir * arm * f;
            r.rect(x - th / 2.0, cy - arm * f - th / 2.0, x + th / 2.0, cy - arm * f + th / 2.0, c);
            r.rect(x - th / 2.0, cy + arm * f - th / 2.0, x + th / 2.0, cy + arm * f + th / 2.0, c);
        }
        if n > 0 {
            r.text_at(fonts, tx, baseline, &num, self.pt, false, c);
        }
    }

    /// One tab's pill: its mark, account · title, and × (`lifted`: being dragged).
    #[allow(clippy::too_many_arguments)]
    fn draw_tab(
        &mut self,
        r: &mut Renderer,
        fonts: &mut Fonts,
        p: &Palette,
        scale: f32,
        rect: Rect,
        t: &Tab,
        i: usize,
        current: usize,
        cy: f32,
        baseline: f32,
        lifted: bool,
        fade: f32,
        view: Option<(f32, f32)>,
    ) {
        let pill_h = rect.y1 - rect.y0;
        let x = rect.x0;
        let label = t.label();
        let dot = 10.0 * scale;
        // Anywhere on it: its pill, its dot (×) or its terminal button.
        let hovered = matches!(self.hover, Some(Hit::Tab(j) | Hit::CloseTab(j) | Hit::TabTerminal(j)) if j == i) && self.drag.is_none();
        if lifted {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars, 0.96));
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.16));
        } else if i == current {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.10 * fade));
        } else if hovered {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.05 * fade));
        }
        let tint = if t.work { WORK_COLOUR } else { p.accent };
        if let Some(other) = t.hosted
            && !lifted
        {
            let a = if other { 0.55 } else { 0.28 };
            r.outline(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, scale.max(1.0), rgba(tint, a * fade));
        }
        let tx = x + TAB_PAD * scale;
        let dcx = tx + dot / 2.0;
        // Its hits go ahead of the tab's own rect, so they win (when all of each shows).
        let shows = |c: &Rect| !lifted && view.is_some_and(|(a, b)| c.x0 >= a && c.x1 <= b);
        let at = self.hits.iter().position(|h| h.1 == Hit::Tab(i)).unwrap_or(self.hits.len());
        // The dot: what the tab is doing, in the account's colour (the working line's while Claude
        // works; hollow: a scratch chat not kept). Under the pointer it's the tab's ×.
        let cr = Rect { x0: dcx - 9.0 * scale, y0: cy - 9.0 * scale, x1: dcx + 9.0 * scale, y1: cy + 9.0 * scale };
        if self.hover == Some(Hit::CloseTab(i)) && self.drag.is_none() {
            // Red, as closing is (the slide-out asking about it has the same).
            let red = crate::desk::Look::new(p).err;
            r.circle(dcx, cy, 9.0 * scale, rgba(red, 0.18 * fade));
            cross(r, dcx, cy, scale, rgba(red, fade));
        } else {
            let mark = t.hue.unwrap_or(tint);
            for part in dot_parts(t.activity, if t.scratch { Shape::Scribble } else { Shape::Dot }, dot / 2.0, clock(), scale) {
                match part {
                    DotPart::Disc { r: rad, a } => r.circle(dcx, cy, rad, rgba(mark, a * fade)),
                    DotPart::Ring { r: rad, w, a } => r.ring(dcx, cy, rad, w, rgba(mark, a * fade)),
                    DotPart::Zig { pts, w, a } => {
                        for s in pts.windows(2) {
                            r.segment(dcx + s[0][0], cy + s[0][1], dcx + s[1][0], cy + s[1][1], w, rgba(mark, a * fade));
                        }
                    }
                }
            }
        }
        let fg_a = if i == current {
            1.0
        } else if t.attention {
            0.95
        } else {
            0.62
        };
        let fg = if t.attention && i != current { p.accent } else { p.bars_fg };
        // The terminal button, at the end: lit in the account's colour while a terminal is open;
        // else there on the current tab and under the pointer. Its room is kept either way.
        let gw = fonts.ui_width_at(TERM_GLYPH, self.pt, false);
        let gx = (rect.x1 - TAB_PAD * scale - gw).round();
        let tr = Rect { x0: gx - 5.0 * scale, y0: cy - 10.0 * scale, x1: gx + gw + 5.0 * scale, y1: cy + 10.0 * scale };
        // The title stops short of it: a long one is cut, with "…".
        let text_x = tx + dot + 8.0 * scale;
        let label = elide(fonts, &label, self.pt, i == current, gx - 8.0 * scale - text_x);
        r.text_at(fonts, text_x, baseline, &label, self.pt, i == current, rgba(fg, fg_a * fade));
        let over_t = self.hover == Some(Hit::TabTerminal(i)) && self.drag.is_none();
        if t.terminal || i == current || hovered {
            if t.terminal {
                // Lit: on a fill of the account's colour, in a lighter shade of it, bold (centred
                // where the plain one sits, so nothing moves).
                r.rounded(tr.x0, tr.y0, tr.x1, tr.y1, 5.0 * scale, rgba(tint, if over_t { 0.42 } else { 0.28 } * fade));
                let bw = fonts.ui_width_at(TERM_GLYPH, self.pt, true);
                r.text_at(fonts, (gx + (gw - bw) / 2.0).round(), baseline, TERM_GLYPH, self.pt, true, rgba(crate::desk::mix(tint, 0xffffff, 0.55), fade));
            } else {
                if over_t {
                    r.rounded(tr.x0, tr.y0, tr.x1, tr.y1, 5.0 * scale, rgba(p.bars_fg, 0.14 * fade));
                }
                r.text_at(fonts, gx, baseline, TERM_GLYPH, self.pt, false, rgba(p.bars_fg, if over_t { 1.0 } else { 0.82 } * fade));
            }
        }
        if shows(&tr) {
            self.hits.insert(at, (tr, Hit::TabTerminal(i)));
        }
        if shows(&cr) {
            self.hits.insert(at, (cr, Hit::CloseTab(i)));
        }
    }

    /// The bar's free stretch, between the new-tab button (☰ when the tabs are away) and the
    /// terminal button (before the reopen switch and the settings button).
    pub fn free_span(&self) -> Option<(f32, f32)> {
        let plus = self.hits.iter().find(|h| h.1 == Hit::NewTab).or_else(|| self.hits.iter().find(|h| h.1 == Hit::Menu))?.0;
        let gear = self.hits.iter().find(|h| h.1 == Hit::Terminal).or_else(|| self.hits.iter().find(|h| h.1 == Hit::Settings))?.0;
        (gear.x0 > plus.x1).then_some((plus.x1, gear.x0))
    }

    /// The bar's clickable rectangles, for the hit-test.
    pub fn controls(&self) -> Vec<Rect> {
        self.hits.iter().map(|(r, _)| *r).collect()
    }
}

/// Where a dragged tab belongs: `slots` are the tabs' (left, right) in order, `i` the dragged one,
/// `centre` the middle of the dragged pill. It passes a neighbour once its centre reaches the
/// neighbour's middle (so one held at the end of the row is in the end's place).
pub fn drop_slot(slots: &[(f32, f32)], i: usize, centre: f32) -> usize {
    let mid = |j: usize| (slots[j].0 + slots[j].1) / 2.0;
    if i >= slots.len() {
        return i;
    }
    let mut j = i;
    while j + 1 < slots.len() && centre >= mid(j + 1) {
        j += 1;
    }
    if j == i {
        while j > 0 && centre <= mid(j - 1) {
            j -= 1;
        }
    }
    j
}

/// SDL hit-test: resize edges, a draggable bar, everything else normal. `p` is in points.
pub fn hit_test(geom: &SharedGeom, px: i32, py: i32) -> HitTestResult {
    let Ok(g) = geom.lock() else { return HitTestResult::Normal };
    let (x, y) = (px as f32 * g.density, py as f32 * g.density);
    if !g.maximized {
        let rb = RESIZE_BORDER * g.scale;
        let cg = CORNER_GRAB * g.scale;
        let (l, r, t, b) = (x < rb, x >= g.w - rb, y < rb, y >= g.h - rb);
        let (lc, rc, tc, bc) = (x < cg, x >= g.w - cg, y < cg, y >= g.h - cg);
        if (t && lc) || (l && tc) {
            return HitTestResult::ResizeTopLeft;
        }
        if (t && rc) || (r && tc) {
            return HitTestResult::ResizeTopRight;
        }
        if (b && lc) || (l && bc) {
            return HitTestResult::ResizeBottomLeft;
        }
        if (b && rc) || (r && bc) {
            return HitTestResult::ResizeBottomRight;
        }
        if l {
            return HitTestResult::ResizeLeft;
        }
        if r {
            return HitTestResult::ResizeRight;
        }
        if t {
            return HitTestResult::ResizeTop;
        }
        if b {
            return HitTestResult::ResizeBottom;
        }
    }
    if y < g.bar_h && !g.controls.iter().any(|c| c.contains(x, y)) {
        return HitTestResult::Draggable;
    }
    HitTestResult::Normal
}

/// KDE: ~/.config/kwinrc, [org.kde.kdecoration2] ButtonsOnLeft / ButtonsOnRight (X close,
/// I minimize, A maximize).
fn kde_layout() -> Option<(bool, Vec<Button>)> {
    let home = std::env::var_os("HOME")?;
    let text = std::fs::read_to_string(std::path::Path::new(&home).join(".config/kwinrc")).ok()?;
    let (mut in_section, mut left_s, mut right_s) = (false, None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[org.kde.kdecoration2]";
            continue;
        }
        if in_section {
            if let Some(v) = line.strip_prefix("ButtonsOnLeft=") {
                left_s = Some(v.to_string());
            } else if let Some(v) = line.strip_prefix("ButtonsOnRight=") {
                right_s = Some(v.to_string());
            }
        }
    }
    let parse = |s: &str| -> Vec<Button> {
        s.chars()
            .filter_map(|c| match c {
                'X' => Some(Button::Close),
                'I' => Some(Button::Minimize),
                'A' => Some(Button::Maximize),
                _ => None,
            })
            .collect()
    };
    let left = left_s.as_deref().map(parse).unwrap_or_default();
    let right = right_s.as_deref().map(parse).unwrap_or_default();
    if !left.is_empty() {
        Some((true, left))
    } else if !right.is_empty() {
        Some((false, right))
    } else {
        None
    }
}

/// GNOME: gsettings org.gnome.desktop.wm.preferences button-layout ("appmenu:minimize,maximize,close").
fn gnome_layout() -> Option<(bool, Vec<Button>)> {
    if std::env::var("XDG_CURRENT_DESKTOP").map(|d| !d.contains("GNOME")).unwrap_or(true) {
        return None;
    }
    let out = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.wm.preferences", "button-layout"]).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let s = s.trim().trim_matches('\'');
    let (lhs, rhs) = s.split_once(':')?;
    let names = |part: &str| -> Vec<Button> {
        part.split(',')
            .filter_map(|t| match t.trim() {
                "close" => Some(Button::Close),
                "minimize" => Some(Button::Minimize),
                "maximize" => Some(Button::Maximize),
                _ => None,
            })
            .collect()
    };
    let (left, right) = (names(lhs), names(rhs));
    if !left.is_empty() {
        Some((true, left))
    } else if !right.is_empty() {
        Some((false, right))
    } else {
        None
    }
}

/// An × centred on (cx, cy), from short steps (the renderer draws axis-aligned rects).
fn cross(r: &mut Renderer, cx: f32, cy: f32, scale: f32, c: [f32; 4]) {
    let (arm, th) = (3.5 * scale, (1.4 * scale).max(1.0));
    let steps = (arm * 2.0).ceil() as i32;
    for k in 0..=steps {
        let f = -arm + k as f32 * (2.0 * arm / steps as f32);
        r.rect(cx + f - th / 2.0, cy + f - th / 2.0, cx + f + th / 2.0, cy + f + th / 2.0, c);
        r.rect(cx + f - th / 2.0, cy - f - th / 2.0, cx + f + th / 2.0, cy - f + th / 2.0, c);
    }
}

/// `text` cut to fit `max` pixels wide, ending in "…" when it had to be cut.
fn elide(fonts: &mut Fonts, text: &str, pt: f32, bold: bool, max: f32) -> String {
    if fonts.ui_width_at(text, pt, bold) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.trim_end_matches('…').chars().collect();
    let cut = |n: usize| format!("{}…", chars[..n].iter().collect::<String>().trim_end());
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fonts.ui_width_at(&cut(mid), pt, bold) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    cut(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dot_moves_only_while_working_or_asking() {
        let at = |act, t| dot_parts(act, Shape::Dot, 5.0, t, 1.0);
        assert_eq!(at(Activity::Still, 0.0), vec![DotPart::Disc { r: 5.0, a: 1.0 }]);
        // Finished: a ring round it, the same whenever drawn.
        assert_eq!(at(Activity::Done, 0.3), at(Activity::Done, 1.7));
        assert!(matches!(at(Activity::Done, 0.0)[0], DotPart::Ring { r, .. } if r > 5.0));
        for act in [Activity::Working, Activity::Needs] {
            assert!(act.moves());
            assert_ne!(at(act, 0.3), at(act, 0.9), "{act:?}");
            // Its rings stay near the dot, and fade as they leave.
            for i in 0..50 {
                for part in at(act, i as f32 * 0.1) {
                    if let DotPart::Ring { r, a, .. } = part {
                        assert!(r <= 5.0 * 2.0 && (0.0..=1.0).contains(&a));
                    }
                }
            }
        }
        assert!(!Activity::Done.moves() && !Activity::Still.moves());
        // A scratch chat's is hollow.
        assert!(matches!(dot_parts(Activity::Still, Shape::Scribble, 5.0, 0.0, 1.0)[0], DotPart::Zig { .. }));
        // One that isn't a tab here is hollow.
        assert!(matches!(dot_parts(Activity::Still, Shape::Hollow, 5.0, 0.0, 1.0)[0], DotPart::Ring { .. }));
        // A scratch tab's zig-zag wriggles while Claude works, and is still otherwise.
        let peaks = |act, t| match dot_parts(act, Shape::Scribble, 5.0, t, 1.0).last() {
            Some(DotPart::Zig { pts, .. }) => pts.map(|p| p[1]),
            _ => panic!("a zig-zag"),
        };
        assert_ne!(peaks(Activity::Working, 0.0), peaks(Activity::Working, 0.3));
        assert_eq!(peaks(Activity::Still, 0.0), peaks(Activity::Still, 0.3));
    }

    #[test]
    fn a_dragged_tab_passes_a_neighbour_at_its_middle() {
        let slots = [(0.0, 100.0), (104.0, 304.0), (308.0, 358.0)];
        // Tab 0 (100 wide) dragged right: its centre must pass tab 1's middle (204).
        assert_eq!(drop_slot(&slots, 0, 200.0), 0);
        assert_eq!(drop_slot(&slots, 0, 210.0), 1);
        assert_eq!(drop_slot(&slots, 0, 340.0), 2);
        // Tab 2 dragged left, past both.
        assert_eq!(drop_slot(&slots, 2, 300.0), 2);
        assert_eq!(drop_slot(&slots, 2, 190.0), 1);
        assert_eq!(drop_slot(&slots, 2, 20.0), 0);
        // A tab that wasn't drawn (the bar ran out of room) stays.
        assert_eq!(drop_slot(&slots, 5, 20.0), 5);
    }

    #[test]
    fn tabs_that_fit_sit_in_a_row_with_the_new_tab_button_after_them() {
        // Two tabs from x = 100, the bar's room to 1000, the + 30 wide, gaps of 5.
        let st = Strip::new(&[200.0, 150.0], 100.0, 1000.0, 30.0, 5.0, 40.0, 120.0);
        assert_eq!((st.offsets.clone(), st.x0, st.x1, st.max, st.more.is_some()), (vec![0.0, 205.0], 100.0, 455.0, 0.0, false));
        assert_eq!(st.plus_x, 460.0);
        assert_eq!(Strip::new(&[], 100.0, 1000.0, 30.0, 5.0, 40.0, 120.0).plus_x, 100.0);
    }

    #[test]
    fn tabs_that_dont_fit_shrink_then_scroll_between_the_buttons() {
        // Ten 200 wide in 900 px: squeezed to 120 (1245 in all) they still don't fit.
        let st = Strip::new(&[200.0; 10], 100.0, 1000.0, 30.0, 5.0, 40.0, 120.0);
        assert!(st.widths.iter().all(|&w| w == 120.0));
        let (l, r) = st.more.expect("‹ ›");
        // ‹ at the start, › before the + (which goes to the end), the tabs between.
        assert_eq!((l.x0, l.x1, r.x0, r.x1, st.plus_x), (100.0, 140.0, 925.0, 965.0, 970.0));
        assert_eq!((st.x0, st.x1), (145.0, 920.0));
        assert_eq!(st.max, 1245.0 - 775.0);
        // The last tab brought into view: its right edge at the view's; the first: from 0.
        assert_eq!(st.reveal(9, 0.0), st.max);
        assert_eq!(st.reveal(0, st.max), 0.0);
        // One already in view stays where it is.
        assert_eq!(st.reveal(3, 100.0), 100.0);
        // Squeezing is enough: no buttons, nothing to scroll.
        let st = Strip::new(&[200.0; 6], 100.0, 1000.0, 30.0, 5.0, 40.0, 120.0);
        assert_eq!((st.more.is_some(), st.max, st.widths[0]), (false, 0.0, 120.0));
    }
}
