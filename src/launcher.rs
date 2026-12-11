//! The new-tab launcher: pick a folder and an account, fast. Opened by the + button and Ctrl+T,
//! and shown at startup when crud-cli is launched from the desktop (no folder given).
//!
//! Folders come from crud-cli's own recents, each account's prompt history (`history.jsonl`'s
//! `project`) and the folder mappings in config.json; typing filters them, a path (`/…`, `~/…`)
//! lists that directory, Ctrl+O opens the desktop's folder picker. The account follows the folder
//! mapping (then the account last used there) until Tab picks one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Instant, SystemTime};

use serde_json::{Value, json};

use crate::config::{self, Account, Config, tilde};
use crate::engine::Waker;
use crate::grid::{BOLD, Grid, Panel, char_width, clip_cols, str_width};
use crate::keys::{Key, Mods};
use crate::ui::{COL_BRAND, COL_DIM, COL_HINT, COL_OV_BG, COL_OV_ITEM, COL_OV_SELBG, COL_OV_TITLE, COL_WORK, Mouse, Pointer, clear, outline, pill};

const RECENT_MAX: usize = 100;

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| config::home().join(".local/state")).join("crud-cli")
}

fn recent_path() -> PathBuf {
    state_dir().join("recent.json")
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// crud-cli's recents: [{path, account, at}], newest first.
fn read_recent() -> Vec<(PathBuf, String, i64)> {
    let Ok(t) = std::fs::read_to_string(recent_path()) else { return Vec::new() };
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&t) else { return Vec::new() };
    a.iter()
        .filter_map(|e| Some((PathBuf::from(e.get("path")?.as_str()?), e.get("account")?.as_str()?.to_string(), e.get("at").and_then(Value::as_i64).unwrap_or(0))))
        .collect()
}

/// Note that a tab opened `cwd` on `account` (recent folders).
pub fn remember(account: &str, cwd: &Path) {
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
}

/// Everything worth offering, newest first (runs off the UI thread).
fn gather(cfg: &Config) -> Vec<Entry> {
    let mut by: HashMap<PathBuf, Entry> = HashMap::new();
    let add = |path: PathBuf, last: Option<String>, at: i64, by: &mut HashMap<PathBuf, Entry>| {
        let e = by.entry(path.clone()).or_insert(Entry { path, last: None, at: 0 });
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
    // crud-cli's own recents win ties (they know the account crud-cli used).
    for (p, a, at) in read_recent() {
        add(p, Some(a), at + 1, &mut by);
    }
    for (f, _) in &cfg.folders {
        add(f.clone(), None, 0, &mut by);
    }
    let mut v: Vec<Entry> = by.into_values().filter(|e| e.path.is_dir() && e.path != config::home() && e.path != Path::new("/")).collect();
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

/// The desktop's folder picker (xdg portal / zenity via SDL); the answer arrives on `tx`.
fn browse(start: &Path, tx: Sender<Option<PathBuf>>, wake: Waker) {
    use sdl3::sys::dialog::SDL_ShowOpenFolderDialog;
    struct Reply {
        tx: Sender<Option<PathBuf>>,
        wake: Waker,
    }
    unsafe extern "C" fn done(userdata: *mut std::ffi::c_void, list: *const *const std::ffi::c_char, _filter: std::ffi::c_int) {
        let r = unsafe { Box::from_raw(userdata as *mut Reply) };
        let first = if list.is_null() || unsafe { (*list).is_null() } { None } else { Some(PathBuf::from(unsafe { std::ffi::CStr::from_ptr(*list) }.to_string_lossy().into_owned())) };
        let _ = r.tx.send(first);
        (r.wake)();
    }
    let ud = Box::into_raw(Box::new(Reply { tx, wake })) as *mut std::ffi::c_void;
    let loc = std::ffi::CString::new(start.to_string_lossy().as_bytes()).unwrap_or_default();
    unsafe { SDL_ShowOpenFolderDialog(Some(done), ud, std::ptr::null_mut(), loc.as_ptr(), false) };
}

#[derive(Default)]
pub struct LaunchFx {
    pub open: Option<(Account, PathBuf)>,
    pub close: bool,
}

/// A row in the list: a known folder or a directory under a typed path.
#[derive(Clone)]
struct Row {
    path: PathBuf,
    last: Option<String>,
    at: Option<i64>,
}

pub struct Launcher {
    cfg: Config,
    here: Option<(Account, PathBuf)>,
    closable: bool,
    wake: Waker,
    entries: Vec<Entry>,
    loading: Option<Receiver<Vec<Entry>>>,
    picked: Option<Receiver<Option<PathBuf>>>,
    query: String,
    rows: Vec<Row>,
    sel: usize,
    top: usize,
    /// Tab picked an account: it overrides the folder's own.
    manual: Option<usize>,
    /// Last frame: screen row → list index, and the account pills' columns.
    click: Vec<Option<usize>>,
    pills: Vec<(i32, i32, i32, usize)>,
    browse_btn: Option<(i32, i32, i32)>,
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
            picked: None,
            query: String::new(),
            rows: Vec::new(),
            sel: 0,
            top: 0,
            manual: None,
            click: Vec::new(),
            pills: Vec::new(),
            browse_btn: None,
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
            changed = true;
        }
        if let Some(rx) = &self.picked
            && let Ok(p) = rx.try_recv()
        {
            self.picked = None;
            if let Some(p) = p {
                self.query = tilde(&p);
                self.refilter();
            }
            changed = true;
        }
        changed
    }

    pub fn animating(&self) -> bool {
        false
    }

    /// The folder scan is done.
    pub fn settled(&self) -> bool {
        self.loading.is_none()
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
        let keep = self.rows.get(self.sel).map(|r| r.path.clone());
        self.rows.clear();
        if let Some((dir, base)) = self.typed_path() {
            // The folder itself first, then its subfolders matching what's typed after the slash.
            let full = config::expand(self.query.trim());
            if full.is_dir() {
                self.rows.push(Row { path: full.clone(), last: None, at: None });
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
                self.rows.extend(subs.into_iter().take(200).map(|path| Row { path, last: None, at: None }));
            }
        } else {
            let q = self.query.trim().to_lowercase();
            let mut scored: Vec<(i64, usize)> = Vec::new();
            // The current tab's folder leads when nothing's typed.
            let here = self.here.as_ref().map(|(_, p)| p.clone());
            for (i, e) in self.entries.iter().enumerate() {
                let hay = tilde(&e.path).to_lowercase();
                let base = e.path.file_name().map(|b| b.to_string_lossy().to_lowercase()).unwrap_or_default();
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
            {
                self.rows.push(Row { path: h.clone(), last: self.here.as_ref().map(|(a, _)| a.name.clone()), at: None });
            }
            self.rows.extend(scored.into_iter().take(500).map(|(_, i)| {
                let e = &self.entries[i];
                Row { path: e.path.clone(), last: e.last.clone(), at: Some(e.at) }
            }));
        }
        self.sel = keep.and_then(|k| self.rows.iter().position(|r| r.path == k)).filter(|_| self.query.is_empty()).unwrap_or(0);
        self.top = 0;
    }

    /// The account a row would open with: Tab's pick, else the folder mapping, else the account
    /// last used there, else the default.
    fn account_for_row(&self, r: &Row) -> usize {
        if let Some(m) = self.manual {
            return m;
        }
        let mapped = self.cfg.folders.iter().any(|(f, _)| r.path.starts_with(f));
        let name = if mapped {
            self.cfg.account_for(&r.path).name.clone()
        } else {
            r.last.clone().filter(|n| self.cfg.account(n).is_some()).unwrap_or_else(|| self.cfg.default_account.clone())
        };
        self.cfg.accounts.iter().position(|a| a.name == name).unwrap_or(0)
    }

    fn open_selected(&self) -> LaunchFx {
        let Some(r) = self.rows.get(self.sel) else { return LaunchFx::default() };
        let a = self.cfg.accounts[self.account_for_row(r)].clone();
        LaunchFx { open: Some((a, r.path.clone())), close: false }
    }

    fn cycle_account(&mut self, back: bool) {
        let n = self.cfg.accounts.len();
        let cur = self.rows.get(self.sel).map(|r| self.account_for_row(r)).unwrap_or(0);
        self.manual = Some(if back { (cur + n - 1) % n } else { (cur + 1) % n });
    }

    fn colour(&self, i: usize) -> u32 {
        if self.cfg.accounts.get(i).is_some_and(|a| a.is_work()) { COL_WORK } else { COL_BRAND }
    }

    pub fn draw(&mut self, g: &mut Grid, _now: Instant) {
        g.erase();
        let (h, w) = g.dim();
        self.click = vec![None; h.max(0) as usize];
        self.pills.clear();
        self.browse_btn = None;
        if h < 6 || w < 20 {
            return;
        }
        // A centred column, up to 96 wide.
        let cw = w.min(96);
        let x0 = (w - cw) / 2;
        let x1 = x0 + cw;
        let mut y = if h > 24 { 1 } else { 0 };
        g.set_fg(COL_OV_TITLE);
        g.set_styles(BOLD);
        g.put_str_yx(y, x0 + 1, "New tab");
        g.set_styles(0);
        g.set_fg(COL_HINT);
        let sub = "pick a folder · the account follows it";
        if x0 + 10 + str_width(sub) < x1 {
            g.put_str_yx(y, x0 + 10, sub);
        }
        y += 2;

        // Account pills: the one Enter would use is lit.
        let cur = self.rows.get(self.sel).map(|r| self.account_for_row(r)).unwrap_or(0);
        let mut px = x0 + 1;
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            let label = format!("● {}", a.name);
            let lw = str_width(&label) + 2;
            if px + lw > x1 {
                break;
            }
            let lit = i == cur;
            g.panel(Panel { y0: y as f32 + 0.08, x0: px as f32, y1: y as f32 + 0.92, x1: (px + lw) as f32, fill: if lit { 0x2a3146 } else { 0x1d2231 }, border: Some(if lit { self.colour(i) } else { 0x343b4e }), shadow: false, radius: 0.45 });
            g.set_fg(self.colour(i));
            g.put_str_yx(y, px + 1, "●");
            g.set_fg(if lit { 0xffffff } else { COL_DIM });
            g.put_str_yx(y, px + 3, &a.name);
            self.pills.push((y, px, px + lw, i));
            px += lw + 1;
        }
        let why = match (self.manual, self.rows.get(self.sel)) {
            (Some(_), _) => "you picked (tab switches)",
            (None, Some(r)) if self.cfg.folders.iter().any(|(f, _)| r.path.starts_with(f)) => "from the folder mapping",
            (None, Some(r)) if r.last.is_some() => "last used here",
            _ => "default account",
        };
        g.set_fg(COL_HINT);
        if px + 2 + str_width(why) < x1 {
            g.put_str_yx(y, px + 1, why);
        }
        y += 2;

        // The filter box.
        let (bt, bb) = (y, y + 2);
        g.panel(outline(bt, x0, bb, x1, 0x1b1f29, if self.query.is_empty() { 0x3a4458 } else { COL_BRAND }));
        g.set_fg(COL_BRAND);
        g.put_str_yx(bt + 1, x0 + 2, "›");
        let fx = x0 + 4;
        let browse = "browse… ^o";
        let bx = x1 - 2 - str_width(browse);
        let fw = bx - fx - 2;
        if self.query.is_empty() {
            g.set_fg(COL_HINT);
            g.put_cols_yx(bt + 1, fx, fw, "type to filter, or a path: ~/… or /…");
            g.set_fg(0x10131a);
            g.set_bg(0xc7d0e0);
            g.put_char_yx(bt + 1, fx, ' ');
            g.set_bg_default();
        } else {
            g.set_fg(0xffffff);
            let qw = str_width(&self.query);
            let shown = if qw > fw - 1 {
                let mut skip = 0;
                let mut ww = qw;
                for ch in self.query.chars() {
                    if ww <= fw - 1 {
                        break;
                    }
                    ww -= char_width(ch).max(1);
                    skip += ch.len_utf8();
                }
                &self.query[skip..]
            } else {
                &self.query
            };
            let n = g.put_cols_yx(bt + 1, fx, fw, shown);
            g.set_fg(0x10131a);
            g.set_bg(0xc7d0e0);
            g.put_char_yx(bt + 1, fx + n, ' ');
            g.set_bg_default();
        }
        if bx > fx + 12 {
            g.set_fg(COL_DIM);
            g.put_str_yx(bt + 1, bx, browse);
            self.browse_btn = Some((bt + 1, bx, bx + str_width(browse)));
        }
        y = bb + 2;

        // The list.
        let hint_row = h - 1;
        let list_h = (hint_row - 1 - y).max(1) as usize;
        if self.sel < self.top {
            self.top = self.sel;
        }
        if self.sel >= self.top + list_h {
            self.top = self.sel + 1 - list_h;
        }
        if self.rows.is_empty() {
            g.set_fg(COL_HINT);
            let msg = if self.loading.is_some() { "reading recent folders…" } else if self.query.is_empty() { "no recent folders yet: type a path, or browse" } else { "nothing matches" };
            g.put_cols_yx(y, x0 + 2, cw - 4, msg);
        }
        for (k, r) in self.rows.iter().enumerate().skip(self.top).take(list_h) {
            let row = y + (k - self.top) as i32;
            let sel = k == self.sel;
            if sel {
                g.panel(pill(row, x0, row + 1, x1, COL_OV_SELBG));
            }
            self.click[row as usize] = Some(k);
            let ai = self.account_for_row(r);
            let aname = &self.cfg.accounts[ai].name;
            let when = r.at.map(ago).unwrap_or_default();
            let right = format!("{aname}  {when:>8}");
            let rw = str_width(&right) + 2;
            let name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
            let full = tilde(&r.path);
            g.set_fg(self.colour(ai));
            g.put_str_yx(row, x0 + 1, "●");
            g.set_fg(if sel { 0xffffff } else { COL_OV_ITEM });
            g.set_styles(BOLD);
            let nx = x0 + 3;
            let room = x1 - rw - nx - 1;
            let nshown = clip_cols(&name, room.min(28));
            g.put_str_yx(row, nx, nshown);
            g.set_styles(0);
            let px = nx + str_width(nshown) + 2;
            if px < x1 - rw - 2 {
                g.set_fg(if sel { 0xb9c6e4 } else { COL_DIM });
                let pw = x1 - rw - px - 1;
                let p = if str_width(&full) > pw { format!("…{}", tail_cols(&full, pw - 1)) } else { full };
                g.put_str_yx(row, px, &p);
            }
            g.set_fg(if sel { 0xdce6f7 } else { COL_HINT });
            g.put_str_yx(row, x1 - rw + 1, &right);
        }
        if self.rows.len() > list_h {
            let note = format!("{}/{}", self.sel + 1, self.rows.len());
            g.set_fg(COL_HINT);
            g.put_str_yx(hint_row - 1, x1 - str_width(&note) - 1, &note);
        }
        // Keys.
        clear(g, hint_row, 0, w);
        g.set_fg(COL_HINT);
        let keys = if self.closable { "enter open · tab account · ↑↓ move · ctrl+o browse · esc back" } else { "enter open · tab account · ↑↓ move · ctrl+o browse · ctrl+q quit" };
        g.put_cols_yx(hint_row, x0 + 1, cw - 2, keys);
        let _ = COL_OV_BG;
    }

    pub fn key(&mut self, k: Key, m: Mods) -> LaunchFx {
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
            Key::PgUp => self.sel = self.sel.saturating_sub(10),
            Key::PgDown => self.sel = (self.sel + 10).min(self.rows.len().saturating_sub(1)),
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
            Key::Char('p') if m.ctrl => self.sel = self.sel.saturating_sub(1),
            Key::Char('n') if m.ctrl => self.sel = (self.sel + 1).min(self.rows.len().saturating_sub(1)),
            _ => {}
        }
        LaunchFx::default()
    }

    /// → in a typed path: take the selected folder and keep going inside it.
    fn complete(&mut self) {
        if let Some(r) = self.rows.get(self.sel) {
            self.query = format!("{}/", tilde(&r.path));
            self.refilter();
        }
    }

    fn start_browse(&mut self) {
        if self.picked.is_some() {
            return;
        }
        let start = self.rows.get(self.sel).map(|r| r.path.clone()).unwrap_or_else(config::home);
        let (tx, rx) = channel();
        browse(&start, tx, self.wake.clone());
        self.picked = Some(rx);
    }

    pub fn text(&mut self, t: &str) {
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

    pub fn mouse(&mut self, ev: Mouse, row: i32, col: i32) -> LaunchFx {
        match ev {
            Mouse::Wheel(n) => {
                let n = (n * 3) as i64;
                self.sel = (self.sel as i64 - n).clamp(0, self.rows.len().saturating_sub(1) as i64) as usize;
            }
            Mouse::Hover => {
                if let Some(Some(i)) = self.click.get(row.max(0) as usize).copied() {
                    self.sel = i;
                }
            }
            Mouse::Press { clicks } => {
                if let Some(&(_, _, _, i)) = self.pills.iter().find(|(y, a, b, _)| *y == row && col >= *a && col < *b) {
                    self.manual = Some(i);
                    return LaunchFx::default();
                }
                if self.browse_btn.is_some_and(|(y, a, b)| y == row && col >= a && col < b) {
                    self.start_browse();
                    return LaunchFx::default();
                }
                if let Some(Some(i)) = self.click.get(row.max(0) as usize).copied() {
                    self.sel = i;
                    // One click opens: this is a launcher, not a file manager.
                    let _ = clicks;
                    return self.open_selected();
                }
            }
            _ => {}
        }
        LaunchFx::default()
    }

    pub fn pointer(&self, row: i32, col: i32) -> Pointer {
        let on_row = self.click.get(row.max(0) as usize).is_some_and(|c| c.is_some());
        let on_pill = self.pills.iter().any(|(y, a, b, _)| *y == row && col >= *a && col < *b);
        let on_browse = self.browse_btn.is_some_and(|(y, a, b)| y == row && col >= a && col < b);
        if on_row || on_pill || on_browse { Pointer::Hand } else { Pointer::Arrow }
    }
}

/// The last `max` columns of `s`.
fn tail_cols(s: &str, max: i32) -> &str {
    let mut w = 0;
    let mut start = s.len();
    for (i, ch) in s.char_indices().rev() {
        let cw = char_width(ch).max(0);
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
    fn fuzzy_prefers_the_folder_name() {
        let a = fuzzy("crud", "~/github/crud-cli", "crud-cli").unwrap();
        let b = fuzzy("crud", "~/crud/other/thing", "thing").unwrap();
        let c = fuzzy("cdc", "~/github/crud-cli", "crud-cli").unwrap();
        assert!(a > b && b > c);
        assert!(fuzzy("zz", "~/github/crud-cli", "crud-cli").is_none());
    }

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail_cols("~/Github/crud-cli", 8), "crud-cli");
        assert_eq!(tail_cols("abc", 10), "abc");
    }
}
