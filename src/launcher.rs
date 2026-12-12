//! The new-tab launcher: pick a folder and an account, fast. Opened by the + button and Ctrl+T,
//! and shown at startup when Crud-Code is launched from the desktop (no folder given).
//!
//! Folders come from Crud-Code's own recents, each account's prompt history (`history.jsonl`'s
//! `project`) and the folder mappings in config.json; typing filters them, a path (`/…`, `~/…`)
//! lists that directory, Ctrl+O opens the desktop's folder picker. The account follows the folder
//! mapping (then the account last used there) until Tab picks one.
//!
//! Its "Devices" tab lists the Claude sessions already running, by device:
//! - This computer's come from `claude agents --json` on each account. Enter goes to the one
//!   that's a Crud-Code tab, or opens a copy of another (a fork: the original keeps running).
//! - Other devices' (their Remote Control sessions) come from a lookup you start (devices.rs).
//!   Enter starts a message to one, from a tab on that account with Remote Control on.
//!
//! Its "Cloud" tab lists your cloud sessions (Claude Code on the web), from the same lookup, and
//! Enter starts a message to one the same way. New cloud sessions start on claude.ai/code (Claude
//! Code starts them only from an interactive terminal), which the tab's last row opens.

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
    /// Go to this tab (a running session that's open in Crud-Code).
    pub switch_to: Option<usize>,
    /// Open a copy of a running session: (its account, its folder, its session id).
    pub copy: Option<(Account, PathBuf, String)>,
    /// Start a message to a session on another device or in the cloud: (the account, its name,
    /// its ref, in the cloud).
    pub message: Option<(Account, String, String, bool)>,
    /// Open Claude Code on the web (claude.ai/code) in the browser.
    pub web: bool,
}

/// A row on the Devices tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// A session on this computer (an index into `live`).
    Here(usize),
    /// A session on another device (an index into `remote`).
    Other(usize),
    /// "Find sessions on your other devices" (or "…your cloud sessions": the same lookup).
    Find,
    /// "Claude Code on the web": claude.ai/code in the browser.
    Web,
}

/// The Sessions page's tabs: folders to open a session in, the sessions running on your devices,
/// or your cloud sessions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Folders,
    Devices,
    Cloud,
}

impl View {
    /// The next tab along (Ctrl+Tab), or the one before.
    fn next(self, back: bool) -> View {
        const ALL: [View; 3] = [View::Folders, View::Devices, View::Cloud];
        let i = ALL.iter().position(|&v| v == self).unwrap_or(0);
        ALL[if back { (i + ALL.len() - 1) % ALL.len() } else { (i + 1) % ALL.len() }]
    }

    fn label(self) -> &'static str {
        match self {
            View::Folders => "folders",
            View::Devices => "devices",
            View::Cloud => "cloud",
        }
    }
}

/// A Claude session running on this computer, as `claude agents --json` lists it.
#[derive(Clone, Debug, PartialEq)]
struct Live {
    /// Which of Crud-Code's accounts listed it.
    account: usize,
    session: String,
    name: String,
    cwd: PathBuf,
    /// "interactive", "background", …
    kind: String,
    /// "idle", "busy", …
    status: String,
    started: i64,
}

/// One account's `claude agents --json`.
fn parse_live(account: usize, json: &str) -> Vec<Live> {
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    a.iter()
        .filter(|v| !s(v, "sessionId").is_empty())
        .map(|v| Live {
            account,
            session: s(v, "sessionId"),
            name: s(v, "name"),
            cwd: PathBuf::from(s(v, "cwd")),
            kind: s(v, "kind"),
            status: s(v, "status"),
            started: v.get("startedAt").and_then(Value::as_i64).unwrap_or(0),
        })
        .collect()
}

/// Every account's running sessions, newest first, and what went wrong asking (per account).
/// Runs Claude Code's own `claude agents --json` with each account's config folder.
fn list_running(bin: &str, accounts: &[Account]) -> (Vec<Live>, Vec<String>) {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let (mut all, mut errors) = (Vec::new(), Vec::new());
    for (i, a) in accounts.iter().enumerate() {
        let mut c = Command::new(bin);
        // From the account's own folder: not home, whose .claude a work account would otherwise
        // read as project settings.
        let dir = a.dir();
        c.args(["agents", "--json"]).current_dir(if dir.is_dir() { dir } else { PathBuf::from("/") }).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        for k in crate::engine::SCRUBBED_ENV {
            c.env_remove(k);
        }
        match &a.config_dir {
            Some(d) => c.env("CLAUDE_CONFIG_DIR", d),
            None => c.env_remove("CLAUDE_CONFIG_DIR"),
        };
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                errors.push(format!("{}: couldn't run {bin} ({e})", a.name));
                continue;
            }
        };
        let mut out = String::new();
        let mut so = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(o) = so.as_mut() {
                let _ = o.read_to_string(&mut s);
            }
            s
        });
        let t0 = Instant::now();
        let ok = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) if t0.elapsed() < std::time::Duration::from_secs(20) => std::thread::sleep(std::time::Duration::from_millis(30)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        if let Ok(s) = reader.join() {
            out = s;
        }
        if !ok {
            errors.push(format!("{}: Claude Code didn't list its sessions", a.name));
        }
        for l in parse_live(i, &out) {
            // (Two accounts sharing a config folder list the same sessions.)
            if !all.iter().any(|x: &Live| x.session == l.session) {
                all.push(l);
            }
        }
    }
    all.sort_by_key(|l| std::cmp::Reverse(l.started));
    (all, errors)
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
    view: View,
    /// The claude binary (for `claude agents --json`), and the tabs' sessions: (session id, tab).
    bin: String,
    tabs: Vec<(String, usize)>,
    live: Vec<Live>,
    live_errors: Vec<String>,
    live_loading: Option<Receiver<(Vec<Live>, Vec<String>)>>,
    live_loaded: bool,
    /// The rows the filter keeps, and the lit one.
    live_rows: Vec<Item>,
    live_sel: usize,
    /// Other devices' sessions, once looked up (and what went wrong, per account).
    remote: Vec<crate::devices::Remote>,
    /// Why an account's lookup failed: (the account, why).
    remote_errors: Vec<(usize, String)>,
    /// A lookup running: each account's answer as it comes, and how many are still to come.
    remote_loading: Option<(Receiver<(usize, Result<Vec<crate::devices::Remote>, String>)>, usize)>,
    /// Some account has answered a lookup.
    remote_looked: bool,
    /// This computer's name, for its group's title.
    host: Option<String>,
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
    View(View),
    Live(usize),
    Row(usize),
    Account(usize),
    Browse,
    Back,
}

impl Launcher {
    /// `here`: the current tab's account and folder (Enter right away reopens it). `closable`:
    /// there are tabs to go back to. `bin`: the claude binary; `tabs`: the open tabs' sessions.
    pub fn new(cfg: &Config, here: Option<(Account, PathBuf)>, closable: bool, wake: Waker, bin: &str, tabs: Vec<(String, usize)>) -> Launcher {
        let (tx, rx) = channel();
        let c = cfg.clone();
        let w = wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(gather(&c));
            w();
        });
        let mut l = Launcher {
            view: View::Folders,
            bin: bin.to_string(),
            tabs,
            live: Vec::new(),
            live_errors: Vec::new(),
            live_loading: None,
            live_loaded: false,
            live_rows: Vec::new(),
            live_sel: 0,
            remote: Vec::new(),
            remote_errors: Vec::new(),
            remote_loading: None,
            remote_looked: false,
            host: crate::platform::hostname(),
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
        if let Some(rx) = &self.live_loading
            && let Ok((v, errors)) = rx.try_recv()
        {
            self.live = v;
            self.live_errors = errors;
            self.live_loading = None;
            self.live_loaded = true;
            // The Find row was lit only because nothing had loaded yet.
            let first_load = self.live_rows.len() == 1 && self.remote_loading.is_none();
            self.refilter_live();
            if first_load {
                self.live_sel = 0;
            }
            changed = true;
        }
        // Each account's answer shows as it comes (a slow or failing one doesn't hold the rest up).
        while let Some((rx, left)) = &mut self.remote_loading
            && let Ok((i, got)) = rx.try_recv()
        {
            *left -= 1;
            if *left == 0 {
                self.remote_loading = None;
            }
            self.remote.retain(|r| r.account != i);
            self.remote_errors.retain(|e| e.0 != i);
            match got {
                Ok(v) => self.remote.extend(v),
                Err(e) => self.remote_errors.push((i, e)),
            }
            self.remote_errors.sort();
            self.remote_looked = true;
            self.refilter_live();
            changed = true;
        }
        if let Some(b) = &mut self.browser {
            changed |= b.pump();
        }
        changed
    }

    /// Ask each account which sessions are running (again).
    fn load_live(&mut self) {
        if self.live_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (bin, accounts, w) = (self.bin.clone(), self.cfg.accounts.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(list_running(&bin, &accounts));
            w();
        });
        self.live_loading = Some(rx);
    }

    /// Look up the sessions on your other devices and in the cloud, on every account at once
    /// (devices.rs). Each account's answer arrives on its own.
    fn load_remote(&mut self) {
        if self.remote_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let dir = state_dir().join("lookup");
        let _ = std::fs::create_dir_all(&dir);
        let n = self.cfg.accounts.len();
        for i in 0..n {
            let (bin, cfg, dir, tx, w) = (self.bin.clone(), self.cfg.clone(), dir.clone(), tx.clone(), self.wake.clone());
            std::thread::spawn(move || {
                let got = crate::devices::lookup(&cfg, &bin, i, &dir);
                let _ = tx.send((i, got));
                w();
            });
        }
        self.remote_loading = (n > 0).then_some((rx, n));
        self.refilter_live();
    }

    /// Show the folders or the running sessions (the filter starts empty on each).
    fn show(&mut self, v: View) {
        if self.view == v {
            return;
        }
        self.view = v;
        self.query.clear();
        self.scroll = 0.0;
        self.follow = true;
        if v == View::Folders {
            self.refilter();
        } else {
            if v == View::Devices && !self.live_loaded {
                self.load_live();
            }
            self.refilter_live();
        }
    }

    /// The tab a running session is open in, if it's one of Crud-Code's.
    fn tab_of(&self, l: &Live) -> Option<usize> {
        self.tabs.iter().find(|(s, _)| *s == l.session).map(|t| t.1)
    }

    fn refilter_live(&mut self) {
        let q = self.query.trim().to_lowercase();
        let keep = self.live_rows.get(self.live_sel).copied().map(|it| self.item_key(it));
        let mut scored: Vec<(i64, usize)> = if self.view == View::Cloud { &[][..] } else { &self.live[..] }
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let base = if l.name.is_empty() { l.cwd.file_name().map(|b| b.to_string_lossy().to_lowercase()).unwrap_or_default() } else { l.name.to_lowercase() };
                fuzzy(&q, &format!("{} {}", base, tilde(&l.cwd).to_lowercase()), &base).map(|s| (s, i))
            })
            .collect();
        if !q.is_empty() {
            scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), std::cmp::Reverse(self.live[i].started)));
        }
        let mut rows: Vec<Item> = scored.into_iter().map(|(_, i)| Item::Here(i)).collect();
        let cloud = self.view == View::Cloud;
        if self.remote_looked {
            rows.extend(self.remote.iter().enumerate().filter(|(_, r)| r.cloud == cloud && fuzzy(&q, &r.name.to_lowercase(), &r.name.to_lowercase()).is_some()).map(|(i, _)| Item::Other(i)));
        }
        // Until every account has answered, the Find row stays (saying it's looking).
        if !self.remote_looked || self.remote_loading.is_some() {
            rows.push(Item::Find);
        }
        if cloud {
            rows.push(Item::Web);
        }
        self.live_rows = rows;
        // The lookup done: its first find is lit.
        let found = || self.live_rows.iter().position(|it| matches!(it, Item::Other(_)));
        self.live_sel = match keep {
            Some(k) => self.live_rows.iter().position(|&it| self.item_key(it) == k).or_else(|| if k == "find" { found() } else { None }),
            None => None,
        }
        .unwrap_or(0);
        self.scroll = 0.0;
        self.follow = true;
    }

    /// What a row is, to keep it lit when the list changes.
    fn item_key(&self, it: Item) -> String {
        match it {
            Item::Here(i) => format!("here {}", self.live[i].session),
            Item::Other(i) => format!("other {} {}", self.remote[i].account, self.remote[i].reference),
            Item::Find => "find".into(),
            Item::Web => "web".into(),
        }
    }

    /// Enter on a row: a session's tab, a copy of it here, a message to one on another device,
    /// or the lookup.
    fn open_live(&mut self) -> LaunchFx {
        match self.live_rows.get(self.live_sel).copied() {
            Some(Item::Here(i)) => {
                let l = &self.live[i];
                if let Some(t) = self.tab_of(l) {
                    return LaunchFx { switch_to: Some(t), ..LaunchFx::default() };
                }
                let Some(a) = self.cfg.accounts.get(l.account) else { return LaunchFx::default() };
                LaunchFx { copy: Some((a.clone(), l.cwd.clone(), l.session.clone())), ..LaunchFx::default() }
            }
            Some(Item::Other(i)) => {
                let r = &self.remote[i];
                let Some(a) = self.cfg.accounts.get(r.account) else { return LaunchFx::default() };
                LaunchFx { message: Some((a.clone(), r.name.clone(), r.reference.clone(), r.cloud)), ..LaunchFx::default() }
            }
            Some(Item::Find) => {
                self.load_remote();
                LaunchFx::default()
            }
            Some(Item::Web) => LaunchFx { web: true, ..LaunchFx::default() },
            None => LaunchFx::default(),
        }
    }

    pub fn animating(&self) -> bool {
        false
    }

    /// Nothing is still loading (the folders, the running sessions, a lookup).
    pub fn settled(&self) -> bool {
        self.loading.is_none() && self.live_loading.is_none() && self.remote_loading.is_none() && !self.browser.as_ref().is_some_and(|b| b.loading())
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
        let sub = match self.view {
            View::Folders => "Pick a folder to work in, or a scratch chat. The account follows the folder.",
            View::Devices => "Claude sessions running on your devices, on each account.",
            View::Cloud => "Claude Code sessions running in the cloud, on each account.",
        };
        d.text(x0, sub_y, sub, BODY, false, l.dim);
        let bh = d.u(36.0);
        let mut bx = x1;
        for (label, hit, kind) in [("Browse…", Hit::Browse, Btn::Normal), ("Back", Hit::Back, Btn::Flat)] {
            if hit == Hit::Back && !self.closable || hit == Hit::Browse && self.view != View::Folders {
                continue;
            }
            let bw = d.button_w(label);
            let r = Rect::new(bx - bw, y + (th - bh) / 2.0 + d.u(4.0), bw, bh);
            d.button(r, label, kind, self.hover == Some(hit));
            self.hits.push((r, hit));
            bx = r.x - d.u(8.0);
        }
        y = sub_y + d.u(30.0);

        // The page's tabs: what's listed.
        let mut tx = x0;
        let ty = y + d.u(10.0);
        for (label, v) in [("Folders", View::Folders), ("Devices", View::Devices), ("Cloud", View::Cloud)] {
            let on = self.view == v;
            let tw = d.width(label, BODY, on);
            let hot = self.hover == Some(Hit::View(v));
            d.text(tx, ty, label, BODY, on, if on || hot { l.fg } else { l.dim });
            if on {
                d.fill(Rect::new(tx, ty + d.u(14.0), tw, d.u(3.0)), d.u(1.5), l.accent);
            }
            self.hits.push((Rect::new(tx - d.u(6.0), ty - d.u(14.0), tw + d.u(12.0), d.u(34.0)), Hit::View(v)));
            tx += tw + d.u(28.0);
        }
        d.row_line(x0, x1, ty + d.u(19.0));
        y = ty + d.u(19.0) + d.u(18.0);
        if self.view != View::Folders {
            self.draw_running(d, area, x0, x1, y);
            return;
        }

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
        let mut hints = vec![("Enter", "open"), ("Tab", "account"), ("↑ ↓", "move"), ("Ctrl+O", "browse"), ("Ctrl+N", "scratch"), ("Ctrl+Tab", "devices")];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        d.key_hints(x0, hy, &hints, x1 - d.u(90.0));
        if !self.rows.is_empty() {
            d.text_right(x1, hy, &format!("{} of {}", self.sel + 1, self.rows.len()), SMALL, false, l.faint);
        }
    }

    /// The "Devices" and "Cloud" tabs, from `y` down: one scrolled column of titled groups,
    /// each a card of rows (Devices: this computer's sessions, then other devices'; Cloud: your
    /// cloud sessions, then the web).
    fn draw_running(&mut self, d: &mut Desk, area: Rect, x0: f32, x1: f32, mut y: f32) {
        let l = d.look;
        let w = x1 - x0;
        let fr = Rect::new(x0, y, w, d.u(42.0));
        let hint = if self.view == View::Cloud { "Type to filter by name" } else { "Type to filter by name or folder" };
        d.field(fr, &self.query, hint, true, Some(self.query.chars().count()));
        y = fr.b() + d.u(14.0);
        let hint_h = d.u(40.0);
        let view = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        self.list_view = view;
        let row_h = d.u(54.0);
        self.row_h = row_h;
        let (title_h, gap, edge) = (d.u(30.0), d.u(18.0), d.u(1.0));
        let n = self.live_rows.len();
        let pick = |f: &dyn Fn(Item) -> bool| -> Vec<usize> { (0..n).filter(|&k| f(self.live_rows[k])).collect() };
        let nothing = !self.query.is_empty();
        // (title, its rows, what an empty card says)
        let groups: Vec<(String, Vec<usize>, &str)> = if self.view == View::Cloud {
            vec![
                ("Cloud sessions".to_string(), pick(&|it| matches!(it, Item::Other(_) | Item::Find)), if nothing { "Nothing matches." } else { "No cloud sessions on your accounts." }),
                ("On the web".to_string(), pick(&|it| it == Item::Web), ""),
            ]
        } else {
            let here = if self.live_loading.is_some() {
                "Looking for running sessions…"
            } else if nothing {
                "Nothing matches."
            } else {
                "No Claude sessions are running on this computer."
            };
            let title = match &self.host {
                Some(h) => format!("This computer · {h}"),
                None => "This computer".to_string(),
            };
            vec![
                (title, pick(&|it| matches!(it, Item::Here(_))), here),
                ("Other devices".to_string(), pick(&|it| !matches!(it, Item::Here(_))), if nothing { "Nothing matches." } else { "No sessions on your other devices." }),
            ]
        };
        // Each group's card: (its top, its height), from the top of the column.
        let mut cards = Vec::new();
        let mut at = 0.0;
        for (_, rows, _) in &groups {
            let h = rows.len().max(1) as f32 * row_h + 2.0 * edge;
            cards.push((at + title_h, h));
            at += title_h + h + gap;
        }
        let errs: Vec<String> = self.remote_errors.iter().map(|(i, e)| format!("{}: {e}", self.cfg.accounts.get(*i).map_or("?", |a| a.name.as_str()))).collect();
        let total = at - gap + if errs.is_empty() { 0.0 } else { d.u(12.0) + errs.len() as f32 * d.u(20.0) };
        let row_top = |k: usize| -> f32 {
            for ((_, rows, _), (top, _)) in groups.iter().zip(&cards) {
                if let Some(p) = rows.iter().position(|&r| r == k) {
                    return top + edge + p as f32 * row_h;
                }
            }
            0.0
        };
        if self.follow && n > 0 {
            // A group's first row brings its title into view too.
            let first = groups.iter().any(|g| g.1.first() == Some(&self.live_sel));
            let top = row_top(self.live_sel) - if first { title_h + edge } else { 0.0 };
            let bottom = row_top(self.live_sel) + row_h + edge;
            if top < self.scroll {
                self.scroll = top;
            } else if bottom > self.scroll + view.h {
                self.scroll = bottom - view.h;
            }
            self.follow = false;
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        let oy = view.y - self.scroll;
        d.clip(Some(view));
        let mut last = Rect::new(x0, oy, w, 0.0);
        for ((title, rows, empty), &(top, h)) in groups.iter().zip(&cards) {
            d.text(x0 + d.u(2.0), oy + top - title_h + d.u(12.0), title, BODY, true, l.accent);
            let card = Rect::new(x0, oy + top, w, h);
            d.card(card);
            if rows.is_empty() {
                d.text(card.x + d.u(18.0), card.y + edge + row_h / 2.0, empty, BODY, false, l.dim);
            }
            for (p, &k) in rows.iter().enumerate() {
                let rr = Rect::new(card.x + edge, card.y + edge + p as f32 * row_h, card.w - 2.0 * edge, row_h);
                if rr.b() < view.y || rr.y > view.b() {
                    continue;
                }
                self.draw_item(d, rr, view, k, p == 0, p + 1 == rows.len());
            }
            last = card;
        }
        let mut ey = last.b() + d.u(12.0) + d.u(10.0);
        for e in &errs {
            let e = d.fit(e, SMALL, false, w - d.u(4.0));
            d.text(x0 + d.u(2.0), ey, &e, SMALL, false, l.faint);
            ey += d.u(20.0);
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);

        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let enter = match self.live_rows.get(self.live_sel).copied() {
            Some(Item::Here(i)) if self.tab_of(&self.live[i]).is_some() => "go to its tab",
            Some(Item::Here(_)) => "open a copy here",
            Some(Item::Other(_)) => "send it a message",
            Some(Item::Find) => "look",
            Some(Item::Web) => "open in your browser",
            None => "open",
        };
        let mut hints = vec![("Enter", enter), ("↑ ↓", "move"), ("Ctrl+R", "refresh"), ("Ctrl+Tab", self.view.next(false).label())];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        d.key_hints(x0, hy, &hints, x1);
    }

    /// One row of the Devices or Cloud tab, in `rr`.
    fn draw_item(&mut self, d: &mut Desk, rr: Rect, view: Rect, k: usize, first: bool, last: bool) {
        let l = d.look;
        let sel = k == self.live_sel;
        let rad = d.u(11.0);
        if sel {
            d.fill(rr, if first || last { rad } else { 0.0 }, l.sel);
            // Square the corners that aren't the card's.
            if first && !last {
                d.fill(Rect::new(rr.x, rr.y + rr.h / 2.0, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
            if last && !first {
                d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
        } else if !last && k + 1 != self.live_sel {
            d.row_line(rr.x + d.u(46.0), rr.r(), rr.b() - d.u(1.0));
        }
        let pad = d.u(18.0);
        let tx = rr.x + pad + d.u(28.0);
        let right = rr.r() - pad;
        let (cx, cy, rdot) = (rr.x + pad + d.u(5.0), rr.cy(), d.u(5.0));
        // A Crud-Code tab: a filled dot, as on the tab bar; any other session: a ring.
        let dot = |d: &mut Desk, c: u32, ring: bool| {
            d.fill(Rect::new(cx - rdot, cy - rdot, rdot * 2.0, rdot * 2.0), rdot, c);
            if ring {
                let i = rdot - d.u(2.0);
                d.fill(Rect::new(cx - i, cy - i, i * 2.0, i * 2.0), i, if sel { l.sel } else { l.card });
            }
        };
        let status = |s: &str| if s == "busy" { "working".to_string() } else { s.to_string() };
        let (name, sub, badge, bc, when) = match self.live_rows[k] {
            Item::Here(i) => {
                let lv = self.live[i].clone();
                let c = self.colour(lv.account, d);
                let tab = self.tab_of(&lv);
                dot(d, c, tab.is_none());
                let (badge, bc) = match tab {
                    Some(t) => (format!("tab {}", t + 1), l.accent),
                    None => (status(&lv.status), if lv.status == "idle" { l.faint } else { l.fg }),
                };
                let name = if lv.name.is_empty() { lv.cwd.file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()) } else { lv.name.clone() };
                let mut sub = tilde(&lv.cwd);
                if !lv.kind.is_empty() && lv.kind != "interactive" {
                    sub = format!("{} · {sub}", lv.kind);
                }
                if self.cfg.colour_shared(&self.cfg.accounts[lv.account]) {
                    sub = format!("{} · {sub}", self.cfg.accounts[lv.account].name);
                }
                let when = if lv.started > 0 { format!("started {}", ago(lv.started)) } else { String::new() };
                (name, sub, badge, bc, when)
            }
            Item::Other(i) => {
                let r = self.remote[i].clone();
                let c = self.colour(r.account, d);
                dot(d, c, true);
                let bc = if matches!(r.status.as_str(), "offline" | "idle") { l.faint } else { l.fg };
                let sub = format!("{} · {} account", if r.cloud { "Cloud" } else { "Remote Control" }, self.cfg.accounts[r.account].name);
                (if r.name.is_empty() { r.reference.clone() } else { r.name.clone() }, sub, status(&r.status), bc, String::new())
            }
            Item::Find => {
                let (arm, t) = (d.u(6.0), d.u(2.0));
                d.fill(Rect::new(cx - arm, cy - t / 2.0, arm * 2.0, t), t / 2.0, l.accent);
                d.fill(Rect::new(cx - t / 2.0, cy - arm, t, arm * 2.0), t / 2.0, l.accent);
                let name = match (self.view == View::Cloud, self.remote_loading.is_some()) {
                    (false, false) => "Find sessions on your other devices",
                    (false, true) => "Looking for sessions on your other devices…",
                    (true, false) => "Find your cloud sessions",
                    (true, true) => "Looking for your cloud sessions…",
                };
                let sub = "Claude Code on each account lists them, with Remote Control on for a moment. Nothing is kept.";
                (name.to_string(), sub.to_string(), String::new(), l.faint, String::new())
            }
            Item::Web => {
                // A globe: a ring, its equator and a meridian.
                let (r, t) = (d.u(7.0), d.u(1.5));
                d.fill(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, l.accent);
                let i = r - t;
                d.fill(Rect::new(cx - i, cy - i, i * 2.0, i * 2.0), i, if sel { l.sel } else { l.card });
                d.fill(Rect::new(cx - r, cy - t / 2.0, r * 2.0, t), 0.0, l.accent);
                d.fill(Rect::new(cx - t / 2.0, cy - r, t, r * 2.0), 0.0, l.accent);
                let sub = "Start a cloud session, or see what yours have done, at claude.ai/code in your browser.";
                ("Claude Code on the web".to_string(), sub.to_string(), String::new(), l.faint, String::new())
            }
        };
        let bx = if badge.is_empty() { right } else { d.text_right(right, if when.is_empty() { rr.cy() } else { rr.cy() - d.u(9.0) }, &badge, SMALL, true, bc) };
        let wx = if when.is_empty() { right } else { d.text_right(right, rr.cy() + d.u(10.0), &when, SMALL, false, l.faint) };
        let room = bx.min(wx) - tx - d.u(16.0);
        let name = d.fit(&name, BODY, true, room);
        d.text(tx, rr.cy() - d.u(9.0), &name, BODY, true, l.fg);
        let sub = d.fit_start(&sub, SMALL, false, room);
        d.text(tx, rr.cy() + d.u(10.0), &sub, SMALL, false, if sel { l.fg } else { l.dim });
        self.hits.push((rr.and(&view), Hit::Live(k)));
    }

    /// Look again: this computer's sessions, and the other devices' if they were looked up.
    fn refresh(&mut self) {
        self.load_live();
        if self.remote_looked {
            self.load_remote();
        }
    }

    /// Keys on the "Devices" and "Cloud" tabs.
    fn key_running(&mut self, k: Key, m: Mods) -> LaunchFx {
        let n = self.live_rows.len();
        match k {
            Key::Enter => return self.open_live(),
            Key::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refilter_live();
                } else if self.closable {
                    return LaunchFx { close: true, ..LaunchFx::default() };
                }
            }
            Key::Tab if m.ctrl => self.show(self.view.next(m.shift)),
            Key::Up => self.live_sel = self.live_sel.saturating_sub(1),
            Key::Down => self.live_sel = (self.live_sel + 1).min(n.saturating_sub(1)),
            Key::PgUp => self.live_sel = self.live_sel.saturating_sub(self.page()),
            Key::PgDown => self.live_sel = (self.live_sel + self.page()).min(n.saturating_sub(1)),
            Key::Home if m.ctrl => self.live_sel = 0,
            Key::End if m.ctrl => self.live_sel = n.saturating_sub(1),
            Key::Char('r') if m.ctrl => self.refresh(),
            Key::F(5) => self.refresh(),
            Key::Backspace => {
                self.query.pop();
                self.refilter_live();
            }
            Key::Char('u') if m.ctrl => {
                self.query.clear();
                self.refilter_live();
            }
            _ => {}
        }
        self.follow = true;
        LaunchFx::default()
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
        if self.view != View::Folders {
            return self.key_running(k, m);
        }
        match k {
            Key::Tab if m.ctrl => self.show(self.view.next(m.shift)),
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
        if self.view != View::Folders {
            self.refilter_live();
        } else {
            self.refilter();
        }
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
                match h {
                    Some(Hit::Row(i)) => self.sel = i,
                    Some(Hit::Live(i)) => self.live_sel = i,
                    _ => {}
                }
                self.hover = h;
            }
            Mouse::Press { .. } => match self.hit(x, y) {
                Some(Hit::View(v)) => self.show(v),
                Some(Hit::Live(i)) => {
                    self.live_sel = i;
                    return self.open_live();
                }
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
    fn running_sessions_parse_and_skip_what_isnt_one() {
        let json = r#"[{"pid":1,"cwd":"/w/app","kind":"background","startedAt":5,"sessionId":"s1","name":"hunt","status":"busy"},
                       {"pid":2,"cwd":"/w/x","kind":"interactive"},
                       {"pid":3,"cwd":"/w/notes","sessionId":"s3"}]"#;
        let v = parse_live(1, json);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Live { account: 1, session: "s1".into(), name: "hunt".into(), cwd: "/w/app".into(), kind: "background".into(), status: "busy".into(), started: 5 });
        assert_eq!((v[1].session.as_str(), v[1].name.as_str(), v[1].started), ("s3", "", 0));
        assert!(parse_live(0, "Not logged in").is_empty());
        assert!(parse_live(0, "").is_empty());
    }

    #[test]
    fn enter_on_a_running_session_goes_to_its_tab_or_copies_it() {
        let cfg = Config {
            claude_bin: None,
            accounts: vec![Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: Some("/w".into()), work: true }],
            default_account: "personal".into(),
            folders: Vec::new(),
            handoff: Default::default(),
            sandbox: Default::default(),
            theme: None,
            font_size: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            window_size: None,
        };
        let mut l = Launcher::new(&cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", vec![("s2".into(), 3)]);
        l.live = vec![
            Live { account: 1, session: "s1".into(), name: "hunt".into(), cwd: "/w/app".into(), kind: String::new(), status: "idle".into(), started: 9 },
            Live { account: 0, session: "s2".into(), name: String::new(), cwd: "/p/site".into(), kind: String::new(), status: "idle".into(), started: 1 },
        ];
        l.live_loaded = true;
        l.show(View::Devices);
        // This computer's sessions, then the row that looks up the other devices'.
        assert_eq!(l.live_rows, vec![Item::Here(0), Item::Here(1), Item::Find]);
        let fx = l.key(Key::Enter, Mods::default());
        assert_eq!(fx.copy, Some((cfg.accounts[1].clone(), PathBuf::from("/w/app"), "s1".to_string())));
        l.key(Key::Down, Mods::default());
        assert_eq!(l.key(Key::Enter, Mods::default()).switch_to, Some(3));
        // Typing filters by name or folder; Ctrl+Tab goes back to the folders, with the filter empty.
        l.text("site");
        assert_eq!(l.live_rows, vec![Item::Here(1), Item::Find]);
        // Looked up: other devices' sessions in place of the Find row; Enter starts a message.
        let remote = |account, name: &str, reference: &str, cloud| crate::devices::Remote { account, name: name.into(), reference: reference.into(), status: "idle".into(), cloud };
        l.remote = vec![remote(0, "CEF build", "5be30b", false), remote(1, "Fix the upload test", "c10ud1", true)];
        l.remote_looked = true;
        l.query.clear();
        l.refilter_live();
        assert_eq!(l.live_rows, vec![Item::Here(0), Item::Here(1), Item::Other(0)]);
        l.live_sel = 2;
        assert_eq!(l.key(Key::Enter, Mods::default()).message, Some((cfg.accounts[0].clone(), "CEF build".to_string(), "5be30b".to_string(), false)));
        // Ctrl+Tab: the cloud's sessions (from the same lookup), then the web.
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        l.text("cef");
        l.key(Key::Tab, ctrl);
        assert_eq!((l.view, l.query.as_str()), (View::Cloud, ""));
        assert_eq!(l.live_rows, vec![Item::Other(1), Item::Web]);
        assert_eq!(l.key(Key::Enter, Mods::default()).message, Some((cfg.accounts[1].clone(), "Fix the upload test".to_string(), "c10ud1".to_string(), true)));
        l.key(Key::Down, Mods::default());
        assert!(l.key(Key::Enter, Mods::default()).web);
        // Not looked up yet: the Find row, then the web.
        l.remote_looked = false;
        l.refilter_live();
        assert_eq!(l.live_rows, vec![Item::Find, Item::Web]);
        // Ctrl+Shift+Tab back to the devices; Ctrl+Tab on round to the folders.
        l.key(Key::Tab, Mods { shift: true, ..ctrl });
        assert_eq!(l.view, View::Devices);
        l.key(Key::Tab, ctrl);
        l.key(Key::Tab, ctrl);
        assert_eq!((l.view, l.query.as_str()), (View::Folders, ""));
    }

    #[test]
    fn fuzzy_prefers_the_folder_name() {
        let a = fuzzy("crud", "~/github/crud-cli", "crud-cli").unwrap();
        let b = fuzzy("crud", "~/crud/other/thing", "thing").unwrap();
        let c = fuzzy("cdc", "~/github/crud-cli", "crud-cli").unwrap();
        assert!(a > b && b > c);
        assert!(fuzzy("zz", "~/github/crud-cli", "crud-cli").is_none());
    }
}
