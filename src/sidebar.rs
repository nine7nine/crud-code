//! The sidebar: every session, to switch between them. Hidden until the ☰ button left of the
//! tabs (or Ctrl+Shift+B) opens it; closed, it takes no room at all. Pills at its top pick what
//! it lists:
//! - Tabs: Crud-Code's own; a click goes to one. "New session…" opens the Sessions page.
//! - Devices: this computer's Claude sessions outside Crud-Code (`claude agents`, asked again
//!   each time Devices is shown; a click opens a copy in a new tab), then other devices'.
//! - Cloud: your cloud sessions, then "Claude Code on the web" (claude.ai/code in the browser).
//!
//! Other devices' and the cloud's sessions come from the lookup the Sessions page uses too
//! (running.rs), started by a click on "Find…"; a click on one starts a message to it.

use std::path::PathBuf;

use crate::config::{Config, tilde};
use crate::desk::{BODY, Desk, Rect, SMALL, mix};
use crate::running::Running;

/// Its width's limits, in points.
const MIN: f32 = 180.0;
const MAX: f32 = 600.0;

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

/// What the sidebar lists (its pills).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Tabs,
    Devices,
    Cloud,
}

/// What a click on a row does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    /// A pill: list this.
    Show(Group),
    /// Go to this tab.
    Tab(usize),
    /// The Sessions page.
    New,
    /// A session running on this computer (an index into `Running::live`): a copy in a new tab.
    Here(usize),
    /// A session on another device or in the cloud (an index into `Running::remote`): a message.
    Other(usize),
    /// Look up the other devices' and the cloud's sessions.
    Find,
    /// claude.ai/code in the browser.
    Web,
}

enum Mark {
    Dot(u32),
    Ring(u32),
    Plus,
    Globe,
}

enum Entry {
    Title(String),
    Row { act: Act, mark: Mark, name: String, sub: String, badge: String, hot: bool, current: bool, path: bool },
    Note(String),
}

pub struct Sidebar {
    pub open: bool,
    /// What it lists.
    pub group: Group,
    /// Its width, in points (dragging its edge changes it; Settings keeps one).
    pub width_pt: f32,
    pub hover: Option<Act>,
    scroll: f32,
    /// One wheel line, in pixels (a row's height, as last drawn).
    step: f32,
    hits: Vec<(Rect, Act)>,
}

impl Sidebar {
    /// Closed, `width_pt` wide.
    pub fn new(width_pt: f32) -> Sidebar {
        Sidebar { open: false, group: Group::Tabs, width_pt, hover: None, scroll: 0.0, step: 0.0, hits: Vec::new() }
    }

    /// Its width in pixels in a window `window_w` wide (0 when closed): never more than 60% of it.
    pub fn width(&self, scale: f32, window_w: f32) -> f32 {
        if self.open { (self.width_pt.clamp(MIN, MAX) * scale).min(window_w * 0.6).round() } else { 0.0 }
    }

    /// List `g` (from the top).
    pub fn show(&mut self, g: Group) {
        if self.group != g {
            self.group = g;
            self.scroll = 0.0;
        }
    }

    /// Its edge dragged to window pixel `x`.
    pub fn drag_to(&mut self, x: f32, scale: f32) {
        self.width_pt = (x / scale.max(0.1)).clamp(MIN, MAX).round();
    }

    /// The row at (x, y), window pixels.
    pub fn at(&self, x: f32, y: f32) -> Option<Act> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// The wheel turned `lines` (positive: up).
    pub fn wheel(&mut self, lines: i32) {
        self.scroll = (self.scroll - lines as f32 * self.step.max(1.0)).max(0.0);
    }

    /// Draw in `area` (the window's left edge, below the title bar). `corner`: the window's own
    /// corner radius (its bottom-left corner is the sidebar's).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, d: &mut Desk, area: Rect, corner: f32, cfg: &Config, run: &Running, tabs: &[TabInfo], current: usize, host: Option<&str>) {
        self.hits.clear();
        let l = d.look;
        let panel = mix(l.bg, l.card, 0.7);
        // Square but for the window's own corner, bottom left.
        d.fill(area, corner, panel);
        d.fill(Rect::new(area.x, area.y, area.w, (area.h - corner).max(0.0)), 0.0, panel);
        d.fill(Rect::new(area.x + corner, area.y, (area.w - corner).max(0.0), area.h), 0.0, panel);
        let line = d.u(1.0).round().max(1.0);
        d.fill(Rect::new(area.r() - line, area.y, line, area.h), 0.0, l.sep);

        let (pad, row_h, title_h, note_h) = (d.u(8.0), d.u(46.0), d.u(30.0), d.u(20.0));
        self.step = row_h;
        // The pills: what it lists. They stay put; the list scrolls under them.
        let bar = Rect::new(area.x + pad, area.y + pad, area.w - line - 2.0 * pad, d.u(30.0));
        d.frame(bar, bar.h / 2.0, l.field, l.field_line);
        let seg = bar.w / 3.0;
        for (k, (label, g)) in [("Tabs", Group::Tabs), ("Devices", Group::Devices), ("Cloud", Group::Cloud)].into_iter().enumerate() {
            let r = Rect::new(bar.x + k as f32 * seg, bar.y, seg, bar.h);
            let inner = r.inset(d.u(3.0), d.u(3.0));
            let on = self.group == g;
            if on {
                d.fill(inner, inner.h / 2.0, l.sel);
            } else if self.hover == Some(Act::Show(g)) {
                d.fill(inner, inner.h / 2.0, l.hover);
            }
            let label = d.fit(label, BODY, on, inner.w - d.u(8.0));
            let tw = d.width(&label, BODY, on);
            d.text(r.x + (r.w - tw) / 2.0, r.cy(), &label, BODY, on, if on { l.fg } else { l.dim });
            self.hits.push((r, Act::Show(g)));
        }
        let top = bar.b() + d.u(6.0);
        let entries = self.entries(d, cfg, run, tabs, current, host);
        let view = Rect::new(area.x, top, area.w - line, (area.b() - top).max(0.0));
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
                        d.text(x0 + d.u(8.0), y + note_h / 2.0, t, SMALL, false, l.faint);
                    }
                    Entry::Row { act, mark, name, sub, badge, hot, current, path } => {
                        let rr = Rect::new(x0, y + d.u(1.0), x1 - x0, row_h - d.u(2.0));
                        if *current {
                            d.fill(rr, d.u(8.0), l.sel);
                        } else if self.hover == Some(*act) {
                            d.fill(rr, d.u(8.0), l.hover);
                        }
                        let (cx, cy) = (rr.x + d.u(15.0), rr.cy());
                        let bg = if *current { l.sel } else if self.hover == Some(*act) { l.hover } else { panel };
                        draw_mark(d, mark, cx, cy, bg);
                        let tx = rr.x + d.u(30.0);
                        let right = rr.r() - d.u(10.0);
                        let bx = if badge.is_empty() { right } else { d.text_right(right, cy - d.u(8.0), badge, SMALL, *hot, if *hot { l.accent } else { l.faint }) };
                        let name = d.fit(name, BODY, *current, bx - tx - d.u(8.0));
                        d.text(tx, cy - d.u(8.0), &name, BODY, *current, l.fg);
                        // A folder keeps its end; anything else, its start.
                        let sub = if *path { d.fit_start(sub, SMALL, false, right - tx) } else { d.fit(sub, SMALL, false, right - tx) };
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

    /// The list, top to bottom.
    fn entries(&self, d: &mut Desk, cfg: &Config, run: &Running, tabs: &[TabInfo], current: usize, host: Option<&str>) -> Vec<Entry> {
        let l = d.look;
        let colour = |work: bool| if work { l.work } else { l.accent };
        let status = |s: &str| match s {
            "busy" => "working".to_string(),
            "idle" | "" => String::new(),
            o => o.to_string(),
        };
        let mut v = Vec::new();
        let looking = run.remote_loading();
        // The other devices' sessions, or the cloud's: what the lookup found, or its Find row.
        let found = |v: &mut Vec<Entry>, d: &mut Desk, cloud: bool| {
            let mut n = 0;
            if run.remote_looked {
                for (i, r) in run.remote.iter().enumerate().filter(|(_, r)| r.cloud == cloud) {
                    n += 1;
                    let work = cfg.accounts.get(r.account).is_some_and(|a| a.is_work());
                    let sub = format!("{} · {} account", if cloud { "Cloud" } else { "Remote Control" }, cfg.accounts.get(r.account).map_or("?", |a| a.name.as_str()));
                    v.push(Entry::Row { act: Act::Other(i), mark: Mark::Ring(colour(work)), name: if r.name.is_empty() { r.reference.clone() } else { r.name.clone() }, sub, badge: status(&r.status), hot: false, current: false, path: false });
                }
            }
            if !run.remote_looked || looking {
                let name = if looking { format!("Looking on {}…", crate::running::accounts(cfg, &run.remote_pending)) } else if cloud { "Find cloud sessions".into() } else { "Find sessions".into() };
                v.push(Entry::Row { act: Act::Find, mark: Mark::Plus, name, sub: "Turns Remote Control on for a moment".into(), badge: String::new(), hot: false, current: false, path: false });
            } else if n == 0 {
                let on = crate::running::accounts(cfg, &run.remote_ok);
                v.push(Entry::Note(if cloud { format!("None on {on}.") } else { format!("None found on {on}.") }));
            }
            // Why an account couldn't look, in a few lines.
            let w = self.width_pt.clamp(MIN, MAX) - 30.0;
            for (i, e) in &run.remote_errors {
                let msg = format!("{}: {e}", cfg.accounts.get(*i).map_or("?", |a| a.name.as_str()));
                for line in d.wrap(&msg, SMALL, false, d.u(w)).into_iter().take(3) {
                    v.push(Entry::Note(line));
                }
            }
        };
        match self.group {
            Group::Tabs => {
                for (i, t) in tabs.iter().enumerate() {
                    let c = colour(t.work);
                    let sub = if t.scratch { format!("{} · scratch chat", t.account) } else { format!("{} · {}", t.account, tilde(&t.cwd)) };
                    v.push(Entry::Row { act: Act::Tab(i), mark: if t.scratch { Mark::Ring(c) } else { Mark::Dot(c) }, name: t.title.clone(), sub, badge: t.state.into(), hot: t.state == "needs you", current: i == current, path: !t.scratch });
                }
                v.push(Entry::Row { act: Act::New, mark: Mark::Plus, name: "New session…".into(), sub: "A folder, or a scratch chat".into(), badge: String::new(), hot: false, current: false, path: false });
            }
            Group::Devices => {
                v.push(Entry::Title(match host {
                    Some(h) => format!("This computer · {h}"),
                    None => "This computer".into(),
                }));
                let mut here = 0;
                for (i, s) in run.live.iter().enumerate() {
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
                    v.push(Entry::Row { act: Act::Here(i), mark: Mark::Ring(colour(work)), name, sub, badge: status(&s.status), hot: false, current: false, path: true });
                }
                if here == 0 {
                    v.push(Entry::Note(if run.live_loading() { "Looking…" } else { "Nothing else is running here." }.into()));
                }
                v.push(Entry::Title("Other devices".into()));
                found(&mut v, d, false);
            }
            Group::Cloud => {
                v.push(Entry::Title("Cloud sessions".into()));
                found(&mut v, d, true);
                v.push(Entry::Title("On the web".into()));
                v.push(Entry::Row { act: Act::Web, mark: Mark::Globe, name: "Claude Code on the web".into(), sub: "claude.ai/code, in your browser".into(), badge: String::new(), hot: false, current: false, path: false });
            }
        }
        v
    }
}

/// A row's mark at (cx, cy), on `bg`.
fn draw_mark(d: &mut Desk, m: &Mark, cx: f32, cy: f32, bg: u32) {
    let l = d.look;
    let r = d.u(5.0);
    match m {
        Mark::Dot(c) => d.fill(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, *c),
        Mark::Ring(c) => {
            d.fill(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, *c);
            let i = r - d.u(2.0);
            d.fill(Rect::new(cx - i, cy - i, i * 2.0, i * 2.0), i, bg);
        }
        Mark::Plus => {
            let (arm, t) = (d.u(6.0), d.u(2.0));
            d.fill(Rect::new(cx - arm, cy - t / 2.0, arm * 2.0, t), t / 2.0, l.accent);
            d.fill(Rect::new(cx - t / 2.0, cy - arm, t, arm * 2.0), t / 2.0, l.accent);
        }
        Mark::Globe => {
            let (r, t) = (d.u(7.0), d.u(1.5));
            d.fill(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, l.accent);
            let i = r - t;
            d.fill(Rect::new(cx - i, cy - i, i * 2.0, i * 2.0), i, bg);
            d.fill(Rect::new(cx - r, cy - t / 2.0, r * 2.0, t), 0.0, l.accent);
            d.fill(Rect::new(cx - t / 2.0, cy - r, t, r * 2.0), 0.0, l.accent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_width_is_dragged_within_limits_and_never_takes_the_window() {
        let mut sb = Sidebar::new(280.0);
        assert_eq!(sb.width(2.0, 2000.0), 0.0);
        sb.open = true;
        assert_eq!(sb.width(2.0, 2000.0), 560.0);
        // Dragged to x = 700 px at 2×: 350 points; past the limits, held at them.
        sb.drag_to(700.0, 2.0);
        assert_eq!(sb.width_pt, 350.0);
        sb.drag_to(50.0, 1.0);
        assert_eq!(sb.width_pt, MIN);
        sb.drag_to(5000.0, 1.0);
        assert_eq!(sb.width_pt, MAX);
        // A narrow window keeps 40% for the conversation.
        assert_eq!(sb.width(1.0, 800.0), 480.0);
    }
}
