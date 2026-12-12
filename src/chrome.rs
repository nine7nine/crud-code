//! The window's own decorations: a borderless glass window with a title bar holding the window
//! buttons (coloured dots, on the side the desktop puts them) and one tab per session, each marked
//! with its account. Move and resize go through SDL's hit-test, so the compositor runs them.
//!
//! The button layout and hit-test follow CodeName's csd.rs (same owner; it came from
//! teams-sdl-cef's), the look AzVPNlx's title bar.

use std::sync::{Arc, Mutex};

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
const TAB_PAD: f32 = 14.0;
const TAB_MAX_W: f32 = 260.0;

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
    /// A scratch tab not kept (deleted when it closes): its dot is hollow.
    pub scratch: bool,
    /// Name the account too: its colour doesn't say which (two accounts of the same kind).
    pub named: bool,
    /// Something happened in it while it wasn't the current tab.
    pub attention: bool,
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
    /// A tab's ×.
    CloseTab(usize),
    NewTab,
    Settings,
    /// ☰: the sidebar.
    Menu,
}

pub struct Chrome {
    pub buttons: Vec<Button>,
    pub left: bool,
    pub hover: Option<Hit>,
    /// A tab being dragged: its index and where its left edge is (it follows the pointer).
    pub drag: Option<(usize, f32)>,
    /// The sidebar is open (☰ shows it), and its width: the glass under it is tinted.
    pub menu_open: bool,
    pub side_w: f32,
    /// This frame's clickable rectangles.
    hits: Vec<(Rect, Hit)>,
}

impl Chrome {
    pub fn from_system() -> Chrome {
        let (left, buttons) = kde_layout().or_else(gnome_layout).unwrap_or((true, vec![Button::Close, Button::Minimize, Button::Maximize]));
        Chrome { buttons, left, hover: None, drag: None, menu_open: false, side_w: 0.0, hits: Vec::new() }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// The tabs drawn last frame, in order: each one's (left, right).
    pub fn tab_slots(&self) -> Vec<(f32, f32)> {
        self.hits.iter().filter(|(_, h)| matches!(h, Hit::Tab(_))).map(|(r, _)| (r.x0, r.x1)).collect()
    }

    /// Draw the glass and the title bar for a `w`×`h` window; record what's clickable.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, r: &mut Renderer, fonts: &mut Fonts, p: &Palette, w: f32, h: f32, scale: f32, maximized: bool, tabs: &[Tab], current: usize) {
        self.hits.clear();
        let rad = if maximized { 0.0 } else { WINDOW_RADIUS * scale };
        let bar_h = (BAR_H * scale).round();
        // The bar (a little more opaque) and the glass below it, side by side; then a divider.
        r.rounded_top(0.0, 0.0, w, bar_h, rad, rgba(p.bars, p.bars_alpha));
        // With the sidebar open, its strip of the glass takes the sidebar's tint, as see-through as
        // the rest (each part drawn once, clipped, so neither is doubled).
        if self.side_w > 0.0 {
            let tint = crate::sidebar::panel(&crate::desk::Look::new(p));
            r.clip(Some([0.0, bar_h, self.side_w, h]));
            r.rounded_bottom(0.0, bar_h, w, h, rad, rgba(tint, p.body_alpha));
            r.clip(Some([self.side_w, bar_h, w, h]));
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

        // Tabs: after the buttons (or from the left edge when the buttons are on the right).
        let (asc, desc) = fonts.ui_metrics(false);
        let baseline = (cy + (asc + desc) / 2.0).round();
        let mut x = if self.left { strip_end + 18.0 * scale } else { 12.0 * scale };
        let right_end = if self.left { w - 12.0 * scale } else { w - (EDGE_MARGIN + n as f32 * DOT_SPACING) * scale };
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
        let limit = gear.x0 - 8.0 * scale;
        let pill_h = bar_h - 12.0 * scale;
        let (py0, py1) = (cy - pill_h / 2.0, cy + pill_h / 2.0);
        // ☰, before the tabs: the sidebar.
        let menu = Rect { x0: x, y0: py0, x1: x + pill_h, y1: py1 };
        if self.menu_open || self.hover == Some(Hit::Menu) {
            let a = if self.menu_open { 0.12 } else { 0.08 };
            r.rounded(menu.x0, menu.y0, menu.x1, menu.y1, pill_h / 2.0, rgba(p.bars_fg, a));
        }
        {
            let (mcx, half, t) = (x + pill_h / 2.0, 6.0 * scale, (1.5 * scale).max(1.0));
            for k in [-1.0f32, 0.0, 1.0] {
                let y = (cy + k * 4.5 * scale).round();
                r.rect(mcx - half, y - t / 2.0, mcx + half, y + t / 2.0, rgba(p.bars_fg, if self.menu_open { 0.95 } else { 0.7 }));
            }
        }
        self.hits.push((menu, Hit::Menu));
        x = menu.x1 + 6.0 * scale;
        let first_x = x;
        let mut lifted: Option<(usize, f32)> = None;
        for (i, t) in tabs.iter().enumerate() {
            let label = t.label();
            let dot = 10.0 * scale;
            let text_w = fonts.ui_width(&label, i == current);
            let close_w = 18.0 * scale;
            let tw = (TAB_PAD * 2.0 * scale + dot + 8.0 * scale + text_w + close_w).min(TAB_MAX_W * scale);
            if x + tw > limit - 40.0 * scale {
                break;
            }
            let rect = Rect { x0: x, y0: py0, x1: x + tw, y1: py1 };
            self.hits.push((rect, Hit::Tab(i)));
            if self.drag.is_some_and(|d| d.0 == i) {
                // Drawn last, on top, where the pointer has it.
                lifted = Some((i, tw));
                x += tw + TAB_GAP * scale;
                continue;
            }
            self.draw_tab(r, fonts, p, scale, rect, t, i, current, cy, baseline, false);
            x += tw + TAB_GAP * scale;
        }
        let tabs_end = x - TAB_GAP * scale;
        if let (Some((i, tw)), Some((_, at))) = (lifted, self.drag) {
            let x0 = at.clamp(first_x, (tabs_end - tw).max(first_x));
            let rect = Rect { x0, y0: py0, x1: x0 + tw, y1: py1 };
            self.draw_tab(r, fonts, p, scale, rect, &tabs[i], i, current, cy, baseline, true);
        }
        // New tab.
        let plus = Rect { x0: x, y0: py0, x1: x + pill_h, y1: py1 };
        if self.hover == Some(Hit::NewTab) {
            r.rounded(plus.x0, plus.y0, plus.x1, plus.y1, pill_h / 2.0, rgba(p.bars_fg, 0.08));
        }
        let (pcx, arm, t) = (x + pill_h / 2.0, 5.0 * scale, (1.5 * scale).max(1.0));
        r.rect(pcx - arm, cy - t / 2.0, pcx + arm, cy + t / 2.0, rgba(p.bars_fg, 0.7));
        r.rect(pcx - t / 2.0, cy - arm, pcx + t / 2.0, cy + arm, rgba(p.bars_fg, 0.7));
        self.hits.push((plus, Hit::NewTab));
    }

    /// One tab's pill: its mark, account · title, and × (`lifted`: being dragged).
    #[allow(clippy::too_many_arguments)]
    fn draw_tab(&mut self, r: &mut Renderer, fonts: &mut Fonts, p: &Palette, scale: f32, rect: Rect, t: &Tab, i: usize, current: usize, cy: f32, baseline: f32, lifted: bool) {
        let pill_h = rect.y1 - rect.y0;
        let x = rect.x0;
        let label = t.label();
        let dot = 10.0 * scale;
        let hovered = self.hover == Some(Hit::Tab(i)) && self.drag.is_none();
        if lifted {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars, 0.96));
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.16));
        } else if i == current {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.10));
        } else if hovered {
            r.rounded(rect.x0, rect.y0, rect.x1, rect.y1, pill_h / 2.0, rgba(p.bars_fg, 0.05));
        }
        let mark = if t.work { WORK_COLOUR } else { p.accent };
        let tx = x + TAB_PAD * scale;
        if t.scratch {
            // Not kept: the account's colour, hollow.
            r.ring(tx + dot / 2.0, cy, dot / 2.0, 2.0 * scale, rgba(mark, 1.0));
        } else {
            r.circle(tx + dot / 2.0, cy, dot / 2.0, rgba(mark, 1.0));
        }
        let fg_a = if i == current { 1.0 } else if t.attention { 0.95 } else { 0.62 };
        let fg = if t.attention && i != current { p.accent } else { p.bars_fg };
        // The × shows on the current tab and under the mouse; it's always there to click.
        let ccx = rect.x1 - TAB_PAD * scale - 4.0 * scale;
        // The title stops short of the ×: a long one is cut, with "…".
        let text_x = tx + dot + 8.0 * scale;
        let label = elide(fonts, &label, i == current, ccx - 12.0 * scale - text_x);
        r.text(fonts, text_x, baseline, &label, i == current, rgba(fg, fg_a));
        let cr = Rect { x0: ccx - 8.0 * scale, y0: cy - 8.0 * scale, x1: ccx + 8.0 * scale, y1: cy + 8.0 * scale };
        let over_x = self.hover == Some(Hit::CloseTab(i)) && self.drag.is_none();
        if i == current || hovered || over_x {
            if over_x {
                r.circle(ccx, cy, 8.0 * scale, rgba(p.bars_fg, 0.14));
            }
            let a = if over_x { 0.95 } else { 0.55 };
            let arm = 3.5 * scale;
            let th = (1.4 * scale).max(1.0);
            // Two diagonals from short steps (the renderer draws axis-aligned rects).
            let steps = (arm * 2.0).ceil() as i32;
            for k in 0..=steps {
                let f = -arm + k as f32 * (2.0 * arm / steps as f32);
                r.rect(ccx + f - th / 2.0, cy + f - th / 2.0, ccx + f + th / 2.0, cy + f + th / 2.0, rgba(p.bars_fg, a));
                r.rect(ccx + f - th / 2.0, cy - f - th / 2.0, ccx + f + th / 2.0, cy - f + th / 2.0, rgba(p.bars_fg, a));
            }
        }
        if !lifted {
            // Ahead of the tab's own rect, so the × wins.
            let at = self.hits.iter().position(|h| h.1 == Hit::Tab(i)).unwrap_or(self.hits.len());
            self.hits.insert(at, (cr, Hit::CloseTab(i)));
        }
    }

    /// The bar's clickable rectangles, for the hit-test.
    pub fn controls(&self) -> Vec<Rect> {
        self.hits.iter().map(|(r, _)| *r).collect()
    }
}

/// Where a dragged tab belongs: `slots` are the tabs' (left, right) in order, `i` the dragged one,
/// `centre` the middle of the dragged pill. It passes a neighbour once its centre crosses the
/// neighbour's middle.
pub fn drop_slot(slots: &[(f32, f32)], i: usize, centre: f32) -> usize {
    let mid = |j: usize| (slots[j].0 + slots[j].1) / 2.0;
    if i >= slots.len() {
        return i;
    }
    let mut j = i;
    while j + 1 < slots.len() && centre > mid(j + 1) {
        j += 1;
    }
    if j == i {
        while j > 0 && centre < mid(j - 1) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}

/// `text` cut to fit `max` pixels wide, ending in "…" when it had to be cut.
fn elide(fonts: &mut Fonts, text: &str, bold: bool, max: f32) -> String {
    if fonts.ui_width(text, bold) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.trim_end_matches('…').chars().collect();
    let cut = |n: usize| format!("{}…", chars[..n].iter().collect::<String>().trim_end());
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fonts.ui_width(&cut(mid), bold) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    cut(lo)
}
