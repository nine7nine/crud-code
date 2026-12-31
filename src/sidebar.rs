//! The sidebar: every tab, then the Claude sessions running on this computer outside them, in one
//! list. ☰ beside the tabs (or Ctrl+Shift+B) opens it: the tabs go into ☰, then it slides in and
//! the window grows by its width, so the conversation keeps its size (a maximized window can't
//! grow: the conversation makes room). A click goes to a tab, or follows a running session live
//! in a new tab; its edge drags it wider or narrower, and the width it's left at is kept for next
//! time (`sidebar.json` in the state folder: remembered, not a setting).
//!
//! From the keyboard (Ctrl+Shift+B shows it and goes to it): ↑ ↓ Home End PgUp PgDn choose a row,
//! Enter opens it, Delete closes a tab, Esc goes back to the conversation (it stays shown).
//!
//! Its background is the window's own glass in a tint of its own, as see-through as the window
//! (Settings → Opacity): the title bar draws it (chrome.rs), with `panel` for the tint.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config::{Config, tilde};
use crate::desk::{BODY, Desk, Rect, SMALL, mix};
use crate::keys::{Key, Mods};
use crate::running::Running;
use crate::scroll::BarId;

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
    /// What its dot shows.
    pub activity: crate::chrome::Activity,
    pub session: String,
    /// The working line's colour while Claude works (its dot takes it).
    pub hue: Option<u32>,
    /// A terminal is open for its account and folder (its terminal button lit).
    pub terminal: bool,
    /// Another computer's tab: that host (its index in `HostInfo`s, as main keeps them) and
    /// its tab there. It's listed under that computer, not with the tabs.
    pub remote: Option<(usize, u64)>,
}

/// Another computer's host, as the sidebar lists it.
pub struct HostInfo {
    /// Its index among main's hosts (what Act::HostTab names).
    pub index: usize,
    pub name: String,
    /// How it stands, when it isn't connected (else empty).
    pub note: String,
    pub tabs: Vec<HostTab>,
    /// Another computer's (not this one's own host).
    pub away: bool,
}

/// A host's tab, as the host lists it.
pub struct HostTab {
    pub id: u64,
    pub title: String,
    pub sub: String,
    pub badge: String,
    pub work: bool,
    pub busy: bool,
    /// Its Claude Code session, the id its engine runs under and its process (this computer's
    /// host's: running here, listed once, as its tab).
    pub session: String,
    pub runs_as: String,
    pub pid: u32,
}

/// Where how it was last left is kept.
fn saved_file() -> PathBuf {
    crate::config::state_dir().join("sidebar.json")
}

/// How it was last left: its width (points), else the default, and whether it was shown.
pub fn saved() -> (f32, bool) {
    read_saved(&saved_file())
}

/// Keep its width `w` (points) and whether it's shown for next time.
pub fn save(w: f32, open: bool) {
    write_saved(&saved_file(), w, open);
}

fn read_saved(path: &Path) -> (f32, bool) {
    let v = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
    (v.get("width").and_then(Value::as_f64).map_or(DEFAULT, |w| (w as f32).clamp(MIN, MAX)), v.get("open").and_then(Value::as_bool).unwrap_or(false))
}

fn write_saved(path: &Path, w: f32, open: bool) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, json!({ "width": w.round(), "open": open }).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// What a key did in the sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyOut {
    /// Not the sidebar's (a shortcut): it goes on.
    Pass,
    /// Move tab .0 to .1 (Alt+Up, Alt+Down on it).
    Move(usize, usize),
    /// Taken (a move, or nothing).
    Stay,
    /// Open (or close) this.
    Do(Act),
    /// Back to the conversation.
    Leave,
}

/// What a click does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// Go to this tab.
    Tab(usize),
    /// Close it (its dot, under the pointer, is its ×).
    Close(usize),
    /// Its terminal: the one open for its account and folder, else a new one.
    Terminal(usize),
    /// The new-tab launcher.
    New,
    /// A session running on this computer (its `running::key`): followed live in a new tab.
    Here(u64),
    /// A host's tab not open here (its host's index, its id there): opened in a new tab.
    HostTab(usize, u64),
    /// Its dot, under the pointer its ×: ended there (asked first).
    EndHost(usize, u64),
    /// The new-tab launcher on another computer (its host's index).
    NewOn(usize),
}

enum Mark {
    Dot(u32),
    Ring(u32),
    Scratch(u32),
    Plus,
}

enum Entry {
    Title(String),
    /// `hue`: its mark's colour for now; `terminal`: a tab's terminal button (lit: one is open).
    Row {
        act: Act,
        mark: Mark,
        name: String,
        sub: String,
        badge: String,
        current: bool,
        path: bool,
        activity: crate::chrome::Activity,
        hue: Option<u32>,
        terminal: Option<bool>,
    },
    Note(String),
}

pub struct Sidebar {
    /// Its width, in points (dragging its edge changes it).
    pub width_pt: f32,
    pub hover: Option<Act>,
    /// The keyboard is in it, on `sel` (a row's click), brought into view at the next draw.
    pub focused: bool,
    sel: Option<Act>,
    reveal: bool,
    /// Its rows as last drawn, in order: what each does and its top and height in the list.
    rows: Vec<(Act, f32, f32)>,
    scroll: f32,
    /// One wheel line, in pixels (a row's height, as last drawn).
    step: f32,
    hits: Vec<(Rect, Act)>,
    /// A tab being dragged: where it is now among the tabs, and its row's top (it follows the
    /// pointer).
    pub drag: Option<(usize, f32)>,
    /// Where the list's top is in the window (rows are kept from there).
    origin: f32,
}

impl Sidebar {
    pub fn new(width_pt: f32) -> Sidebar {
        Sidebar { width_pt: width_pt.clamp(MIN, MAX), hover: None, focused: false, sel: None, reveal: false, rows: Vec::new(), scroll: 0.0, step: 0.0, hits: Vec::new(), drag: None, origin: 0.0 }
    }

    /// Tab `i`'s row as last drawn, if it shows.
    pub fn tab_row(&self, i: usize) -> Option<Rect> {
        self.hits.iter().find(|h| h.1 == Act::Tab(i) && h.0.h > 0.0).map(|h| h.0)
    }

    /// Where a host's tab not open here was drawn last (its row).
    pub fn host_row(&self, host: usize, tab: u64) -> Option<Rect> {
        self.hits.iter().find(|h| h.1 == Act::HostTab(host, tab) && h.0.h > 0.0).map(|h| h.0)
    }

    /// The tabs' rows as last drawn, in order: their top and bottom in the window.
    pub fn tab_slots(&self) -> Vec<(f32, f32)> {
        // (In the tabs' order: another computer's are further down, under it.)
        let mut v: Vec<(usize, f32, f32)> = self.rows.iter().filter_map(|r| if let Act::Tab(i) = r.0 { Some((i, self.origin + r.1, self.origin + r.1 + r.2)) } else { None }).collect();
        v.sort_by_key(|r| r.0);
        v.into_iter().map(|r| (r.1, r.2)).collect()
    }

    /// The keyboard goes to it, on tab `current`.
    pub fn focus(&mut self, current: usize) {
        self.focused = true;
        self.sel = Some(Act::Tab(current));
        self.reveal = true;
    }

    /// A key while it has the keyboard.
    pub fn key(&mut self, k: Key, m: Mods) -> KeyOut {
        // Alt+Up, Alt+Down: the tab chosen moves, and stays chosen.
        if m.alt
            && !m.ctrl
            && !m.sup
            && matches!(k, Key::Up | Key::Down)
            && let Some(Act::Tab(i)) = self.sel
        {
            let tabs = self.rows.iter().filter(|r| matches!(r.0, Act::Tab(_))).count();
            let to = if k == Key::Up { i.checked_sub(1) } else { Some(i + 1).filter(|&t| t < tabs) };
            return match to {
                Some(to) => {
                    self.sel = Some(Act::Tab(to));
                    self.reveal = true;
                    KeyOut::Move(i, to)
                }
                None => KeyOut::Stay,
            };
        }
        if m.ctrl || m.alt || m.sup {
            return KeyOut::Pass;
        }
        let acts: Vec<Act> = self.rows.iter().map(|r| r.0).collect();
        if acts.is_empty() {
            return if k == Key::Esc { KeyOut::Leave } else { KeyOut::Stay };
        }
        let at = self.sel.and_then(|s| acts.iter().position(|a| *a == s));
        let last = acts.len() - 1;
        let page = 6;
        let to = |i: usize| Some(i.min(last));
        let next = match k {
            Key::Up => to(at.map_or(last, |i| i.saturating_sub(1))),
            Key::Down => to(at.map_or(0, |i| i + 1)),
            Key::Home => Some(0),
            Key::End => Some(last),
            Key::PgUp => to(at.map_or(0, |i| i.saturating_sub(page))),
            Key::PgDown => to(at.map_or(0, |i| i + page)),
            Key::Enter | Key::Char(' ') => return at.map_or(KeyOut::Stay, |i| KeyOut::Do(acts[i])),
            Key::Del => {
                return match at.map(|i| acts[i]) {
                    Some(Act::Tab(t)) => KeyOut::Do(Act::Close(t)),
                    Some(Act::HostTab(h, t)) => KeyOut::Do(Act::EndHost(h, t)),
                    _ => KeyOut::Stay,
                };
            }
            Key::Esc | Key::Tab => return KeyOut::Leave,
            _ => return KeyOut::Stay,
        };
        self.sel = next.map(|i| acts[i]);
        self.reveal = true;
        KeyOut::Stay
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

    /// The scrollbar dragged: this far down.
    pub fn scroll_to(&mut self, px: f32) {
        self.scroll = px;
    }

    /// The wheel turned `lines` (positive: up).
    pub fn wheel(&mut self, lines: i32) {
        self.scroll = (self.scroll - lines as f32 * self.step.max(1.0)).max(0.0);
    }

    /// Draw in `area` (below the title bar; its glass is already tinted). `current`: the tab shown
    /// (usize::MAX when a page is).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, d: &mut Desk, area: Rect, cfg: &Config, run: &Running, tabs: &[TabInfo], hosts: &[HostInfo], current: usize) {
        self.hits.clear();
        let l = d.look;
        let line = d.u(1.0).round().max(1.0);
        d.fill(Rect::new(area.r() - line, area.y, line, area.h), 0.0, l.sep);

        let (pad, row_h, title_h, note_h) = (d.u(8.0), d.u(46.0), d.u(30.0), d.u(20.0));
        self.step = row_h;
        let entries = self.entries(d, cfg, run, tabs, hosts, current, area.w);
        let view = Rect::new(area.x, area.y, area.w - line, area.h);
        let height = |e: &Entry| match e {
            Entry::Title(_) => title_h,
            Entry::Row { .. } => row_h,
            Entry::Note(_) => note_h,
        };
        let total: f32 = entries.iter().map(height).sum::<f32>() + 2.0 * pad;
        self.rows.clear();
        let mut at = pad;
        for e in &entries {
            if let Entry::Row { act, .. } = e {
                self.rows.push((*act, at, row_h));
            }
            at += height(e);
        }
        // The keyboard's row: one that's gone (a tab closed) falls to the one in its place.
        if self.focused
            && let Some(s) = self.sel
            && !self.rows.iter().any(|r| r.0 == s)
        {
            let i = match s {
                Act::Tab(i) | Act::Close(i) | Act::Terminal(i) => i.min(tabs.len().saturating_sub(1)),
                _ => 0,
            };
            self.sel = Some(if tabs.is_empty() { Act::New } else { Act::Tab(i) });
        }
        if std::mem::take(&mut self.reveal)
            && let Some(&(_, top, h)) = self.rows.iter().find(|r| Some(r.0) == self.sel)
        {
            if top - pad < self.scroll {
                self.scroll = top - pad;
            } else if top + h + pad > self.scroll + view.h {
                self.scroll = top + h + pad - view.h;
            }
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        d.clip(Some(view));
        let (x0, x1) = (view.x + pad, view.r() - pad);
        let mut y = view.y + pad - self.scroll;
        self.origin = view.y - self.scroll;
        let mut lifted: Option<(&Entry, Rect)> = None;
        for e in &entries {
            let h = height(e);
            // A tab being dragged leaves its place empty; it's drawn last, lifted, where the
            // pointer has it.
            if let Entry::Row { act: Act::Tab(i), .. } = e
                && self.drag.is_some_and(|(j, _)| j == *i)
            {
                lifted = Some((e, Rect::new(x0, y + d.u(1.0), x1 - x0, row_h - d.u(2.0))));
            } else if y + h >= view.y && y <= view.b() {
                match e {
                    Entry::Title(t) => {
                        let t = d.fit(t, SMALL, true, x1 - x0 - d.u(8.0));
                        d.text(x0 + d.u(8.0), y + title_h - d.u(10.0), &t, SMALL, true, l.accent);
                    }
                    Entry::Note(t) => {
                        let t = d.fit(t, SMALL, false, x1 - x0 - d.u(8.0));
                        d.text(x0 + d.u(8.0), y + note_h / 2.0, &t, SMALL, false, l.faint);
                    }
                    Entry::Row { .. } => {
                        let rr = Rect::new(x0, y + d.u(1.0), x1 - x0, row_h - d.u(2.0));
                        self.draw_row(d, e, rr, view, false);
                    }
                }
            }
            y += h;
        }
        if let (Some((e, rr)), Some((_, top))) = (lifted, self.drag) {
            let top = (top + d.u(1.0)).clamp(view.y, (view.b() - rr.h).max(view.y));
            self.draw_row(d, e, Rect::new(rr.x, top, rr.w, rr.h), view, true);
        }
        d.clip(None);
        d.scrollbar(BarId::Sidebar, view, total, view.h, self.scroll);
    }

    /// A row: a tab, the new-tab row, a session running here. `lifted`: a tab being dragged,
    /// drawn over the rest where the pointer has it (nothing to click on it then).
    #[allow(clippy::too_many_arguments)]
    fn draw_row(&mut self, d: &mut Desk, e: &Entry, rr: Rect, view: Rect, lifted: bool) {
        let l = d.look;
        let Entry::Row { act, mark, name, sub, badge, current, path, activity, hue, terminal } = e else { return };
        let hits_before = self.hits.len();
        // Lifted: it stands on a card of its own, over the rows it passes.
        if lifted {
            d.shadow(rr, d.u(8.0));
            d.fill(rr, d.u(8.0), mix(l.card, l.fg, 0.04));
        }
        let over = self.hover.is_some_and(|h| {
            h == *act || matches!((h, act), (Act::Close(a) | Act::Terminal(a), Act::Tab(b)) if a == *b) || matches!((h, act), (Act::EndHost(a, b), Act::HostTab(c, e)) if a == *c && b == *e)
        });
        if *current {
            d.fill(rr, d.u(8.0), l.sel);
        } else if over {
            d.fill(rr, d.u(8.0), l.hover);
        }
        // The keyboard's row: washed in the accent, with a bar at its start.
        if self.focused && self.sel == Some(*act) {
            d.fill_a(rr, d.u(8.0), l.accent, 0.16);
            d.fill(Rect::new(rr.x + d.u(3.0), rr.y + d.u(10.0), d.u(3.0), rr.h - d.u(20.0)), d.u(1.5), l.accent);
        }
        let (cx, cy) = (rr.x + d.u(15.0), rr.cy());
        // A tab's dot under the pointer is its ×.
        match act {
            Act::Tab(i) => {
                let c = Rect::new(cx - d.u(10.0), cy - d.u(10.0), d.u(20.0), d.u(20.0));
                if self.hover == Some(Act::Close(*i)) {
                    // Red (a wash that shows on the current row's colour too).
                    d.fill_a(c, c.h / 2.0, l.err, 0.18);
                    d.cross(cx, cy, l.err);
                } else {
                    draw_mark(d, mark, *activity, *hue, cx, cy);
                }
                self.hits.push((c.and(&view), Act::Close(*i)));
            }
            Act::HostTab(h, t) => {
                let c = Rect::new(cx - d.u(10.0), cy - d.u(10.0), d.u(20.0), d.u(20.0));
                if self.hover == Some(Act::EndHost(*h, *t)) {
                    d.fill_a(c, c.h / 2.0, l.err, 0.18);
                    d.cross(cx, cy, l.err);
                } else {
                    draw_mark(d, mark, *activity, *hue, cx, cy);
                }
                self.hits.push((c.and(&view), Act::EndHost(*h, *t)));
            }
            _ => draw_mark(d, mark, *activity, *hue, cx, cy),
        }
        let tx = rr.x + d.u(30.0);
        let right = rr.r() - d.u(10.0);
        let bx = match (act, terminal) {
            // A tab's terminal: lit when one is open; else there under the pointer
            // and on the current tab. Its room is kept either way.
            (Act::Tab(i), Some(live)) => {
                let tw = d.width(crate::chrome::TERM_GLYPH, BODY, false);
                let c = Rect::new(right - tw - d.u(10.0), cy - d.u(12.0), tw + d.u(10.0), d.u(24.0));
                let hot_t = self.hover == Some(Act::Terminal(*i));
                if *live || over || *current {
                    let tint = match mark {
                        Mark::Dot(c) | Mark::Ring(c) | Mark::Scratch(c) => *c,
                        Mark::Plus => l.accent,
                    };
                    if *live {
                        lit_glyph(d, c, tint, hot_t);
                    } else {
                        if hot_t {
                            d.fill_a(c, d.u(6.0), l.fg, 0.12);
                        }
                        d.text(c.x + d.u(5.0), cy, crate::chrome::TERM_GLYPH, BODY, false, if hot_t { l.fg } else { mix(l.dim, l.fg, 0.5) });
                    }
                    self.hits.push((c.and(&view), Act::Terminal(*i)));
                }
                c.x - d.u(4.0)
            }
            _ if badge.is_empty() => right,
            _ => d.text_right(right, cy - d.u(8.0), badge, SMALL, false, if *current { l.fg } else { l.dim }),
        };
        let name = d.fit(name, BODY, *current, bx - tx - d.u(8.0));
        d.text(tx, cy - d.u(8.0), &name, BODY, *current, l.fg);
        // A folder keeps its end; anything else, its start.
        let sub = if *path { d.fit_path(sub, SMALL, false, bx - tx) } else { d.fit(sub, SMALL, false, bx - tx) };
        d.text(tx, cy + d.u(10.0), &sub, SMALL, false, if *current { l.fg } else { l.dim });
        self.hits.push((rr.and(&view), *act));
        if lifted {
            self.hits.truncate(hits_before);
        }
    }

    /// The list, top to bottom: the tabs, then what's running here.
    #[allow(clippy::too_many_arguments)]
    fn entries(&self, d: &mut Desk, cfg: &Config, run: &Running, tabs: &[TabInfo], hosts: &[HostInfo], current: usize, w: f32) -> Vec<Entry> {
        let l = d.look;
        let colour = |work: bool| if work { l.work } else { l.accent };
        let mut v = vec![Entry::Title(format!("Tabs · {}", tabs.iter().filter(|t| t.remote.is_none()).count()))];
        for (i, t) in tabs.iter().enumerate() {
            if t.remote.is_some() {
                continue;
            }
            let c = colour(t.work);
            let sub = if t.scratch { format!("{} · scratch chat", t.account) } else { format!("{} · {}", t.account, tilde(&t.cwd)) };
            // (What it's doing is its dot's to show.)
            v.push(Entry::Row {
                act: Act::Tab(i),
                mark: if t.scratch { Mark::Scratch(c) } else { Mark::Dot(c) },
                name: t.title.clone(),
                sub,
                badge: String::new(),
                current: i == current,
                path: !t.scratch,
                activity: t.activity,
                hue: t.hue,
                terminal: Some(t.terminal),
            });
        }
        v.push(Entry::Row {
            act: Act::New,
            mark: Mark::Plus,
            name: "New tab…".into(),
            sub: "A folder, or a scratch chat".into(),
            badge: String::new(),
            current: false,
            path: false,
            activity: Default::default(),
            hue: None,
            terminal: None,
        });

        // Each other computer: its tabs open here, then the rest of what runs there.
        for h in hosts {
            v.push(Entry::Title(h.name.clone()));
            let mut shown = 0;
            for (i, t) in tabs.iter().enumerate() {
                if t.remote.is_none_or(|r| r.0 != h.index) {
                    continue;
                }
                shown += 1;
                v.push(Entry::Row {
                    act: Act::Tab(i),
                    mark: Mark::Dot(colour(t.work)),
                    name: t.title.clone(),
                    sub: format!("{} · {}", t.account, t.cwd.display()),
                    badge: String::new(),
                    current: i == current,
                    path: true,
                    activity: t.activity,
                    hue: t.hue,
                    terminal: Some(t.terminal),
                });
            }
            for t in &h.tabs {
                if tabs.iter().any(|x| x.remote == Some((h.index, t.id))) {
                    continue;
                }
                shown += 1;
                let activity = if t.busy { crate::chrome::Activity::Working } else { crate::chrome::Activity::Still };
                v.push(Entry::Row {
                    act: Act::HostTab(h.index, t.id),
                    mark: Mark::Ring(colour(t.work)),
                    name: t.title.clone(),
                    sub: t.sub.clone(),
                    badge: t.badge.clone(),
                    current: false,
                    path: true,
                    activity,
                    hue: None,
                    terminal: None,
                });
            }
            if !h.note.is_empty() {
                v.push(Entry::Note(h.note.clone()));
            } else if shown == 0 && !h.away {
                v.push(Entry::Note("Nothing is running there.".into()));
            }
            if h.away {
                v.push(Entry::Row {
                    act: Act::NewOn(h.index),
                    mark: Mark::Plus,
                    name: format!("New tab on {}…", h.name),
                    sub: "A folder, or a session there".into(),
                    badge: String::new(),
                    current: false,
                    path: false,
                    activity: Default::default(),
                    hue: None,
                    terminal: None,
                });
            }
        }
        // Last, and only when something else runs here: Claude Code sessions outside Crud-Code
        // (a terminal's, an editor's).
        let mut others = Vec::new();
        for s in &run.live {
            // This window's own are its tabs, listed above; this computer's host's, below.
            let host_tab =
                hosts.iter().filter(|h| !h.away).flat_map(|h| &h.tabs).any(|t| [&t.session, &t.runs_as].iter().any(|id| !id.is_empty() && **id == s.session) || (t.pid != 0 && t.pid == s.pid));
            if run.is_ours(s) || host_tab || tabs.iter().any(|t| !t.session.is_empty() && t.session == s.session) {
                continue;
            }
            let work = cfg.accounts.get(s.account).is_some_and(|a| a.is_work());
            let name = if s.name.is_empty() { s.cwd.file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()) } else { s.name.clone() };
            let mut sub = tilde(&s.cwd);
            if !s.kind.is_empty() && s.kind != "interactive" {
                sub = format!("{} · {sub}", s.kind);
            }
            // Working: its ring breathes, as a tab's dot does; anything else unusual is said.
            let badge = match s.status.as_str() {
                "busy" | "idle" | "" => String::new(),
                o => o.to_string(),
            };
            let activity = if s.status == "busy" { crate::chrome::Activity::Working } else { crate::chrome::Activity::Still };
            others.push(Entry::Row {
                act: Act::Here(crate::running::key(&s.session)),
                mark: Mark::Ring(colour(work)),
                name,
                sub,
                badge,
                current: false,
                path: true,
                activity,
                hue: None,
                terminal: None,
            });
        }
        // Why an account couldn't list them, in a few lines.
        for e in &run.live_errors {
            for line in d.wrap(e, SMALL, false, w - d.u(40.0)).into_iter().take(3) {
                others.push(Entry::Note(line));
            }
        }
        if !others.is_empty() {
            v.push(Entry::Title("Running on this computer".into()));
            v.append(&mut others);
        }
        v
    }
}

/// A terminal button that's lit (one is open) in `c`: on a fill of `tint`, in a lighter shade of
/// it, bold (centred where the plain one sits).
fn lit_glyph(d: &mut Desk, c: Rect, tint: u32, hot: bool) {
    d.fill_a(c, d.u(6.0), tint, if hot { 0.42 } else { 0.28 });
    let bw = d.width(crate::chrome::TERM_GLYPH, BODY, true);
    d.text((c.x + (c.w - bw) / 2.0).round(), c.cy(), crate::chrome::TERM_GLYPH, BODY, true, mix(tint, 0xffffff, 0.55));
}

/// The sidebar's tint: the window's background a little toward its cards.
pub fn panel(l: &crate::desk::Look) -> u32 {
    mix(l.bg, l.card, 0.7)
}

/// A row's mark at (cx, cy).
fn draw_mark(d: &mut Desk, m: &Mark, act: crate::chrome::Activity, hue: Option<u32>, cx: f32, cy: f32) {
    use crate::chrome::DotPart;
    let l = d.look;
    let r = d.u(5.0);
    match m {
        // As the tab bar's: what the tab is doing.
        Mark::Dot(c) | Mark::Ring(c) | Mark::Scratch(c) => {
            use crate::chrome::Shape;
            let c = &hue.unwrap_or(*c);
            let shape = match m {
                Mark::Ring(_) => Shape::Hollow,
                Mark::Scratch(_) => Shape::Scribble,
                _ => Shape::Dot,
            };
            for part in crate::chrome::dot_parts(act, shape, r, crate::chrome::clock(), d.u(1.0)) {
                match part {
                    DotPart::Disc { r, a } => d.fill_a(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, *c, a),
                    DotPart::Ring { r, w, a } => d.ring_a(cx, cy, r, w, *c, a),
                    DotPart::Zig { pts, w, a } => {
                        for s in pts.windows(2) {
                            d.segment_a([cx + s[0][0], cy + s[0][1]], [cx + s[1][0], cy + s[1][1]], w, *c, a);
                        }
                    }
                }
            }
        }
        Mark::Plus => {
            let (arm, t) = (d.u(6.0), d.u(2.0));
            d.fill(Rect::new(cx - arm, cy - t / 2.0, arm * 2.0, t), t / 2.0, l.accent);
            d.fill(Rect::new(cx - t / 2.0, cy - arm, t, arm * 2.0), t / 2.0, l.accent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_it_was_left_is_kept() {
        let dir = std::env::temp_dir().join(format!("crud-sidewidth-{}", std::process::id()));
        let f = dir.join("sidebar.json");
        assert_eq!(read_saved(&f), (DEFAULT, false));
        write_saved(&f, 333.4, true);
        assert_eq!(read_saved(&f), (333.0, true));
        write_saved(&f, 333.0, false);
        assert_eq!(read_saved(&f), (333.0, false));
        // Out of bounds (edited by hand): held at them; damaged: the default, hidden.
        std::fs::write(&f, r#"{"width": 9000}"#).unwrap();
        assert_eq!(read_saved(&f), (MAX, false));
        std::fs::write(&f, "nope").unwrap();
        assert_eq!(read_saved(&f), (DEFAULT, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tabs_dot_is_its_close_button_and_its_end_its_terminal() {
        use crate::desk::{Desk, Look, test_fonts};
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let cfg = Config::load_from(Path::new("/nonexistent/crud-code/config.json"));
        let tab = |title: &str, terminal: bool| TabInfo {
            title: title.into(),
            account: "personal".into(),
            work: false,
            scratch: false,
            cwd: "/tmp".into(),
            activity: crate::chrome::Activity::Working,
            session: String::new(),
            hue: Some(0x123456),
            terminal,
            remote: None,
        };
        let tabs = [tab("one", true), tab("two", false), tab("three", false)];
        let mut sb = Sidebar::new(280.0);
        let draw = |sb: &mut Sidebar, f: &mut _| {
            let mut d = Desk::new(f, look, 1.0);
            sb.draw(&mut d, Rect::new(0.0, 40.0, 280.0, 700.0), &cfg, &Running::default(), &tabs, &[], 1);
        };
        draw(&mut sb, &mut f);
        let hit = |sb: &Sidebar, a: Act| sb.hits.iter().find(|h| h.1 == a).map(|h| h.0);
        let row = hit(&sb, Act::Tab(0)).unwrap();
        // The dot (at the row's start) closes it; the button at its end opens its terminal.
        let x = hit(&sb, Act::Close(0)).unwrap();
        assert!(x.x < row.x + 30.0 && (x.cy() - row.cy()).abs() < 1.0, "{x:?} in {row:?}");
        let t = hit(&sb, Act::Terminal(0)).expect("lit: a terminal is open");
        assert!(t.r() > row.r() - 15.0, "{t:?} in {row:?}");
        // No terminal: its button is on the current tab, and under the pointer, only.
        assert!(hit(&sb, Act::Terminal(1)).is_some() && hit(&sb, Act::Terminal(2)).is_none());
        sb.hover = Some(Act::Tab(2));
        draw(&mut sb, &mut f);
        assert!(hit(&sb, Act::Terminal(2)).is_some());
        // The × and the button are found ahead of the row.
        let first = |sb: &Sidebar, (x, y): (f32, f32)| sb.hits.iter().find(|h| h.0.contains(x, y)).map(|h| h.1);
        assert_eq!(first(&sb, (x.x + x.w / 2.0, x.cy())), Some(Act::Close(0)));
        assert_eq!(first(&sb, (t.x + t.w / 2.0, t.cy())), Some(Act::Terminal(0)));
    }

    #[test]
    fn sessions_running_here_are_listed_once_and_last() {
        use crate::desk::{Desk, Look, test_fonts};
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let cfg = Config::load_from(Path::new("/nonexistent/crud-code/config.json"));
        let live = |session: &str, name: &str| crate::running::Live {
            account: 0,
            pid: 1,
            session: session.into(),
            name: name.into(),
            cwd: "/tmp".into(),
            kind: "interactive".into(),
            status: "idle".into(),
            started: 0,
        };
        let host = HostInfo {
            index: 0,
            name: "This computer's host".into(),
            note: String::new(),
            tabs: vec![HostTab {
                id: 7,
                title: "Teams".into(),
                sub: "personal · /tmp".into(),
                badge: String::new(),
                work: false,
                busy: false,
                session: String::new(),
                runs_as: "on-the-host".into(),
                pid: 0,
            }],
            away: false,
        };
        let mut run = Running::default();
        let mut sb = Sidebar::new(280.0);
        let mut draw = |sb: &mut Sidebar, run: &Running| {
            let mut d = Desk::new(&mut f, look, 1.0);
            sb.draw(&mut d, Rect::new(0.0, 40.0, 280.0, 700.0), &cfg, run, &[], std::slice::from_ref(&host), 0);
        };
        let hit = |sb: &Sidebar, a: Act| sb.hits.iter().find(|h| h.1 == a).map(|h| h.0);
        // A host tab's engine runs here: it's that tab, not a second row.
        run.live = vec![live("on-the-host", "teams-a6"), live("a-terminals", "in a terminal")];
        draw(&mut sb, &run);
        assert!(hit(&sb, Act::Here(crate::running::key("on-the-host"))).is_none());
        let other = hit(&sb, Act::Here(crate::running::key("a-terminals"))).expect("one outside Crud-Code");
        assert!(other.y > hit(&sb, Act::HostTab(0, 7)).unwrap().y, "after the hosts");
        // Nothing else running: no section at all.
        run.live = vec![live("on-the-host", "teams-a6")];
        draw(&mut sb, &run);
        assert!(!sb.hits.iter().any(|h| matches!(h.1, Act::Here(_))));
    }

    #[test]
    fn the_keyboard_goes_through_its_rows() {
        let mut sb = Sidebar::new(DEFAULT);
        sb.rows = vec![(Act::Tab(0), 8.0, 46.0), (Act::Tab(1), 54.0, 46.0), (Act::New, 100.0, 46.0), (Act::Here(0), 176.0, 46.0)];
        sb.focus(1);
        let no = Mods::default();
        assert_eq!(sb.key(Key::Down, no), KeyOut::Stay);
        assert_eq!(sb.key(Key::Enter, no), KeyOut::Do(Act::New));
        assert_eq!(sb.key(Key::Down, no), KeyOut::Stay);
        assert_eq!(sb.key(Key::Down, no), KeyOut::Stay);
        assert_eq!(sb.key(Key::Enter, no), KeyOut::Do(Act::Here(0)), "held at the last");
        assert_eq!(sb.key(Key::Home, no), KeyOut::Stay);
        // Delete closes a tab; on anything else it does nothing.
        assert_eq!(sb.key(Key::Del, no), KeyOut::Do(Act::Close(0)));
        assert_eq!(sb.key(Key::End, no), KeyOut::Stay);
        assert_eq!(sb.key(Key::Del, no), KeyOut::Stay);
        // Shortcuts go on; Esc goes back to the conversation.
        assert_eq!(sb.key(Key::Tab, Mods { ctrl: true, ..no }), KeyOut::Pass);
        assert_eq!(sb.key(Key::Esc, no), KeyOut::Leave);
    }

    #[test]
    fn alt_and_the_arrows_move_the_tab_chosen() {
        let mut sb = Sidebar::new(DEFAULT);
        sb.rows = vec![(Act::Tab(0), 8.0, 46.0), (Act::Tab(1), 54.0, 46.0), (Act::Tab(2), 100.0, 46.0), (Act::New, 146.0, 46.0)];
        sb.focus(1);
        let alt = Mods { alt: true, ..Mods::default() };
        assert_eq!(sb.key(Key::Down, alt), KeyOut::Move(1, 2));
        assert_eq!(sb.sel, Some(Act::Tab(2)), "it stays chosen");
        assert_eq!(sb.key(Key::Down, alt), KeyOut::Stay, "the last stays last");
        assert_eq!(sb.key(Key::Up, alt), KeyOut::Move(2, 1));
        assert_eq!(sb.key(Key::Up, alt), KeyOut::Move(1, 0));
        assert_eq!(sb.key(Key::Up, alt), KeyOut::Stay);
        // Anything but a tab can't move; other Alt keys go on.
        sb.sel = Some(Act::New);
        assert_eq!(sb.key(Key::Up, alt), KeyOut::Pass);
        assert_eq!(sb.key(Key::Left, alt), KeyOut::Pass);
    }

    #[test]
    fn a_tab_dragged_is_lifted_out_of_the_list() {
        use crate::desk::{Desk, Look, test_fonts};
        let mut f = test_fonts();
        let look = Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let cfg = Config::load_from(Path::new("/nonexistent/crud-code/config.json"));
        let tab = |title: &str| TabInfo {
            title: title.into(),
            account: "personal".into(),
            work: false,
            scratch: false,
            cwd: "/tmp".into(),
            activity: crate::chrome::Activity::Still,
            session: String::new(),
            hue: None,
            terminal: false,
            remote: None,
        };
        let tabs = [tab("one"), tab("two"), tab("three")];
        let mut sb = Sidebar::new(280.0);
        let draw = |sb: &mut Sidebar, f: &mut _| {
            let mut d = Desk::new(f, look, 1.0);
            sb.draw(&mut d, Rect::new(0.0, 40.0, 280.0, 700.0), &cfg, &Running::default(), &tabs, &[], 0);
        };
        draw(&mut sb, &mut f);
        let hit = |sb: &Sidebar, a: Act| sb.hits.iter().find(|h| h.1 == a).map(|h| h.0);
        // The slots are the tabs' rows, in the window, in order.
        let slots = sb.tab_slots();
        assert_eq!(slots.len(), 3);
        for (i, s) in slots.iter().enumerate() {
            let r = hit(&sb, Act::Tab(i)).unwrap();
            assert!(r.y >= s.0 && r.b() <= s.1 && r.b() - r.y > (s.1 - s.0) - 3.0, "{r:?} in {s:?}");
        }
        assert!(slots.windows(2).all(|w| w[0].1 <= w[1].0));
        // Held between the others: its own row has nothing to click; theirs are where they were.
        sb.drag = Some((1, slots[1].0 + 10.0));
        draw(&mut sb, &mut f);
        assert!(hit(&sb, Act::Tab(1)).is_none() && hit(&sb, Act::Close(1)).is_none());
        assert!(hit(&sb, Act::Tab(0)).is_some() && hit(&sb, Act::Tab(2)).is_some());
        assert_eq!(sb.tab_slots(), slots);
    }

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
