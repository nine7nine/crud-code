//! crud-cli's own folder browser: the launcher's "browse…" (Ctrl+O). Modeled on CodeName's file
//! chooser and drawn in crud-cli's panels; no desktop dialog is ever called (no portal, KDE, GTK
//! or zenity).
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
use crate::engine::Waker;
use crate::grid::{BOLD, Grid, Panel, str_width};
use crate::keys::{Key, Mods};
use crate::ui::{COL_BRAND, COL_DIM, COL_ERR, COL_HINT, COL_OV_BORDER, COL_OV_ITEM, COL_OV_SELBG, COL_OV_TITLE, COL_SEP, Mouse, Pointer, clear, frame, outline, pill};

/// A place in the left column: its label, where it goes, its dot's colour (an account's folder).
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub dot: Option<u32>,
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
#[derive(Clone)]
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
    top: usize,
    list_h: usize,
    filter: String,
    hidden: bool,
    /// After a listing: select this folder (the one just come up from).
    select_after: Option<PathBuf>,
    hits: Vec<(i32, i32, i32, Hit)>,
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
            top: 0,
            list_h: 10,
            filter: String::new(),
            hidden: false,
            select_after: select,
            hits: Vec::new(),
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
        self.top = 0;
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
        let Some(s) = self.sel else { return };
        if s < self.top {
            self.top = s;
        } else if s >= self.top + self.list_h.max(1) {
            self.top = s + 1 - self.list_h.max(1);
        }
    }

    fn into_selected(&mut self) {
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
            Key::Right => self.into_selected(),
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
        self.top = 0;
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

    pub fn mouse(&mut self, ev: Mouse, row: i32, col: i32) -> BrowseFx {
        match ev {
            Mouse::Wheel(n) => {
                let max = self.shown().len().saturating_sub(self.list_h);
                self.top = (self.top as i64 - (n * 3) as i64).clamp(0, max as i64) as usize;
            }
            Mouse::Press { clicks } => {
                let hit = self.hits.iter().find(|(y, a, b, _)| *y == row && col >= *a && col < *b).map(|h| h.3.clone());
                match hit {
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
                            self.into_selected();
                        }
                    }
                    Some(Hit::Up) => self.up(),
                    Some(Hit::Hidden) => self.toggle_hidden(),
                    Some(Hit::Cancel) => return BrowseFx::Close,
                    Some(Hit::Open) => return BrowseFx::Open(self.target()),
                    None => {}
                }
            }
            _ => {}
        }
        BrowseFx::None
    }

    pub fn pointer(&self, row: i32, col: i32) -> Pointer {
        if self.hits.iter().any(|(y, a, b, _)| *y == row && col >= *a && col < *b) { Pointer::Hand } else { Pointer::Arrow }
    }

    /// Draw in rows `y0..y1`, columns `x0..x1`; `opens`: the account the target opens on.
    pub fn draw(&mut self, g: &mut Grid, y0: i32, y1: i32, x0: i32, x1: i32, opens: &Opens) {
        self.hits.clear();
        let w = x1 - x0;
        if y1 - y0 < 10 || w < 30 {
            return;
        }
        for y in y0..y1 {
            clear(g, y, x0, x1);
        }
        g.panel(frame(y0, x0, y1, x1, 0x1b2030, 0x3b4766));
        let (ix0, ix1) = (x0 + 2, x1 - 2);

        // Title, and the hidden-folders switch.
        let mut y = y0 + 1;
        g.set_fg(COL_OV_TITLE);
        g.set_styles(BOLD);
        g.put_str_yx(y, ix0, "Open a folder");
        g.set_styles(0);
        let hid = if self.hidden { "● hidden shown  ^h" } else { "○ hidden  ^h" };
        let hx = ix1 - str_width(hid);
        g.set_fg(if self.hidden { COL_OV_ITEM } else { COL_DIM });
        g.put_str_yx(y, hx, hid);
        self.hits.push((y, hx, ix1, Hit::Hidden));

        // The path: each part goes there.
        y += 1;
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
        let sep = " › ";
        let full: i32 = parts.iter().map(|(n, _)| str_width(n)).sum::<i32>() + (parts.len() as i32 - 1) * 3;
        let mut skip = 0;
        let mut width = full;
        while width > ix1 - ix0 - 4 && skip + 1 < parts.len() {
            width -= str_width(&parts[skip].0) + 3;
            skip += 1;
        }
        let mut x = ix0;
        if skip > 0 {
            g.set_fg(COL_DIM);
            x += g.put_str_yx(y, x, "…") + 0;
            x += g.put_str_yx(y, x, sep);
        }
        for (k, (name, path)) in parts.iter().enumerate().skip(skip) {
            let last = k + 1 == parts.len();
            g.set_fg(if last { 0xffffff } else { COL_BRAND });
            g.set_styles(if last { BOLD } else { 0 });
            let nw = g.put_str_yx(y, x, name);
            g.set_styles(0);
            if !last {
                self.hits.push((y, x, x + nw, Hit::Crumb(path.clone())));
            }
            x += nw;
            if !last {
                g.set_fg(COL_DIM);
                x += g.put_str_yx(y, x, sep);
            }
        }

        // Places | the list.
        let body0 = y + 2;
        let foot = y1 - 3;
        let pw = if w >= 70 { (w / 4).clamp(18, 30) } else { 0 };
        if pw > 0 {
            g.set_fg(COL_DIM);
            g.put_str_yx(body0, ix0, "places");
            let mut py = body0 + 1;
            for (i, pl) in self.places.iter().enumerate() {
                if py >= foot - 1 {
                    break;
                }
                let here = pl.path == self.dir;
                if here {
                    g.panel(pill(py, ix0 - 1, py + 1, ix0 + pw - 1, 0x2a3146));
                }
                g.set_fg(pl.dot.unwrap_or(if pl.path == home() { COL_BRAND } else { COL_DIM }));
                g.put_str_yx(py, ix0, if pl.dot.is_some() { "●" } else if pl.path == home() { "⌂" } else { "▸" });
                g.set_fg(if here { 0xffffff } else { COL_OV_ITEM });
                let lw = pw - 4;
                let label = if str_width(&pl.label) > lw { format!("…{}", tail(&pl.label, lw - 1)) } else { pl.label.clone() };
                g.put_str_yx(py, ix0 + 2, &label);
                self.hits.push((py, ix0 - 1, ix0 + pw - 1, Hit::Place(i)));
                py += 1;
            }
        }
        let lx0 = ix0 + pw + if pw > 0 { 1 } else { 0 };
        // The filter.
        g.panel(outline(body0 - 1, lx0, body0 + 1, ix1, 0x161a26, 0x343d55));
        g.set_fg(COL_BRAND);
        g.put_str_yx(body0, lx0 + 1, "›");
        if self.filter.is_empty() {
            g.set_fg(COL_DIM);
            g.put_str_yx(body0, lx0 + 3, "type to filter, or a path: ~/… /…");
        } else {
            g.set_fg(0xffffff);
            let fw = ix1 - lx0 - 14;
            g.put_str_yx(body0, lx0 + 3, tail(&self.filter, fw));
            g.set_bg(0xc8d3f5);
            g.put_str_yx(body0, lx0 + 3 + str_width(tail(&self.filter, fw)), " ");
            g.set_bg_default();
        }
        let up = "↑ up  ←";
        g.set_fg(if self.dir.parent().is_some() { COL_HINT } else { COL_SEP });
        let ux = ix1 - 1 - str_width(up);
        g.put_str_yx(body0, ux, up);
        if self.dir.parent().is_some() {
            self.hits.push((body0, ux, ix1 - 1, Hit::Up));
        }

        // The folders.
        let ly0 = body0 + 2;
        let ly1 = foot - 1;
        self.list_h = (ly1 - ly0).max(1) as usize;
        let shown = self.shown();
        if let Some(s) = self.sel {
            if s >= shown.len() {
                self.sel = shown.len().checked_sub(1);
            }
        }
        self.keep_in_view();
        if self.top + self.list_h > shown.len() {
            self.top = shown.len().saturating_sub(self.list_h);
        }
        let msg = if let Some(e) = &self.error {
            Some((e.clone(), COL_ERR))
        } else if self.loading {
            Some(("reading…".to_string(), COL_DIM))
        } else if let Some(p) = self.typed_path() {
            Some((format!("enter goes to {}", tilde(&p)), COL_HINT))
        } else if shown.is_empty() {
            Some((if self.filter.is_empty() { "no folders in here — Open takes this one" } else { "nothing matches" }.to_string(), COL_DIM))
        } else {
            None
        };
        let mut ry = ly0;
        if let Some((m, c)) = &msg {
            g.set_fg(*c);
            g.put_str_yx(ry, lx0 + 2, m);
            ry += 1;
        }
        if !self.loading {
            for (row, &i) in shown.iter().enumerate().skip(self.top) {
                if ry >= ly1 {
                    break;
                }
                let e = &self.entries[i];
                let lit = self.sel == Some(row);
                if lit {
                    g.panel(pill(ry, lx0, ry + 1, ix1, COL_OV_SELBG));
                }
                g.set_fg(if lit { 0xffffff } else { COL_BRAND });
                g.put_str_yx(ry, lx0 + 1, "▸");
                g.set_fg(if lit { 0xffffff } else { COL_OV_ITEM });
                g.set_styles(if e.git { BOLD } else { 0 });
                let right = 12;
                let nw = (ix1 - lx0 - 4 - right).max(4);
                let name = if str_width(&e.name) > nw { format!("{}…", head(&e.name, nw - 1)) } else { e.name.clone() };
                g.put_str_yx(ry, lx0 + 3, &name);
                g.set_styles(0);
                // Ages right-aligned in a fixed field, so the badges line up.
                let rx = ix1 - 1 - 4;
                if let Some(t) = e.modified {
                    let a = format!("{:>4}", age(t));
                    g.set_fg(if lit { 0xdfe6ff } else { COL_DIM });
                    g.put_str_yx(ry, rx, &a);
                }
                if e.git {
                    let rx = rx - 5;
                    g.set_fg(if lit { 0xffffff } else { 0x9aa9d6 });
                    g.put_str_yx(ry, rx, "git");
                }
                self.hits.push((ry, lx0, ix1, Hit::Row(row)));
                ry += 1;
            }
            // A scroll hint when there's more.
            if shown.len() > self.list_h {
                g.set_fg(COL_DIM);
                let s = format!("{}/{}", self.sel.map_or(0, |s| s + 1), shown.len());
                g.put_str_yx(ly1, ix1 - 1 - str_width(&s), &s);
            }
        }

        // The account it opens on, Cancel, Open.
        let fy = foot;
        g.set_fg(COL_DIM);
        let mut x = ix0;
        x += g.put_str_yx(fy, x, "opens on ");
        g.set_fg(opens.colour);
        x += g.put_str_yx(fy, x, "● ");
        g.set_fg(0xffffff);
        x += g.put_str_yx(fy, x, &opens.name);
        g.set_fg(COL_HINT);
        let why = format!("  {} · tab switches", opens.why);
        let open_label = format!(" Open {} ", name_of(&self.target()));
        let open_label = if str_width(&open_label) > 28 { format!(" Open {}… ", head(&name_of(&self.target()), 20)) } else { open_label };
        let cancel = " Cancel ";
        let ow = str_width(&open_label);
        let ox = ix1 - ow;
        let cx = ox - 2 - str_width(cancel);
        if x + str_width(&why) < cx - 1 {
            g.put_str_yx(fy, x, &why);
        }
        g.panel(Panel { y0: fy as f32 + 0.06, x0: cx as f32, y1: fy as f32 + 0.94, x1: (cx + str_width(cancel)) as f32, fill: 0x1d2231, border: Some(0x3b4766), shadow: false, radius: 0.45 });
        g.set_fg(COL_OV_ITEM);
        g.put_str_yx(fy, cx, cancel);
        self.hits.push((fy, cx, cx + str_width(cancel), Hit::Cancel));
        g.panel(Panel { y0: fy as f32 + 0.06, x0: ox as f32, y1: fy as f32 + 0.94, x1: ix1 as f32, fill: opens.colour, border: None, shadow: false, radius: 0.45 });
        g.set_fg(0x11131a);
        g.set_styles(BOLD);
        g.put_str_yx(fy, ox, &open_label);
        g.set_styles(0);
        self.hits.push((fy, ox, ix1, Hit::Open));

        g.set_fg(COL_DIM);
        let keys = "enter open · → in · ← up · type to filter · esc back";
        g.put_str_yx(y1 - 2, ix0, head(keys, ix1 - ix0));
        let _ = COL_OV_BORDER;
    }
}

/// The first `max` columns of `s`.
fn head(s: &str, max: i32) -> &str {
    let mut w = 0;
    for (i, ch) in s.char_indices() {
        w += crate::grid::char_width(ch).max(0);
        if w > max {
            return &s[..i];
        }
    }
    s
}

/// The last `max` columns of `s`.
fn tail(s: &str, max: i32) -> &str {
    let mut w = 0;
    let mut start = s.len();
    for (i, ch) in s.char_indices().rev() {
        let cw = crate::grid::char_width(ch).max(0);
        if w + cw > max {
            break;
        }
        w += cw;
        start = i;
    }
    &s[start..]
}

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
