//! show_sanitizer: a sanitizer's or Valgrind's log, its reports gathered. A problem reported again
//! and again is one, with a count; each keeps its stacks, its own code's frames told from the
//! runtime's and the system's. AddressSanitizer, LeakSanitizer, ThreadSanitizer, MemorySanitizer,
//! UndefinedBehaviorSanitizer, and Valgrind's Memcheck (and Helgrind's races).

use std::io::Read;
use std::path::Path;

use serde_json::Value;

pub const TOOL: &str = "mcp__crud__show_sanitizer";
/// A log's bytes read at most.
const MOST_BYTES: u64 = 64 << 20;
/// Problems kept at most, and a stack's frames.
const MOST_ISSUES: usize = 300;
const MOST_FRAMES: usize = 48;
/// Problems Claude hears about at most.
const MOST_TOLD: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Asan,
    Lsan,
    Tsan,
    Msan,
    Ubsan,
    Memcheck,
    Helgrind,
}

impl Tool {
    pub fn short(self) -> &'static str {
        match self {
            Tool::Asan => "ASan",
            Tool::Lsan => "LSan",
            Tool::Tsan => "TSan",
            Tool::Msan => "MSan",
            Tool::Ubsan => "UBSan",
            Tool::Memcheck => "Memcheck",
            Tool::Helgrind => "Helgrind",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub func: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// The library or program it's in, when there's no file.
    pub module: Option<String>,
    /// In the program's own code (not the sanitizer's runtime, the C library, the system's).
    pub own: bool,
}

impl Frame {
    /// "file:line:col", as far as it's known.
    pub fn place(&self) -> Option<String> {
        let f = self.file.as_ref()?;
        Some(match (self.line, self.col) {
            (Some(l), Some(c)) => format!("{f}:{l}:{c}"),
            (Some(l), None) => format!("{f}:{l}"),
            _ => f.clone(),
        })
    }
    /// "func (file:line)", for Claude.
    fn said(&self) -> String {
        let func = if self.func.is_empty() { "?" } else { &self.func };
        match self.place().or_else(|| self.module.clone()) {
            Some(p) => format!("{func} ({p})"),
            None => func.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    /// What the sanitizer said over it ("freed by thread T0 here"); empty for the first, often.
    pub title: String,
    pub frames: Vec<Frame>,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub tool: Tool,
    /// What it is: "heap-use-after-free", "Direct leak", "signed integer overflow", "Invalid read".
    pub kind: String,
    /// More of it: "READ of size 4 by thread T0", UBSan's message, "16 bytes in 1 object".
    pub detail: String,
    pub count: usize,
    /// Leaks: their bytes, all reports together.
    pub bytes: u64,
    /// The first report's stacks.
    pub stacks: Vec<Stack>,
    /// Where UBSan said it happened (line and column).
    pub loc: Option<Frame>,
    /// With none of its frames in the program's own code (a Rust leak in Vec's generic code): the
    /// program's function its frames name (`crud_code::chrome::Chrome::controls`), no place.
    pub caller: Option<Frame>,
}

impl Issue {
    fn new(tool: Tool, kind: impl Into<String>) -> Issue {
        Issue { tool, kind: kind.into(), detail: String::new(), count: 1, bytes: 0, stacks: Vec::new(), loc: None, caller: None }
    }
    /// Where it is: UBSan's place, else the first stack's first frame in the program's own code,
    /// else its first with a file.
    pub fn at(&self) -> Option<&Frame> {
        let first = self.stacks.iter().find(|s| !s.frames.is_empty());
        self.loc.as_ref().or_else(|| first.and_then(|s| s.frames.iter().find(|f| f.own))).or(self.caller.as_ref()).or_else(|| first.and_then(|s| s.frames.iter().find(|f| f.file.is_some())))
    }
    /// A frame by where it is: stack `st` (`u16::MAX`: UBSan's place), frame `fr`.
    pub fn frame(&self, st: u16, fr: u16) -> Option<&Frame> {
        if st == u16::MAX {
            return self.loc.as_ref();
        }
        self.stacks.get(st as usize)?.frames.get(fr as usize)
    }
    /// Where `f` (one of its own) is: stack and frame.
    fn index_of(&self, f: &Frame) -> Option<(u16, u16)> {
        if self.loc.as_ref().is_some_and(|l| std::ptr::eq(l, f)) {
            return Some((u16::MAX, 0));
        }
        self.stacks.iter().enumerate().find_map(|(s, st)| st.frames.iter().position(|x| std::ptr::eq(x, f)).map(|k| (s as u16, k as u16)))
    }
    pub fn leak(&self) -> bool {
        matches!(self.tool, Tool::Lsan) || self.kind.ends_with(" lost") || self.kind == "still reachable"
    }
    /// Less than a crash in waiting: a leak, or undefined behaviour that carried on.
    pub fn milder(&self) -> bool {
        self.leak() || self.tool == Tool::Ubsan
    }
    /// The same problem: what it is, and the first few frames of the program's own code.
    fn key(&self) -> String {
        let own: Vec<String> = self
            .stacks
            .iter()
            .find(|s| !s.frames.is_empty())
            .map(|s| s.frames.iter().filter(|f| f.own).take(3).map(|f| format!("{}@{}", f.func, f.place().unwrap_or_default())).collect())
            .unwrap_or_default();
        let loc = self.loc.as_ref().and_then(Frame::place).unwrap_or_default();
        let rest = if own.is_empty() && loc.is_empty() { self.detail.as_str() } else { "" };
        format!("{:?}|{}|{loc}|{}|{rest}", self.tool, self.kind, own.join(";"))
    }
    /// The stacks after the first, said short for Claude: "freed: f (a.c:8)".
    fn others(&self) -> Vec<String> {
        self.stacks
            .iter()
            .skip(1)
            .filter_map(|s| {
                let f = s.frames.iter().find(|f| f.own)?;
                Some(format!("{}: {}", label(&s.title), f.said()))
            })
            .collect()
    }
}

/// A stack's title, short: "freed", "allocated", "previous write", "thread T2 created".
pub fn label(title: &str) -> String {
    let t = title.trim().trim_end_matches(':');
    let l = t.to_lowercase();
    if l.contains("freed by") || l.contains("free'd") {
        return "freed".into();
    }
    if l.contains("allocated") || l.contains("alloc'd") || l.contains("created by a heap") || l.contains("created by a stack") {
        return "allocated".into();
    }
    if let Some(p) = l.strip_prefix("previous ") {
        return format!("previous {}", p.split_whitespace().next().unwrap_or(""));
    }
    if l.starts_with("thread ") && l.contains("created by") {
        return t.split(" (").next().unwrap_or(t).to_string() + " created";
    }
    t.to_string()
}

/// A log, read: its problems (worst first: errors as they came, then leaks, biggest first).
#[derive(Clone, Debug, Default)]
pub struct Log {
    /// Where it was, as shown.
    pub path: String,
    pub issues: Vec<Issue>,
    /// Reports in all.
    pub reports: usize,
    /// Something to say about it: a tool that couldn't start, a log cut short.
    pub note: Option<String>,
}

impl Log {
    pub fn tools(&self) -> Vec<Tool> {
        let mut t: Vec<Tool> = Vec::new();
        for i in &self.issues {
            if !t.contains(&i.tool) {
                t.push(i.tool);
            }
        }
        t
    }

    /// Paths as the conversation shows them: under the tab's folder, from there (so a click
    /// finds them); else with ~ for home.
    pub fn shorten(&mut self, cwd: &Path) {
        let short = |f: &mut Frame| {
            if let Some(file) = &f.file
                && file.starts_with('/')
            {
                let p = Path::new(file);
                f.file = Some(match p.strip_prefix(cwd) {
                    Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
                    _ => crate::config::tilde(p),
                });
            }
        };
        for i in &mut self.issues {
            i.loc.iter_mut().for_each(short);
            i.stacks.iter_mut().flat_map(|s| s.frames.iter_mut()).for_each(short);
        }
    }

    /// What Claude hears: the problems, one to a line, and where.
    pub fn reply(&self) -> String {
        if self.issues.is_empty() {
            let mut s = format!("No sanitizer or Valgrind reports in {}.", self.path);
            if let Some(n) = &self.note {
                s.push(' ');
                s.push_str(n);
            }
            return s;
        }
        let names: Vec<&str> = self.tools().iter().map(|t| t.short()).collect();
        let mut s =
            format!("Shown to the user: {}: {} report{}, {} distinct problem{} ({}).", self.path, self.reports, plural(self.reports), self.issues.len(), plural(self.issues.len()), names.join(", "));
        if let Some(n) = &self.note {
            s.push(' ');
            s.push_str(n);
        }
        for (k, i) in self.issues.iter().take(MOST_TOLD).enumerate() {
            s.push_str(&format!("\n{}. {} {}", k + 1, i.tool.short(), i.kind));
            if i.count > 1 {
                s.push_str(&format!(" ×{}", i.count));
            }
            if i.bytes > 0 {
                s.push_str(&format!(", {} bytes", i.bytes));
            }
            if !i.detail.is_empty() && !i.leak() {
                s.push_str(&format!(": {}", i.detail));
            }
            if let Some(f) = i.at() {
                s.push_str(&format!(", at {}", f.said()));
            }
            for o in i.others() {
                s.push_str(&format!("; {o}"));
            }
        }
        if self.issues.len() > MOST_TOLD {
            s.push_str(&format!("\n… and {} more.", self.issues.len() - MOST_TOLD));
        }
        s.push_str("\nThey see each one with its stacks, so there's no need to list them again.");
        s
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

// ------------------------------------------------------------------------------- parsing ---

/// "==1234== rest": Valgrind's prefix taken off (the rest keeps its indent).
fn valgrind(line: &str) -> Option<&str> {
    let r = line.strip_prefix("==")?;
    let end = r.find("==")?;
    if end == 0 || !r[..end].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let rest = &r[end + 2..];
    // "==1234==ERROR: AddressSanitizer…" is a sanitizer's, which has no space.
    rest.strip_prefix(' ').or(rest.is_empty().then_some(""))
}

/// "==1234==WARNING: …": a sanitizer's line with its process number taken off.
fn sanitizer(line: &str) -> Option<&str> {
    let r = line.strip_prefix("==")?;
    let end = r.find("==")?;
    (end > 0 && r[..end].bytes().all(|b| b.is_ascii_digit())).then(|| &r[end + 2..])
}

/// "path:line" or "path:line:col".
fn place(s: &str) -> Option<(String, u32, Option<u32>)> {
    let (a, last) = s.rsplit_once(':')?;
    let last_n = last.parse::<u32>().ok()?;
    match a.rsplit_once(':') {
        Some((file, line)) if !file.is_empty() && line.parse::<u32>().is_ok() => Some((file.to_string(), line.parse().ok()?, Some(last_n))),
        _ if !a.is_empty() => Some((a.to_string(), last_n, None)),
        _ => None,
    }
}

/// A Rust symbol's hash ("::h0123456789abcdef") taken off.
fn unhash(f: &str) -> String {
    match f.rfind("::h") {
        Some(i) if f.len() - i == 19 && f[i + 3..].bytes().all(|b| b.is_ascii_hexdigit()) => f[..i].to_string(),
        _ => f.to_string(),
    }
}

/// Whether a frame is the program's own code.
fn own(f: &Frame) -> bool {
    let Some(file) = &f.file else { return false };
    const SYSTEM: &[&str] = &[
        "/usr/",
        "/lib/",
        "/lib64/",
        "/build/",
        "/rustc/",
        "/opt/",
        "/nix/store/",
        "/.cargo/registry/",
        "/.rustup/",
        "compiler-rt/",
        "libsanitizer/",
        "sanitizer_common/",
        "vg_replace_",
        "libc_start",
        "/glibc-",
    ];
    const RUNTIME: &[&str] = &[
        "__interceptor_",
        "__asan",
        "__tsan",
        "__msan",
        "__ubsan",
        "__lsan",
        "__sanitizer",
        "__libc_",
        "_start",
        "operator new",
        "operator delete",
        "malloc",
        "calloc",
        "realloc",
        "free",
        "__cxa_",
        "std::",
        "core::",
        "alloc::",
        "<std",
        "<core",
        "<alloc",
        "__rust",
        "(below main)",
        "start_thread",
        "clone",
    ];
    !SYSTEM.iter().any(|s| file.contains(s))
        && !RUNTIME.iter().any(|r| f.func.starts_with(r) && (f.func.len() == r.len() || !f.func.as_bytes()[r.len()].is_ascii_alphanumeric() || r.ends_with('_') || r.ends_with(':')))
}

/// "#3 0x7462 in __libc_start_main (/usr/lib/libc.so.6+0x278b8) (BuildId: …)",
/// "#0 bump /src/bugs.c:11 (tsan+0x12ff)", "#1 <null> <null> (libtsan.so.2+0x557e9)".
fn sanitizer_frame(t: &str) -> Option<Frame> {
    let rest = t.trim_start().strip_prefix('#')?;
    let (num, rest) = rest.split_once(' ')?;
    num.parse::<u32>().ok()?;
    let mut rest = rest.trim_start();
    if let Some(r) = rest.strip_prefix("0x") {
        rest = r.trim_start_matches(|c: char| c.is_ascii_hexdigit()).trim_start();
    }
    rest = rest.strip_prefix("in ").unwrap_or(rest).trim_end();
    if let Some(i) = rest.rfind(" (BuildId:")
        && rest.ends_with(')')
    {
        rest = rest[..i].trim_end();
    }
    let mut module = None;
    if rest.ends_with(')')
        && let Some(i) = rest.rfind('(')
        && rest[i..].contains("+0x")
    {
        let m = &rest[i + 1..rest.len() - 1];
        let m = m.split("+0x").next().unwrap_or(m);
        module = Some(m.rsplit('/').next().unwrap_or(m).to_string());
        rest = rest[..i].trim_end();
    }
    let (func, loc) = match rest.rsplit_once(' ') {
        Some((f, l)) if l == "<null>" || place(l).is_some() => (f, Some(l)),
        _ => (rest, None),
    };
    let func = if func == "<null>" { String::new() } else { unhash(func.trim()) };
    let (file, line, col) = match loc.and_then(place) {
        Some((f, l, c)) => (Some(f), Some(l), c),
        None => (None, None, None),
    };
    let mut f = Frame { func, file, line, col, module, own: false };
    f.own = own(&f);
    Some(f)
}

/// "at 0x4846828: malloc (vg_replace_malloc.c:446)", "by 0x48F1E4F: ??? (in /usr/lib/libz.so)".
fn valgrind_frame(t: &str) -> Option<Frame> {
    let t = t.trim_start();
    let rest = t.strip_prefix("at 0x").or_else(|| t.strip_prefix("by 0x"))?;
    let (_, rest) = rest.split_once(": ")?;
    let rest = rest.trim_end();
    let (func, inner) = match rest.rfind(" (") {
        Some(i) if rest.ends_with(')') => (&rest[..i], Some(&rest[i + 2..rest.len() - 1])),
        _ => (rest, None),
    };
    let mut f = Frame { func: if func == "???" { String::new() } else { unhash(func) }, file: None, line: None, col: None, module: None, own: false };
    match inner {
        Some(m) if m.starts_with("in ") => {
            let m = &m[3..];
            f.module = Some(m.rsplit('/').next().unwrap_or(m).to_string());
        }
        Some(p) => {
            if let Some((file, line, col)) = place(p) {
                (f.file, f.line, f.col) = (Some(file), Some(line), col);
            }
        }
        None => {}
    }
    f.own = own(&f);
    Some(f)
}

/// A Valgrind error's first line: what it is, more of it, and a leak's bytes.
fn valgrind_error(t: &str) -> Option<(String, String, u64)> {
    let num = |s: &str| s.replace(',', "").parse::<u64>().ok();
    // "32 (16 direct, 16 indirect) bytes in 1 blocks are definitely lost in loss record 4 of 4"
    if let Some(i) = t.find(" bytes in ")
        && let Some(j) = t.find(" blocks are ")
    {
        let bytes = num(t[..i].split(' ').next().unwrap_or(""))?;
        let blocks = &t[i + 10..j];
        let how = t[j + 12..].split(" in loss record").next().unwrap_or("").trim();
        let kind = if how.starts_with("still reachable") { "still reachable".to_string() } else { how.to_string() };
        return Some((kind, format!("{bytes} bytes in {blocks} block{}", if blocks == "1" { "" } else { "s" }), bytes));
    }
    const STARTS: &[&str] = &[
        "Invalid read",
        "Invalid write",
        "Invalid free",
        "Mismatched free",
        "Conditional jump or move depends on uninitialised",
        "Use of uninitialised value",
        "Syscall param",
        "Source and destination overlap",
        "Argument '",
        "Jump to the invalid address",
        "Process terminating with default action",
        "Illegal memory pool address",
        "Possible data race",
        "Lock order",
        "Thread #",
    ];
    if !STARTS.iter().any(|s| t.starts_with(s)) {
        return None;
    }
    Some(match t.split_once(" of size ") {
        Some((k, size)) => (k.to_string(), format!("size {size}"), 0),
        None => (t.trim_end_matches(':').to_string(), String::new(), 0),
    })
}

/// "heap-use-after-free on address 0x… at pc …": what it is.
fn sanitizer_kind(s: &str) -> String {
    let cut = [" on address", " on unknown address", " on 0x", ": ", " (pid=", " (", " 0x"].iter().filter_map(|m| s.find(m)).min().unwrap_or(s.len());
    s[..cut].trim().to_string()
}

/// " at 0x7082432e0010" and the like taken out of a stack's title, for a problem's detail.
fn unaddressed(s: &str) -> String {
    let mut out = String::new();
    let mut words = s.split(' ').peekable();
    while let Some(w) = words.next() {
        if w == "at" && words.peek().is_some_and(|n| n.starts_with("0x")) {
            words.next();
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out.trim_end_matches(':').to_string()
}

/// The program's own crates (or C++ namespaces), from its own frames' names: `crud_code` from
/// `crud_code::main`.
fn own_crates(all: &[Issue]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in all.iter().flat_map(|i| &i.stacks).flat_map(|s| &s.frames).filter(|f| f.own) {
        let name = f.func.trim_start_matches(['<', '&', '*']);
        let Some((first, _)) = name.split_once("::") else { continue };
        let ident = !first.is_empty() && first.chars().all(|c| c.is_alphanumeric() || c == '_');
        if ident && !["std", "core", "alloc", "__gnu_cxx", "__cxxabiv1"].contains(&first) && !out.iter().any(|c| c == first) {
            out.push(first.to_string());
        }
    }
    out
}

/// The program's function (with `want_fn`; else anything of its) a frame's name names, inside
/// generic code's type arguments: in `<Vec<T> as SpecFromIterNested<T, Map<…, <crud_code::chrome::
/// Chrome>::controls::{closure#0}>>>::from_iter`, `crud_code::chrome::Chrome::controls`.
fn named_in(func: &str, crates: &[String], want_fn: bool) -> Option<String> {
    let mut best: Option<String> = None;
    for c in crates {
        let pat = format!("{c}::");
        for (k, _) in func.match_indices(&pat) {
            let before = func[..k].chars().next_back();
            if before.is_some_and(|b| b.is_alphanumeric() || b == '_' || b == ':') {
                continue;
            }
            // The path from there: names and `::`; `<crate::Type>::method` reads on past the `>`.
            let mut name = String::new();
            let rest = &func[k..];
            let mut opened = before == Some('<');
            for (j, ch) in rest.char_indices() {
                if ch.is_alphanumeric() || ch == '_' || ch == ':' {
                    name.push(ch);
                } else if ch == '>' && opened && rest[j + 1..].starts_with("::") {
                    opened = false;
                } else {
                    break;
                }
            }
            let name = name.trim_end_matches(':').to_string();
            let last = name.rsplit("::").next().unwrap_or("");
            let is_fn = last.chars().next().is_some_and(|ch| ch.is_lowercase() || ch == '_');
            if name.contains("::") && (!want_fn || is_fn) {
                best = Some(name);
            }
        }
    }
    best
}

/// The reports in a log's `text`, gathered.
pub fn parse(text: &str) -> Log {
    let mut all: Vec<Issue> = Vec::new();
    let mut cur: Option<Issue> = None;
    let mut leaks = false;
    // In a shadow-byte or register dump: passed over.
    let mut dump = false;
    let mut vg_tool = Tool::Memcheck;
    let mut note = None;
    // (LeakSanitizer's one report lists every leak.)
    let mut reports = 0;
    let finish = |cur: &mut Option<Issue>, all: &mut Vec<Issue>| {
        if let Some(mut i) = cur.take() {
            if i.detail.is_empty() {
                i.detail = i.stacks.first().map(|s| unaddressed(&s.title)).unwrap_or_default();
            }
            all.push(i);
        }
    };
    let push_frame = |cur: &mut Option<Issue>, f: Frame| {
        if let Some(i) = cur {
            if i.stacks.is_empty() {
                i.stacks.push(Stack { title: String::new(), frames: Vec::new() });
            }
            if let Some(s) = i.stacks.last_mut()
                && s.frames.len() < MOST_FRAMES
            {
                s.frames.push(f);
            }
        }
    };
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        // Valgrind: "==1234== " lines.
        if let Some(rest) = valgrind(raw) {
            let t = rest.trim();
            if t.is_empty() {
                finish(&mut cur, &mut all);
                continue;
            }
            if t.starts_with("Helgrind, a thread error detector") {
                vg_tool = Tool::Helgrind;
            }
            if let Some(f) = valgrind_frame(t) {
                push_frame(&mut cur, f);
            } else if let Some((kind, detail, bytes)) = valgrind_error(t) {
                finish(&mut cur, &mut all);
                reports += 1;
                let mut i = Issue::new(vg_tool, kind);
                (i.detail, i.bytes) = (detail, bytes);
                cur = Some(i);
            } else if let Some(i) = cur.as_mut().filter(|_| rest.starts_with(' ')) {
                i.stacks.push(Stack { title: t.to_string(), frames: Vec::new() });
            } else {
                finish(&mut cur, &mut all);
            }
            continue;
        }
        let t = raw.trim();
        if t.starts_with("valgrind:") && t.contains("Fatal error at startup") {
            note = Some("Valgrind couldn't start (it said: \"Fatal error at startup\"; on Arch it needs glibc's debug info, e.g. DEBUGINFOD_URLS set).".to_string());
        }
        let san = sanitizer(t);
        let body = san.unwrap_or(t);
        // A report's start.
        if let Some(r) = body.strip_prefix("ERROR: AddressSanitizer: ") {
            finish(&mut cur, &mut all);
            reports += 1;
            (dump, leaks) = (false, false);
            cur = Some(Issue::new(Tool::Asan, sanitizer_kind(r)));
            continue;
        }
        if body.starts_with("ERROR: LeakSanitizer:") {
            finish(&mut cur, &mut all);
            reports += 1;
            (dump, leaks) = (false, true);
            continue;
        }
        if let Some(r) = body.strip_prefix("WARNING: MemorySanitizer: ") {
            finish(&mut cur, &mut all);
            reports += 1;
            dump = false;
            cur = Some(Issue::new(Tool::Msan, sanitizer_kind(r)));
            continue;
        }
        if let Some(r) = body.strip_prefix("WARNING: ThreadSanitizer: ") {
            finish(&mut cur, &mut all);
            reports += 1;
            dump = false;
            cur = Some(Issue::new(Tool::Tsan, sanitizer_kind(r)));
            continue;
        }
        if let Some((at, msg)) = t.split_once(": runtime error: ") {
            finish(&mut cur, &mut all);
            reports += 1;
            dump = false;
            let (kind, detail) = match msg.split_once(": ") {
                Some((k, d)) if k.len() < 60 => (k.to_string(), d.to_string()),
                _ => (msg.to_string(), String::new()),
            };
            let mut i = Issue::new(Tool::Ubsan, kind);
            i.detail = detail;
            if let Some((file, line, col)) = place(at) {
                i.loc = Some(Frame { func: String::new(), file: Some(file), line: Some(line), col, module: None, own: true });
            }
            // Its stack, if it prints one, follows.
            i.stacks.push(Stack { title: String::new(), frames: Vec::new() });
            cur = Some(i);
            continue;
        }
        if leaks && (t.starts_with("Direct leak of ") || t.starts_with("Indirect leak of ")) {
            finish(&mut cur, &mut all);
            let kind = if t.starts_with("Direct") { "Direct leak" } else { "Indirect leak" };
            let mut i = Issue::new(Tool::Lsan, kind);
            let words: Vec<&str> = t.split_whitespace().collect();
            i.bytes = words.get(3).and_then(|n| n.parse().ok()).unwrap_or(0);
            let objects = words.get(6).copied().unwrap_or("1");
            i.detail = format!("{} bytes in {objects} object{}", i.bytes, if objects == "1" { "" } else { "s" });
            i.stacks.push(Stack { title: "allocated from".into(), frames: Vec::new() });
            cur = Some(i);
            continue;
        }
        // A report's end.
        if t.starts_with("SUMMARY: ") || t.starts_with("==================") {
            finish(&mut cur, &mut all);
            if t.starts_with("SUMMARY: ") {
                leaks = false;
            }
            continue;
        }
        if t.starts_with("Shadow bytes around the buggy address") || t.starts_with("Register values:") {
            dump = true;
            continue;
        }
        if dump || t.is_empty() {
            continue;
        }
        if let Some(f) = sanitizer_frame(t) {
            push_frame(&mut cur, f);
            continue;
        }
        // Anything else said in a report: a stack's title, or a note in it.
        if let Some(i) = cur.as_mut() {
            let body = body.trim();
            let noise = body == "ABORTING" || body.starts_with("HINT") || body == "Exiting" || body.starts_with("ThreadSanitizer: reported") || body.starts_with("AddressSanitizer can not");
            if !noise {
                match i.stacks.last_mut() {
                    // (UBSan's stack, waiting, has no title.)
                    Some(s) if s.frames.is_empty() && s.title.is_empty() && i.tool == Tool::Ubsan => s.title = body.to_string(),
                    _ => i.stacks.push(Stack { title: body.to_string(), frames: Vec::new() }),
                }
            }
        }
    }
    finish(&mut cur, &mut all);
    // Where those with none of the program's own frames were called from in it, by name.
    let crates = own_crates(&all);
    for i in &mut all {
        let Some(s) = i.stacks.iter().find(|s| !s.frames.is_empty()) else { continue };
        if s.frames.iter().any(|f| f.own) {
            continue;
        }
        let named = |want_fn: bool| s.frames.iter().find_map(|f| named_in(&f.func, &crates, want_fn));
        if let Some(func) = named(true).or_else(|| named(false)) {
            i.caller = Some(Frame { func, file: None, line: None, col: None, module: None, own: true });
        }
    }
    // The same ones together, counted (leaks' bytes added up).
    let mut issues: Vec<Issue> = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for i in all {
        let k = i.key();
        match seen.get(&k) {
            Some(&at) => {
                issues[at].count += 1;
                issues[at].bytes += i.bytes;
            }
            None if issues.len() < MOST_ISSUES => {
                seen.insert(k, issues.len());
                issues.push(i);
            }
            None => {}
        }
    }
    // Errors as they came (the first is often the cause), then undefined behaviour, then leaks,
    // biggest first.
    let rank = |i: &Issue| {
        if i.leak() {
            2
        } else if i.milder() {
            1
        } else {
            0
        }
    };
    let order: Vec<usize> = (0..issues.len()).collect();
    let mut order = order;
    order.sort_by(|&a, &b| {
        let (x, y) = (&issues[a], &issues[b]);
        rank(x).cmp(&rank(y)).then_with(|| if rank(x) == 2 { y.bytes.cmp(&x.bytes) } else { std::cmp::Ordering::Equal }).then(a.cmp(&b))
    });
    let mut slots: Vec<Option<Issue>> = issues.into_iter().map(Some).collect();
    let issues = order.into_iter().filter_map(|k| slots[k].take()).collect();
    Log { path: String::new(), issues, reports, note }
}

// ------------------------------------------------------------------------------ the tool ---

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_sanitizer",
        "description": "Show the user what a sanitizer or Valgrind found, in Crud-Code, the app this conversation runs in: AddressSanitizer, LeakSanitizer, ThreadSanitizer, MemorySanitizer, UndefinedBehaviorSanitizer, and Valgrind's Memcheck. The same problem reported many times is shown once with a count, each with its stacks (the program's own frames picked out from the runtime's), and file:line links the user can click. Use it whenever a run under a sanitizer or Valgrind leaves output: send it to a file (2> asan.log, ASAN_OPTIONS=log_path=…, valgrind --log-file=…) and give its path, instead of reading or pasting the log. You get back a short list of the distinct problems and where they are, not the log; the user sees the rest, so don't repeat the list.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The log: absolute or ~/…. A log_path prefix (…/asan, for asan.1234 files) takes them all."}
            },
            "required": ["path"]
        }
    })
}

/// The log at `path` (and, with `siblings`, any `path.N` beside it, as log_path and --log-file=%p write), at most
/// MOST_BYTES; read inside the tab's sandbox (bwrap's arguments) if it has one, so a sandboxed
/// tab reads only what it could itself.
pub fn read(path: &Path, sandbox: Option<&[String]>, siblings: bool) -> Result<(String, bool), String> {
    let mut out = Vec::new();
    match sandbox {
        None => {
            let mut files: Vec<std::path::PathBuf> = Vec::new();
            if path.is_file() {
                files.push(path.to_path_buf());
            }
            if siblings && let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_string_lossy().into_owned())) {
                let mut more: Vec<_> = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.file_name().is_some_and(|n| n.to_string_lossy().strip_prefix(&name).is_some_and(|r| r.starts_with('.') && r[1..].bytes().all(|b| b.is_ascii_digit()) && r.len() > 1))
                    })
                    .collect();
                more.sort();
                files.extend(more);
            }
            if files.is_empty() {
                return Err(format!("Not found: {}.", path.display()));
            }
            for f in files {
                let left = MOST_BYTES.saturating_sub(out.len() as u64);
                std::fs::File::open(&f).and_then(|h| h.take(left + 1).read_to_end(&mut out)).map_err(|e| format!("Couldn't read {}: {e}.", f.display()))?;
            }
        }
        Some(args) => {
            // A shell in the sandbox lists and reads them.
            let script = if siblings {
                r#"n=0; for f in "$1" "$1".[0-9]*; do [ -f "$f" ] && n=1 && cat -- "$f"; done; [ $n = 1 ] || { echo "Not found: $1." >&2; exit 2; }"#
            } else {
                r#"[ -f "$1" ] || { echo "Not found: $1." >&2; exit 2; }; cat -- "$1""#
            };
            let mut child = std::process::Command::new("bwrap")
                .args(args)
                .args(["--unshare-net", "--", "sh", "-c", script, "sh"])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| format!("Couldn't read it in the sandbox: {e}."))?;
            if let Some(o) = child.stdout.take() {
                let _ = o.take(MOST_BYTES + 1).read_to_end(&mut out);
            }
            let _ = child.kill();
            let o = child.wait_with_output().map_err(|e| e.to_string())?;
            if out.is_empty() && !o.status.success() {
                let e = String::from_utf8_lossy(&o.stderr);
                return Err(e.lines().find(|l| !l.trim().is_empty()).unwrap_or("Couldn't read it.").to_string());
            }
        }
    }
    let cut = out.len() as u64 > MOST_BYTES;
    out.truncate(MOST_BYTES as usize);
    Ok((String::from_utf8_lossy(&out).into_owned(), cut))
}

/// The call's work, done off the window's thread: the log read and gathered, what Claude hears,
/// and whether that's an error.
pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<Log>) {
    let Some(path) = input.get("path").and_then(Value::as_str).and_then(crate::browse::on_disk) else {
        return ("`path` must be an absolute path (or ~/…).".into(), true, None);
    };
    match read(&path, sandbox, true) {
        Err(e) => (e, true, None),
        Ok((text, cut)) => {
            let mut log = parse(&text);
            log.path = crate::config::tilde(&path);
            if cut {
                log.note = Some(format!("Only its first {} MB was read.", MOST_BYTES >> 20));
            }
            log.shorten(cwd);
            let said = log.reply();
            (said, false, Some(log))
        }
    }
}

// ------------------------------------------------------------------------------ drawing ---

/// Problems shown until asked for the rest.
const SHOWN: usize = 10;

/// A log as shown: which problems have their stacks open, whether all of them are listed.
#[derive(Debug)]
pub struct Shown {
    pub log: Log,
    pub view: std::sync::Mutex<View>,
    pub fit: crate::panel::Fit,
}

#[derive(Debug, Default)]
pub struct View {
    /// Every problem's stacks open (but those in `open`), or none (but those).
    pub stacks: bool,
    pub open: Vec<usize>,
    pub all: bool,
    /// Problems' bars opened or shut against how they start.
    pub flipped: Vec<usize>,
    /// The problems' bars as they start (each one's number, and whether it starts open), as
    /// last drawn: what "Expand all" and "Collapse all" turn.
    pub starts: Vec<(usize, bool)>,
}

impl View {
    fn is_open(&self, k: usize) -> bool {
        self.stacks != self.open.contains(&k)
    }
}

impl Shown {
    pub fn new(log: Log) -> Shown {
        Shown { log, view: std::sync::Mutex::new(View::default()), fit: crate::panel::Fit::default() }
    }
    /// Rows it might take before it's drawn and known.
    pub fn guess(&self) -> usize {
        let alone = self.log.issues.len() == 1;
        let shown = self.log.issues.iter().take(SHOWN);
        let rows: f32 = shown.map(|i| 2.0 + if alone || !i.milder() { 0.6 + if i.detail.is_empty() || i.leak() { 0.0 } else { 1.2 } + i.stacks.len().min(3) as f32 * 1.2 } else { 0.0 }).sum();
        (2.6 + rows + if self.log.issues.len() > SHOWN { 1.7 } else { 0.0 }).ceil() as usize
    }
}

/// A click: a problem's stacks, every problem, every problem's stacks.
pub fn act(s: &Shown, a: crate::panel::Act) {
    let Ok(mut v) = s.view.lock() else { return };
    match a {
        crate::panel::Act::Open(k) => crate::bars::flip(&mut v.open, k as usize),
        crate::panel::Act::Fold(k) => crate::bars::flip(&mut v.flipped, k as usize),
        crate::panel::Act::All => {
            let starts = std::mem::take(&mut v.starts);
            crate::bars::all(&starts, &mut v.flipped);
            v.starts = starts;
        }
        crate::panel::Act::More => v.all = true,
        crate::panel::Act::Stacks => {
            v.stacks = !v.stacks;
            v.open.clear();
        }
        _ => {}
    }
}

/// The log over its band: the rows it needs (none if none of it is on screen).
pub fn draw(d: &mut crate::desk::Desk, band: &crate::pics::Band, s: &Shown, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<crate::panel::Hit>) -> Option<usize> {
    use crate::desk::Rect;
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    // As wide as the conversation: no dead space beside it.
    let w = (full - d.u(10.0)).max(d.u(160.0));
    let mut h = None;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 2.0, at.1 + y0 as f32 * ch, full + 4.0, (y1 - y0) as f32 * ch);
        d.clip(Some(clip));
        let m = clip.contains(mouse.0, mouse.1).then_some(mouse);
        let mut hit = |r: Rect, act: crate::panel::Act| {
            let r = r.and(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                hits.push(crate::panel::Hit { r, block: band.block, act });
            }
        };
        h = Some(lay(d, s, x, top, w, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// A frame's place (file:line, else its module) from `x` to `right`, on the row at `y`, `h`
/// tall; a file's opens it there (underlined under the pointer).
#[allow(clippy::too_many_arguments)]
fn draw_place(
    d: &mut crate::desk::Desk,
    hit: &mut dyn FnMut(crate::desk::Rect, crate::panel::Act),
    i: &Issue,
    k: usize,
    f: &Frame,
    x: f32,
    right: f32,
    y: f32,
    h: f32,
    under: impl Fn(&crate::desk::Rect) -> bool,
    c: u32,
) {
    use crate::desk::{self, Rect};
    let Some(p) = f.place().or_else(|| f.module.clone()) else { return };
    let p = d.fit_start(&p, desk::SMALL, false, (right - x).max(0.0));
    let w = d.width(&p, desk::SMALL, false);
    let q = Rect::new(x - d.u(2.0), y, w + d.u(4.0), h);
    let opens = f.file.is_some() && i.index_of(f).is_some();
    let lit = opens && under(&q);
    d.text(x, y + h / 2.0, &p, desk::SMALL, false, if lit { d.look.accent } else { c });
    if opens && let Some((st, fr)) = i.index_of(f) {
        if lit {
            let t = d.u(1.0).max(1.0);
            d.fill(Rect::new(x, (y + h / 2.0 + d.u(7.0)).round(), w, t), 0.0, d.look.accent);
        }
        hit(q, crate::panel::Act::Place(k as u32, st, fr));
    }
}

/// The log drawn from (x, top), `w` wide: its height. `hit`: something to click.
fn lay(d: &mut crate::desk::Desk, s: &Shown, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(crate::desk::Rect, crate::panel::Act)) -> f32 {
    use crate::bars;
    use crate::desk::{self, Rect};
    use crate::panel::Act;
    let l = d.look;
    let log = &s.log;
    let (stacks, all, open, flipped): (bool, bool, Vec<bool>, Vec<usize>) = match s.view.lock() {
        Ok(v) => (v.stacks, v.all, (0..log.issues.len()).map(|k| v.is_open(k)).collect(), v.flipped.clone()),
        Err(_) => (false, false, vec![false; log.issues.len()], Vec::new()),
    };
    let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
    let pad = d.u(bars::PAD);
    let bp = (d.line_h(desk::BODY) * bars::LINE).round();
    let sp = (d.line_h(desk::SMALL) * bars::SMALL_LINE).round();
    let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
    let mut y = top;

    // The header: how it went, the counts, the bytes leaked, its tools; the stacks' switch.
    let status = if log.issues.is_empty() {
        ("Clean", l.ok)
    } else if log.issues.iter().all(Issue::leak) {
        ("Leaks", l.warn)
    } else if log.issues.iter().all(Issue::milder) {
        ("Warnings", l.warn)
    } else {
        ("Errors", l.err)
    };
    let counts = match (log.issues.len(), log.reports) {
        (0, _) => "No problems reported".to_string(),
        (k, r) if r > 1 => format!("{} in {}", n(k, "problem"), n(r, "report")),
        (k, _) => n(k, "problem"),
    };
    let mut summary: Vec<(String, u32)> = vec![(counts, l.fg)];
    let leaked: u64 = log.issues.iter().filter(|i| i.leak()).map(|i| i.bytes).sum();
    if leaked > 0 {
        summary.push((format!("{leaked} bytes leaked"), l.warn));
    }
    let tools: Vec<&str> = log.tools().iter().map(|t| t.short()).collect();
    if !tools.is_empty() {
        summary.push((tools.join(", "), l.dim));
    }
    if let Some(note) = &log.note {
        summary.push((note.clone(), l.warn));
    }
    // The problems shown, and how each starts: those that would crash open, leaks shut (one
    // alone, open).
    let shown_n = if all { log.issues.len() } else { log.issues.len().min(SHOWN) };
    let starts: Vec<(usize, bool)> = (0..shown_n).map(|k| (k, log.issues.len() == 1 || !log.issues[k].milder())).collect();
    if let Ok(mut v) = s.view.lock() {
        v.starts = starts.clone();
    }
    let mut right = bars::all_button(d, x + d.u(160.0), x + w, y + d.u(2.0), &starts, &flipped, mouse, hit);
    if log.issues.iter().any(|i| i.stacks.iter().any(|s| !s.frames.is_empty())) {
        right = bars::buttons(d, right, y + d.u(2.0), &[(if stacks { "Hide stacks" } else { "Show stacks" }, Act::Stacks)], mouse, hit);
    }
    y = bars::header(d, x, y, w, right, Some(status), &summary) + d.u(8.0);
    if log.issues.is_empty() {
        return y - top;
    }

    // The problems: a bar for each, those that would crash open, leaks shut.
    let mark = d.ops.len();
    let card_top = y;
    let shown = if all { log.issues.len() } else { log.issues.len().min(SHOWN) };
    let alone = log.issues.len() == 1;
    let (ix, iw) = (x + pad, w - 2.0 * pad);
    let tx = ix + d.u(18.0);
    let soft = desk::mix(l.fg, l.dim, 0.3);
    // Where each happened ("at", "freed", "allocated", …), its stacks shut: one column for all.
    let wheres: Vec<Vec<(String, &Frame)>> = log.issues[..shown]
        .iter()
        .map(|i| {
            let mut rows: Vec<(String, &Frame)> = Vec::new();
            if let Some(f) = i.at() {
                rows.push((if f.file.is_none() && f.own { "in" } else { "at" }.into(), f));
            }
            for st in i.stacks.iter().skip(1) {
                if let Some(f) = st.frames.iter().find(|f| f.own)
                    && !label(&st.title).ends_with(" created")
                {
                    rows.push((label(&st.title), f));
                }
            }
            rows
        })
        .collect();
    let lw = wheres.iter().flatten().map(|(l, _)| d.width(l, desk::SMALL, false)).fold(0.0, f32::max) + d.u(12.0);
    // (UBSan's place is its own; its function is its stack's first own frame's.)
    let func_of = |i: &Issue, f: &Frame| {
        if !f.func.is_empty() {
            return f.func.clone();
        }
        i.loc.as_ref().and_then(|_| i.stacks.first()).and_then(|s| s.frames.iter().find(|f| f.own)).map(|f| f.func.clone()).unwrap_or_default()
    };
    struct Item {
        tail: Vec<(String, u32)>,
        preview: String,
        worst: (&'static str, u32),
    }
    let items: Vec<Item> = log.issues[..shown]
        .iter()
        .enumerate()
        .map(|(k, i)| {
            let worst = if i.milder() { ("!", l.warn) } else { ("✗", l.err) };
            let mut tail = Vec::new();
            if i.count > 1 {
                tail.push((format!("×{}", i.count), worst.1));
            }
            if i.bytes > 0 {
                tail.push((format!("{} bytes", i.bytes), soft));
            }
            tail.push((i.tool.short().to_string(), soft));
            let preview = match wheres[k].first() {
                Some((_, f)) => {
                    let place = f.place().map(|p| p.rsplit('/').next().unwrap_or(&p).to_string()).or_else(|| f.module.clone()).unwrap_or_default();
                    format!("{}  {place}", func_of(i, f)).trim().to_string()
                }
                None => i.detail.clone(),
            };
            Item { tail, preview, worst }
        })
        .collect();
    let opened = |k: usize| (alone || !log.issues[k].milder()) != flipped.contains(&k);
    let bar_of = |k: usize| bars::Bar {
        title: &log.issues[k].kind,
        sub: "",
        count: 0,
        worst: Some(items[k].worst),
        tail: &items[k].tail,
        preview: &items[k].preview,
        hue: bars::HUES[k % bars::HUES.len()],
        open: opened(k),
        folds: true,
    };
    let lead = {
        let all_bars: Vec<bars::Bar> = (0..shown).map(bar_of).collect();
        bars::lead(d, &all_bars, w)
    };
    for (k, i) in log.issues[..shown].iter().enumerate() {
        let b = bar_of(k);
        let (q, ny) = bars::bar(d, &b, x, y, w, lead, mouse);
        hit(q, Act::Fold(k.min(u16::MAX as usize) as u16));
        y = ny;
        if !b.open {
            continue;
        }
        // What's in it: what more it said, then where (or its stacks, as they were). A click on it
        // opens its stacks, or shuts them (on their first line); its places open their files.
        let y0 = y + d.u(4.0);
        y = y0;
        let fill_at = d.ops.len();
        let can_open = i.stacks.iter().any(|s| !s.frames.is_empty());
        let mut first_h = 0.0;
        let title_says = |s: &Stack| unaddressed(&s.title) == i.detail;
        if !i.detail.is_empty() && !i.leak() && !(open[k] && i.stacks.first().is_some_and(title_says)) {
            let t = d.fit(&i.detail, desk::BODY, false, ix + iw - tx - d.u(24.0));
            d.text(tx, y + bp / 2.0, &t, desk::BODY, false, l.dim);
            y += bp;
            first_h = bp;
        }
        if !open[k] {
            let rows = &wheres[k];
            let fw = rows.iter().map(|(_, f)| d.width(&func_of(i, f), desk::BODY, false)).fold(0.0, f32::max).min((iw - lw) * 0.5);
            for (lab, f) in rows {
                let cy = y + bp / 2.0;
                d.text(tx, cy, lab, desk::SMALL, false, l.dim);
                let func = d.fit(&func_of(i, f), desk::BODY, false, fw);
                d.text(tx + lw, cy, &func, desk::BODY, false, if f.own { l.accent } else { l.dim });
                let px = tx + lw + fw + d.u(14.0);
                draw_place(d, &mut *hit, i, k, f, px, ix + iw - d.u(24.0), y, bp, under, l.dim);
                y += bp;
                if first_h == 0.0 {
                    first_h = bp;
                }
            }
        } else {
            // Its stacks as they were: the program's own functions in the accent, the rest dim.
            if let Some(f) = i.loc.as_ref() {
                d.text(tx, y + bp / 2.0, "at", desk::SMALL, false, l.dim);
                draw_place(d, &mut *hit, i, k, f, tx + d.u(30.0), ix + iw - d.u(24.0), y, bp, under, l.fg);
                y += bp;
                if first_h == 0.0 {
                    first_h = bp;
                }
            }
            for st in &i.stacks {
                if !st.title.is_empty() {
                    let t = d.fit(&st.title, desk::SMALL, true, ix + iw - tx - d.u(24.0));
                    d.text(tx, y + sp / 2.0 + d.u(2.0), &t, desk::SMALL, true, if st.frames.is_empty() { l.faint } else { l.dim });
                    y += sp + d.u(2.0);
                    if first_h == 0.0 {
                        first_h = sp + d.u(2.0);
                    }
                }
                let nw = d.width(&format!("#{}", st.frames.len().saturating_sub(1)), desk::SMALL, false) + d.u(10.0);
                let fw = st.frames.iter().map(|f| d.width(&f.func, desk::BODY, false)).fold(0.0, f32::max).min((iw - nw) * 0.5);
                for (j, f) in st.frames.iter().enumerate() {
                    let cy = y + sp / 2.0;
                    d.text(tx, cy, &format!("#{j}"), desk::SMALL, false, l.dim);
                    let func = d.fit(&f.func, desk::BODY, false, fw);
                    d.text(tx + nw, cy, &func, desk::BODY, false, if f.own { l.accent } else { l.dim });
                    let px = tx + nw + fw + d.u(14.0);
                    draw_place(d, &mut *hit, i, k, f, px, ix + iw - d.u(24.0), y, sp, under, l.dim);
                    y += sp;
                }
            }
        }
        if can_open && first_h > 0.0 {
            // Shut: all of it opens them; open: their first line shuts them.
            let q = Rect::new(x + d.u(5.0), y0, w - d.u(10.0), if open[k] { first_h } else { y - y0 });
            let cy = y0 + first_h / 2.0;
            if open[k] {
                d.chevron_down(ix + iw - d.u(6.0), cy, l.dim);
            } else {
                d.text_right(ix + iw - d.u(2.0), cy, "›", desk::BIG, false, l.dim);
            }
            if under(&q) {
                let over: Vec<desk::Op> = d.ops.drain(fill_at..).collect();
                d.fill(q, d.u(7.0), l.hover);
                d.ops.extend(over);
            }
            // (After its places' links, which are clicked first.)
            hit(q, Act::Open(k as u32));
        }
        y += d.u(6.0);
    }
    if shown < log.issues.len() {
        let more = log.issues.len() - shown;
        let (q, ny) = bars::more(d, &format!("Show {more} more problem{}", if more == 1 { "" } else { "s" }), x, y + d.u(2.0), w, tx, mouse);
        hit(q, Act::More);
        y = ny;
    }
    y += d.u(4.0);
    bars::under_card(d, mark, Rect::new(x, card_top, w, y - card_top));
    y + d.u(6.0) - top
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real reports (gcc 15 and clang's runtimes; trimmed), and Valgrind's documented format.
    const ASAN: &str = "=================================================================
==1009152==ERROR: AddressSanitizer: heap-use-after-free on address 0x7082432e0010 at pc 0x580d7a5a9302 bp 0x7ffc34fdc8c0 sp 0x7ffc34fdc8b0
READ of size 4 at 0x7082432e0010 thread T0
    #0 0x580d7a5a9301 in use_after_free /src/bugs.c:8
    #1 0x580d7a5a9458 in main /src/bugs.c:14
    #2 0x746244444780  (/usr/lib/libc.so.6+0x27780) (BuildId: 122fad6925810f7f91e388199f13e000112db609)
    #3 0x7462444448b8 in __libc_start_main (/usr/lib/libc.so.6+0x278b8) (BuildId: 122fad6925810f7f91e388199f13e000112db609)

0x7082432e0010 is located 0 bytes inside of 16-byte region [0x7082432e0010,0x7082432e0020)
freed by thread T0 here:
    #0 0x74624476ae91  (/usr/lib/libasan.so.8+0x12ae91) (BuildId: b8a4241051a1621937fdc46e867ba7ecb56d96ea)
    #1 0x580d7a5a92d2 in use_after_free /src/bugs.c:8
    #2 0x580d7a5a9458 in main /src/bugs.c:14

previously allocated by thread T0 here:
    #0 0x74624476c0c1 in malloc (/usr/lib/libasan.so.8+0x12c0c1) (BuildId: b8a4241051a1621937fdc46e867ba7ecb56d96ea)
    #1 0x580d7a5a923d in make_node /src/bugs.c:7
    #2 0x580d7a5a92c2 in use_after_free /src/bugs.c:8

SUMMARY: AddressSanitizer: heap-use-after-free /src/bugs.c:8 in use_after_free
Shadow bytes around the buggy address:
  0x7082432dfd80: 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00
=>0x7082432e0000: fa fa[fd]fd fa fa fa fa fa fa fa fa fa fa fa fa
";
    const LSAN: &str = "==1009153==ERROR: LeakSanitizer: detected memory leaks

Direct leak of 16 byte(s) in 1 object(s) allocated from:
    #0 0x7f86a99cb0c1 in malloc (/usr/lib/libasan.so.8+0x12c0c1) (BuildId: b8a4241051a1621937fdc46e867ba7ecb56d96ea)
    #1 0x599e0b65023d in make_node /src/bugs.c:7
    #2 0x599e0b6504c9 in main /src/bugs.c:15

Direct leak of 16 byte(s) in 1 object(s) allocated from:
    #0 0x7f86a99cb0c1 in malloc (/usr/lib/libasan.so.8+0x12c0c1) (BuildId: b8a4241051a1621937fdc46e867ba7ecb56d96ea)
    #1 0x599e0b65023d in make_node /src/bugs.c:7
    #2 0x599e0b6504dd in main /src/bugs.c:15

Indirect leak of 48 byte(s) in 3 object(s) allocated from:
    #0 0x7f86a99cb0c1 in malloc (/usr/lib/libasan.so.8+0x12c0c1) (BuildId: b8a4241051a1621937fdc46e867ba7ecb56d96ea)
    #1 0x599e0b65023d in make_node /src/bugs.c:7
    #2 0x599e0b6504ea in main /src/bugs.c:16

SUMMARY: AddressSanitizer: 80 byte(s) leaked in 5 allocation(s).
";
    const TSAN: &str = "==================
WARNING: ThreadSanitizer: data race (pid=1009158)
  Read of size 4 at 0x555555558084 by thread T2:
    #0 bump /src/bugs.c:11 (tsan+0x12ff) (BuildId: f6c6b6158bdf9e0e05a0a1724405f4498cc56c75)
    #1 <null> <null> (libtsan.so.2+0x557e9) (BuildId: fad1b3f53c846e11570baa72e153cca909e3f7d2)

  Previous write of size 4 at 0x555555558084 by thread T1:
    #0 bump /src/bugs.c:11 (tsan+0x1317) (BuildId: f6c6b6158bdf9e0e05a0a1724405f4498cc56c75)

  Location is global 'counter' of size 4 at 0x555555558084 (tsan+0x4084)

  Thread T2 (tid=1009161, running) created by main thread at:
    #0 pthread_create <null> (libtsan.so.2+0x616c9) (BuildId: fad1b3f53c846e11570baa72e153cca909e3f7d2)
    #1 main /src/bugs.c:17 (tsan+0x14e4) (BuildId: f6c6b6158bdf9e0e05a0a1724405f4498cc56c75)

SUMMARY: ThreadSanitizer: data race /src/bugs.c:11 in bump
==================
ThreadSanitizer: reported 1 warnings
";
    const UBSAN: &str = "bugs.c:9:39: runtime error: signed integer overflow: 2147483647 + 1 cannot be represented in type 'int'
    #0 0x6135738a5304 in overflow /src/bugs.c:9
    #1 0x6135738a563c in main /src/bugs.c:16

bugs.c:16:77: runtime error: signed integer overflow: -2147483648 + -2147483648 cannot be represented in type 'int'
";
    const MSAN: &str = "==1009208==WARNING: MemorySanitizer: use-of-uninitialized-value
    #0 0x5e7a69905da2 in pick /src/uninit.c:3:27
    #1 0x5e7a69905beb in main /src/uninit.c:4:75

  Uninitialized value was created by a heap allocation
    #0 0x5e7a698a6368 in malloc (/src/msan+0x73368) (BuildId: e3bfc96c0dc7078c277d2334c8139141e521cd30)
    #1 0x5e7a69905b24 in main /src/uninit.c:4:27

SUMMARY: MemorySanitizer: use-of-uninitialized-value /src/uninit.c:3:27 in pick
Exiting
";
    const MEMCHECK: &str = "==12345== Memcheck, a memory error detector
==12345== Command: ./plain uaf
==12345==
==12345== Invalid read of size 4
==12345==    at 0x109189: use_after_free (bugs.c:8)
==12345==    by 0x109201: main (bugs.c:14)
==12345==  Address 0x4a8e040 is 0 bytes inside a block of size 16 free'd
==12345==    at 0x484988F: free (vg_replace_malloc.c:989)
==12345==    by 0x109180: use_after_free (bugs.c:8)
==12345==  Block was alloc'd at
==12345==    at 0x4846828: malloc (vg_replace_malloc.c:446)
==12345==    by 0x109151: make_node (bugs.c:7)
==12345==
==12345== HEAP SUMMARY:
==12345==     in use at exit: 64 bytes in 4 blocks
==12345==
==12345== 32 (16 direct, 16 indirect) bytes in 1 blocks are definitely lost in loss record 4 of 4
==12345==    at 0x4846828: malloc (vg_replace_malloc.c:446)
==12345==    by 0x109151: make_node (bugs.c:7)
==12345==    by 0x109210: main (bugs.c:15)
==12345==    by 0x48F1E4F: (below main) (libc_start_call_main.h:58)
==12345==
==12345== ERROR SUMMARY: 2 errors from 2 contexts (suppressed: 0 from 0)
";

    #[test]
    fn an_address_sanitizer_report_keeps_its_stacks_and_finds_its_own_code() {
        let log = parse(ASAN);
        assert_eq!(log.reports, 1);
        let i = &log.issues[0];
        assert_eq!((i.tool, i.kind.as_str(), i.detail.as_str()), (Tool::Asan, "heap-use-after-free", "READ of size 4 thread T0"));
        let at = i.at().unwrap();
        assert_eq!((at.func.as_str(), at.place().as_deref()), ("use_after_free", Some("/src/bugs.c:8")));
        let titles: Vec<&str> = i.stacks.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "READ of size 4 at 0x7082432e0010 thread T0",
                "0x7082432e0010 is located 0 bytes inside of 16-byte region [0x7082432e0010,0x7082432e0020)",
                "freed by thread T0 here:",
                "previously allocated by thread T0 here:"
            ]
        );
        assert_eq!(i.stacks[0].frames.len(), 4, "the shadow bytes aren't frames or notes");
        let libc = &i.stacks[0].frames[3];
        assert_eq!((libc.func.as_str(), libc.module.as_deref(), libc.own), ("__libc_start_main", Some("libc.so.6"), false));
        assert!(!i.stacks[2].frames[0].own && i.stacks[2].frames[0].func.is_empty(), "libasan's free, no symbol");
        assert_eq!(i.others(), ["freed: use_after_free (/src/bugs.c:8)", "allocated: make_node (/src/bugs.c:7)"]);
        // Three times over: one problem, three reports.
        let log = parse(&ASAN.repeat(3));
        assert_eq!((log.reports, log.issues.len(), log.issues[0].count), (3, 1, 3));
    }

    #[test]
    fn leaks_from_the_same_place_are_one_and_their_bytes_add_up() {
        let log = parse(LSAN);
        assert_eq!(log.reports, 1, "LeakSanitizer's one report, of three leaks");
        assert_eq!(log.issues.len(), 2, "{:#?}", log.issues);
        let direct = &log.issues[0];
        assert_eq!((direct.kind.as_str(), direct.count, direct.bytes), ("Indirect leak", 1, 48), "biggest first");
        assert_eq!((log.issues[1].kind.as_str(), log.issues[1].count, log.issues[1].bytes), ("Direct leak", 2, 32));
        assert_eq!(log.issues[1].at().unwrap().func, "make_node");
        assert!(log.issues.iter().all(Issue::leak));
    }

    #[test]
    fn thread_memory_and_undefined_behaviour_reports_are_read_too() {
        let t = parse(TSAN);
        assert_eq!(t.issues.len(), 1);
        let race = &t.issues[0];
        assert_eq!((race.kind.as_str(), race.detail.as_str()), ("data race", "Read of size 4 by thread T2"));
        assert_eq!(race.at().unwrap().place().as_deref(), Some("/src/bugs.c:11"));
        assert_eq!(race.stacks[0].frames[1].module.as_deref(), Some("libtsan.so.2"));
        assert_eq!(race.others(), ["previous write: bump (/src/bugs.c:11)", "Thread T2 created: main (/src/bugs.c:17)"]);
        assert!(race.stacks.iter().any(|s| s.title.starts_with("Location is global 'counter'") && s.frames.is_empty()));
        let u = parse(UBSAN);
        assert_eq!(u.issues.len(), 2, "two places");
        let first = &u.issues[0];
        assert_eq!((first.tool, first.kind.as_str()), (Tool::Ubsan, "signed integer overflow"));
        assert_eq!(first.detail, "2147483647 + 1 cannot be represented in type 'int'");
        assert_eq!(first.at().unwrap().place().as_deref(), Some("bugs.c:9:39"), "UBSan's own line and column");
        assert_eq!(first.stacks[0].frames.len(), 2);
        let m = parse(MSAN);
        assert_eq!(m.issues.len(), 1);
        assert_eq!(m.issues[0].kind, "use-of-uninitialized-value");
        assert_eq!(m.issues[0].at().unwrap().place().as_deref(), Some("/src/uninit.c:3:27"));
        assert_eq!(m.issues[0].others(), ["allocated: main (/src/uninit.c:4:27)"]);
        // All of them in one log, worst first.
        let all = parse(&[LSAN, UBSAN, ASAN, TSAN, MSAN].concat());
        let kinds: Vec<&str> = all.issues.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(kinds, ["heap-use-after-free", "data race", "use-of-uninitialized-value", "signed integer overflow", "signed integer overflow", "Indirect leak", "Direct leak"]);
    }

    #[test]
    fn valgrind_errors_and_leaks_are_read() {
        let log = parse(MEMCHECK);
        assert_eq!(log.issues.len(), 2, "{:#?}", log.issues);
        let r = &log.issues[0];
        assert_eq!((r.tool, r.kind.as_str(), r.detail.as_str()), (Tool::Memcheck, "Invalid read", "size 4"));
        assert_eq!(r.at().unwrap().said(), "use_after_free (bugs.c:8)");
        assert_eq!(r.stacks.len(), 3);
        assert_eq!(r.others(), ["freed: use_after_free (bugs.c:8)", "allocated: make_node (bugs.c:7)"]);
        let leak = &log.issues[1];
        assert_eq!((leak.kind.as_str(), leak.bytes, leak.detail.as_str()), ("definitely lost", 32, "32 bytes in 1 block"));
        assert!(!leak.stacks[0].frames[3].own, "(below main)");
        let broken = parse("==1== Memcheck, a memory error detector\nvalgrind:  Fatal error at startup: a function redirection\n");
        assert!(broken.issues.is_empty() && broken.note.as_deref().is_some_and(|n| n.contains("couldn't start")));
    }

    #[test]
    fn claude_hears_the_problems_short_and_paths_are_shortened() {
        let mut log = parse(&[ASAN, ASAN, LSAN].concat());
        log.path = "~/run/asan.log".into();
        log.shorten(Path::new("/src"));
        let said = log.reply();
        assert!(said.starts_with("Shown to the user: ~/run/asan.log: 3 reports, 3 distinct problems (ASan, LSan)."), "{said}");
        assert!(said.contains("\n1. ASan heap-use-after-free ×2: READ of size 4 thread T0, at use_after_free (bugs.c:8); freed: use_after_free (bugs.c:8); allocated: make_node (bugs.c:7)"), "{said}");
        assert!(said.contains("\n3. LSan Direct leak ×2, 32 bytes, at make_node (bugs.c:7)"), "{said}");
        assert!(parse("all fine\n").reply().starts_with("No sanitizer"));
    }

    #[test]
    fn a_log_and_the_numbered_logs_beside_it_are_read() {
        let d = std::env::temp_dir().join(format!("crud-sanlog-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("asan.101"), ASAN).unwrap();
        std::fs::write(d.join("asan.102"), ASAN).unwrap();
        std::fs::write(d.join("asan.txt"), "not this one").unwrap();
        let (text, cut) = read(&d.join("asan"), None, true).unwrap();
        assert!(!cut);
        assert_eq!(parse(&text).reports, 2);
        assert!(read(&d.join("nothing"), None, true).unwrap_err().starts_with("Not found"));
        let (said, bad, log) = run(&serde_json::json!({"path": d.join("asan.101").to_string_lossy()}), &d, None);
        assert!(!bad && said.contains("1 report,") && log.is_some(), "{said}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_panel_lists_the_problems_opens_one_and_its_places_click() {
        let mut log = parse(&[ASAN, ASAN, LSAN].concat());
        log.path = "~/run/asan.log".into();
        let shown = Shown::new(log);
        let mut f = crate::desk::test_fonts();
        let look = crate::desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let draw = |f: &mut crate::fonts::Fonts| {
            let mut d = crate::desk::Desk::new(f, look, 1.0);
            let mut hits: Vec<(crate::desk::Rect, crate::panel::Act)> = Vec::new();
            let h = lay(&mut d, &shown, 0.0, 0.0, 900.0, None, &mut |r, a| hits.push((r, a)));
            let texts: Vec<String> = d.ops.iter().filter_map(|o| if let crate::desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect();
            (h, texts, hits)
        };
        let (shut, t, hits) = draw(&mut f);
        for want in ["ASan", "LSan", "Show stacks", "heap-use-after-free", "×2", "use_after_free", "/src/bugs.c:8", "freed", "allocated", "make_node"] {
            assert!(t.iter().any(|s| s == want), "{want} in {t:?}");
        }
        let said = t.join(" ");
        assert!(said.contains("Errors 3 problems in 3 reports") && said.contains("80 bytes leaked"), "{said}");
        // A leak's bar starts shut, with where it was made in short; a click opens it.
        assert!(t.iter().any(|s| s == "make_node  bugs.c:7"), "{t:?}");
        act(&shown, crate::panel::Act::Fold(1));
        let (leak_open, _, _) = draw(&mut f);
        assert!(leak_open > shut + 30.0, "{leak_open} vs {shut}");
        act(&shown, crate::panel::Act::Fold(1));
        assert!(hits.iter().any(|(_, a)| *a == crate::panel::Act::Stacks));
        let at = hits.iter().find(|(_, a)| matches!(a, crate::panel::Act::Place(0, 0, _))).expect("the place where it happened opens").0;
        assert!(
            matches!(hits.iter().find(|(r, _)| r.contains(at.x + at.w / 2.0, at.y + at.h / 2.0)).map(|h| h.1), Some(crate::panel::Act::Place(0, 0, _))),
            "its link is clicked, not the rows round it"
        );
        // Its stacks open: every frame, and taller.
        act(&shown, crate::panel::Act::Open(0));
        let (open, t, _) = draw(&mut f);
        assert!(open > shut + 100.0, "{open} vs {shut}");
        assert!(t.iter().any(|s| s == "__libc_start_main") && t.iter().any(|s| s == "#2"), "{t:?}");
        let blocks = vec![];
        let h = crate::panel::Hit { r: crate::desk::Rect::new(0.0, 0.0, 1.0, 1.0), block: 0, act: crate::panel::Act::Place(0, 0, 0) };
        assert!(crate::panel::place(&blocks, &h, Path::new("/")).is_none(), "no block, nothing to open");
        assert_eq!(shown.log.issues[0].frame(0, 0).map(|f| f.func.as_str()), Some("use_after_free"));
    }
}
