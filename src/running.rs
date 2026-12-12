//! The Claude sessions running on this computer outside Crud-Code's tabs: Claude Code's own
//! `claude agents --json`, on each account. Shared by the window and the Sessions page, so the
//! page shows the last list straight away while it asks again.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use serde_json::Value;

use crate::config::Account;
use crate::engine::Waker;

/// The list, as the window and its Sessions page share it.
pub type Shared = Rc<RefCell<Running>>;

#[derive(Default)]
pub struct Running {
    /// This computer's sessions (newest first), and what went wrong listing them.
    pub live: Vec<Live>,
    pub live_errors: Vec<String>,
    live_loading: Option<Receiver<(Vec<Live>, Vec<String>)>>,
    pub live_loaded: bool,
    /// Each account's plan usage (usage.rs), when it was asked, and the ask under way.
    pub plans: Vec<crate::usage::Plan>,
    pub plans_at: Option<Instant>,
    plans_loading: Option<Receiver<Vec<crate::usage::Plan>>>,
    /// Full-text search of past conversations: what was found for which words, the index (kept
    /// while the window runs; a search reads only what's new), the search under way, and the
    /// words typed since it began.
    pub found: Vec<crate::search::Found>,
    pub found_for: String,
    index: std::sync::Arc<std::sync::Mutex<crate::search::Index>>,
    searching: Option<Receiver<(String, Vec<crate::search::Found>)>>,
    search_next: Option<(String, Vec<crate::config::Account>, Waker)>,
    /// Counts changes: whatever keeps indexes into the list rebuilds them when it moves.
    pub version: u64,
}

impl Running {
    pub fn shared() -> Shared {
        Rc::new(RefCell::new(Running::default()))
    }

    pub fn live_loading(&self) -> bool {
        self.live_loading.is_some()
    }

    /// Ask each account which sessions are running on this computer (again).
    pub fn load_live(&mut self, bin: &str, accounts: &[Account], wake: Waker) {
        if self.live_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (bin, accounts) = (bin.to_string(), accounts.to_vec());
        std::thread::spawn(move || {
            let _ = tx.send(list_running(&bin, &accounts));
            wake();
        });
        self.live_loading = Some(rx);
        self.version += 1;
    }

    pub fn searching(&self) -> bool {
        self.searching.is_some()
    }

    /// Search every account's past conversations for `words` (after the search under way, if
    /// there is one; only the latest words wait).
    pub fn search(&mut self, words: &str, accounts: &[crate::config::Account], wake: Waker) {
        if self.searching.is_some() {
            self.search_next = Some((words.to_string(), accounts.to_vec(), wake));
            return;
        }
        let (tx, rx) = channel();
        let (index, words, accounts) = (self.index.clone(), words.to_string(), accounts.to_vec());
        std::thread::spawn(move || {
            let found = index.lock().map(|mut i| i.search(&accounts, &words, 200)).unwrap_or_default();
            let _ = tx.send((words, found));
            wake();
        });
        self.searching = Some(rx);
        self.version += 1;
    }

    pub fn plans_loading(&self) -> bool {
        self.plans_loading.is_some()
    }

    /// Ask every account for its plan usage (again), unless that's under way.
    pub fn load_plans(&mut self, cfg: &crate::config::Config, bin: &str, wake: Waker) {
        if self.plans_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (cfg, bin) = (cfg.clone(), bin.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(crate::usage::ask_all(&cfg, &bin));
            wake();
        });
        self.plans_loading = Some(rx);
        self.version += 1;
    }

    /// Take what has arrived. True if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        match self.searching.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok((words, found))) => {
                self.searching = None;
                self.found = found;
                self.found_for = words;
                self.version += 1;
                changed = true;
                if let Some((w, a, wake)) = self.search_next.take() {
                    self.search(&w, &a, wake);
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.searching = None;
                changed = true;
            }
            _ => {}
        }
        match self.plans_loading.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(p)) => {
                self.plans = p;
                self.plans_at = Some(Instant::now());
                self.plans_loading = None;
                self.version += 1;
                changed = true;
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.plans_loading = None;
                changed = true;
            }
            _ => {}
        }
        let Some(rx) = &self.live_loading else { return changed };
        let Ok((v, errors)) = rx.try_recv() else { return changed };
        self.live = v;
        self.live_errors = errors;
        self.live_loading = None;
        self.live_loaded = true;
        self.version += 1;
        true
    }
}

/// A Claude session running on this computer, as `claude agents --json` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    /// Which of Crud-Code's accounts listed it.
    pub account: usize,
    pub session: String,
    pub name: String,
    pub cwd: PathBuf,
    /// "interactive", "background", …
    pub kind: String,
    /// "idle", "busy", …
    pub status: String,
    pub started: i64,
}

/// One account's `claude agents --json`.
pub fn parse_live(account: usize, json: &str) -> Vec<Live> {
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
pub fn list_running(bin: &str, accounts: &[Account]) -> (Vec<Live>, Vec<String>) {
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
}
