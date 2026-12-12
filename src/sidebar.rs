//! The sidebar: every tab, then the Claude sessions running on this computer outside them, in one
//! list. ☰ beside the tabs (or Ctrl+Shift+B) opens it: the tabs go into ☰, then it slides in and
//! the window grows by its width, so the conversation keeps its size (a maximized window can't
//! grow: the conversation makes room). A click goes to a tab, or opens a copy of a running session
//! in a new tab; its edge drags it wider or narrower.
//!
//! Its background is the window's own glass in a tint of its own, as see-through as the window
//! (Settings → Opacity): the title bar draws it (chrome.rs), with `panel` for the tint.

use std::path::PathBuf;

use crate::config::{Config, tilde};
use crate::desk::{BODY, Desk, Rect, SMALL, mix};
use crate::running::Running;

/// Its width's limits and default, in points.
pub const MIN: f32 = 200.0;
pub const MAX: f32 = 520.0;
pub const DEFAULT: f32 = 290.0;

/// What the sidebar shows of a tab.
pub struct TabInfo {
    pub title: String,
    pub account: String,
    pub work: bool,
    /// A scratch chat that isn't kept.
    pub scratch: bool,
    pub cwd: PathBuf,
    /// "needs you", "working", or "".
    pub state: &'static str,
    pub session: String,
}

/// What a click does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Go to this tab.
    Tab(usize),
    /// Close it (its ×).
    Close(usize),
    /// The new-tab launcher.
    New,
    /// A session running on this computer (an index into `Running::live`): a copy in a new tab.
    Here(usize),
}

enum Mark {
    Dot(u32),
    Ring(u32),
    Plus,
}

enum Entry {
    Title(String),
    Row { act: Act, mark: Mark, name: String, sub: String, badge: String, hot: bool, current: bool, path: bool },
    Note(String),
}

pub struct Sidebar {
    /// Its width, in points (dragging its edge changes it).
    pub width_pt: f32,
    pub hover: Option<Act>,
    scroll: f32,
    /// One wheel line, in pixels (a row's height, as last drawn).
    step: f32,
    hits: Vec<(Rect, Act)>,
}

impl Sidebar {
    pub fn new(width_pt: f32) -> Sidebar {
        Sidebar { width_pt: width_pt.clamp(MIN, MAX), hover: None, scroll: 0.0, step: 0.0, hits: Vec::new() }
    }

    /// Its width in pixels.
    pub fn width(&self, scale: f32) -> f32 {
        (self.width_pt.clamp(MIN, MAX) * scale).round()
    }

    /// Its edge dragged to `w` pixels from its left.
    pub fn drag_to(&mut self, w: f32, scale: f32) {
        self.width_pt = (w / scale.max(0.1)).clamp(MIN, MAX).round();
    }

    /// The row (or ×) at (x, y), window pixels.
    pub fn at(&self, x: f32, y: f32) -> Option<Act> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// The wheel turned `lines` (positive: up).
    pub fn wheel(&mut self, lines: i32) {
        self.scroll = (self.scroll - lines as f32 * self.step.max(1.0)).max(0.0);
    }

    /// Draw in `area` (below the title bar; its glass is already tinted). `current`: the tab shown
    /// (usize::MAX when a page is).
    pub fn draw(&mut self, d: &mut Desk, area: Rect, cfg: &Config, run: &Running, tabs: &[TabInfo], current: usize) {
        self.hits.clear();
        let l = d.look;
        let line = d.u(1.0).round().max(1.0);
        d.fill(Rect::new(area.r() - line, area.y, line, area.h), 0.0, l.sep);

        let (pad, row_h, title_h, note_h) = (d.u(8.0), d.u(46.0), d.u(30.0), d.u(20.0));
        self.step = row_h;
        let entries = self.entries(d, cfg, run, tabs, current, area.w);
        let view = Rect::new(area.x, area.y, area.w - line, area.h);
        let height = |e: &Entry| match e {
            Entry::Title(_) => title_h,
            Entry::Row { .. } => row_h,
            Entry::Note(_) => note_h,
        };
        let total: f32 = entries.iter().map(height).sum::<f32>() + 2.0 * pad;
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        d.clip(Some(view));
        let (x0, x1) = (view.x + pad, view.r() - pad);
        let mut y = view.y + pad - self.scroll;
        for e in &entries {
            let h = height(e);
            if y + h >= view.y && y <= view.b() {
                match e {
                    Entry::Title(t) => {
                        let t = d.fit(t, SMALL, true, x1 - x0 - d.u(8.0));
                        d.text(x0 + d.u(8.0), y + title_h - d.u(10.0), &t, SMALL, true, l.accent);
                    }
                    Entry::Note(t) => {
                        let t = d.fit(t, SMALL, false, x1 - x0 - d.u(8.0));
                        d.text(x0 + d.u(8.0), y + note_h / 2.0, &t, SMALL, false, l.faint);
                    }
                    Entry::Row { act, mark, name, sub, badge, hot, current, path } => {
                        let rr = Rect::new(x0, y + d.u(1.0), x1 - x0, row_h - d.u(2.0));
                        let over = self.hover.is_some_and(|h| h == *act || matches!((h, act), (Act::Close(a), Act::Tab(b)) if a == *b));
                        if *current {
                            d.fill(rr, d.u(8.0), l.sel);
                        } else if over {
                            d.fill(rr, d.u(8.0), l.hover);
                        }
                        let (cx, cy) = (rr.x + d.u(15.0), rr.cy());
                        draw_mark(d, mark, cx, cy);
                        let tx = rr.x + d.u(30.0);
                        let right = rr.r() - d.u(10.0);
                        // A tab's ×, under the pointer (where its badge is otherwise).
                        let closes = match act {
                            Act::Tab(i) if over => Some(*i),
                            _ => None,
                        };
                        let bx = if let Some(i) = closes {
                            let c = Rect::new(right - d.u(20.0), cy - d.u(10.0), d.u(20.0), d.u(20.0));
                            let hot_x = self.hover == Some(Act::Close(i));
                            if hot_x {
                                d.fill(c, c.h / 2.0, l.hover);
                            }
                            cross(d, c.x + c.w / 2.0, c.cy(), if hot_x { l.fg } else { l.dim });
                            self.hits.push((c.and(&view), Act::Close(i)));
                            c.x - d.u(4.0)
                        } else if badge.is_empty() {
                            right
                        } else {
                            d.text_right(right, cy - d.u(8.0), badge, SMALL, *hot, if *hot { l.accent } else { l.faint })
                        };
                        let name = d.fit(name, BODY, *current, bx - tx - d.u(8.0));
                        d.text(tx, cy - d.u(8.0), &name, BODY, *current, l.fg);
                        // A folder keeps its end; anything else, its start.
                        let sub = if *path { d.fit_start(sub, SMALL, false, bx - tx) } else { d.fit(sub, SMALL, false, bx - tx) };
                        d.text(tx, cy + d.u(10.0), &sub, SMALL, false, if *current { l.fg } else { l.dim });
                        self.hits.push((rr.and(&view), *act));
                    }
                }
            }
            y += h;
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);
    }

    /// The list, top to bottom: the tabs, then what's running here.
    fn entries(&self, d: &mut Desk, cfg: &Config, run: &Running, tabs: &[TabInfo], current: usize, w: f32) -> Vec<Entry> {
        let l = d.look;
        let colour = |work: bool| if work { l.work } else { l.accent };
        let mut v = vec![Entry::Title(format!("Tabs · {}", tabs.len()))];
        for (i, t) in tabs.iter().enumerate() {
            let c = colour(t.work);
            let sub = if t.scratch { format!("{} · scratch chat", t.account) } else { format!("{} · {}", t.account, tilde(&t.cwd)) };
            v.push(Entry::Row {
                act: Act::Tab(i),
                mark: if t.scratch { Mark::Ring(c) } else { Mark::Dot(c) },
                name: t.title.clone(),
                sub,
                badge: t.state.into(),
                hot: t.state == "needs you",
                current: i == current,
                path: !t.scratch,
            });
        }
        v.push(Entry::Row { act: Act::New, mark: Mark::Plus, name: "New tab…".into(), sub: "A folder, or a scratch chat".into(), badge: String::new(), hot: false, current: false, path: false });

        v.push(Entry::Title("Running on this computer".into()));
        let mut here = 0;
        for (i, s) in run.live.iter().enumerate() {
            // Those in a tab are listed above.
            if tabs.iter().any(|t| !t.session.is_empty() && t.session == s.session) {
                continue;
            }
            here += 1;
            let work = cfg.accounts.get(s.account).is_some_and(|a| a.is_work());
            let name = if s.name.is_empty() { s.cwd.file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()) } else { s.name.clone() };
            let mut sub = tilde(&s.cwd);
            if !s.kind.is_empty() && s.kind != "interactive" {
                sub = format!("{} · {sub}", s.kind);
            }
            let badge = match s.status.as_str() {
                "busy" => "working".to_string(),
                "idle" | "" => String::new(),
                o => o.to_string(),
            };
            v.push(Entry::Row { act: Act::Here(i), mark: Mark::Ring(colour(work)), name, sub, badge, hot: false, current: false, path: true });
        }
        if here == 0 {
            v.push(Entry::Note(if run.live_loading() && !run.live_loaded { "Looking…" } else { "Nothing else is running here." }.into()));
        }
        // Why an account couldn't list them, in a few lines.
        for e in &run.live_errors {
            for line in d.wrap(e, SMALL, false, w - d.u(40.0)).into_iter().take(3) {
                v.push(Entry::Note(line));
            }
        }
        v
    }
}

/// The sidebar's tint: the window's background a little toward its cards.
pub fn panel(l: &crate::desk::Look) -> u32 {
    mix(l.bg, l.card, 0.7)
}

/// A row's mark at (cx, cy).
fn draw_mark(d: &mut Desk, m: &Mark, cx: f32, cy: f32) {
    let l = d.look;
    let r = d.u(5.0);
    match m {
        Mark::Dot(c) => d.fill(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, *c),
        Mark::Ring(c) => d.ring(cx, cy, r, d.u(2.0), *c),
        Mark::Plus => {
            let (arm, t) = (d.u(6.0), d.u(2.0));
            d.fill(Rect::new(cx - arm, cy - t / 2.0, arm * 2.0, t), t / 2.0, l.accent);
            d.fill(Rect::new(cx - t / 2.0, cy - arm, t, arm * 2.0), t / 2.0, l.accent);
        }
    }
}

/// An × centred on (cx, cy), from short steps.
fn cross(d: &mut Desk, cx: f32, cy: f32, c: u32) {
    let (arm, th) = (d.u(3.5), d.u(1.4).max(1.0));
    let steps = (arm * 2.0).ceil() as i32;
    for k in 0..=steps {
        let f = -arm + k as f32 * (2.0 * arm / steps as f32);
        d.fill(Rect::new(cx + f - th / 2.0, cy + f - th / 2.0, th, th), 0.0, c);
        d.fill(Rect::new(cx + f - th / 2.0, cy - f - th / 2.0, th, th), 0.0, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_width_is_dragged_within_limits() {
        let mut sb = Sidebar::new(DEFAULT);
        assert_eq!(sb.width(2.0), 580.0);
        // Dragged to 700 px at 2×: 350 points; past the limits, held at them.
        sb.drag_to(700.0, 2.0);
        assert_eq!(sb.width_pt, 350.0);
        sb.drag_to(50.0, 1.0);
        assert_eq!(sb.width_pt, MIN);
        sb.drag_to(5000.0, 1.0);
        assert_eq!(sb.width_pt, MAX);
    }
}
