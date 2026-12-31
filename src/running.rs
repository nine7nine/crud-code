//! The Claude sessions running on this computer outside Crud-Code's tabs: Claude Code's own
//! `claude agents --json`, on each account. Shared by the window and the Sessions page, so the
//! page shows the last list straight away while it asks again. While either shows it, it's kept
//! current cheaply: Claude Code keeps a file per running session in each account's `sessions`
//! folder, rewritten as it starts, stops or goes between working and idle. Those folders are
//! looked at (names, sizes and times; nothing read) once a second, and the list is asked for
//! again only when they've changed, or a session listed has died without tidying up (a minute
//! at most otherwise).
//!
//! This window's own engines aren't "running elsewhere": it knows them by every session id its
//! tabs have had (closed ones too: an engine can outlast its tab for a moment, and a copy's id
//! changes when it starts) and by the processes running them now (a new chat's engine, before it
//! says its id). Another Crud-Code's sessions are listed like any other.

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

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
    /// Full-text search of past conversations: what was found for which words, the index (kept
    /// while the window runs; a search reads only what's new), the search under way, and the
    /// words typed since it began.
    pub found: Vec<crate::search::Found>,
    pub found_for: String,
    index: std::sync::Arc<std::sync::Mutex<crate::search::Index>>,
    searching: Option<Receiver<(String, Vec<crate::search::Found>)>>,
    search_next: Option<(String, Vec<crate::config::Account>, Waker)>,
    /// Past conversations by name (sessions.rs), last used first: as last listed, the accounts
    /// that was for, and the list being read (with whether it's all of it).
    pub past: Vec<crate::sessions::Past>,
    pub past_loaded: bool,
    past_for: Vec<Account>,
    past_loading: Option<Receiver<(Vec<crate::sessions::Past>, bool)>>,
    /// Counts changes: whatever keeps indexes into the list rebuilds them when it moves.
    pub version: u64,
    /// This window's own engines: their session ids (any its tabs have had) and processes.
    pub own: HashSet<String>,
    pub own_pids: Vec<u32>,
    /// When the list was last asked for, how the session folders looked then, and when they
    /// were last looked at.
    pub live_at: Option<Instant>,
    live_stamp: u64,
    checked: Option<Instant>,
}

/// How often the session folders are looked at while the list shows; it's asked for again at
/// least this often anyway.
const CHECK_EVERY: Duration = Duration::from_secs(1);
const ANYWAY: Duration = Duration::from_secs(60);

/// How the accounts' session folders look: each running session's file, its size and time (in
/// any order). Nothing is read.
fn stamp(accounts: &[Account]) -> u64 {
    let mut sum = 0u64;
    for a in accounts {
        let Ok(rd) = std::fs::read_dir(a.dir().join("sessions")) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            if !name.as_encoded_bytes().ends_with(b".json") {
                continue;
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            name.hash(&mut h);
            if let Ok(m) = e.metadata() {
                (m.len(), m.modified().ok()).hash(&mut h);
            }
            sum = sum.wrapping_add(h.finish());
        }
    }
    sum
}

/// What a running session is known by (a row's, across the list being asked again).
pub fn key(session: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    session.hash(&mut h);
    h.finish()
}

impl Running {
    pub fn shared() -> Shared {
        Rc::new(RefCell::new(Running::default()))
    }

    pub fn live_loading(&self) -> bool {
        self.live_loading.is_some()
    }

    /// While the list shows: ask for it again if the session folders changed, or a session
    /// listed (on an account not sandboxed, whose process numbers are this computer's) is gone.
    pub fn keep_current(&mut self, bin: &str, accounts: &[Account], wake: Waker) {
        let now = Instant::now();
        if self.live_loading.is_some() || self.checked.is_some_and(|t| now - t < CHECK_EVERY) {
            return;
        }
        self.checked = Some(now);
        let died = |l: &Live| cfg!(unix) && l.pid != 0 && accounts.get(l.account).is_some_and(|a| !a.is_work()) && !crate::scratch::alive(l.pid);
        if stamp(accounts) != self.live_stamp || self.live_at.is_none_or(|t| now - t >= ANYWAY) || self.live.iter().any(died) {
            self.load_live(bin, accounts, wake);
        }
    }

    /// One of this window's own engines (its tabs are listed as tabs).
    pub fn is_ours(&self, l: &Live) -> bool {
        self.own.contains(&l.session) || (l.pid != 0 && self.own_pids.contains(&l.pid))
    }

    /// The running session known by `k`.
    pub fn find(&self, k: u64) -> Option<&Live> {
        self.live.iter().find(|l| key(&l.session) == k)
    }

    /// Ask each account which sessions are running on this computer (again).
    pub fn load_live(&mut self, bin: &str, accounts: &[Account], wake: Waker) {
        if self.live_loading.is_some() {
            return;
        }
        self.live_stamp = stamp(accounts);
        let (tx, rx) = channel();
        let (bin, accounts) = (bin.to_string(), accounts.to_vec());
        std::thread::spawn(move || {
            let _ = tx.send(list_running(&bin, &accounts));
            wake();
        });
        self.live_loading = Some(rx);
        self.live_at = Some(Instant::now());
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

    pub fn past_loading(&self) -> bool {
        self.past_loading.is_some()
    }

    /// List every account's past conversations (again); what was listed shows meanwhile.
    pub fn load_past(&mut self, accounts: &[Account], wake: Waker) {
        if self.past_for != accounts {
            // (Another list's accounts: what's listed, or being read, isn't of these.)
            self.past.clear();
            (self.past_loaded, self.past_loading) = (false, None);
            self.past_for = accounts.to_vec();
        }
        if self.past_loading.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let accounts = accounts.to_vec();
        std::thread::spawn(move || {
            let all = crate::sessions::list(&accounts, |some| {
                let _ = tx.send((some.to_vec(), false));
                wake();
            });
            let _ = tx.send((all, true));
            wake();
        });
        self.past_loading = Some(rx);
        self.version += 1;
    }

    /// Take what has arrived. True if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Some(got) = self.past_loading.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(v) => Some(Some(v)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }) {
            let all = got.as_ref().is_none_or(|(_, all)| *all);
            // (Part of it only while there's nothing better: the list from before is whole.)
            if let Some((past, _)) = got.filter(|_| all || !self.past_loaded) {
                self.past = past;
            }
            if all {
                (self.past_loading, self.past_loaded) = (None, true);
            }
            self.version += 1;
            changed = true;
        }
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
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Live {
    /// Which of Crud-Code's accounts listed it.
    pub account: usize,
    /// Its process, as Claude Code saw it (inside a sandbox, the sandbox's own numbering).
    pub pid: u32,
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
            pid: v.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()).unwrap_or(0),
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

    /// The session folders of this computer's accounts, looked at as the list does each second.
    #[test]
    #[ignore]
    fn looking_at_the_session_folders_is_cheap() {
        let home = crate::config::home();
        let accounts: Vec<Account> = [None, Some(home.join(".claude-work"))].into_iter().map(|d| Account { name: "a".into(), config_dir: d, work: false }).collect();
        let t0 = Instant::now();
        let n = 1000;
        for _ in 0..n {
            std::hint::black_box(stamp(&accounts));
        }
        println!("one look: {:?}", t0.elapsed() / n);
    }

    #[test]
    fn past_conversations_stay_listed_while_theyre_read_again_but_not_for_other_accounts() {
        let root = std::env::temp_dir().join(format!("crud-past-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let id = |n: u8| format!("00000000-0000-4000-8000-00000000000{n}");
        let add = |account: &str, n: u8| {
            let d = root.join(account).join("projects/p");
            std::fs::create_dir_all(&d).unwrap();
            let line = serde_json::json!({"parentUuid": null, "type": "user", "message": {"role": "user", "content": "hi"}, "uuid": "u", "cwd": root});
            std::fs::write(d.join(format!("{}.jsonl", id(n))), format!("{line}\n")).unwrap();
        };
        let account = |n: &str| Account { name: n.into(), config_dir: Some(root.join(n)), work: false };
        let wait = |r: &mut Running| {
            let t0 = Instant::now();
            while r.past_loading() && t0.elapsed() < Duration::from_secs(10) {
                r.pump();
                std::thread::sleep(Duration::from_millis(2));
            }
            r.past.iter().map(|p| p.id.clone()).collect::<Vec<_>>()
        };
        add("me", 1);
        let wake: Waker = std::sync::Arc::new(|| {});
        let mut r = Running::default();
        r.load_past(&[account("me")], wake.clone());
        assert!(r.past_loading() && !r.past_loaded);
        assert_eq!(wait(&mut r), [id(1)]);
        assert!(r.past_loaded);
        // Read again: what was listed shows meanwhile, and what's new is in it after.
        add("me", 2);
        let version = r.version;
        r.load_past(&[account("me")], wake.clone());
        assert_eq!(r.past.len(), 1);
        assert_eq!(wait(&mut r).len(), 2);
        assert!(r.version > version, "the page takes the new list");
        // The accounts changed in Settings: the old list's say nothing of these.
        add("you", 3);
        r.load_past(&[account("you"), account("me")], wake);
        assert!(r.past.is_empty() && !r.past_loaded);
        assert_eq!(wait(&mut r).len(), 3);
        assert_eq!(r.past.iter().find(|p| p.id == id(3)).map(|p| p.account), Some(0));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn this_windows_own_engines_arent_running_elsewhere() {
        let l = |s: &str, pid| Live { account: 0, pid, session: s.into(), name: String::new(), cwd: "/p".into(), kind: String::new(), status: String::new(), started: 0 };
        // A closed tab's (or a copy's first) id; a new chat's engine, before it says its id; another's.
        let mut r = Running { live: vec![l("closed-tab", 0), l("new-chat", 42), l("elsewhere", 7)], own_pids: vec![42], ..Running::default() };
        r.own.insert("closed-tab".into());
        let shown: Vec<&str> = r.live.iter().filter(|x| !r.is_ours(x)).map(|x| x.session.as_str()).collect();
        assert_eq!(shown, ["elsewhere"]);
        // Rows are known by their session, wherever the list puts them next time.
        assert_eq!(r.find(key("elsewhere")).map(|x| x.pid), Some(7));
        r.live.reverse();
        assert_eq!(r.find(key("elsewhere")).map(|x| x.pid), Some(7));
        assert!(r.find(key("gone")).is_none());
    }

    #[test]
    fn running_sessions_parse_and_skip_what_isnt_one() {
        let json = r#"[{"pid":1,"cwd":"/w/app","kind":"background","startedAt":5,"sessionId":"s1","name":"hunt","status":"busy"},
                       {"pid":2,"cwd":"/w/x","kind":"interactive"},
                       {"pid":3,"cwd":"/w/notes","sessionId":"s3"}]"#;
        let v = parse_live(1, json);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Live { account: 1, pid: 1, session: "s1".into(), name: "hunt".into(), cwd: "/w/app".into(), kind: "background".into(), status: "busy".into(), started: 5 });
        assert_eq!((v[1].session.as_str(), v[1].name.as_str(), v[1].started), ("s3", "", 0));
        assert!(parse_live(0, "Not logged in").is_empty());
        assert!(parse_live(0, "").is_empty());
    }
}

/// A conversation running in a program other than this one (not one of its own engines, nor its
/// tabs'): its process, and what kind of program it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Elsewhere {
    pub pid: u32,
    pub what: &'static str,
}

/// Where conversation `session` of `account` is running outside this program, if it is. Claude
/// Code keeps a file for each running session in the account's `sessions` folder; its process
/// must still be alive (a session killed leaves its file behind), and not this program's own.
/// A few small files: cheap enough to ask as a tab starts an engine on a conversation.
pub fn elsewhere(account: &Account, session: &str) -> Option<Elsewhere> {
    elsewhere_in(&account.dir().join("sessions"), session, std::process::id())
}

fn elsewhere_in(dir: &std::path::Path, session: &str, me: u32) -> Option<Elsewhere> {
    if session.is_empty() {
        return None;
    }
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        if !e.file_name().as_encoded_bytes().ends_with(b".json") {
            continue;
        }
        let Ok(v) = std::fs::read(e.path()).map(|b| serde_json::from_slice::<Value>(&b).unwrap_or_default()) else { continue };
        let pid = v.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()).unwrap_or(0);
        if v.get("sessionId").and_then(Value::as_str) != Some(session) || pid == 0 || !alive(pid) || descends(pid, me) {
            continue;
        }
        let what = if v.get("entrypoint").and_then(Value::as_str) == Some("cli") { "in a terminal" } else { "in another program" };
        return Some(Elsewhere { pid, what });
    }
    None
}

/// A process's state and parent, from /proc/<pid>/stat (after its name, which can hold anything).
fn stat(pid: u32) -> Option<(char, u32)> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut rest = s.get(s.rfind(')')? + 1..)?.split_whitespace();
    let state = rest.next()?.chars().next()?;
    Some((state, rest.next()?.parse().ok()?))
}

/// Running (not a zombie that has ended, waiting to be reaped).
pub fn running(pid: u32) -> bool {
    alive(pid)
}

fn alive(pid: u32) -> bool {
    stat(pid).is_some_and(|(st, _)| !matches!(st, 'Z' | 'X' | 'x'))
}

/// Whether `pid` is `me` or was started by it, however far down.
fn descends(pid: u32, me: u32) -> bool {
    let mut p = pid;
    for _ in 0..64 {
        if p == me {
            return true;
        }
        match stat(p) {
            Some((_, parent)) if parent > 1 && parent != p => p = parent,
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod elsewhere_tests {
    use super::*;

    /// A session file names a conversation and its process: elsewhere while that's alive and
    /// not this program's; a file left by a session that ended, or one of ours, isn't.
    #[test]
    fn a_conversation_runs_elsewhere_while_another_live_process_has_it() {
        let dir = std::env::temp_dir().join(format!("crud-elsewhere-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let write = |name: &str, pid: u32, session: &str, entry: &str| {
            std::fs::write(dir.join(name), serde_json::json!({"pid": pid, "sessionId": session, "entrypoint": entry, "kind": "interactive"}).to_string()).unwrap();
        };
        write("1.json", other.id(), "s1", "cli");
        write("2.json", 999_999_999, "s2", "sdk-cli");
        std::fs::write(dir.join("3.abc.key"), "x").unwrap();
        // (Started by this test: ours, unless "we" are someone else.)
        assert_eq!(elsewhere_in(&dir, "s1", 1), Some(Elsewhere { pid: other.id(), what: "in a terminal" }));
        assert_eq!(elsewhere_in(&dir, "s1", std::process::id()), None, "one of ours");
        assert_eq!(elsewhere_in(&dir, "s2", 1), None, "its process is gone");
        assert_eq!(elsewhere_in(&dir, "s3", 1), None);
        assert_eq!(elsewhere_in(&dir, "", 1), None);
        other.kill().unwrap();
        // Ended but not reaped yet: a zombie isn't running it.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(elsewhere_in(&dir, "s1", 1), None, "it ended");
        other.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
