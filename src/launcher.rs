//! The new-tab launcher: pick a folder and an account, fast. Opened by the + button and Ctrl+T,
//! and shown at startup when Crud-Code is launched from the desktop (no folder given).
//!
//! Folders come from Crud-Code's own recents, each account's prompt history (`history.jsonl`'s
//! `project`) and the folder mappings in config.json; typing filters them, a path (`/…`, `~/…`)
//! lists that directory, Ctrl+O opens the desktop's folder picker. The account follows the folder
//! mapping (then the account last used there) until Tab picks one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Instant, SystemTime};

use serde_json::{Value, json};

use crate::config::{self, Account, Config, tilde};
use crate::desk::{BODY, Btn, Desk, Rect, SMALL, TITLE};
use crate::engine::Waker;
use crate::keys::{Key, Mods};
use crate::ui::{Mouse, Pointer};

const RECENT_MAX: usize = 100;

fn state_dir() -> PathBuf {
    config::state_dir()
}

fn recent_path() -> PathBuf {
    state_dir().join("recent.json")
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Crud-Code's recents: [{path, account, at}], newest first.
fn read_recent() -> Vec<(PathBuf, String, i64)> {
    let Ok(t) = std::fs::read_to_string(recent_path()) else { return Vec::new() };
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&t) else { return Vec::new() };
    a.iter()
        .filter_map(|e| Some((PathBuf::from(e.get("path")?.as_str()?), e.get("account")?.as_str()?.to_string(), e.get("at").and_then(Value::as_i64).unwrap_or(0))))
        .collect()
}

/// Note that a tab opened `cwd` on `account` (recent folders).
pub fn remember(account: &str, cwd: &Path) {
    // Scratch chats leave no trace, and that includes the recents.
    if crate::scratch::is_scratch(cwd) {
        return;
    }
    let mut v = read_recent();
    v.retain(|(p, _, _)| p != cwd);
    v.insert(0, (cwd.to_path_buf(), account.to_string(), now_ms()));
    v.truncate(RECENT_MAX);
    let out: Vec<Value> = v.iter().map(|(p, a, at)| json!({"path": p.to_string_lossy(), "account": a, "at": at})).collect();
    let path = recent_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&Value::Array(out)).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[derive(Clone, Debug)]
struct Entry {
    path: PathBuf,
    /// The account last used here (recents, or whose history it came from).
    last: Option<String>,
    /// Last used, ms since the epoch (0: only from the folder mappings).
    at: i64,
    /// A kept scratch chat's name (shown instead of its folder's).
    name: Option<String>,
}

/// Everything worth offering, newest first (runs off the UI thread).
fn gather(cfg: &Config) -> Vec<Entry> {
    let mut by: HashMap<PathBuf, Entry> = HashMap::new();
    let add = |path: PathBuf, last: Option<String>, at: i64, by: &mut HashMap<PathBuf, Entry>| {
        let e = by.entry(path.clone()).or_insert(Entry { path, last: None, at: 0, name: None });
        if at >= e.at {
            e.at = at;
            if last.is_some() {
                e.last = last;
            }
        }
    };
    for a in &cfg.accounts {
        let Ok(text) = std::fs::read_to_string(a.dir().join("history.jsonl")) else { continue };
        // Only the newest line per project matters: walk backwards, skip what's seen.
        let mut seen: HashMap<String, ()> = HashMap::new();
        for line in text.lines().rev() {
            let Some(i) = line.find("\"project\":\"") else { continue };
            let rest = &line[i + 11..];
            let Some(j) = rest.find('"') else { continue };
            let raw = &rest[..j];
            if seen.contains_key(raw) || seen.len() > 400 {
                continue;
            }
            seen.insert(raw.to_string(), ());
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let Some(p) = v.get("project").and_then(Value::as_str) else { continue };
            let at = v.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
            add(PathBuf::from(p), Some(a.name.clone()), at, &mut by);
        }
    }
    // Crud-Code's own recents win ties (they know the account Crud-Code used).
    for (p, a, at) in read_recent() {
        add(p, Some(a), at + 1, &mut by);
    }
    for (f, _) in &cfg.folders {
        add(f.clone(), None, 0, &mut by);
    }
    let mut v: Vec<Entry> = by.into_values().filter(|e| e.path.is_dir() && e.path != config::home() && e.path != Path::new("/") && !crate::scratch::is_scratch(&e.path)).collect();
    // Kept scratch chats, by name, when they were kept.
    v.extend(crate::scratch::kept().into_iter().filter(|c| cfg.account(&c.account).is_some()).map(|c| Entry { path: c.folder, last: Some(c.account), at: c.at, name: Some(c.name) }));
    v.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.path.cmp(&b.path)));
    v
}

/// Subsequence match of `q` in `hay` (both lowercase): a score, higher is better.
fn fuzzy(q: &str, hay: &str, base: &str) -> Option<i64> {
    if q.is_empty() {
        return Some(0);
    }
    if base.starts_with(q) {
        return Some(3000 - base.len() as i64);
    }
    if base.contains(q) {
        return Some(2000 - base.len() as i64);
    }
    if hay.contains(q) {
        return Some(1000 - hay.len() as i64);
    }
    let mut it = hay.chars();
    let mut gaps = 0i64;
    for qc in q.chars() {
        let mut found = false;
        for hc in it.by_ref() {
            if hc == qc {
                found = true;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    Some(500 - gaps)
}

fn ago(ms: i64) -> String {
    if ms <= 0 {
        return "mapped".into();
    }
    let s = ((now_ms() - ms) / 1000).max(0);
    if s < 60 {
        "just now".into()
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else if s < 86_400 {
        format!("{}h ago", s / 3600)
    } else {
        format!("{}d ago", s / 86_400)
    }
}

#[derive(Default)]
pub struct LaunchFx {
    pub open: Option<(Account, PathBuf)>,
    /// A scratch chat, on this account.
    pub scratch: Option<Account>,
    pub close: bool,
}

/// A row in the list: a known folder or a directory under a typed path, or the scratch chat.
#[derive(Clone)]
struct Row {
    path: PathBuf,
    last: Option<String>,
    at: Option<i64>,
    /// "New scratch chat" (not kept unless /keep).
    scratch: bool,
    /// A kept scratch chat's name.
    name: Option<String>,
}

pub struct Launcher {
    cfg: Config,
    here: Option<(Account, PathBuf)>,
    closable: bool,
    wake: Waker,
    entries: Vec<Entry>,
    loading: Option<Receiver<Vec<Entry>>>,
    /// The folder browser (Ctrl+O, "browse…"), drawn instead of the list while open.
    browser: Option<crate::browser::Browser>,
    browse_pending: bool,
    query: String,
    rows: Vec<Row>,
    sel: usize,
    /// The list scrolled by this many pixels; `follow`: bring the selection into view (keys).
    scroll: f32,
    follow: bool,
    /// Tab picked an account: it overrides the folder's own.
    manual: Option<usize>,
    /// Last frame: where things are, for the mouse.
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    list_view: Rect,
    row_h: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Row(usize),
    Account(usize),
    Browse,
    Back,
}

impl Launcher {
    /// `here`: the current tab's account and folder (Enter right away reopens it). `closable`:
    /// there are tabs to go back to.
    pub fn new(cfg: &Config, here: Option<(Account, PathBuf)>, closable: bool, wake: Waker) -> Launcher {
        let (tx, rx) = channel();
        let c = cfg.clone();
        let w = wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(gather(&c));
            w();
        });
        let mut l = Launcher {
            cfg: cfg.clone(),
            here,
            closable,
            wake,
            entries: Vec::new(),
            loading: Some(rx),
            browser: None,
            browse_pending: false,
            query: String::new(),
            rows: Vec::new(),
            sel: 0,
            scroll: 0.0,
            follow: true,
            manual: None,
            hits: Vec::new(),
            hover: None,
            list_view: Rect::default(),
            row_h: 1.0,
        };
        l.refilter();
        l
    }

    /// Start with `account` chosen (as if picked with Tab), e.g. from the desktop entry's "New
    /// work tab".
    pub fn prefer(&mut self, account: &str) {
        self.manual = self.cfg.accounts.iter().position(|a| a.name == account);
    }

    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.loading
            && let Ok(v) = rx.try_recv()
        {
            self.entries = v;
            self.loading = None;
            self.refilter();
            if std::mem::take(&mut self.browse_pending) {
                self.start_browse();
            }
            changed = true;
        }
        if let Some(b) = &mut self.browser {
            changed |= b.pump();
        }
        changed
    }

    pub fn animating(&self) -> bool {
        false
    }

    /// The folder scan is done.
    pub fn settled(&self) -> bool {
        self.loading.is_none() && !self.browser.as_ref().is_some_and(|b| b.loading())
    }

    /// The folder a typed path names (`~/x`, `/x`), if the query is one.
    fn typed_path(&self) -> Option<(PathBuf, String)> {
        let q = self.query.trim();
        if !(q.starts_with('/') || q.starts_with('~')) {
            return None;
        }
        let full = config::expand(q);
        if q.ends_with('/') || full.is_dir() && q.ends_with('/') {
            return Some((full, String::new()));
        }
        let parent = full.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"));
        let base = full.file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
        Some((parent, base))
    }

    fn refilter(&mut self) {
        // (The scratch chat alone was lit only because the folders hadn't loaded yet.)
        let keep = self.rows.get(self.sel).filter(|r| !(r.scratch && self.rows.len() == 1)).map(|r| r.path.clone());
        self.rows.clear();
        if let Some((dir, base)) = self.typed_path() {
            // The folder itself first, then its subfolders matching what's typed after the slash.
            let full = config::expand(self.query.trim());
            if full.is_dir() {
                self.rows.push(Row { path: full.clone(), last: None, at: None, scratch: false, name: None });
            }
            if let Ok(rd) = std::fs::read_dir(&dir) {
                let lb = base.to_lowercase();
                let mut subs: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .map(|e| e.path())
                    .filter(|p| {
                        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                        (!n.starts_with('.') || lb.starts_with('.')) && n.starts_with(&lb)
                    })
                    .filter(|p| *p != full)
                    .collect();
                subs.sort();
                self.rows.extend(subs.into_iter().take(200).map(|path| Row { path, last: None, at: None, scratch: false, name: None }));
            }
        } else {
            let q = self.query.trim().to_lowercase();
            // A scratch chat is always on offer (and found by typing "scratch").
            if q.is_empty() || fuzzy(&q, "scratch chat", "scratch").is_some() {
                self.rows.push(Row { path: crate::scratch::dir(), last: None, at: None, scratch: true, name: None });
            }
            let mut scored: Vec<(i64, usize)> = Vec::new();
            // The current tab's folder leads when nothing's typed.
            let here = self.here.as_ref().map(|(_, p)| p.clone());
            for (i, e) in self.entries.iter().enumerate() {
                let (hay, base) = match &e.name {
                    Some(n) => (format!("scratch {n}").to_lowercase(), n.to_lowercase()),
                    None => (tilde(&e.path).to_lowercase(), e.path.file_name().map(|b| b.to_string_lossy().to_lowercase()).unwrap_or_default()),
                };
                if let Some(s) = fuzzy(&q, &hay, &base) {
                    scored.push((s, i));
                }
            }
            if q.is_empty() {
                scored.sort_by_key(|&(_, i)| (Some(&self.entries[i].path) != here.as_ref(), std::cmp::Reverse(self.entries[i].at)));
            } else {
                scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), std::cmp::Reverse(self.entries[i].at)));
            }
            if q.is_empty()
                && let Some(h) = &here
                && !self.entries.iter().any(|e| &e.path == h)
                && !crate::scratch::is_scratch(h)
            {
                self.rows.push(Row { path: h.clone(), last: self.here.as_ref().map(|(a, _)| a.name.clone()), at: None, scratch: false, name: None });
            }
            self.rows.extend(scored.into_iter().take(500).map(|(_, i)| {
                let e = &self.entries[i];
                Row { path: e.path.clone(), last: e.last.clone(), at: Some(e.at), scratch: false, name: e.name.clone() }
            }));
        }
        // Nothing typed: the first folder (the current tab's) is lit, not the scratch chat above it.
        let first = usize::from(self.query.is_empty() && self.rows.len() > 1 && self.rows[0].scratch);
        self.sel = keep.and_then(|k| self.rows.iter().position(|r| r.path == k)).filter(|_| self.query.is_empty()).unwrap_or(first);
        self.scroll = 0.0;
        self.follow = true;
    }

    /// Ctrl+N: a scratch chat, on the account picked with Tab, else the default one.
    fn scratch(&self) -> LaunchFx {
        let i = self.manual.unwrap_or_else(|| self.cfg.accounts.iter().position(|a| a.name == self.cfg.default_account).unwrap_or(0));
        LaunchFx { scratch: self.cfg.accounts.get(i).cloned(), ..LaunchFx::default() }
    }

    /// The account a row would open with: Tab's pick, else the folder mapping, else the account
    /// last used there, else the default.
    fn account_for_row(&self, r: &Row) -> usize {
        let pos = |name: &str| self.cfg.accounts.iter().position(|a| a.name == name).unwrap_or(0);
        if r.scratch {
            return self.manual.unwrap_or_else(|| pos(&self.cfg.default_account));
        }
        // A kept scratch chat is on its own account, whatever's picked.
        if r.name.is_some()
            && let Some(a) = &r.last
        {
            return pos(a);
        }
        self.account_and_why(&r.path, r.last.as_deref()).0
    }

    /// The account a folder would open with, and why (see `account_for_row`).
    fn account_and_why(&self, path: &Path, last: Option<&str>) -> (usize, &'static str) {
        let pos = |name: &str| self.cfg.accounts.iter().position(|a| a.name == name).unwrap_or(0);
        if let Some(m) = self.manual {
            return (m, "you picked");
        }
        if self.cfg.folders.iter().any(|(f, _)| path.starts_with(f)) {
            return (pos(&self.cfg.account_for(path).name), "from the folder mapping");
        }
        // Last used there (a known folder's own entry when the caller doesn't know).
        let known = self.entries.iter().find(|e| e.path == path).and_then(|e| e.last.clone());
        match last.map(String::from).or(known).filter(|n| self.cfg.account(n).is_some()) {
            Some(n) => (pos(&n), "last used here"),
            None => (pos(&self.cfg.default_account), "default account"),
        }
    }

    fn open_selected(&self) -> LaunchFx {
        let Some(r) = self.rows.get(self.sel) else { return LaunchFx::default() };
        let a = self.cfg.accounts[self.account_for_row(r)].clone();
        if r.scratch {
            return LaunchFx { scratch: Some(a), ..LaunchFx::default() };
        }
        LaunchFx { open: Some((a, r.path.clone())), ..LaunchFx::default() }
    }

    fn cycle_account(&mut self, back: bool) {
        let n = self.cfg.accounts.len();
        let cur = self.rows.get(self.sel).map(|r| self.account_for_row(r)).unwrap_or(0);
        self.manual = Some(if back { (cur + n - 1) % n } else { (cur + 1) % n });
    }

    fn colour(&self, i: usize, d: &Desk) -> u32 {
        if self.cfg.accounts.get(i).is_some_and(|a| a.is_work()) { d.look.work } else { d.look.accent }
    }

    /// Why the account Enter would use is that one, in words.
    fn why(&self) -> &'static str {
        match (self.manual, self.rows.get(self.sel)) {
            (_, Some(r)) if r.name.is_some() => "the chat's own account",
            (Some(_), _) => "you picked it",
            (None, Some(r)) if r.scratch => "the default account",
            (None, Some(r)) if self.cfg.folders.iter().any(|(f, _)| r.path.starts_with(f)) => "this folder is mapped to it",
            (None, Some(r)) if r.last.is_some() => "last used in this folder",
            _ => "the default account",
        }
    }

    /// Draw in `area` (the window below the title bar).
    pub fn draw(&mut self, d: &mut Desk, area: Rect, _now: Instant) {
        self.hits.clear();
        if area.w < d.u(200.0) || area.h < d.u(200.0) {
            return;
        }
        let l = d.look;
        if self.browser.is_some() {
            let target = self.browser.as_ref().map(|b| b.target()).unwrap_or_default();
            let (i, why) = self.account_and_why(&target, None);
            let opens = crate::browser::Opens { name: self.cfg.accounts[i].name.clone(), colour: self.colour(i, d), why };
            let m = margin(d, area);
            let inner = Rect::new(area.x + m, area.y + d.u(24.0), area.w - 2.0 * m, area.h - d.u(40.0));
            if let Some(b) = &mut self.browser {
                b.draw(d, inner, &opens);
            }
            return;
        }
        // The window's width, less a margin.
        let m = margin(d, area);
        let (x0, x1) = (area.x + m, area.r() - m);
        let w = x1 - x0;
        let mut y = area.y + d.u(26.0);

        // Header: the title and what to do; Browse (and Back) at the right.
        let th = d.line_h(TITLE);
        d.text(x0, y + th / 2.0, "Session", TITLE, true, l.fg);
        let sub_y = y + th + d.u(12.0);
        d.text(x0, sub_y, "Pick a folder to work in, or a scratch chat. The account follows the folder.", BODY, false, l.dim);
        let bh = d.u(36.0);
        let mut bx = x1;
        for (label, hit, kind) in [("Browse…", Hit::Browse, Btn::Normal), ("Back", Hit::Back, Btn::Flat)] {
            if hit == Hit::Back && !self.closable {
                continue;
            }
            let bw = d.button_w(label);
            let r = Rect::new(bx - bw, y + (th - bh) / 2.0 + d.u(4.0), bw, bh);
            d.button(r, label, kind, self.hover == Some(hit));
            self.hits.push((r, hit));
            bx = r.x - d.u(8.0);
        }
        y = sub_y + d.u(30.0);

        // The account: one chip each, the one Enter would use lit.
        let cur = self.rows.get(self.sel).map(|r| self.account_for_row(r)).unwrap_or(0);
        let cy = y + d.u(15.0);
        let mut x = x0 + d.text(x0, cy, "Opens on", BODY, false, l.dim) + d.u(12.0);
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            let c = self.colour(i, d);
            let r = d.chip(x, cy, Some(c), &a.name, i == cur, c);
            self.hits.push((r, Hit::Account(i)));
            x = r.r() + d.u(8.0);
        }
        let why = format!("{} · Tab switches", self.why());
        if x + d.width(&why, SMALL, false) + d.u(8.0) < x1 {
            d.text(x + d.u(6.0), cy, &why, SMALL, false, l.faint);
        }
        y += d.u(30.0) + d.u(18.0);

        // The filter.
        let fr = Rect::new(x0, y, w, d.u(42.0));
        d.field(fr, &self.query, "Type to filter, or a path: ~/… or /…", true, Some(self.query.chars().count()));
        y = fr.b() + d.u(18.0);

        // The list: a card of rows, scrolled inside.
        let hint_h = d.u(40.0);
        let card = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        d.card(card);
        let view = card.inset(d.u(1.0), d.u(1.0));
        self.list_view = view;
        let row_h = d.u(54.0);
        self.row_h = row_h;
        let total = self.rows.len() as f32 * row_h;
        if self.follow {
            let top = self.sel as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + view.h {
                self.scroll = top + row_h - view.h;
            }
            self.follow = false;
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        if self.rows.is_empty() {
            let msg = if self.loading.is_some() {
                "Reading your recent folders…"
            } else if self.query.is_empty() {
                "No recent folders yet. Type a path, or Browse."
            } else {
                "Nothing matches."
            };
            d.text(view.x + d.u(18.0), view.y + row_h / 2.0, msg, BODY, false, l.dim);
        }
        d.clip(Some(view));
        let first = (self.scroll / row_h).floor() as usize;
        let count = (view.h / row_h).ceil() as usize + 1;
        let rad = d.u(11.0);
        for k in first..(first + count).min(self.rows.len()) {
            let r = &self.rows[k];
            let ry = view.y + k as f32 * row_h - self.scroll;
            let rr = Rect::new(view.x, ry, view.w, row_h);
            let sel = k == self.sel;
            if sel {
                let (top, bot) = (k == 0, k + 1 == self.rows.len());
                d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h), if top || bot { rad } else { 0.0 }, l.sel);
                // Square the corners that aren't the card's.
                if top && !bot {
                    d.fill(Rect::new(rr.x, rr.y + rr.h / 2.0, rr.w, rr.h / 2.0), 0.0, l.sel);
                }
                if bot && !top {
                    d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h / 2.0), 0.0, l.sel);
                }
            }
            if k + 1 < self.rows.len() && k + 1 != self.sel && !sel {
                d.row_line(rr.x + d.u(46.0), rr.r(), rr.b() - d.u(1.0));
            }
            let ai = self.account_for_row(r);
            let c = self.colour(ai, d);
            let pad = d.u(18.0);
            if r.scratch {
                // An action, not a place: a plus where the folders have their dot.
                let (cx, cy, arm, t) = (rr.x + pad + d.u(5.0), rr.cy(), d.u(6.0), d.u(2.0));
                d.fill(Rect::new(cx - arm, cy - t / 2.0, arm * 2.0, t), t / 2.0, c);
                d.fill(Rect::new(cx - t / 2.0, cy - arm, t, arm * 2.0), t / 2.0, c);
            } else {
                d.fill(Rect::new(rr.x + pad, rr.cy() - d.u(5.0), d.u(10.0), d.u(10.0)), d.u(5.0), c);
            }
            let tx = rr.x + pad + d.u(28.0);
            // At the right: the account, and when.
            let when = r.at.map(ago).unwrap_or_default();
            let right = rr.r() - pad;
            let wx = if when.is_empty() { right } else { d.text_right(right, rr.cy(), &when, SMALL, false, l.faint) - d.u(14.0) };
            // The account's name only when its colour doesn't say which it is.
            let ax = if self.cfg.colour_shared(&self.cfg.accounts[ai]) { d.text_right(wx, rr.cy(), &self.cfg.accounts[ai].name, SMALL, true, c) } else { wx };
            let room = ax - tx - d.u(16.0);
            let name = if r.scratch {
                "New scratch chat".to_string()
            } else if let Some(n) = &r.name {
                n.clone()
            } else {
                r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
            };
            let name = d.fit(&name, BODY, true, room);
            d.text(tx, rr.cy() - d.u(9.0), &name, BODY, true, l.fg);
            let sub = if r.scratch {
                d.fit("Start a throwaway chat: closing its tab deletes it, unless you /keep it", SMALL, false, room)
            } else if r.name.is_some() {
                d.fit("Kept scratch chat", SMALL, false, room)
            } else {
                d.fit_start(&tilde(&r.path), SMALL, false, room)
            };
            let path = sub;
            d.text(tx, rr.cy() + d.u(10.0), &path, SMALL, false, if sel { l.fg } else { l.dim });
            self.hits.push((rr.and(&view), Hit::Row(k)));
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);

        // Keys, and where in the list.
        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let mut hints = vec![("Enter", "open"), ("Tab", "account"), ("↑ ↓", "move"), ("Ctrl+O", "browse"), ("Ctrl+N", "scratch")];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        d.key_hints(x0, hy, &hints, x1 - d.u(90.0));
        if !self.rows.is_empty() {
            d.text_right(x1, hy, &format!("{} of {}", self.sel + 1, self.rows.len()), SMALL, false, l.faint);
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    pub fn key(&mut self, k: Key, m: Mods) -> LaunchFx {
        if self.browser.is_some() {
            if k == Key::Tab {
                let target = self.browser.as_ref().map(|b| b.target()).unwrap_or_default();
                let n = self.cfg.accounts.len();
                let cur = self.account_and_why(&target, None).0;
                self.manual = Some(if m.shift { (cur + n - 1) % n } else { (cur + 1) % n });
                return LaunchFx::default();
            }
            let fx = self.browser.as_mut().map_or(crate::browser::BrowseFx::None, |b| b.key(k, m));
            return self.browse_fx(fx);
        }
        match k {
            Key::Enter => return self.open_selected(),
            Key::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refilter();
                } else if self.closable {
                    return LaunchFx { close: true, ..LaunchFx::default() };
                }
            }
            Key::Tab => self.cycle_account(m.shift),
            Key::Up => self.sel = self.sel.saturating_sub(1),
            Key::Down => self.sel = (self.sel + 1).min(self.rows.len().saturating_sub(1)),
            Key::PgUp => self.sel = self.sel.saturating_sub(self.page()),
            Key::PgDown => self.sel = (self.sel + self.page()).min(self.rows.len().saturating_sub(1)),
            Key::Home if m.ctrl => self.sel = 0,
            Key::End if m.ctrl => self.sel = self.rows.len().saturating_sub(1),
            Key::Right if self.typed_path().is_some() => self.complete(),
            Key::Backspace => {
                if m.ctrl || m.alt {
                    let t = self.query.trim_end_matches('/').len();
                    let cut = self.query[..t].rfind(['/', ' ']).map_or(0, |i| i + 1);
                    self.query.truncate(cut);
                } else {
                    self.query.pop();
                }
                self.refilter();
            }
            Key::Char('u') if m.ctrl => {
                self.query.clear();
                self.refilter();
            }
            Key::Char('w') if m.ctrl => {
                let t = self.query.trim_end_matches('/').len();
                let cut = self.query[..t].rfind(['/', ' ']).map_or(0, |i| i + 1);
                self.query.truncate(cut);
                self.refilter();
            }
            Key::Char('o') if m.ctrl => self.start_browse(),
            Key::Char('n') if m.ctrl => return self.scratch(),
            Key::Char('p') if m.ctrl => self.sel = self.sel.saturating_sub(1),
            Key::Char('n') if m.ctrl => self.sel = (self.sel + 1).min(self.rows.len().saturating_sub(1)),
            _ => {}
        }
        self.follow = true;
        LaunchFx::default()
    }

    /// Rows in a page of the list.
    fn page(&self) -> usize {
        ((self.list_view.h / self.row_h) as usize).saturating_sub(1).max(1)
    }

    /// → in a typed path: take the selected folder and keep going inside it.
    fn complete(&mut self) {
        if let Some(r) = self.rows.get(self.sel) {
            self.query = format!("{}/", tilde(&r.path));
            self.refilter();
        }
    }

    /// Open the browser once the recent folders are in (its places come from them).
    pub fn browse_when_loaded(&mut self) {
        self.browse_pending = true;
    }

    /// Open the folder browser: in the selected folder's parent, with it selected (else home).
    fn start_browse(&mut self) {
        let sel = self.rows.get(self.sel).map(|r| r.path.clone()).filter(|p| p.parent().is_some());
        let (dir, select) = match &sel {
            Some(p) => (p.parent().map(Path::to_path_buf).unwrap_or_else(config::home), Some(p.clone())),
            None => (config::home(), None),
        };
        let places = self.places();
        self.browser = Some(crate::browser::Browser::new(dir, select, places, self.wake.clone()));
    }

    /// The browser's places: home, the folders your projects live in (the parents of recent
    /// folders, most used first), each account's mapped folders, the root.
    fn places(&self) -> Vec<crate::browser::Place> {
        use crate::browser::Place;
        let home = config::home();
        let mut v = vec![Place { label: "Home".into(), path: home.clone(), dot: None }];
        let mut parents: HashMap<PathBuf, usize> = HashMap::new();
        for e in &self.entries {
            if let Some(p) = e.path.parent()
                && p != home
                && p != Path::new("/")
            {
                *parents.entry(p.to_path_buf()).or_default() += 1;
            }
        }
        let mut parents: Vec<(PathBuf, usize)> = parents.into_iter().filter(|(_, n)| *n >= 2).collect();
        parents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.extend(parents.into_iter().take(6).map(|(p, _)| Place { label: tilde(&p), path: p, dot: None }));
        for (f, a) in &self.cfg.folders {
            if f.is_dir() {
                let work = self.cfg.account(a).is_some_and(|x| x.is_work());
                v.push(Place { label: tilde(f), path: f.clone(), dot: Some(work) });
            }
        }
        v.push(Place { label: "/".into(), path: PathBuf::from("/"), dot: None });
        v
    }

    fn browse_fx(&mut self, fx: crate::browser::BrowseFx) -> LaunchFx {
        match fx {
            crate::browser::BrowseFx::None => LaunchFx::default(),
            crate::browser::BrowseFx::Close => {
                self.browser = None;
                LaunchFx::default()
            }
            crate::browser::BrowseFx::Open(p) => {
                let (i, _) = self.account_and_why(&p, None);
                LaunchFx { open: Some((self.cfg.accounts[i].clone(), p)), ..LaunchFx::default() }
            }
        }
    }

    pub fn text(&mut self, t: &str) {
        if let Some(b) = &mut self.browser {
            b.text(t);
            return;
        }
        let t: String = t.chars().filter(|c| !c.is_control()).collect();
        if t.is_empty() {
            return;
        }
        // "~" alone starts a path; so does "/".
        self.query.push_str(&t);
        self.refilter();
    }

    pub fn paste(&mut self, t: &str) {
        self.text(t.lines().next().unwrap_or("").trim());
    }

    /// The mouse at (x, y), window pixels.
    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> LaunchFx {
        if let Some(b) = &mut self.browser {
            let fx = b.mouse(ev, x, y);
            return self.browse_fx(fx);
        }
        match ev {
            Mouse::Wheel(n) => {
                self.scroll -= n as f32 * self.row_h;
                // The row under the mouse follows on the next move.
            }
            Mouse::Hover | Mouse::Drag => {
                let h = self.hit(x, y);
                if let Some(Hit::Row(i)) = h {
                    self.sel = i;
                }
                self.hover = h;
            }
            Mouse::Press { .. } => match self.hit(x, y) {
                Some(Hit::Account(i)) => self.manual = Some(i),
                Some(Hit::Browse) => self.start_browse(),
                Some(Hit::Back) => return LaunchFx { close: true, ..LaunchFx::default() },
                // One click opens: this is a launcher, not a file manager.
                Some(Hit::Row(i)) => {
                    self.sel = i;
                    return self.open_selected();
                }
                None => {}
            },
            _ => {}
        }
        LaunchFx::default()
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        if let Some(b) = &self.browser {
            return b.pointer(x, y);
        }
        if self.hit(x, y).is_some() { Pointer::Hand } else { Pointer::Arrow }
    }
}

/// The page's side margin: as the settings page's, less in a narrow window.
fn margin(d: &Desk, area: Rect) -> f32 {
    (if area.w < d.u(640.0) { d.u(16.0) } else { d.u(32.0) }).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_prefers_the_folder_name() {
        let a = fuzzy("crud", "~/github/crud-cli", "crud-cli").unwrap();
        let b = fuzzy("crud", "~/crud/other/thing", "thing").unwrap();
        let c = fuzzy("cdc", "~/github/crud-cli", "crud-cli").unwrap();
        assert!(a > b && b > c);
        assert!(fuzzy("zz", "~/github/crud-cli", "crud-cli").is_none());
    }
}
