//! The Claude sessions running outside Crud-Code's tabs: this computer's (Claude Code's own
//! `claude agents --json`, on each account) and, once looked up, those on your other devices and
//! in the cloud (devices.rs). One set of lists, shared by the Sessions page and the sidebar, so a
//! lookup started from either fills both.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use serde_json::Value;

use crate::config::{Account, Config};
use crate::devices::Remote;
use crate::engine::Waker;

/// Accounts in words: "your personal account", "your personal and work accounts".
pub fn accounts(cfg: &Config, which: &[usize]) -> String {
    let names: Vec<&str> = which.iter().filter_map(|&i| cfg.accounts.get(i)).map(|a| a.name.as_str()).collect();
    match names.as_slice() {
        [] => "your accounts".into(),
        [a] => format!("your {a} account"),
        [rest @ .., last] => format!("your {} and {last} accounts", rest.join(", ")),
    }
}

/// The lists, as the window's pages and the sidebar share them.
pub type Shared = Rc<RefCell<Running>>;

#[derive(Default)]
pub struct Running {
    /// This computer's sessions (newest first), and what went wrong listing them.
    pub live: Vec<Live>,
    pub live_errors: Vec<String>,
    live_loading: Option<Receiver<(Vec<Live>, Vec<String>)>>,
    pub live_loaded: bool,
    /// Other devices' sessions and the cloud's, and why an account's lookup failed.
    pub remote: Vec<Remote>,
    pub remote_errors: Vec<(usize, String)>,
    /// A lookup running: each account's answer as it comes, and how many are still to come.
    remote_loading: Option<(Receiver<(usize, Result<Vec<Remote>, String>)>, usize)>,
    /// Some account has answered a lookup.
    pub remote_looked: bool,
    /// The accounts a lookup still waits on, and those whose last lookup worked.
    pub remote_pending: Vec<usize>,
    pub remote_ok: Vec<usize>,
    /// Counts changes: whatever keeps indexes into the lists rebuilds them when it moves.
    pub version: u64,
}

impl Running {
    pub fn shared() -> Shared {
        Rc::new(RefCell::new(Running::default()))
    }

    pub fn live_loading(&self) -> bool {
        self.live_loading.is_some()
    }

    pub fn remote_loading(&self) -> bool {
        self.remote_loading.is_some()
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

    /// Look up the sessions on your other devices and in the cloud, on every account at once.
    /// Each account's answer arrives on its own.
    pub fn load_remote(&mut self, cfg: &Config, bin: &str, wake: Waker) {
        if self.remote_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let dir = crate::config::state_dir().join("lookup");
        let _ = std::fs::create_dir_all(&dir);
        let n = cfg.accounts.len();
        for i in 0..n {
            let (bin, cfg, dir, tx, w) = (bin.to_string(), cfg.clone(), dir.clone(), tx.clone(), wake.clone());
            std::thread::spawn(move || {
                let got = crate::devices::lookup(&cfg, &bin, i, &dir);
                let _ = tx.send((i, got));
                w();
            });
        }
        self.remote_loading = (n > 0).then_some((rx, n));
        self.remote_pending = (0..n).collect();
        self.version += 1;
    }

    /// As if a lookup were running (tests).
    #[cfg(test)]
    pub fn remote_loading_for_test(&mut self) {
        self.remote_loading = Some((channel().1, 1));
    }

    /// Take what has arrived. True if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.live_loading
            && let Ok((v, errors)) = rx.try_recv()
        {
            self.live = v;
            self.live_errors = errors;
            self.live_loading = None;
            self.live_loaded = true;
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
            self.remote_pending.retain(|&p| p != i);
            self.remote_ok.retain(|&p| p != i);
            match got {
                Ok(v) => {
                    self.remote.extend(v);
                    self.remote_ok.push(i);
                }
                Err(e) => self.remote_errors.push((i, e)),
            }
            self.remote_ok.sort();
            self.remote_errors.sort();
            self.remote_looked = true;
            changed = true;
        }
        if changed {
            self.version += 1;
        }
        changed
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

    #[test]
    fn accounts_are_named_in_words() {
        let a = |n: &str| Account { name: n.into(), config_dir: None, work: false };
        let cfg = Config { claude_bin: None, accounts: vec![a("personal"), a("work"), a("side")], default_account: "personal".into(), folders: Vec::new(), handoff: Default::default(), sandbox: Default::default(), theme: None, font_size: None, opacity: None, reverse_scroll: false, notifications: true, window_size: None, sidebar_width: None };
        assert_eq!(accounts(&cfg, &[0]), "your personal account");
        assert_eq!(accounts(&cfg, &[0, 1]), "your personal and work accounts");
        assert_eq!(accounts(&cfg, &[0, 1, 2]), "your personal, work and side accounts");
        assert_eq!(accounts(&cfg, &[]), "your accounts");
    }
}
