//! Crud-Code's own folder browser: the launcher's "Browse…" (Ctrl+O). Modeled on CodeName's file
//! chooser and drawn desktop-style (desk.rs); no desktop dialog is ever called (no portal, KDE,
//! GTK or zenity).
//!
//! Places down the left (home, the folders your projects live in, the folders mapped to each
//! account), the folder's path along the top (each part a way back up), a filter (typing narrows
//! the list; a typed `/…` or `~/…` path is gone to with Enter), the folder's folders with a git
//! badge and their age, and at the bottom the account the folder opens on, Cancel and Open.
//! Keys: ↑↓ PgUp/PgDn Home/End, Enter (open the folder selected, else this one), → or a double
//! click (go in), ← or Backspace on an empty filter (go up), Esc (the filter cleared, else back to
//! the launcher), Ctrl+H (hidden folders). A folder is listed off the interface's thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use crate::config::{expand, home, tilde};
use crate::desk::{BODY, Btn, Desk, Rect, SMALL, TITLE, mix};
use crate::engine::Waker;
use crate::keys::{Key, Mods};
use crate::scroll::BarId;
use crate::ui::{Mouse, Pointer};

/// A place in the left column: its label, where it goes, and a dot if it's an account's folder
/// (true: a work account's).
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub dot: Option<bool>,
}

/// The account a folder would open on, for the footer: name, colour, why.
pub struct Opens {
    pub name: String,
    pub colour: u32,
    pub why: &'static str,
}

struct Entry {
    name: String,
    path: PathBuf,
    git: bool,
    /// Seconds since the epoch.
    modified: Option<u64>,
}

/// What a click on the last frame lands on.
#[derive(Clone, PartialEq, Debug)]
enum Hit {
    Place(usize),
    Crumb(PathBuf),
    Row(usize),
    Up,
    Hidden,
    Cancel,
    Open,
}

pub enum BrowseFx {
    None,
    Open(PathBuf),
    Close,
}

pub struct Browser {
    pub dir: PathBuf,
    entries: Vec<Entry>,
    error: Option<String>,
    loading: bool,
    generation: u64,
    tx: Sender<(u64, Result<Vec<Entry>, String>)>,
    rx: Receiver<(u64, Result<Vec<Entry>, String>)>,
    wake: Waker,
    places: Vec<Place>,
    /// Selected: an index into `shown()`.
    sel: Option<usize>,
    /// The list scrolled by this many pixels; `follow`: bring the selection into view.
    scroll: f32,
    follow: bool,
    row_h: f32,
    list_h: usize,
    filter: String,
    hidden: bool,
    /// After a listing: select this folder (the one just come up from).
    select_after: Option<PathBuf>,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
}

fn age(secs: u64) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let s = now.saturating_sub(secs);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h", s / 3600),
        86_400..31_536_000 => format!("{}d", s / 86_400),
        _ => format!("{}y", s / 31_536_000),
    }
}

/// A folder's name ("~" for home, "/" for the root).
fn name_of(p: &Path) -> String {
    if p == home() {
        return "~".into();
    }
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

impl Browser {
    pub fn new(dir: PathBuf, select: Option<PathBuf>, places: Vec<Place>, wake: Waker) -> Browser {
        let (tx, rx) = channel();
        let mut b = Browser {
            dir: dir.clone(),
            entries: Vec::new(),
            error: None,
            loading: false,
            generation: 0,
            tx,
            rx,
            wake,
            places,
            sel: None,
            scroll: 0.0,
            follow: true,
            row_h: 1.0,
            list_h: 10,
            filter: String::new(),
            hidden: false,
            select_after: select,
            hits: Vec::new(),
            hover: None,
        };
        b.go(dir);
        b
    }

    /// List `dir` (off this thread).
    pub fn go(&mut self, dir: PathBuf) {
        self.dir = dir.clone();
        self.entries.clear();
        self.error = None;
        self.sel = None;
        self.scroll = 0.0;
        self.filter.clear();
        self.loading = true;
        self.generation += 1;
        let (generation, tx, wake, hidden) = (self.generation, self.tx.clone(), self.wake.clone(), self.hidden);
        std::thread::spawn(move || {
            let listed = std::fs::read_dir(&dir).map_err(|e| e.to_string()).map(|rd| {
                let mut v: Vec<Entry> = rd
                    .filter_map(Result::ok)
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if !hidden && name.starts_with('.') {
                            return None;
                        }
                        let path = e.path();
                        // Links to folders count (metadata follows them).
                        let meta = std::fs::metadata(&path).ok()?;
                        if !meta.is_dir() {
                            return None;
                        }
                        let modified = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs());
                        Some(Entry { git: path.join(".git").exists(), name, path, modified })
                    })
                    .collect();
                v.sort_by_key(|e| e.name.to_lowercase());
                v
            });
            if tx.send((generation, listed)).is_ok() {
                wake();
            }
        });
    }

    fn up(&mut self) {
        if let Some(parent) = self.dir.parent().map(Path::to_path_buf) {
            self.select_after = Some(self.dir.clone());
            self.go(parent);
        }
    }

    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok((g, r)) = self.rx.try_recv() {
            if g != self.generation {
                continue;
            }
            self.loading = false;
            match r {
                Ok(v) => self.entries = v,
                Err(e) => self.error = Some(e),
            }
            let want = self.select_after.take();
            self.sel = match want {
                Some(w) => self.shown().iter().position(|&i| self.entries[i].path == w).or(Some(0)),
                None => Some(0),
            }
            .filter(|_| !self.entries.is_empty());
            self.keep_in_view();
            changed = true;
        }
        changed
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    /// A typed path rather than a filter.
    fn typed_path(&self) -> Option<PathBuf> {
        let f = self.filter.trim();
        (f.starts_with('/') || f.starts_with('~')).then(|| expand(f))
    }

    /// The entries the filter lets through.
    fn shown(&self) -> Vec<usize> {
        if self.typed_path().is_some() {
            return (0..self.entries.len()).collect();
        }
        let f = self.filter.to_lowercase();
        (0..self.entries.len()).filter(|&i| f.is_empty() || self.entries[i].name.to_lowercase().contains(&f)).collect()
    }

    /// What Open opens: the selected folder, else this one.
    pub fn target(&self) -> PathBuf {
        let shown = self.shown();
        self.sel.and_then(|s| shown.get(s)).map_or_else(|| self.dir.clone(), |&i| self.entries[i].path.clone())
    }

    fn step(&mut self, by: isize) {
        let n = self.shown().len();
        if n == 0 {
            self.sel = None;
            return;
        }
        let at = self.sel.map_or(if by < 0 { n as isize } else { -1 }, |s| s as isize);
        self.sel = Some((at + by).clamp(0, n as isize - 1) as usize);
        self.keep_in_view();
    }

    fn keep_in_view(&mut self) {
        self.follow = true;
    }

    fn enter_selected(&mut self) {
        let shown = self.shown();
        if let Some(&i) = self.sel.and_then(|s| shown.get(s)) {
            let p = self.entries[i].path.clone();
            self.go(p);
        }
    }

    pub fn key(&mut self, k: Key, m: Mods) -> BrowseFx {
        match k {
            Key::Up => self.step(-1),
            Key::Down => self.step(1),
            Key::PgUp => self.step(-(self.list_h.max(2) as isize - 1)),
            Key::PgDown => self.step(self.list_h.max(2) as isize - 1),
            Key::Home => self.step(-1_000_000),
            Key::End => self.step(1_000_000),
            Key::Right => self.enter_selected(),
            Key::Left => self.up(),
            Key::Enter => {
                if let Some(p) = self.typed_path() {
                    if p.is_dir() {
                        self.go(p);
                    } else {
                        self.error = Some(format!("{} isn't a folder", tilde(&p)));
                    }
                } else {
                    return BrowseFx::Open(self.target());
                }
            }
            Key::Backspace => {
                if self.filter.is_empty() {
                    self.up();
                } else {
                    if m.ctrl || m.alt {
                        self.filter.clear();
                    } else {
                        self.filter.pop();
                    }
                    self.refiltered();
                }
            }
            Key::Esc => {
                if self.filter.is_empty() {
                    return BrowseFx::Close;
                }
                self.filter.clear();
                self.refiltered();
            }
            Key::Char('h') if m.ctrl => self.toggle_hidden(),
            Key::Char('u') if m.ctrl => {
                self.filter.clear();
                self.refiltered();
            }
            _ => {}
        }
        BrowseFx::None
    }

    fn toggle_hidden(&mut self) {
        self.hidden = !self.hidden;
        let keep = self.target();
        self.select_after = Some(keep);
        let d = self.dir.clone();
        self.go(d);
    }

    fn refiltered(&mut self) {
        self.scroll = 0.0;
        self.sel = (!self.shown().is_empty()).then_some(0);
        self.error = None;
    }

    pub fn text(&mut self, t: &str) {
        let t: String = t.chars().filter(|c| !c.is_control()).collect();
        if !t.is_empty() {
            self.filter.push_str(&t);
            self.refiltered();
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1.clone())
    }

    /// The scrollbar dragged: this far down.
    pub fn scroll_to(&mut self, px: f32) {
        (self.scroll, self.follow) = (px, false);
    }

    /// The mouse at (x, y), window pixels.
    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> BrowseFx {
        match ev {
            Mouse::Wheel(n) => self.scroll -= n as f32 * self.row_h,
            Mouse::Hover | Mouse::Drag => self.hover = self.hit(x, y),
            Mouse::Press { clicks } => match self.hit(x, y) {
                Some(Hit::Place(i)) => {
                    if let Some(p) = self.places.get(i).map(|p| p.path.clone()) {
                        self.go(p);
                    }
                }
                Some(Hit::Crumb(p)) => {
                    // Coming up: the folder left is selected.
                    if self.dir.starts_with(&p) && self.dir != p {
                        self.select_after = self.dir.ancestors().find(|a| a.parent() == Some(p.as_path())).map(Path::to_path_buf);
                    }
                    self.go(p);
                }
                Some(Hit::Row(i)) => {
                    self.sel = Some(i);
                    if clicks >= 2 {
                        self.enter_selected();
                    }
                }
                Some(Hit::Up) => self.up(),
                Some(Hit::Hidden) => self.toggle_hidden(),
                Some(Hit::Cancel) => return BrowseFx::Close,
                Some(Hit::Open) => return BrowseFx::Open(self.target()),
                None => {}
            },
            _ => {}
        }
        BrowseFx::None
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        if self.hit(x, y).is_some() { Pointer::Hand } else { Pointer::Arrow }
    }

    /// A folder icon at (x, cy).
    fn folder_icon(d: &mut Desk, x: f32, cy: f32, c: u32) {
        let (w, h) = (d.u(16.0), d.u(12.0));
        let y = (cy - h / 2.0).round();
        d.fill(Rect::new(x, y - d.u(2.0), d.u(7.0), d.u(4.0)), d.u(1.5), c);
        d.fill(Rect::new(x, y, w, h), d.u(2.0), c);
    }

    /// Draw in `r`; `opens`: the account the target opens on.
    pub fn draw(&mut self, d: &mut Desk, r: Rect, opens: &Opens) {
        self.hits.clear();
        if r.w < d.u(360.0) || r.h < d.u(300.0) {
            return;
        }
        let l = d.look;
        let (x0, x1) = (r.x, r.r());
        let mut y = r.y;

        // Title; hidden folders at the right.
        let th = d.line_h(TITLE);
        d.text(x0, y + th / 2.0, "Open a folder", TITLE, true, l.fg);
        let sw = d.switch(x1, y + th / 2.0, if self.hidden { 1.0 } else { 0.0 }, true);
        let lx = d.text_right(sw.x - d.u(10.0), y + th / 2.0, "Hidden folders", BODY, false, l.dim);
        self.hits.push((Rect::new(lx, sw.y, sw.r() - lx, sw.h), Hit::Hidden));
        y += th + d.u(14.0);

        // Up, then the path: each part goes there.
        let bh = d.u(32.0);
        let up = Rect::new(x0, y, d.u(40.0), bh);
        let can_up = self.dir.parent().is_some();
        d.button(up, "↑", Btn::Normal, can_up && self.hover == Some(Hit::Up));
        if can_up {
            self.hits.push((up, Hit::Up));
        }
        let mut parts: Vec<(String, PathBuf)> = Vec::new();
        let mut p = self.dir.clone();
        loop {
            parts.push((name_of(&p), p.clone()));
            if p == home() {
                break;
            }
            match p.parent() {
                Some(q) => p = q.to_path_buf(),
                None => break,
            }
        }
        parts.reverse();
        let sep_w = d.width("  ›  ", BODY, false);
        let room = x1 - up.r() - d.u(16.0);
        let mut skip = 0;
        loop {
            let mut wsum = if skip > 0 { d.width("…", BODY, false) + sep_w } else { 0.0 };
            for (k, (n, _)) in parts.iter().enumerate().skip(skip) {
                wsum += d.width(n, BODY, k + 1 == parts.len()) + d.u(12.0) + sep_w;
            }
            if wsum <= room || skip + 1 >= parts.len() {
                break;
            }
            skip += 1;
        }
        let mut x = up.r() + d.u(10.0);
        let cy = up.cy();
        if skip > 0 {
            x += d.text(x, cy, "…", BODY, false, l.faint);
            x += d.text(x, cy, "  ›  ", BODY, false, l.faint);
        }
        for (k, (name, path)) in parts.iter().enumerate().skip(skip) {
            let last = k + 1 == parts.len();
            let nw = d.width(name, BODY, last);
            let cr = Rect::new(x, up.y, nw + d.u(12.0), bh);
            if !last && self.hover == Some(Hit::Crumb(path.clone())) {
                d.fill(cr, d.u(8.0), l.hover);
            }
            d.text(x + d.u(6.0), cy, name, BODY, last, if last { l.fg } else { l.accent });
            if !last {
                self.hits.push((cr, Hit::Crumb(path.clone())));
                x = cr.r();
                x += d.text(x, cy, "  ›  ", BODY, false, l.faint);
            }
        }
        y = up.b() + d.u(16.0);

        // The bottom: the account it opens on, Cancel, Open; under it the keys.
        let hint_h = d.u(34.0);
        let foot_h = d.u(40.0);
        let foot = Rect::new(x0, r.b() - hint_h - foot_h, r.w, foot_h);
        let body_b = foot.y - d.u(14.0);

        // Places | the folders.
        let pw = if r.w >= d.u(720.0) { d.u(230.0) } else { 0.0 };
        if pw > 0.0 {
            d.text(x0 + d.u(10.0), y + d.u(10.0), "Places", SMALL, true, l.faint);
            let mut py = y + d.u(24.0);
            let ph = d.u(36.0);
            for (i, pl) in self.places.iter().enumerate() {
                if py + ph > body_b {
                    break;
                }
                let pr = Rect::new(x0, py, pw - d.u(12.0), ph);
                let here = pl.path == self.dir;
                if here {
                    d.fill(pr, d.u(8.0), l.sel);
                } else if self.hover == Some(Hit::Place(i)) {
                    d.fill(pr, d.u(8.0), l.hover);
                }
                let ix = pr.x + d.u(12.0);
                match pl.dot {
                    Some(work) => d.fill(Rect::new(ix + d.u(3.0), pr.cy() - d.u(5.0), d.u(10.0), d.u(10.0)), d.u(5.0), if work { l.work } else { l.accent }),
                    None if pl.path == home() => {
                        d.text(ix, pr.cy(), "⌂", BIG_ICON, false, l.dim);
                    }
                    None => Self::folder_icon(d, ix, pr.cy(), mix(l.card, l.dim, 0.7)),
                }
                let label = d.fit_start(&pl.label, BODY, false, pr.w - d.u(48.0));
                d.text(ix + d.u(26.0), pr.cy(), &label, BODY, here, l.fg);
                self.hits.push((pr, Hit::Place(i)));
                py += ph + d.u(2.0);
            }
        }
        let lx0 = x0 + pw;
        // The filter.
        let fr = Rect::new(lx0, y, x1 - lx0, d.u(40.0));
        d.field(fr, &self.filter, "Type to filter, or a path: ~/… or /…", true, Some(self.filter.chars().count()));
        // The folders.
        let card = Rect::new(lx0, fr.b() + d.u(12.0), x1 - lx0, (body_b - fr.b() - d.u(12.0)).max(d.u(60.0)));
        d.card(card);
        let view = card.inset(d.u(1.0), d.u(1.0));
        let row_h = d.u(44.0);
        self.row_h = row_h;
        self.list_h = (view.h / row_h).max(1.0) as usize;
        let shown = self.shown();
        if let Some(s) = self.sel
            && s >= shown.len()
        {
            self.sel = shown.len().checked_sub(1);
        }
        let msg = if let Some(e) = &self.error {
            Some((e.clone(), l.err))
        } else if self.loading {
            Some(("Reading…".to_string(), l.dim))
        } else if let Some(p) = self.typed_path() {
            Some((format!("Enter goes to {}", tilde(&p)), l.dim))
        } else if shown.is_empty() {
            Some((if self.filter.is_empty() { "No folders in here. Open takes this one." } else { "Nothing matches." }.to_string(), l.dim))
        } else {
            None
        };
        let lead = if msg.is_some() { row_h } else { 0.0 };
        if let Some((m, c)) = &msg {
            d.text(view.x + d.u(18.0), view.y + row_h / 2.0, m, BODY, false, *c);
        }
        let total = shown.len() as f32 * row_h + lead;
        if self.follow {
            if let Some(s) = self.sel {
                let top = lead + s as f32 * row_h;
                if top < self.scroll {
                    self.scroll = top;
                } else if top + row_h > self.scroll + view.h {
                    self.scroll = top + row_h - view.h;
                }
            }
            self.follow = false;
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        if !self.loading {
            d.clip(Some(view));
            let first = (((self.scroll - lead) / row_h).floor().max(0.0)) as usize;
            let count = (view.h / row_h).ceil() as usize + 1;
            let rad = d.u(11.0);
            let age_w = d.width("000d", SMALL, false);
            for (row, &i) in shown.iter().enumerate().skip(first).take(count) {
                let e = &self.entries[i];
                let ry = view.y + lead + row as f32 * row_h - self.scroll;
                let rr = Rect::new(view.x, ry, view.w, row_h);
                let lit = self.sel == Some(row);
                if lit {
                    let (top, bot) = (row == 0 && lead == 0.0, row + 1 == shown.len());
                    d.fill(rr, if top || bot { rad } else { 0.0 }, l.sel);
                    if top && !bot {
                        d.fill(Rect::new(rr.x, rr.cy(), rr.w, rr.h / 2.0), 0.0, l.sel);
                    }
                    if bot && !top {
                        d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h / 2.0), 0.0, l.sel);
                    }
                } else if row + 1 < shown.len() && self.sel != Some(row + 1) {
                    d.row_line(rr.x + d.u(48.0), rr.r(), rr.b() - d.u(1.0));
                }
                let ix = rr.x + d.u(18.0);
                Self::folder_icon(d, ix, rr.cy(), if lit { l.accent } else { mix(l.card, l.accent, 0.55) });
                let right = rr.r() - d.u(18.0);
                if let Some(t) = e.modified {
                    let a = age(t);
                    d.text_right(right, rr.cy(), &a, SMALL, false, l.faint);
                }
                let mut nx_end = right - age_w - d.u(14.0);
                if e.git {
                    let gw = d.width("git", SMALL, true) + d.u(14.0);
                    let gr = Rect::new(nx_end - gw, rr.cy() - d.u(10.0), gw, d.u(20.0));
                    d.fill(gr, d.u(10.0), mix(l.card, l.accent, 0.18));
                    d.text(gr.x + d.u(7.0), gr.cy(), "git", SMALL, true, l.accent);
                    nx_end = gr.x - d.u(10.0);
                }
                let tx = ix + d.u(30.0);
                let name = d.fit(&e.name, BODY, e.git, nx_end - tx);
                d.text(tx, rr.cy(), &name, BODY, e.git, l.fg);
                self.hits.push((rr.and(&view), Hit::Row(row)));
            }
            d.clip(None);
            d.scrollbar(BarId::Page, view, total, view.h, self.scroll);
        }

        // Opens on …, Cancel, Open.
        let target_name = name_of(&self.target());
        let open_label = format!("Open {}", d.fit(&target_name, BODY, true, d.u(220.0)));
        let ow = d.button_w(&open_label);
        let orr = Rect::new(x1 - ow, foot.y, ow, foot.h);
        d.button(orr, &open_label, Btn::Filled(opens.colour), self.hover == Some(Hit::Open));
        self.hits.push((orr, Hit::Open));
        let cw = d.button_w("Cancel");
        let cr = Rect::new(orr.x - d.u(10.0) - cw, foot.y, cw, foot.h);
        d.button(cr, "Cancel", Btn::Normal, self.hover == Some(Hit::Cancel));
        self.hits.push((cr, Hit::Cancel));
        let cy = foot.cy();
        let mut x = x0 + d.text(x0, cy, "Opens on", BODY, false, l.dim) + d.u(10.0);
        let chip = d.chip(x, cy, Some(opens.colour), &opens.name, true, opens.colour);
        x = chip.r() + d.u(10.0);
        let why = format!("{} · Tab switches", opens.why);
        if x + d.width(&why, SMALL, false) < cr.x - d.u(10.0) {
            d.text(x, cy, &why, SMALL, false, l.faint);
        }
        let hy = r.b() - hint_h / 2.0;
        d.key_hints(x0, hy, &[("Enter", "open"), ("→", "go in"), ("←", "up"), ("Esc", "back"), ("Ctrl+H", "hidden folders")], x1);
    }
}

/// The home icon's size.
const BIG_ICON: f32 = 12.5;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_goes_in_and_comes_back_up_to_where_it_was() {
        let root = std::env::temp_dir().join(format!("crud-br-{}", std::process::id()));
        for d in ["alpha/inner", "beta/.git", "gamma", ".hidden"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("file.txt"), "x").unwrap();
        let mut b = Browser::new(root.clone(), None, Vec::new(), std::sync::Arc::new(|| {}));
        let settle = |b: &mut Browser| {
            for _ in 0..200 {
                b.pump();
                if !b.loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("never listed");
        };
        settle(&mut b);
        let names: Vec<&str> = b.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta", "gamma"]);
        assert!(b.entries[1].git && !b.entries[0].git);
        // Filter, then go in.
        b.text("alp");
        assert_eq!(b.target(), root.join("alpha"));
        b.key(Key::Right, Mods::default());
        settle(&mut b);
        assert_eq!(b.dir, root.join("alpha"));
        // Up again: alpha is selected, and Enter opens it.
        b.key(Key::Backspace, Mods::default());
        settle(&mut b);
        assert_eq!(b.target(), root.join("alpha"));
        assert!(matches!(b.key(Key::Enter, Mods::default()), BrowseFx::Open(p) if p == root.join("alpha")));
        // Hidden folders on demand.
        b.key(Key::Char('h'), Mods { ctrl: true, ..Mods::default() });
        settle(&mut b);
        assert!(b.entries.iter().any(|e| e.name == ".hidden"));
        // A typed path goes there.
        b.text(&format!("{}/gamma", root.display()));
        b.key(Key::Enter, Mods::default());
        settle(&mut b);
        assert_eq!(b.dir, root.join("gamma"));
        assert!(matches!(b.key(Key::Esc, Mods::default()), BrowseFx::Close));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
