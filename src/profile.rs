//! show_profile: a CPU profile as a flame graph (a click on a frame zooms in) and a list of the
//! hottest functions, in the conversation. perf.data is read with `perf script` (inside a work
//! tab's sandbox); folded stacks ("a;b;c 12") and `perf script`'s saved text as they are.
//! Claude hears the hottest functions, short, not thousands of lines.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::pics::Band;
use crate::render::{Renderer, rgba};

pub const TOOL: &str = "mcp__crud__show_profile";
/// Call-tree nodes kept at most (past them, time stays with the caller).
const MOST_NODES: usize = 400_000;
/// perf script given this long at most.
const MOST_TIME: Duration = Duration::from_secs(240);
/// The panel: a header, the graph's levels (or the list), a footer.
const HEAD_ROWS: usize = 2;
const BODY_ROWS: usize = 16;
const FOOT_ROWS: usize = 1;
pub const ROWS: usize = HEAD_ROWS + BODY_ROWS + FOOT_ROWS;
/// Functions Claude hears about, by own time and with what they call.
const TOLD: usize = 10;
const TOLD_TOTAL: usize = 8;
/// Frames that stand for a thread (the stack's first): `[thread]` as their module.
const THREAD: &str = "[thread]";

/// A call-tree node: a function as called from its parent's.
#[derive(Debug)]
pub struct Node {
    pub name: u32,
    pub dso: u32,
    pub parent: u32,
    /// Its weight with what it calls, and in itself.
    pub total: u64,
    pub own: u64,
    /// Biggest first.
    pub kids: Vec<u32>,
}

/// A function, all its calls together.
#[derive(Clone, Debug)]
pub struct Func {
    pub name: u32,
    pub dso: u32,
    pub own: u64,
    /// Samples it was anywhere in (counted once each).
    pub total: u64,
    /// Its biggest node (where a click in the list shows it).
    pub best: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tab {
    Flame,
    Top,
}

/// What the panel shows: the graph or the list; the graph from which node.
#[derive(Debug)]
pub struct State {
    pub tab: Tab,
    pub zoom: u32,
}

#[derive(Debug)]
pub struct Profile {
    pub path: String,
    pub names: Vec<String>,
    /// Modules (programs and libraries), as file names.
    pub dsos: Vec<String>,
    /// [0]: all of it.
    pub nodes: Vec<Node>,
    pub samples: u64,
    /// Most own time first.
    pub funcs: Vec<Func>,
    /// The program's own module (the busiest that isn't a library).
    pub main_dso: Option<u32>,
    pub threads: usize,
    /// Something to say (cut short, perf's complaint).
    pub note: Option<String>,
    pub state: Mutex<State>,
}

// ------------------------------------------------------------------------------ building ---

#[derive(Default)]
struct Builder {
    names: Vec<String>,
    name_ids: HashMap<String, u32>,
    dsos: Vec<String>,
    dso_ids: HashMap<String, u32>,
    nodes: Vec<Node>,
    index: HashMap<(u32, u32, u32), u32>,
    inclusive: HashMap<(u32, u32), u64>,
    samples: u64,
    cut: bool,
}

fn intern(v: &mut Vec<String>, ids: &mut HashMap<String, u32>, s: &str) -> u32 {
    if let Some(&k) = ids.get(s) {
        return k;
    }
    let k = v.len() as u32;
    v.push(s.to_string());
    ids.insert(s.to_string(), k);
    k
}

impl Builder {
    fn new() -> Builder {
        let mut b = Builder::default();
        let (all, none) = (intern(&mut b.names, &mut b.name_ids, "all"), intern(&mut b.dsos, &mut b.dso_ids, ""));
        b.nodes.push(Node { name: all, dso: none, parent: 0, total: 0, own: 0, kids: Vec::new() });
        b
    }

    /// One sample: its stack from the outermost frame in, (function, module); its weight.
    fn add(&mut self, stack: &[(String, String)], weight: u64) {
        self.samples += 1;
        self.nodes[0].total += weight;
        let mut at = 0u32;
        let mut seen: Vec<(u32, u32)> = Vec::new();
        for (name, dso) in stack {
            let (n, d) = (intern(&mut self.names, &mut self.name_ids, name), intern(&mut self.dsos, &mut self.dso_ids, dso));
            let next = match self.index.get(&(at, n, d)) {
                Some(&k) => k,
                None if self.nodes.len() < MOST_NODES => {
                    let k = self.nodes.len() as u32;
                    self.nodes.push(Node { name: n, dso: d, parent: at, total: 0, own: 0, kids: Vec::new() });
                    self.nodes[at as usize].kids.push(k);
                    self.index.insert((at, n, d), k);
                    k
                }
                None => {
                    self.cut = true;
                    break;
                }
            };
            self.nodes[next as usize].total += weight;
            at = next;
            if !seen.contains(&(n, d)) {
                seen.push((n, d));
                *self.inclusive.entry((n, d)).or_default() += weight;
            }
        }
        self.nodes[at as usize].own += weight;
    }

    fn finish(mut self, path: String, note: Option<String>) -> Profile {
        let totals: Vec<u64> = self.nodes.iter().map(|n| n.total).collect();
        for n in &mut self.nodes {
            n.kids.sort_by_key(|&k| std::cmp::Reverse(totals[k as usize]));
        }
        let thread = self.dso_ids.get(THREAD).copied();
        let mut funcs: HashMap<(u32, u32), Func> = HashMap::new();
        for (k, n) in self.nodes.iter().enumerate().skip(1) {
            if Some(n.dso) == thread {
                continue;
            }
            let f = funcs.entry((n.name, n.dso)).or_insert(Func { name: n.name, dso: n.dso, own: 0, total: 0, best: k as u32 });
            f.own += n.own;
            if n.total > totals[f.best as usize] {
                f.best = k as u32;
            }
        }
        for (key, f) in &mut funcs {
            f.total = self.inclusive.get(key).copied().unwrap_or(0);
        }
        let mut funcs: Vec<Func> = funcs.into_values().collect();
        funcs.sort_by(|a, b| b.own.cmp(&a.own).then(b.total.cmp(&a.total)).then(a.name.cmp(&b.name)));
        // The program's own module: the one with the most own time that isn't a library.
        let mut by_dso: HashMap<u32, u64> = HashMap::new();
        for f in &funcs {
            *by_dso.entry(f.dso).or_default() += f.own;
        }
        let main_dso = by_dso
            .iter()
            .filter(|(d, _)| {
                let s = &self.dsos[**d as usize];
                !s.is_empty() && !s.starts_with('[') && !s.contains(".so")
            })
            .max_by_key(|(_, w)| **w)
            .map(|(d, _)| *d);
        let threads = self.nodes[0].kids.iter().filter(|&&k| Some(self.nodes[k as usize].dso) == thread).count();
        let note = note.or_else(|| self.cut.then(|| format!("Its call tree was cut at {MOST_NODES} frames.")));
        Profile { path, names: self.names, dsos: self.dsos, nodes: self.nodes, samples: self.samples, funcs, main_dso, threads, note, state: Mutex::new(State { tab: Tab::Flame, zoom: 0 }) }
    }
}

/// "/usr/lib/libc.so.6" → "libc.so.6".
fn short(dso: &str) -> &str {
    dso.rsplit('/').next().unwrap_or(dso)
}

/// A frame from `perf script`: "7260ea3d5cd3 [unknown] (/usr/lib/ld-linux-x86-64.so.2)".
fn frame(t: &str) -> Option<(String, String)> {
    let (_ip, rest) = t.trim().split_once(' ')?;
    let rest = rest.trim();
    let (sym, dso) = match rest.rfind(" (") {
        Some(i) if rest.ends_with(')') => (rest[..i].trim(), short(&rest[i + 2..rest.len() - 1])),
        _ => (rest, ""),
    };
    let name = match (sym, dso) {
        ("" | "[unknown]", "") => "[unknown]".to_string(),
        ("" | "[unknown]", d) if d.starts_with('[') => d.to_string(),
        ("" | "[unknown]", d) => format!("[{d}]"),
        (s, _) => s.to_string(),
    };
    Some((name, dso.to_string()))
}

/// A sample's first line from `perf script -F comm,tid,period,ip,sym,dso`: its thread's name and
/// its weight, and with no call chain recorded, its one frame. "comm tid period" — the name can
/// have spaces (and end in digits), so the fields are found from the far end: a flat sample's
/// frame starts with its address (long hex) after the two numbers.
/// A frame: (function, module).
type Frame = (String, String);

fn header(line: &str) -> Option<(String, u64, Option<Frame>)> {
    let toks: Vec<&str> = line.split_whitespace().collect();
    let dec = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let hex = |s: &str| s.len() >= 6 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if toks.len() >= 3 && dec(toks[toks.len() - 1]) && dec(toks[toks.len() - 2]) {
        let period = toks[toks.len() - 1].parse().ok()?;
        return Some((toks[..toks.len() - 2].join(" "), period, None));
    }
    let k = (1..toks.len().saturating_sub(2)).find(|&k| dec(toks[k]) && dec(toks[k + 1]) && hex(toks[k + 2]))?;
    let period = toks[k + 1].parse().ok()?;
    let rest = toks[k + 2..].join(" ");
    Some((toks[..k].join(" "), period, frame(&rest)))
}

/// A log of samples, line by line, into `b`: `perf script`'s, or folded stacks.
fn read_lines(lines: impl Iterator<Item = String>, b: &mut Builder, deadline: Instant) -> bool {
    let mut cur: Option<(String, u64)> = None;
    let mut frames: Vec<(String, String)> = Vec::new();
    let mut folded: Option<bool> = None;
    let finish = |cur: &mut Option<(String, u64)>, frames: &mut Vec<(String, String)>, b: &mut Builder| {
        if let Some((comm, period)) = cur.take() {
            let mut stack = vec![(comm, THREAD.to_string())];
            // Outermost first; runs of one library's unnamed frames as one.
            for f in frames.drain(..).rev() {
                if f.0.starts_with('[') && stack.last() == Some(&f) {
                    continue;
                }
                stack.push(f);
            }
            b.add(&stack, period.max(1));
        }
    };
    for (k, line) in lines.enumerate() {
        if k % 4096 == 0 && Instant::now() > deadline {
            finish(&mut cur, &mut frames, b);
            return true;
        }
        if line.trim().is_empty() {
            finish(&mut cur, &mut frames, b);
            continue;
        }
        let is_folded = *folded.get_or_insert_with(|| !line.starts_with(char::is_whitespace) && line.contains(';') && line.rsplit_once(' ').is_some_and(|(_, n)| n.parse::<u64>().is_ok()));
        if is_folded {
            if let Some((stack, n)) = line.rsplit_once(' ')
                && let Ok(n) = n.trim().parse::<u64>()
            {
                let frames: Vec<(String, String)> = stack.split(';').filter(|f| !f.is_empty()).map(|f| (f.to_string(), String::new())).collect();
                b.add(&frames, n);
            }
            continue;
        }
        if line.starts_with('\t') {
            if let Some(f) = frame(&line) {
                frames.push(f);
            }
            continue;
        }
        finish(&mut cur, &mut frames, b);
        if let Some((comm, period, flat)) = header(&line) {
            cur = Some((comm, period));
            frames.extend(flat);
        }
    }
    finish(&mut cur, &mut frames, b);
    false
}

/// The profile at `path`, read inside the tab's sandbox (bwrap's arguments) if it has one: a
/// shell there runs `perf script` on perf.data, or hands over the text.
pub fn load(path: &Path, sandbox: Option<&[String]>) -> Result<Profile, String> {
    let script = r#"[ -r "$1" ] || { echo "Not found: $1." >&2; exit 2; }
if [ "$(head -c 8 -- "$1")" = PERFILE2 ]; then
  command -v perf >/dev/null || { echo "perf isn't installed." >&2; exit 2; }
  exec perf script --force --no-inline -F comm,tid,period,ip,sym,dso -i "$1"
fi
exec cat -- "$1""#;
    let mut cmd = match sandbox {
        Some(args) => {
            let mut c = std::process::Command::new("bwrap");
            c.args(args).args(["--unshare-net", "--", "sh", "-c", script, "sh"]);
            c
        }
        None => {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", script, "sh"]);
            c
        }
    };
    cmd.arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't read it: {e}."))?;
    // What perf says on the side, kept (the last of it), so it can't fill its pipe and stall.
    let err = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = e.read_to_end(&mut v);
            let s = String::from_utf8_lossy(&v).into_owned();
            s.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
        })
    });
    let mut b = Builder::new();
    let mut cut = false;
    if let Some(out) = child.stdout.take() {
        let mut r = BufReader::with_capacity(1 << 16, out);
        let lines = std::iter::from_fn(move || {
            let mut buf = Vec::new();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(String::from_utf8_lossy(buf.strip_suffix(b"\n").unwrap_or(&buf)).into_owned()),
            }
        });
        cut = read_lines(lines, &mut b, Instant::now() + MOST_TIME);
    }
    if cut {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let said = err.and_then(|h| h.join().ok()).unwrap_or_default();
    if b.samples == 0 {
        return Err(if said.is_empty() || status.success() { format!("No samples in {}.", path.display()) } else { said });
    }
    let note = cut.then(|| format!("perf script took over {} s: what it gave until then.", MOST_TIME.as_secs()));
    Ok(b.finish(crate::config::tilde(path), note))
}

impl Profile {
    fn pct(&self, w: u64) -> f64 {
        w as f64 * 100.0 / self.nodes[0].total.max(1) as f64
    }
    fn name(&self, n: u32) -> &str {
        &self.names[n as usize]
    }
    fn dso(&self, d: u32) -> &str {
        &self.dsos[d as usize]
    }

    /// What Claude hears: the hottest functions by own time, then with what they call.
    pub fn reply(&self) -> String {
        let mut s = format!(
            "Shown to the user: the profile in {}, as a flame graph and a list of the hottest functions: {} sample{}{}.",
            self.path,
            self.samples,
            if self.samples == 1 { "" } else { "s" },
            if self.threads > 1 { format!(" in {} threads", self.threads) } else { String::new() }
        );
        if let Some(n) = &self.note {
            s.push(' ');
            s.push_str(n);
        }
        let line = |f: &Func, w: u64| {
            let d = self.dso(f.dso);
            format!("{:.1}% {}{}", self.pct(w), self.name(f.name), if d.is_empty() { String::new() } else { format!(" ({d})") })
        };
        s.push_str("\nHottest by own time (in the function itself):");
        for (k, f) in self.funcs.iter().filter(|f| f.own > 0).take(TOLD).enumerate() {
            s.push_str(&format!("\n{}. {}", k + 1, line(f, f.own)));
        }
        // With what they call: past the frames everything's under (_start, a thread's start, the
        // runtime's wrappers) and the unnamed.
        let mut by_total: Vec<&Func> = self.funcs.iter().filter(|f| self.pct(f.total) < 95.0 && !trunk(self.name(f.name))).collect();
        by_total.sort_by_key(|f| std::cmp::Reverse(f.total));
        if !by_total.is_empty() {
            s.push_str("\nMost time with what they call:");
            for (k, f) in by_total.iter().take(TOLD_TOTAL).enumerate() {
                s.push_str(&format!("\n{}. {}", k + 1, line(f, f.total)));
            }
        }
        s.push_str("\nThe user sees the graph and the list, so there's no need to repeat these.");
        s
    }

    /// Node `k`'s ancestors and itself, from the top.
    fn path_to(&self, k: u32) -> Vec<u32> {
        let mut out = vec![k];
        let mut at = k;
        while at != 0 {
            at = self.nodes[at as usize].parent;
            out.push(at);
        }
        out.reverse();
        out
    }

    /// A frame's colour: the program's own warm (red to orange), libraries amber and muted, the
    /// kernel blue, threads and the unnamed grey; each name its own shade.
    fn colour(&self, k: u32, light: bool) -> u32 {
        let n = &self.nodes[k as usize];
        let (name, dso) = (self.name(n.name), self.dso(n.dso));
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in name.bytes() {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        let v = (h >> 11) as f64 / (1u64 << 53) as f64;
        let l = if light { 0.72 + v * 0.08 } else { 0.40 + v * 0.10 };
        let (hue, sat) = if k == 0 || dso == THREAD || name.starts_with('[') {
            (0.6, 0.06)
        } else if dso.starts_with("[kernel") || name.ends_with("_[k]") {
            (0.58 + v * 0.04, 0.45)
        } else if Some(n.dso) == self.main_dso || dso.is_empty() {
            (0.0 + v * 0.10, 0.55 + v * 0.2)
        } else {
            (0.10 + v * 0.04, 0.30 + v * 0.1)
        };
        crate::theme::from_hsl(hue, sat, l)
    }
}

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_profile",
        "description": "Show the user a CPU profile in Crud-Code, the app this conversation runs in: a flame graph (they can click a frame to zoom in) and a list of the hottest functions, in the conversation. Use it whenever you've profiled something with perf (or have folded stacks from another profiler), instead of reading perf report's or perf script's output yourself. Give the perf.data file (Crud-Code runs perf script on it), a file of folded stacks (\"main;parse;lex 42\" lines), or perf script's saved output. Record with call stacks: perf record -g (or --call-graph dwarf for programs built without frame pointers, as Rust's are by default); where perf refuses (perf_event_paranoid 2), perf record -e cycles:u -g --user-callchains. You get back the hottest functions, short; the user sees the rest, so don't repeat them.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The profile: perf.data, folded stacks or perf script's output (absolute or ~/…)."}
            },
            "required": ["path"]
        }
    })
}

/// The call's work, off the window's thread: what Claude hears, whether it's an error, the profile.
pub fn run(input: &Value, sandbox: Option<&[String]>) -> (String, bool, Option<Profile>) {
    let Some(path) = input.get("path").and_then(Value::as_str).and_then(crate::browse::on_disk) else {
        return ("`path` must be an absolute path (or ~/…).".into(), true, None);
    };
    match load(&path, sandbox) {
        Ok(p) => (p.reply(), false, Some(p)),
        Err(e) => (e, true, None),
    }
}

// ------------------------------------------------------------------------------ drawing ---

/// A click: the graph or the list; zoomed to a node; a function in the list (its biggest node).
pub fn act(p: &Profile, a: crate::panel::Act) {
    let Ok(mut st) = p.state.lock() else { return };
    match a {
        crate::panel::Act::Tab(0) => st.tab = Tab::Flame,
        crate::panel::Act::Tab(_) => st.tab = Tab::Top,
        crate::panel::Act::Zoom(k) if (k as usize) < p.nodes.len() => {
            st.tab = Tab::Flame;
            st.zoom = k;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw(r: &mut Renderer, d: &mut Desk, band: &Band, p: &Profile, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<crate::panel::Hit>) {
    use crate::panel::{Act, Hit};
    let (cw, ch) = cell;
    let l = d.look;
    let (tab, zoom) = p.state.lock().map(|s| (s.tab, s.zoom)).unwrap_or((Tab::Flame, 0));
    let (x, top, w) = (at.0 + band.col as f32 * cw, at.1 + band.row as f32 * ch, band.cols as f32 * cw);
    let h = band.rows as f32 * ch;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 1.0, at.1 + y0 as f32 * ch, w + 2.0, (y1 - y0) as f32 * ch);
        r.clip(Some([clip.x, clip.y, clip.r(), clip.b()]));
        d.clip(Some(clip));
        let under = |q: &Rect| q.contains(mouse.0, mouse.1) && clip.contains(mouse.0, mouse.1);
        let mut hit = |q: Rect, act: Act| {
            let q = q.and(&clip);
            if q.w > 0.0 && q.h > 0.0 {
                hits.push(Hit { r: q, block: band.block, act });
            }
        };
        // The header: the file and its samples, where the graph is zoomed to, the two views.
        let pad = (ch * 0.2).round();
        let head = Rect::new(x, top + pad, w, HEAD_ROWS as f32 * ch - 2.0 * pad);
        r.rounded(head.x, head.y, head.r(), head.b(), d.u(8.0), rgba(l.card, 1.0));
        let cy = head.cy();
        let mut right = head.r() - d.u(6.0);
        for (k, label) in [(1u8, "Top functions"), (0u8, "Flame graph")] {
            let on = (k == 0) == (tab == Tab::Flame);
            let bw = d.width(label, desk::BODY, true) + d.u(20.0);
            let q = Rect::new(right - bw, head.y + d.u(5.0), bw, head.h - d.u(10.0));
            d.button(q, label, if on { desk::Btn::Suggested } else { desk::Btn::Flat }, under(&q));
            hit(q, Act::Tab(k));
            right = q.x - d.u(4.0);
        }
        let mut cx = head.x + d.u(14.0);
        let file = p.path.rsplit('/').next().unwrap_or(&p.path).to_string();
        cx += d.text(cx, cy, &file, desk::BODY, true, l.fg);
        let what = format!("  ·  {} samples{}", p.samples, if p.threads > 1 { format!(" in {} threads", p.threads) } else { String::new() });
        if cx + d.width(&what, desk::SMALL, false) < right - d.u(20.0) {
            cx += d.text(cx, cy, &what, desk::SMALL, false, l.dim);
        }
        // Zoomed: the way down to it, each step a click back up.
        if tab == Tab::Flame && zoom != 0 {
            cx += d.u(18.0);
            let mut steps = p.path_to(zoom);
            let sep = "  ›  ";
            let sw = d.width(sep, desk::SMALL, false);
            let room = right - d.u(16.0) - cx;
            let wid = |d: &mut Desk, k: u32| d.width(&crumb(p, k), desk::SMALL, false) + sw;
            let mut cut = false;
            while steps.len() > 2 && steps.iter().map(|&k| wid(d, k)).sum::<f32>() + if cut { sw * 2.0 } else { 0.0 } > room {
                steps.remove(1);
                cut = true;
            }
            for (i, &k) in steps.iter().enumerate() {
                if i == 1 && cut {
                    cx += d.text(cx, cy, "…", desk::SMALL, false, l.faint) + d.width(sep, desk::SMALL, false) - sw;
                    cx += d.text(cx, cy, sep, desk::SMALL, false, l.faint);
                }
                let label = d.fit(&crumb(p, k), desk::SMALL, false, (right - cx - d.u(20.0)).max(d.u(20.0)));
                let tw = d.width(&label, desk::SMALL, false);
                let q = Rect::new(cx - d.u(3.0), head.y + d.u(6.0), tw + d.u(6.0), head.h - d.u(12.0));
                let last = i + 1 == steps.len();
                if !last && under(&q) {
                    d.fill(q, d.u(4.0), l.hover);
                }
                d.text(cx, cy, &label, desk::SMALL, last, if last { l.fg } else { l.accent });
                if !last {
                    hit(q, Act::Zoom(k));
                }
                cx += tw;
                if !last {
                    cx += d.text(cx, cy, sep, desk::SMALL, false, l.faint);
                }
            }
        }

        let body = Rect::new(x, top + HEAD_ROWS as f32 * ch, w, BODY_ROWS as f32 * ch);
        let mut hovered: Option<String> = None;
        match tab {
            Tab::Flame => {
                // An icicle from the zoomed node down: a row a level, each frame as wide as its time.
                let mut todo: Vec<(u32, f32, f32, usize)> = vec![(zoom, body.x, body.w, 0)];
                let gap = d.u(1.0).max(1.0);
                while let Some((k, fx, fw, depth)) = todo.pop() {
                    if depth >= BODY_ROWS || fw < 0.75 {
                        continue;
                    }
                    let n = &p.nodes[k as usize];
                    let q = Rect::new(fx, body.y + depth as f32 * ch, (fw - gap).max(0.75), ch - gap);
                    let hot = under(&q);
                    let mut c = p.colour(k, l.light);
                    if hot {
                        c = desk::mix(c, if l.light { 0x000000 } else { 0xffffff }, 0.18);
                        let dso = p.dso(n.dso);
                        let dso = if dso.is_empty() || dso == THREAD { String::new() } else { format!("  —  {dso}") };
                        hovered = Some(format!("{}{dso}  ·  {:.1}% with what it calls  ·  {:.1}% in itself", crumb(p, k), p.pct(n.total), p.pct(n.own)));
                    }
                    r.rounded(q.x, q.y, q.r(), q.b(), d.u(2.0).min(q.w / 2.0), rgba(c, 1.0));
                    if q.w > d.u(26.0) {
                        let label = d.fit(&crumb(p, k), desk::SMALL, false, q.w - d.u(8.0));
                        let tc = if crate::theme::is_light(c) { 0x16181d } else { 0xf4f4f4 };
                        d.text(q.x + d.u(4.0), q.cy(), &label, desk::SMALL, false, tc);
                    }
                    if q.w >= 2.0 && k != zoom {
                        hit(q, Act::Zoom(k));
                    }
                    let mut kx = fx;
                    for &kid in &n.kids {
                        let kw = fw * p.nodes[kid as usize].total as f32 / n.total.max(1) as f32;
                        todo.push((kid, kx, kw, depth + 1));
                        kx += kw;
                    }
                }
            }
            Tab::Top => {
                // Own time (a bar), with what it calls, the function, its module.
                // (A bar, its figure set right after it; then the other figure.)
                let x_own = body.x + d.u(14.0);
                let x_own_r = x_own + d.u(60.0) + d.u(56.0);
                let x_tot = x_own_r + d.u(76.0);
                let x_fn = x_tot + d.u(24.0);
                let x_mod = body.r() - d.u(14.0);
                let hy = body.y + ch / 2.0;
                d.text(x_own, hy, "In itself", desk::SMALL, false, l.dim);
                d.text_right(x_tot, hy, "With calls", desk::SMALL, false, l.dim);
                d.text(x_fn, hy, "Function", desk::SMALL, false, l.dim);
                d.text_right(x_mod, hy, "Module", desk::SMALL, false, l.dim);
                let most = p.funcs.first().map_or(1, |f| f.own.max(1));
                for (i, f) in p.funcs.iter().take(BODY_ROWS - 1).enumerate() {
                    let q = Rect::new(body.x, body.y + (i + 1) as f32 * ch, body.w, ch);
                    let cy = q.cy();
                    let name = p.name(f.name);
                    if under(&q) {
                        r.rounded(q.x, q.y, q.r(), q.b(), d.u(5.0), rgba(l.hover, 1.0));
                        hovered = Some(format!("{name}  ·  click to see it in the flame graph"));
                    }
                    let bw = d.u(60.0);
                    let bh = d.u(4.0);
                    r.rounded(x_own, cy - bh / 2.0, x_own + bw, cy + bh / 2.0, bh / 2.0, rgba(l.sep, 1.0));
                    let fw = (bw * f.own as f32 / most as f32).max(if f.own > 0 { bh } else { 0.0 });
                    r.rounded(x_own, cy - bh / 2.0, x_own + fw, cy + bh / 2.0, bh / 2.0, rgba(p.colour(f.best, l.light), 1.0));
                    d.text_right(x_own_r, cy, &format!("{:.1}%", p.pct(f.own)), desk::BODY, false, l.fg);
                    d.text_right(x_tot, cy, &format!("{:.1}%", p.pct(f.total)), desk::BODY, false, l.dim);
                    let module = p.dso(f.dso).to_string();
                    let mw = d.width(&module, desk::SMALL, false).min(d.u(200.0));
                    let module = d.fit(&module, desk::SMALL, false, mw);
                    d.text_right(x_mod, cy, &module, desk::SMALL, false, l.faint);
                    let fitted = d.fit(name, desk::BODY, false, (x_mod - mw - d.u(16.0) - x_fn).max(d.u(40.0)));
                    d.text(x_fn, cy, &fitted, desk::BODY, false, l.fg);
                    hit(q, Act::Zoom(f.best));
                }
            }
        }
        // The footer: what's under the pointer, else what to do, and anything to say.
        let fy = top + h - ch / 2.0;
        let foot = hovered.clone().unwrap_or_else(|| {
            let hint = match tab {
                Tab::Flame if zoom != 0 => "Click a frame to zoom in; a step in the path above zooms back out.",
                Tab::Flame => "Click a frame to zoom in. Its own program's frames are red to orange, libraries amber, the kernel blue.",
                Tab::Top => "Click a function to see where it's called in the flame graph.",
            };
            match &p.note {
                Some(n) => format!("{n}  ·  {hint}"),
                None => hint.to_string(),
            }
        });
        let foot = d.fit(&foot, desk::SMALL, false, w - d.u(28.0));
        d.text(x + d.u(14.0), fy, &foot, desk::SMALL, false, if hovered.is_some() { l.dim } else { l.faint });
        r.clip(None);
        d.clip(None);
    }
}

/// A frame every stack passes through on its way in: a program's or thread's start, the
/// runtime's wrappers around them, an unnamed one.
fn trunk(name: &str) -> bool {
    const EXACT: &[&str] = &["_start", "main", "__libc_start_main", "__libc_start_call_main", "start_thread", "clone", "clone3", "__clone", "__clone3", "thread_start", "_dl_start", "_dl_start_user"];
    const STARTS: &[&str] =
        &["std::rt::", "std::sys::", "std::thread::", "std::panicking::", "std::panic::", "core::ops::function::", "<alloc::boxed::Box<F", "__rust_try", "__rust_begin_short_backtrace", "["];
    EXACT.contains(&name) || STARTS.iter().any(|s| name.starts_with(s))
}

/// A node's name as shown ("all" for the whole).
fn crumb(p: &Profile, k: u32) -> String {
    if k == 0 { format!("all ({} samples)", p.samples) } else { p.name(p.nodes[k as usize].name).to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "crud-code 1023915     500000
\t    5d10ad809450 crud_code::draw (/home/u/crud/target/debug/crud-code)
\t    5d10ad809460 crud_code::main (/home/u/crud/target/debug/crud-code)
\t    7260e9fa38b8 __libc_start_main (/usr/lib/libc.so.6)

crud-code 1023915     300000
\t    7260ea0194e0 [unknown] (/usr/lib/libc.so.6)
\t    7260ea0194f0 [unknown] (/usr/lib/libc.so.6)
\t    5d10ad809470 crud_code::layout (/home/u/crud/target/debug/crud-code)
\t    5d10ad809460 crud_code::main (/home/u/crud/target/debug/crud-code)
\t    7260e9fa38b8 __libc_start_main (/usr/lib/libc.so.6)

Web Content 2 1023916     200000
\t    5d10ad809450 crud_code::draw (/home/u/crud/target/debug/crud-code)
\t    5d10ad809480 crud_code::worker (/home/u/crud/target/debug/crud-code)

";

    fn build(text: &str) -> Profile {
        let mut b = Builder::new();
        read_lines(text.lines().map(str::to_string), &mut b, Instant::now() + Duration::from_secs(60));
        b.finish("~/perf.data".into(), None)
    }

    #[test]
    fn perf_script_samples_make_a_call_tree_and_a_list_by_own_time() {
        let p = build(SCRIPT);
        assert_eq!((p.samples, p.nodes[0].total, p.threads), (3, 1_000_000, 2));
        // all → crud-code (thread) → __libc_start_main → main → draw / layout → [libc.so.6] (one).
        let names = |k: u32| p.nodes[k as usize].kids.iter().map(|&c| p.name(p.nodes[c as usize].name).to_string()).collect::<Vec<_>>();
        assert_eq!(names(0), ["crud-code", "Web Content 2"], "threads first, biggest first; a name with spaces and digits");
        let main = p.funcs.iter().find(|f| p.name(f.name) == "crud_code::main").unwrap();
        assert_eq!((main.own, main.total), (0, 800_000));
        assert_eq!(names(main.best), ["crud_code::draw", "crud_code::layout"]);
        let unnamed = p.funcs.iter().find(|f| p.name(f.name) == "[libc.so.6]").unwrap();
        assert_eq!(unnamed.own, 300_000, "a run of one library's unnamed frames is one");
        let draw = &p.funcs[0];
        assert_eq!((p.name(draw.name), draw.own), ("crud_code::draw", 700_000), "both threads' draw together, most own time first");
        assert_eq!(p.dso(p.main_dso.unwrap()), "crud-code");
        let said = p.reply();
        assert!(said.starts_with("Shown to the user: the profile in ~/perf.data, as a flame graph and a list of the hottest functions: 3 samples in 2 threads."), "{said}");
        assert!(said.contains("\n1. 70.0% crud_code::draw (crud-code)\n2. 30.0% [libc.so.6] (libc.so.6)"), "{said}");
        assert!(said.contains("Most time with what they call:\n1. 80.0% crud_code::main (crud-code)"), "{said}");
    }

    #[test]
    fn flat_samples_and_folded_stacks_are_read_too() {
        let flat = "       crud-code 1023980     500500      7af24e2a4cd3 [unknown] (/usr/lib/ld-linux-x86-64.so.2)\n       crud-code 1023980     452560      7af24e244004 load_cursor (/usr/lib/libwayland-cursor.so.0)\n";
        let p = build(flat);
        assert_eq!(p.samples, 2);
        assert_eq!(frame("\t 7af2 [unknown] ([unknown])").unwrap().0, "[unknown]", "not [[unknown]]");
        assert_eq!(p.name(p.funcs[0].name), "[ld-linux-x86-64.so.2]");
        assert_eq!(p.name(p.funcs[1].name), "load_cursor");
        let folded = build("main;parse;lex 30\nmain;parse 10\nmain;emit 60\n");
        assert_eq!((folded.samples, folded.nodes[0].total), (3, 100));
        assert_eq!(folded.name(folded.funcs[0].name), "emit");
        let parse = folded.funcs.iter().find(|f| folded.name(f.name) == "parse").unwrap();
        assert_eq!((parse.own, parse.total), (10, 40));
        // A click on a function in the list: the graph, zoomed to it.
        act(&folded, crate::panel::Act::Tab(1));
        assert_eq!(folded.state.lock().unwrap().tab, Tab::Top);
        act(&folded, crate::panel::Act::Zoom(parse.best));
        let st = folded.state.lock().unwrap();
        assert_eq!((st.tab, st.zoom), (Tab::Flame, parse.best));
        assert_eq!(folded.path_to(parse.best).len(), 3, "all, main, parse");
    }

    #[test]
    fn a_real_perf_data_is_read_with_perf_script() {
        if crate::sandbox::which("perf").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("crud-perf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("perf.data");
        let ok = std::process::Command::new("perf")
            .args(["record", "-q", "-e", "cycles:u", "-g", "--user-callchains", "-o"])
            .arg(&data)
            .args(["--", "sh", "-c", "i=0; while [ $i -lt 20000 ]; do i=$((i+1)); done"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            let p = load(&data, None).expect("read");
            assert!(p.samples > 0);
            assert!(p.funcs.iter().any(|f| p.dso(f.dso).starts_with("dash") || p.dso(f.dso).starts_with("bash") || p.dso(f.dso).contains("sh")), "the shell's own frames");
        }
        assert!(load(&dir.join("nothing.data"), None).unwrap_err().starts_with("Not found"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_work_tab_reads_it_inside_its_sandbox() {
        if crate::sandbox::which("bwrap").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("crud-perf-box-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folded = dir.join("stacks.folded");
        std::fs::write(&folded, "main;work 3\nmain;idle 1\n").unwrap();
        // The folder isn't in the sandbox: it's not found there, though it's on disk.
        let without: Vec<String> = ["--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--proc", "/proc", "--dev", "/dev"]
            .map(String::from)
            .to_vec();
        let err = load(&folded, Some(&without)).unwrap_err();
        assert!(err.starts_with("Not found"), "{err}");
        let mut with = without.clone();
        with.extend(["--ro-bind".into(), dir.display().to_string(), dir.display().to_string()]);
        let p = load(&folded, Some(&with)).expect("read in the sandbox");
        assert_eq!((p.samples, p.name(p.funcs[0].name)), (2, "work"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
