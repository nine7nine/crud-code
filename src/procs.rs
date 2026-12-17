//! show_processes: running processes (or their threads) as a small live panel in the
//! conversation, read from /proc by Crud-Code itself: everyone's, kernel threads too, picked by
//! name or id, kind (kernel, real-time), user or state, and ranked by CPU, memory, threads,
//! priority or age, as many as asked for. Each with its CPU, memory, threads, scheduling and age,
//! and the CPU over the last minute. It updates every second while it's on screen and stops when
//! it isn't (or on Stop). Claude hears the figures once, short.

use std::cmp::Ordering as Cmp;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::engine::Waker;
use crate::pics::Band;
use crate::render::{Renderer, rgba};

pub const TOOL: &str = "mcp__crud__show_processes";
/// Shown at most; ranked with no number asked for, this many; named, rows before "+N more".
const MOST: usize = 100;
const TOP: usize = 10;
const NAMED: usize = 30;
/// The panel's rows: its header, the column names, then each process in 1½ rows, then a footer.
const HEAD_ROWS: usize = 3;
const FOOT_ROWS: usize = 1;
/// Samples of CPU kept for the sparkline (one a second).
const HISTORY: usize = 60;
/// Drawn longer ago than this, it stops sampling.
const IDLE: Duration = Duration::from_secs(3);
/// A kernel thread (in its stat's flags).
const PF_KTHREAD: u64 = 0x0020_0000;

/// What a ranked list is ranked by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Sort {
    #[default]
    Cpu,
    Memory,
    Threads,
    Priority,
    Newest,
    Oldest,
    Name,
}

/// A state they're in (for a process, any of its threads).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Running,
    Blocked,
    Sleeping,
    Stopped,
    Zombie,
}

impl State {
    fn from(s: &str) -> Option<State> {
        Some(match s {
            "running" | "runnable" | "r" => State::Running,
            "blocked" | "waiting" | "uninterruptible" | "disk" | "d" => State::Blocked,
            "sleeping" | "idle" | "s" => State::Sleeping,
            "stopped" | "traced" | "t" => State::Stopped,
            "zombie" | "zombies" | "defunct" | "z" => State::Zombie,
            _ => return None,
        })
    }

    fn has(self, c: char) -> bool {
        match self {
            State::Running => c == 'R',
            State::Blocked => c == 'D',
            State::Sleeping => matches!(c, 'S' | 'I'),
            State::Stopped => matches!(c, 'T' | 't'),
            State::Zombie => matches!(c, 'Z' | 'X'),
        }
    }

    fn word(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Blocked => "blocked",
            State::Sleeping => "sleeping",
            State::Stopped => "stopped",
            State::Zombie => "zombie",
        }
    }
}

/// What to show. Named (processes named so, any case, in their name or program, or these ids):
/// each under its parent, with their children. Else ranked: the first `limit` by `sort`, picked
/// when first shown. Either narrowed by kind, user and state; in a sandboxed tab, only what's in
/// its sandbox (under `root`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Spec {
    pub names: Vec<String>,
    pub pids: Vec<u32>,
    pub children: bool,
    pub root: Option<u32>,
    /// Threads rather than processes.
    pub threads: bool,
    /// Only kernel threads (true), or none (false).
    pub kernel: Option<bool>,
    /// Only real-time ones (FIFO, RR, deadline).
    pub realtime: bool,
    pub user: Option<u32>,
    pub state: Option<State>,
    pub sort: Sort,
    pub limit: usize,
    /// Why it can't be shown (a user there's no such, a sort there's no such).
    pub problem: Option<String>,
}

impl Spec {
    pub fn from(input: &Value, root: Option<u32>) -> Spec {
        let list = |k: &str| input.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let word = |k: &str| input.get(k).and_then(Value::as_str).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let flag = |k: &str| input.get(k).and_then(Value::as_bool);
        let names: Vec<String> = list("names").iter().filter_map(Value::as_str).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        let pids: Vec<u32> = list("pids").iter().filter_map(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).filter_map(|p| u32::try_from(p).ok()).collect();
        let realtime = flag("realtime").unwrap_or(false);
        let mut problem = None;
        let sort = match word("sort").as_deref() {
            None if realtime => Sort::Priority,
            None | Some("cpu") => Sort::Cpu,
            Some("memory" | "mem" | "rss" | "pss") => Sort::Memory,
            Some("threads") => Sort::Threads,
            Some("priority" | "prio") => Sort::Priority,
            Some("newest" | "new" | "youngest" | "start") => Sort::Newest,
            Some("oldest" | "age" | "uptime") => Sort::Oldest,
            Some("name") => Sort::Name,
            Some(s) => {
                problem = Some(format!("Can't sort by {s}: by cpu, memory, threads, priority, newest, oldest or name."));
                Sort::Cpu
            }
        };
        let state = match word("state") {
            None => None,
            Some(s) => {
                let st = State::from(&s);
                if st.is_none() {
                    problem = Some(format!("Not a state: {s} (running, blocked, sleeping, stopped or zombie)."));
                }
                st
            }
        };
        let user = match word("user") {
            None => None,
            Some(u) if matches!(u.as_str(), "me" | "mine" | "you" | "yours" | "self" | "current") => Some(crate::sandbox::uid()),
            Some(u) => match u.parse::<u32>() {
                Ok(n) => Some(n),
                Err(_) => {
                    let found = users().iter().find(|(_, n)| n.to_lowercase() == u).map(|(&id, _)| id);
                    if found.is_none() {
                        problem = Some(format!("There's no user named {u} here."));
                    }
                    found
                }
            },
        };
        let mut s =
            Spec { names, pids, children: flag("children").unwrap_or(true), root, threads: flag("threads").unwrap_or(false), kernel: flag("kernel"), realtime, user, state, sort, limit: 0, problem };
        s.limit = input.get("limit").and_then(Value::as_u64).map_or(if s.ranked() { TOP } else { NAMED }, |n| (n as usize).clamp(1, MOST));
        s
    }

    /// Ranked (picked once, when first shown), rather than named ones under their parents.
    fn ranked(&self) -> bool {
        self.threads || !self.named()
    }

    fn named(&self) -> bool {
        !(self.names.is_empty() && self.pids.is_empty())
    }

    fn filtered(&self) -> bool {
        self.kernel.is_some() || self.realtime || self.state.is_some() || self.user.is_some()
    }

    /// "processes", "kernel threads", "running real-time threads".
    fn noun(&self) -> String {
        let base = match (self.kernel, self.threads) {
            (Some(true), _) => "kernel threads",
            (Some(false), false) => "user-space processes",
            (Some(false), true) => "user-space threads",
            (None, false) => "processes",
            (None, true) => "threads",
        };
        let mut adj = String::new();
        if let Some(st) = self.state {
            adj.push_str(st.word());
            adj.push(' ');
        }
        if self.realtime {
            adj.push_str("real-time ");
        }
        format!("{adj}{base}")
    }

    /// The names and ids asked for: "crud-code and claude", "641, 599, 15 and 27 more".
    fn chosen(&self) -> String {
        let mut parts = self.names.clone();
        let ids: Vec<String> = self.pids.iter().map(u32::to_string).collect();
        if ids.len() <= 4 {
            parts.extend(ids);
        } else {
            parts.extend(ids[..3].iter().cloned());
            parts.push(format!("{} more", ids.len() - 3));
        }
        match parts.len() {
            0 => String::new(),
            1 => parts.remove(0),
            n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
        }
    }

    /// " of pipewire", " run by root".
    fn whose(&self) -> String {
        let mut s = String::new();
        if self.named() {
            s.push_str(" of ");
            s.push_str(&self.chosen());
        }
        if let Some(u) = self.user {
            s.push_str(&if u == crate::sandbox::uid() { " run by you".to_string() } else { format!(" run by {}", user_name(u)) });
        }
        s
    }

    /// What it shows: "busiest 30 kernel threads", "crud-code and claude" (`count`: how many).
    pub fn phrase(&self, count: bool) -> String {
        if !self.ranked() {
            if self.filtered() {
                return format!("{}{}", self.noun(), self.whose());
            }
            return match (self.names.is_empty(), self.pids.len()) {
                (true, 1) => format!("process {}", self.pids[0]),
                (true, _) => format!("processes {}", self.chosen()),
                _ => self.chosen(),
            };
        }
        let n = if count { format!("{} ", self.limit) } else { String::new() };
        let (noun, whose) = (self.noun(), self.whose());
        match self.sort {
            Sort::Cpu => format!("busiest {n}{noun}{whose}"),
            Sort::Memory => format!("{n}{noun}{whose} using the most memory"),
            Sort::Threads => format!("{n}{noun}{whose} with the most threads"),
            Sort::Priority => format!("{n}highest-priority {noun}{whose}"),
            Sort::Newest => format!("{n}newest {noun}{whose}"),
            Sort::Oldest => format!("{n}oldest {noun}{whose}"),
            Sort::Name => format!("{n}{noun}{whose}, by name"),
        }
    }

    /// The panel's title: "Busiest processes", "crud-code and claude".
    pub fn title(&self) -> String {
        let p = self.phrase(false);
        if self.named() && !self.ranked() && !self.filtered() && !self.names.is_empty() {
            return p;
        }
        let mut c = p.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
    }
}

/// User names by id (/etc/passwd's).
fn users() -> &'static HashMap<u32, String> {
    static USERS: OnceLock<HashMap<u32, String>> = OnceLock::new();
    USERS.get_or_init(|| {
        std::fs::read_to_string("/etc/passwd")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut f = l.split(':');
                let name = f.next()?;
                Some((f.nth(1)?.parse().ok()?, name.to_string()))
            })
            .collect()
    })
}

fn user_name(uid: u32) -> String {
    users().get(&uid).cloned().unwrap_or_else(|| uid.to_string())
}

// ------------------------------------------------------------------------------ /proc ---

/// How it's scheduled: its policy (0 normal, 1 FIFO, 2 round-robin, 3 batch, 5 idle, 6
/// deadline), its real-time priority and its nice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sched {
    policy: u8,
    rt: u32,
    nice: i32,
}

impl Sched {
    fn realtime(self) -> bool {
        matches!(self.policy, 1 | 2 | 6)
    }

    /// Higher runs first: deadline, then real-time by priority, then by nice, idle last.
    fn rank(self) -> i32 {
        match self.policy {
            6 => 300,
            1 | 2 => 100 + self.rt as i32,
            5 => 0,
            _ => 40 - (self.nice + 20).clamp(0, 39),
        }
    }

    /// "FIFO 88", "RR 50", "nice -5"; nothing for the usual.
    fn label(self) -> String {
        match self.policy {
            1 => format!("FIFO {}", self.rt),
            2 => format!("RR {}", self.rt),
            6 => "Deadline".into(),
            3 => "Batch".into(),
            5 => "Idle".into(),
            _ if self.nice != 0 => format!("nice {}", self.nice),
            _ => String::new(),
        }
    }
}

/// One process (or thread) as /proc has it.
#[derive(Clone, Debug, Default)]
struct Proc {
    /// Its id: a process's, or a thread's.
    pid: u32,
    /// The process it's in (itself, for a process), and its id as its own pid namespace has it.
    tgid: u32,
    ns_tgid: u32,
    ppid: u32,
    name: String,
    /// The process's name (a thread's process's).
    process: String,
    cmd: String,
    threads: u32,
    /// CPU time used, in clock ticks.
    ticks: u64,
    /// When it started, in clock ticks after boot.
    start: u64,
    rss: u64,
    /// Its id as its own pid namespace has it (a sandbox's).
    nspid: u32,
    uid: u32,
    kernel: bool,
    state: char,
    /// A process's: its highest-priority thread's.
    sched: Sched,
    /// A process's threads that run real-time, and the states its threads are in.
    rt_threads: u32,
    states: String,
    /// Whether its threads have been looked at (scan).
    scanned: bool,
}

impl Proc {
    /// Its program's file name.
    fn program(&self) -> &str {
        let a0 = self.cmd.split(' ').next().unwrap_or("");
        a0.rsplit('/').next().unwrap_or(a0)
    }
}

/// A stat file: "pid (name) S ppid …" (the name can hold spaces and parentheses).
#[derive(Debug, Default)]
struct Stat {
    name: String,
    state: char,
    ppid: u32,
    flags: u64,
    ticks: u64,
    threads: u32,
    start: u64,
    rss_pages: u64,
    sched: Sched,
}

fn parse_stat(s: &str) -> Option<Stat> {
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let f: Vec<&str> = s.get(close + 2..)?.split_whitespace().collect();
    let n = |k: usize| f.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    // After the name: state 0, ppid 1, flags 6, utime 11, stime 12, nice 16, num_threads 17,
    // starttime 19, rss 21 (pages), rt_priority 37, policy 38.
    Some(Stat {
        name: s.get(open + 1..close)?.to_string(),
        state: f.first().and_then(|v| v.chars().next()).unwrap_or('?'),
        ppid: n(1) as u32,
        flags: n(6),
        ticks: n(11) + n(12),
        threads: n(17) as u32,
        start: n(19),
        rss_pages: n(21),
        sched: Sched { policy: n(38) as u8, rt: n(37) as u32, nice: f.get(16).and_then(|v| v.parse().ok()).unwrap_or(0) },
    })
}

fn ticks_per_sec() -> f64 {
    rustix::param::clock_ticks_per_second() as f64
}

fn uptime() -> f64 {
    std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next()?.parse().ok()).unwrap_or(0.0)
}

/// Its id in its own pid namespace (`dir`'s status).
fn ns_id(dir: &str, id: u32) -> u32 {
    std::fs::read_to_string(format!("{dir}/status")).ok().and_then(|s| s.lines().find_map(|l| l.strip_prefix("NSpid:")).and_then(|v| v.split_whitespace().last()?.parse().ok())).unwrap_or(id)
}

/// A process's share of memory shared with others (smaps_rollup's PSS), if it can be read (it
/// costs the kernel a walk of its pages: only for those shown; others' can't be).
fn share_of(pid: u32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?.lines().find_map(|l| l.strip_prefix("Pss:")).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()).map(|kb| kb * 1024)
}

/// Process `pid`, if it's still there (`ns`: with its sandbox's own id).
fn read(pid: u32, ns: bool) -> Option<Proc> {
    use std::os::unix::fs::MetadataExt;
    let dir = format!("/proc/{pid}");
    let uid = std::fs::metadata(&dir).ok()?.uid();
    let st = parse_stat(&std::fs::read_to_string(format!("{dir}/stat")).ok()?)?;
    let cmd = std::fs::read(format!("{dir}/cmdline"))
        .map(|b| b.split(|&c| c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let mut cmd = if cmd.is_empty() { format!("[{}]", st.name) } else { cmd };
    if cmd.len() > 400 {
        let mut cut = 400;
        while !cmd.is_char_boundary(cut) {
            cut -= 1;
        }
        cmd.truncate(cut);
        cmd.push('…');
    }
    let page = rustix::param::page_size() as u64;
    let nspid = if ns { ns_id(&dir, pid) } else { pid };
    Some(Proc {
        pid,
        tgid: pid,
        ns_tgid: nspid,
        ppid: st.ppid,
        process: st.name.clone(),
        name: st.name,
        cmd,
        threads: st.threads,
        ticks: st.ticks,
        start: st.start,
        rss: st.rss_pages * page,
        nspid,
        uid,
        kernel: st.flags & PF_KTHREAD != 0,
        state: st.state,
        sched: st.sched,
        rt_threads: u32::from(st.sched.realtime()),
        states: st.state.to_string(),
        scanned: false,
    })
}

/// Thread `tid` of process `p`.
fn task(p: &Proc, tid: u32, ns: bool) -> Option<Proc> {
    let dir = format!("/proc/{}/task/{tid}", p.pid);
    let st = parse_stat(&std::fs::read_to_string(format!("{dir}/stat")).ok()?)?;
    Some(Proc {
        pid: tid,
        tgid: p.pid,
        ns_tgid: p.nspid,
        ppid: p.ppid,
        name: st.name,
        process: p.name.clone(),
        cmd: p.cmd.clone(),
        threads: 1,
        ticks: st.ticks,
        start: st.start,
        rss: p.rss,
        nspid: if ns { ns_id(&dir, tid) } else { tid },
        uid: p.uid,
        kernel: p.kernel || st.flags & PF_KTHREAD != 0,
        state: st.state,
        sched: st.sched,
        rt_threads: u32::from(st.sched.realtime()),
        states: st.state.to_string(),
        scanned: true,
    })
}

/// A process's threads.
fn tasks(p: &Proc, ns: bool) -> Vec<Proc> {
    std::fs::read_dir(format!("/proc/{}/task", p.pid)).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).filter_map(|tid| task(p, tid, ns)).collect()
}

/// A process with what its threads say: its highest real-time priority (its own nice otherwise),
/// how many run real-time, their states.
fn scan(p: &mut Proc, ts: &[Proc]) {
    p.scanned = true;
    if ts.is_empty() {
        return;
    }
    p.rt_threads = ts.iter().filter(|t| t.sched.realtime()).count() as u32;
    if let Some(best) = ts.iter().map(|t| t.sched).filter(|s| s.realtime()).max_by_key(|s| s.rank())
        && best.rank() > p.sched.rank()
    {
        p.sched = best;
    }
    let mut states: Vec<char> = ts.iter().map(|t| t.state).collect();
    states.sort_unstable();
    states.dedup();
    p.states = states.into_iter().collect();
}

/// Every process there is.
fn all(ns: bool) -> HashMap<u32, Proc> {
    let mut out = HashMap::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        if let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok())
            && let Some(p) = read(pid, ns)
        {
            out.insert(pid, p);
        }
    }
    out
}

/// `pid` and everything under it.
fn below(procs: &HashMap<u32, Proc>, pid: u32) -> HashSet<u32> {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs.values() {
        kids.entry(p.ppid).or_default().push(p.pid);
    }
    let mut out = HashSet::new();
    let mut todo = vec![pid];
    while let Some(p) = todo.pop() {
        if out.insert(p) {
            todo.extend(kids.get(&p).into_iter().flatten());
        }
    }
    out
}

/// Whether the spec names this process (by name or program, or id).
fn named_ok(spec: &Spec, p: &Proc) -> bool {
    spec.pids.iter().any(|&q| q == p.pid || (spec.root.is_some() && q == p.nspid))
        || spec.names.iter().any(|n| p.name.to_lowercase().contains(n.as_str()) || p.program().to_lowercase().contains(n.as_str()))
}

/// The processes a spec's names reach: those named, and their children if asked for.
fn reach(procs: &HashMap<u32, Proc>, spec: &Spec, scope: &HashSet<u32>) -> HashSet<u32> {
    let mut s: HashSet<u32> = procs.values().filter(|p| scope.contains(&p.pid) && named_ok(spec, p)).map(|p| p.pid).collect();
    if spec.children {
        for r in s.clone() {
            s.extend(below(procs, r).into_iter().filter(|q| scope.contains(q)));
        }
    }
    s
}

/// Whether it's of the kind, user and state asked for.
fn kind_ok(spec: &Spec, p: &Proc) -> bool {
    spec.kernel.is_none_or(|k| k == p.kernel) && (!spec.realtime || p.rt_threads > 0) && spec.user.is_none_or(|u| u == p.uid) && spec.state.is_none_or(|st| p.states.chars().any(|c| st.has(c)))
}

/// Which comes first, by `sort` (`cpu`: each one's CPU now).
fn by_sort(sort: Sort, a: &Proc, b: &Proc, cpu: &dyn Fn(&Proc) -> f64) -> Cmp {
    let by = match sort {
        Sort::Cpu => cpu(b).total_cmp(&cpu(a)).then(b.rss.cmp(&a.rss)),
        Sort::Memory => b.rss.cmp(&a.rss),
        Sort::Threads => b.threads.cmp(&a.threads),
        Sort::Priority => b.sched.rank().cmp(&a.sched.rank()).then(cpu(b).total_cmp(&cpu(a))),
        Sort::Newest => b.start.cmp(&a.start),
        Sort::Oldest => a.start.cmp(&b.start),
        Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    };
    by.then(a.pid.cmp(&b.pid))
}

/// A ranked list's: the first `limit` of `pool` by its sort, as (process, id).
fn rank(spec: &Spec, mut pool: Vec<&Proc>, cpu: &dyn Fn(&Proc) -> f64) -> Vec<(u32, u32)> {
    pool.sort_by(|a, b| by_sort(spec.sort, a, b, cpu));
    if spec.sort == Sort::Memory && !spec.threads {
        // By their share (PSS) where it can be read: the likeliest, sorted again.
        let n = (spec.limit * 2).min(pool.len());
        let mut head: Vec<(u64, &Proc)> = pool[..n].iter().map(|p| (if p.kernel { 0 } else { share_of(p.pid).unwrap_or(p.rss) }, *p)).collect();
        head.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.pid.cmp(&b.1.pid)));
        pool.splice(..n, head.into_iter().map(|h| h.1));
    }
    pool.iter().take(spec.limit).map(|p| (p.tgid, p.pid)).collect()
}

/// The named ones in tree order (each under its parent, first by `cmp`): (pid, depth).
fn tree(procs: &HashMap<u32, &Proc>, chosen: &HashSet<u32>, cmp: &dyn Fn(&Proc, &Proc) -> Cmp) -> Vec<(u32, u8)> {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut roots = Vec::new();
    for &pid in chosen {
        let Some(p) = procs.get(&pid) else { continue };
        if chosen.contains(&p.ppid) && p.ppid != pid {
            kids.entry(p.ppid).or_default().push(pid);
        } else {
            roots.push(pid);
        }
    }
    let order = |v: &mut Vec<u32>| {
        v.sort_by(|a, b| match (procs.get(a), procs.get(b)) {
            (Some(x), Some(y)) => cmp(x, y),
            _ => a.cmp(b),
        })
    };
    order(&mut roots);
    for v in kids.values_mut() {
        order(v);
    }
    let mut out = Vec::new();
    let mut stack: Vec<(u32, u8)> = roots.into_iter().rev().map(|r| (r, 0)).collect();
    while let Some((pid, depth)) = stack.pop() {
        out.push((pid, depth));
        for &k in kids.get(&pid).into_iter().flatten().rev() {
            stack.push((k, depth.saturating_add(1).min(8)));
        }
    }
    out
}

// --------------------------------------------------------------------------- sampling ---

/// A process (or thread) as shown.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub pid: u32,
    /// The id it's shown with (a sandbox's own).
    pub shown_pid: u32,
    pub depth: u8,
    pub name: String,
    pub cmd: String,
    /// Percent of the whole CPU (all its cores), now.
    pub cpu: f64,
    /// Its share (PSS) if it could be read, else RSS; none for a kernel thread.
    pub mem: u64,
    pub threads: u32,
    /// Seconds since it started.
    pub up: f64,
    pub gone: bool,
    pub uid: u32,
    pub user: String,
    pub kernel: bool,
    /// "FIFO 88", "nice -5", or nothing; whether it's real-time; a process's real-time threads.
    pub sched: String,
    pub rt: bool,
    pub rt_threads: u32,
    pub state: char,
    /// A thread's process: its name and id.
    pub process: Option<(String, u32)>,
}

/// What its memory figures are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mem {
    #[default]
    Pss,
    Rss,
    Mixed,
}

/// What the panel shows, as last sampled.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct View {
    pub title: String,
    pub rows: Vec<Row>,
    /// Shown ones past the panel's rows.
    pub more: usize,
    pub cpu: f64,
    pub mem: u64,
    /// The CPU of them all, a second apart, oldest first.
    pub history: VecDeque<f64>,
    pub cores: usize,
    pub mem_kind: Mem,
    /// Threads rather than processes; ranked (out of `pool` that matched) rather than named.
    pub threads: bool,
    pub ranked: bool,
    pub pool: usize,
    /// Columns worth showing: whose (some aren't yours), and how they're scheduled.
    pub show_user: bool,
    pub show_sched: bool,
    /// Memory and threads (not for threads, nor kernel threads alone).
    pub show_mem: bool,
    pub me: u32,
}

/// What a sample needs from the one before: each one's CPU ticks then, and when.
#[derive(Debug, Default)]
struct Before {
    ticks: HashMap<u32, u64>,
    at: Option<Instant>,
    /// A ranked list's, picked when first shown: (process, id).
    top: Vec<(u32, u32)>,
    picked: bool,
    /// How many matched when they were picked.
    pool: usize,
}

/// The computer's cores (those online, not just the ones this process may run on).
fn cores() -> usize {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    let n: usize = online
        .trim()
        .split(',')
        .filter_map(|part| match part.split_once('-') {
            Some((a, b)) => Some(b.parse::<usize>().ok()? + 1 - a.parse::<usize>().ok()?),
            None => part.parse::<usize>().ok().map(|_| 1),
        })
        .sum();
    if n > 0 { n } else { std::thread::available_parallelism().map_or(1, |n| n.get()) }
}

fn sample(spec: &Spec, before: &mut Before, view: &mut View, me: u32) {
    let now = Instant::now();
    let secs = before.at.map_or(0.0, |t| now.duration_since(t).as_secs_f64());
    let hz = ticks_per_sec();
    let cores = cores();
    let ns = spec.root.is_some();
    let ranked = spec.ranked();
    // Choosing by priority, real-time or state needs each process's threads looked at.
    let deep = !spec.threads && (spec.realtime || spec.state.is_some() || spec.sort == Sort::Priority);
    // What's read: a ranked list once picked, just its own; else everything in reach.
    let mut seen: Vec<Proc> = Vec::new();
    if ranked && before.picked {
        for &(tgid, id) in &before.top {
            let Some(mut p) = read(tgid, ns) else { continue };
            if spec.threads {
                seen.extend(task(&p, id, ns));
            } else {
                let ts = tasks(&p, ns);
                scan(&mut p, &ts);
                seen.push(p);
            }
        }
    } else {
        let procs = all(ns);
        let scope: HashSet<u32> = match spec.root {
            Some(r) => {
                let mut s = below(&procs, r);
                s.remove(&r);
                s
            }
            None => procs.keys().copied().collect(),
        };
        let reached = spec.named().then(|| reach(&procs, spec, &scope));
        for p in procs.values() {
            if !scope.contains(&p.pid) || reached.as_ref().is_some_and(|r| !r.contains(&p.pid)) {
                continue;
            }
            if spec.threads {
                seen.extend(tasks(p, ns));
            } else {
                let mut p = p.clone();
                if deep {
                    let ts = tasks(&p, ns);
                    scan(&mut p, &ts);
                }
                seen.push(p);
            }
        }
    }
    let ticks = &before.ticks;
    let cpu_of = |p: &Proc| -> f64 {
        match ticks.get(&p.pid) {
            Some(&t) if secs > 0.05 => (p.ticks.saturating_sub(t) as f64 / hz / secs * 100.0 / cores as f64).max(0.0),
            _ => 0.0,
        }
    };
    let by_id: HashMap<u32, &Proc> = seen.iter().map(|p| (p.pid, p)).collect();
    let wanted: Vec<&Proc> = seen.iter().filter(|p| kind_ok(spec, p)).collect();
    let order: Vec<(u32, u8)> = if ranked {
        if !before.picked && before.at.is_some() {
            let pool = wanted.len();
            let top = rank(spec, wanted, &cpu_of);
            (before.pool, before.top, before.picked) = (pool, top, true);
        }
        before.top.iter().map(|&(_, id)| (id, 0)).collect()
    } else {
        let chosen: HashSet<u32> = wanted.iter().map(|p| p.pid).collect();
        tree(&by_id, &chosen, &|a, b| by_sort(spec.sort, a, b, &cpu_of))
    };
    let up_now = uptime();
    let mut rows = Vec::new();
    // Memory: each one's share where it could be read (another user's process's can't be).
    let (mut with, mut without) = (0, 0);
    for &(id, depth) in &order {
        match by_id.get(&id) {
            Some(&p) => {
                let mut p = p.clone();
                if !p.scanned {
                    let ts = tasks(&p, ns);
                    scan(&mut p, &ts);
                }
                let pss = if spec.threads || p.kernel { None } else { share_of(p.pid) };
                rows.push(Row {
                    pid: p.pid,
                    shown_pid: if ns { p.nspid } else { p.pid },
                    depth,
                    cpu: cpu_of(&p),
                    mem: if p.kernel { 0 } else { pss.unwrap_or(p.rss) },
                    threads: p.threads,
                    up: (up_now - p.start as f64 / hz).max(0.0),
                    gone: false,
                    uid: p.uid,
                    user: user_name(p.uid),
                    kernel: p.kernel,
                    sched: p.sched.label(),
                    rt: p.sched.realtime(),
                    rt_threads: p.rt_threads,
                    state: p.state,
                    process: (spec.threads && p.pid != p.tgid).then(|| (p.process.clone(), if ns { p.ns_tgid } else { p.tgid })),
                    name: p.name,
                    cmd: p.cmd,
                });
                if !spec.threads && !p.kernel {
                    *(if pss.is_some() { &mut with } else { &mut without }) += 1;
                }
            }
            // (A ranked one that's ended stays, said so.)
            None if ranked => {
                if let Some(old) = view.rows.iter().find(|r| r.pid == id) {
                    rows.push(Row { gone: true, cpu: 0.0, ..old.clone() });
                }
            }
            None => {}
        }
    }
    view.mem_kind = match (with, without) {
        (_, 0) => Mem::Pss,
        (0, _) => Mem::Rss,
        _ => Mem::Mixed,
    };
    view.cpu = rows.iter().map(|r| r.cpu).sum();
    view.mem = if spec.threads { 0 } else { rows.iter().filter(|r| !r.gone).map(|r| r.mem).sum() };
    view.more = rows.len().saturating_sub(spec.limit);
    rows.truncate(spec.limit);
    view.show_user = rows.iter().any(|r| r.uid != me);
    view.show_mem = !spec.threads && rows.iter().any(|r| !r.kernel);
    view.show_sched = spec.realtime || spec.sort == Sort::Priority || rows.iter().any(|r| !r.sched.is_empty());
    view.rows = rows;
    view.cores = cores;
    view.title = spec.title();
    (view.threads, view.ranked, view.pool, view.me) = (spec.threads, ranked, before.pool, me);
    if before.at.is_some() {
        view.history.push_back(view.cpu);
        while view.history.len() > HISTORY {
            view.history.pop_front();
        }
    }
    before.ticks = seen.iter().map(|p| (p.pid, p.ticks)).collect();
    before.at = Some(now);
}

/// Another computer's figures now, asked there (a live panel in a tab running on it).
pub type Fetch = Box<dyn Fn() -> Option<serde_json::Value> + Send + Sync>;

/// The panel's processes, kept fresh by a thread while it's on screen.
pub struct Live {
    pub view: Mutex<View>,
    spec: Spec,
    before: Mutex<Before>,
    /// When it was last drawn (milliseconds since `born`), and whether its thread is running.
    drawn: AtomicU64,
    running: AtomicBool,
    /// Stopped by the user (Stop): it stays as it was until Resume.
    stopped: AtomicBool,
    born: Instant,
    wake: Waker,
    /// The panel's process rows, fixed when it's made (it keeps its size).
    pub rows: usize,
    /// Another computer's processes: asked there rather than sampled here.
    fetch: Option<Fetch>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Live").field("spec", &self.spec).field("rows", &self.rows).finish()
    }
}

impl Live {
    /// Sampled twice, a moment apart (CPU is a rate): what the panel starts with.
    pub fn new(spec: Spec, wake: Waker) -> Live {
        let me = crate::sandbox::uid();
        let (mut before, mut view) = (Before::default(), View::default());
        sample(&spec, &mut before, &mut view, me);
        std::thread::sleep(Duration::from_millis(500));
        sample(&spec, &mut before, &mut view, me);
        let rows = view.rows.len().clamp(1, spec.limit.clamp(1, MOST));
        Live {
            view: Mutex::new(view),
            spec,
            before: Mutex::new(before),
            drawn: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            born: Instant::now(),
            wake,
            rows,
            fetch: None,
        }
    }

    /// What another computer's window needs to show it.
    pub fn wire(&self) -> serde_json::Value {
        serde_json::json!({"spec": self.spec, "rows": self.rows, "view": *self.view.lock().unwrap_or_else(|p| p.into_inner())})
    }

    /// One shown in a tab running on another computer: its figures come from there.
    pub fn remote(d: &serde_json::Value, fetch: Fetch, wake: Waker) -> Option<Live> {
        let spec: Spec = serde_json::from_value(d["spec"].clone()).ok()?;
        let view: View = serde_json::from_value(d["view"].clone()).ok()?;
        let rows = d["rows"].as_u64().map_or(1, |r| r as usize).clamp(1, MOST);
        Some(Live {
            view: Mutex::new(view),
            spec,
            before: Mutex::new(Before::default()),
            drawn: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            born: Instant::now(),
            wake,
            rows,
            fetch: Some(fetch),
        })
    }

    /// Its figures now, for another computer's window (which asks every second while it shows
    /// them: they're kept fresh meanwhile).
    pub fn now(self: &Arc<Self>) -> serde_json::Value {
        self.drawn();
        serde_json::to_value(&*self.view.lock().unwrap_or_else(|p| p.into_inner())).unwrap_or_default()
    }

    /// The panel's height in cell rows.
    pub fn height(&self) -> usize {
        HEAD_ROWS + (self.rows * 3).div_ceil(2) + FOOT_ROWS
    }

    /// Drawn now: keep it fresh (its thread started if it had stopped).
    pub fn drawn(self: &Arc<Self>) {
        self.drawn.store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
        if self.stopped.load(Ordering::Relaxed) || self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let uid = crate::sandbox::uid();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let idle = me.born.elapsed().saturating_sub(Duration::from_millis(me.drawn.load(Ordering::Relaxed)));
                if idle > IDLE || me.stopped.load(Ordering::Relaxed) {
                    me.running.store(false, Ordering::Release);
                    return;
                }
                let mut view = me.view.lock().map(|v| v.clone()).unwrap_or_default();
                if let Some(f) = &me.fetch {
                    match f().and_then(|v| serde_json::from_value(v).ok()) {
                        Some(v) => view = v,
                        None => continue,
                    }
                } else if let Ok(mut b) = me.before.lock() {
                    sample(&me.spec, &mut b, &mut view, uid);
                }
                if let Ok(mut v) = me.view.lock() {
                    *v = view;
                }
                (me.wake)();
            }
        });
    }

    /// Whether it's updating (drawn lately, and not stopped).
    pub fn live(&self) -> bool {
        self.running.load(Ordering::Relaxed) && !self.stopped()
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Stop: no more updates (it keeps what it shows). Resume: updating again.
    pub fn stop(&self, stop: bool) {
        self.stopped.store(stop, Ordering::Relaxed);
        (self.wake)();
    }

    /// What Claude hears: what it is and the totals, then each one.
    pub fn reply(&self) -> String {
        let v = self.view.lock().map(|v| v.clone()).unwrap_or_default();
        let spec = &self.spec;
        let inside = if spec.root.is_some() { " in this tab's sandbox" } else { "" };
        if v.rows.is_empty() {
            return if spec.ranked() || spec.filtered() { format!("No {}{} found{inside}.", spec.noun(), spec.whose()) } else { format!("No processes match {}{inside}.", spec.chosen()) };
        }
        let n = v.rows.len() + v.more;
        let of = if v.ranked {
            format!(": {n} of the {} there are{inside}, picked when shown (they stay put, ones that end say so; ask again to rank anew)", v.pool)
        } else {
            format!(": {n} process{}", if n == 1 { "" } else { "es" })
        };
        let mem = match (v.threads, v.mem_kind) {
            (true, _) => String::new(),
            (false, Mem::Pss) => format!(", {} of memory (PSS: shared memory split between its users)", bytes(v.mem)),
            (false, Mem::Rss) => format!(", {} of memory (RSS)", bytes(v.mem)),
            (false, Mem::Mixed) => format!(", {} of memory (PSS where it can be read, else RSS)", bytes(v.mem)),
        };
        let mut s = format!("Shown to the user, live (it updates every second while it's on screen): {}{of}{mem}, {} of the CPU now (all {} cores).", v.title, percent(v.cpu), v.cores);
        for r in &v.rows {
            s.push_str(&format!("\n{}{} {}", "  ".repeat(r.depth as usize), r.name, r.shown_pid));
            if let Some((p, id)) = &r.process {
                s.push_str(&format!(" (in {p} {id})"));
            }
            let mut facts = Vec::new();
            if r.uid != v.me {
                facts.push(r.user.clone());
            }
            if r.kernel && !v.threads {
                facts.push("kernel thread".into());
            }
            if !r.sched.is_empty() {
                facts.push(if r.rt_threads > 1 && !v.threads { format!("{} ({} real-time threads)", r.sched, r.rt_threads) } else { r.sched.clone() });
            }
            if !facts.is_empty() {
                s.push_str(&format!(", {}", facts.join(", ")));
            }
            let mut figs = Vec::new();
            if !v.threads && !r.kernel {
                figs.push(bytes(r.mem));
            }
            figs.push(if r.gone { "ended".into() } else { format!("{} CPU", percent(r.cpu)) });
            if !v.threads && !r.kernel {
                figs.push(format!("{} thread{}", r.threads, if r.threads == 1 { "" } else { "s" }));
            }
            figs.push(format!("up {}", age(r.up)));
            if let Some(w) = state_word(r.state) {
                figs.push(w.0.into());
            }
            s.push_str(&format!(": {}", figs.join(", ")));
        }
        if v.more > 0 {
            s.push_str(&format!("\n… and {} more.", v.more));
        }
        s.push_str("\nThey see these figures, so there's no need to repeat them unless asked.");
        s
    }
}

/// A state worth saying (blocked, a zombie, stopped), and whether it's bad.
fn state_word(c: char) -> Option<(&'static str, bool)> {
    match c {
        'D' => Some(("blocked", false)),
        'Z' | 'X' => Some(("zombie", true)),
        'T' | 't' => Some(("stopped", false)),
        _ => None,
    }
}

/// "626 MB", "1.2 GB", "980 kB".
pub fn bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} kB", b / 1e3)
    }
}

/// "1.5%", "23%", "0%".
pub fn percent(p: f64) -> String {
    if p < 0.05 {
        "0%".into()
    } else if p < 10.0 {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}

/// "13s", "7m", "3h 12m", "2d 4h".
pub fn age(s: f64) -> String {
    let s = s as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_processes",
        "description": "Show running processes (or threads) in a live panel, instead of ps, top or /proc: CPU now and over the last minute, memory (PSS), threads, scheduling (FIFO/RR priority, nice), user, age; updated every second. It reads every process itself: don't rank them with ps first. Name processes or give pids to show them in their tree, or none for a ranked list. limit is the number the user asked for (\"top 30\" is 30). threads lists threads (real-time audio threads live inside ordinary processes).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "names": {"type": "array", "items": {"type": "string"}, "description": "Process names, or part of them."},
                "pids": {"type": "array", "items": {"type": "integer"}},
                "children": {"type": "boolean", "description": "Named ones' children too (the default)."},
                "threads": {"type": "boolean", "description": "Threads rather than processes."},
                "kernel": {"type": "boolean", "description": "true: only kernel threads; false: leave them out."},
                "realtime": {"type": "boolean", "description": "Only SCHED_FIFO, SCHED_RR or SCHED_DEADLINE ones (by priority)."},
                "user": {"type": "string", "description": "Only this user's: a name, a uid or \"me\"."},
                "state": {"type": "string", "enum": ["running", "blocked", "sleeping", "stopped", "zombie"], "description": "Only this state (blocked: uninterruptible)."},
                "sort": {"type": "string", "enum": ["cpu", "memory", "threads", "priority", "newest", "oldest", "name"], "description": "Ranked by (cpu if left out)."},
                "limit": {"type": "integer", "description": "How many, up to 100 (10 ranked, 30 named)."}
            }
        }
    })
}

// ------------------------------------------------------------------------------ drawing ---

/// The tab's process panels over the rows kept for them.
#[allow(clippy::too_many_arguments)]
pub fn draw(r: &mut Renderer, d: &mut Desk, band: &Band, live: &Arc<Live>, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<crate::panel::Hit>) {
    let (cw, ch) = cell;
    let l = d.look;
    live.drawn();
    let v = live.view.lock().map(|v| v.clone()).unwrap_or_default();
    let (x, top, w) = (at.0 + band.col as f32 * cw, at.1 + band.row as f32 * ch, band.cols as f32 * cw);
    let h = band.rows as f32 * ch;
    let row_h = ch * 1.5;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 1.0, at.1 + y0 as f32 * ch, w + 2.0, (y1 - y0) as f32 * ch);
        r.clip(Some([clip.x, clip.y, clip.r(), clip.b()]));
        d.clip(Some(clip));
        let pad = (ch * 0.2).round();
        // The header: what it is and how many, then memory, CPU and the last minute of it.
        let head = Rect::new(x, top + pad, w, 2.0 * ch - 2.0 * pad);
        r.rounded(head.x, head.y, head.r(), head.b(), d.u(8.0), rgba(l.card, 1.0));
        let cy = head.cy();
        let mut right = head.r() - d.u(6.0);
        // Stop (or Resume), then whether it's updating.
        let stopped = live.stopped();
        let (label, act) = if stopped { ("Resume", crate::panel::Act::Resume) } else { ("Stop", crate::panel::Act::Stop) };
        let bw = d.width(label, desk::BODY, true) + d.u(24.0);
        let btn = Rect::new(right - bw, head.y + d.u(5.0), bw, head.h - d.u(10.0));
        let hot = btn.contains(mouse.0, mouse.1) && clip.contains(mouse.0, mouse.1);
        d.button(btn, label, if stopped { desk::Btn::Suggested } else { desk::Btn::Normal }, hot);
        let q = btn.and(&clip);
        if q.w > 0.0 && q.h > 0.0 {
            hits.push(crate::panel::Hit { r: q, block: band.block, act });
        }
        right = btn.x - d.u(12.0);
        let (dot, state) = if stopped {
            (l.faint, "Stopped")
        } else if live.live() {
            (l.ok, "Live")
        } else {
            (l.faint, "Paused")
        };
        let sw = d.width(state, desk::SMALL, false);
        d.text(right - sw, cy, state, desk::SMALL, false, l.dim);
        r.circle(right - sw - d.u(8.0), cy, d.u(3.5), rgba(dot, 1.0));
        right -= sw + d.u(26.0);
        // The last minute of CPU: a bar a second, the tallest the busiest moment (a core's worth at least).
        let gw = (w * 0.22).clamp(d.u(60.0), d.u(180.0));
        let graph = Rect::new(right - gw, head.y + d.u(7.0), gw, head.h - d.u(14.0));
        r.rounded(graph.x, graph.y, graph.r(), graph.b(), d.u(4.0), rgba(l.bg, 0.6));
        let peak = v.history.iter().copied().fold(100.0 / v.cores.max(1) as f64, f64::max);
        let slot = graph.w / HISTORY as f32;
        for (k, &c) in v.history.iter().enumerate() {
            let bh = ((c / peak) as f32 * (graph.h - d.u(2.0))).max(if c > 0.0 { 1.0 } else { 0.0 });
            let bx = graph.r() - (v.history.len() - k) as f32 * slot;
            r.rect(bx + slot * 0.15, graph.b() - d.u(1.0) - bh, bx + slot * 0.85, graph.b() - d.u(1.0), rgba(l.accent, 0.85));
        }
        right = graph.x - d.u(14.0);
        let mut stats = vec![(percent(v.cpu), "CPU")];
        if v.show_mem {
            stats.push((bytes(v.mem), "memory"));
        }
        for (value, what) in stats {
            let ww = d.width(what, desk::SMALL, false);
            d.text(right - ww, cy, what, desk::SMALL, false, l.dim);
            let left = d.text_right(right - ww - d.u(5.0), cy, &value, desk::BODY, true, l.fg);
            right = left - d.u(16.0);
        }
        let mut cx = head.x + d.u(14.0);
        let title = d.fit(&v.title, desk::BODY, true, (right - cx - d.u(80.0)).max(d.u(40.0)));
        cx += d.text(cx, cy, &title, desk::BODY, true, l.fg);
        let n = v.rows.len() + v.more;
        let count = if v.ranked { format!("  ·  {n} of {}", v.pool) } else { format!("  ·  {n} process{}", if n == 1 { "" } else { "es" }) };
        if cx + d.width(&count, desk::SMALL, false) < right {
            d.text(cx, cy, &count, desk::SMALL, false, l.dim);
        }

        // The columns: the process (or thread), whose, its priority, CPU (a bar of the whole),
        // memory (a bar of the biggest), threads, age; those with nothing to say left out.
        let narrow = w < d.u(640.0);
        let mut right = x + w - d.u(14.0);
        let mut column = |on: bool, wide: f32| {
            on.then(|| {
                let at = right;
                right -= wide;
                at
            })
        };
        let x_up = column(true, d.u(64.0)).unwrap_or_default();
        let x_thr = column(v.show_mem && !narrow, d.u(64.0));
        let x_mem = column(v.show_mem, d.u(150.0));
        let x_cpu = column(true, d.u(130.0)).unwrap_or_default();
        let x_sched = column(v.show_sched, d.u(88.0));
        let x_user = column(v.show_user && !narrow, d.u(84.0));
        let name_r = right - d.u(10.0);
        let hy = top + 2.0 * ch + ch / 2.0;
        d.text(x + d.u(14.0), hy, if v.threads { "Thread" } else { "Process" }, desk::SMALL, false, l.dim);
        for (at, label) in [(x_user, "User"), (x_sched, "Priority"), (Some(x_cpu), "CPU"), (x_mem, "Memory"), (x_thr, "Threads"), (Some(x_up), "Up")] {
            if let Some(at) = at {
                d.text_right(at, hy, label, desk::SMALL, false, l.dim);
            }
        }
        let biggest = v.rows.iter().filter(|r| !r.kernel).map(|r| r.mem).max().unwrap_or(1).max(1);
        let mut hovered: Option<&Row> = None;
        for (k, row) in v.rows.iter().enumerate().take(live.rows) {
            let ry = (top + HEAD_ROWS as f32 * ch + k as f32 * row_h).round();
            let q = Rect::new(x, ry, w, (top + HEAD_ROWS as f32 * ch + (k + 1) as f32 * row_h).round() - ry);
            if q.contains(mouse.0, mouse.1) && clip.contains(mouse.0, mouse.1) {
                r.rounded(q.x, q.y + 1.0, q.r(), q.b() - 1.0, d.u(6.0), rgba(l.hover, 1.0));
                hovered = Some(row);
            }
            let cy = q.cy();
            let fg = if row.gone { l.faint } else { l.fg };
            let mut nx = x + d.u(14.0) + row.depth as f32 * d.u(16.0);
            if row.depth > 0 {
                // A small elbow from its parent.
                let ex = nx - d.u(10.0);
                r.rect(ex, cy - row_h * 0.45, ex + d.u(1.0), cy, rgba(l.sep, 1.0));
                r.rect(ex, cy - d.u(0.5), nx - d.u(3.0), cy + d.u(0.5), rgba(l.sep, 1.0));
            }
            let pid = format!("{}", row.shown_pid);
            let pw = d.width(&pid, desk::SMALL, false);
            let name = d.fit(&row.name, desk::BODY, false, (name_r - nx - pw - d.u(10.0)).max(d.u(30.0)));
            nx += d.text(nx, cy, &name, desk::BODY, false, fg) + d.u(8.0);
            if nx + pw < name_r {
                nx += d.text(nx, cy, &pid, desk::SMALL, false, l.faint) + d.u(10.0);
            }
            // A thread's process; a state worth saying.
            if let Some((p, id)) = &row.process {
                let t = format!("in {p} {id}");
                if nx + d.width(&t, desk::SMALL, false) < name_r {
                    nx += d.text(nx, cy, &t, desk::SMALL, false, l.dim) + d.u(10.0);
                }
            }
            if let Some((word, bad)) = state_word(row.state).filter(|_| !row.gone)
                && nx + d.width(word, desk::SMALL, true) < name_r
            {
                d.text(nx, cy, word, desk::SMALL, true, if bad { l.err } else { l.warn });
            }
            if let Some(at) = x_user {
                let t = d.fit(&row.user, desk::BODY, false, d.u(76.0));
                d.text_right(at, cy, &t, desk::BODY, false, if row.uid == v.me { l.dim } else { l.fg });
            }
            if let Some(at) = x_sched {
                let (t, c) = if row.sched.is_empty() {
                    ("–", l.faint)
                } else if row.rt {
                    (row.sched.as_str(), l.warn)
                } else {
                    (row.sched.as_str(), l.dim)
                };
                d.text_right(at, cy, t, desk::BODY, row.rt, c);
            }
            let said = if row.gone { "ended".to_string() } else { percent(row.cpu) };
            let bar = |r: &mut Renderer, d: &mut Desk, right: f32, frac: f64, c: u32| {
                let bw = d.u(56.0);
                let (bx, bh) = (right - d.u(52.0) - bw, d.u(4.0));
                r.rounded(bx, cy - bh / 2.0, bx + bw, cy + bh / 2.0, bh / 2.0, rgba(l.sep, 1.0));
                let fw = (bw * frac.clamp(0.0, 1.0) as f32).max(if frac > 0.0 { bh } else { 0.0 });
                if fw > 0.0 {
                    r.rounded(bx, cy - bh / 2.0, bx + fw, cy + bh / 2.0, bh / 2.0, rgba(c, 1.0));
                }
            };
            if !row.gone {
                bar(r, d, x_cpu, row.cpu / 100.0, if row.cpu >= 80.0 { l.warn } else { l.accent });
            }
            d.text_right(x_cpu, cy, &said, desk::BODY, false, fg);
            if let Some(at) = x_mem {
                if row.kernel {
                    d.text_right(at, cy, "–", desk::BODY, false, l.faint);
                } else if !row.gone {
                    bar(r, d, at, row.mem as f64 / biggest as f64, l.accent);
                    d.text_right(at, cy, &bytes(row.mem), desk::BODY, false, fg);
                }
            }
            if let Some(at) = x_thr {
                d.text_right(at, cy, &row.threads.to_string(), desk::BODY, false, if row.gone { l.faint } else { l.dim });
            }
            d.text_right(x_up, cy, &age(row.up), desk::BODY, false, if row.gone { l.faint } else { l.dim });
        }
        // The footer: the command line of the one under the pointer, else what this is.
        let fy = top + h - ch / 2.0;
        let foot = match hovered {
            Some(row) => {
                let mut f = row.cmd.clone();
                if let Some((p, id)) = &row.process {
                    f = format!("A thread of {p} {id}  ·  {f}");
                }
                if row.kernel && !v.threads {
                    f = format!("A kernel thread  ·  {f}");
                }
                if row.rt_threads > 1 && !v.threads {
                    f.push_str(&format!("  ·  {} real-time threads", row.rt_threads));
                }
                f
            }
            None if v.rows.is_empty() => "None running now.".to_string(),
            None => {
                let more = if v.more > 0 { format!("{} more not shown  ·  ", v.more) } else { String::new() };
                let mem = match (!v.show_mem, v.mem_kind) {
                    (true, _) => "",
                    (false, Mem::Pss) => "  ·  memory is each one's share (PSS)",
                    (false, Mem::Rss) => "  ·  memory is what each one touches (RSS)",
                    (false, Mem::Mixed) => "  ·  memory is each one's share (PSS), else what it touches (RSS)",
                };
                let picked = if v.ranked { "  ·  picked when shown" } else { "" };
                let when = if stopped { "stopped: Resume carries on" } else { "every second while it's on screen" };
                format!("{more}CPU is percent of all {} cores{mem}{picked}  ·  {when}", v.cores)
            }
        };
        let foot = d.fit(&foot, desk::SMALL, false, w - d.u(28.0));
        d.text(x + d.u(14.0), fy, &foot, desk::SMALL, false, if hovered.is_some() { l.dim } else { l.faint });
        r.clip(None);
        d.clip(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str, mem: u64) -> Proc {
        Proc {
            pid,
            tgid: pid,
            ns_tgid: pid,
            ppid,
            name: name.into(),
            process: name.into(),
            cmd: format!("/usr/bin/{name} --flag"),
            threads: 1,
            rss: mem,
            nspid: pid,
            uid: 1000,
            state: 'S',
            states: "S".into(),
            ..Proc::default()
        }
    }

    #[test]
    fn named_processes_come_with_their_children_each_under_its_parent() {
        let procs: HashMap<u32, Proc> = [p(1, 0, "systemd", 10), p(10, 1, "crud-code", 600), p(11, 10, "claude", 100), p(12, 10, "claude", 120), p(13, 12, "bash", 5), p(20, 1, "firefox", 900)]
            .into_iter()
            .map(|x| (x.pid, x))
            .collect();
        let scope: HashSet<u32> = procs.keys().copied().collect();
        let spec = Spec::from(&serde_json::json!({"names": ["Crud"], "sort": "memory"}), None);
        let chosen = reach(&procs, &spec, &scope);
        assert_eq!(chosen, HashSet::from([10, 11, 12, 13]));
        let by_id: HashMap<u32, &Proc> = procs.iter().map(|(k, v)| (*k, v)).collect();
        assert_eq!(tree(&by_id, &chosen, &|a, b| by_sort(Sort::Memory, a, b, &|_| 0.0)), [(10, 0), (12, 1), (13, 2), (11, 1)], "biggest first under each parent");
        // By program, any case; by id; a sandbox's own ids.
        let spec = Spec { names: vec!["firefox".into()], ..Spec::default() };
        assert_eq!(reach(&procs, &spec, &scope), HashSet::from([20]));
        let spec = Spec { pids: vec![11], ..Spec::default() };
        assert_eq!(reach(&procs, &spec, &scope), HashSet::from([11]));
        let mut boxed = procs.clone();
        boxed.get_mut(&13).unwrap().nspid = 3;
        let spec = Spec { pids: vec![3], root: Some(10), ..Spec::default() };
        assert_eq!(reach(&boxed, &spec, &below(&boxed, 10)), HashSet::from([13]));
        assert!(reach(&procs, &Spec { names: vec!["firefox".into()], root: Some(10), ..Spec::default() }, &below(&procs, 10)).is_empty(), "a sandboxed tab sees only its own");
    }

    #[test]
    fn what_to_show_is_read_from_the_call_and_said_plainly() {
        let spec = |j: Value| Spec::from(&j, None);
        let s = spec(serde_json::json!({}));
        assert_eq!((s.ranked(), s.limit, s.sort, s.title(), s.phrase(true)), (true, TOP, Sort::Cpu, "Busiest processes".to_string(), "busiest 10 processes".to_string()));
        let s = spec(serde_json::json!({"limit": 30}));
        assert_eq!((s.limit, s.phrase(true).as_str()), (30, "busiest 30 processes"));
        assert_eq!(spec(serde_json::json!({"limit": 5000})).limit, MOST);
        let s = spec(serde_json::json!({"kernel": true, "sort": "memory", "limit": 30}));
        assert_eq!(s.phrase(true), "30 kernel threads using the most memory");
        let s = spec(serde_json::json!({"realtime": true, "threads": true}));
        assert_eq!((s.sort, s.title().as_str()), (Sort::Priority, "Highest-priority real-time threads"), "real-time: by priority unless asked");
        let s = spec(serde_json::json!({"names": ["pipewire"], "threads": true, "limit": 20}));
        assert_eq!((s.ranked(), s.phrase(true).as_str()), (true, "busiest 20 threads of pipewire"));
        let s = spec(serde_json::json!({"names": ["crud-code", "claude"]}));
        assert_eq!((s.ranked(), s.limit, s.title().as_str()), (false, NAMED, "crud-code and claude"));
        let s = spec(serde_json::json!({"pids": [641, 599, 15, 2330, 2722, 101]}));
        assert_eq!(s.title(), "Processes 641, 599, 15 and 3 more");
        assert_eq!(spec(serde_json::json!({"pids": [641]})).title(), "Process 641");
        let s = spec(serde_json::json!({"state": "blocked", "user": "root", "sort": "newest"}));
        assert_eq!((s.state, s.user), (Some(State::Blocked), Some(0)));
        assert_eq!(s.phrase(false), "newest blocked processes run by root");
        assert_eq!(spec(serde_json::json!({"user": "me"})).user, Some(crate::sandbox::uid()));
        for (bad, said) in [
            (serde_json::json!({"user": "no-such-person"}), "There's no user named no-such-person here."),
            (serde_json::json!({"sort": "colour"}), "Can't sort by colour"),
            (serde_json::json!({"state": "happy"}), "Not a state: happy"),
        ] {
            assert!(spec(bad).problem.is_some_and(|p| p.starts_with(said)), "{said}");
        }
    }

    #[test]
    fn its_stat_and_scheduling_are_read() {
        // A name with spaces and parentheses; a real-time kernel thread.
        let line = "1951 (data loop (0)) S 1 1951 1951 0 -1 2097216 0 0 0 0 40 2 0 0 -51 -5 3 0 1234 0 25 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 88 1 0 0 0\n";
        let st = parse_stat(line).unwrap();
        assert_eq!((st.name.as_str(), st.state, st.ppid, st.ticks, st.threads, st.start, st.rss_pages), ("data loop (0)", 'S', 1, 42, 3, 1234, 25));
        assert!(st.flags & PF_KTHREAD != 0);
        assert_eq!((st.sched.policy, st.sched.rt, st.sched.nice, st.sched.label().as_str()), (1, 88, -5, "FIFO 88"));
        let s = |policy, rt, nice| Sched { policy, rt, nice };
        let order = [s(6, 0, 0), s(1, 99, 0), s(2, 50, 0), s(0, 0, -5), s(0, 0, 0), s(3, 0, 0), s(0, 0, 10), s(5, 0, 0)];
        assert!(order.windows(2).all(|w| w[0].rank() >= w[1].rank()), "deadline, then real-time by priority, then by nice, idle last");
        assert_eq!((s(0, 0, 0).label(), s(0, 0, -5).label(), s(2, 50, 0).label()), (String::new(), "nice -5".to_string(), "RR 50".to_string()));
        // A process is as real-time as its highest thread; its threads' states count.
        let mut jack = p(2064, 1, "jackdbus", 60);
        let mut t1 = p(2065, 1, "jackdbus", 60);
        t1.sched = s(1, 89, 0);
        let mut t2 = p(2066, 1, "jackdbus", 60);
        t2.sched = s(1, 88, 0);
        t2.state = 'R';
        scan(&mut jack, &[p(2064, 1, "jackdbus", 60), t1, t2]);
        assert_eq!((jack.sched.label().as_str(), jack.rt_threads, jack.states.as_str()), ("FIFO 89", 2, "RS"));
        // Not real-time: its own nice, not its threads'.
        let mut plasma = p(2082, 1, "plasmashell", 200);
        plasma.sched = s(0, 0, -4);
        let mut busy = p(2090, 1, "plasmashell", 200);
        busy.sched = s(0, 0, -20);
        scan(&mut plasma, &[busy]);
        assert_eq!(plasma.sched.label(), "nice -4");
    }

    #[test]
    fn a_ranked_list_is_filtered_then_ranked_and_cut() {
        let mut kt = p(5000015, 2, "ksoftirqd/0", 0);
        kt.kernel = true;
        kt.sched = Sched { policy: 1, rt: 50, nice: 0 };
        kt.rt_threads = 1;
        let mut jack = p(5002064, 1, "jackdbus", 60);
        jack.sched = Sched { policy: 1, rt: 89, nice: 0 };
        jack.rt_threads = 2;
        let mut root = p(5000641, 1, "lulod-system", 5);
        root.uid = 0;
        let mut z = p(5000700, 1, "defunct", 0);
        (z.state, z.states, z.uid) = ('Z', "Z".into(), 1000);
        let mut big = p(5000900, 1, "firefox", 5000900);
        big.uid = 1000;
        let all = [kt, jack, root, z, big];
        let cpu = |q: &Proc| f64::from(q.pid % 7);
        // (Ids no process can have: above the kernel's highest, 2^22.)
        let pick = |j: Value| -> Vec<u32> {
            let spec = Spec::from(&j, None);
            rank(&spec, all.iter().filter(|q| kind_ok(&spec, q)).collect(), &cpu).into_iter().map(|t| t.1).collect()
        };
        assert_eq!(pick(serde_json::json!({"realtime": true})), [5002064, 5000015], "real-time, highest first");
        assert_eq!(pick(serde_json::json!({"kernel": true})), [5000015]);
        assert_eq!(pick(serde_json::json!({"kernel": false, "sort": "memory", "limit": 2})), [5000900, 5002064]);
        assert_eq!(pick(serde_json::json!({"user": "0"})), [5000641]);
        assert_eq!(pick(serde_json::json!({"state": "zombie"})), [5000700]);
        assert_eq!(pick(serde_json::json!({"sort": "name", "limit": 3})), [5000700, 5000900, 5002064]);
        assert_eq!(pick(serde_json::json!({"limit": 2})), [5000015, 5000700], "busiest: the most CPU");
    }

    #[test]
    fn this_process_is_read_and_sampled_with_its_cpu_and_memory() {
        let me = std::process::id();
        let uid = crate::sandbox::uid();
        let p = read(me, false).expect("this process");
        assert_eq!((p.pid, p.uid), (me, uid));
        assert!(p.threads >= 1 && p.rss > 0 && !p.kernel);
        assert!(share_of(me).is_some_and(|x| x > 0), "its own smaps_rollup is readable");
        assert!(!p.cmd.is_empty());
        // Two samples: this process, its CPU a rate between them.
        let spec = Spec { pids: vec![me], children: false, limit: NAMED, ..Spec::default() };
        let (mut b, mut v) = (Before::default(), View::default());
        sample(&spec, &mut b, &mut v, uid);
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(150) {
            std::hint::black_box((0..1000).sum::<u64>());
        }
        sample(&spec, &mut b, &mut v, uid);
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].pid, me);
        assert!(v.mem > 0 && v.history.len() == 1 && v.mem_kind == Mem::Pss && !v.show_user);
        assert!(v.title.starts_with("Process "));
        // Its threads: ranked, picked on the second sample, each in this process.
        // (Not its children's: other tests run programs from it meanwhile.)
        let spec = Spec::from(&serde_json::json!({"pids": [me], "children": false, "threads": true, "sort": "name", "limit": 100}), None);
        let (mut b, mut v) = (Before::default(), View::default());
        sample(&spec, &mut b, &mut v, uid);
        assert!(v.rows.is_empty(), "picked once CPU can be measured");
        sample(&spec, &mut b, &mut v, uid);
        assert!(b.picked && !v.rows.is_empty() && v.threads && v.ranked);
        assert!(v.rows.iter().all(|r| r.pid == me || r.process.as_ref().is_some_and(|(_, id)| *id == me)), "each in this process");
        assert!(v.rows.iter().any(|r| r.pid == me && r.process.is_none()), "its main thread, which is the process");
    }

    #[test]
    fn kernel_threads_and_others_processes_are_read_too() {
        let uid = crate::sandbox::uid();
        let spec = Spec::from(&serde_json::json!({"kernel": true, "sort": "name", "limit": 5}), None);
        let (mut b, mut v) = (Before::default(), View::default());
        sample(&spec, &mut b, &mut v, uid);
        sample(&spec, &mut b, &mut v, uid);
        // (Not in a pid namespace of its own, where there are none to see.)
        if b.pool == 0 {
            return;
        }
        assert_eq!(v.rows.len(), b.pool.min(5));
        assert!(v.rows.iter().all(|r| r.kernel && r.mem == 0 && r.uid == 0 && r.cmd.starts_with('[')), "{:?}", v.rows);
        assert!(v.show_user && !v.show_mem && v.title == "Kernel threads, by name");
    }

    #[test]
    fn claude_hears_the_figures_short() {
        let row = |pid, depth, name: &str, mem, threads, up| Row { pid, shown_pid: pid, depth, name: name.into(), mem, threads, up, uid: 1000, user: "me".into(), state: 'S', ..Row::default() };
        let mut rows = vec![row(5, 0, "crud-code", 626_000_000, 14, 420.0), row(6, 1, "claude", 106_000_000, 1, 13.0)];
        rows[0].cpu = 1.5;
        let mut kt = row(15, 0, "ksoftirqd/0", 0, 1, 90_000.0);
        (kt.kernel, kt.uid, kt.user, kt.sched, kt.rt) = (true, 0, "root".into(), "FIFO 50".into(), true);
        let mut jack = row(2064, 0, "jackdbus", 60_000_000, 7, 3600.0);
        (jack.sched, jack.rt, jack.rt_threads, jack.state) = ("FIFO 89".into(), true, 2, 'D');
        rows.extend([kt, jack]);
        let live = Live {
            view: Mutex::new(View { title: "crud-code".into(), rows, cpu: 1.5, mem: 792_000_000, cores: 8, mem_kind: Mem::Pss, me: 1000, ..View::default() }),
            spec: Spec { names: vec!["crud-code".into()], ..Spec::default() },
            before: Mutex::new(Before::default()),
            drawn: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            born: Instant::now(),
            wake: Arc::new(|| {}),
            rows: 4,
            fetch: None,
        };
        let said = live.reply();
        assert!(said.starts_with("Shown to the user, live"), "{said}");
        assert!(said.contains("crud-code: 4 processes, 792 MB of memory (PSS"), "{said}");
        assert!(said.contains("\ncrud-code 5: 626 MB, 1.5% CPU, 14 threads, up 7m"), "{said}");
        assert!(said.contains("\n  claude 6: 106 MB, 0% CPU, 1 thread, up 13s"), "{said}");
        assert!(said.contains("\nksoftirqd/0 15, root, kernel thread, FIFO 50: 0% CPU, up 1d 1h"), "{said}");
        assert!(said.contains("\njackdbus 2064, FIFO 89 (2 real-time threads): 60 MB, 0% CPU, 7 threads, up 1h 0m, blocked"), "{said}");
        assert_eq!(live.height(), HEAD_ROWS + 6 + FOOT_ROWS);
        assert_eq!((age(3.0 * 3600.0 + 720.0), age(2.0 * 86400.0 + 4.0 * 3600.0)), ("3h 12m".to_string(), "2d 4h".to_string()));
        assert_eq!((bytes(1_200_000_000), bytes(980_000)), ("1.2 GB".to_string(), "980 kB".to_string()));
    }
}
