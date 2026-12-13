//! Closing a tab or a terminal asks first: a small card under it (its tab in the bar, its row in
//! the sidebar, the terminal's pill), with Close and Cancel, by pointer or by keyboard. What else
//! closing it ends is said there: a program running, Claude at work, a scratch chat deleted.

use crate::desk::{BODY, Btn, Desk, Rect, SMALL};
use crate::keys::{Key, Mods};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    /// A tab (its pane's id), with its terminals.
    Tab(u64),
    /// A terminal (its id).
    Shell(u64),
}

/// Where the close was asked from: the card goes under it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum From {
    Bar,
    Sidebar,
    Strip,
    /// A key: under the thing, wherever it shows.
    Keys,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Close,
    Cancel,
    /// Taken; nothing to do.
    Stay,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Close,
    Cancel,
}

pub struct Ask {
    pub what: What,
    pub from: From,
    title: String,
    /// What else closing it ends, a line each; `true`: said as a warning.
    notes: Vec<(String, bool)>,
    /// The button with the keyboard.
    focus: Choice,
    hot: Option<Choice>,
    hits: Vec<(Rect, Choice)>,
    card: Option<Rect>,
}

impl Ask {
    pub fn new(what: What, from: From, name: &str, notes: Vec<(String, bool)>) -> Ask {
        let title = match what {
            What::Tab(_) => format!("Close “{name}”?"),
            What::Shell(_) => format!("Close the terminal “{name}”?"),
        };
        Ask { what, from, title, notes, focus: Choice::Close, hot: None, hits: Vec::new(), card: None }
    }

    /// A key: Enter the button lit, Esc cancels, Tab and the arrows go between the buttons. The
    /// key that asked, again, closes it.
    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        let plain = !m.ctrl && !m.alt && !m.sup;
        match k {
            Key::Esc => Out::Cancel,
            Key::Enter if plain => self.choose(self.focus),
            Key::Tab | Key::Left | Key::Right if !m.ctrl && !m.alt => {
                self.focus = if self.focus == Choice::Close { Choice::Cancel } else { Choice::Close };
                Out::Stay
            }
            Key::Char('w' | 'W') if m.ctrl && m.shift => Out::Close,
            Key::Del if plain && self.from == From::Sidebar => Out::Close,
            _ => Out::Stay,
        }
    }

    /// Typed text: Space the button lit; y or n (as the quit question takes them).
    pub fn text(&mut self, t: &str) -> Out {
        match t {
            " " => self.choose(self.focus),
            "y" | "Y" => Out::Close,
            "n" | "N" => Out::Cancel,
            _ => Out::Stay,
        }
    }

    /// A press: on a button, it; on the card, nothing; anywhere else, it's put away.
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
            Choice::Cancel => Out::Cancel,
        }
    }

    /// Draw it under `anchor` (above it if there's no room below; none: under the title bar's
    /// middle), within `win`.
    pub fn draw(&mut self, d: &mut Desk, anchor: Option<Rect>, win: Rect) {
        self.hits.clear();
        let l = d.look;
        let (pad, gap, m) = (d.u(10.0), d.u(6.0), d.u(8.0));
        let (title_h, note_h, bh) = (d.u(18.0), d.u(16.0), d.u(26.0));
        let most = d.u(360.0).min(win.w - 2.0 * m);
        let close_w = d.width("Close", BODY, true) + d.u(20.0);
        let cancel_w = d.width("Cancel", BODY, true) + d.u(20.0);
        let buttons_w = close_w + gap + cancel_w;
        // Nothing more to say: the question and its buttons on one row.
        let one_row = self.notes.is_empty();
        let title = d.fit(&self.title, BODY, true, if one_row { most - 2.0 * pad - buttons_w - d.u(14.0) } else { most - 2.0 * pad });
        let mut lines: Vec<(String, bool)> = Vec::new();
        for (n, warn) in &self.notes {
            lines.extend(d.wrap(n, SMALL, false, most - 2.0 * pad).into_iter().map(|s| (s, *warn)));
        }
        let title_w = d.width(&title, BODY, true);
        let inner = if one_row {
            title_w + d.u(14.0) + buttons_w
        } else {
            let mut widest = title_w.max(buttons_w);
            for (s, _) in &lines {
                widest = widest.max(d.width(s, SMALL, false));
            }
            widest
        };
        let w = (inner + 2.0 * pad).min(most).round();
        let h = if one_row { pad + bh + pad } else { pad + title_h + d.u(2.0) + lines.len() as f32 * note_h + d.u(8.0) + bh + pad };
        let (x, y) = match anchor {
            Some(a) => {
                let x = (a.x + a.w / 2.0 - w / 2.0).clamp(win.x + m, (win.r() - m - w).max(win.x + m));
                let (below, above) = (a.b() + d.u(6.0), a.y - d.u(6.0) - h);
                (x, if below + h > win.b() - m && above >= win.y { above } else { below })
            }
            None => (win.x + (win.w - w) / 2.0, win.y + d.u(12.0)),
        };
        let card = Rect::new(x.round(), y.round(), w, h);
        d.shadow(card, d.u(10.0));
        d.card(card);
        let tx = card.x + pad;
        if one_row {
            d.text(tx, card.y + pad + bh / 2.0, &title, BODY, true, l.fg);
        } else {
            let mut top = card.y + pad;
            d.text(tx, top + title_h / 2.0, &title, BODY, true, l.fg);
            top += title_h + d.u(2.0);
            for (s, warn) in &lines {
                d.text(tx, top + note_h / 2.0, s, SMALL, false, if *warn { l.warn } else { l.dim });
                top += note_h;
            }
        }
        // Cancel, then Close at the end; the keyboard's ringed in the accent.
        let by = card.b() - pad - bh;
        let mut bx = card.r() - pad;
        for (c, label, kind, bw) in [(Choice::Close, "Close", Btn::Danger, close_w), (Choice::Cancel, "Cancel", Btn::Normal, cancel_w)] {
            bx -= bw;
            let r = Rect::new(bx, by, bw, bh);
            if self.focus == c {
                let t = d.u(1.5).max(1.0);
                d.fill(r.inset(-t, -t), d.u(8.0) + t, l.accent);
            }
            d.button(r, label, kind, self.hot == Some(c));
            self.hits.push((r, c));
            bx -= gap;
        }
        self.card = Some(card);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::{Look, test_fonts};

    fn drawn(ask: &mut Ask, anchor: Option<Rect>, win: Rect) -> Rect {
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        ask.draw(&mut d, anchor, win);
        ask.card.unwrap()
    }

    #[test]
    fn the_keyboard_answers_it() {
        let no = Mods::default();
        let mut a = Ask::new(What::Tab(7), From::Bar, "beta", Vec::new());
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
        let mut s = Ask::new(What::Tab(7), From::Sidebar, "beta", Vec::new());
        assert_eq!(s.key(Key::Del, no), Out::Close);
    }

    #[test]
    fn it_sits_under_what_it_closes_and_the_pointer_answers_it() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let tab = Rect::new(600.0, 6.0, 160.0, 30.0);
        let mut a = Ask::new(What::Tab(1), From::Bar, "beta", vec![("vim is running in its terminal: closing stops it.".into(), true)]);
        let card = drawn(&mut a, Some(tab), win);
        assert!(card.y >= tab.b() && card.y - tab.b() < 10.0, "{card:?} under {tab:?}");
        assert!(((card.x + card.w / 2.0) - (tab.x + tab.w / 2.0)).abs() < 1.0, "centred on it");
        let close = a.hits.iter().find(|h| h.1 == Choice::Close).unwrap().0;
        let cancel = a.hits.iter().find(|h| h.1 == Choice::Cancel).unwrap().0;
        assert!(cancel.r() < close.x && close.r() <= card.r(), "Close at the end");
        assert!(a.motion(close.x + 4.0, close.cy()) && !a.motion(card.x + 4.0, card.y + 4.0));
        assert_eq!(a.press(card.x + 4.0, card.y + 4.0), Out::Stay, "on the card");
        assert_eq!(a.press(cancel.x + 4.0, cancel.cy()), Out::Cancel);
        assert_eq!(a.press(close.x + 4.0, close.cy()), Out::Close);
        assert_eq!(a.press(5.0, 700.0), Out::Cancel, "a press elsewhere puts it away");
        // At the window's edge it stays in; a row near the bottom has it above.
        let edge = drawn(&mut a, Some(Rect::new(1150.0, 6.0, 50.0, 30.0)), win);
        assert!(edge.r() <= win.r() - 7.0);
        let low = Rect::new(8.0, 740.0, 260.0, 44.0);
        let above = drawn(&mut a, Some(low), win);
        assert!(above.b() <= low.y, "{above:?} above {low:?}");
        // Nothing to go under: under the bar's middle.
        let mid = drawn(&mut a, None, win);
        assert!(((mid.x + mid.w / 2.0) - 600.0).abs() < 1.0);
    }

    #[test]
    fn long_notes_wrap_within_it() {
        let win = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let long = "A scratch chat: closing deletes it, with everything said in it, unless /keep keeps it first (it's then in Sessions).";
        let mut short = Ask::new(What::Shell(3), From::Strip, "bash", Vec::new());
        let mut wordy = Ask::new(What::Tab(3), From::Bar, "notes", vec![(long.into(), true), ("Claude is working in it: closing stops it.".into(), true)]);
        let (s, w) = (drawn(&mut short, None, win), drawn(&mut wordy, None, win));
        assert!(w.w <= 400.0 && w.h > s.h + 40.0, "{s:?} {w:?}");
        assert!(short.title.starts_with("Close the terminal"));
    }
}
