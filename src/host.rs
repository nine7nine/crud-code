//! The host: Crud-Code with no window (`crud-code --host`), its tabs' engines running under it
//! whether a window is open or not. A window (on this computer, through the host's socket; on
//! another, over SSH with `--attach-stdio`) opens one of its tabs by replaying the tab's log
//! (what Claude said, and what was sent to it) and then following it live; what the window sends
//! goes through the host. The host answers Crud-Code's own tools itself; questions and
//! permissions wait for a window to answer them.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::{Ev, Waker};
use crate::session::Session;

/// The protocol's version: a window and a host that say different ones don't talk.
pub const VERSION: u64 = 1;

/// The host's socket, beside the window's own (one per config).
pub fn socket_path() -> PathBuf {
    crate::instance::socket_path().with_extension("host.sock")
}

/// This computer's name, as hosts are known by.
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "this computer".into())
}

enum In {
    Open(u64, UnixStream),
    Msg(u64, Value),
    Gone(u64),
    Wake,
}

struct Tab {
    id: u64,
    s: Session,
    /// Every entry so far, numbered ("n"); a finished turn's streamed pieces are let go (its
    /// whole messages say the same).
    log: Vec<Value>,
    seq: u64,
    /// The windows following it.
    subs: Vec<u64>,
}

struct Host {
    cfg: crate::config::Config,
    bin: String,
    wake: Waker,
    tabs: Vec<Tab>,
    next: u64,
    conns: HashMap<u64, UnixStream>,
}

/// `crud-code --host`: serve until stopped. The exit status.
pub fn run(bin: String) -> i32 {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        eprintln!("crud-code: a host is already running ({})", path.display());
        return 1;
    }
    let _ = std::fs::remove_file(&path);
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("crud-code: can't listen at {}: {e}", path.display());
            return 1;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, rx) = channel();
    let wake: Waker = {
        let tx = Mutex::new(tx.clone());
        Arc::new(move || {
            if let Ok(t) = tx.lock() {
                let _ = t.send(In::Wake);
            }
        })
    };
    std::thread::spawn(move || accept(listener, tx));
    eprintln!("crud-code: host listening at {}", path.display());
    let mut h = Host { cfg: crate::config::Config::load(), bin, wake, tabs: Vec::new(), next: 1, conns: HashMap::new() };
    while let Ok(first) = rx.recv() {
        h.take(first);
        while let Ok(m) = rx.try_recv() {
            h.take(m);
        }
        h.pump();
    }
    0
}

fn accept(listener: UnixListener, tx: Sender<In>) {
    for (n, s) in listener.incoming().enumerate() {
        let Ok(s) = s else { continue };
        let id = n as u64 + 1;
        let Ok(r) = s.try_clone() else { continue };
        // A window that stops reading doesn't hold the others up for long.
        let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
        if tx.send(In::Open(id, s)).is_err() {
            return;
        }
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(r).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(In::Msg(id, v)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(In::Gone(id));
        });
    }
}

impl Host {
    fn take(&mut self, m: In) {
        match m {
            In::Wake => {}
            In::Open(id, s) => {
                self.conns.insert(id, s);
            }
            In::Gone(id) => self.drop_conn(id),
            In::Msg(c, v) => {
                if let Some(mut r) = self.op(c, &v) {
                    if let Some(re) = v.get("id") {
                        r["re"] = re.clone();
                    }
                    self.say(c, &r);
                }
            }
        }
    }

    fn drop_conn(&mut self, id: u64) {
        self.conns.remove(&id);
        for t in &mut self.tabs {
            t.subs.retain(|&c| c != id);
        }
    }

    fn say(&mut self, c: u64, v: &Value) {
        let Some(w) = self.conns.get_mut(&c) else { return };
        let mut line = v.to_string();
        line.push('\n');
        if w.write_all(line.as_bytes()).is_err() {
            self.drop_conn(c);
        }
    }

    /// A window's request: the reply, if it gets one.
    fn op(&mut self, c: u64, v: &Value) -> Option<Value> {
        let tab = v["tab"].as_u64().unwrap_or(0);
        let t = self.tabs.iter_mut().find(|t| t.id == tab);
        match v["op"].as_str().unwrap_or("") {
            "hello" => Some(json!({"ev": "hello", "version": VERSION, "conn": c, "name": hostname()})),
            "list" => Some(json!({"ev": "tabs", "tabs": self.list()})),
            "new" => Some(match self.new_tab(v) {
                Ok(id) => json!({"ev": "new", "tab": id}),
                Err(e) => json!({"ev": "error", "error": e}),
            }),
            "attach" => {
                let Some(t) = t else { return Some(json!({"ev": "gone", "tab": tab})) };
                let from = v["from"].as_u64().unwrap_or(0);
                if !t.subs.contains(&c) {
                    t.subs.push(c);
                }
                let lines: Vec<Value> = t.log.iter().filter(|e| e["n"].as_u64().unwrap_or(0) >= from).cloned().collect();
                Some(json!({"ev": "log", "tab": tab, "lines": lines}))
            }
            "detach" => {
                if let Some(t) = t {
                    t.subs.retain(|&x| x != c);
                }
                None
            }
            "send" => {
                if let Some(t) = t {
                    t.s.forward(v["line"].clone(), c);
                }
                None
            }
            "restart" => {
                if let Some(t) = t {
                    t.s.start(v["resume"].as_str().map(String::from), v["fork"].as_bool().unwrap_or(false));
                }
                None
            }
            "close" => {
                let i = self.tabs.iter().position(|t| t.id == tab)?;
                let t = self.tabs.remove(i);
                for s in t.subs {
                    self.say(s, &json!({"ev": "gone", "tab": tab}));
                }
                Some(json!({"ev": "closed", "tab": tab}))
            }
            "stop" => {
                let _ = std::fs::remove_file(socket_path());
                // (exit runs no destructors: the engines go first.)
                self.tabs.clear();
                std::process::exit(0)
            }
            _ => None,
        }
    }

    fn list(&self) -> Vec<Value> {
        self.tabs
            .iter()
            .map(|t| json!({"tab": t.id, "account": t.s.account.name, "cwd": t.s.cwd, "title": t.s.title(), "busy": t.s.busy, "status": t.s.status, "asks": t.s.perm.is_some(), "alive": t.s.alive}))
            .collect()
    }

    fn new_tab(&mut self, v: &Value) -> Result<u64, String> {
        // Accounts added since the host started count.
        self.cfg = crate::config::Config::load();
        let name = v["account"].as_str().unwrap_or("");
        let account = if name.is_empty() { self.cfg.account(&self.cfg.default_account) } else { self.cfg.account(name) };
        let account = account.cloned().ok_or_else(|| format!("there's no account {name} here"))?;
        let cwd = crate::config::expand(v["cwd"].as_str().unwrap_or("~"));
        if !cwd.is_dir() {
            return Err(format!("{} isn't a folder here", crate::config::tilde(&cwd)));
        }
        let mut s = Session::new(account, cwd, self.bin.clone(), self.wake.clone());
        crate::prepare(&mut s, &self.cfg);
        // Handoffs are a window's business.
        s.handoff_tool = false;
        s.log = Some(Vec::new());
        s.start(v["resume"].as_str().filter(|r| !r.is_empty()).map(String::from), false);
        let id = self.next;
        self.next += 1;
        self.tabs.push(Tab { id, s, log: Vec::new(), seq: 0, subs: Vec::new() });
        Ok(id)
    }

    fn pump(&mut self) {
        let mut out = Vec::new();
        for t in &mut self.tabs {
            t.s.pump();
            let Some(l) = t.s.log.as_mut() else { continue };
            if l.is_empty() {
                continue;
            }
            let mut new = Vec::new();
            let mut ended = None;
            for mut e in l.drain(..) {
                t.seq += 1;
                e["n"] = json!(t.seq);
                if e["o"]["type"] == "result" {
                    ended = Some(t.seq);
                }
                t.log.push(e.clone());
                new.push(e);
            }
            if let Some(n) = ended {
                t.log.retain(|e| e["o"]["type"] != "stream_event" || e["n"].as_u64().unwrap_or(0) > n);
            }
            if !t.subs.is_empty() {
                out.push((t.subs.clone(), json!({"ev": "log", "tab": t.id, "lines": new})));
            }
        }
        for (subs, msg) in out {
            for c in subs {
                self.say(c, &msg);
            }
        }
    }
}

/// How a host tab's engine ended, as the host said (exit status, stderr's last lines).
type Ended = Arc<Mutex<Option<(i32, Vec<String>)>>>;

/// Where each attached tab's log goes (by tab), and how its engine ended.
type Routes = Arc<Mutex<HashMap<u64, (Sender<Ev>, Ended)>>>;

/// A window's connection to a host: this computer's (its socket), or another's (SSH).
pub struct Client {
    pub name: String,
    /// Which connection this is, to the host (its log says who sent what).
    pub me: u64,
    pub local: bool,
    w: Mutex<Box<dyn Write + Send>>,
    routes: Routes,
    replies: Mutex<Receiver<Value>>,
    alive: Arc<AtomicBool>,
    asked: std::sync::atomic::AtomicU64,
}

impl Client {
    /// The host on this computer, if one is running.
    pub fn local(wake: Waker) -> Option<Arc<Client>> {
        let s = UnixStream::connect(socket_path()).ok()?;
        // A limit for the hello only.
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let (r, t) = (s.try_clone().ok()?, s.try_clone().ok()?);
        let c = Client::over(Box::new(r), Box::new(s), true, wake)?;
        t.set_read_timeout(None).ok()?;
        Some(c)
    }

    fn over(r: Box<dyn Read + Send>, mut w: Box<dyn Write + Send>, local: bool, wake: Waker) -> Option<Arc<Client>> {
        let mut br = BufReader::new(r);
        w.write_all(b"{\"op\":\"hello\"}\n").ok()?;
        w.flush().ok()?;
        let mut line = String::new();
        br.read_line(&mut line).ok()?;
        let hello: Value = serde_json::from_str(&line).ok()?;
        if hello["version"].as_u64() != Some(VERSION) {
            return None;
        }
        let me = hello["conn"].as_u64()?;
        let routes: Routes = Arc::default();
        let (rtx, rrx) = channel();
        let alive = Arc::new(AtomicBool::new(true));
        {
            let (routes, alive) = (routes.clone(), alive.clone());
            std::thread::spawn(move || {
                // Back to waiting as long as it takes (the hello had a limit).
                let mut lines = br.lines();
                loop {
                    let line = match lines.next() {
                        Some(Ok(l)) => l,
                        Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
                        _ => break,
                    };
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    match v["ev"].as_str() {
                        Some("log") => {
                            let tab = v["tab"].as_u64().unwrap_or(0);
                            let routes = routes.lock().unwrap_or_else(|p| p.into_inner());
                            let Some((tx, ended)) = routes.get(&tab) else { continue };
                            for e in v["lines"].as_array().into_iter().flatten() {
                                let ev = if let Some(o) = e.get("o") {
                                    Ev::Line(o.clone())
                                } else if let Some(i) = e.get("i") {
                                    if e["by"].as_u64() == Some(me) {
                                        continue;
                                    }
                                    Ev::Sent(i.clone())
                                } else if e.get("restart").is_some() {
                                    Ev::Restart
                                } else if let Some(c) = e.get("closed") {
                                    let tail = e["stderr"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
                                    *ended.lock().unwrap_or_else(|p| p.into_inner()) = Some((c.as_i64().unwrap_or(-1) as i32, tail));
                                    Ev::Closed
                                } else {
                                    continue;
                                };
                                let _ = tx.send(ev);
                            }
                            wake();
                        }
                        Some("gone") => {
                            let tab = v["tab"].as_u64().unwrap_or(0);
                            if let Some((tx, ended)) = routes.lock().unwrap_or_else(|p| p.into_inner()).get(&tab) {
                                *ended.lock().unwrap_or_else(|p| p.into_inner()) = Some((0, vec!["it was stopped on the host".into()]));
                                let _ = tx.send(Ev::Closed);
                            }
                            wake();
                        }
                        _ => {
                            let _ = rtx.send(v);
                        }
                    }
                }
                alive.store(false, Ordering::Release);
                for (tx, ended) in routes.lock().unwrap_or_else(|p| p.into_inner()).values() {
                    *ended.lock().unwrap_or_else(|p| p.into_inner()) = Some((-1, vec!["the connection to the host closed".into()]));
                    let _ = tx.send(Ev::Closed);
                }
                wake();
            });
        }
        let name = hello["name"].as_str().unwrap_or("host").to_string();
        Some(Arc::new(Client { name, me, local, w: Mutex::new(w), routes, replies: Mutex::new(rrx), alive, asked: 0.into() }))
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn send(&self, v: &Value) -> bool {
        let mut line = v.to_string();
        line.push('\n');
        let mut w = self.w.lock().unwrap_or_else(|p| p.into_inner());
        w.write_all(line.as_bytes()).and_then(|_| w.flush()).is_ok()
    }

    /// Ask the host something and wait for its answer (a few seconds at most).
    pub fn ask(&self, mut v: Value) -> Option<Value> {
        let id = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        v["id"] = json!(id);
        let rx = self.replies.lock().unwrap_or_else(|p| p.into_inner());
        while rx.try_recv().is_ok() {}
        if !self.send(&v) {
            return None;
        }
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            match rx.recv_timeout(left) {
                Ok(r) if r["re"].as_u64() == Some(id) => return Some(r),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Follow tab `tab`: its log from the start, then live.
    pub fn link(self: &Arc<Self>, tab: u64) -> Link {
        let (tx, rx) = channel();
        let ended: Ended = Arc::default();
        self.routes.lock().unwrap_or_else(|p| p.into_inner()).insert(tab, (tx, ended.clone()));
        self.send(&json!({"op": "attach", "tab": tab, "from": 0}));
        Link { tab, client: self.clone(), rx, ended }
    }
}

/// A host tab's engine, as a window's Session has it.
pub struct Link {
    pub tab: u64,
    client: Arc<Client>,
    rx: Receiver<Ev>,
    ended: Ended,
}

impl Link {
    pub fn send(&self, line: &Value) -> bool {
        self.client.send(&json!({"op": "send", "tab": self.tab, "line": line}))
    }

    pub fn drain(&self) -> Vec<Ev> {
        self.rx.try_iter().collect()
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.ended.lock().ok()?.as_ref().map(|e| e.0)
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.ended.lock().ok().and_then(|e| e.as_ref().map(|e| e.1.clone())).unwrap_or_default()
    }

    /// The host's engine started again (resuming or forking a conversation).
    pub fn restart(&self, resume: Option<&str>, fork: bool) {
        self.client.send(&json!({"op": "restart", "tab": self.tab, "resume": resume, "fork": fork}));
    }

    /// The host is this computer (its tools' panels can be drawn here).
    pub fn local(&self) -> bool {
        self.client.local
    }

    pub fn me(&self) -> u64 {
        self.client.me
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.client.routes.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.tab);
        self.client.send(&json!({"op": "detach", "tab": self.tab}));
    }
}

/// Start a host on this computer, on its own (it outlives what started it), and wait for its
/// socket. True once it's there.
pub fn start_host() -> bool {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return false };
    let log = crate::config::state_dir().join("host.log");
    let _ = std::fs::create_dir_all(crate::config::state_dir());
    let err = std::fs::OpenOptions::new().create(true).append(true).open(&log).map(std::process::Stdio::from).unwrap_or_else(|_| std::process::Stdio::null());
    let spawned = std::process::Command::new(exe).arg("--host").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(err).process_group(0).spawn();
    if spawned.is_err() {
        return false;
    }
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if UnixStream::connect(socket_path()).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// `crud-code --attach-stdio`: this computer's host on stdin and stdout (a window on another
/// computer reaches it over SSH this way), starting one if none is running.
pub fn attach_stdio() -> i32 {
    let s = match UnixStream::connect(socket_path()) {
        Ok(s) => s,
        Err(_) if start_host() => match UnixStream::connect(socket_path()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("crud-code: can't reach the host: {e}");
                return 1;
            }
        },
        Err(e) => {
            eprintln!("crud-code: no host running, and one couldn't start: {e}");
            return 1;
        }
    };
    let Ok(mut to) = s.try_clone() else { return 1 };
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to);
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    let mut from = s;
    let _ = std::io::copy(&mut from, &mut std::io::stdout().lock());
    0
}
