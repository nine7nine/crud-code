//! show_processes: running processes as a small live panel in the conversation (a tree of them
//! with their CPU, memory, threads and age, and the CPU over the last minute), read from /proc by
//! Crud-Code itself. It updates every second while it's on screen, and stops when it isn't.
//! Claude hears the figures once, short.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::engine::Waker;
use crate::pics::Band;
use crate::render::{Renderer, rgba};

pub const TOOL: &str = "mcp__crud__show_processes";
/// Processes shown at most (more: "+N more"); and with nothing named, the busiest this many.
const MOST_ROWS: usize = 12;
const TOP: usize = 10;
/// The panel's rows: its header, the column names, then each process in 1½ rows, then a footer.
const HEAD_ROWS: usize = 3;
const FOOT_ROWS: usize = 1;
/// Samples of CPU kept for the sparkline (one a second).
const HISTORY: usize = 60;
/// Drawn longer ago than this, it stops sampling.
const IDLE: Duration = Duration::from_secs(3);

/// What to show: processes named so (any case, in their name or program), these process ids,
/// and their children; in a sandboxed tab, only what's in its sandbox (under `root`).
#[derive(Clone, Debug, Default)]
pub struct Spec {
    pub names: Vec<String>,
    pub pids: Vec<u32>,
    pub children: bool,
    pub root: Option<u32>,
    /// With nothing named: the busiest, fixed when first shown.
    pub top: bool,
}

impl Spec {
    pub fn from(input: &Value, root: Option<u32>) -> Spec {
        let list = |k: &str| input.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let names: Vec<String> = list("names").iter().filter_map(Value::as_str).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        let pids: Vec<u32> = list("pids").iter().filter_map(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))).filter_map(|p| u32::try_from(p).ok()).collect();
        let top = names.is_empty() && pids.is_empty();
        Spec { names, pids, children: input.get("children").and_then(Value::as_bool).unwrap_or(true), root, top }
    }

    fn title(&self) -> String {
        match (self.names.as_slice(), self.pids.as_slice()) {
            ([], []) => "Busiest processes".into(),
            ([], [p]) => format!("Process {p}"),
            ([], ps) => format!("{} processes", ps.len()),
            (ns, _) => ns.join(", "),
        }
    }
}

// ------------------------------------------------------------------------------ /proc ---

/// One process as /proc has it.
#[derive(Clone, Debug)]
struct Proc {
    pid: u32,
    ppid: u32,
    name: String,
    cmd: String,
    threads: u32,
    /// CPU time used, in clock ticks.
    ticks: u64,
    /// When it started, in clock ticks after boot.
    start: u64,
    rss: u64,
    /// Its share of memory shared with others (smaps_rollup), when it can be read.
    pss: Option<u64>,
    /// Its id as its own pid namespace has it (a sandbox's).
    nspid: u32,
}

impl Proc {
    fn mem(&self) -> u64 {
        self.pss.unwrap_or(self.rss)
    }
    /// Its program's file name.
    fn program(&self) -> &str {
        let a0 = self.cmd.split(' ').next().unwrap_or("");
        a0.rsplit('/').next().unwrap_or(a0)
    }
}

fn ticks_per_sec() -> f64 {
    rustix::param::clock_ticks_per_second() as f64
}

fn uptime() -> f64 {
    std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next()?.parse().ok()).unwrap_or(0.0)
}

/// Process `pid`, if it's the user's and still there. (`full`: its memory's shares too, which
/// costs the kernel a walk of its pages: only for those shown.)
fn read(pid: u32, uid: u32, full: bool) -> Option<Proc> {
    use std::os::unix::fs::MetadataExt;
    let dir = format!("/proc/{pid}");
    if std::fs::metadata(&dir).ok()?.uid() != uid {
        return None;
    }
    let stat = std::fs::read_to_string(format!("{dir}/stat")).ok()?;
    // "pid (name) S ppid …": the name can hold spaces and parentheses.
    let (open, close) = (stat.find('(')?, stat.rfind(')')?);
    let name = stat[open + 1..close].to_string();
    let f: Vec<&str> = stat[close + 2..].split(' ').collect();
    let n = |k: usize| f.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    // After the name: state 0, ppid 1, … utime 11, stime 12, … num_threads 17, … starttime 19,
    // vsize 20, rss 21 (pages).
    let page = rustix::param::page_size() as u64;
    let cmd = std::fs::read(format!("{dir}/cmdline"))
        .map(|b| b.split(|&c| c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let status = std::fs::read_to_string(format!("{dir}/status")).unwrap_or_default();
    let nspid = status.lines().find_map(|l| l.strip_prefix("NSpid:")).and_then(|v| v.split_whitespace().last()?.parse().ok()).unwrap_or(pid);
    let pss = full
        .then(|| std::fs::read_to_string(format!("{dir}/smaps_rollup")).ok())
        .flatten()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("Pss:")).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()))
        .map(|kb| kb * 1024);
    let mut cmd = if cmd.is_empty() { format!("[{name}]") } else { cmd };
    if cmd.len() > 400 {
        let mut cut = 400;
        while !cmd.is_char_boundary(cut) {
            cut -= 1;
        }
        cmd.truncate(cut);
        cmd.push('…');
    }
    Some(Proc { pid, ppid: n(1) as u32, name, cmd, threads: n(17) as u32, ticks: n(11) + n(12), start: n(19), rss: n(21) * page, pss, nspid })
}

/// All the user's processes (without their memory's shares).
fn all(uid: u32) -> HashMap<u32, Proc> {
    let mut out = HashMap::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        if let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok())
            && let Some(p) = read(pid, uid, false)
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

/// Which of `procs` the spec names (before their children).
fn named(procs: &HashMap<u32, Proc>, spec: &Spec, scope: &HashSet<u32>) -> HashSet<u32> {
    procs
        .values()
        .filter(|p| scope.contains(&p.pid))
        .filter(|p| {
            spec.pids.iter().any(|&q| q == p.pid || (spec.root.is_some() && q == p.nspid))
                || spec.names.iter().any(|n| p.name.to_lowercase().contains(n.as_str()) || p.program().to_lowercase().contains(n.as_str()))
        })
        .map(|p| p.pid)
        .collect()
}

/// The ones shown, in tree order (each under its parent, biggest first): (pid, depth).
fn tree(procs: &HashMap<u32, Proc>, chosen: &HashSet<u32>) -> Vec<(u32, u8)> {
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
    let by_mem = |v: &mut Vec<u32>| v.sort_by_key(|q| (std::cmp::Reverse(procs.get(q).map_or(0, Proc::mem)), *q));
    by_mem(&mut roots);
    for v in kids.values_mut() {
        by_mem(v);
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

/// A process as shown.
#[derive(Clone, Debug)]
pub struct Row {
    pub pid: u32,
    /// The id it's shown with (a sandbox's own).
    pub shown_pid: u32,
    pub depth: u8,
    pub name: String,
    pub cmd: String,
    /// Percent of one core, now.
    pub cpu: f64,
    pub mem: u64,
    pub threads: u32,
    /// Seconds since it started.
    pub up: f64,
    pub gone: bool,
}

/// What the panel shows, as last sampled.
#[derive(Clone, Debug, Default)]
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
    /// Whether memory is their share (PSS) rather than all they touch (RSS).
    pub pss: bool,
}

/// What a sample needs from the one before: each process's CPU ticks then, and when.
#[derive(Debug, Default)]
struct Before {
    ticks: HashMap<u32, u64>,
    at: Option<Instant>,
    /// The busiest, fixed when first shown (Spec::top).
    top: Vec<u32>,
}

fn sample(spec: &Spec, before: &mut Before, view: &mut View, uid: u32) {
    let procs = all(uid);
    let now = Instant::now();
    let secs = before.at.map_or(0.0, |t| now.duration_since(t).as_secs_f64());
    let hz = ticks_per_sec();
    let cpu_of = |p: &Proc| -> f64 {
        match before.ticks.get(&p.pid) {
            Some(&t) if secs > 0.05 => (p.ticks.saturating_sub(t) as f64 / hz / secs * 100.0).max(0.0),
            _ => 0.0,
        }
    };
    let scope: HashSet<u32> = match spec.root {
        Some(r) => {
            let mut s = below(&procs, r);
            s.remove(&r);
            s
        }
        None => procs.keys().copied().collect(),
    };
    let order: Vec<(u32, u8)> = if spec.top {
        if before.top.is_empty() && before.at.is_some() {
            let mut busy: Vec<&Proc> = procs.values().filter(|p| scope.contains(&p.pid)).collect();
            busy.sort_by(|a, b| cpu_of(b).total_cmp(&cpu_of(a)).then(b.rss.cmp(&a.rss)));
            before.top = busy.iter().take(TOP).map(|p| p.pid).collect();
        }
        before.top.iter().map(|&p| (p, 0)).collect()
    } else {
        let mut chosen = named(&procs, spec, &scope);
        if spec.children {
            let roots: Vec<u32> = chosen.iter().copied().collect();
            for r in roots {
                chosen.extend(below(&procs, r).into_iter().filter(|p| scope.contains(p)));
            }
        }
        tree(&procs, &chosen)
    };
    let up_now = uptime();
    let mut rows = Vec::new();
    for &(pid, depth) in &order {
        match read(pid, uid, true) {
            Some(p) => rows.push(Row {
                pid,
                shown_pid: if spec.root.is_some() { p.nspid } else { pid },
                depth,
                cpu: cpu_of(&p),
                mem: p.mem(),
                threads: p.threads,
                up: (up_now - p.start as f64 / hz).max(0.0),
                name: p.name.clone(),
                cmd: p.cmd.clone(),
                gone: false,
            }),
            // (The busiest, fixed: one that's ended stays, said so.)
            None if spec.top => {
                if let Some(old) = view.rows.iter().find(|r| r.pid == pid) {
                    rows.push(Row { gone: true, cpu: 0.0, ..old.clone() });
                }
            }
            None => {}
        }
    }
    view.pss = order.iter().any(|&(pid, _)| std::fs::metadata(format!("/proc/{pid}/smaps_rollup")).is_ok());
    view.cpu = rows.iter().map(|r| r.cpu).sum();
    view.mem = rows.iter().filter(|r| !r.gone).map(|r| r.mem).sum();
    view.more = rows.len().saturating_sub(MOST_ROWS);
    rows.truncate(MOST_ROWS);
    view.rows = rows;
    view.cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    view.title = spec.title();
    if before.at.is_some() {
        view.history.push_back(view.cpu);
        while view.history.len() > HISTORY {
            view.history.pop_front();
        }
    }
    before.ticks = procs.values().map(|p| (p.pid, p.ticks)).collect();
    before.at = Some(now);
}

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
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Live").field("spec", &self.spec).field("rows", &self.rows).finish()
    }
}

impl Live {
    /// Sampled twice, a moment apart (CPU is a rate): what the panel starts with.
    pub fn new(spec: Spec, wake: Waker) -> Live {
        let uid = crate::sandbox::uid();
        let (mut before, mut view) = (Before::default(), View::default());
        sample(&spec, &mut before, &mut view, uid);
        std::thread::sleep(Duration::from_millis(500));
        sample(&spec, &mut before, &mut view, uid);
        let rows = view.rows.len().clamp(1, MOST_ROWS);
        Live { view: Mutex::new(view), spec, before: Mutex::new(before), drawn: AtomicU64::new(0), running: AtomicBool::new(false), stopped: AtomicBool::new(false), born: Instant::now(), wake, rows }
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
                if let Ok(mut b) = me.before.lock() {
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

    /// What Claude hears: the totals, then each process.
    pub fn reply(&self) -> String {
        let v = self.view.lock().map(|v| v.clone()).unwrap_or_default();
        if v.rows.is_empty() {
            let what = if self.spec.top { "No processes of yours found".to_string() } else { format!("No processes of yours match {}", self.spec.title()) };
            let inside = if self.spec.root.is_some() { " in this tab's sandbox" } else { "" };
            return format!("{what}{inside}.");
        }
        let mut s = format!(
            "Shown to the user, live (it updates every second while it's on screen): {} process{}, {} of memory{}, {} of one CPU core now ({} cores).",
            v.rows.len() + v.more,
            if v.rows.len() + v.more == 1 { "" } else { "es" },
            bytes(v.mem),
            if v.pss { " (PSS: shared memory split between its users)" } else { " (RSS)" },
            percent(v.cpu),
            v.cores
        );
        for r in &v.rows {
            s.push_str(&format!(
                "\n{}{} {}: {}, {} CPU, {} thread{}, up {}",
                "  ".repeat(r.depth as usize),
                r.name,
                r.shown_pid,
                bytes(r.mem),
                percent(r.cpu),
                r.threads,
                if r.threads == 1 { "" } else { "s" },
                age(r.up)
            ));
        }
        if v.more > 0 {
            s.push_str(&format!("\n… and {} more.", v.more));
        }
        s.push_str("\nThey see these figures, so there's no need to repeat them unless asked.");
        s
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
        "description": "Show the user running processes in Crud-Code, the app this conversation runs in: a small live panel in the conversation with each process (under its parent), its CPU (now), memory (its share, PSS), threads and age, and the CPU over the last minute. It updates every second while it's on screen. Use it whenever the user asks what's running, or how much CPU or memory something uses (a program, a build, a test run, Crud-Code itself), instead of ps, top or reading /proc. Name the processes (by name: matched in the name or program, any case) or give their ids; their children come too. With neither, it shows the busiest. You get back the figures, short; the user sees them, so don't repeat them unless asked.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "names": {"type": "array", "items": {"type": "string"}, "description": "Process names, or part of them (\"crud-code\", \"claude\", \"cargo\")."},
                "pids": {"type": "array", "items": {"type": "integer"}},
                "children": {"type": "boolean", "description": "Their children too (the default)."}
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
    let row_h = (ch * 1.5).round();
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
        // The last minute of CPU: a bar a second, the tallest the busiest moment (a core at least).
        let gw = (w * 0.22).clamp(d.u(60.0), d.u(180.0));
        let graph = Rect::new(right - gw, head.y + d.u(7.0), gw, head.h - d.u(14.0));
        r.rounded(graph.x, graph.y, graph.r(), graph.b(), d.u(4.0), rgba(l.bg, 0.6));
        let peak = v.history.iter().copied().fold(100.0f64, f64::max);
        let slot = graph.w / HISTORY as f32;
        for (k, &c) in v.history.iter().enumerate() {
            let bh = ((c / peak) as f32 * (graph.h - d.u(2.0))).max(if c > 0.0 { 1.0 } else { 0.0 });
            let bx = graph.r() - (v.history.len() - k) as f32 * slot;
            r.rect(bx + slot * 0.15, graph.b() - d.u(1.0) - bh, bx + slot * 0.85, graph.b() - d.u(1.0), rgba(l.accent, 0.85));
        }
        right = graph.x - d.u(14.0);
        for (value, what) in [(percent(v.cpu), "CPU"), (bytes(v.mem), "memory")] {
            let ww = d.width(what, desk::SMALL, false);
            d.text(right - ww, cy, what, desk::SMALL, false, l.dim);
            let left = d.text_right(right - ww - d.u(5.0), cy, &value, desk::BODY, true, l.fg);
            right = left - d.u(16.0);
        }
        let mut cx = head.x + d.u(14.0);
        let title = d.fit(&v.title, desk::BODY, true, (right - cx - d.u(80.0)).max(d.u(40.0)));
        cx += d.text(cx, cy, &title, desk::BODY, true, l.fg);
        let n = v.rows.len() + v.more;
        let count = format!("  ·  {n} process{}", if n == 1 { "" } else { "es" });
        if cx + d.width(&count, desk::SMALL, false) < right {
            d.text(cx, cy, &count, desk::SMALL, false, l.dim);
        }

        // The columns: process, CPU (a bar of one core), memory (a bar of the biggest), threads, age.
        let narrow = w < d.u(560.0);
        let col_up = d.u(64.0);
        let col_thr = if narrow { 0.0 } else { d.u(64.0) };
        let col_mem = d.u(150.0);
        let col_cpu = d.u(130.0);
        let x_up = x + w - d.u(14.0);
        let x_thr = x_up - col_up;
        let x_mem = x_thr - col_thr;
        let x_cpu = x_mem - col_mem;
        let name_r = x_cpu - col_cpu - d.u(10.0);
        let hy = top + 2.0 * ch + ch / 2.0;
        d.text(x + d.u(14.0), hy, "Process", desk::SMALL, false, l.dim);
        d.text_right(x_cpu, hy, "CPU", desk::SMALL, false, l.dim);
        d.text_right(x_mem, hy, "Memory", desk::SMALL, false, l.dim);
        if !narrow {
            d.text_right(x_thr, hy, "Threads", desk::SMALL, false, l.dim);
        }
        d.text_right(x_up, hy, "Up", desk::SMALL, false, l.dim);
        let biggest = v.rows.iter().map(|r| r.mem).max().unwrap_or(1).max(1);
        let mut hovered: Option<&Row> = None;
        for (k, row) in v.rows.iter().enumerate().take(live.rows) {
            let ry = top + HEAD_ROWS as f32 * ch + k as f32 * row_h;
            let q = Rect::new(x, ry, w, row_h);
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
                d.text(nx, cy, &pid, desk::SMALL, false, l.faint);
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
                bar(r, d, x_mem, row.mem as f64 / biggest as f64, l.accent);
            }
            d.text_right(x_cpu, cy, &said, desk::BODY, false, fg);
            if !row.gone {
                d.text_right(x_mem, cy, &bytes(row.mem), desk::BODY, false, fg);
            }
            if !narrow {
                d.text_right(x_thr, cy, &row.threads.to_string(), desk::BODY, false, if row.gone { l.faint } else { l.dim });
            }
            d.text_right(x_up, cy, &age(row.up), desk::BODY, false, if row.gone { l.faint } else { l.dim });
        }
        // The footer: the command line of the one under the pointer, else what this is.
        let fy = top + h - ch / 2.0;
        let foot = match hovered {
            Some(row) => row.cmd.clone(),
            None if v.rows.is_empty() => "None running now.".to_string(),
            None => {
                let more = if v.more > 0 { format!("{} more not shown  ·  ", v.more) } else { String::new() };
                let mem = if v.pss { "memory is each one's share (PSS)" } else { "memory is what each one touches (RSS)" };
                let when = if stopped { "stopped: Resume carries on" } else { "every second while it's on screen" };
                format!("{more}CPU is percent of one core ({} cores)  ·  {mem}  ·  {when}", v.cores)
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
        Proc { pid, ppid, name: name.into(), cmd: format!("/usr/bin/{name} --flag"), threads: 1, ticks: 0, start: 0, rss: mem, pss: None, nspid: pid }
    }

    #[test]
    fn named_processes_come_with_their_children_each_under_its_parent() {
        let procs: HashMap<u32, Proc> = [p(1, 0, "systemd", 10), p(10, 1, "crud-code", 600), p(11, 10, "claude", 100), p(12, 10, "claude", 120), p(13, 12, "bash", 5), p(20, 1, "firefox", 900)]
            .into_iter()
            .map(|x| (x.pid, x))
            .collect();
        let scope: HashSet<u32> = procs.keys().copied().collect();
        let spec = Spec { names: vec!["crud".into()], children: true, ..Spec::default() };
        let mut chosen = named(&procs, &spec, &scope);
        assert_eq!(chosen, HashSet::from([10]));
        chosen.extend(below(&procs, 10));
        assert_eq!(tree(&procs, &chosen), [(10, 0), (12, 1), (13, 2), (11, 1)], "biggest first under each parent");
        // By program, any case; by id; a sandbox's own ids.
        let spec = Spec { names: vec!["firefox".into()], ..Spec::default() };
        assert_eq!(named(&procs, &spec, &scope), HashSet::from([20]));
        let spec = Spec { pids: vec![11], ..Spec::default() };
        assert_eq!(named(&procs, &spec, &scope), HashSet::from([11]));
        let mut boxed = procs.clone();
        boxed.get_mut(&13).unwrap().nspid = 3;
        let spec = Spec { pids: vec![3], root: Some(10), ..Spec::default() };
        assert_eq!(named(&boxed, &spec, &below(&boxed, 10)), HashSet::from([13]));
        assert!(named(&procs, &Spec { names: vec!["firefox".into()], root: Some(10), ..Spec::default() }, &below(&procs, 10)).is_empty(), "a sandboxed tab sees only its own");
    }

    #[test]
    fn this_process_is_read_and_sampled_with_its_cpu_and_memory() {
        let me = std::process::id();
        let uid = crate::sandbox::uid();
        let p = read(me, uid, true).expect("this process");
        assert_eq!(p.pid, me);
        assert!(p.threads >= 1 && p.rss > 0);
        assert!(p.pss.is_some_and(|x| x > 0), "its own smaps_rollup is readable");
        assert!(!p.cmd.is_empty());
        // Two samples: this process, its CPU a rate between them.
        let spec = Spec { pids: vec![me], children: false, ..Spec::default() };
        let (mut b, mut v) = (Before::default(), View::default());
        sample(&spec, &mut b, &mut v, uid);
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(150) {
            std::hint::black_box((0..1000).sum::<u64>());
        }
        sample(&spec, &mut b, &mut v, uid);
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].pid, me);
        assert!(v.mem > 0 && v.history.len() == 1);
        assert!(v.title.starts_with("Process "));
    }

    #[test]
    fn claude_hears_the_figures_short() {
        let live = Live {
            view: Mutex::new(View {
                title: "crud".into(),
                rows: vec![
                    Row { pid: 5, shown_pid: 5, depth: 0, name: "crud-code".into(), cmd: String::new(), cpu: 1.5, mem: 626_000_000, threads: 14, up: 420.0, gone: false },
                    Row { pid: 6, shown_pid: 6, depth: 1, name: "claude".into(), cmd: String::new(), cpu: 0.0, mem: 106_000_000, threads: 1, up: 13.0, gone: false },
                ],
                more: 0,
                cpu: 1.5,
                mem: 732_000_000,
                history: VecDeque::new(),
                cores: 8,
                pss: true,
            }),
            spec: Spec::default(),
            before: Mutex::new(Before::default()),
            drawn: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            born: Instant::now(),
            wake: Arc::new(|| {}),
            rows: 2,
        };
        let said = live.reply();
        assert!(said.starts_with("Shown to the user, live"), "{said}");
        assert!(said.contains("2 processes, 732 MB of memory (PSS"), "{said}");
        assert!(said.contains("\ncrud-code 5: 626 MB, 1.5% CPU, 14 threads, up 7m"), "{said}");
        assert!(said.contains("\n  claude 6: 106 MB, 0% CPU, 1 thread, up 13s"), "{said}");
        assert_eq!(live.height(), HEAD_ROWS + 3 + FOOT_ROWS);
        assert_eq!((age(3.0 * 3600.0 + 720.0), age(2.0 * 86400.0 + 4.0 * 3600.0)), ("3h 12m".to_string(), "2d 4h".to_string()));
        assert_eq!((bytes(1_200_000_000), bytes(980_000)), ("1.2 GB".to_string(), "980 kB".to_string()));
    }
}
