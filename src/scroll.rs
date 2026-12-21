//! Scrolling, the parts every view shares: a scrollbar's shape, wider under the pointer and
//! there to take hold of; and the glide a touchpad's flick leaves behind (as Crud-Edit's: the
//! same speeds, the same slowing down).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::desk::Rect;
use crate::grid::Panel;

/// Which scrollbar: what dragging it scrolls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarId {
    /// The conversation's.
    Chat,
    /// The terminal in front's scrollback.
    Shell,
    Sidebar,
    /// The keys sheet's.
    Keys,
    /// The open page's (settings, the launcher, a file).
    Page,
    /// The git page's two: its commits, and what one changed.
    Commits,
    Changes,
    /// A long list's window in a display tool's panel: (its block, the list).
    List(usize, u16),
}

/// How a scrollbar is drawn: thin at rest, wider under the pointer and while it's held.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lit {
    #[default]
    Rest,
    Over,
    Held,
}

/// The pointer as the scrollbars see it: where it is, and the one it holds.
#[derive(Clone, Copy, Debug)]
pub struct Hand {
    pub at: (f32, f32),
    pub held: Option<BarId>,
}

impl Default for Hand {
    fn default() -> Hand {
        Hand { at: (-1.0, -1.0), held: None }
    }
}

impl Hand {
    pub fn lit(&self, bar: &Bar) -> Lit {
        match self.held {
            Some(id) if id == bar.id => Lit::Held,
            None if bar.grip.contains(self.at.0, self.at.1) => Lit::Over,
            _ => Lit::Rest,
        }
    }
}

/// A scrollbar as last drawn: `view` of `total` shown, from `offset`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Bar {
    pub id: BarId,
    pub track: Rect,
    pub total: f32,
    pub view: f32,
    pub offset: f32,
    /// The least its thumb is tall.
    pub least: f32,
    /// Where it's taken hold of. In a column of its own that's all of the track (pressed beside
    /// the thumb, the thumb comes there); over a page only the thumb and a little around it.
    pub grip: Rect,
}

impl Bar {
    /// The thumb: its top and height.
    pub fn thumb(&self) -> (f32, f32) {
        let h = (self.track.h * self.view / self.total.max(1e-3)).max(self.least).min(self.track.h);
        let most = (self.total - self.view).max(1e-3);
        (self.track.y + (self.track.h - h) * (self.offset / most).clamp(0.0, 1.0), h)
    }

    /// Where the view starts with the thumb's top at `top`.
    pub fn offset_at(&self, top: f32) -> f32 {
        let room = self.track.h - self.thumb().1;
        if room <= 0.0 { 0.0 } else { ((top - self.track.y) / room).clamp(0.0, 1.0) * (self.total - self.view).max(0.0) }
    }

    /// How far down the thumb `y` takes hold of it: where it is, or its middle (pressed beside it).
    pub fn grab(&self, y: f32) -> f32 {
        let (top, h) = self.thumb();
        if y >= top && y < top + h { y - top } else { h / 2.0 }
    }

    /// The same bar with its column of cells (what the grid's views measure in) in pixels.
    pub fn scaled(&self, at: (f32, f32), cell: (f32, f32)) -> Bar {
        let r = |q: Rect| Rect::new(at.0 + q.x * cell.0, at.1 + q.y * cell.1, q.w * cell.0, q.h * cell.1);
        Bar { track: r(self.track), grip: r(self.grip), least: self.least * cell.1, ..*self }
    }

    /// The bar in column `col` of a grid, rows `y0` to `y1`: its own column, taken hold of there
    /// and in the margin past it.
    pub fn column(id: BarId, col: i32, (y0, y1): (i32, i32), total: f32, view: f32, offset: f32) -> Bar {
        let track = Rect::new(col as f32, y0 as f32, 1.0, (y1 - y0) as f32);
        Bar { id, track, total, view, offset, least: 1.5, grip: Rect::new(track.x, track.y, 1.9, track.h) }
    }

    /// Drawn in the grid it's a column of.
    pub fn panel(&self, lit: Lit) -> Panel {
        let (top, h) = self.thumb();
        let x = self.track.x;
        let (x0, x1, fill) = match lit {
            Lit::Rest => (x + 0.45, x + 0.75, 0x4a5570),
            Lit::Over => (x + 0.05, x + 1.0, 0x66728f),
            Lit::Held => (x + 0.05, x + 1.0, 0x7d8aa6),
        };
        Panel { y0: top + 0.1, x0, y1: top + h - 0.1, x1, fill, border: None, shadow: false, radius: 0.25 }
    }
}

/// How many logical pixels a wheel's whole step is (a touchpad sends parts of one).
pub const STEP: f32 = 80.0;

/// No movement for this long: the fingers were lifted, and what they were doing carries on.
const LIFT: Duration = Duration::from_millis(45);
/// …and for this long, too slow to carry on: it settles on a whole row.
const REST: Duration = Duration::from_millis(120);
/// A gesture's events come closer together than this.
const SAME: Duration = Duration::from_millis(250);
/// The speed at the end is measured over this long (nanoseconds, the events' own clock).
const SPEED_NS: u64 = 100_000_000;
/// A glide starts from this speed (pixels a second), slows down with this time constant
/// (seconds), and ends at this speed.
const FROM: f32 = 450.0;
const TAU: f32 = 0.2;
const TO: f32 = 25.0;
/// It starts a little slower than the fingers went.
const START: f32 = 0.85;
/// Settling on a row: its time constant.
const EASE: f32 = 0.05;

/// A touchpad's scrolling: followed as the fingers move, then gliding on, slower and slower, to
/// end on a whole row. Movements are pixels, up (back through what's there) positive.
#[derive(Default)]
pub struct Glide {
    /// The last movements: (when, by the events' clock, how far).
    recent: VecDeque<(u64, f32)>,
    /// When the last one came.
    fed: Option<Instant>,
    speed: f32,
    /// The last frame it moved in.
    ticked: Option<Instant>,
    active: bool,
}

impl Glide {
    /// A touchpad's movement, `at` by the events' clock (nanoseconds): what was gliding stops.
    pub fn moved(&mut self, px: f32, at: u64, now: Instant) {
        self.speed = 0.0;
        self.ticked = None;
        // (The other way: measured from here.)
        if self.recent.back().is_some_and(|b| b.1 * px < 0.0) {
            self.recent.clear();
        }
        self.recent.push_back((at, px));
        while self.recent.front().is_some_and(|f| at.saturating_sub(f.0) > SPEED_NS) {
            self.recent.pop_front();
        }
        self.fed = Some(now);
        self.active = true;
    }

    pub fn stop(&mut self) {
        *self = Glide::default();
    }

    /// Being followed, gliding or settling: a frame is due.
    pub fn active(&self) -> bool {
        self.active
    }

    /// The fingers are still at it (events a moment apart are one gesture's).
    pub fn at_it(&self, now: Instant) -> bool {
        self.fed.is_some_and(|f| now.duration_since(f) < SAME)
    }

    /// The speed it's let go at, if that's fast enough to glide: over the last movements, and
    /// still that fast in the very last (slowed to a stop, it stays there).
    fn flick(&self) -> Option<f32> {
        let (first, last) = (self.recent.front()?, self.recent.back()?);
        if self.recent.len() < 3 || last.0 <= first.0 {
            return None;
        }
        let secs = |ns: u64| (ns as f32 / 1e9).max(0.008);
        let v = self.recent.iter().skip(1).map(|r| r.1).sum::<f32>() / secs(last.0 - first.0);
        let before = self.recent[self.recent.len() - 2].0;
        let end = last.1 / secs(last.0.saturating_sub(before));
        (v.abs() >= FROM && end.abs() >= FROM).then_some(v * START)
    }

    /// How far to move this frame. `over`: how far above a whole row the view is now, `row` a
    /// row's height, so it ends on one (0: whole rows don't matter here).
    pub fn tick(&mut self, now: Instant, over: f32, row: f32) -> f32 {
        if !self.active {
            return 0.0;
        }
        if !self.recent.is_empty() {
            let still = self.fed.map_or(REST, |f| now.duration_since(f));
            if still < LIFT {
                return 0.0;
            }
            match self.flick() {
                Some(v) => {
                    // Its whole way is (v - TO) × TAU: to the whole row nearest its end.
                    let way = (v.abs() - TO) * TAU * v.signum();
                    let way = if row > 0.0 { ((over + way) / row).round() * row - over } else { way };
                    self.speed = way / TAU + TO.copysign(way);
                    self.ticked = Some(now);
                    self.recent.clear();
                }
                None if still < REST => {}
                None => {
                    self.recent.clear();
                    self.ticked = Some(now);
                }
            }
            return 0.0;
        }
        let dt = self.ticked.replace(now).map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        if self.speed != 0.0 {
            // (No further than where it reaches its last speed.)
            let left = (self.speed.abs() - TO).max(0.0) * TAU;
            let k = (-dt / TAU).exp();
            let by = (self.speed.abs() * TAU * (1.0 - k)).min(left);
            let v = self.speed * k;
            let way = by.copysign(self.speed);
            self.speed = if v.abs() <= TO { 0.0 } else { v };
            return way;
        }
        let rem = if row > 0.0 { (over / row).round() * row - over } else { 0.0 };
        if rem.abs() <= 0.5 {
            self.active = false;
            self.ticked = None;
            return rem;
        }
        rem * (1.0 - (-dt / EASE).exp())
    }
}

/// `whole` rows and `part` of one (0 to 1), moved by `rows` and kept from 0 to `most`: the new
/// place, and whether it went all that way.
pub fn along(whole: usize, part: f32, rows: f32, most: usize) -> (usize, f32, bool) {
    let want = whole as f64 + f64::from(part) + f64::from(rows);
    let to = want.clamp(0.0, most as f64);
    let near = to.round();
    // (A hair off a whole row is that row: it's what a glide ends on.)
    let (w, p) = if (to - near).abs() < 2e-3 { (near, 0.0) } else { (to.floor(), to.fract()) };
    (w as usize, p as f32, to == want)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 19.0;

    /// A swipe of `n` movements of `px`, `ms` apart; then frames, 16 ms each, until it's still:
    /// how far it glided on after them, and in how many frames.
    fn swipe(g: &mut Glide, n: u64, px: f32, ms: u64, row: f32) -> (f32, f32, u32) {
        let t0 = Instant::now();
        let mut at = 0.0;
        for i in 0..n {
            g.moved(px, i * ms * 1_000_000, t0 + Duration::from_millis(i * ms));
            at += px;
        }
        let (dragged, mut now, mut frames) = (at, t0 + Duration::from_millis((n - 1) * ms), 0);
        while g.active() {
            now += Duration::from_millis(16);
            let over = if row > 0.0 { at.rem_euclid(row) } else { 0.0 };
            at += g.tick(now, over, row);
            frames += 1;
            assert!(frames < 1000, "never still");
        }
        (at - dragged, at, frames)
    }

    #[test]
    fn a_flick_glides_on_and_ends_on_a_whole_row() {
        for (px, ms) in [(11.3, 8), (-14.7, 8), (30.1, 10), (-7.9, 12)] {
            let mut g = Glide::default();
            let (on, at, frames) = swipe(&mut g, 12, px, ms, ROW);
            let v = px / (ms as f32 / 1000.0) * START;
            let far = (v.abs() - TO) * TAU;
            assert!(on.signum() == px.signum() && (on.abs() - far).abs() <= ROW / 2.0 + 1.0, "{px}: went {on}, not about {far}");
            assert!((at / ROW - (at / ROW).round()).abs() < 1e-2, "{px}: ends {at} px along, not on a row");
            assert!(frames > 20, "it slows down over a while: {frames} frames");
        }
    }

    #[test]
    fn a_slow_drag_settles_on_the_nearest_row_and_no_further() {
        let mut g = Glide::default();
        let (on, at, _) = swipe(&mut g, 10, 2.3, 12, ROW);
        assert!(on.abs() <= ROW / 2.0, "it glided {on} px");
        assert_eq!(at, ROW, "23 px along settles on the first row");
        // Fast, then slowed to nearly nothing before letting go: it stays.
        let (t0, mut g) = (Instant::now(), Glide::default());
        for (i, px) in [20.0, 20.0, 20.0, 20.0, 1.0].into_iter().enumerate() {
            g.moved(px, i as u64 * 8_000_000, t0 + Duration::from_millis(i as u64 * 8));
        }
        assert_eq!(g.flick(), None);
        // Two movements aren't a flick.
        let mut g = Glide::default();
        g.moved(40.0, 0, t0);
        g.moved(40.0, 8_000_000, t0);
        assert_eq!(g.flick(), None);
    }

    #[test]
    fn a_touch_stops_a_glide_and_turning_back_forgets_the_way_there() {
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);
        let mut g = Glide::default();
        for i in 0..6 {
            g.moved(20.0, i * 8_000_000, ms(i * 8));
        }
        g.tick(ms(100), 0.0, ROW);
        assert!(g.tick(ms(116), 0.0, ROW) > 0.0, "gliding");
        g.moved(1.0, 130_000_000, ms(130));
        assert_eq!(g.tick(ms(140), 1.0, ROW), 0.0, "a finger down again: still");
        for i in 0..4 {
            g.moved(-20.0, 140_000_000 + i * 8_000_000, ms(140 + i * 8));
        }
        assert!(g.flick().is_some_and(|v| v < 0.0), "the way it's going now");
        g.stop();
        assert!(!g.active() && g.tick(ms(400), 0.0, ROW) == 0.0);
    }

    #[test]
    fn where_rows_dont_matter_it_just_glides() {
        let mut g = Glide::default();
        let (on, _, _) = swipe(&mut g, 12, 11.3, 8, 0.0);
        let far = (11.3 / 0.008 * START - TO) * TAU;
        assert!((on - far).abs() < 1.5, "{on}, not {far}");
    }

    #[test]
    fn moving_along_stops_at_the_ends() {
        assert_eq!(along(3, 0.0, 1.5, 10), (4, 0.5, true));
        assert_eq!(along(4, 0.5, -0.5, 10), (4, 0.0, true));
        assert_eq!(along(1, 0.25, -3.0, 10), (0, 0.0, false));
        assert_eq!(along(9, 0.5, 2.0, 10), (10, 0.0, false));
        assert_eq!(along(4, 0.9995, 0.0, 10), (5, 0.0, true), "a hair off a row is the row");
    }

    #[test]
    fn a_thumb_follows_the_pointer_from_where_its_held() {
        let track = Rect::new(100.0, 50.0, 10.0, 400.0);
        let b = Bar { id: BarId::Page, track, total: 2000.0, view: 400.0, offset: 800.0, least: 30.0, grip: track };
        let (top, h) = b.thumb();
        assert_eq!((top, h), (50.0 + 320.0 * 0.5, 80.0));
        // Taken hold of off its middle, it doesn't jump.
        let grab = b.grab(top + 10.0);
        assert_eq!(b.offset_at(top + 10.0 - grab), 800.0);
        assert!((b.offset_at(top + 10.0 + 32.0 - grab) - 960.0).abs() < 0.01);
        // Past the ends.
        assert_eq!((b.offset_at(-500.0), b.offset_at(5000.0)), (0.0, 1600.0));
        // Pressed beside it, its middle comes there.
        assert_eq!(b.grab(60.0), h / 2.0);
        // A long way to scroll: the thumb stays big enough to take hold of, and still reaches both ends.
        let long = Bar { total: 400_000.0, offset: 0.0, ..b };
        assert_eq!(long.thumb(), (50.0, 30.0));
        assert_eq!(long.offset_at(420.0), 399_600.0);
    }

    #[test]
    fn its_wider_under_the_pointer_and_while_held() {
        let b = Bar::column(BarId::Chat, 79, (4, 24), 100.0, 20.0, 0.0);
        let wide = |l| {
            let p = b.panel(l);
            p.x1 - p.x0
        };
        assert!(wide(Lit::Over) > 2.0 * wide(Lit::Rest) && wide(Lit::Held) == wide(Lit::Over));
        let px = b.scaled((10.0, 40.0), (9.0, 19.0));
        assert_eq!((px.track.x, px.track.y, px.track.h), (10.0 + 79.0 * 9.0, 40.0 + 4.0 * 19.0, 380.0));
        let mut hand = Hand { at: (px.track.x + 4.0, px.track.b() - 5.0), held: None };
        assert_eq!(hand.lit(&px), Lit::Over);
        hand.held = Some(BarId::Page);
        assert_eq!(hand.lit(&px), Lit::Rest, "another one's held");
        hand.held = Some(BarId::Chat);
        assert_eq!(hand.lit(&px), Lit::Held);
    }
}
