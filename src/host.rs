//! The host: Crud-Code with no window (`crud-code --host`), its tabs' engines running under it
//! whether a window is open or not. A window (on this computer, through the host's socket; on
//! another, over SSH with `--attach-stdio`) opens one of its tabs by replaying the tab's log
//! (what Claude said, and what was sent to it) and then following it live; what the window sends
//! goes through the host. The host answers Crud-Code's own tools itself; questions and
//! permissions wait for a window to answer them.
//!
//! A window keeps one `Remote` per host it knows (this computer's, and each SSH address): its
//! connection comes back by itself when it drops, and the tabs open from it carry on from the
//! last entry they had.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::{Ev, Waker};
use crate::session::Session;

/// The protocol's version: a window and a host that say different ones don't talk.
pub const VERSION: u64 = 1;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The host's socket, beside the window's own (one per config). Over SSH there may be no
/// XDG_RUNTIME_DIR: the login's runtime folder is still where the host is.
pub fn socket_path() -> PathBuf {
    let own = crate::instance::socket_path().with_extension("host.sock");
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        let run = PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()));
        if run.is_dir()
            && let Some(n) = own.file_name()
        {
            return run.join("crud-code").join(n);
        }
    }
    own
}

/// This computer's hostname.
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "this computer".into())
}

static OWN_NAME: Mutex<String> = Mutex::new(String::new());

/// What this computer is called: its name in Settings › Hosts (`computer_name`), else its
/// hostname.
pub fn own_name() -> String {
    let n = lock(&OWN_NAME).clone();
    if n.is_empty() { hostname() } else { n }
}

pub fn set_own_name(cfg: &crate::config::Config) {
    *lock(&OWN_NAME) = cfg.computer_name.clone();
}

/// This computer's Crud-Code id, made once: computers with the same name are still told apart,
/// and this one is never taken for another.
pub fn computer_id() -> String {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let path = crate::config::state_dir().join("computer-id");
        if let Ok(s) = std::fs::read_to_string(&path)
            && s.trim().len() >= 16
        {
            return s.trim().to_string();
        }
        let mut b = [0u8; 12];
        let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
        let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&path, &id);
        id
    })
    .clone()
}

/// How other computers reach this one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Here {
    /// (what it's on: Network, Tailscale, WireGuard, VPN; the address to add there).
    pub addrs: Vec<(String, String)>,
    /// Its IP addresses.
    pub ips: Vec<String>,
    pub ssh: Sshd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Sshd {
    #[default]
    Missing,
    Off,
    On,
}

/// This computer's addresses (`ip` says), and whether its SSH server is on.
pub fn here() -> Here {
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty() && safe_name(u) == *u);
    let port = sshd_port();
    let ssh = if !["/usr/bin/sshd", "/usr/sbin/sshd"].iter().any(|p| Path::new(p).exists()) {
        Sshd::Missing
    } else if listening(port) {
        Sshd::On
    } else {
        Sshd::Off
    };
    let mut h = Here { ssh, ..Here::default() };
    if let Ok(o) = Command::new("ip").args(["-j", "-4", "addr", "show", "scope", "global"]).stdin(Stdio::null()).stderr(Stdio::null()).output()
        && let Ok(Value::Array(ifs)) = serde_json::from_slice::<Value>(&o.stdout)
    {
        for i in &ifs {
            let Some(kind) = net_kind(i["ifname"].as_str().unwrap_or("")) else { continue };
            for ip in i["addr_info"].as_array().into_iter().flatten().filter_map(|a| a["local"].as_str()) {
                let at = user.as_ref().map(|u| format!("{u}@")).unwrap_or_default();
                h.addrs.push((kind.to_string(), if port == 22 { format!("{at}{ip}") } else { format!("ssh://{at}{ip}:{port}") }));
                h.ips.push(ip.to_string());
            }
        }
    }
    h
}

/// What a network interface is on (None: containers' and VMs' own).
pub(crate) fn net_kind(ifname: &str) -> Option<&'static str> {
    let is = |p: &[&str]| p.iter().any(|p| ifname.starts_with(p));
    if is(&["tailscale"]) {
        Some("Tailscale")
    } else if is(&["wg"]) {
        Some("WireGuard")
    } else if is(&["tun", "tap", "ppp", "zt", "nebula"]) {
        Some("VPN")
    } else if is(&["docker", "br-", "virbr", "veth", "lxc", "podman", "vnet", "cni"]) {
        None
    } else {
        Some("Network")
    }
}

/// The port this computer's sshd takes (its config's first Port, includes too; else 22).
pub(crate) fn sshd_port() -> u16 {
    fn scan(path: &Path, depth: u32) -> Option<u16> {
        let text = std::fs::read_to_string(path).ok()?;
        for line in text.lines() {
            let line = line.trim().replacen('=', " ", 1);
            let mut w = line.split_whitespace();
            let Some(k) = w.next() else { continue };
            if k.eq_ignore_ascii_case("port") {
                if let Some(p) = w.next().and_then(|v| v.parse().ok()) {
                    return Some(p);
                }
            } else if k.eq_ignore_ascii_case("include") && depth < 4 {
                for pat in w {
                    let pat = if pat.starts_with('/') { PathBuf::from(pat) } else { Path::new("/etc/ssh").join(pat) };
                    let files = match (pat.parent(), pat.file_name().and_then(|n| n.to_str()).and_then(|n| n.split_once('*'))) {
                        (Some(dir), Some((pre, suf))) => {
                            let mut f: Vec<PathBuf> = std::fs::read_dir(dir)
                                .into_iter()
                                .flatten()
                                .flatten()
                                .map(|e| e.path())
                                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(pre) && n.ends_with(suf)))
                                .collect();
                            f.sort();
                            f
                        }
                        _ => vec![pat],
                    };
                    if let Some(p) = files.iter().find_map(|f| scan(f, depth + 1)) {
                        return Some(p);
                    }
                }
            } else if k.eq_ignore_ascii_case("match") {
                break;
            }
        }
        None
    }
    scan(Path::new("/etc/ssh/sshd_config"), 0).unwrap_or(22)
}

/// Something on this computer takes connections on `port`.
fn listening(port: u16) -> bool {
    let at = format!(":{port:04X}");
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|f| {
        std::fs::read_to_string(f).is_ok_and(|s| {
            s.lines().skip(1).any(|l| {
                let mut w = l.split_whitespace();
                w.nth(1).is_some_and(|local| local.ends_with(&at)) && w.nth(1) == Some("0A")
            })
        })
    })
}

/// The computer `addr` goes to, as ssh makes it out (its ~/.ssh/config aliases too).
fn target(addr: &str) -> String {
    if let Ok(o) = Command::new("ssh").args(["-G", "--", addr]).stdin(Stdio::null()).stderr(Stdio::null()).output()
        && o.status.success()
        && let Some(h) = String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("hostname "))
    {
        return h.trim().to_string();
    }
    host_part(addr)
}

/// The computer in an address, as written.
fn host_part(addr: &str) -> String {
    let a = addr.strip_prefix("ssh://").unwrap_or(addr);
    let a = a.rsplit_once('@').map_or(a, |(_, h)| h);
    if let Some(v6) = a.strip_prefix('[') {
        return v6.split(']').next().unwrap_or(v6).to_string();
    }
    a.split([':', '/']).next().unwrap_or(a).to_string()
}

/// `addr` is this computer itself, by its name (two computers with the same name: the name is
/// this one here) or one of `ips`: what it goes to, if so.
pub fn names_this_computer(addr: &str, ips: &[String]) -> Option<String> {
    let t = target(addr);
    is_me(&t, &hostname(), ips).then_some(t)
}

fn is_me(host: &str, me: &str, ips: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let me = me.to_ascii_lowercase();
    host == me || host.strip_suffix(".local") == Some(me.as_str()) || ips.contains(&host)
}

// ------------------------------------------------------------------------------- the host ---

enum In {
    Open(u64, UnixStream),
    Msg(u64, Value),
    Gone(u64),
    Wake,
    /// An answer worked out off the loop, for a connection.
    Reply(u64, Value),
    /// Tab `0`'s conversation before it was resumed here, read off the loop.
    Loaded(u64, Vec<crate::session::Block>),
    /// Connection `0`'s new tab `1` branching from before a prompt: where it starts, read off
    /// the loop (`crate::history::message_before`).
    Branch(u64, Value, Before),
}

/// Where a branch from before a prompt starts: None, the prompt isn't saved; Some(None), it's the
/// first (a fresh start); else the message it resumes at.
type Before = Option<Option<String>>;

struct Tab {
    id: u64,
    s: Session,
    /// Every entry so far, numbered ("n"); a finished turn's streamed pieces are let go (its
    /// whole messages say the same).
    log: Vec<Value>,
    seq: u64,
    /// The windows following it.
    subs: Vec<u64>,
    /// A resumed conversation's transcript, and how long it was when the tab started (what came
    /// before is its history; what came after is in the log).
    hist: Option<(PathBuf, u64)>,
    /// A handoff's question waiting in it (shown in the windows showing it).
    ask: Option<crate::ui::HandoffAsk>,
}

impl crate::ipc::Tab for Tab {
    fn id(&self) -> u64 {
        self.id
    }
    fn s(&self) -> &Session {
        &self.s
    }
    fn s_mut(&mut self) -> &mut Session {
        &mut self.s
    }
    fn ask(&self) -> Option<&crate::ui::HandoffAsk> {
        self.ask.as_ref()
    }
    fn set_ask(&mut self, a: Option<crate::ui::HandoffAsk>) {
        if a.is_some() || self.ask.is_some() {
            self.s.tell(crate::ipc::Event::Ask(a.clone()));
        }
        self.ask = a;
    }
    // (Only a window's user sends with /send.)
    fn queue_context(&mut self, _: &str) {}
    const NUMBERED: bool = false;
}

/// ask_work in a tab shown only in a window from before an update.
const OLD_WINDOW: &str =
    "Crud-Code was updated, and the window showing this tab is still the one from before: it can't show ask_work's questions. Restart Crud-Code (close and open its window), then ask again.";

struct Host {
    cfg: crate::config::Config,
    bin: String,
    wake: Waker,
    tabs: Vec<Tab>,
    next: u64,
    conns: HashMap<u64, UnixStream>,
    /// This run of the host (a window that comes back to a different one starts over).
    boot: String,
    /// Connections from another computer (through `--attach-stdio`).
    relayed: HashSet<u64>,
    /// Connections that said hello (the ones told about the tabs).
    greeted: HashSet<u64>,
    /// The tab list as the windows last had it.
    shown: Value,
    /// For answers worked out off the loop.
    tx: Sender<In>,
    /// Past conversations, read once (a window's search).
    index: Arc<Mutex<crate::search::Index>>,
    /// Its socket, for a host taking over to go on with (no moment without one).
    listener: Option<UnixListener>,
    /// When it last looked whether Crud-Code was updated here.
    checked: Instant,
    /// The last connection's number (a host taking over numbers on from it: a window knows its
    /// own messages by theirs).
    conn_last: u64,
    /// The tabs' handoffs (ask_scratch, ask_work), handed over here where they run.
    handoffs: crate::handoff::Handoffs,
    /// The tabs by when a window last sent to them, the latest last (where a handoff goes first).
    mru: Vec<u64>,
    /// Connections from windows that show what a tab's told (crate::ipc): one from before can't
    /// show a handoff's questions.
    tells: HashSet<u64>,
}

/// `crud-code --host`: serve until stopped (`handover`: taking over from the host before it,
/// its socket on stdin). The exit status.
pub fn run(bin: String, handover: Option<String>) -> i32 {
    crate::handoff::ON_HOST.store(true, std::sync::atomic::Ordering::Relaxed);
    // Found again by its id when its address changes (another network, DHCP).
    crate::find::answer();
    let path = socket_path();
    let taken = handover.as_ref().and_then(|_| {
        let fd = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
        // (Not passed on to what this starts.)
        let _ = rustix::io::fcntl_setfd(std::io::stdin(), rustix::io::FdFlags::CLOEXEC);
        let l = UnixListener::from(fd);
        l.local_addr().ok().map(|_| l)
    });
    let listener = match taken {
        Some(l) => l,
        None => {
            if UnixStream::connect(&path).is_ok() {
                eprintln!("crud-code: a host is already running ({})", path.display());
                return 1;
            }
            let _ = std::fs::remove_file(&path);
            if let Some(d) = path.parent() {
                let _ = std::fs::create_dir_all(d);
                let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
            }
            match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("crud-code: can't listen at {}: {e}", path.display());
                    return 1;
                }
            }
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let kept = listener.try_clone().ok();
    // What the host before this one handed over.
    let saved: Option<Value> = handover.map(|f| {
        let v = std::fs::read_to_string(&f).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let _ = std::fs::remove_file(&f);
        v
    });
    let conn_last = saved.as_ref().and_then(|v| v["conn"].as_u64()).unwrap_or(0);
    let (tx, rx) = channel();
    let wake: Waker = {
        let tx = Mutex::new(tx.clone());
        Arc::new(move || {
            let _ = lock(&tx).send(In::Wake);
        })
    };
    let tx2 = tx.clone();
    std::thread::spawn(move || accept(listener, tx2, conn_last));
    // Looked at now and then: whether Crud-Code was updated here.
    let tick = tx.clone();
    std::thread::spawn(move || {
        while tick.send(In::Wake).is_ok() {
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    eprintln!("crud-code: host listening at {}", path.display());
    let boot = format!("{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let cfg = crate::config::Config::load();
    set_own_name(&cfg);
    let mut h = Host {
        cfg,
        bin,
        wake,
        tabs: Vec::new(),
        next: 1,
        conns: HashMap::new(),
        boot,
        relayed: HashSet::new(),
        greeted: HashSet::new(),
        shown: Value::Null,
        tx: tx.clone(),
        index: Arc::default(),
        listener: kept,
        checked: Instant::now(),
        conn_last,
        handoffs: crate::handoff::Handoffs::new(),
        mru: Vec::new(),
        tells: HashSet::new(),
    };
    if let Some(v) = saved {
        h.carry_on(&v);
    }
    while let Ok(first) = rx.recv() {
        h.take(first);
        while let Ok(m) = rx.try_recv() {
            h.take(m);
        }
        h.pump();
        h.show_tabs();
        h.hand_over();
    }
    0
}

/// This host's program, if it's been replaced since it started (Crud-Code updated): the new one.
fn replaced() -> Option<PathBuf> {
    let p = std::fs::read_link("/proc/self/exe").ok()?;
    let new = PathBuf::from(p.to_str()?.strip_suffix(" (deleted)")?);
    new.is_file().then_some(new)
}

/// Connections as they come, numbered on from `last`.
fn accept(listener: UnixListener, tx: Sender<In>, last: u64) {
    for (n, s) in listener.incoming().enumerate() {
        let Ok(s) = s else { continue };
        let id = last + n as u64 + 1;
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
                self.conn_last = self.conn_last.max(id);
                self.conns.insert(id, s);
            }
            In::Gone(id) => self.drop_conn(id),
            In::Reply(c, r) => self.say(c, &r),
            In::Loaded(tab, blocks) => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    t.s.splice_front(0, blocks);
                    t.s.version += 1;
                }
            }
            In::Branch(c, v, before) => {
                let mut r = self.made(&v, Some(before));
                if let Some(re) = v.get("id") {
                    r["re"] = re.clone();
                }
                self.say(c, &r);
            }
            In::Msg(c, v) => {
                if let Some(mut r) = self.op(c, &v) {
                    if let Some(re) = v.get("id") {
                        r["re"] = re.clone();
                    }
                    self.say(c, &r);
                }
                if v["op"] == "hello" {
                    self.greeted.insert(c);
                    let t = json!({"ev": "tabs", "tabs": self.list()});
                    self.say(c, &t);
                }
            }
        }
    }

    fn drop_conn(&mut self, id: u64) {
        self.conns.remove(&id);
        self.relayed.remove(&id);
        self.greeted.remove(&id);
        self.tells.remove(&id);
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

    /// The tab list to every window, when it changed.
    fn show_tabs(&mut self) {
        let now = json!(self.list());
        if now == self.shown {
            return;
        }
        let msg = json!({"ev": "tabs", "tabs": now});
        self.shown = now;
        for c in self.greeted.iter().copied().collect::<Vec<_>>() {
            self.say(c, &msg);
        }
    }

    /// A window's request: the reply, if it gets one.
    fn op(&mut self, c: u64, v: &Value) -> Option<Value> {
        let tab = v["tab"].as_u64().unwrap_or(0);
        let t = self.tabs.iter_mut().find(|t| t.id == tab);
        match v["op"].as_str().unwrap_or("") {
            "hello" => {
                // (A window that shows the host's questions: one older doesn't.)
                if v["tells"] == true {
                    self.tells.insert(c);
                }
                let accounts: Vec<&str> = self.cfg.accounts.iter().map(|a| a.name.as_str()).collect();
                set_own_name(&crate::config::Config::load());
                Some(json!({"ev": "hello", "version": VERSION, "conn": c, "name": own_name(), "id": computer_id(), "boot": self.boot, "accounts": accounts}))
            }
            // Said by `--attach-stdio` itself, before what it relays.
            "relay" => {
                self.relayed.insert(c);
                None
            }
            "list" => Some(json!({"ev": "tabs", "tabs": self.list()})),
            // A branch from before a prompt: where it starts read off the loop first.
            "new" if v["before"].is_string() && v["resume"].as_str().is_some_and(|r| !r.is_empty()) => {
                let name = v["account"].as_str().unwrap_or("");
                let account = if name.is_empty() { self.cfg.account(&self.cfg.default_account) } else { self.cfg.account(name) };
                let Some(account) = account.cloned() else { return Some(self.made(v, None)) };
                let cwd = crate::config::expand(v["cwd"].as_str().unwrap_or(""));
                let path = account.projects_dir(&cwd).join(format!("{}.jsonl", v["resume"].as_str().unwrap_or("")));
                let (tx, wake, v2) = (self.tx.clone(), self.wake.clone(), v.clone());
                let work = move || {
                    let before = crate::history::message_before(&path, v2["before"].as_str().unwrap_or(""));
                    let _ = tx.send(In::Branch(c, v2, before));
                    wake();
                };
                if std::thread::Builder::new().name("branch".into()).spawn(work).is_err() {
                    return Some(json!({"ev": "error", "error": "couldn't start the branch (no thread to be had)"}));
                }
                None
            }
            "new" => Some(self.made(v, None)),
            "attach" => {
                let Some(t) = t else { return Some(json!({"ev": "gone", "tab": tab})) };
                let from = v["from"].as_u64().unwrap_or(0);
                if !t.subs.contains(&c) {
                    t.subs.push(c);
                }
                let lines: Vec<Value> = t.log.iter().filter(|e| e["n"].as_u64().unwrap_or(0) >= from).cloned().collect();
                // From the start: what was there before the window opened the tab. From further on:
                // what it missed while its link was down, new to it.
                Some(json!({"ev": "log", "tab": tab, "lines": lines, "old": from == 0}))
            }
            // What the New tab page needs to start tabs here: the accounts, the folder mappings and
            // the folders worth offering.
            "launcher" => {
                self.cfg = crate::config::Config::load();
                let cfg = self.cfg.clone();
                self.later(c, v, move || crate::place::info_answer(&cfg));
                None
            }
            // The git page of a window on another computer: git run here, in the tab's sandbox.
            "git" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (q, sandbox) = (v.clone(), t.s.opts.sandbox.clone());
                self.later(c, v, move || crate::gitview::serve(&q, sandbox));
                None
            }
            // A file browser's folder, or a file's preview, for a window on another computer.
            "picture" | "files" => {
                let q = v.clone();
                self.later(c, v, move || crate::pics::serve(&q).unwrap_or_default());
                None
            }
            // A file a tab here hands to a tab elsewhere (ask_tab's files): a piece of it, as the
            // tab's sandbox sees it.
            "get" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (q, sandbox) = (v.clone(), t.s.sandbox.clone());
                self.later(c, v, move || crate::share::serve_get(&q, sandbox.as_ref()));
                None
            }
            // One handed to a tab here: a piece of it, into its folder's inbox.
            "put" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (q, dir) = (v.clone(), t.s.cwd.clone());
                self.later(c, v, move || crate::share::serve_put(&q, &dir));
                None
            }
            // A folder's subfolders (a path typed on the New tab page), or its entries (@ there).
            "ls" => Some(crate::place::ls_answer(v)),
            // The Claude sessions running here, on each account (this host's tabs said so).
            "running" => {
                // (A tab is known by its conversation, and by the id its engine runs under before
                // it has one.)
                let mine: HashMap<String, u64> = self.tabs.iter().flat_map(|t| [&t.s.session_id, &t.s.engine_id].into_iter().filter(|s| !s.is_empty()).map(move |s| (s.clone(), t.id))).collect();
                let (bin, accounts) = (self.bin.clone(), self.cfg.accounts.clone());
                self.later(c, v, move || {
                    let (live, errors) = crate::running::list_running(&bin, &accounts);
                    crate::place::running_answer(&live, &mine, &errors)
                });
                None
            }
            // Past conversations here with these words, on any account.
            "search" => {
                let (index, accounts, words) = (self.index.clone(), self.cfg.accounts.clone(), v["words"].as_str().unwrap_or("").to_string());
                self.later(c, v, move || crate::place::search_answer(&words, &lock(&index).search(&accounts, &words, 200)));
                None
            }
            // Past conversations here by name, on any account.
            "past" => {
                let accounts = self.cfg.accounts.clone();
                self.later(c, v, move || crate::place::past_answer(&crate::sessions::list(&accounts, |_| {})));
                None
            }
            // A live panel's figures now (a window on another computer showing it asks each second).
            "panel" => {
                let now = t.and_then(|t| t.s.shared.get(v["key"].as_str().unwrap_or(""))).and_then(|p| p.now());
                Some(json!({"ev": "panel", "tab": tab, "view": now}))
            }
            // What the tab resumed (only its host knows); with `session`, a saved conversation
            // (below).
            "history" if v["session"].is_null() => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let text = t.hist.as_ref().map(|(p, len)| crate::place::transcript_end(p, *len)).unwrap_or_default();
                Some(json!({"ev": "history", "tab": tab, "text": text}))
            }
            // /rename: saved here, and the tab takes the name.
            "rename" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let r = crate::place::serve(&crate::place::Here::of(&t.s), v);
                if r.as_ref().is_some_and(|r| r["ev"] == "ok") {
                    t.s.renamed(v["name"].as_str().unwrap_or("").trim());
                }
                r
            }
            // /worktree remove in a window: removed here, unless one of this host's tabs works in it.
            "worktree_remove" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (cwd, name, force) = (t.s.cwd.clone(), v["name"].as_str().unwrap_or("").to_string(), v["force"] == true);
                let busy: Vec<PathBuf> = self.tabs.iter().map(|o| o.s.cwd.clone()).collect();
                self.later(c, v, move || json!({"ev": "said", "note": crate::worktree::remove_named(&cwd, &name, force, |p| busy.iter().any(|b| b == p))}));
                None
            }
            // A file for a window's viewer, from no tab: from home.
            "read" if t.is_none() => Some(crate::place::read_answer(&crate::config::home(), v)),
            // The rest of a tab's questions, answered as a window here answers them itself.
            "history" | "sessions" | "prompts" | "notes" | "export" | "mcp" | "logout" | "read" | "bang" | "memory" | "worktrees" | "settings" | "save" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (here, q) = (crate::place::Here::of(&t.s), v.clone());
                self.later(c, v, move || crate::place::serve(&here, &q).unwrap_or_default());
                None
            }
            // How the engine runs, changed in a window (/model, /effort, /context): kept here, and
            // the engine started again on the same conversation if it has to be.
            "set" => {
                if let Some(t) = t {
                    let o = &v["opts"];
                    let text = |k: &str| o[k].as_str().map(String::from);
                    if o.get("model").is_some() {
                        t.s.opts.model = text("model");
                    }
                    if o.get("effort").is_some() {
                        t.s.opts.effort = text("effort");
                    }
                    if o.get("autocompact").is_some() {
                        t.s.opts.autocompact = text("autocompact");
                    }
                    if v["restart"] == true {
                        t.s.restart();
                    }
                }
                None
            }
            // /add-dir: the folder checked here (this computer's sandbox rules) and added.
            "add_dir" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let (error, note) = crate::add_dir_to(&self.cfg, &mut t.s, v["path"].as_str().unwrap_or(""));
                Some(json!({"ev": "added", "error": error, "note": note, "dirs": t.s.opts.add_dirs}))
            }
            // The tab's status line (its settings' statusLine command), run here.
            "statusline" => {
                let Some(t) = t else { return Some(json!({"ev": "error", "error": "that tab is gone"})) };
                let spec = t.s.settings_detail.as_ref().and_then(|d| d.get("effective")).and_then(crate::statusline::Spec::from_settings);
                let Some(spec) = spec.filter(|_| t.s.blocked.is_none()) else { return Some(json!({"ev": "statusline", "out": null})) };
                let r = crate::statusline::Run {
                    command: spec.command,
                    cwd: t.s.cwd.clone(),
                    config_dir: t.s.opts.config_dir.clone(),
                    sandbox: t.s.opts.sandbox.clone(),
                    input: v["input"].as_str().unwrap_or("").to_string(),
                    cols: v["cols"].as_i64().unwrap_or(80) as i32,
                    lines: v["lines"].as_i64().unwrap_or(24) as i32,
                    away: None,
                };
                self.later(c, v, move || json!({"ev": "statusline", "out": crate::statusline::run_once(&r)}));
                None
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
                    self.mru.retain(|&x| x != tab);
                    self.mru.push(tab);
                }
                None
            }
            // A window's user answered a handoff's question in tab `tab` (`show`: and wants the tab
            // it went to in front: said back, with what it is).
            "handoff" => {
                let (id, choice, show) = (v["handoff"].as_u64().unwrap_or(0), v["choice"].as_u64().unwrap_or(0) as usize, v["show"] == true);
                // (Answered elsewhere meanwhile, and asking something else now: not this answer's.)
                let kind = serde_json::from_value::<crate::ui::AskKind>(v["kind"].clone()).ok();
                if kind.is_some_and(|k| !self.handoffs.asking(id, k)) {
                    return Some(json!({"ev": "handoff"}));
                }
                let open = self.handoffs.answer(&self.cfg, &mut self.tabs, id, choice, show);
                self.open_for_handoffs(open);
                match self.handoffs.switch_to.take().filter(|&t| t != u64::MAX) {
                    Some(to) => Some(json!({"ev": "handoff", "show": to, "info": self.list().into_iter().find(|t| t["tab"] == to)})),
                    None => Some(json!({"ev": "handoff"})),
                }
            }
            // Ctrl+B in a window while Claude in tab `tab` waits on a handoff: it stops waiting.
            "background" => {
                t?;
                let moved = self.handoffs.background(&mut self.tabs, tab);
                Some(json!({"ev": "background", "moved": moved}))
            }
            // /check typed in a window: run here, where the tab runs; its panel shared.
            "check" => {
                let t = t?;
                match v["cmd"].as_str().map(str::trim).filter(|c| !c.is_empty()) {
                    Some(cmd) => {
                        t.s.check_here(cmd);
                        Some(json!({"ev": "check"}))
                    }
                    None => Some(json!({"ev": "error", "error": "no command"})),
                }
            }
            // A display tool's panel a window's user typed a command for: worked out here, where the
            // tab runs, and shared as Claude's are.
            "tool" => {
                let t = t?;
                if t.s.show_here(v["name"].as_str().unwrap_or(""), v["args"].clone()) { Some(json!({"ev": "tool"})) } else { Some(json!({"ev": "error", "error": format!("no tool {}", v["name"])})) }
            }
            "restart" => {
                let t = t?;
                let resume = v["resume"].as_str().map(String::from);
                let fork = v["fork"].as_bool().unwrap_or(false);
                // Another conversation (one resumed, a copy, a new one): what it said before, for
                // windows that attach later, instead of the last one's lines; the other windows
                // showing the tab read it again.
                let mut others = Vec::new();
                if fork || resume.as_deref() != Some(t.s.session_id.as_str()) {
                    let st = resume.as_deref().and_then(|id| crate::history::session(&t.s.account, &t.s.cwd, id));
                    t.hist = st.as_ref().and_then(|st| Some((st.path.clone(), std::fs::metadata(&st.path).ok()?.len())));
                    // (Its saved name; a copy has none yet.)
                    t.s.name = st.and_then(|st| st.name).filter(|_| !fork);
                    t.log.clear();
                    others = t.subs.iter().copied().filter(|&s| s != c).collect();
                }
                // (What its agents say is asked of the engine as it starts.)
                t.s.agent_views = crate::config::Config::load().agent_views;
                t.s.start(resume, fork);
                for s in others {
                    self.say(s, &json!({"ev": "switched", "tab": tab}));
                }
                None
            }
            "close" => {
                let Some(i) = self.tabs.iter().position(|t| t.id == tab) else { return Some(json!({"ev": "closed", "tab": tab})) };
                let t = self.tabs.remove(i);
                self.mru.retain(|&x| x != tab);
                for &s in &t.subs {
                    self.say(s, &json!({"ev": "gone", "tab": tab}));
                }
                // Once its engine has stopped: a scratch chat not kept goes, and a worktree it made
                // goes if nothing was done in it (else kept, and said). Not a tab going on in a
                // window here, in the same folder.
                let moving = v["moving"] == true;
                let scratch = (t.s.scratch && !t.s.kept && !moving).then(|| t.s.cwd.clone());
                let wt = t.s.worktree.clone().filter(|w| w.created && !moving && w.path.is_dir() && !self.tabs.iter().any(|o| o.s.cwd == w.path));
                self.later(c, v, move || {
                    drop(t);
                    if let Some(folder) = scratch {
                        crate::scratch::discard(&folder);
                    }
                    json!({"ev": "closed", "tab": tab, "note": wt.as_ref().and_then(crate::worktree::tidy)})
                });
                None
            }
            // /keep in a scratch tab: kept here, under `name`.
            "keep" => {
                if let Some(t) = t
                    && t.s.scratch
                {
                    let name = v["name"].as_str().unwrap_or("").to_string();
                    t.s.kept = true;
                    t.s.scratch_name = Some(name.clone());
                    if v["named"] == true {
                        t.s.name = Some(name.clone());
                    }
                    crate::scratch::keep(&t.s.cwd, &name);
                    if !t.s.session_id.is_empty() {
                        let _ = crate::history::set_name(&t.s.account, &t.s.cwd, &t.s.session_id.clone(), &name);
                    }
                }
                None
            }
            "stop" if self.relayed.contains(&c) => Some(json!({"ev": "error", "error": "the host is stopped from its own computer"})),
            "stop" => {
                let _ = std::fs::remove_file(socket_path());
                // (exit runs no destructors: the engines go first, then scratch chats not kept.)
                for t in std::mem::take(&mut self.tabs) {
                    let folder = (t.s.scratch && !t.s.kept).then(|| t.s.cwd.clone());
                    drop(t);
                    if let Some(f) = folder {
                        crate::scratch::discard(&f);
                    }
                }
                std::process::exit(0)
            }
            // Asked something it doesn't know (a window from a newer Crud-Code): said at once.
            _ => v.get("id").map(|_| json!({"ev": "error", "error": "unknown", "unknown": v["op"]})),
        }
    }

    /// Crud-Code was updated here: once no tab is in the middle of something (a turn, a question,
    /// work in the background), the new one carries on with them: the same tabs, each resumed,
    /// the windows following as after a dropped connection; its socket open all along.
    fn hand_over(&mut self) {
        if self.checked.elapsed() < Duration::from_secs(5) {
            return;
        }
        self.checked = Instant::now();
        let Some(exe) = replaced() else { return };
        if self.tabs.iter().any(|t| t.s.busy || t.s.perm.is_some() || !t.s.tasks.is_empty()) {
            return;
        }
        let Some(l) = self.listener.as_ref().and_then(|l| l.try_clone().ok()) else { return };
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|t| {
                let o = &t.s.opts;
                json!({"id": t.id, "seq": t.seq, "account": t.s.account.name, "cwd": t.s.cwd, "session": t.s.session_id, "name": t.s.name,
                    "scratch": t.s.scratch, "kept": t.s.kept, "scratch_name": t.s.scratch_name, "scratch_ids": t.s.scratch_ids, "topic": t.s.topic,
                    "model": o.model, "effort": o.effort, "add_dirs": o.add_dirs, "autocompact": o.autocompact, "mode": t.s.permission_mode, "remote": t.s.remote.kept()})
            })
            .collect();
        let file = crate::config::state_dir().join(format!("host-handover-{}.json", std::process::id()));
        let saved = json!({"boot": self.boot, "next": self.next, "conn": self.conn_last, "tabs": tabs});
        let wrote = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&file).and_then(|mut f| f.write_all(saved.to_string().as_bytes()));
        if let Err(e) = wrote {
            eprintln!("crud-code: Crud-Code was updated, but the host can't hand over ({e})");
            return;
        }
        eprintln!("crud-code: Crud-Code was updated: handing over to {}", exe.display());
        // Its engines stop first (each conversation is saved as it goes).
        let subs: Vec<(u64, Vec<u64>)> = self.tabs.drain(..).map(|t| (t.id, t.subs.clone())).collect();
        use std::os::unix::process::CommandExt;
        let e = Command::new(&exe).arg("--host").arg("--claude-bin").arg(&self.bin).arg("--handover").arg(&file).stdin(Stdio::from(OwnedFd::from(l))).exec();
        eprintln!("crud-code: couldn't hand over ({e}): carrying on here");
        let _ = std::fs::remove_file(&file);
        self.carry_on(&saved);
        // (Still shown in the same windows.)
        for (id, s) in subs {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                t.subs = s;
            }
        }
    }

    /// The tabs of the host before this one (`hand_over`), each resumed where it was.
    fn carry_on(&mut self, saved: &Value) {
        if let Some(b) = saved["boot"].as_str() {
            self.boot = b.to_string();
        }
        self.next = self.next.max(saved["next"].as_u64().unwrap_or(1));
        self.cfg = crate::config::Config::load();
        for t in saved["tabs"].as_array().into_iter().flatten() {
            let Some(account) = t["account"].as_str().and_then(|a| self.cfg.account(a)).cloned() else { continue };
            let cwd = PathBuf::from(t["cwd"].as_str().unwrap_or(""));
            if !cwd.is_dir() {
                continue;
            }
            let id = t["session"].as_str().filter(|s| !s.is_empty()).map(String::from);
            let st = id.as_deref().and_then(|i| crate::history::session(&account, &cwd, i));
            let hist = st.as_ref().and_then(|st| Some((st.path.clone(), std::fs::metadata(&st.path).ok()?.len())));
            let mut s = Session::new(account, cwd, self.bin.clone(), self.wake.clone());
            s.scratch = t["scratch"] == true;
            s.kept = t["kept"] == true;
            s.scratch_name = t["scratch_name"].as_str().map(String::from);
            // (A handoff's scratch tab: named for its task, which ask_scratch's `tab` goes by.)
            s.topic = t["topic"].as_str().map(String::from);
            s.scratch_ids = t["scratch_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            s.opts.model = t["model"].as_str().map(String::from);
            s.opts.effort = t["effort"].as_str().map(String::from);
            s.opts.add_dirs = t["add_dirs"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            if let Some(m) = t["mode"].as_str() {
                s.permission_mode = m.to_string();
            }
            s.remote.keep(t["remote"].as_bool());
            crate::prepare(&mut s, &self.cfg);
            s.opts.autocompact = t["autocompact"].as_str().map(String::from);
            s.log = Some(Vec::new());
            let tab = t["id"].as_u64().unwrap_or(0);
            match id {
                // What it said so far (its title, for windows that open it later): read off the
                // loop, put in front once it's in.
                Some(id) => {
                    s.follow_from = hist.as_ref().map(|h| h.1);
                    s.resume(id, false, Vec::new());
                    if let Some(path) = st.map(|st| st.path) {
                        let (tx, wake) = (self.tx.clone(), self.wake.clone());
                        let _ = std::thread::Builder::new().name("history".into()).spawn(move || {
                            let _ = tx.send(In::Loaded(tab, crate::history::load(&path)));
                            wake();
                        });
                    }
                }
                None => s.start(None, false),
            }
            s.name = t["name"].as_str().map(String::from);
            self.next = self.next.max(tab + 1);
            self.tabs.push(Tab { id: tab, s, log: Vec::new(), seq: t["seq"].as_u64().unwrap_or(0), subs: Vec::new(), hist, ask: None });
        }
        eprintln!("crud-code: carrying on with {} tabs", self.tabs.len());
    }

    /// Answer `v` from a thread of its own (what takes a while shouldn't hold the tabs up).
    fn later(&self, c: u64, v: &Value, work: impl FnOnce() -> Value + Send + 'static) {
        let (tx, re, wake) = (self.tx.clone(), v.get("id").cloned(), self.wake.clone());
        std::thread::spawn(move || {
            let mut r = work();
            if let Some(re) = re {
                r["re"] = re;
            }
            let _ = tx.send(In::Reply(c, r));
            wake();
        });
    }

    fn list(&self) -> Vec<Value> {
        self.tabs
            .iter()
            .map(|t| {
                json!({"tab": t.id, "account": t.s.account.name, "work": t.s.account.is_work(), "cwd": t.s.cwd, "title": t.s.title(), "busy": t.s.busy,
                    "status": t.s.status, "asks": t.s.perm.is_some() || t.ask.is_some(), "alive": t.s.alive, "resumed": t.hist.is_some(), "session": t.s.session_id, "runs_as": t.s.engine_id, "pid": t.s.engine_pid(), "named": t.s.name, "plain": t.s.plain_title(),
                    "scratch": t.s.scratch, "kept": t.s.kept, "name": t.s.scratch_name, "topic": t.s.topic, "dirs": t.s.opts.add_dirs})
            })
            .collect()
    }

    /// A new tab as asked (`before`: a branch's start, read off the loop), and the answer.
    fn made(&mut self, v: &Value, before: Option<Before>) -> Value {
        match self.new_tab(v, before) {
            Ok(id) => json!({"ev": "new", "tab": id, "info": self.list().into_iter().find(|t| t["tab"] == id)}),
            Err(e) => json!({"ev": "error", "error": e}),
        }
    }

    fn new_tab(&mut self, v: &Value, before: Option<Before>) -> Result<u64, String> {
        // Accounts added since the host started count.
        self.cfg = crate::config::Config::load();
        let name = v["account"].as_str().unwrap_or("");
        let account = if name.is_empty() { self.cfg.account(&self.cfg.default_account) } else { self.cfg.account(name) };
        let account = account.cloned().ok_or_else(|| format!("there's no account {name} here"))?;
        let mut cwd = match v["cwd"].as_str().filter(|c| !c.is_empty()) {
            Some(c) => crate::config::expand(c),
            None if v["scratch"] == true => crate::scratch::open(&account).map_err(|e| format!("couldn't make a scratch folder: {e}"))?,
            None => crate::config::home(),
        };
        if !cwd.is_dir() {
            return Err(format!("{} isn't a folder here", crate::config::tilde(&cwd)));
        }
        // /worktree in a window: a tab in one of the folder's repository's worktrees, the one
        // there or one its engine makes (as a window makes it for a tab of its own).
        let mut making = None;
        if let Some(n) = v["worktree"].as_str() {
            let (top, name, path) = crate::worktree::plan(&cwd, n)?;
            if path.is_dir() {
                cwd = path;
            } else {
                cwd = top.clone();
                making = Some((top, name, path));
            }
        }
        // A scratch chat: deleted when its tab closes here, unless kept (a kept one goes on where
        // it left off).
        let scratch = crate::scratch::is_scratch(&cwd);
        let kept = if scratch { crate::scratch::kept_in(&cwd) } else { None };
        let mut resume = v["resume"].as_str().filter(|r| !r.is_empty()).map(String::from);
        if kept.is_some() && resume.is_none() {
            resume = crate::history::list(&account, &cwd, 1).into_iter().next().map(|st| st.id);
        }
        let mut fork = v["fork"].as_bool() == Some(true);
        let mut hist = resume.as_deref().and_then(|id| crate::history::session(&account, &cwd, id)).and_then(|st| Some((st.path.clone(), std::fs::metadata(&st.path).ok()?.len())));
        // A branch from before a prompt (`before`, its message id): a copy resumed at the message
        // before it (the window shows what came before; the first prompt: a fresh start).
        let mut resume_at = None;
        if let (Some(id), Some(prompt)) = (resume.clone(), v["before"].as_str()) {
            match before.unwrap_or_else(|| crate::history::message_before(&account.projects_dir(&cwd).join(format!("{id}.jsonl")), prompt)) {
                Some(Some(at)) => (resume_at, fork) = (Some(at), true),
                Some(None) => resume = None,
                None => return Err("that prompt isn't in the conversation saved there, so there's nothing to branch from".into()),
            }
            hist = None;
        }
        if scratch {
            if kept.is_none() {
                crate::scratch::adopt(&cwd);
            }
        } else {
            crate::launcher::remember(&account.name, &cwd);
        }
        let mut s = Session::new(account, cwd, self.bin.clone(), self.wake.clone());
        s.scratch = scratch;
        s.kept = kept.is_some();
        s.scratch_name = kept.map(|c| c.name).filter(|n| !n.is_empty());
        // As the tab it branches from ran (its model, effort and folders).
        let o = &v["opts"];
        s.opts.model = o["model"].as_str().map(String::from);
        s.opts.effort = o["effort"].as_str().map(String::from);
        s.opts.add_dirs = o["add_dirs"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
        if let Some(m) = o["mode"].as_str() {
            s.permission_mode = m.to_string();
        }
        crate::prepare(&mut s, &self.cfg);
        // (Its handoffs are handed over here, where it runs: `pump`.)
        s.log = Some(Vec::new());
        s.resume_at = resume_at;
        // (Running in another program here: followed from where the history windows get ends.)
        s.follow_from = hist.as_ref().map(|h| h.1);
        match making {
            Some((top, name, path)) => s.start_making_worktree(&top, &name, &path),
            None => s.start(resume, fork),
        }
        let id = self.next;
        self.next += 1;
        self.tabs.push(Tab { id, s, log: Vec::new(), seq: 0, subs: Vec::new(), hist, ask: None });
        Ok(id)
    }

    /// The tabs handoffs need, opened here (as a window opens them for its own tabs), each given
    /// its task.
    fn open_for_handoffs(&mut self, open: Vec<crate::handoff::Open>) {
        for o in open {
            let v = match &o.folder {
                Some(f) => json!({"account": o.account.name, "cwd": f}),
                None => json!({"account": o.account.name, "scratch": true, "opts": {"model": o.model}}),
            };
            match self.new_tab(&v, None) {
                Ok(tab) => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab)
                        && t.s.scratch
                    {
                        t.s.topic = o.topic.clone();
                    }
                    self.handoffs.started(o.id, &mut self.tabs, tab);
                    if self.handoffs.switch_to == Some(u64::MAX) {
                        self.handoffs.switch_to = Some(tab);
                    }
                }
                Err(e) => self.handoffs.failed(&self.cfg, o.id, &mut self.tabs, format!("Crud-Code couldn't open a tab for it: {e}")),
            }
        }
    }

    /// ask_tab calls naming a tab this host doesn't have: handed to the window showing the tab
    /// that asked (the newest), which has the others; or why not.
    fn relay_asks(&mut self) {
        let mut out = Vec::new();
        for i in 0..self.tabs.len() {
            if !self.tabs[i].s.mcp_calls.iter().any(|c| c.peer) {
                continue;
            }
            let (id, account) = (self.tabs[i].id, self.tabs[i].s.account.clone());
            let calls = std::mem::take(&mut self.tabs[i].s.mcp_calls);
            for c in calls {
                let name = c.tab.clone().unwrap_or_default();
                let why = match crate::handoff::tab_named(&self.tabs, id, &account, &name) {
                    crate::handoff::Found::None(why) if c.peer => why,
                    _ => {
                        self.tabs[i].s.mcp_calls.push(c);
                        continue;
                    }
                };
                match self.tabs[i].subs.iter().rev().find(|s| self.tells.contains(s)) {
                    Some(&conn) => out.push((
                        conn,
                        json!({"ev": "ask_tab", "tab": id, "call": {"request_id": c.request_id, "rpc_id": c.rpc_id, "task": c.task, "tab": name, "files": c.files, "background": c.background}}),
                    )),
                    None => self.tabs[i].s.mcp_result(&c, &format!("{why} (Tabs on other computers are reached through a Crud-Code window showing this tab, and none is.)"), true),
                }
            }
        }
        for (conn, v) in out {
            self.say(conn, &v);
        }
    }

    fn pump(&mut self) {
        for t in &mut self.tabs {
            t.s.pump();
            // Claude asked what Crud-Code can do, or how it stands here.
            for (req, rpc, view) in std::mem::take(&mut t.s.about_calls) {
                let text = if view == "status" { crate::about::status(&self.cfg, None, &t.s) } else { crate::about::features() };
                t.s.mcp_answer(&req, &rpc, &text, false);
            }
            // A scratch chat's sessions written down as they get ids (to delete with it).
            if t.s.scratch && !t.s.kept && !t.s.session_id.is_empty() && !t.s.scratch_ids.contains(&t.s.session_id) {
                t.s.scratch_ids.push(t.s.session_id.clone());
                crate::scratch::add_session(&t.s.cwd, &t.s.session_id);
            }
        }
        // A tab shown only in windows from before Crud-Code was updated here: they can't show
        // ask_work's questions, so Claude's told why rather than left waiting. (ask_scratch and
        // ask_tab ask nothing.)
        for t in &mut self.tabs {
            if t.s.mcp_calls.iter().all(|c| c.scratch || c.peer) || t.subs.is_empty() || t.subs.iter().any(|c| self.tells.contains(c)) {
                continue;
            }
            let (keep, refused): (Vec<_>, Vec<_>) = std::mem::take(&mut t.s.mcp_calls).into_iter().partition(|c| c.scratch || c.peer);
            t.s.mcp_calls = keep;
            for c in refused {
                t.s.mcp_result(&c, OLD_WINDOW, true);
            }
        }
        self.relay_asks();
        // Handoffs: new calls, cancelled ones, finished turns (what they tell goes in the logs).
        let open = self.handoffs.pump(&self.cfg, &mut self.tabs, &self.mru);
        self.open_for_handoffs(open);
        let mut out = Vec::new();
        for t in &mut self.tabs {
            // (What they told is in the log, for the windows.)
            t.s.events.clear();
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

// ----------------------------------------------------------------------------- a window's ---

/// How a host tab's engine ended, as the host said (exit status, stderr's last lines).
type Ended = Arc<Mutex<Option<(i32, Vec<String>)>>>;

/// A tab open from a host: where its entries go, and the last one it had.
struct Route {
    tx: Sender<Ev>,
    ended: Ended,
    last: u64,
}

/// A connection's questions waiting for answers, by id.
type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

type Routes = Arc<Mutex<HashMap<u64, Route>>>;

type Pipes = (Box<dyn Read + Send>, Box<dyn Write + Send>, Option<Arc<Mutex<String>>>, Option<UnixStream>);

/// One connection to a host.
struct Client {
    me: u64,
    w: Mutex<Box<dyn Write + Send>>,
    alive: AtomicBool,
    /// Questions waiting for their answers (by id): several can be asked at once.
    waiting: Waiting,
    asked: AtomicU64,
    /// ssh, for a host on another computer.
    child: Arc<Mutex<Option<Child>>>,
}

impl Client {
    fn send(&self, v: &Value) -> bool {
        let mut line = v.to_string();
        line.push('\n');
        let mut w = lock(&self.w);
        w.write_all(line.as_bytes()).and_then(|_| w.flush()).is_ok()
    }

    /// Ask the host something and wait for its answer (`secs` at most).
    fn ask(&self, mut v: Value, secs: u64) -> Option<Value> {
        let id = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        v["id"] = json!(id);
        let (tx, rx) = channel();
        lock(&self.waiting).insert(id, tx);
        let r = if self.send(&v) { rx.recv_timeout(Duration::from_secs(secs)).ok() } else { None };
        lock(&self.waiting).remove(&id);
        r
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(mut c) = lock(&self.child).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// How a host stands, for Settings.
#[derive(Clone, Debug, PartialEq)]
pub enum Standing {
    /// This computer's: no host running.
    Off,
    Connecting,
    Up,
    /// Crud-Code's key isn't on that computer yet (or that computer isn't trusted here yet).
    NeedsSetup(String),
    Failed(String),
}

#[derive(Default)]
struct St {
    client: Option<Arc<Client>>,
    name: String,
    boot: String,
    tabs: Vec<Value>,
    error: Option<String>,
    setup: bool,
    connecting: bool,
    tries: u32,
    next_try: Option<Instant>,
    /// Every connection this window has had to it: its own sends aren't news to it.
    mine: Vec<u64>,
    /// What tabs sent while it was away.
    queued: Vec<Value>,
    wanted: bool,
    /// Its tabs ended there (End, here or anywhere): the window closes them.
    gone: Vec<u64>,
    /// ask_tab calls its tabs made naming tabs it doesn't have: (its tab, the call).
    asks: Vec<(u64, Value)>,
    /// Where it's connected: the address it was added with, or one it was found at (with its id,
    /// whose kept key that address is checked by).
    via: Option<Via>,
}

/// Where a computer is connected: an address, and the id whose kept key it's checked by (None:
/// the address it was added with, checked as ssh always does).
type Via = (String, Option<String>);

/// A connection made: it, its hello, and where.
type Reached = (Arc<Client>, Value, Option<Via>);

/// A host a window knows: this computer's (`ssh` None), or one reached with `ssh <address>`.
pub struct Remote {
    pub ssh: Option<String>,
    wake: Waker,
    routes: Routes,
    st: Mutex<St>,
    changed: AtomicBool,
}

impl Remote {
    pub fn new(ssh: Option<String>, wake: Waker) -> Arc<Remote> {
        Arc::new(Remote { ssh, wake, routes: Arc::default(), st: Mutex::default(), changed: AtomicBool::new(true) })
    }

    pub fn local(&self) -> bool {
        self.ssh.is_none()
    }

    /// Its tabs ended since last asked.
    pub fn take_gone(&self) -> Vec<u64> {
        std::mem::take(&mut lock(&self.st).gone)
    }

    /// What it's called: this computer's own name; another's name once it said it (unless it's
    /// this one's too: then its address), else its address.
    pub fn name(&self) -> String {
        let Some(addr) = &self.ssh else { return own_name() };
        let st = lock(&self.st);
        if !st.name.is_empty() && st.name != own_name() { st.name.clone() } else { addr.clone() }
    }

    pub fn standing(&self) -> Standing {
        let st = lock(&self.st);
        if st.client.is_some() {
            Standing::Up
        } else if st.connecting && st.error.is_none() {
            // (Trying again after it failed: why it did stays up meanwhile.)
            Standing::Connecting
        } else if let Some(e) = &st.error {
            if self.local() {
                Standing::Off
            } else if st.setup {
                Standing::NeedsSetup(e.clone())
            } else {
                Standing::Failed(e.clone())
            }
        } else if self.local() {
            Standing::Off
        } else {
            Standing::Connecting
        }
    }

    pub fn tabs(&self) -> Vec<Value> {
        let st = lock(&self.st);
        if st.client.is_some() { st.tabs.clone() } else { Vec::new() }
    }

    /// Something Settings shows changed since this was last asked.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn changed(&self) {
        self.changed.store(true, Ordering::Release);
        (self.wake)();
    }

    /// Be connected (now, if it isn't, and again whenever it drops).
    pub fn want(self: &Arc<Self>) {
        {
            let mut st = lock(&self.st);
            st.wanted = true;
            st.next_try = None;
            st.tries = 0;
        }
        self.tick();
    }

    /// This computer's network changed: if it isn't connected, it's tried again now rather than
    /// after its wait.
    pub fn network_changed(self: &Arc<Self>) {
        if self.local() {
            return;
        }
        {
            let mut st = lock(&self.st);
            if st.client.is_some() || st.connecting {
                return;
            }
            st.tries = 0;
            st.next_try = None;
        }
        self.tick();
    }

    /// Try now, showing it's trying.
    pub fn retry(self: &Arc<Self>) {
        lock(&self.st).error = None;
        self.changed();
        self.want();
    }

    /// Connect again if it dropped and something wants it (called every frame: cheap).
    pub fn tick(self: &Arc<Self>) {
        let mut st = lock(&self.st);
        if st.client.is_some() || st.connecting || st.next_try.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let routed = !lock(&self.routes).is_empty();
        if !st.wanted && !routed {
            return;
        }
        if self.local() && !socket_path().exists() {
            st.error = Some("no host running".into());
            st.next_try = Some(Instant::now() + Duration::from_secs(2));
            drop(st);
            // This computer's host is gone, and its tabs with it.
            if routed {
                self.close_all("the host stopped");
            }
            return;
        }
        st.connecting = true;
        drop(st);
        self.changed();
        let me = self.clone();
        std::thread::spawn(move || me.connect());
    }

    /// For this computer's host: connected now (it's quick), or why not.
    pub fn connect_now(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut st = lock(&self.st);
            st.wanted = true;
            if st.client.as_ref().is_some_and(|c| c.alive.load(Ordering::Acquire)) {
                return Ok(());
            }
            if st.connecting {
                return Err("connecting".into());
            }
            st.connecting = true;
        }
        self.connect();
        let st = lock(&self.st);
        if st.client.is_some() { Ok(()) } else { Err(st.error.clone().unwrap_or_else(|| "the host didn't answer".into())) }
    }

    fn close_all(&self, why: &str) {
        for (_, r) in lock(&self.routes).drain() {
            *lock(&r.ended) = Some((-1, vec![why.to_string()]));
            let _ = r.tx.send(Ev::Closed);
        }
        lock(&self.st).queued.clear();
        (self.wake)();
    }

    fn connect(self: &Arc<Self>) {
        let r = self.reach();
        let mut st = lock(&self.st);
        st.connecting = false;
        match r {
            Ok((client, hello, via)) => {
                st.via = via;
                let boot = hello["boot"].as_str().unwrap_or("").to_string();
                let again = !st.boot.is_empty() && st.boot != boot;
                st.name = hello["name"].as_str().unwrap_or("").to_string();
                st.boot = boot;
                st.error = None;
                st.setup = false;
                st.tries = 0;
                st.next_try = None;
                st.mine.push(client.me);
                let queued = std::mem::take(&mut st.queued);
                st.client = Some(client.clone());
                drop(st);
                self.changed();
                if again {
                    let name = self.name();
                    self.close_all(&format!("the host on {name} started again"));
                } else {
                    for (tab, r) in lock(&self.routes).iter() {
                        client.send(&json!({"op": "attach", "tab": tab, "from": r.last + 1}));
                        let _ = r.tx.send(Ev::Link(true));
                    }
                    for v in queued {
                        client.send(&v);
                    }
                }
            }
            Err((e, setup)) => {
                st.error = Some(e);
                st.setup = setup;
                st.tries += 1;
                let secs = [1, 2, 4, 8, 15, 30][(st.tries as usize - 1).min(5)];
                st.next_try = Some(Instant::now() + Duration::from_secs(secs));
                // Waiting to be set up: not tried again by itself.
                if setup {
                    st.wanted = false;
                }
                drop(st);
                // This computer's host doesn't answer: it's gone, and its tabs with it.
                if self.local() && !lock(&self.routes).is_empty() {
                    self.close_all("the host stopped");
                }
                self.changed();
            }
        }
    }

    fn pipes(&self, child: &Arc<Mutex<Option<Child>>>, to: Option<(&str, Option<&str>)>) -> Result<Pipes, (String, bool)> {
        match to {
            None => {
                let s = UnixStream::connect(socket_path()).map_err(|e| (format!("no host running ({e})"), false))?;
                // A limit for the hello only (taken off through the third handle).
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let r = s.try_clone().map_err(|e| (e.to_string(), false))?;
                let t = s.try_clone().map_err(|e| (e.to_string(), false))?;
                Ok((Box::new(r), Box::new(s), None, Some(t)))
            }
            Some((addr, id)) => {
                if !valid_address(addr) {
                    return Err(("that address has characters ssh wouldn't take".into(), false));
                }
                if id.is_none()
                    && let Some(t) = names_this_computer(addr, &[])
                {
                    return Err((format!("{t} is this computer: add the other one by an address from its Settings › Hosts"), false));
                }
                let key = ensure_key().map_err(|e| (e, false))?;
                let mut c = Command::new("ssh");
                c.args(ssh_args(&key)).args(id.map(crate::find::found_opts).unwrap_or_default()).arg("--").arg(addr).args(["crud-code", "--attach-stdio"]);
                let mut ch = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| (format!("can't run ssh: {e}"), false))?;
                let (Some(i), Some(o), Some(e)) = (ch.stdin.take(), ch.stdout.take(), ch.stderr.take()) else { return Err(("ssh gave no pipes".into(), false)) };
                let err: Arc<Mutex<String>> = Arc::default();
                {
                    let err = err.clone();
                    std::thread::spawn(move || {
                        for l in BufReader::new(e).lines().map_while(Result::ok) {
                            let mut s = lock(&err);
                            s.push_str(&l);
                            s.push('\n');
                            if s.len() > 4000 {
                                let cut = (s.len() - 2000..s.len()).find(|&i| s.is_char_boundary(i)).unwrap_or(0);
                                s.drain(..cut);
                            }
                        }
                    });
                }
                *lock(child) = Some(ch);
                Ok((Box::new(o), Box::new(i), Some(err), None))
            }
        }
    }

    /// A connection and its hello, where it was added, else where it was found last, else
    /// wherever it's found on the networks this computer is on now (by its id, its key checked
    /// as kept); and where that was. Else why not (true: it needs setting up).
    fn reach(self: &Arc<Self>) -> Result<Reached, (String, bool)> {
        let Some(addr) = self.ssh.clone() else { return self.open(None).map(|(c, h)| (c, h, None)) };
        let Some(mut seen) = crate::find::seen(&addr) else {
            // Not connected to yet: as added. Connected, its id and key are kept.
            let (c, h) = self.open(Some((&addr, None)))?;
            if let Some(id) = h["id"].as_str().filter(|i| crate::find::valid_id(i)) {
                let _ = crate::find::keep_key(&addr, id);
                crate::find::note(&addr, &crate::find::Seen { id: id.to_string(), ..Default::default() });
            }
            return Ok((c, h, Some((addr, None))));
        };
        let target = crate::find::target(&addr).unwrap_or_default();
        let id = seen.id.clone();
        let at_found = |me: &Arc<Self>, ip: &str, port: u16| {
            let to = crate::find::address(&target.user, ip, port);
            if !target.proxied && !crate::find::answers(ip, port) {
                return None;
            }
            match me.open(Some((&to, Some(&id)))) {
                Ok((c, h)) if h["id"] == id.as_str() => Some((c, h, to)),
                _ => None,
            }
        };
        // Where it was reached last first: no waiting on an address that's gone.
        if seen.there_last
            && let Some((ip, port)) = seen.at.clone()
            && let Some((c, h, to)) = at_found(self, &ip, port)
        {
            return Ok((c, h, Some((to, Some(id)))));
        }
        let first = if target.proxied || crate::find::answers(&target.host, target.port) {
            match self.open(Some((&addr, None))) {
                // It, there: its key kept again (it may have been set up anew).
                Ok((c, h)) if h["id"] == id.as_str() => {
                    let _ = crate::find::keep_key(&addr, &id);
                    seen.there_last = false;
                    crate::find::note(&addr, &seen);
                    return Ok((c, h, Some((addr, None))));
                }
                Ok(_) => ("another computer is at that address now".to_string(), false),
                Err(e) => e,
            }
        } else {
            ("it can't be reached from here".to_string(), false)
        };
        // Not there: where it was found last, then wherever it answers now.
        let mut tried = Vec::new();
        for (ip, port) in seen.at.clone().into_iter().filter(|_| !seen.there_last).chain(crate::find::ask(&id)) {
            if ip == target.host || tried.contains(&(ip.clone(), port)) {
                continue;
            }
            tried.push((ip.clone(), port));
            if let Some((c, h, to)) = at_found(self, &ip, port) {
                seen.at = Some((ip, port));
                seen.there_last = true;
                crate::find::note(&addr, &seen);
                return Ok((c, h, Some((to, Some(id)))));
            }
        }
        Err(first)
    }

    /// ask_tab calls its tabs handed this window: (its tab, the call).
    pub fn take_asks(&self) -> Vec<(u64, Value)> {
        std::mem::take(&mut lock(&self.st).asks)
    }

    /// A line for tab `tab`'s engine there, as it is.
    pub fn send_line(&self, tab: u64, line: &Value) {
        self.send(json!({"op": "send", "tab": tab, "line": line}), true);
    }

    /// Where it was found, when that isn't the address it was added with.
    pub fn found_at(&self) -> Option<String> {
        lock(&self.st).via.clone().and_then(|(to, id)| id.map(|_| to))
    }

    /// Where ssh reaches it now (and the options that check its key there), for its terminals.
    pub fn ssh_to(&self) -> Option<(String, Vec<String>)> {
        let addr = self.ssh.clone()?;
        Some(match lock(&self.st).via.clone() {
            Some((to, Some(id))) => (to, crate::find::found_opts(&id)),
            _ => (addr, Vec::new()),
        })
    }

    /// A connection and its hello (`to`: over ssh, to that address, maybe checked by an id's kept
    /// key; None: this computer's host); else why not (true: it needs setting up).
    fn open(self: &Arc<Self>, to: Option<(&str, Option<&str>)>) -> Result<(Arc<Client>, Value), (String, bool)> {
        let child: Arc<Mutex<Option<Child>>> = Arc::default();
        let (r, mut w, err, socket) = self.pipes(&child, to)?;
        // Over SSH, the hello has a limit too: ssh goes if it hasn't come.
        let greeted = Arc::new(AtomicBool::new(false));
        if self.ssh.is_some() {
            let (child, greeted) = (child.clone(), greeted.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(25));
                if !greeted.load(Ordering::Acquire)
                    && let Some(c) = lock(&child).as_mut()
                {
                    let _ = c.kill();
                }
            });
        }
        let mut br = BufReader::new(r);
        let _ = w.write_all(b"{\"op\":\"hello\",\"tells\":true}\n").and_then(|_| w.flush());
        // (Anything before the hello isn't for this window yet.)
        let mut hello = None;
        for _ in 0..64 {
            let mut line = String::new();
            match br.read_line(&mut line) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["ev"] == "hello"
            {
                hello = Some(v);
                break;
            }
        }
        greeted.store(true, Ordering::Release);
        let Some(hello) = hello else {
            if let Some(mut c) = lock(&child).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            // (Its stderr's last words, once it's had time to say them.)
            std::thread::sleep(Duration::from_millis(150));
            let said = err.map(|e| lock(&e).clone()).unwrap_or_default();
            return Err(explain(&said));
        };
        if hello["version"].as_u64() != Some(VERSION) {
            return Err(("its Crud-Code is a different version: update both".into(), false));
        }
        if self.ssh.is_some() && hello["id"].as_str() == Some(computer_id().as_str()) {
            if let Some(mut c) = lock(&child).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            return Err(("that address is this computer: add the other one by an address from its Settings › Hosts".into(), false));
        }
        let me = hello["conn"].as_u64().ok_or(("no hello".to_string(), false))?;
        if let Some(t) = socket {
            let _ = t.set_read_timeout(None);
        }
        let waiting: Waiting = Arc::default();
        let client = Arc::new(Client { me, w: Mutex::new(w), alive: AtomicBool::new(true), waiting: waiting.clone(), asked: 0.into(), child });
        let (me2, weak) = (self.clone(), Arc::downgrade(&client));
        std::thread::spawn(move || me2.read(br, waiting, weak));
        Ok((client, hello))
    }

    /// The connection's reader: entries to their tabs, the tab list, replies.
    fn read(self: Arc<Self>, br: BufReader<Box<dyn Read + Send>>, waiting: Waiting, client: std::sync::Weak<Client>) {
        let answer = |v: Value| {
            if let Some(tx) = v["re"].as_u64().and_then(|re| lock(&waiting).remove(&re)) {
                let _ = tx.send(v);
            }
        };
        let mut lines = br.lines();
        while let Some(Ok(line)) = lines.next() {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            match v["ev"].as_str() {
                Some("log") => self.log(&v),
                Some("gone") => {
                    let tab = v["tab"].as_u64().unwrap_or(0);
                    lock(&self.st).gone.push(tab);
                    if let Some(r) = lock(&self.routes).remove(&tab) {
                        *lock(&r.ended) = Some((0, vec!["it was stopped on the host".into()]));
                        let _ = r.tx.send(Ev::Closed);
                    }
                    (self.wake)();
                }
                // Another window put the tab on another conversation: in order with its lines.
                Some("switched") => {
                    if let Some(r) = lock(&self.routes).get(&v["tab"].as_u64().unwrap_or(0)) {
                        let _ = r.tx.send(Ev::Switched);
                    }
                    (self.wake)();
                }
                // A tab there asks one it doesn't have (ask_tab): this window may.
                Some("ask_tab") => {
                    lock(&self.st).asks.push((v["tab"].as_u64().unwrap_or(0), v["call"].clone()));
                    (self.wake)();
                }
                Some("tabs") => {
                    lock(&self.st).tabs = v["tabs"].as_array().cloned().unwrap_or_default();
                    self.changed();
                    answer(v);
                }
                _ => answer(v),
            }
        }
        // (What was asked over it won't be answered now: not waited for to the end.)
        lock(&waiting).clear();
        if let Some(c) = client.upgrade() {
            c.alive.store(false, Ordering::Release);
            let mut st = lock(&self.st);
            if st.client.as_ref().is_some_and(|x| Arc::ptr_eq(x, &c)) {
                st.client = None;
            }
        }
        for r in lock(&self.routes).values() {
            let _ = r.tx.send(Ev::Link(false));
        }
        self.changed();
    }

    fn log(self: &Arc<Self>, v: &Value) {
        let tab = v["tab"].as_u64().unwrap_or(0);
        let mine = lock(&self.st).mine.clone();
        // (What was there before it was attached: pages Claude opened then aren't opened again.)
        let old = v["old"] == true;
        let mut routes = lock(&self.routes);
        let Some(r) = routes.get_mut(&tab) else { return };
        for e in v["lines"].as_array().into_iter().flatten() {
            let n = e["n"].as_u64().unwrap_or(0);
            if n <= r.last {
                continue;
            }
            r.last = n;
            let ev = if let Some(o) = e.get("o") {
                Ev::Line(o.clone())
            } else if let Some(w) = e.get("watch") {
                Ev::Watch(w.as_object().map(|o| (o.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32, o.get("what").and_then(Value::as_str).unwrap_or("elsewhere").to_string())))
            } else if let Some(w) = e.get("w").and_then(Value::as_array) {
                Ev::Followed(w.iter().filter_map(|x| Some((x[0].as_u64()?, x[1].as_str()?.as_bytes().to_vec()))).collect())
            } else if let Some(i) = e.get("i") {
                if e["by"].as_u64().is_some_and(|b| mine.contains(&b)) {
                    continue;
                }
                Ev::Sent(i.clone())
            } else if let (Some(key), Some(w)) = (e["panel"].as_str(), e.get("wire")) {
                let (me, k) = (Arc::downgrade(self), key.to_string());
                let fetch: crate::procs::Fetch = Box::new(move || me.upgrade()?.ask_now(json!({"op": "panel", "tab": tab, "key": k})).ok().map(|v| v["view"].clone()).filter(|v| !v.is_null()));
                match crate::panel::Panel::from_wire(w, fetch, self.wake.clone()) {
                    Some(p) => Ev::Panel(key.to_string(), Arc::new(p)),
                    None => continue,
                }
            } else if let Some(dir) = e["git"].as_str() {
                if old {
                    continue;
                }
                Ev::Git(PathBuf::from(dir), e["changes"] == true)
            } else if let Some(id) = e["files_for"].as_str() {
                let me = Arc::downgrade(self);
                let away = crate::pics::Away::new(Arc::new(move |v| me.upgrade().ok_or_else(|| "it's gone".to_string())?.ask_now(v)), self.wake.clone());
                let browse = e["browse"].as_object().map(|b| crate::browse::Browse {
                    dir: b.get("dir").and_then(Value::as_str).map(|d| Arc::from(Path::new(d))),
                    whole: b.get("whole").and_then(Value::as_bool) == Some(true),
                    folders: b.get("folders").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(|f| Arc::from(Path::new(f))).collect(),
                    away: Some(away.clone()),
                    ..Default::default()
                });
                Ev::Files(id.to_string(), browse, away.files(&e["files"]))
            } else if let Some(t) = e.get("tell") {
                match serde_json::from_value(t.clone()) {
                    Ok(ev) => Ev::Tell(ev, old),
                    Err(_) => continue,
                }
            } else if e.get("restart").is_some() {
                Ev::Restart
            } else if let Some(c) = e.get("closed") {
                let tail = e["stderr"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
                *lock(&r.ended) = Some((c.as_i64().unwrap_or(-1) as i32, tail));
                Ev::Closed
            } else {
                continue;
            };
            let _ = r.tx.send(ev);
        }
        drop(routes);
        (self.wake)();
    }

    fn client(&self) -> Option<Arc<Client>> {
        lock(&self.st).client.clone().filter(|c| c.alive.load(Ordering::Acquire))
    }

    /// To the host; `keep`: kept until it's back, if it's away.
    fn send(&self, v: Value, keep: bool) {
        match self.client() {
            Some(c) if c.send(&v) => {}
            _ if keep => lock(&self.st).queued.push(v),
            _ => {}
        }
    }

    /// Ask the host something on a thread of its own; `done` gets the answer (or why not).
    pub fn ask(self: &Arc<Self>, v: Value, done: impl FnOnce(Result<Value, String>) + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || done(me.ask_now(v)));
    }

    /// Ask and wait.
    pub fn ask_now(&self, mut v: Value) -> Result<Value, String> {
        let c = self.client().ok_or_else(|| format!("{} isn't connected", self.name()))?;
        // (`wait`: seconds for one that takes longer, like a `!` command; not sent.)
        let secs = v.as_object_mut().and_then(|o| o.remove("wait")).and_then(|w| w.as_u64()).unwrap_or(20);
        match c.ask(v, secs) {
            // (Its host is from an older Crud-Code: updated there, it carries on in the new one.)
            Some(r) if r["unknown"].is_string() => Err(format!("{} has an older Crud-Code: update it there", self.name())),
            Some(r) if r["ev"] == "error" => Err(r["error"].as_str().unwrap_or("it failed").to_string()),
            Some(r) => Ok(r),
            None => Err(format!("{} didn't answer", self.name())),
        }
    }

    /// Ask and wait, asked again while the link is away (it drops, or the host there is starting
    /// again for an update) until it's back, for a minute or so: for what can be asked twice.
    pub fn ask_steady(&self, v: Value) -> Result<Value, String> {
        let mut pause = Duration::from_secs(1);
        let mut tries = 0;
        loop {
            // (Not connected: it's tried again by itself; this waits for it.)
            if let Some(c) = self.client() {
                let mut q = v.clone();
                let secs = q.as_object_mut().and_then(|o| o.remove("wait")).and_then(|w| w.as_u64()).unwrap_or(20);
                match c.ask(q, secs) {
                    Some(r) if r["unknown"].is_string() => return Err(format!("{} has an older Crud-Code: update it there", self.name())),
                    Some(r) if r["ev"] == "error" => return Err(r["error"].as_str().unwrap_or("it failed").to_string()),
                    Some(r) => return Ok(r),
                    None => {}
                }
            }
            tries += 1;
            if tries > 7 {
                return Err(format!("{} didn't answer", self.name()));
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(15));
        }
    }

    /// Follow tab `tab`: its log from the start, then live.
    pub fn link(self: &Arc<Self>, tab: u64) -> Link {
        let (tx, rx) = channel();
        let ended: Ended = Arc::default();
        lock(&self.routes).insert(tab, Route { tx, ended: ended.clone(), last: 0 });
        self.send(json!({"op": "attach", "tab": tab, "from": 0}), true);
        Link { tab, remote: self.clone(), rx, ended }
    }
}

/// A host tab's engine, as a window's Session has it.
pub struct Link {
    pub tab: u64,
    pub remote: Arc<Remote>,
    rx: Receiver<Ev>,
    ended: Ended,
}

impl Link {
    pub fn send(&self, line: &Value) -> bool {
        self.remote.send(json!({"op": "send", "tab": self.tab, "line": line}), true);
        true
    }

    pub fn drain(&self) -> Vec<Ev> {
        self.rx.try_iter().collect()
    }

    pub fn exit_code(&self) -> Option<i32> {
        lock(&self.ended).as_ref().map(|e| e.0)
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        lock(&self.ended).as_ref().map(|e| e.1.clone()).unwrap_or_default()
    }

    /// The host's engine started again (resuming or forking a conversation).
    pub fn restart(&self, resume: Option<&str>, fork: bool) {
        self.remote.send(json!({"op": "restart", "tab": self.tab, "resume": resume, "fork": fork}), true);
    }

    /// How its engine runs, changed (`opts`: model, effort, autocompact), kept where it runs;
    /// `restart`: the engine started again on its conversation there.
    pub fn set(&self, opts: Value, restart: bool) {
        self.remote.send(json!({"op": "set", "tab": self.tab, "opts": opts, "restart": restart}), true);
    }

    /// For a tab's work off the window's thread: questions about it to its host.
    pub fn asker(&self) -> Asker {
        Asker { remote: Arc::downgrade(&self.remote), tab: self.tab }
    }

    /// /keep in a scratch tab: kept where it runs, as `name` (`named`: the tab's name too).
    pub fn keep(&self, name: &str, named: bool) {
        self.remote.send(json!({"op": "keep", "tab": self.tab, "name": name, "named": named}), true);
    }

    /// The host is this computer (its tools' panels can be drawn here).
    pub fn local(&self) -> bool {
        self.remote.local()
    }

    /// What this window's request ids start with (unique among the host's windows).
    pub fn tag(&self) -> String {
        format!("w{}.{}-", safe_name(&hostname()), std::process::id())
    }
}

/// Questions about a host's tab, from any thread: each asked with its tab, answered or why not.
#[derive(Clone)]
pub struct Asker {
    remote: std::sync::Weak<Remote>,
    tab: u64,
}

impl Asker {
    pub fn ask(&self, mut v: Value) -> Result<Value, String> {
        v["tab"] = json!(self.tab);
        self.remote.upgrade().ok_or_else(|| "it's gone".to_string())?.ask_now(v)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        lock(&self.remote.routes).remove(&self.tab);
        self.remote.send(json!({"op": "detach", "tab": self.tab}), false);
    }
}

// --------------------------------------------------------------------------------- SSH ---

/// Crud-Code's own SSH key (made the first time it's needed): what it reaches other computers
/// with, so the user's own keys stay theirs.
pub fn key_path() -> PathBuf {
    crate::config::state_dir().join("remote").join("id_ed25519")
}

fn ensure_key() -> Result<PathBuf, String> {
    let key = key_path();
    if key.exists() && key.with_extension("pub").exists() {
        return Ok(key);
    }
    let dir = key.parent().map(Path::to_path_buf).unwrap_or_default();
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C"])
        .arg(format!("crud-code@{}", safe_name(&hostname())))
        .arg("-f")
        .arg(&key)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("can't run ssh-keygen: {e}"))?;
    if !out.status.success() {
        return Err(format!("ssh-keygen: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(key)
}

fn ssh_args(key: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-o", "IdentitiesOnly=yes", "-i"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.push(key.to_string_lossy().into_owned());
    a
}

fn safe_name(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect()
}

/// An address ssh takes as it is (`host`, `user@host`, an alias, `ssh://user@host:port`): no
/// spaces, quotes or leading dash.
pub fn valid_address(a: &str) -> bool {
    !a.is_empty() && !a.starts_with('-') && a.len() < 200 && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | ':' | '/' | '[' | ']' | '%'))
}

/// Why ssh didn't connect, from what it said; true: setting Crud-Code's key up there fixes it.
fn explain(said: &str) -> (String, bool) {
    let last = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if said.contains("Permission denied") || said.contains("Host key verification failed") || said.contains("host key is known") {
        ("Crud-Code's key isn't set up there yet".into(), true)
    } else if said.contains("command not found") || said.contains("crud-code: not found") {
        ("Crud-Code isn't installed there".into(), false)
    } else if said.contains("unexpected argument") || said.contains("attach-stdio") {
        ("its Crud-Code is too old: update it there".into(), false)
    } else if said.contains("Connection refused") {
        ("its SSH is off: turn it on in its Settings › Hosts".into(), false)
    } else if said.contains("Could not resolve hostname") {
        ("no computer by that name here".into(), false)
    } else if said.contains("No route to host") || said.contains("timed out") || said.contains("Network is unreachable") {
        ("it can't be reached from here".into(), false)
    } else if last.is_empty() {
        ("it didn't answer".into(), false)
    } else {
        (last.trim_start_matches("ssh: ").to_string(), false)
    }
}

/// The command that puts Crud-Code's key on `addr` (in the terminal: it may ask for a password,
/// or to trust that computer the first time). The key there runs Crud-Code only.
pub fn setup_command(addr: &str) -> Result<String, String> {
    if !valid_address(addr) {
        return Err("that address has characters ssh wouldn't take".into());
    }
    let key = ensure_key()?;
    let public = std::fs::read_to_string(key.with_extension("pub")).map_err(|e| e.to_string())?;
    let mut parts = public.split_whitespace();
    let (Some(kind), Some(data)) = (parts.next(), parts.next()) else { return Err("Crud-Code's key is unreadable".into()) };
    let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-'));
    if !ok(kind) || !ok(data) {
        return Err("Crud-Code's key is unreadable".into());
    }
    Ok(format!("ssh {addr} '{}'", setup_script(kind, data, &format!("crud-code@{}", safe_name(&own_name())))))
}

/// What the setup runs on the other computer: the key added once, able to run Crud-Code only
/// (with a terminal, for the terminals of its tabs; one added before that gets it).
/// (Single-quoted for the shell here: it has no single quotes of its own.)
fn setup_script(kind: &str, data: &str, label: &str) -> String {
    format!(
        "umask 077; mkdir -p ~/.ssh && (sed -i \"\\|{data}|s|^restrict,command=|restrict,pty,command=|\" ~/.ssh/authorized_keys 2>/dev/null; grep -qsF {data} ~/.ssh/authorized_keys || echo \"restrict,pty,command=\\\"crud-code --attach-stdio\\\" {kind} {data} {label}\" >> ~/.ssh/authorized_keys) && echo Crud-Code can reach this computer now."
    )
}

/// ssh's arguments for a terminal of `account`'s tab in `dir` on the computer at `addr`: through
/// Crud-Code's key (nothing to type), opened there by Crud-Code (`terminal_there`), so in that
/// account's sandbox there.
pub fn terminal_ssh(r: &Remote, account: &str, dir: &Path) -> Result<Vec<String>, String> {
    // (Where its host is reached now: it may have been found at another address.)
    let (addr, opts) = r.ssh_to().ok_or("not another computer")?;
    if !valid_address(&addr) {
        return Err("that address has characters ssh wouldn't take".into());
    }
    let key = ensure_key()?;
    let what = json!({"account": account, "dir": dir.to_string_lossy()}).to_string();
    let hex: String = what.bytes().map(|b| format!("{b:02x}")).collect();
    let mut a: Vec<String> = ssh_args(&key).into_iter().map(|x| if x == "-T" { "-t".into() } else { x }).collect();
    a.extend(opts);
    a.extend(["--".into(), addr, "crud-code".into(), "--term".into(), hex]);
    Ok(a)
}

/// What a window on another computer asked ssh to run here (`--term`'s terminal), if that.
fn asked_terminal() -> Option<(String, PathBuf)> {
    let asked = std::env::var("SSH_ORIGINAL_COMMAND").ok()?;
    let hex = asked.strip_prefix("crud-code --term ")?.trim();
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|i| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
    let v: Value = serde_json::from_slice(&bytes?).ok()?;
    Some((v["account"].as_str()?.to_string(), crate::config::expand(v["dir"].as_str()?)))
}

/// A tab's terminal here for a window on another computer: its account's shell in its folder,
/// sandboxed as its tabs are, on the terminal ssh made.
fn terminal_there(account: &str, dir: &Path) -> i32 {
    use std::os::unix::process::CommandExt;
    let cfg = crate::config::Config::load();
    let Some(a) = cfg.account(account) else {
        eprintln!("crud-code: there's no account {account} here");
        return 1;
    };
    let dir = if dir.is_dir() { dir.to_path_buf() } else { crate::config::home() };
    let policy = crate::sandbox::policy(&cfg, a, &dir, &[]);
    if policy.is_some() && !crate::sandbox::available() {
        eprintln!("crud-code: {account}'s terminals run sandboxed, but bubblewrap (bwrap) isn't installed here");
        return 1;
    }
    let mut l = crate::terminal::launch(&cfg, a, &dir, policy.as_ref(), None, &crate::terminal::user_shell());
    // A login shell, as ssh's are.
    l.args.push("-l".into());
    let e = Command::new(&l.program).args(&l.args).current_dir(l.dir.as_deref().unwrap_or(&dir)).exec();
    eprintln!("crud-code: the shell didn't start: {e}");
    1
}

// ------------------------------------------------------------------------ starting one ---

/// Start a host on this computer, on its own (it outlives what started it), its tabs running
/// `bin`, and wait for its socket. True once it's there.
pub fn start_host(bin: &str) -> bool {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return false };
    let log = crate::config::state_dir().join("host.log");
    let _ = std::fs::create_dir_all(crate::config::state_dir());
    let err = std::fs::OpenOptions::new().create(true).append(true).open(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let spawned = Command::new(exe).arg("--host").arg("--claude-bin").arg(bin).stdin(Stdio::null()).stdout(Stdio::null()).stderr(err).process_group(0).spawn();
    if spawned.is_err() {
        return false;
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if UnixStream::connect(socket_path()).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// Bytes from `r` to `w` as they come, until `r` ends. (Not io::copy: under sshd its splice()
/// path stalls and nothing gets through.)
fn relay(r: &mut dyn Read, w: &mut dyn Write) {
    let mut buf = [0u8; 64 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                if w.write_all(&buf[..n]).and_then(|_| w.flush()).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// `crud-code --attach-stdio`: this computer's host on stdin and stdout (a window on another
/// computer reaches it over SSH this way), starting one if none is running.
pub fn attach_stdio(bin: &str) -> i32 {
    if let Some((account, dir)) = asked_terminal() {
        return terminal_there(&account, &dir);
    }
    let s = match UnixStream::connect(socket_path()) {
        Ok(s) => s,
        Err(_) if start_host(bin) => match UnixStream::connect(socket_path()) {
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
    // Said before anything relayed, so the host knows this one comes from elsewhere.
    if to.write_all(b"{\"op\":\"relay\"}\n").is_err() {
        return 1;
    }
    std::thread::spawn(move || {
        relay(&mut std::io::stdin().lock(), &mut to);
        let _ = to.shutdown(std::net::Shutdown::Write);
    });
    let mut from = s;
    relay(&mut from, &mut std::io::stdout().lock());
    0
}

/// The title of a tab in a host's list, as this window's `session_names` has it (the host's own
/// `title` goes by its computer's setting; hosts from before `plain` was sent say only that).
pub fn tab_title(t: &Value, session_names: bool) -> String {
    let wanted = if session_names { &t["named"] } else { &t["plain"] };
    wanted.as_str().or(t["title"].as_str()).unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosts_tab_is_named_as_this_window_has_it() {
        // Named there, whatever that computer's own setting says.
        for title in ["Install guide", "docs-site"] {
            let t = json!({"title": title, "named": "Install guide", "plain": "docs-site"});
            assert_eq!((tab_title(&t, true).as_str(), tab_title(&t, false).as_str()), ("Install guide", "docs-site"));
        }
        let t = json!({"title": "docs-site", "named": null, "plain": "docs-site"});
        assert_eq!((tab_title(&t, true).as_str(), tab_title(&t, false).as_str()), ("docs-site", "docs-site"));
        // A host from before `plain` was sent: the title it gives.
        let t = json!({"title": "Install guide", "named": "Install guide"});
        assert_eq!(tab_title(&t, false), "Install guide");
        assert_eq!(tab_title(&Value::Null, true), "");
    }

    #[test]
    fn addresses_ssh_takes_as_they_are() {
        for a in ["box", "me@box", "me@100.101.5.7", "ssh://me@box.tail1234.ts.net:2222", "me@[fe80::1%eth0]"] {
            assert!(valid_address(a), "{a}");
        }
        for a in ["", "-oProxyCommand=x", "me@box; rm", "a b", "me@'box'", "$(x)"] {
            assert!(!valid_address(a), "{a}");
        }
    }

    #[test]
    fn what_ssh_said_explained() {
        assert!(explain("me@box: Permission denied (publickey).\n").1);
        assert!(explain("Host key verification failed.\n").1);
        assert_eq!(explain("bash: line 1: crud-code: command not found\n").0, "Crud-Code isn't installed there");
        assert_eq!(explain("ssh: Could not resolve hostname nope: Name or service not known\n"), ("no computer by that name here".into(), false));
        assert_eq!(explain("ssh: connect to host box port 22: Connection refused\n").0, "its SSH is off: turn it on in its Settings › Hosts");
        assert_eq!(explain("kex_exchange_identification: read: Connection reset by peer\n").0, "kex_exchange_identification: read: Connection reset by peer");
    }

    #[test]
    fn this_computer_known_by_its_name_or_addresses() {
        assert_eq!(host_part("me@box"), "box");
        assert_eq!(host_part("ssh://me@box.lan:2222"), "box.lan");
        assert_eq!(host_part("ssh://me@[fd00::1]:2222"), "fd00::1");
        assert_eq!(host_part("alias"), "alias");
        let ips = vec!["192.168.1.8".to_string()];
        assert!(is_me("ArchLinux", "archlinux", &[]));
        assert!(is_me("archlinux.local.", "archlinux", &[]));
        assert!(is_me("192.168.1.8", "archlinux", &ips));
        assert!(!is_me("192.168.1.9", "archlinux", &ips));
        assert!(!is_me("laptop", "archlinux", &ips));
        assert_eq!(net_kind("tailscale0"), Some("Tailscale"));
        assert_eq!(net_kind("wg0"), Some("WireGuard"));
        assert_eq!(net_kind("wlan0"), Some("Network"));
        assert_eq!(net_kind("docker0"), None);
    }

    #[test]
    fn the_setup_adds_the_key_once_running_crud_code_only() {
        let home = std::env::temp_dir().join(format!("crud-setup-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let script = setup_script("ssh-ed25519", "AAAAC3NzaC1lZDI1NTE5AAAAIExample+/=", "crud-code@box");
        assert!(!script.contains('\''));
        for _ in 0..2 {
            let out = std::process::Command::new("sh").arg("-c").arg(&script).env("HOME", &home).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        let keys = std::fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap();
        let line = "restrict,pty,command=\"crud-code --attach-stdio\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample+/= crud-code@box\n";
        assert_eq!(keys, line);
        // One added before terminals gets a terminal.
        std::fs::write(home.join(".ssh/authorized_keys"), format!("ssh-rsa other me\n{}", line.replace("restrict,pty,", "restrict,"))).unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(&script).env("HOME", &home).output().unwrap();
        assert!(out.status.success());
        assert_eq!(std::fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap(), format!("ssh-rsa other me\n{line}"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
