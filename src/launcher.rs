//! The new-tab launcher: pick a folder and an account, fast. Opened by the + button and Ctrl+T,
//! and shown at startup when Crud-Code is launched from the desktop (no folder given).
//!
//! Folders come from Crud-Code's own recents, each account's prompt history (`history.jsonl`'s
//! `project`) and the folder mappings in config.json; typing filters them, a path (`/…`, `~/…`)
//! lists that directory, Ctrl+O opens the desktop's folder picker. The account follows the folder
//! mapping (then the account last used there) until Tab picks one.
//!
//! Its "Running" tab lists the Claude sessions already running on this computer, from
//! `claude agents --json` on each account (running.rs). Enter goes to the one that's a Crud-Code
//! tab, or opens a copy of another (a fork: the original keeps running).
//!
//! Its "Sessions" tab (Settings › Behaviour; off unless turned on) lists every past conversation
//! by name, on each account, the last used first (sessions.rs). Enter goes on with it in its
//! folder, on the account it's saved under: in its tab if it's open, as a copy if it's running
//! here or on another computer connected.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Instant, SystemTime};

use crate::running::Live;
use crate::sessions::Past;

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
    a.iter().filter_map(|e| Some((PathBuf::from(e.get("path")?.as_str()?), e.get("account")?.as_str()?.to_string(), e.get("at").and_then(Value::as_i64).unwrap_or(0)))).collect()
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

/// `gather`, as a host sends it to a window on another computer.
pub fn gather_wire(cfg: &Config) -> Value {
    Value::Array(gather(cfg).into_iter().map(|e| json!({"path": e.path, "last": e.last, "at": e.at, "name": e.name})).collect())
}

fn entries_from_wire(v: &Value) -> Vec<Entry> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let s = |k: &str| e.get(k).and_then(Value::as_str).map(String::from);
            Some(Entry { path: PathBuf::from(s("path")?), last: s("last"), at: e["at"].as_i64().unwrap_or(0), name: s("name") })
        })
        .collect()
}

/// Another computer the page can start tabs on (its host).
pub struct Computer {
    pub name: String,
    pub remote: std::sync::Arc<crate::host::Remote>,
}

/// What another computer answered.
enum Said {
    Info {
        accounts: Vec<Account>,
        default: String,
        folders: Vec<(PathBuf, String)>,
        entries: Vec<Entry>,
        home: PathBuf,
    },
    Dirs {
        dir: PathBuf,
        ok: bool,
        names: Vec<String>,
    },
    Live {
        live: Vec<Live>,
        tabs: Vec<Option<u64>>,
        errors: Vec<String>,
    },
    Found {
        words: String,
        found: Vec<crate::search::Found>,
    },
    Past(Result<Vec<Past>, String>),
    /// The sessions running on a computer that isn't the one picked.
    Elsewhere(Vec<String>),
    Failed(String),
}

/// Another computer picked: its accounts, folders and sessions stand in for this one's (kept
/// to go back to).
struct Away {
    at: usize,
    home_cfg: Config,
    home_entries: Vec<Entry>,
    home_run: crate::running::Shared,
    /// Its home folder (what ~ is there).
    home: PathBuf,
    /// Its host's tab for each of its running sessions that's one.
    host_tabs: HashMap<String, u64>,
    /// A typed path's folder as listed there: the folder, whether it is one, its subfolders.
    dirs: Option<(PathBuf, bool, Vec<String>)>,
    dirs_asked: Option<PathBuf>,
    live_asked: Option<Instant>,
    searching: bool,
    /// Its past conversations are being listed; why they can't be (an older Crud-Code there).
    listing: bool,
    past_error: Option<String>,
    ready: bool,
    error: Option<String>,
}

/// What Enter on a past conversation does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Goes {
    /// Goes to its tab here.
    Tab(usize),
    /// Opens the tab it has on the computer picked.
    HostTab(u64),
    /// Opens a copy: it's running, here or on another computer, and two can't add to one.
    Copy,
    Reopen,
}

/// Where a tab starts on another computer (or which of its host's tabs opens).
pub struct StartOn {
    pub remote: std::sync::Arc<crate::host::Remote>,
    pub account: String,
    pub cwd: String,
    pub resume: Option<String>,
    pub fork: bool,
    pub tab: Option<u64>,
    /// A new scratch chat there (no folder).
    pub scratch: bool,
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
    /// Reopen a past session in a new tab: (its account, its folder, its session id).
    pub resume: Option<(Account, PathBuf, String)>,
    /// A tab on another computer.
    pub start_on: Option<StartOn>,
}

/// The New tab page's tabs: folders to open a session in, past conversations by name (if turned
/// on), the sessions already running on this computer, past conversations by what was said in them, or each account's plan usage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Folders,
    Sessions,
    Running,
    Search,
    Usage,
}

impl View {
    /// The next tab (Ctrl+Tab); `sessions`: the page has a Sessions tab.
    fn next(self, sessions: bool) -> View {
        match self {
            View::Folders if sessions => View::Sessions,
            View::Folders | View::Sessions => View::Running,
            View::Running => View::Search,
            View::Search => View::Usage,
            View::Usage => View::Folders,
        }
    }

    fn label(self) -> &'static str {
        match self {
            View::Folders => "folders",
            View::Sessions => "sessions",
            View::Running => "running",
            View::Search => "search",
            View::Usage => "plan usage",
        }
    }
}

/// How long a plan usage check stays fresh enough not to ask again when the tab opens.
const PLANS_FRESH: std::time::Duration = std::time::Duration::from_secs(60);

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
    /// The sessions running on this computer (shared with the window), and the last change seen.
    run: crate::running::Shared,
    run_gen: u64,
    /// This computer's list has arrived once (the first one lights its first row).
    live_seen: bool,
    /// The running sessions the filter keeps (indexes into the list), and the lit one.
    live_rows: Vec<usize>,
    /// Those rows' sessions, as they were then: the list is replaced when it's read again (a
    /// session gone, one started), and the lit row is found again by its session, not its place.
    live_ids: Vec<String>,
    live_sel: usize,
    /// The lit search result.
    found_sel: usize,
    /// The past conversations the filter keeps (indexes into the list, and their ids: the list
    /// is replaced as it's read), the lit one, and whether it was chosen (else it's the first).
    past_rows: Vec<usize>,
    past_ids: Vec<String>,
    past_sel: usize,
    past_moved: bool,
    /// Sessions running on the other computers: which one's (its index in `computers`).
    elsewhere: HashMap<String, usize>,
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
    /// The user moved the selection (keys, or the mouse moving over a row): until then the top
    /// row ("New scratch chat") stays lit, however the list loads.
    moved: bool,
    /// Where the pointer was last: a window that opens under a resting pointer gets a motion
    /// event without the mouse moving, and that mustn't pick a row.
    ptr: Option<(f32, f32)>,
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
    /// Other computers to start tabs on, and the one picked.
    computers: Vec<Computer>,
    away: Option<Away>,
    said_tx: std::sync::mpsc::Sender<(usize, Said)>,
    said_rx: Receiver<(usize, Said)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    View(View),
    Live(usize),
    Found(usize),
    Past(usize),
    Row(usize),
    Account(usize),
    Browse,
    Back,
    /// 0: this computer; else `computers[i - 1]`.
    Computer(usize),
}

impl Launcher {
    /// `here`: the current tab's account and folder (Enter right away reopens it). `closable`:
    /// there are tabs to go back to. `bin`: the claude binary; `tabs`: the open tabs' sessions.
    #[allow(clippy::too_many_arguments)]
    pub fn new(cfg: &Config, here: Option<(Account, PathBuf)>, closable: bool, wake: Waker, bin: &str, tabs: Vec<(String, usize)>, run: crate::running::Shared, computers: Vec<Computer>) -> Launcher {
        let (said_tx, said_rx) = channel();
        let (tx, rx) = channel();
        let c = cfg.clone();
        let w = wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(gather(&c));
            w();
        });
        let (run_gen, live_seen) = {
            let r = run.borrow();
            (r.version, r.live_loaded)
        };
        let mut l = Launcher {
            view: View::Folders,
            bin: bin.to_string(),
            tabs,
            run_gen,
            live_seen,
            run,
            live_rows: Vec::new(),
            live_ids: Vec::new(),
            live_sel: 0,
            found_sel: 0,
            past_rows: Vec::new(),
            past_ids: Vec::new(),
            past_sel: 0,
            past_moved: false,
            elsewhere: HashMap::new(),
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
            moved: false,
            ptr: None,
            scroll: 0.0,
            follow: true,
            manual: None,
            hits: Vec::new(),
            hover: None,
            list_view: Rect::default(),
            row_h: 1.0,
            computers,
            away: None,
            said_tx,
            said_rx,
        };
        l.refilter();
        if cfg.opens_on_sessions {
            l.show(View::Sessions);
        }
        l
    }

    /// Start tabs on this computer (0) or `computers[i - 1]`: its accounts, folders and sessions.
    pub fn pick_computer(&mut self, i: usize) {
        if self.away.as_ref().map_or(0, |a| a.at + 1) == i || i > self.computers.len() {
            return;
        }
        if let Some(a) = self.away.take() {
            self.cfg = a.home_cfg;
            self.entries = a.home_entries;
            self.run = a.home_run;
        }
        self.manual = None;
        self.browser = None;
        self.query.clear();
        self.sel = 0;
        self.moved = false;
        if i > 0 {
            let mut cfg = self.cfg.clone();
            cfg.accounts.clear();
            cfg.folders.clear();
            self.away = Some(Away {
                at: i - 1,
                home_cfg: std::mem::replace(&mut self.cfg, cfg),
                home_entries: std::mem::take(&mut self.entries),
                home_run: std::mem::replace(&mut self.run, crate::running::Running::shared()),
                home: PathBuf::from("/"),
                host_tabs: HashMap::new(),
                dirs: None,
                dirs_asked: None,
                live_asked: None,
                searching: false,
                listing: false,
                past_error: None,
                ready: false,
                error: None,
            });
            self.ask_away(json!({"op": "launcher"}), |v| {
                let i = crate::place::read_info(&v);
                Said::Info { accounts: i.accounts, default: i.default, folders: i.folders, entries: entries_from_wire(&i.entries), home: i.home }
            });
            if self.view == View::Usage {
                self.view = View::Folders;
            }
        }
        self.run_gen = u64::MAX;
        match self.view {
            View::Running => self.load_live(),
            View::Search => self.search_now(),
            View::Sessions => self.show_past(),
            _ => {}
        }
        self.refilter();
    }

    /// The computer picked, by name (None: this one).
    fn away_name(&self) -> Option<&str> {
        self.away.as_ref().map(|a| self.computers[a.at].name.as_str())
    }

    /// Ask the computer picked something; `read` makes the answer into what the page takes.
    fn ask_away(&self, v: Value, read: impl FnOnce(Value) -> Said + Send + 'static) {
        let Some(a) = &self.away else { return };
        let (tx, wake, at) = (self.said_tx.clone(), self.wake.clone(), a.at);
        self.computers[at].remote.ask(v, move |r| {
            let _ = tx.send((at, r.map_or_else(Said::Failed, read)));
            wake();
        });
    }

    /// Take what the computer picked answered. True if anything changed.
    fn pump_away(&mut self) -> bool {
        let mut changed = false;
        while let Ok((at, said)) = self.said_rx.try_recv() {
            // (Of a computer that isn't the one picked.)
            if let Said::Elsewhere(ids) = said {
                self.elsewhere.retain(|_, c| *c != at);
                self.elsewhere.extend(ids.into_iter().map(|id| (id, at)));
                changed = true;
                continue;
            }
            let Some(a) = self.away.as_mut().filter(|a| a.at == at) else { continue };
            changed = true;
            match said {
                Said::Info { accounts, default, folders, entries, home } => {
                    let mut c = a.home_cfg.clone();
                    (c.accounts, c.default_account, c.folders) = (accounts, default, folders);
                    self.cfg = c;
                    self.entries = entries;
                    a.home = home;
                    a.ready = true;
                    a.error = None;
                    self.refilter();
                }
                Said::Dirs { dir, ok, names } => {
                    a.dirs = Some((dir, ok, names));
                    self.refilter();
                }
                Said::Live { live, tabs, errors } => {
                    a.host_tabs = live.iter().zip(tabs).filter_map(|(l, t)| Some((l.session.clone(), t?))).collect();
                    let mut r = self.run.borrow_mut();
                    (r.live, r.live_errors, r.live_loaded) = (live, errors, true);
                    r.version += 1;
                }
                Said::Found { words, found } => {
                    a.searching = false;
                    let mut r = self.run.borrow_mut();
                    (r.found, r.found_for) = (found, words);
                    r.version += 1;
                }
                Said::Past(r) => {
                    a.listing = false;
                    match r {
                        Ok(past) => {
                            a.past_error = None;
                            let mut r = self.run.borrow_mut();
                            (r.past, r.past_loaded) = (past, true);
                            r.version += 1;
                        }
                        Err(e) => a.past_error = Some(e),
                    }
                }
                // (Taken above.)
                Said::Elsewhere(_) => {}
                Said::Failed(e) => {
                    a.searching = false;
                    a.error = Some(e);
                }
            }
        }
        // Its running sessions, asked again while they show.
        if self.view == View::Running && self.away.as_ref().is_some_and(|a| a.live_asked.is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(4))) {
            self.load_live();
        }
        changed
    }

    /// A path as typed, on the computer picked (~ is its home).
    fn expand(&self, q: &str) -> PathBuf {
        match &self.away {
            Some(a) if q == "~" || q.starts_with("~/") => a.home.join(q.trim_start_matches('~').trim_start_matches('/')),
            Some(_) => PathBuf::from(q),
            None => config::expand(q),
        }
    }

    /// Start with `account` chosen (as if picked with Tab), e.g. from the desktop entry's "New
    /// work tab": on Folders, to pick where.
    pub fn prefer(&mut self, account: &str) {
        self.show(View::Folders);
        self.manual = self.cfg.accounts.iter().position(|a| a.name == account);
    }

    pub fn pump(&mut self) -> bool {
        let mut changed = self.pump_away();
        if let Some(rx) = &self.loading
            && let Ok(v) = rx.try_recv()
        {
            // (This computer's: kept for it while another one is picked.)
            match &mut self.away {
                Some(a) => a.home_entries = v,
                None => self.entries = v,
            }
            self.loading = None;
            self.refilter();
            if std::mem::take(&mut self.browse_pending) {
                self.start_browse();
            }
            changed = true;
        }
        // The running sessions changed (the window takes what arrives).
        let (version, loaded) = {
            let r = self.run.borrow();
            (r.version, r.live_loaded)
        };
        if version != self.run_gen {
            self.run_gen = version;
            // The first list lights its first row.
            let first_load = loaded && !self.live_seen;
            self.live_seen |= loaded;
            self.refilter_live();
            if self.view == View::Sessions {
                self.refilter_past();
            }
            if first_load {
                self.live_sel = 0;
            }
            changed = true;
        }
        if let Some(b) = &mut self.browser {
            changed |= b.pump();
        }
        changed
    }

    /// Ask each account which sessions are running (again).
    fn load_live(&mut self) {
        if let Some(a) = &mut self.away {
            a.live_asked = Some(Instant::now());
            self.ask_away(json!({"op": "running"}), |v| {
                let (live, tabs, errors) = crate::place::read_running(&v);
                Said::Live { live, tabs, errors }
            });
            return;
        }
        self.run.borrow_mut().load_live(&self.bin, &self.cfg.accounts, self.wake.clone());
    }

    /// A running session, by index (None: the list changed since; it's filtered again next).
    fn live(&self, i: usize) -> Option<Live> {
        self.run.borrow().live.get(i).cloned()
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
        match v {
            View::Folders => self.refilter(),
            View::Sessions => self.show_past(),
            View::Running => {
                if !self.run.borrow().live_loaded {
                    self.load_live();
                }
                self.refilter_live();
            }
            View::Search => {
                // Read the conversations now, so the first words typed are found quickly.
                self.found_sel = 0;
                self.search_now();
            }
            View::Usage => {
                // (Plans are the accounts', read here.)
                if self.away.is_some() {
                    self.view = View::Folders;
                    self.pick_computer(0);
                    self.view = View::Usage;
                }
                let at = self.run.borrow().plans_at;
                if at.is_none_or(|t| t.elapsed() > PLANS_FRESH) {
                    self.load_plans();
                }
            }
        }
    }

    /// Search for what's typed (every account's past conversations).
    fn search_now(&mut self) {
        let q = self.query.clone();
        if let Some(a) = &mut self.away {
            a.searching = !q.trim().is_empty();
            if a.searching {
                self.ask_away(json!({"op": "search", "words": q}), |v| {
                    let (words, found) = crate::place::read_search(&v);
                    Said::Found { words, found }
                });
            }
        } else {
            self.run.borrow_mut().search(&q, &self.cfg.accounts, self.wake.clone());
        }
        self.found_sel = 0;
        self.scroll = 0.0;
    }

    /// Enter on a search result: its tab if it's open, a copy if it runs elsewhere, else
    /// reopened in a new tab.
    fn open_found(&mut self) -> LaunchFx {
        let f = {
            let r = self.run.borrow();
            // Not a list for other words (a search still under way).
            if r.found_for.trim() != self.query.trim() {
                return LaunchFx::default();
            }
            r.found.get(self.found_sel).cloned()
        };
        f.map(|f| self.go_on(f.account, f.cwd, f.id)).unwrap_or_default()
    }

    /// The tab after this one.
    fn next_view(&self) -> View {
        self.view.next(self.cfg.sessions_tab)
    }

    /// What Enter does on conversation `id`.
    fn goes(&self, id: &str) -> Goes {
        if let Some(&(_, t)) = self.tabs.iter().find(|(s, _)| s == id) {
            return Goes::Tab(t);
        }
        if let Some(&t) = self.away.as_ref().and_then(|a| a.host_tabs.get(id)) {
            return Goes::HostTab(t);
        }
        let runs = |r: &crate::running::Shared| r.borrow().live.iter().any(|l| l.session == id);
        // (The other computers are asked for the Sessions tab.)
        let elsewhere = || self.away.as_ref().is_some_and(|a| runs(&a.home_run)) || self.elsewhere.contains_key(id);
        if runs(&self.run) || self.view == View::Sessions && elsewhere() { Goes::Copy } else { Goes::Reopen }
    }

    /// Go on with conversation `id`, on its account and in its folder (see `Goes`).
    fn go_on(&self, account: usize, cwd: PathBuf, id: String) -> LaunchFx {
        let goes = self.goes(&id);
        if let Goes::Tab(t) = goes {
            return LaunchFx { switch_to: Some(t), ..LaunchFx::default() };
        }
        let Some(a) = self.cfg.accounts.get(account).cloned() else { return LaunchFx::default() };
        if self.away.is_some() {
            let tab = if let Goes::HostTab(t) = goes { Some(t) } else { None };
            return self.start_on(&a.name, &cwd.to_string_lossy(), Some(id), goes == Goes::Copy, tab);
        }
        if goes == Goes::Copy {
            return LaunchFx { copy: Some((a, cwd, id)), ..LaunchFx::default() };
        }
        LaunchFx { resume: Some((a, cwd, id)), ..LaunchFx::default() }
    }

    /// The Sessions tab, as it opens.
    fn show_past(&mut self) {
        (self.past_sel, self.past_moved) = (0, false);
        self.load_past();
        self.refilter_past();
    }

    /// List the past conversations (again), and what's running (here, and on the other computers).
    fn load_past(&mut self) {
        if let Some(a) = &mut self.away {
            (a.listing, a.past_error) = (true, None);
            let (tx, wake, at) = (self.said_tx.clone(), self.wake.clone(), a.at);
            // (The first time, it reads them all.)
            self.computers[at].remote.ask(json!({"op": "past", "wait": 60}), move |r| {
                let _ = tx.send((at, Said::Past(r.map(|v| crate::place::read_past(&v)))));
                wake();
            });
        } else {
            self.run.borrow_mut().load_past(&self.cfg.accounts, self.wake.clone());
        }
        if self.away.is_some() || !self.run.borrow().live_loaded {
            self.load_live();
        }
        for (at, c) in self.computers.iter().enumerate().filter(|(i, _)| self.away.as_ref().is_none_or(|a| a.at != *i)) {
            let (tx, wake) = (self.said_tx.clone(), self.wake.clone());
            c.remote.ask(json!({"op": "running"}), move |r| {
                // (One that isn't connected says nothing of them.)
                if let Ok(v) = r {
                    let _ = tx.send((at, Said::Elsewhere(crate::place::read_running(&v).0.into_iter().map(|l| l.session).collect())));
                    wake();
                }
            });
        }
    }

    /// The past conversations the filter keeps: the one chosen stays lit wherever it goes, else
    /// the first is.
    fn refilter_past(&mut self) {
        let keep = self.past_ids.get(self.past_sel).filter(|_| self.past_moved).cloned();
        let r = self.run.borrow();
        self.past_rows = crate::sessions::matching(&r.past, &self.query);
        self.past_ids = self.past_rows.iter().map(|&i| r.past[i].id.clone()).collect();
        let at = keep.and_then(|k| self.past_ids.iter().position(|id| *id == k));
        (self.past_sel, self.past_moved) = (at.unwrap_or(0), at.is_some());
    }

    /// What's typed on the Sessions tab changed: from the top.
    fn find_past(&mut self) {
        self.past_moved = false;
        self.refilter_past();
        (self.scroll, self.follow) = (0.0, true);
    }

    /// The lit past conversation (by its id: the list may have changed since it was filtered).
    fn lit_past(&self) -> Option<Past> {
        let id = self.past_ids.get(self.past_sel)?;
        self.run.borrow().past.iter().find(|p| p.id == *id).cloned()
    }

    /// Enter on a past conversation (one whose folder is gone can't go on).
    fn open_past(&mut self) -> LaunchFx {
        self.lit_past().filter(|p| !p.gone).map(|p| self.go_on(p.account, p.cwd, p.id)).unwrap_or_default()
    }

    fn load_plans(&mut self) {
        self.run.borrow_mut().load_plans(&self.cfg, &self.bin, self.wake.clone());
    }

    /// The tab a running session is open in, if it's one of Crud-Code's.
    fn tab_of(&self, l: &Live) -> Option<usize> {
        self.tabs.iter().find(|(s, _)| *s == l.session).map(|t| t.1)
    }

    fn refilter_live(&mut self) {
        let run = self.run.clone();
        let run = run.borrow();
        let q = self.query.trim().to_lowercase();
        let keep = self.live_ids.get(self.live_sel).cloned();
        let mut scored: Vec<(i64, usize)> = run
            .live
            .iter()
            .enumerate()
            // This window's own engines show only as their tabs.
            .filter(|(_, l)| !run.is_ours(l) || self.tab_of(l).is_some())
            .filter_map(|(i, l)| {
                let base = if l.name.is_empty() { l.cwd.file_name().map(|b| b.to_string_lossy().to_lowercase()).unwrap_or_default() } else { l.name.to_lowercase() };
                fuzzy(&q, &format!("{} {}", base, tilde(&l.cwd).to_lowercase()), &base).map(|s| (s, i))
            })
            .collect();
        if !q.is_empty() {
            scored.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), std::cmp::Reverse(run.live[i].started)));
        }
        self.live_rows = scored.into_iter().map(|(_, i)| i).collect();
        self.live_ids = self.live_rows.iter().map(|&i| run.live[i].session.clone()).collect();
        self.live_sel = keep.and_then(|k| self.live_ids.iter().position(|s| *s == k)).unwrap_or(0);
        self.scroll = 0.0;
        self.follow = true;
    }

    /// Enter on a row: the session's tab, or a copy of it here.
    fn open_live(&mut self) -> LaunchFx {
        let Some(l) = self.live_rows.get(self.live_sel).and_then(|&i| self.live(i)) else { return LaunchFx::default() };
        let l = &l;
        if let Some(t) = self.tab_of(l) {
            return LaunchFx { switch_to: Some(t), ..LaunchFx::default() };
        }
        let Some(a) = self.cfg.accounts.get(l.account) else { return LaunchFx::default() };
        if let Some(w) = &self.away {
            let tab = w.host_tabs.get(&l.session).copied();
            return self.start_on(&a.name, &l.cwd.to_string_lossy(), Some(l.session.clone()), tab.is_none(), tab);
        }
        LaunchFx { copy: Some((a.clone(), l.cwd.clone(), l.session.clone())), ..LaunchFx::default() }
    }

    /// A tab on the computer picked: `tab`, its host's, or one started there.
    fn start_on(&self, account: &str, cwd: &str, resume: Option<String>, fork: bool, tab: Option<u64>) -> LaunchFx {
        let Some(a) = &self.away else { return LaunchFx::default() };
        let remote = self.computers[a.at].remote.clone();
        LaunchFx { start_on: Some(StartOn { remote, account: account.to_string(), cwd: cwd.to_string(), resume, fork, tab, scratch: false }), ..LaunchFx::default() }
    }

    pub fn animating(&self) -> bool {
        false
    }

    /// A view that shows what's running is.
    pub fn showing_running(&self) -> bool {
        matches!(self.view, View::Running | View::Sessions)
    }

    /// The folder browser is open.
    pub fn browsing(&self) -> bool {
        self.browser.is_some()
    }

    /// Nothing is still loading (the folders, the running sessions).
    pub fn settled(&self) -> bool {
        self.loading.is_none()
            && !self.run.borrow().live_loading()
            && !(self.view == View::Sessions && self.run.borrow().past_loading())
            && !self.browser.as_ref().is_some_and(|b| b.loading())
            && self.away.as_ref().is_none_or(|a| a.ready || a.error.is_some())
    }

    /// The folder a typed path names (`~/x`, `/x`), if the query is one.
    fn typed_path(&self) -> Option<(PathBuf, String)> {
        let q = self.query.trim();
        if !(q.starts_with('/') || q.starts_with('~')) {
            return None;
        }
        let full = self.expand(q);
        if q.ends_with('/') {
            return Some((full, String::new()));
        }
        let parent = full.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"));
        let base = full.file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
        Some((parent, base))
    }

    fn refilter(&mut self) {
        // A row the user picked stays picked as the list reloads.
        let keep = self.rows.get(self.sel).filter(|_| self.moved).map(|r| r.path.clone());
        self.rows.clear();
        // Another computer's: nothing until it's said what it has.
        if self.away.as_ref().is_some_and(|a| !a.ready) {
            return;
        }
        if let Some((dir, base)) = self.typed_path()
            && self.away.is_some()
        {
            // The same, from that computer's listing (asked for when the folder changes).
            let full = self.expand(self.query.trim());
            let listed = self.away.as_ref().and_then(|a| a.dirs.clone()).filter(|(d, _, _)| *d == dir);
            if listed.is_none() && self.away.as_ref().is_some_and(|a| a.dirs_asked.as_ref() != Some(&dir)) {
                if let Some(a) = &mut self.away {
                    a.dirs_asked = Some(dir.clone());
                }
                let asked = dir.clone();
                self.ask_away(json!({"op": "ls", "path": dir}), move |v| {
                    let (ok, names) = crate::place::read_dirs(&v);
                    Said::Dirs { dir: asked, ok, names }
                });
            }
            if let Some((_, ok, names)) = listed {
                let lb = base.to_lowercase();
                if ok && (base.is_empty() || names.contains(&base)) {
                    self.rows.push(Row { path: full.clone(), last: None, at: None, scratch: false, name: None });
                }
                self.rows.extend(names.iter().filter(|n| (!n.starts_with('.') || lb.starts_with('.')) && n.to_lowercase().starts_with(&lb) && **n != base).take(200).map(|n| Row {
                    path: dir.join(n),
                    last: None,
                    at: None,
                    scratch: false,
                    name: None,
                }));
            }
        } else if let Some((dir, base)) = self.typed_path() {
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
            // A scratch chat is always on offer (and found by typing "scratch"), here.
            if q.is_empty() || fuzzy(&q, "scratch chat", "scratch").is_some() {
                self.rows.push(Row { path: crate::scratch::dir(), last: None, at: None, scratch: true, name: None });
            }
            let mut scored: Vec<(i64, usize)> = Vec::new();
            // The current tab's folder leads when nothing's typed.
            let here = self.here.as_ref().map(|(_, p)| p.clone()).filter(|_| self.away.is_none());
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
        // Otherwise the top row: "New scratch chat" with nothing typed, the best match with.
        self.sel = keep.and_then(|k| self.rows.iter().position(|r| r.path == k)).filter(|_| self.query.is_empty()).unwrap_or(0);
        self.scroll = 0.0;
        self.follow = true;
    }

    /// Ctrl+N: a scratch chat, on the account picked with Tab, else the default one.
    fn scratch(&self) -> LaunchFx {
        let i = self.manual.unwrap_or_else(|| self.cfg.accounts.iter().position(|a| a.name == self.cfg.default_account).unwrap_or(0));
        self.scratch_on(i)
    }

    /// A scratch chat on account `i`, on the computer picked.
    fn scratch_on(&self, i: usize) -> LaunchFx {
        let Some(a) = self.cfg.accounts.get(i) else { return LaunchFx::default() };
        if self.away.is_some() {
            let mut fx = self.start_on(&a.name, "", None, false, None);
            if let Some(s) = fx.start_on.as_mut() {
                s.scratch = true;
            }
            return fx;
        }
        LaunchFx { scratch: Some(a.clone()), ..LaunchFx::default() }
    }

    /// The account a row would open with: Tab's pick, else the folder mapping, else the account
    /// last used there, else the default. (A scratch chat: the pick, else the default.)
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
        let Some(a) = self.cfg.accounts.get(self.account_for_row(r)).cloned() else { return LaunchFx::default() };
        if r.scratch {
            return self.scratch_on(self.account_for_row(r));
        }
        if self.away.is_some() {
            return self.start_on(&a.name, &r.path.to_string_lossy(), None, false, None);
        }
        LaunchFx { open: Some((a, r.path.clone())), ..LaunchFx::default() }
    }

    fn cycle_account(&mut self, back: bool) {
        let n = self.cfg.accounts.len();
        if n == 0 {
            return;
        }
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
        let on = self.away_name().map(String::from);
        let title = on.as_ref().map_or_else(|| "Session".to_string(), |c| format!("Session on {c}"));
        d.text(x0, y + th / 2.0, &title, TITLE, true, l.fg);
        let sub_y = y + th + d.u(12.0);
        let sub = match (self.view, &on) {
            (View::Folders, None) => "Pick a folder to work in, or a scratch chat. The account follows the folder.".to_string(),
            (View::Folders, Some(c)) => format!("Pick a folder on {c} to work in. The account follows the folder."),
            (View::Sessions, None) => "Go on with a past conversation, on any account, in the folder it was in.".to_string(),
            (View::Sessions, Some(c)) => format!("Go on with a past conversation on {c}, on any account, in the folder it was in."),
            (View::Running, None) => "Claude sessions running on this computer, on each account.".to_string(),
            (View::Running, Some(c)) => format!("Claude sessions running on {c}, on each account."),
            (View::Search, None) => "Find a past conversation, on any account, by what was said in it.".to_string(),
            (View::Search, Some(c)) => format!("Find a past conversation on {c}, on any account, by what was said in it."),
            (View::Usage, _) => "How much of each account's plan is used, and when it resets.".to_string(),
        };
        d.text(x0, sub_y, &sub, BODY, false, l.dim);
        let bh = d.u(36.0);
        let mut bx = x1;
        for (label, hit, kind) in [("Browse…", Hit::Browse, Btn::Normal), ("Back", Hit::Back, Btn::Flat)] {
            if hit == Hit::Back && !self.closable || hit == Hit::Browse && (self.view != View::Folders || self.away.is_some()) {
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
        for (label, v) in [("Folders", View::Folders), ("Sessions", View::Sessions), ("Running", View::Running), ("Search", View::Search), ("Plan usage", View::Usage)] {
            if v == View::Sessions && !self.cfg.sessions_tab {
                continue;
            }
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
        // Which computer: this one, or another's host (right of the tabs).
        if !self.computers.is_empty() && self.view != View::Usage {
            let picked = self.away.as_ref().map_or(0, |a| a.at + 1);
            let names: Vec<String> = std::iter::once("This computer".to_string()).chain(self.computers.iter().map(|c| c.name.clone())).collect();
            let widths: Vec<f32> = names.iter().enumerate().map(|(i, n)| d.chip_rect(0.0, 0.0, false, n, i == picked, 0.0).w).collect();
            let mut cx = x1 - widths.iter().sum::<f32>() - d.u(8.0) * (widths.len() - 1) as f32;
            for (i, n) in names.iter().enumerate() {
                let r = d.chip(cx, ty, None, n, i == picked, l.accent);
                self.hits.push((r, Hit::Computer(i)));
                cx = r.r() + d.u(8.0);
            }
        }
        d.row_line(x0, x1, ty + d.u(19.0));
        y = ty + d.u(19.0) + d.u(18.0);
        match self.view {
            View::Running => return self.draw_running(d, area, x0, x1, y),
            View::Usage => return self.draw_usage(d, area, x0, x1, y),
            View::Search => return self.draw_search(d, area, x0, x1, y),
            View::Sessions => return self.draw_past(d, area, x0, x1, y),
            View::Folders => {}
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
            let msg = if let Some(a) = &self.away {
                match (&a.error, a.ready) {
                    (Some(e), _) => format!("Can't reach {}: {e}", self.computers[a.at].name),
                    (None, false) => format!("Asking {}…", self.computers[a.at].name),
                    (None, true) if self.query.is_empty() => "No recent folders there yet. Type a path: ~/… or /…".to_string(),
                    _ => "Nothing matches.".to_string(),
                }
            } else if self.loading.is_some() {
                "Reading your recent folders…".to_string()
            } else if self.query.is_empty() {
                "No recent folders yet. Type a path, or Browse.".to_string()
            } else {
                "Nothing matches.".to_string()
            };
            let msg = d.fit(&msg, BODY, false, view.w - d.u(36.0));
            d.text(view.x + d.u(18.0), view.y + row_h / 2.0, &msg, BODY, false, l.dim);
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
        let mut hints = vec![("Enter", "open"), ("Tab", "account"), ("↑ ↓", "move")];
        if self.away.is_none() {
            hints.push(("Ctrl+O", "browse"));
        }
        hints.push(("Ctrl+N", "scratch"));
        if !self.computers.is_empty() {
            hints.push(("Ctrl+E", "computer"));
        }
        hints.push(("Ctrl+Tab", self.next_view().label()));
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        hints.push(("F1", "all keys"));
        d.key_hints(x0, hy, &hints, x1 - d.u(90.0));
        if !self.rows.is_empty() {
            d.text_right(x1, hy, &format!("{} of {}", self.sel + 1, self.rows.len()), SMALL, false, l.faint);
        }
    }

    /// The "Running" tab, from `y` down: a titled card of this computer's sessions, scrolled, and
    /// why an account couldn't list its own under it.
    fn draw_running(&mut self, d: &mut Desk, area: Rect, x0: f32, x1: f32, mut y: f32) {
        let l = d.look;
        let w = x1 - x0;
        let fr = Rect::new(x0, y, w, d.u(42.0));
        d.field(fr, &self.query, "Type to filter by name or folder", true, Some(self.query.chars().count()));
        y = fr.b() + d.u(14.0);
        let hint_h = d.u(40.0);
        let view = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        self.list_view = view;
        let row_h = d.u(54.0);
        self.row_h = row_h;
        let (title_h, gap, edge) = (d.u(30.0), d.u(18.0), d.u(1.0));
        let n = self.live_rows.len();
        let nothing = !self.query.is_empty();
        // (title, its rows, what an empty card says)
        let away = self.away.as_ref().map(|a| (self.computers[a.at].name.clone(), a.error.clone(), self.run.borrow().live_loaded));
        let here = match &away {
            Some((name, Some(e), _)) => format!("Can't reach {name}: {e}"),
            Some((_, None, false)) => "Looking for running sessions…".to_string(),
            Some(_) if nothing => "Nothing matches.".to_string(),
            Some((name, None, true)) => format!("No Claude sessions are running on {name}."),
            None if self.run.borrow().live_loading() => "Looking for running sessions…".to_string(),
            None if nothing => "Nothing matches.".to_string(),
            None => "No Claude sessions are running on this computer.".to_string(),
        };
        let title = match (&away, &self.host) {
            (Some((name, _, _)), _) => name.clone(),
            (None, Some(h)) => format!("This computer · {h}"),
            (None, None) => "This computer".to_string(),
        };
        let groups: Vec<(String, Vec<usize>, String)> = vec![(title, (0..n).collect(), here.to_string())];
        // Each group's card: (its top, its height), from the top of the column.
        let mut cards = Vec::new();
        let mut at = 0.0;
        for (_, rows, _) in &groups {
            let h = rows.len().max(1) as f32 * row_h + 2.0 * edge;
            cards.push((at + title_h, h));
            at += title_h + h + gap;
        }
        let errs = self.run.borrow().live_errors.clone();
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
                let empty = d.fit(empty, BODY, false, card.w - d.u(36.0));
                d.text(card.x + d.u(18.0), card.y + edge + row_h / 2.0, &empty, BODY, false, l.dim);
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
        let enter = match self.live_rows.get(self.live_sel).and_then(|&i| self.live(i)) {
            Some(l) if self.tab_of(&l).is_some() => "go to its tab",
            Some(l) if self.away.as_ref().is_some_and(|a| a.host_tabs.contains_key(&l.session)) => "open its tab",
            _ if self.away.is_some() => "open a copy there",
            _ => "open a copy here",
        };
        let mut hints = vec![("Enter", enter), ("↑ ↓", "move"), ("Ctrl+R", "refresh"), ("Ctrl+Tab", self.next_view().label())];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        hints.push(("F1", "all keys"));
        d.key_hints(x0, hy, &hints, x1);
    }

    /// The "Plan usage" tab, from `y` down: a card per account, a bar per limit, and when the
    /// check was.
    fn draw_usage(&mut self, d: &mut Desk, area: Rect, x0: f32, x1: f32, y: f32) {
        let l = d.look;
        let w = x1 - x0;
        let hint_h = d.u(40.0);
        let view = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        self.list_view = view;
        let (plans, at, loading) = {
            let r = self.run.borrow();
            (r.plans.clone(), r.plans_at, r.plans_loading())
        };
        let (title_h, gap, edge, row_h) = (d.u(30.0), d.u(18.0), d.u(1.0), d.u(48.0));
        self.row_h = row_h;
        let n = self.cfg.accounts.len();
        let plan_of = |i: usize| plans.iter().find(|p| p.account == i);
        let rows = |i: usize| plan_of(i).map_or(1, |p| p.windows.len().max(1));
        let foot_h = d.u(46.0);
        let total: f32 = (0..n).map(|i| title_h + rows(i) as f32 * row_h + 2.0 * edge + gap).sum::<f32>() + foot_h;
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        d.clip(Some(view));
        let mut top = view.y - self.scroll;
        let pad = d.u(18.0);
        for i in 0..n {
            let a = &self.cfg.accounts[i];
            let p = plan_of(i);
            // The title: the account's dot, its name, its plan.
            let ty = top + d.u(12.0);
            let c = self.colour(i, d);
            let rdot = d.u(5.0);
            d.fill(Rect::new(x0 + d.u(2.0), ty - rdot, rdot * 2.0, rdot * 2.0), rdot, c);
            let nx = x0 + d.u(2.0) + rdot * 2.0 + d.u(10.0);
            let nw = d.text(nx, ty, &a.name, BODY, true, l.fg);
            if let Some(p) = p.filter(|p| !p.plan.is_empty()) {
                let team = ["Team", "Enterprise"].iter().any(|k| p.plan.contains(k)) && !p.org.is_empty();
                let what = if team { format!("{} · {}", p.plan, p.org) } else { p.plan.clone() };
                let what = d.fit(&what, BODY, false, x1 - nx - nw - d.u(12.0));
                d.text(nx + nw + d.u(10.0), ty, &what, BODY, false, l.dim);
            }
            let card = Rect::new(x0, top + title_h, w, rows(i) as f32 * row_h + 2.0 * edge);
            d.card(card);
            let windows = p.map(|p| p.windows.clone()).unwrap_or_default();
            if windows.is_empty() {
                let say = match p.and_then(|p| p.error.clone()) {
                    Some(e) => format!("Couldn't check: {e}"),
                    None if loading => "Checking…".to_string(),
                    None => "Not checked yet: Ctrl+R checks.".to_string(),
                };
                let say = d.fit(&say, BODY, false, card.w - 2.0 * pad);
                d.text(card.x + pad, card.y + edge + row_h / 2.0, &say, BODY, false, l.dim);
            }
            let label_w = d.u(170.0);
            for (k, (label, win)) in windows.iter().enumerate() {
                let ry = card.y + edge + k as f32 * row_h;
                let cy = ry + row_h / 2.0;
                if k > 0 {
                    d.row_line(card.x + pad, card.r() - pad, ry);
                }
                let label = d.fit(label, BODY, false, label_w - d.u(10.0));
                d.text(card.x + pad, cy, &label, BODY, false, l.fg);
                let pct = (win.used * 100.0).clamp(0.0, 999.0);
                let col = if pct > 85.0 {
                    l.err
                } else if pct > 60.0 {
                    l.warn
                } else {
                    l.ok
                };
                // Fixed columns, so the figures line up from row to row and card to card.
                let reset = if win.resets_at > 0 { format!("resets in {}", crate::session::until(win.resets_at)) } else { String::new() };
                let rx = card.r() - pad - d.width("resets in 00d 00h", SMALL, false);
                d.text(rx, cy, &reset, SMALL, false, l.faint);
                let pct_s = format!("{pct:.0}%");
                let pw = d.width("100%", BODY, true);
                let px = rx - d.u(20.0) - pw;
                d.text_right(px + pw, cy, &pct_s, BODY, true, col);
                let (bx0, bx1) = (card.x + pad + label_w, px - d.u(16.0));
                if bx1 - bx0 > d.u(40.0) {
                    let bh = d.u(8.0);
                    let track = Rect::new(bx0, cy - bh / 2.0, bx1 - bx0, bh);
                    d.fill(track, bh / 2.0, l.switch_off);
                    let fw = (track.w * (pct as f32 / 100.0).clamp(0.0, 1.0)).max(if pct > 0.0 { bh } else { 0.0 });
                    if fw > 0.0 {
                        d.fill(Rect::new(track.x, track.y, fw, bh), bh / 2.0, col);
                    }
                }
            }
            top = card.b() + gap;
        }
        // When, and what checking does.
        let when = match at {
            _ if loading => "Checking now…".to_string(),
            Some(t) if t.elapsed().as_secs() < 60 => "Checked just now.".to_string(),
            Some(t) => format!("Checked {} min ago.", t.elapsed().as_secs() / 60),
            None => String::new(),
        };
        let note = format!("{when} Checking starts each account's Claude Code for a moment, with no prompt: it uses none of the plan.");
        for (k, line) in d.wrap(note.trim(), SMALL, false, w - d.u(4.0)).iter().take(2).enumerate() {
            d.text(x0 + d.u(2.0), top + d.u(4.0) + k as f32 * d.u(20.0), line, SMALL, false, l.faint);
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);

        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let mut hints = vec![("Ctrl+R", "check again"), ("Ctrl+Tab", self.next_view().label())];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        hints.push(("F1", "all keys"));
        d.key_hints(x0, hy, &hints, x1);
    }

    /// The "Search" tab, from `y` down: the words, then a card of the conversations that have them.
    fn draw_search(&mut self, d: &mut Desk, area: Rect, x0: f32, x1: f32, mut y: f32) {
        let l = d.look;
        let w = x1 - x0;
        let fr = Rect::new(x0, y, w, d.u(42.0));
        d.field(fr, &self.query, "Words from a conversation: what you asked, or what Claude said", true, Some(self.query.chars().count()));
        y = fr.b() + d.u(14.0);
        let hint_h = d.u(40.0);
        let view = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        self.list_view = view;
        let row_h = d.u(78.0);
        self.row_h = row_h;
        let edge = d.u(1.0);
        let (found, found_for, searching) = {
            let r = self.run.borrow();
            (r.found.clone(), r.found_for.clone(), r.searching() || self.away.as_ref().is_some_and(|a| a.searching))
        };
        // What's shown is for the words typed (an older answer is cleared as they change).
        let found = if found_for.trim() == self.query.trim() && !self.query.trim().is_empty() { found } else { Vec::new() };
        let n = found.len();
        self.found_sel = self.found_sel.min(n.saturating_sub(1));
        let total = n.max(1) as f32 * row_h + 2.0 * edge;
        if self.follow && n > 0 {
            let top = self.found_sel as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h + 2.0 * edge > self.scroll + view.h {
                self.scroll = top + row_h + 2.0 * edge - view.h;
            }
            self.follow = false;
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        let card = Rect::new(x0, view.y - self.scroll, w, total);
        d.clip(Some(view));
        d.card(card);
        if n == 0 {
            let say = if self.query.trim().is_empty() {
                "Type words from a conversation. Every account's are searched: what was typed, and what Claude wrote back."
            } else if searching {
                "Searching… (the first search reads every conversation, which takes a few seconds)"
            } else {
                "No conversation has all of those words."
            };
            let say = d.fit(say, BODY, false, card.w - d.u(36.0));
            d.text(card.x + d.u(18.0), card.y + edge + row_h / 2.0, &say, BODY, false, l.dim);
        }
        for (k, f) in found.iter().enumerate() {
            let rr = Rect::new(card.x + edge, card.y + edge + k as f32 * row_h, card.w - 2.0 * edge, row_h);
            if rr.b() < view.y || rr.y > view.b() {
                continue;
            }
            self.draw_found(d, rr, f, k, k == 0, k + 1 == n);
            self.hits.push((rr.and(&view), Hit::Found(k)));
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);
        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let enter = match found.get(self.found_sel) {
            Some(f) if self.tabs.iter().any(|(s, _)| *s == f.id) => "go to its tab",
            Some(f) if self.run.borrow().live.iter().any(|l| l.session == f.id) => "open a copy (it's running)",
            _ => "reopen it in a new tab",
        };
        let mut hints = vec![("Enter", enter), ("↑ ↓", "move"), ("Ctrl+Tab", self.next_view().label())];
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        hints.push(("F1", "all keys"));
        d.key_hints(x0, hy, &hints, x1);
    }

    /// One search result, in `rr`: its name and when, the words in context, its account and folder.
    fn draw_found(&mut self, d: &mut Desk, rr: Rect, f: &crate::search::Found, k: usize, first: bool, last: bool) {
        let l = d.look;
        let sel = k == self.found_sel;
        let rad = d.u(11.0);
        if sel {
            d.fill(rr, if first || last { rad } else { 0.0 }, l.sel);
            if first && !last {
                d.fill(Rect::new(rr.x, rr.y + rr.h / 2.0, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
            if last && !first {
                d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
        } else if !last && k + 1 != self.found_sel {
            d.row_line(rr.x + d.u(18.0), rr.r() - d.u(18.0), rr.b() - d.u(1.0));
        }
        let pad = d.u(18.0);
        let (x, right) = (rr.x + pad, rr.r() - pad);
        let (y1, y2, y3) = (rr.y + d.u(20.0), rr.y + d.u(40.0), rr.y + d.u(59.0));
        // Its name, and how long ago.
        let ms = f.modified.duration_since(SystemTime::UNIX_EPOCH).map(|t| t.as_millis() as i64).unwrap_or(0);
        let when = if ms > 0 { ago(ms) } else { String::new() };
        let wx = d.text_right(right, y1, &when, SMALL, false, l.faint);
        let name = d.fit(&f.label, BODY, true, wx - x - d.u(16.0));
        d.text(x, y1, &name, BODY, true, l.fg);
        // The words in context: what's before them kept short, so they show.
        let room = right - x;
        let (a, b) = (f.at.0.min(f.snippet.len()), f.at.1.min(f.snippet.len()));
        let (before, mid, after) = (&f.snippet[..a], &f.snippet[a..b], &f.snippet[b..]);
        let text_c = if sel { l.fg } else { l.dim };
        let before = if d.width(before, SMALL, false) > room * 0.4 { d.fit_start(before, SMALL, false, room * 0.4) } else { before.to_string() };
        let mut sx = x + d.text(x, y2, &before, SMALL, false, text_c);
        let mid = d.fit(mid, SMALL, true, right - sx);
        sx += d.text(sx, y2, &mid, SMALL, true, l.accent);
        if right - sx > d.u(20.0) {
            let after = d.fit(after, SMALL, false, right - sx);
            d.text(sx, y2, &after, SMALL, false, text_c);
        }
        // Where: the account (its colour) and the folder; how many messages have the words.
        let c = self.colour(f.account, d);
        let rdot = d.u(4.0);
        d.fill(Rect::new(x, y3 - rdot, rdot * 2.0, rdot * 2.0), rdot, c);
        let account = self.cfg.accounts.get(f.account).map(|a| a.name.clone()).unwrap_or_default();
        let mut wh = format!("{account} · {}", if f.cwd.as_os_str().is_empty() { "?".to_string() } else { tilde(&f.cwd) });
        if f.hits > 1 {
            wh.push_str(&format!(" · {} messages have the words", f.hits));
        }
        let wh = d.fit_start(&wh, SMALL, false, right - x - rdot * 2.0 - d.u(8.0));
        d.text(x + rdot * 2.0 + d.u(8.0), y3, &wh, SMALL, false, l.faint);
    }

    /// Keys on the "Search" tab.
    fn key_search(&mut self, k: Key, m: Mods) -> LaunchFx {
        let n = self.run.borrow().found.len();
        match k {
            Key::Enter => return self.open_found(),
            Key::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.search_now();
                } else if self.closable {
                    return LaunchFx { close: true, ..LaunchFx::default() };
                }
            }
            Key::Tab if m.ctrl => self.show(self.next_view()),
            Key::Up => self.found_sel = self.found_sel.saturating_sub(1),
            Key::Down => self.found_sel = (self.found_sel + 1).min(n.saturating_sub(1)),
            Key::PgUp => self.found_sel = self.found_sel.saturating_sub(self.page()),
            Key::PgDown => self.found_sel = (self.found_sel + self.page()).min(n.saturating_sub(1)),
            Key::Home if m.ctrl => self.found_sel = 0,
            Key::End if m.ctrl => self.found_sel = n.saturating_sub(1),
            Key::Backspace => {
                self.query.pop();
                self.search_now();
            }
            Key::Char('u') if m.ctrl => {
                self.query.clear();
                self.search_now();
            }
            _ => {}
        }
        self.follow = true;
        LaunchFx::default()
    }

    /// The list's filter changed: what it keeps, in the view shown.
    fn refilter_shown(&mut self) {
        match self.view {
            View::Folders => self.refilter(),
            View::Sessions => self.find_past(),
            _ => self.refilter_live(),
        }
    }

    /// The "Sessions" tab, from `y` down.
    fn draw_past(&mut self, d: &mut Desk, area: Rect, x0: f32, x1: f32, mut y: f32) {
        let l = d.look;
        let w = x1 - x0;
        let fr = Rect::new(x0, y, w, d.u(42.0));
        d.field(fr, &self.query, "Type to filter by name or folder", true, Some(self.query.chars().count()));
        y = fr.b() + d.u(14.0);
        let hint_h = d.u(40.0);
        let card = Rect::new(x0, y, w, (area.b() - hint_h - d.u(10.0) - y).max(d.u(60.0)));
        d.card(card);
        let view = card.inset(d.u(1.0), d.u(1.0));
        self.list_view = view;
        let row_h = d.u(54.0);
        self.row_h = row_h;
        let n = self.past_rows.len();
        let total = n as f32 * row_h;
        if self.follow {
            let top = self.past_sel as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + view.h {
                self.scroll = top + row_h - view.h;
            }
            self.follow = false;
        }
        self.scroll = self.scroll.clamp(0.0, (total - view.h).max(0.0));
        if n == 0 {
            let (any, reading) = {
                let r = self.run.borrow();
                (!r.past.is_empty(), self.away.as_ref().map_or(r.past_loading(), |a| a.listing))
            };
            let say = match &self.away {
                Some(Away { past_error: Some(e), .. }) => e.clone(),
                Some(Away { at, error: Some(e), .. }) => format!("Can't reach {}: {e}", self.computers[*at].name),
                _ if any => "Nothing matches. The Search tab finds words said in a conversation.".to_string(),
                _ if reading => "Reading your conversations… (the first time takes a few seconds)".to_string(),
                _ => "No past conversations yet.".to_string(),
            };
            let say = d.fit(&say, BODY, false, view.w - d.u(36.0));
            d.text(view.x + d.u(18.0), view.y + row_h / 2.0, &say, BODY, false, l.dim);
        }
        d.clip(Some(view));
        let first = (self.scroll / row_h).floor() as usize;
        let shown = first..(first + (view.h / row_h).ceil() as usize + 1).min(n);
        let rows: Vec<(usize, Past)> = {
            let r = self.run.borrow();
            shown.filter_map(|k| Some((k, r.past.get(self.past_rows[k])?.clone()))).collect()
        };
        for (k, p) in rows {
            let rr = Rect::new(view.x, view.y + k as f32 * row_h - self.scroll, view.w, row_h);
            self.draw_past_row(d, rr, &p, k);
            self.hits.push((rr.and(&view), Hit::Past(k)));
        }
        d.clip(None);
        d.scrollbar(view, total, view.h, self.scroll);

        let hy = area.b() - hint_h / 2.0 - d.u(4.0);
        let mut hints = Vec::new();
        if let Some(p) = self.lit_past().filter(|p| !p.gone) {
            hints.push((
                "Enter",
                match self.goes(&p.id) {
                    Goes::Tab(_) => "go to its tab",
                    Goes::HostTab(_) => "open its tab",
                    Goes::Copy => "open a copy (it's running)",
                    Goes::Reopen => "go on with it",
                },
            ));
        }
        hints.extend([("↑ ↓", "move"), ("Ctrl+N", "scratch"), ("Ctrl+R", "refresh")]);
        if !self.computers.is_empty() {
            hints.push(("Ctrl+E", "computer"));
        }
        hints.push(("Ctrl+Tab", self.next_view().label()));
        hints.push(if self.closable { ("Esc", "back") } else { ("Ctrl+Q", "quit") });
        hints.push(("F1", "all keys"));
        d.key_hints(x0, hy, &hints, x1 - d.u(90.0));
        if n > 0 {
            d.text_right(x1, hy, &format!("{} of {n}", self.past_sel + 1), SMALL, false, l.faint);
        }
    }

    /// Past conversation `p`, the `k`-th row, in `rr`: its name, its account and folder, when it
    /// was last used, and where it's open if it is.
    fn draw_past_row(&self, d: &mut Desk, rr: Rect, p: &Past, k: usize) {
        let l = d.look;
        let (sel, top, bottom) = (k == self.past_sel, k == 0, k + 1 == self.past_rows.len());
        if sel {
            d.fill(rr, if top || bottom { d.u(11.0) } else { 0.0 }, l.sel);
            // Square the corners that aren't the card's.
            if top && !bottom {
                d.fill(Rect::new(rr.x, rr.y + rr.h / 2.0, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
            if bottom && !top {
                d.fill(Rect::new(rr.x, rr.y, rr.w, rr.h / 2.0), 0.0, l.sel);
            }
        } else if !bottom && k + 1 != self.past_sel {
            d.row_line(rr.x + d.u(46.0), rr.r(), rr.b() - d.u(1.0));
        }
        let pad = d.u(18.0);
        let (tx, right) = (rr.x + pad + d.u(28.0), rr.r() - pad);
        d.fill(Rect::new(rr.x + pad, rr.cy() - d.u(5.0), d.u(10.0), d.u(10.0)), d.u(5.0), self.colour(p.account, d));
        let (badge, bc) = match self.goes(&p.id) {
            Goes::Tab(t) => (format!("tab {}", t + 1), l.accent),
            Goes::HostTab(_) => ("open there".to_string(), l.accent),
            Goes::Copy => (self.elsewhere.get(&p.id).map_or_else(|| "running".to_string(), |&c| format!("running on {}", self.computers[c].name)), l.fg),
            Goes::Reopen if p.gone => ("its folder is gone".to_string(), l.faint),
            Goes::Reopen => (String::new(), l.faint),
        };
        let when = ago(p.modified.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_millis() as i64).max(1));
        let wx = d.text_right(right, if badge.is_empty() { rr.cy() } else { rr.cy() + d.u(10.0) }, &when, SMALL, false, l.faint);
        let bx = if badge.is_empty() { right } else { d.text_right(right, rr.cy() - d.u(9.0), &badge, SMALL, true, bc) };
        let room = bx.min(wx) - tx - d.u(16.0);
        let name = d.fit(&p.label, BODY, true, room);
        d.text(tx, rr.cy() - d.u(9.0), &name, BODY, true, if p.gone { l.dim } else { l.fg });
        let account = self.cfg.accounts.get(p.account).map_or("", |a| a.name.as_str());
        let sub = format!("{account} · {}", if p.scratch { "scratch chat".to_string() } else { tilde(&p.cwd) });
        let sub = d.fit_path(&sub, SMALL, false, room);
        d.text(tx, rr.cy() + d.u(10.0), &sub, SMALL, false, if sel { l.fg } else { l.dim });
    }

    /// Keys on the "Sessions" tab.
    fn key_past(&mut self, k: Key, m: Mods) -> LaunchFx {
        let last = self.past_rows.len().saturating_sub(1);
        let to = match k {
            Key::Up => Some(self.past_sel.saturating_sub(1)),
            Key::Down => Some(self.past_sel + 1),
            Key::PgUp => Some(self.past_sel.saturating_sub(self.page())),
            Key::PgDown => Some(self.past_sel + self.page()),
            Key::Home if m.ctrl => Some(0),
            Key::End if m.ctrl => Some(last),
            _ => None,
        };
        if let Some(to) = to {
            (self.past_sel, self.past_moved, self.follow) = (to.min(last), true, true);
            return LaunchFx::default();
        }
        match k {
            Key::Enter => return self.open_past(),
            Key::Esc if self.query.is_empty() => return LaunchFx { close: self.closable, ..LaunchFx::default() },
            Key::Esc => {
                self.query.clear();
                self.find_past();
            }
            Key::Tab if m.ctrl => self.show(self.next_view()),
            Key::Char('n') if m.ctrl => return self.scratch(),
            Key::Char('r') if m.ctrl => self.load_past(),
            Key::F(5) => self.load_past(),
            Key::Backspace => {
                self.query.pop();
                self.find_past();
            }
            Key::Char('u') if m.ctrl => {
                self.query.clear();
                self.find_past();
            }
            _ => {}
        }
        LaunchFx::default()
    }

    /// Keys on the "Plan usage" tab.
    fn key_usage(&mut self, k: Key, m: Mods) -> LaunchFx {
        match k {
            Key::Esc if self.closable => return LaunchFx { close: true, ..LaunchFx::default() },
            Key::Tab if m.ctrl => self.show(self.next_view()),
            Key::Char('r') if m.ctrl => self.load_plans(),
            Key::F(5) => self.load_plans(),
            Key::Up => self.scroll -= self.row_h,
            Key::Down => self.scroll += self.row_h,
            Key::PgUp => self.scroll -= self.list_view.h,
            Key::PgDown => self.scroll += self.list_view.h,
            _ => {}
        }
        LaunchFx::default()
    }

    /// One row of the Running tab, in `rr`.
    fn draw_item(&mut self, d: &mut Desk, rr: Rect, view: Rect, k: usize, first: bool, last: bool) {
        let Some(lv) = self.live_rows.get(k).and_then(|&i| self.live(i)) else { return };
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
        let bx = if badge.is_empty() { right } else { d.text_right(right, if when.is_empty() { rr.cy() } else { rr.cy() - d.u(9.0) }, &badge, SMALL, true, bc) };
        let wx = if when.is_empty() { right } else { d.text_right(right, rr.cy() + d.u(10.0), &when, SMALL, false, l.faint) };
        let room = bx.min(wx) - tx - d.u(16.0);
        let name = d.fit(&name, BODY, true, room);
        d.text(tx, rr.cy() - d.u(9.0), &name, BODY, true, l.fg);
        let sub = d.fit_path(&sub, SMALL, false, room);
        d.text(tx, rr.cy() + d.u(10.0), &sub, SMALL, false, if sel { l.fg } else { l.dim });
        self.hits.push((rr.and(&view), Hit::Live(k)));
    }

    /// Look again.
    fn refresh(&mut self) {
        self.load_live();
    }

    /// Keys on the "Running" tab.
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
            Key::Tab if m.ctrl => self.show(self.next_view()),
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
        // Ctrl+E: the next computer (Shift: the one before).
        if k == Key::Char('e') && m.ctrl && !self.computers.is_empty() && self.view != View::Usage {
            let (n, cur) = (self.computers.len() + 1, self.away.as_ref().map_or(0, |a| a.at + 1));
            self.pick_computer(if m.shift { (cur + n - 1) % n } else { (cur + 1) % n });
            return LaunchFx::default();
        }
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
        match self.view {
            View::Running => return self.key_running(k, m),
            View::Usage => return self.key_usage(k, m),
            View::Search => return self.key_search(k, m),
            View::Sessions => return self.key_past(k, m),
            View::Folders => {}
        }
        match k {
            Key::Tab if m.ctrl => self.show(self.next_view()),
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
        if matches!(k, Key::Up | Key::Down | Key::PgUp | Key::PgDown) || (m.ctrl && matches!(k, Key::Home | Key::End | Key::Char('p'))) {
            self.moved = true;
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
        // (The desktop's folder picker is this computer's.)
        if self.away.is_some() {
            return;
        }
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
        if self.view == View::Usage {
            return;
        }
        // "~" alone starts a path; so does "/".
        self.query.push_str(&t);
        if self.view == View::Search {
            self.search_now();
            return;
        }
        self.refilter_shown();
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
                // Only a pointer that really moved picks a row.
                let moved = self.ptr.is_some_and(|p| p != (x, y));
                self.ptr = Some((x, y));
                match h {
                    Some(Hit::Row(i)) if moved => {
                        self.sel = i;
                        self.moved = true;
                    }
                    Some(Hit::Past(i)) if moved => (self.past_sel, self.past_moved) = (i, true),
                    Some(Hit::Live(i)) => self.live_sel = i,
                    Some(Hit::Found(i)) => self.found_sel = i,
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
                Some(Hit::Found(i)) => {
                    self.found_sel = i;
                    return self.open_found();
                }
                Some(Hit::Past(i)) => {
                    (self.past_sel, self.past_moved) = (i, true);
                    return self.open_past();
                }
                Some(Hit::Account(i)) => self.manual = Some(i),
                Some(Hit::Browse) => self.start_browse(),
                Some(Hit::Computer(i)) => self.pick_computer(i),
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
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let run = crate::running::Running::shared();
        let mut l = Launcher::new(&cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", vec![("s2".into(), 3)], run.clone(), Vec::new());
        run.borrow_mut().live = vec![
            Live { account: 1, pid: 0, session: "s1".into(), name: "hunt".into(), cwd: "/w/app".into(), kind: String::new(), status: "idle".into(), started: 9 },
            Live { account: 0, pid: 0, session: "s2".into(), name: String::new(), cwd: "/p/site".into(), kind: String::new(), status: "idle".into(), started: 1 },
        ];
        run.borrow_mut().live_loaded = true;
        l.show(View::Running);
        assert_eq!(l.live_rows, vec![0, 1]);
        let fx = l.key(Key::Enter, Mods::default());
        assert_eq!(fx.copy, Some((cfg.accounts[1].clone(), PathBuf::from("/w/app"), "s1".to_string())));
        l.key(Key::Down, Mods::default());
        assert_eq!(l.key(Key::Enter, Mods::default()).switch_to, Some(3));
        // Typing filters by name or folder; Ctrl+Tab goes on to search, then plan usage (where
        // typing does nothing), then back to the folders, with the filter empty.
        l.text("site");
        assert_eq!(l.live_rows, vec![1]);
        // The list read again without the lit one (its tab closed, its engine gone): no row
        // looked up where there's none now, and the lit one found by its session, not its place.
        run.borrow_mut().live.remove(0);
        run.borrow_mut().version += 1;
        l.pump();
        assert_eq!((l.live_rows.clone(), l.live_sel), (vec![0], 0));
        run.borrow_mut().live.clear();
        run.borrow_mut().version += 1;
        l.pump();
        assert!(l.live_rows.is_empty());
        assert_eq!(l.key(Key::Enter, Mods::default()).copy, None);
        run.borrow_mut().live = vec![
            Live { account: 1, pid: 0, session: "s1".into(), name: "hunt".into(), cwd: "/w/app".into(), kind: String::new(), status: "idle".into(), started: 9 },
            Live { account: 0, pid: 0, session: "s2".into(), name: String::new(), cwd: "/p/site".into(), kind: String::new(), status: "idle".into(), started: 1 },
        ];
        run.borrow_mut().version += 1;
        l.pump();
        assert_eq!(l.live_rows, vec![1]);
        l.key(Key::Tab, Mods { ctrl: true, ..Mods::default() });
        assert_eq!((l.view, l.query.as_str()), (View::Search, ""));
        l.key(Key::Tab, Mods { ctrl: true, ..Mods::default() });
        l.text("x");
        assert_eq!((l.view, l.query.as_str()), (View::Usage, ""));
        l.key(Key::Tab, Mods { ctrl: true, ..Mods::default() });
        assert_eq!((l.view, l.query.as_str()), (View::Folders, ""));
    }

    #[test]
    fn a_found_conversation_opens_where_it_is() {
        let cfg = Config {
            claude_bin: None,
            accounts: vec![Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: Some("/w".into()), work: true }],
            default_account: "personal".into(),
            folders: Vec::new(),
            handoff: Default::default(),
            sandbox: Default::default(),
            theme: None,
            font_size: None,
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let run = crate::running::Running::shared();
        let mut l = Launcher::new(&cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", vec![("open".into(), 2)], run.clone(), Vec::new());
        l.view = View::Search;
        l.query = "cache".into();
        let f = |account: usize, id: &str| crate::search::Found {
            account,
            id: id.into(),
            cwd: "/w/app".into(),
            label: id.into(),
            modified: SystemTime::UNIX_EPOCH,
            snippet: String::new(),
            at: (0, 0),
            hits: 1,
        };
        {
            let mut r = run.borrow_mut();
            r.found = vec![f(1, "past"), f(0, "open"), f(1, "live")];
            r.found_for = "cache".into();
            r.live = vec![Live { account: 1, pid: 0, session: "live".into(), name: String::new(), cwd: "/w/app".into(), kind: String::new(), status: "idle".into(), started: 1 }];
        }
        let enter = |l: &mut Launcher| l.key(Key::Enter, Mods::default());
        // (What the Sessions tab heard of other computers changes nothing here: it isn't asked for.)
        l.elsewhere.insert("past".into(), 0);
        assert_eq!(enter(&mut l).resume, Some((cfg.accounts[1].clone(), PathBuf::from("/w/app"), "past".to_string())), "reopened, on its account");
        l.key(Key::Down, Mods::default());
        assert_eq!(enter(&mut l).switch_to, Some(2), "open in a tab: go there");
        l.key(Key::Down, Mods::default());
        assert_eq!(enter(&mut l).copy.map(|c| c.2), Some("live".to_string()), "running elsewhere: a copy");
        // A list for other words (the search for these still under way) doesn't open.
        l.query = "cache stale".into();
        let fx = enter(&mut l);
        assert!(fx.resume.is_none() && fx.copy.is_none() && fx.switch_to.is_none());
    }

    /// Two accounts (that have nothing), with a Sessions tab.
    fn with_sessions() -> Config {
        let mut cfg = Config::load_from(Path::new("/nonexistent/crud-config.json"));
        cfg.accounts =
            vec![Account { name: "personal".into(), config_dir: Some("/nonexistent/p".into()), work: false }, Account { name: "work".into(), config_dir: Some("/nonexistent/w".into()), work: true }];
        cfg.sessions_tab = true;
        cfg
    }

    /// What's running, known already: nothing is started to ask.
    fn asked() -> crate::running::Shared {
        let run = crate::running::Running::shared();
        run.borrow_mut().live_loaded = true;
        run
    }

    fn past(account: usize, id: &str, cwd: &str) -> Past {
        Past { account, id: id.into(), cwd: cwd.into(), label: format!("about {id}"), modified: SystemTime::now(), scratch: false, gone: false }
    }

    const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false, sup: false };

    #[test]
    fn the_sessions_tab_is_there_when_its_turned_on_and_first_if_chosen() {
        let mut cfg = with_sessions();
        let new = |cfg: &Config| Launcher::new(cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", Vec::new(), asked(), Vec::new());
        let round = |cfg: &Config| {
            let mut l = new(cfg);
            (0..5)
                .map(|_| {
                    l.key(Key::Tab, CTRL);
                    l.view
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(round(&cfg), [View::Sessions, View::Running, View::Search, View::Usage, View::Folders]);
        assert_eq!(new(&cfg).view, View::Folders);
        cfg.opens_on_sessions = true;
        assert_eq!(new(&cfg).view, View::Sessions);
        // Asked for on an account ("New work tab"): a new conversation, so its folder.
        let mut l = new(&cfg);
        l.prefer("work");
        assert_eq!((l.view, l.manual), (View::Folders, Some(1)));
        (cfg.sessions_tab, cfg.opens_on_sessions) = (false, false);
        assert_eq!(round(&cfg), [View::Running, View::Search, View::Usage, View::Folders, View::Running]);
    }

    #[test]
    fn a_past_conversation_goes_on_in_its_folder_on_its_account() {
        let cfg = with_sessions();
        let run = asked();
        let remote = crate::host::Remote::new(Some("me@box".into()), std::sync::Arc::new(|| {}));
        let computers = vec![Computer { name: "box".into(), remote }];
        let mut l = Launcher::new(&cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", vec![("open".into(), 2)], run.clone(), computers);
        l.show(View::Sessions);
        {
            let mut r = run.borrow_mut();
            r.past = vec![past(1, "old", "/w/app"), past(0, "open", "/p"), past(1, "live", "/w/app"), past(0, "there", "/p"), Past { gone: true, ..past(0, "lost", "/p/gone") }];
            r.past_loaded = true;
            r.live = vec![Live { account: 1, pid: 0, session: "live".into(), name: String::new(), cwd: "/w/app".into(), kind: String::new(), status: "idle".into(), started: 1 }];
            r.version += 1;
        }
        l.said_tx.send((0, Said::Elsewhere(vec!["there".into(), "another".into()]))).unwrap();
        l.pump();
        assert_eq!(l.past_rows.len(), 5);
        let enter = |l: &mut Launcher| l.key(Key::Enter, Mods::default());
        assert_eq!(enter(&mut l).resume, Some((cfg.accounts[1].clone(), PathBuf::from("/w/app"), "old".to_string())), "gone on with, on the account it's saved under");
        l.key(Key::Down, Mods::default());
        assert_eq!(enter(&mut l).switch_to, Some(2), "open in a tab: go there");
        l.key(Key::Down, Mods::default());
        assert_eq!(enter(&mut l).copy, Some((cfg.accounts[1].clone(), PathBuf::from("/w/app"), "live".to_string())), "running here: a copy");
        l.key(Key::Down, Mods::default());
        let fx = enter(&mut l);
        assert_eq!(fx.copy.map(|c| c.2), Some("there".to_string()), "running on another computer: a copy too, so that two don't add to one");
        assert!(fx.resume.is_none());
        l.key(Key::Down, Mods::default());
        let fx = enter(&mut l);
        assert!(fx.resume.is_none() && fx.copy.is_none() && fx.switch_to.is_none() && !fx.close, "its folder is gone: it can't go on");
        // A click does as Enter does.
        l.hits = vec![(Rect::new(0.0, 0.0, 10.0, 10.0), Hit::Past(0))];
        assert_eq!(l.mouse(Mouse::Press { clicks: 1 }, 5.0, 5.0).resume.map(|r| r.2), Some("old".to_string()));
        // Ctrl+N is a scratch chat here too (the page may open on this tab).
        assert_eq!(l.key(Key::Char('n'), CTRL).scratch.map(|a| a.name), Some("personal".to_string()));
    }

    #[test]
    fn past_conversations_are_found_by_name_or_folder_and_the_chosen_one_stays_lit() {
        let cfg = with_sessions();
        let run = asked();
        let mut l = Launcher::new(&cfg, None, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", Vec::new(), run.clone(), Vec::new());
        l.show(View::Sessions);
        let list = |l: &mut Launcher, v: &[Past]| {
            let mut r = run.borrow_mut();
            (r.past, r.past_loaded) = (v.to_vec(), true);
            r.version += 1;
            drop(r);
            l.pump();
        };
        let (a, b, c) = (past(0, "a", "/srv/site"), past(0, "b", "/srv/api"), past(1, "c", "/srv/site"));
        list(&mut l, &[a.clone(), b.clone()]);
        // More arrive above: the first stays the one lit until another is chosen...
        list(&mut l, &[c.clone(), a.clone(), b.clone()]);
        assert_eq!((l.past_ids.join(" "), l.past_sel), ("c a b".to_string(), 0));
        l.key(Key::Down, Mods::default());
        // ... and then that one, wherever it goes; gone, the first.
        list(&mut l, &[b.clone(), c.clone(), a.clone()]);
        assert_eq!(l.past_ids[l.past_sel], "a");
        list(&mut l, &[b.clone(), c.clone()]);
        assert_eq!(l.past_sel, 0);
        l.text("site");
        assert_eq!(l.past_ids, ["c"]);
        l.key(Key::Backspace, Mods::default());
        l.text(" c");
        assert_eq!(l.past_ids, ["c"], "a word in the folder, a word in the name");
        l.key(Key::Esc, Mods::default());
        assert_eq!((l.query.as_str(), l.past_ids.len()), ("", 2), "Esc clears what's typed first");
        assert!(l.key(Key::Esc, Mods::default()).close);
    }

    #[test]
    fn another_computers_past_conversations_go_on_there() {
        let cfg = with_sessions();
        let wake: Waker = std::sync::Arc::new(|| {});
        let remote = crate::host::Remote::new(Some("me@box".into()), wake.clone());
        let run = asked();
        let mut l = Launcher::new(&cfg, None, true, wake, "/nonexistent/claude", Vec::new(), run.clone(), vec![Computer { name: "box".into(), remote }]);
        l.show(View::Sessions);
        (run.borrow_mut().past, run.borrow_mut().past_loaded) = (vec![past(0, "mine", "/here")], true);
        run.borrow_mut().live = vec![Live { account: 0, pid: 0, session: "here-too".into(), name: String::new(), cwd: "/p".into(), kind: String::new(), status: "idle".into(), started: 1 }];
        l.pick_computer(1);
        assert!(l.past_rows.is_empty(), "nothing until it says what it has");
        // (It isn't connected: what was asked as it was picked fails first. Then, as if it were.)
        for _ in 0..3 {
            let (_, said) = l.said_rx.recv_timeout(std::time::Duration::from_secs(20)).expect("an answer to each question");
            assert!(matches!(said, Said::Failed(_) | Said::Past(Err(_))));
        }
        let tx = l.said_tx.clone();
        let accounts = vec![Account { name: "its".into(), config_dir: None, work: false }];
        tx.send((0, Said::Info { accounts, default: "its".into(), folders: Vec::new(), entries: Vec::new(), home: "/home/me".into() })).unwrap();
        tx.send((0, Said::Past(Ok(vec![past(0, "old", "/home/me/app"), past(0, "tab", "/home/me/app"), past(0, "run", "/home/me/app"), past(0, "here-too", "/home/me/app")])))).unwrap();
        let live = |s: &str| Live { account: 0, pid: 0, session: s.into(), name: String::new(), cwd: "/home/me/app".into(), kind: String::new(), status: "idle".into(), started: 1 };
        tx.send((0, Said::Live { live: vec![live("tab"), live("run")], tabs: vec![Some(9), None], errors: Vec::new() })).unwrap();
        l.pump();
        let mut got = Vec::new();
        for _ in 0..4 {
            let s = l.key(Key::Enter, Mods::default()).start_on.expect("a tab there");
            got.push((s.account, s.cwd, s.resume.unwrap_or_default(), s.fork, s.tab));
            l.key(Key::Down, Mods::default());
        }
        let app = || "/home/me/app".to_string();
        let its = || "its".to_string();
        assert_eq!(got[0], (its(), app(), "old".into(), false, None));
        assert_eq!(got[1], (its(), app(), "tab".into(), false, Some(9)), "its host's tab");
        assert_eq!(got[2], (its(), app(), "run".into(), true, None), "running there: a copy");
        assert_eq!(got[3], (its(), app(), "here-too".into(), true, None), "running on this one: a copy");
        // One too old to list them says so here, and only here.
        tx.send((0, Said::Past(Err("box has an older Crud-Code: update it there".into())))).unwrap();
        l.pump();
        let a = l.away.as_ref().unwrap();
        assert_eq!((a.past_error.as_deref(), a.error.as_deref(), a.listing), (Some("box has an older Crud-Code: update it there"), None, false));
        // Back to this computer: its own again.
        l.pick_computer(0);
        assert_eq!(l.past_ids, ["mine"]);
    }

    #[test]
    fn another_computers_folders_accounts_and_paths_start_a_tab_there() {
        let mut cfg = crate::config::Config::load_from(Path::new("/nonexistent/crud-config.json"));
        cfg.accounts = vec![Account { name: "personal".into(), config_dir: None, work: false }];
        let wake: Waker = std::sync::Arc::new(|| {});
        let remote = crate::host::Remote::new(Some("me@box".into()), wake.clone());
        let computers = vec![Computer { name: "box".into(), remote }];
        let mut l = Launcher::new(&cfg, None, true, wake, "/nonexistent/claude", Vec::new(), crate::running::Running::shared(), computers);
        l.pick_computer(1);
        assert!(l.rows.is_empty(), "nothing until it says what it has");
        let tx = l.said_tx.clone();
        let entry = |p: &str| Entry { path: p.into(), last: Some("work".into()), at: 5, name: None };
        // This computer's recent folders, read after the other one was picked, stay off its list.
        let (here_tx, here_rx) = std::sync::mpsc::channel();
        l.loading = Some(here_rx);
        here_tx.send(vec![entry("/here/mine")]).unwrap();
        l.pump();
        assert!(l.rows.is_empty(), "not this computer's");
        let accounts = vec![Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: None, work: true }];
        tx.send((0, Said::Info { accounts, default: "personal".into(), folders: Vec::new(), entries: vec![entry("/home/me/proj")], home: "/home/me".into() })).unwrap();
        l.pump();
        assert_eq!(l.rows.len(), 2, "a scratch chat there, and its folders");
        assert!(l.rows[0].scratch);
        let fx = l.open_selected();
        let s = fx.start_on.expect("a scratch chat there");
        assert!(s.scratch && s.cwd.is_empty() && s.account == "personal" && fx.scratch.is_none(), "made there, on its default account");
        assert_eq!(l.account_for_row(&l.rows[1]), 1, "its own last account there");
        // A typed path is that computer's: ~ is its home, its folders listed from there.
        l.query = "~/pr".into();
        l.refilter();
        tx.send((0, Said::Dirs { dir: "/home/me".into(), ok: true, names: vec!["proj".into(), "prose".into(), "other".into()] })).unwrap();
        l.pump();
        let paths: Vec<_> = l.rows.iter().map(|r| r.path.clone()).collect();
        assert_eq!(paths, vec![PathBuf::from("/home/me/proj"), PathBuf::from("/home/me/prose")]);
        let fx = l.open_selected();
        let s = fx.start_on.expect("a tab there");
        assert_eq!((s.cwd.as_str(), s.account.as_str(), s.resume, s.tab), ("/home/me/proj", "work", None, None), "the account last used in that folder there");
        assert!(fx.open.is_none());
        // Back to this computer: its own again.
        l.pick_computer(0);
        assert_eq!(l.cfg.accounts.len(), 1);
        assert!(l.rows[0].scratch);
        assert!(l.rows.iter().any(|r| r.path == Path::new("/here/mine")), "its own, read while away");
    }

    #[test]
    fn new_scratch_chat_stays_lit_until_the_user_moves() {
        let cfg = Config {
            claude_bin: None,
            accounts: vec![Account { name: "personal".into(), config_dir: None, work: false }],
            default_account: "personal".into(),
            folders: Vec::new(),
            handoff: Default::default(),
            sandbox: Default::default(),
            theme: None,
            font_size: None,
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let here = Some((cfg.accounts[0].clone(), PathBuf::from("/p/here")));
        let mut l = Launcher::new(&cfg, here, true, std::sync::Arc::new(|| {}), "/nonexistent/claude", Vec::new(), crate::running::Running::shared(), Vec::new());
        let entry = |p: &str, at| Entry { path: p.into(), last: None, at, name: None };
        // The folders load after the window opens: the scratch chat stays lit.
        l.entries = vec![entry("/p/here", 9), entry("/p/a", 5), entry("/p/b", 1)];
        l.refilter();
        assert!(l.rows[0].scratch && l.sel == 0);
        // A pointer resting where the window opened doesn't pick a row; one that moves does.
        l.hits = vec![(Rect::new(0.0, 0.0, 400.0, 50.0), Hit::Row(2))];
        l.mouse(Mouse::Hover, 10.0, 10.0);
        l.mouse(Mouse::Hover, 10.0, 10.0);
        assert_eq!(l.sel, 0);
        l.mouse(Mouse::Hover, 12.0, 10.0);
        assert_eq!(l.sel, 2);
        // A key moves it too, and a reload keeps what was picked.
        l.key(Key::Up, Mods::default());
        assert_eq!(l.rows[l.sel].path, PathBuf::from("/p/here"));
        l.entries.push(entry("/p/c", 20));
        l.refilter();
        assert_eq!(l.rows[l.sel].path, PathBuf::from("/p/here"));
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
