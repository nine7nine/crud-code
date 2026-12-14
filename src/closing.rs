//! Closing a tab or a terminal asks first: the tab itself (its pill in the bar or the terminal
//! strip, its row in the sidebar) lights up and slides out, over its neighbours (which stay put),
//! with Cancel and Close in it, by pointer or by keyboard: its name and the buttons, nothing more.
//! A tab running on a host also has End (Close only puts it away here; End stops it there), and
//! one that isn't open here only End.
//! Put away, it slides back into the tab.

use std::time::{Duration, Instant};

use crate::desk::{BODY, Btn, Desk, Op, Rect, mix};
use crate::keys::{Key, Mods};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    /// A tab (its pane's id), with its terminals.
    Tab(u64),
    /// A terminal (its id).
    Shell(u64),
    /// A host's tab that isn't open here (main's host index, its tab id there).
    Host(usize, u64),
}

/// Where the close was asked from: that's what slides out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum From {
    Bar,
    Sidebar,
    Strip,
    /// A key: the thing, wherever it shows.
    Keys,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Close,
    /// Stopped where it runs.
    End,
    Cancel,
    /// Taken; nothing to do.
    Stay,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Close,
    End,
    Cancel,
}

/// How long it takes to slide out, and its light to settle; and to slide back in, put away.
const GROW: Duration = Duration::from_millis(170);
const GLOW: Duration = Duration::from_millis(700);
const SHRINK: Duration = Duration::from_millis(160);

pub struct Ask {
    pub what: What,
    pub from: From,
    name: String,
    /// Its buttons after Cancel: Close, End, or both.
    choices: Vec<Choice>,
    /// The button with the keyboard.
    focus: Choice,
    hot: Option<Choice>,
    hits: Vec<(Rect, Choice)>,
    card: Option<Rect>,
    born: Instant,
    /// Put away (cancelled, or a press elsewhere): sliding back into the tab since then.
    leaving: Option<Instant>,
}

impl Ask {
    pub fn new(what: What, from: From, name: &str) -> Ask {
        Ask { what, from, name: name.to_string(), choices: vec![Choice::Close], focus: Choice::Close, hot: None, hits: Vec::new(), card: None, born: Instant::now(), leaving: None }
    }

    /// Running on a host: End too (`close`: Close as well, for a tab open here).
    pub fn ending(mut self, close: bool) -> Ask {
        self.choices = if close { vec![Choice::Close, Choice::End] } else { vec![Choice::End] };
        self.focus = self.choices[0];
        self
    }

    /// What the key that asked (and y) does: its first button.
    fn first(&self) -> Out {
        self.choose(self.choices[0])
    }

    /// Still sliding out or its light settling, or sliding back in: a frame is due.
    pub fn animating(&self) -> bool {
        self.born.elapsed() < GLOW || self.leaving.is_some()
    }

    /// Put away: it slides back into the tab (and takes no more input), then it's [`gone`](Ask::gone).
    pub fn retract(&mut self) {
        self.leaving.get_or_insert_with(Instant::now);
        (self.hits, self.hot) = (Vec::new(), None);
    }

    /// Put away, sliding back in.
    pub fn leaving(&self) -> bool {
        self.leaving.is_some()
    }

    /// Back in the tab: nothing more to draw.
    pub fn gone(&self) -> bool {
        self.leaving.is_some_and(|t| t.elapsed() >= SHRINK)
    }

    /// Where it was drawn last (in the bar, it's a control: a press there doesn't move the window;
    /// sliding back in, it isn't).
    pub fn card(&self) -> Option<Rect> {
        self.card.filter(|_| self.leaving.is_none())
    }

    /// A key: Enter the button lit, Esc cancels, Tab and the arrows go between the buttons. The
    /// key that asked, again, closes it.
    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        let plain = !m.ctrl && !m.alt && !m.sup;
        match k {
            Key::Esc => Out::Cancel,
            Key::Enter if plain => self.choose(self.focus),
            Key::Tab | Key::Left | Key::Right if !m.ctrl && !m.alt => {
                let all: Vec<Choice> = std::iter::once(Choice::Cancel).chain(self.choices.iter().copied()).collect();
                let at = all.iter().position(|&c| c == self.focus).unwrap_or(0);
                let back = k == Key::Left || (k == Key::Tab && m.shift);
                self.focus = all[if back { (at + all.len() - 1) % all.len() } else { (at + 1) % all.len() }];
                Out::Stay
            }
            Key::Char('w' | 'W') if m.ctrl && m.shift => self.first(),
            Key::Del if plain && self.from == From::Sidebar => self.first(),
            _ => Out::Stay,
        }
    }

    /// Typed text: Space the button lit; y or n (as the quit question takes them).
    pub fn text(&mut self, t: &str) -> Out {
        match t {
            " " => self.choose(self.focus),
            "y" | "Y" => self.first(),
            "n" | "N" => Out::Cancel,
            _ => Out::Stay,
        }
    }

    /// A press: on a button, it; on the rest of it, nothing; anywhere else, it's put away.
    pub fn press(&mut self, x: f32, y: f32) -> Out {
        match self.hits.iter().find(|h| h.0.contains(x, y)) {
            Some(&(_, c)) => self.choose(c),
            None if self.card.is_some_and(|r| r.contains(x, y)) => Out::Stay,
            None => Out::Cancel,
        }
    }

    /// The pointer at (x, y): whether it's over a button.
    pub fn motion(&mut self, x: f32, y: f32) -> bool {
        self.hot = self.hits.iter().find(|h| h.0.contains(x, y)).map(|h| h.1);
        self.hot.is_some()
    }

    fn choose(&self, c: Choice) -> Out {
        match c {
            Choice::Close => Out::Close,
            Choice::End => Out::End,
            Choice::Cancel => Out::Cancel,
        }
    }

    /// Draw it out of `anchor`, the pill or row being closed (none: a pill of its own at the top
    /// of `win`): the same height, from the same left end, grown to the right over what's beside
    /// it (to the left at the window's edge); a sidebar row keeps its width.
    pub fn draw(&mut self, d: &mut Desk, anchor: Option<Rect>, win: Rect) {
        self.hits.clear();
        let first = d.ops.len();
        let l = d.look;
        let a = anchor.unwrap_or_else(|| {
            let w = d.u(180.0);
            Rect::new((win.x + (win.w - w) / 2.0).round(), win.y + d.u(10.0), w, d.u(30.0))
        });
        let row = self.from == From::Sidebar && anchor.is_some();
        // Where its mark and its name are in each kind of pill (chrome.rs, terminal.rs, sidebar.rs).
        let (mark_x, name_x) = match self.from {
            From::Bar => (19.0, 32.0),
            From::Strip => (18.0, 30.0),
            From::Sidebar => (15.0, 30.0),
            From::Keys => (18.0, 31.0),
        };
        let (mark_x, name_x) = (d.u(mark_x), d.u(name_x));
        let h = a.h;
        let bh = (h - d.u(8.0)).clamp(d.u(20.0), d.u(28.0));
        let inset = ((h - bh) / 2.0).round().max(d.u(3.0));
        let gap = d.u(6.0);
        let label = |c: Choice| match c {
            Choice::Close => "Close",
            Choice::End => "End",
            Choice::Cancel => "Cancel",
        };
        // Cancel, then its buttons (the last, the one that ends it, red).
        let all: Vec<Choice> = std::iter::once(Choice::Cancel).chain(self.choices.iter().copied()).collect();
        let widths: Vec<f32> = all.iter().map(|&c| d.width(label(c), BODY, true) + d.u(20.0)).collect();
        let buttons_w = widths.iter().sum::<f32>() + gap * (all.len() - 1) as f32;
        let name_w = d.width(&self.name, BODY, true).min((a.w - name_x - d.u(12.0)).max(d.u(48.0)));
        let m = d.u(6.0);
        let most = (win.w - 2.0 * m).max(a.w);
        let full = if row { a.w } else { (name_x + name_w + d.u(12.0) + buttons_w + inset).max(a.w).min(most).round() };
        // Its left end stays put, unless that would take it out of the window.
        let x_full = if a.x + full > win.r() - m { (win.r() - m - full).max(win.x + m) } else { a.x };
        let t = (self.born.elapsed().as_secs_f32() / GROW.as_secs_f32()).min(1.0);
        // Put away: back in as quickly as it came out (from wherever it had got to), fading.
        let back = self.leaving.map_or(0.0, |at| (at.elapsed().as_secs_f32() / SHRINK.as_secs_f32()).min(1.0));
        let grown = 1.0 - (1.0 - t).powi(3);
        let e = grown * (1.0 - (1.0 - (1.0 - back).powi(3)));
        let at = |e: f32| Rect::new((a.x + (x_full - a.x) * e).round(), a.y, (a.w + (full - a.w) * e).round(), h);
        let pill = at(e);
        // Where its end had got to: the buttons stay there going back in, its end going back over
        // them.
        let end = at(grown).r();
        let rad = if row { d.u(8.0) } else { h / 2.0 };

        // Lit: a soft red light that settles into a soft red ring, and a shadow over what's
        // beside it.
        let g = (self.born.elapsed().as_secs_f32() / GLOW.as_secs_f32()).min(1.0);
        let glow = d.u(5.0);
        d.fill_a(pill.inset(-glow, -glow), rad + glow, l.err, 0.2 * (1.0 - g) * (1.0 - g));
        d.shadow(pill, rad);
        let ring = d.u(1.0).max(1.0);
        let ground = mix(l.card, l.err, 0.08);
        d.fill(pill, rad, mix(l.err, ground, 0.35 + 0.25 * g));
        d.fill(pill.inset(ring, ring), (rad - ring).max(0.0), ground);

        // Cancel, then Close at the end (they come out with its end); the keyboard's ringed.
        let by = (a.y + (h - bh) / 2.0).round();
        let mut rects = vec![Rect::default(); all.len()];
        let mut x = end - inset;
        for i in (0..all.len()).rev() {
            x -= widths[i];
            rects[i] = Rect::new(x, by, widths[i], bh);
            x -= gap;
        }
        let cancel = rects[0];
        // Its mark, the × asked for, and its name (the buttons slide over its end).
        let cy = pill.cy();
        let mx = pill.x + mark_x;
        d.fill_a(Rect::new(mx - d.u(10.0), cy - d.u(10.0), d.u(20.0), d.u(20.0)), d.u(10.0), l.err, 0.18);
        d.cross(mx, cy, l.err);
        let name_end = cancel.x - d.u(8.0);
        if name_end - (pill.x + name_x) > d.u(16.0) {
            d.clip(Some(Rect::new(pill.x, pill.y, name_end - pill.x, h)));
            let name = d.fit(&self.name, BODY, true, name_w.max(name_end - pill.x - name_x));
            d.text(pill.x + name_x, cy, &name, BODY, true, l.fg);
            d.clip(None);
        }
        // (Going back in, cut inside its round end, not square past it.)
        d.clip(Some(if back > 0.0 { Rect::new(pill.x, pill.y, (pill.w - rad * 0.6).max(0.0), h) } else { pill }));
        // The keyboard's button ringed in its own colour (Close's red, Cancel's grey).
        for (i, (&c, &r)) in all.iter().zip(&rects).enumerate() {
            let (kind, own) = if i > 0 && i + 1 == all.len() { (Btn::Danger, mix(l.err, ground, 0.35)) } else { (Btn::Normal, mix(l.dim, ground, 0.3)) };
            let label = label(c);
            if self.focus == c {
                let t = d.u(1.5).max(1.0);
                d.fill(r.inset(-t, -t), d.u(8.0) + t, own);
            }
            d.button(r, label, kind, self.hot == Some(c));
            if self.leaving.is_none() {
                self.hits.push((r.and(&pill), c));
            }
        }
        d.clip(None);
        self.card = Some(pill);
        // Sliding back in, it fades into the tab under it.
        if back > 0.0 {
            let a = 1.0 - back * back;
            for op in &mut d.ops[first..] {
                if let Op::Fill { a: oa, .. } | Op::Text { a: oa, .. } | Op::Ring { a: oa, .. } = op {
                    *oa *= a;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::{Look, test_fonts};

    /// Drawn once it's out.
    fn drawn(ask: &mut Ask, anchor: Option<Rect>, win: Rect) -> Rect {
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        ask.born = Instant::now() - Duration::from_secs(2);
        ask.draw(&mut d, anchor, win);
        ask.card.unwrap()
    }

    #[test]
    fn the_keyboard_answers_it() {
        let no = Mods::default();
        let mut a = Ask::new(What::Tab(7), From::Bar, "beta");
        assert_eq!(a.key(Key::Enter, no), Out::Close, "Close has the keyboard first");
        assert_eq!(a.key(Key::Tab, no), Out::Stay);
        assert_eq!(a.key(Key::Enter, no), Out::Cancel);
        assert_eq!(a.key(Key::Left, no), Out::Stay);
        assert_eq!(a.text(" "), Out::Close);
        assert_eq!(a.key(Key::Esc, no), Out::Cancel);
        assert_eq!(a.text("n"), Out::Cancel);
        assert_eq!(a.text("y"), Out::Close);
        // Anything else is taken (it doesn't go on to what's under it).
        assert_eq!(a.key(Key::Char('t'), Mods { ctrl: true, ..no }), Out::Stay);
        assert_eq!(a.text("x"), Out::Stay);
        // The key that asked, again: Ctrl+Shift+W anywhere; Del from the sidebar only.
        assert_eq!(a.key(Key::Char('w'), Mods { ctrl: true, shift: true, ..no }), Out::Close);
        assert_eq!(a.key(Key::Del, no), Out::Stay);
        let mut s = Ask::new(What::Tab(7), From::Sidebar, "beta");
        assert_eq!(s.key(Key::Del, no), Out::Close);
    }

    #[test]
    fn a_hosts_tab_is_closed_here_or_ended_there() {
        let no = Mods::default();
        // Open here: Close (only put away here) has the keyboard; End is past it, then Cancel.
        let mut a = Ask::new(What::Tab(7), From::Sidebar, "beta").ending(true);
        assert_eq!(a.key(Key::Enter, no), Out::Close);
        assert_eq!(a.text("y"), Out::Close);
        a.key(Key::Tab, no);
        assert_eq!(a.key(Key::Enter, no), Out::End);
        a.key(Key::Tab, no);
        assert_eq!(a.key(Key::Enter, no), Out::Cancel);
        a.key(Key::Left, no);
        assert_eq!(a.key(Key::Enter, no), Out::End);
        let pill = drawn(&mut a, Some(Rect::new(10.0, 300.0, 270.0, 44.0)), Rect::new(0.0, 0.0, 1200.0, 800.0));
        let at = |c: Choice| a.hits.iter().find(|h| h.1 == c).map(|h| h.0.x);
        assert!(at(Choice::Cancel) < at(Choice::Close) && at(Choice::Close) < at(Choice::End) && pill.w == 270.0, "Cancel, Close, End along the row");
        // Not open here: only End.
        let mut b = Ask::new(What::Host(0, 3), From::Sidebar, "beta").ending(false);
        assert_eq!(b.key(Key::Enter, no), Out::End);
        assert_eq!(b.key(Key::Del, no), Out::End);
        drawn(&mut b, Some(Rect::new(10.0, 300.0, 270.0, 44.0)), Rect::new(0.0, 0.0, 1200.0, 800.0));
        assert!(b.hits.iter().all(|h| h.1 != Choice::Close));
    }

    #[test]
    fn the_tab_slides_out_over_its_neighbours_and_the_pointer_answers_it() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let tab = Rect::new(600.0, 6.0, 160.0, 30.0);
        let mut a = Ask::new(What::Tab(1), From::Bar, "beta");
        let pill = drawn(&mut a, Some(tab), win);
        // Its own place and height, grown to the right (what's beside it isn't moved: it's drawn over).
        assert_eq!((pill.x, pill.y, pill.h), (tab.x, tab.y, tab.h));
        assert!(pill.w > tab.w + 40.0, "out as far as its buttons take: {pill:?}");
        let close = a.hits.iter().find(|h| h.1 == Choice::Close).unwrap().0;
        let cancel = a.hits.iter().find(|h| h.1 == Choice::Cancel).unwrap().0;
        assert!(cancel.r() < close.x && close.r() <= pill.r() && cancel.x > tab.x + 60.0, "Cancel, then Close at the end");
        assert!(close.y >= pill.y && close.b() <= pill.b(), "within its height");
        assert!(a.motion(close.x + 4.0, close.cy()) && !a.motion(pill.x + 4.0, pill.cy()));
        assert_eq!(a.press(pill.x + 4.0, pill.cy()), Out::Stay, "on it");
        assert_eq!(a.press(cancel.x + 4.0, cancel.cy()), Out::Cancel);
        assert_eq!(a.press(close.x + 4.0, close.cy()), Out::Close);
        assert_eq!(a.press(5.0, 700.0), Out::Cancel, "a press elsewhere puts it away");
        // At the window's edge it grows to the left instead, and stays in.
        let edge_tab = Rect::new(1120.0, 6.0, 70.0, 30.0);
        let edge = drawn(&mut a, Some(edge_tab), win);
        assert!(edge.r() <= win.r() - 5.0 && edge.x < edge_tab.x && edge.w > edge_tab.w);
        // A sidebar row keeps its size; its buttons come in at its end.
        let row = Rect::new(8.0, 300.0, 260.0, 44.0);
        let mut s = Ask::new(What::Tab(1), From::Sidebar, "beta");
        let r = drawn(&mut s, Some(row), win);
        assert_eq!((r.x, r.y, r.w, r.h), (row.x, row.y, row.w, row.h));
        assert!(s.hits.iter().all(|h| h.0.r() <= row.r() && h.0.x > row.x + 60.0));
        // Nothing to grow from: a pill of its own at the top, in the middle.
        let mid = drawn(&mut a, None, win);
        assert!(((mid.x + 90.0) - 600.0).abs() < 1.0 && mid.w > 180.0);
    }

    #[test]
    fn it_slides_out_quickly_and_settles() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let tab = Rect::new(100.0, 6.0, 140.0, 30.0);
        let mut a = Ask::new(What::Shell(3), From::Strip, "bash");
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        a.born = Instant::now();
        a.draw(&mut d, Some(tab), win);
        let start = a.card.unwrap();
        assert!(a.animating() && start.w < tab.w + 20.0, "it starts as the tab: {start:?}");
        let out = drawn(&mut a, Some(tab), win);
        assert!(!a.animating() && out.w > start.w + 60.0);
    }

    #[test]
    fn put_away_it_slides_back_into_the_tab_and_fades() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let tab = Rect::new(100.0, 6.0, 140.0, 30.0);
        let mut a = Ask::new(What::Tab(3), From::Bar, "beta");
        let out = drawn(&mut a, Some(tab), win);
        assert!(a.press(5.0, 700.0) == Out::Cancel && !a.leaving(), "the press says so; the app puts it away");
        a.retract();
        assert!(a.leaving() && a.animating() && !a.gone() && a.card().is_none(), "no longer a control");
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        a.leaving = Some(Instant::now() - SHRINK / 2);
        a.draw(&mut d, Some(tab), win);
        let half = a.card.unwrap();
        assert!(half.w < out.w - 40.0 && half.w > tab.w, "on its way back in: {half:?}");
        assert!(a.hits.is_empty(), "its buttons take nothing now");
        let faded = d.ops.iter().filter_map(|o| if let Op::Text { a, .. } = o { Some(*a) } else { None }).collect::<Vec<_>>();
        assert!(!faded.is_empty() && faded.iter().all(|&x| x < 0.9), "fading: {faded:?}");
        a.leaving = Some(Instant::now() - SHRINK);
        assert!(a.gone());
    }

    #[test]
    fn its_ring_and_the_keyboards_are_soft_and_its_own() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut a = Ask::new(What::Tab(3), From::Bar, "beta");
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        a.born = Instant::now() - Duration::from_secs(2);
        a.draw(&mut d, Some(Rect::new(100.0, 6.0, 140.0, 30.0)), win);
        let fills: Vec<(Rect, u32, f32)> = d.ops.iter().filter_map(|o| if let Op::Fill { r, c, a, .. } = o { Some((*r, *c, *a)) } else { None }).collect();
        assert!(fills.iter().all(|f| f.1 != look.accent), "the keyboard's ring isn't the theme's accent");
        // (Its × is red, as the one clicked was; round the pill, a red only part of the way.)
        assert!(fills.iter().all(|f| f.1 != look.err || f.0.w < 40.0 || f.2 < 0.05), "no bright red ring");
    }

    #[test]
    fn it_says_only_its_name_and_a_long_name_gives_way() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let tab = Rect::new(100.0, 6.0, 220.0, 30.0);
        let long = "a very long conversation title that goes on and on well past its pill";
        let mut a = Ask::new(What::Tab(3), From::Bar, long);
        let out = drawn(&mut a, Some(tab), win);
        assert!(out.w < tab.w + 220.0, "the name keeps the room it had: {out:?}");
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        a.draw(&mut d, Some(tab), win);
        let texts: Vec<String> = d.ops.iter().filter_map(|o| if let crate::desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect();
        assert_eq!(texts.len(), 3, "its name, Cancel, Close: {texts:?}");
        assert!(texts[0].starts_with("a very long") && texts[1..] == ["Cancel", "Close"], "{texts:?}");
    }
}
