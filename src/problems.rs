//! show_problems: what a build, a check or a test run said was wrong, read from its log.
//! Compilers' errors and warnings (gcc, clang, rustc and clippy, Go, TypeScript, .NET, mypy),
//! linkers' (ld, gold, lld, mold), make's, ninja's, Meson's, CMake's and Autotools' failures,
//! failed tests (cargo test, go test, pytest, Pester), Python's tracebacks and PowerShell's errors.
//! A PowerShell script given instead of a log is checked (pwsh.rs). The same problem said again
//! (a header's warning in each file that includes it) is one, with a count; each keeps the code
//! and notes the tool printed with it, and its place, to open.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde_json::Value;

use crate::copy::{self, Clip};
use crate::panel::Act;

mod pwsh;

pub const TOOL: &str = "mcp__crud__show_problems";
/// A log's bytes read at most.
const MOST_BYTES: u64 = 64 << 20;
/// Problems read at most (repeats included), and the lines kept with each.
const MOST_READ: usize = 50_000;
const MOST_LINES: usize = 60;
/// What Claude hears at most: errors in full, warnings in short.
const MOST_ERRORS_TOLD: usize = 30;
const MOST_WARNINGS_TOLD: usize = 12;
/// The log's last lines, shown when nothing in it was a problem.
const TAIL: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sev {
    Error,
    Warning,
    Note,
}

impl Sev {
    pub fn word(self) -> &'static str {
        match self {
            Sev::Error => "error",
            Sev::Warning => "warning",
            Sev::Note => "note",
        }
    }
}

/// Who said it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Gcc,
    Clang,
    /// A C or C++ compiler that didn't say which.
    Cc,
    Rust,
    Clippy,
    Ld,
    Lld,
    Mold,
    Make,
    Ninja,
    Meson,
    Cmake,
    Autotools,
    Go,
    Python,
    Pytest,
    RustTests,
    GoTests,
    TypeScript,
    Dotnet,
    /// PowerShell's own errors (its parser's; a run's), and commands and parameters not found.
    PowerShell,
    ScriptAnalyzer,
    Pester,
    /// What Microsoft Graph's commands need (Find-MgGraphCommand's).
    Graph,
    Other,
}

impl Tool {
    pub fn short(self) -> &'static str {
        match self {
            Tool::Gcc => "gcc",
            Tool::Clang => "clang",
            Tool::Cc => "C/C++",
            Tool::Rust => "rustc",
            Tool::Clippy => "clippy",
            Tool::Ld => "ld",
            Tool::Lld => "lld",
            Tool::Mold => "mold",
            Tool::Make => "make",
            Tool::Ninja => "ninja",
            Tool::Meson => "Meson",
            Tool::Cmake => "CMake",
            Tool::Autotools => "Autotools",
            Tool::Go => "Go",
            Tool::Python => "Python",
            Tool::Pytest => "pytest",
            Tool::RustTests => "cargo test",
            Tool::GoTests => "go test",
            Tool::TypeScript => "TypeScript",
            Tool::Dotnet => ".NET",
            Tool::PowerShell => "PowerShell",
            Tool::ScriptAnalyzer => "PSScriptAnalyzer",
            Tool::Pester => "Pester",
            Tool::Graph => "Microsoft Graph",
            Tool::Other => "",
        }
    }
    /// What problems in no file are listed under.
    fn heading(self) -> &'static str {
        match self {
            Tool::Ld | Tool::Lld | Tool::Mold => "Linking",
            Tool::Make => "make",
            Tool::Ninja => "ninja",
            Tool::Meson => "Meson",
            Tool::Cmake => "CMake",
            Tool::Autotools => "configure",
            Tool::RustTests | Tool::GoTests | Tool::Pytest | Tool::Pester => "Tests",
            Tool::PowerShell => "PowerShell",
            Tool::ScriptAnalyzer => "PSScriptAnalyzer",
            Tool::Graph => "Microsoft Graph",
            Tool::Rust | Tool::Clippy => "cargo",
            Tool::Gcc | Tool::Clang | Tool::Cc => "Compiler",
            Tool::Dotnet => ".NET",
            _ => "Build",
        }
    }
    fn linker(self) -> bool {
        matches!(self, Tool::Ld | Tool::Lld | Tool::Mold)
    }
    fn tests(self) -> bool {
        matches!(self, Tool::Pytest | Tool::RustTests | Tool::GoTests | Tool::Python | Tool::Pester)
    }
}

/// A place in a file: as given, then made absolute (from the folder the tool ran in), then
/// short (from the tab's folder) to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub file: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

impl Place {
    /// "file:line:col", as far as it's known.
    pub fn show(&self) -> String {
        match (self.line, self.col) {
            (Some(l), Some(c)) => format!("{}:{l}:{c}", self.file),
            (Some(l), None) => format!("{}:{l}", self.file),
            _ => self.file.clone(),
        }
    }
    /// "line:col" (or "line"): where in its file.
    pub fn short(&self) -> String {
        match (self.line, self.col) {
            (Some(l), Some(c)) => format!("{l}:{c}"),
            (Some(l), None) => l.to_string(),
            _ => String::new(),
        }
    }
}

/// A line kept with a problem: its code as the tool printed it (`code`), or a note; with the
/// place it names, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub place: Option<Place>,
    pub code: bool,
}

#[derive(Clone, Debug)]
pub struct Problem {
    pub sev: Sev,
    pub tool: Tool,
    /// Who said it, as shown: the tool's name ("gcc", "Meson"), or a program's own.
    pub by: String,
    pub msg: String,
    /// Its warning's flag, error's code or lint: "-Wunused-variable", "E0308", "clippy::len_zero".
    pub code: Option<String>,
    pub at: Option<Place>,
    /// Where it came from: "In function 'main'", "In file included from main.c:2", a test's name.
    pub context: Vec<Line>,
    pub lines: Vec<Line>,
    pub count: usize,
    /// One however many places say it (a linker's undefined symbol): each place one of its lines.
    by_msg: bool,
}

impl Problem {
    fn new(sev: Sev, tool: Tool, msg: impl Into<String>) -> Problem {
        Problem { sev, tool, by: tool.short().to_string(), msg: msg.into(), code: None, at: None, context: Vec::new(), lines: Vec::new(), count: 1, by_msg: false }
    }
    /// What a problem in no file is listed under.
    pub fn heading(&self) -> String {
        if matches!(self.tool, Tool::Other | Tool::Autotools) && !self.by.is_empty() { self.by.clone() } else { self.tool.heading().to_string() }
    }
    /// Its group: its file, else who said it.
    fn group(&self) -> String {
        self.file().map(str::to_string).unwrap_or_else(|| self.heading())
    }
    fn key(&self) -> String {
        if self.by_msg {
            return format!("{:?}|{}|{}", self.sev, self.tool.short(), self.msg);
        }
        format!("{:?}|{}|{}|{}", self.sev, self.at.as_ref().map(Place::show).unwrap_or_default(), self.msg, self.code.as_deref().unwrap_or(""))
    }
    /// Shown open, it shows more: its code, notes, where it came from, or all of a long message.
    pub fn opens(&self) -> bool {
        !self.lines.is_empty() || !self.context.is_empty()
    }
    /// The file it's in (as shown), if any.
    pub fn file(&self) -> Option<&str> {
        self.at.as_ref().map(|p| p.file.as_str())
    }
}

/// A log, read: its problems (errors first, a file's together, in its order).
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// The log's path, as shown.
    pub path: String,
    /// What was run ("make -j16"), as Claude said.
    pub title: String,
    pub problems: Vec<Problem>,
    /// Targets, crates or tests that failed.
    pub failed: Vec<String>,
    /// Who said what's in it, in order.
    pub tools: Vec<String>,
    /// More to know: where the full log is, -Werror, a log read only in part.
    pub notes: Vec<String>,
    /// Tests: passed, failed.
    pub tests: Option<(usize, usize)>,
    /// The log's last lines, when nothing in it was a problem.
    pub tail: Vec<String>,
    /// The command's exit status, as Claude said.
    pub exit: Option<i64>,
    /// Problems past MOST_READ, not read.
    pub more: usize,
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn n(k: usize, one: &str) -> String {
    format!("{k} {one}{}", plural(k))
}

impl Found {
    pub fn errors(&self) -> usize {
        self.problems.iter().filter(|p| p.sev == Sev::Error).count()
    }
    pub fn warnings(&self) -> usize {
        self.problems.iter().filter(|p| p.sev == Sev::Warning).count()
    }
    pub fn files(&self) -> usize {
        let mut seen: Vec<&str> = Vec::new();
        for f in self.problems.iter().filter_map(Problem::file) {
            if !seen.contains(&f) {
                seen.push(f);
            }
        }
        seen.len()
    }
    /// It failed: an error, a failed test or target, or a non-zero exit.
    pub fn failed_run(&self) -> bool {
        self.errors() > 0 || !self.failed.is_empty() || self.exit.is_some_and(|e| e != 0) || self.tests.is_some_and(|t| t.1 > 0)
    }
    /// What it's called: what was run, else the log's name.
    pub fn name(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.trim().to_string();
        }
        let f = self.path.rsplit('/').next().unwrap_or(&self.path);
        if f.is_empty() { "Build log".into() } else { f.to_string() }
    }
    /// "2 errors, 4 warnings in 3 files".
    pub fn counts(&self) -> String {
        let (e, w) = (self.errors(), self.warnings());
        let notes = self.problems.len() - e - w;
        let mut parts = Vec::new();
        if e > 0 {
            parts.push(n(e, "error"));
        }
        if w > 0 {
            parts.push(n(w, "warning"));
        }
        if notes > 0 {
            parts.push(n(notes, "note"));
        }
        if parts.is_empty() {
            return "no errors or warnings".into();
        }
        let files = self.files();
        let mut s = parts.join(", ");
        if files > 0 {
            s.push_str(&format!(" in {}", n(files, "file")));
        }
        s
    }
    fn tests_said(&self) -> Option<String> {
        self.tests.map(|(p, f)| if f > 0 { format!("{p} passed, {f} failed") } else { format!("{p} passed") })
    }

    /// Paths as the conversation shows them: under the tab's folder, from there (so a click finds
    /// them); else with ~ for home.
    pub fn shorten(&mut self, cwd: &Path) {
        let short = |p: &mut Place| {
            if p.file.starts_with('/') {
                let path = Path::new(&p.file);
                p.file = match path.strip_prefix(cwd) {
                    Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
                    _ => crate::config::tilde(path),
                };
            }
        };
        for pr in &mut self.problems {
            pr.at.iter_mut().for_each(short);
            pr.lines.iter_mut().chain(pr.context.iter_mut()).filter_map(|l| l.place.as_mut()).for_each(short);
        }
    }

    /// What Claude hears: the errors in full, the warnings in short, what failed.
    pub fn reply(&self) -> String {
        let names: Vec<&str> = self.tools.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
        let what = if names.is_empty() { self.name() } else { format!("{} ({})", self.name(), names.join(", ")) };
        let mut s = format!("Shown to the user: {what}: {}.", self.counts());
        if let Some(e) = self.exit.filter(|e| *e != 0) {
            s.push_str(&format!(" It exited with {e}."));
        }
        if !self.failed.is_empty() {
            let shown: Vec<&str> = self.failed.iter().take(12).map(String::as_str).collect();
            s.push_str(&format!(" Failed: {}{}.", shown.join(", "), if self.failed.len() > 12 { ", …" } else { "" }));
        }
        if let Some(t) = self.tests_said() {
            s.push_str(&format!(" Tests: {t}."));
        }
        for note in &self.notes {
            s.push(' ');
            s.push_str(note);
        }
        if self.more > 0 {
            s.push_str(&format!(" {} more past the first {MOST_READ} weren't read.", self.more));
        }
        if self.problems.is_empty() {
            if self.failed_run() {
                s.push_str(" Nothing in the log was recognised as an error.");
            }
            if !self.tail.is_empty() {
                s.push_str(" Its last lines:\n");
                s.push_str(&self.tail.join("\n"));
            }
            return s;
        }
        let errors: Vec<&Problem> = self.problems.iter().filter(|p| p.sev == Sev::Error).collect();
        if !errors.is_empty() {
            s.push_str("\nErrors:");
            for (k, p) in errors.iter().take(MOST_ERRORS_TOLD).enumerate() {
                s.push_str(&format!("\n{}. {}", k + 1, said(p)));
                for l in told_lines(p) {
                    s.push_str(&format!("\n   {l}"));
                }
            }
            if errors.len() > MOST_ERRORS_TOLD {
                s.push_str(&format!("\n… and {} more errors.", errors.len() - MOST_ERRORS_TOLD));
            }
        }
        let rest: Vec<&Problem> = self.problems.iter().filter(|p| p.sev != Sev::Error).collect();
        if !rest.is_empty() {
            let notes = rest.iter().filter(|p| p.sev == Sev::Note).count();
            let what = match notes {
                0 => "Warnings",
                n if n == rest.len() => "Notes",
                _ => "Warnings and notes",
            };
            s.push_str(&format!("\n{what}{}:", if errors.is_empty() { "" } else { ", in short" }));
            let mixed = notes > 0 && notes < rest.len();
            for p in rest.iter().take(MOST_WARNINGS_TOLD) {
                s.push_str(&format!("\n- {}{}", if mixed && p.sev == Sev::Note { "note: " } else { "" }, said(p)));
            }
            if rest.len() > MOST_WARNINGS_TOLD {
                // The rest by flag: what to turn off or fix in bulk.
                let mut by: Vec<(String, usize)> = Vec::new();
                for p in &rest[MOST_WARNINGS_TOLD..] {
                    let k = p.code.clone().unwrap_or_else(|| "other".into());
                    match by.iter_mut().find(|(c, _)| *c == k) {
                        Some(e) => e.1 += p.count,
                        None => by.push((k, p.count)),
                    }
                }
                by.sort_by_key(|a| std::cmp::Reverse(a.1));
                let list: Vec<String> = by.iter().take(8).map(|(c, k)| format!("{c} ×{k}")).collect();
                s.push_str(&format!("\n… and {} more ({}).", rest.len() - MOST_WARNINGS_TOLD, list.join(", ")));
            }
        }
        s.push_str("\nThey see each one with its code and notes, so there's no need to list them again.");
        s
    }
}

/// A problem in a line, for Claude: "src/main.c:7:13: message [-Wflag] ×2 (in function 'main')".
fn said(p: &Problem) -> String {
    let mut s = String::new();
    if let Some(a) = &p.at {
        s.push_str(&a.show());
        s.push_str(": ");
    }
    s.push_str(&p.msg);
    if let Some(c) = &p.code {
        s.push_str(&format!(" [{c}]"));
    }
    if p.count > 1 {
        s.push_str(&format!(" ×{}", p.count));
    }
    if let Some(c) = p.context.iter().find(|c| c.place.is_none() || p.tool.tests()) {
        s.push_str(&format!(" ({})", c.text.trim().trim_end_matches(':')));
    }
    s
}

/// The few lines with an error Claude needs to fix it: its notes and help; a test's values; a
/// linker's places.
fn told_lines(p: &Problem) -> Vec<String> {
    let mut out = Vec::new();
    for l in &p.lines {
        let t = l.text.trim();
        let wanted = if p.tool.tests() || p.tool.linker() {
            !t.is_empty() && !t.starts_with('^') && !t.chars().all(|c| matches!(c, '^' | '~' | ' ' | '|' | '-' | '+'))
        } else {
            !l.code && !t.is_empty() || t.starts_with("= help:") || t.starts_with("help:")
        };
        if wanted {
            let mut t = t.trim_start_matches("= ").to_string();
            if let Some(pl) = &l.place
                && !t.contains(pl.file.rsplit('/').next().unwrap_or(&pl.file))
                && p.at.as_ref() != Some(pl)
            {
                t.push_str(&format!(" ({})", pl.show()));
            }
            out.push(cut(&t, 300));
        }
        if out.len() == 4 {
            break;
        }
    }
    out
}

fn cut(s: &str, most: usize) -> String {
    if s.chars().count() <= most { s.to_string() } else { s.chars().take(most).collect::<String>() + "…" }
}

// ------------------------------------------------------------------------------- reading ---

/// The log as lines: colours and terminal escapes gone, a progress line its last state.
fn clean(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            let l = l.rsplit('\r').next().unwrap_or(l);
            strip_escapes(l).trim_end().to_string()
        })
        .collect()
}

/// `s` without its escape sequences: colours (CSI), links (OSC 8) and the rest.
fn strip_escapes(s: &str) -> String {
    if !s.contains('\x1b') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('[') => {
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = it.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        it.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// `p` from `base`, with `.` and `..` worked out (on its name: the disk isn't asked).
fn resolve(base: &Path, p: &str) -> String {
    if p.starts_with('<') || p.starts_with("~/") {
        return p.to_string();
    }
    let joined = if p.starts_with('/') { PathBuf::from(p) } else { base.join(p) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out.to_string_lossy().into_owned()
}

/// "file:line[:col]: rest" (bison's "file:line.col-line.col: rest" too): the file, line,
/// column and the rest. A line ending at its place ("tmpl.cpp:4:86:") has an empty rest.
fn gnu_place(l: &str) -> Option<(&str, u32, Option<u32>, &str)> {
    if l.starts_with(char::is_whitespace) {
        return None;
    }
    let mut k = 0;
    while let Some(off) = l[k..].find(':') {
        let c = k + off;
        let file = &l[..c];
        if file.is_empty() || file.contains(':') || file.contains("] ") || file.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits = l[c + 1..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            k = c + 1;
            if l[k..].starts_with(' ') || l[k..].starts_with('(') {
                return None;
            }
            continue;
        }
        let line: u32 = l[c + 1..c + 1 + digits].parse().ok()?;
        let mut j = c + 1 + digits;
        let mut col = None;
        if l[j..].starts_with(':') || l[j..].starts_with('.') {
            let s = j + 1;
            let e = s + l[s..].bytes().take_while(u8::is_ascii_digit).count();
            if e > s && (l[e..].starts_with(':') || l[e..].starts_with('-')) {
                col = l[s..e].parse().ok();
                j = e;
            }
        }
        if l[j..].starts_with('-') {
            j += 1 + l[j + 1..].bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
        }
        if let Some(rest) = l[j..].strip_prefix(": ") {
            return Some((file, line, col, rest));
        }
        if &l[j..] == ":" {
            return Some((file, line, col, ""));
        }
        return None;
    }
    None
}

/// What a diagnostic says it is: its severity and the message after the word.
fn kind_of(rest: &str) -> Option<(Sev, &str)> {
    const KINDS: [(&str, Sev); 14] = [
        ("fatal error: ", Sev::Error),
        ("error: ", Sev::Error),
        ("internal compiler error: ", Sev::Error),
        ("sorry, unimplemented: ", Sev::Error),
        ("warning: ", Sev::Warning),
        ("note: ", Sev::Note),
        ("remark: ", Sev::Note),
        ("ERROR: ", Sev::Error),
        ("WARNING: ", Sev::Warning),
        ("DEPRECATION: ", Sev::Warning),
        ("Error: ", Sev::Error),
        ("Warning: ", Sev::Warning),
        ("error[", Sev::Error),
        ("warning[", Sev::Warning),
    ];
    for (w, s) in KINDS {
        if let Some(m) = rest.strip_prefix(w) {
            // mypy's "error: … [code]" and Rust's "error[E0308]: …" alike.
            if w.ends_with('[') {
                let e = m.find("]: ")?;
                return Some((s, &rest[w.len() - 1..w.len() + e + 3]));
            }
            return Some((s, m));
        }
    }
    None
}

/// A message's flag at its end, taken off: "… [-Wunused-variable]", clang's "[-Werror,-Wx]",
/// mypy's "…  [name-defined]".
fn split_code(msg: &str) -> (String, Option<String>) {
    let m = msg.trim_end();
    if let Some(inner) = m.strip_suffix(']')
        && let Some(at) = inner.rfind(" [")
    {
        let code = &inner[at + 2..];
        let flag = code.starts_with('-') && !code.contains(' ');
        let mypy = inner[..at].ends_with(' ') && !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit());
        if flag || mypy {
            return (inner[..at].trim_end().to_string(), Some(code.to_string()));
        }
    }
    (m.to_string(), None)
}

/// Who's file it is, by its name.
fn tool_for(file: &str) -> Tool {
    let name = file.rsplit('/').next().unwrap_or(file);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match name {
        "meson.build" | "meson.options" | "meson_options.txt" => return Tool::Meson,
        "CMakeLists.txt" => return Tool::Cmake,
        "Makefile" | "makefile" | "GNUmakefile" => return Tool::Make,
        "configure.ac" | "configure.in" | "Makefile.am" | "configure" => return Tool::Autotools,
        _ => {}
    }
    match ext.as_str() {
        "cmake" => Tool::Cmake,
        "mk" => Tool::Make,
        "m4" | "am" => Tool::Autotools,
        "rs" => Tool::Rust,
        "go" => Tool::Go,
        "py" | "pyi" => Tool::Python,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" => Tool::TypeScript,
        "cs" | "vb" | "fs" | "csproj" | "vbproj" | "fsproj" | "props" | "targets" | "sln" => Tool::Dotnet,
        _ => Tool::Cc,
    }
}

/// " --> src/main.rs:4:20" (and "::: src/x.rs:3:5"): Rust's place line.
fn rust_arrow(l: &str) -> Option<(&str, u32, Option<u32>)> {
    let t = l.trim_start();
    let rest = t.strip_prefix("--> ").or_else(|| t.strip_prefix("::: "))?;
    let (file, line, col, tail) = gnu_place(&format!("{rest}:")).map(|(f, l, c, r)| (f.to_string(), l, c, r.to_string()))?;
    if !tail.is_empty() {
        return None;
    }
    let at = rest.find(&file)?;
    Some((&rest[at..at + file.len()], line, col))
}

/// Rust's (and cargo's) "error[E0308]: msg" / "warning: msg": severity, code, message.
fn rust_head(l: &str) -> Option<(Sev, Option<&str>, &str)> {
    let (sev, rest) = match l.strip_prefix("error") {
        Some(r) => (Sev::Error, r),
        None => (Sev::Warning, l.strip_prefix("warning")?),
    };
    if let Some(r) = rest.strip_prefix('[') {
        let e = r.find("]: ")?;
        return Some((sev, Some(&r[..e]), &r[e + 3..]));
    }
    Some((sev, None, rest.strip_prefix(": ")?))
}

/// Cargo's and rustc's words about the build as a whole, not a problem in it.
fn rust_summary(msg: &str) -> bool {
    msg.starts_with("aborting due to")
        || msg.starts_with("could not compile")
        || msg.starts_with("test failed, to rerun")
        || msg.starts_with("could not document")
        || msg.ends_with("warning emitted")
        || msg.ends_with("warnings emitted")
        || (msg.contains(" generated ") && msg.contains(" warning"))
        || msg.starts_with("build failed")
}

/// A line under a source line marking where (carets, tildes, a fix-it's pluses).
fn carets(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty() && t.contains(['^', '~']) && t.chars().all(|c| matches!(c, '^' | '~' | ' ' | '|' | '-' | '+' | '_' | '0'..='9'))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    None,
    /// gcc's and clang's: indented lines and notes.
    Gnu,
    /// rustc's: everything to the blank line.
    Rust,
    /// CMake's: indented lines and blank ones.
    Cmake,
    /// lld's and mold's ">>>" lines.
    Linker,
    Python,
    Pytest,
    RustTest,
    GoTest,
    /// Unindented lines to the blank one (Meson's code and caret).
    Lines,
    /// pwsh 7's error view: "Line |", the line, its marks, the message.
    Pwsh,
    /// PowerShell's older one: "+ the line", "+ ~~~", "+ FullyQualifiedErrorId : …".
    PwshNormal,
    /// A failed Pester test's message and places (indented under its "[-]").
    Pester,
}

struct Parser {
    base: PathBuf,
    /// make's "Entering directory" ones, inside each other.
    dirs: Vec<PathBuf>,
    ninja: Option<PathBuf>,
    out: Vec<Problem>,
    cur: Option<usize>,
    mode: Mode,
    /// For the next problem: where it came from.
    ctx: Vec<Line>,
    /// Failed targets: make's depth (ninja's: none), and the target.
    targets: Vec<(Option<u32>, String)>,
    failed: Vec<String>,
    tests_failed: Vec<(String, String)>,
    seen: Vec<Tool>,
    notes: Vec<String>,
    tests: Option<(usize, usize)>,
    /// configure's or Meson's last check ("checking for main in -lfoo... no").
    check: Option<String>,
    loose: Vec<String>,
    linker_failed: Option<Tool>,
    meson: bool,
    rusty: bool,
    dotnet_done: bool,
    /// Signs of the C compiler: clang's, gcc's.
    clang: usize,
    gcc: usize,
    workspace: Option<String>,
    more: usize,
    /// A Python traceback's: the last frame's place, and the program's own last one.
    py_at: (Option<Place>, Option<Place>),
    py_lines: Vec<Line>,
    test: String,
    /// gcc's "main.c: In function 'main':": for the problems in that file after it.
    func: Option<(String, Line)>,
    /// bfd's "in function `main'": for the references after it.
    ld_func: Option<String>,
    /// A failed Pester test's "[-]": how far in it is (what's under it is further in).
    pester_in: usize,
}

impl Parser {
    fn new(base: &Path) -> Parser {
        Parser {
            base: base.to_path_buf(),
            dirs: Vec::new(),
            ninja: None,
            out: Vec::new(),
            cur: None,
            mode: Mode::None,
            ctx: Vec::new(),
            targets: Vec::new(),
            failed: Vec::new(),
            tests_failed: Vec::new(),
            seen: Vec::new(),
            notes: Vec::new(),
            tests: None,
            check: None,
            loose: Vec::new(),
            linker_failed: None,
            meson: false,
            rusty: false,
            dotnet_done: false,
            clang: 0,
            gcc: 0,
            workspace: None,
            more: 0,
            py_at: (None, None),
            py_lines: Vec::new(),
            test: String::new(),
            func: None,
            ld_func: None,
            pester_in: 0,
        }
    }

    /// The folder relative paths start from now.
    fn dir(&self) -> &Path {
        self.dirs.last().or(self.ninja.as_ref()).unwrap_or(&self.base)
    }

    fn place(&self, file: &str, line: Option<u32>, col: Option<u32>) -> Place {
        Place { file: resolve(self.dir(), file), line, col }
    }

    fn saw(&mut self, t: Tool) {
        if t != Tool::Other && !self.seen.contains(&t) {
            self.seen.push(t);
        }
    }

    /// A new problem; what comes after it is its own.
    fn push(&mut self, sev: Sev, tool: Tool, msg: &str, code: Option<String>, at: Option<Place>) {
        let mut context = std::mem::take(&mut self.ctx);
        if self.out.len() >= MOST_READ {
            self.more += 1;
            self.cur = None;
            return;
        }
        if sev == Sev::Error
            && matches!(tool, Tool::Autotools | Tool::Meson)
            && let Some(c) = self.check.take()
        {
            context.push(Line { text: c, place: None, code: false });
        }
        if let (Some((file, line)), Some(a)) = (&self.func, &at)
            && *file == a.file
            && !context.contains(line)
        {
            context.insert(0, line.clone());
        }
        self.saw(tool);
        let mut p = Problem::new(sev, tool, msg.trim());
        p.code = code;
        p.at = at;
        p.context = context;
        self.out.push(p);
        self.cur = Some(self.out.len() - 1);
    }

    fn add(&mut self, text: &str, place: Option<Place>, code: bool) {
        let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) else { return };
        match p.lines.len() {
            n if n < MOST_LINES => p.lines.push(Line { text: text.to_string(), place, code }),
            n if n == MOST_LINES => p.lines.push(Line { text: "…".into(), place: None, code: true }),
            _ => {}
        }
    }

    fn line(&mut self, all: &[String], i: usize) {
        let l = all[i].as_str();
        let keep = match self.mode {
            Mode::None => false,
            Mode::Gnu => self.gnu_more(all, i),
            Mode::Rust => self.rust_more(l),
            Mode::Cmake => self.cmake_more(l),
            Mode::Linker => self.linker_more(l),
            Mode::Python => self.python_more(l),
            Mode::Pytest => self.pytest_more(l),
            Mode::RustTest => self.rust_test_more(l),
            Mode::GoTest => self.go_test_more(l),
            Mode::Pwsh => self.pwsh_more(l),
            Mode::PwshNormal => self.pwsh_normal_more(l),
            Mode::Pester => self.pester_more(l),
            Mode::Lines => {
                if !l.trim().is_empty() {
                    self.add(l, None, true);
                    true
                } else {
                    false
                }
            }
        };
        if keep {
            return;
        }
        self.mode = Mode::None;
        self.fresh(all, i);
    }

    /// A line that isn't more of what came before.
    fn fresh(&mut self, all: &[String], i: usize) {
        let l = all[i].as_str();
        let next = all.get(i + 1).map(String::as_str).unwrap_or("");
        if l.trim().is_empty() {
            return;
        }
        if l.starts_with("{\"reason\":") && self.cargo_json(l) {
            return;
        }
        if self.pwsh_line(all, i) {
            return;
        }
        if self.linker_line(l) || self.build_line(l) || self.test_line(l) {
            return;
        }
        // Where the next problem comes from (gcc's).
        if let Some(rest) = l.strip_prefix("In file included from ") {
            self.ctx.clear();
            self.ctx_place("included from", rest);
            return;
        }
        if l.starts_with(char::is_whitespace) {
            let t = l.trim_start();
            if !self.ctx.is_empty() {
                if let Some(rest) = t.strip_prefix("from ") {
                    self.ctx_place("included from", rest);
                } else {
                    self.ctx.push(Line { text: l.to_string(), place: None, code: true });
                }
            }
            return;
        }
        if let Some((file, what)) = l.split_once(": ")
            && !file.contains(' ')
            && (what.starts_with("In ") || what.starts_with("At top level") || what.starts_with("At global scope"))
            && what.ends_with(':')
        {
            if what.starts_with("In function") || what.starts_with("In member function") {
                self.gcc += 1;
            }
            let line = Line { text: what.trim_end_matches(':').to_string(), place: None, code: false };
            // (An instantiation is where what follows is, as a function is.)
            if what.starts_with("At ") {
                self.func = None;
            } else {
                self.func = Some((resolve(self.dir(), file), line));
            }
            return;
        }
        // Rust's.
        if let Some((sev, code, msg)) = rust_head(l) {
            let arrow = rust_arrow(next);
            if arrow.is_some() || (self.rusty && !rust_summary(msg)) {
                let at = arrow.map(|(f, ln, c)| self.place(f, Some(ln), c));
                let ws = self.workspace.clone();
                let at = match (at, ws) {
                    (Some(_), Some(root)) if arrow.is_some_and(|a| !a.0.starts_with('/')) => arrow.map(|(f, ln, c)| Place { file: resolve(Path::new(&root), f), line: Some(ln), col: c }),
                    (at, _) => at,
                };
                self.push(sev, Tool::Rust, msg, code.map(str::to_string), at);
                self.mode = Mode::Rust;
                return;
            }
            if let Some(name) = msg.strip_prefix("could not compile `") {
                let name = name.split('`').next().unwrap_or(name);
                self.failed.push(name.to_string());
                return;
            }
            if rust_summary(msg) {
                return;
            }
        }
        // gcc's, clang's and everything that writes as they do.
        if let Some((file, ln, col, rest)) = gnu_place(l) {
            if let Some((sev, msg)) = kind_of(rest) {
                let tool = if self.meson && tool_for(file) == Tool::Cc && file.ends_with(".build") { Tool::Meson } else { tool_for(file) };
                let at = self.place(file, Some(ln), col);
                if sev == Sev::Note {
                    self.add(&format!("note: {msg}"), Some(at), false);
                    return;
                }
                let (msg, code) = split_code(msg);
                let (code, msg) = match (code, tool) {
                    (None, Tool::Rust) if msg.starts_with('[') => {
                        let e = msg.find("]: ").unwrap_or(0);
                        (Some(msg[1..e].to_string()), msg[e + 3..].to_string())
                    }
                    (c, _) => (c, msg),
                };
                self.push(sev, tool, &msg, code, Some(at));
                self.mode = if tool == Tool::Meson { Mode::Lines } else { Mode::Gnu };
                return;
            }
            let t = rest.trim_start();
            if t.starts_with("required from") || t.starts_with("recursively required") || t.starts_with("required by") || t.starts_with("in ") && rest.starts_with("  ") {
                self.gcc += 1;
                let at = self.place(file, Some(ln), col);
                self.ctx.push(Line { text: t.to_string(), place: Some(at), code: false });
                return;
            }
            if file.ends_with(".go") && !rest.is_empty() {
                let at = self.place(file, Some(ln), col);
                self.push(Sev::Error, Tool::Go, rest, None, Some(at));
                return;
            }
            if file.ends_with(".py") && !rest.is_empty() {
                // A Python warning ("x.py:3: DeprecationWarning: …"), or ruff's "x.py:3:5: F841 …".
                let word = rest.split(':').next().unwrap_or("");
                if word.ends_with("Warning") && !word.contains(' ') {
                    let at = self.place(file, Some(ln), col);
                    self.push(Sev::Warning, Tool::Python, rest, None, Some(at));
                    return;
                }
                if let Some((code, msg)) = rest.split_once(' ')
                    && code.len() <= 7
                    && code.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && code.chars().any(|c| c.is_ascii_digit())
                    && code.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    let at = self.place(file, Some(ln), col);
                    self.push(Sev::Warning, Tool::Python, msg, Some(code.to_string()), Some(at));
                    return;
                }
            }
        }
        // tsc's and MSBuild's "file(line,col): error CODE: msg"; tsc's pretty "file:l:c - error TS…".
        if self.paren_line(l) {
            return;
        }
        // Checks before an error (configure's, Meson's).
        if l.starts_with("checking ") && l.contains("... ") {
            self.check = Some(l.to_string());
            return;
        }
        if self.meson && l.contains(" found: NO") {
            self.check = Some(l.split("  (").next().unwrap_or(l).to_string());
            return;
        }
        for (w, sev) in [("ERROR: ", Sev::Error), ("WARNING: ", Sev::Warning), ("DEPRECATION: ", Sev::Warning)] {
            if self.meson
                && let Some(msg) = l.strip_prefix(w)
            {
                self.push(sev, Tool::Meson, msg, None, None);
                return;
            }
        }
        if let Some(at) = l.strip_prefix("A full log can be found at ") {
            self.notes.push(format!("Meson's full log: {}.", crate::config::tilde(Path::new(at.trim_end_matches('.')))));
            return;
        }
        if l == "Build FAILED." || l == "Build succeeded." {
            self.dotnet_done = true;
            return;
        }
        if l.ends_with(" generated.") && (l.contains(" warning") || l.contains(" error")) {
            self.clang += 1;
            return;
        }
        for w in ["error: ", "fatal error: ", "fatal: ", "ERROR: ", "Error: ", "FATAL: "] {
            if let Some(msg) = l.strip_prefix(w) {
                self.loose.push(msg.to_string());
                return;
            }
        }
        // A program that crashed, as the shell says it.
        if ["Segmentation fault", "Aborted", "Bus error", "Illegal instruction", "Floating point exception", "Killed"].iter().any(|w| l.starts_with(w)) {
            self.loose.push(l.to_string());
            return;
        }
        self.ctx.clear();
    }

    /// A note naming a place ("from tmpl.cpp:1:"), on the problem now.
    fn note_place(&mut self, what: &str, rest: &str) {
        let rest = rest.trim_end_matches([',', ':']);
        let (file, line) = match rest.rsplit_once(':') {
            Some((f, l)) if l.bytes().all(|b| b.is_ascii_digit()) && !l.is_empty() => (f, l.parse().ok()),
            _ => (rest, None),
        };
        let at = self.place(file, line, None);
        self.add(what, Some(at), false);
    }

    fn ctx_place(&mut self, what: &str, rest: &str) {
        let rest = rest.trim_end_matches([',', ':']);
        let (file, line) = match rest.rsplit_once(':') {
            Some((f, l)) if l.bytes().all(|b| b.is_ascii_digit()) && !l.is_empty() => (f, l.parse().ok()),
            _ => (rest, None),
        };
        let at = self.place(file, line, None);
        self.ctx.push(Line { text: what.to_string(), place: Some(at), code: false });
    }

    /// More of gcc's or clang's problem: its code, its notes, and gcc 16's nested ones.
    fn gnu_more(&mut self, all: &[String], i: usize) -> bool {
        let l = all[i].as_str();
        let next = all.get(i + 1).map(String::as_str).unwrap_or("");
        if l.trim().is_empty() {
            return false;
        }
        if l.starts_with(char::is_whitespace) {
            let t = l.trim_start();
            // An include chain inside the notes: "from tmpl.cpp:1:".
            if let Some(r) = t.strip_prefix("from ")
                && r.ends_with([':', ','])
            {
                self.note_place("included from", r);
                return true;
            }
            // gcc 16's place on a line of its own ("tmpl.cpp:4:86:").
            if let Some((file, ln, col, "")) = gnu_place(t) {
                let at = self.place(file, Some(ln), col);
                self.add(&at.show(), Some(at), false);
                return true;
            }
            let bullet = t.starts_with('•') || t.starts_with('◦') || t.starts_with('▪');
            let gutter = t.split_once('|').is_some_and(|(g, _)| g.trim().bytes().all(|b| b.is_ascii_digit()));
            self.add(if bullet { t } else { l }, None, !bullet || gutter);
            return true;
        }
        // A note (with its place, or without).
        if let Some((file, ln, col, rest)) = gnu_place(l)
            && let Some((Sev::Note, msg)) = kind_of(rest)
        {
            let at = self.place(file, Some(ln), col);
            self.add(&format!("note: {msg}"), Some(at), false);
            return true;
        }
        // gcc 16's include chain inside a problem's notes: indented lines follow its "from"s.
        if let Some(first) = l.strip_prefix("In file included from ") {
            let mut j = i + 1;
            while all.get(j).is_some_and(|x| x.trim_start().starts_with("from ") && x.starts_with(' ')) {
                j += 1;
            }
            if all.get(j).is_some_and(|x| x.starts_with(char::is_whitespace) && !x.trim().is_empty()) {
                self.note_place("included from", first);
                return true;
            }
            return false;
        }
        // Old clang's (and Meson's) code at the start of a line, its carets under it.
        if carets(next) && gnu_place(l).is_none() && rust_head(l).is_none() {
            self.add(l, None, true);
            return true;
        }
        false
    }

    /// More of a Rust problem, to the blank line.
    fn rust_more(&mut self, l: &str) -> bool {
        if l.trim().is_empty() {
            return false;
        }
        if let Some((f, ln, c)) = rust_arrow(l) {
            let at = match &self.workspace {
                Some(root) if !f.starts_with('/') => Place { file: resolve(Path::new(root), f), line: Some(ln), col: c },
                _ => self.place(f, Some(ln), c),
            };
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
                && p.at.is_none()
            {
                p.at = Some(at);
                return true;
            }
            if l.trim_start().starts_with("-->") && self.cur.and_then(|k| self.out.get(k)).is_some_and(|p| p.lines.is_empty()) {
                return true;
            }
            self.add(l, Some(at), true);
            return true;
        }
        let note = l.starts_with("help:") || l.starts_with("note:");
        self.add(l, None, !note);
        true
    }

    /// cargo's --message-format=json: a compiler message, or a line of the build.
    fn cargo_json(&mut self, l: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(l) else { return false };
        if v.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            if v.get("reason").and_then(Value::as_str) == Some("build-finished") && v.get("success") == Some(&Value::Bool(false)) {
                self.saw(Tool::Rust);
            }
            return true;
        }
        let m = &v["message"];
        let sev = match m["level"].as_str().unwrap_or("") {
            "error" | "error: internal compiler error" => Sev::Error,
            "warning" => Sev::Warning,
            _ => return true,
        };
        let msg = m["message"].as_str().unwrap_or("");
        if rust_summary(msg) {
            return true;
        }
        let code = m["code"]["code"].as_str().map(str::to_string);
        let spans = m["spans"].as_array().cloned().unwrap_or_default();
        let span = spans.iter().find(|s| s["is_primary"] == Value::Bool(true)).or(spans.first());
        // Spans name files from the workspace's root: the target's own file, less that name.
        let src = v["target"]["src_path"].as_str().unwrap_or("");
        let at = span.map(|s| {
            let f = s["file_name"].as_str().unwrap_or("");
            if !f.starts_with('/')
                && self.workspace.is_none()
                && let Some(first) = f.split('/').next()
                && let Some(pos) = src.find(&format!("/{first}/"))
            {
                self.workspace = Some(src[..pos].to_string());
            }
            let root = self.workspace.clone().map(PathBuf::from).unwrap_or_else(|| self.dir().to_path_buf());
            Place { file: resolve(&root, f), line: s["line_start"].as_u64().map(|x| x as u32), col: s["column_start"].as_u64().map(|x| x as u32) }
        });
        let tool = if code.as_deref().is_some_and(|c| c.starts_with("clippy::")) { Tool::Clippy } else { Tool::Rust };
        self.push(sev, tool, msg, code, at);
        // Its code and notes, as rustc showed them (less the line saying what it is, and where).
        let rendered = m["rendered"].as_str().unwrap_or("").to_string();
        let mut first_arrow = true;
        for r in clean(&rendered).iter().skip(1) {
            if r.trim().is_empty() {
                continue;
            }
            if first_arrow && rust_arrow(r).is_some() {
                first_arrow = false;
                continue;
            }
            self.rust_more(r);
        }
        self.mode = Mode::None;
        true
    }

    /// make's, ninja's, CMake's, Autotools' and the compiler driver's own lines.
    fn build_line(&mut self, l: &str) -> bool {
        // make: "make[2]: …", "make: …".
        if let Some((head, rest)) = l.split_once(": ")
            && let Some(level) = make_level(head)
        {
            self.saw(Tool::Make);
            if let Some(d) = rest.strip_prefix("Entering directory ") {
                let d = d.trim_matches(|c| c == '\'' || c == '`');
                let d = resolve(self.dir(), d);
                self.dirs.push(PathBuf::from(d));
                return true;
            }
            if rest.starts_with("Leaving directory ") {
                self.dirs.pop();
                return true;
            }
            if let Some(r) = rest.strip_prefix("*** [") {
                // "*** [Makefile:3: main.o] Error 1" (older: "*** [main.o] Error 1").
                if let Some(end) = r.rfind("] ") {
                    let inner = &r[..end];
                    let target = match gnu_place(inner) {
                        Some((_, _, _, t)) => t,
                        None => inner,
                    };
                    self.targets.push((Some(level), target.to_string()));
                }
                return true;
            }
            if let Some(r) = rest.strip_prefix("*** ") {
                if r.starts_with("Waiting for unfinished jobs") {
                    return true;
                }
                let msg = r.trim_end_matches("Stop.").trim_end().trim_end_matches('.');
                self.push(Sev::Error, Tool::Make, msg, None, None);
                return true;
            }
            if let Some(w) = rest.strip_prefix("warning: ") {
                self.push(Sev::Warning, Tool::Make, w, None, None);
            }
            return true;
        }
        // "Makefile:2: *** missing separator.  Stop."
        if let Some((file, ln, _, rest)) = gnu_place(l)
            && let Some(r) = rest.strip_prefix("*** ")
        {
            let at = self.place(file, Some(ln), None);
            self.push(Sev::Error, Tool::Make, r.trim_end_matches("Stop.").trim_end().trim_end_matches('.'), None, Some(at));
            return true;
        }
        // ninja.
        if let Some(rest) = l.strip_prefix("ninja: ") {
            self.saw(Tool::Ninja);
            if let Some(d) = rest.strip_prefix("Entering directory ") {
                let d = d.trim_matches(|c| c == '\'' || c == '`');
                self.ninja = Some(PathBuf::from(resolve(&self.base, d)));
            } else if let Some(e) = rest.strip_prefix("error: ") {
                self.push(Sev::Error, Tool::Ninja, e, None, None);
            } else if let Some(w) = rest.strip_prefix("warning: ") {
                self.push(Sev::Warning, Tool::Ninja, w, None, None);
            }
            return true;
        }
        if let Some(rest) = l.strip_prefix("FAILED: ") {
            let rest = match rest.strip_prefix("[code=") {
                Some(r) => r.split_once("] ").map_or(r, |(_, t)| t),
                None => rest,
            };
            self.saw(Tool::Ninja);
            self.targets.push((None, rest.trim().to_string()));
            return true;
        }
        // CMake.
        if let Some(rest) = l.strip_prefix("CMake ") {
            let (sev, rest) = if let Some(r) = rest.strip_prefix("Error") {
                (Sev::Error, r)
            } else if let Some(r) = rest.strip_prefix("Deprecation Error") {
                (Sev::Error, r)
            } else if let Some(r) = rest.strip_prefix("Warning") {
                (Sev::Warning, r)
            } else if let Some(r) = rest.strip_prefix("Deprecation Warning") {
                (Sev::Warning, r)
            } else {
                return false;
            };
            let rest = rest.strip_prefix(" (dev)").unwrap_or(rest);
            self.saw(Tool::Cmake);
            if let Some(at) = rest.strip_prefix(" at ") {
                // "CMakeLists.txt:3 (find_package):"
                let at = at.trim_end_matches(':');
                let (place, cmd) = match at.rsplit_once(" (") {
                    Some((p, c)) => (p, Some(c.trim_end_matches(')').to_string())),
                    None => (at, None),
                };
                let (file, ln) = match place.rsplit_once(':') {
                    Some((f, n)) => (f, n.parse().ok()),
                    None => (place, None),
                };
                let at = self.place(file, ln, None);
                self.push(sev, Tool::Cmake, "", cmd, Some(at));
            } else if let Some(file) = rest.strip_prefix(" in ") {
                let at = self.place(file.trim_end_matches(':'), None, None);
                self.push(sev, Tool::Cmake, "", None, Some(at));
            } else {
                let msg = rest.trim_start_matches(':').trim();
                self.push(sev, Tool::Cmake, msg, None, None);
            }
            self.mode = Mode::Cmake;
            return true;
        }
        if let Some(log) = l.strip_prefix("See also \"").and_then(|r| r.strip_suffix("\".")) {
            self.notes.push(format!("CMake's log: {}.", crate::config::tilde(Path::new(log))));
            return true;
        }
        if l.starts_with("See `config.log' for more details") || l.starts_with("See 'config.log' for more details") {
            let log = resolve(self.dir(), "config.log");
            self.notes.push(format!("configure's full log: {}.", crate::config::tilde(Path::new(&log))));
            return true;
        }
        self.program_line(l)
    }

    /// Any program's own words, whoever it is: "configure: error: …", "gcc: fatal error: …",
    /// "libtool:   error: …", "pkg-config: warning: …", "./configure: line 12: …". Known
    /// programs count as themselves; any other is shown by its own name.
    fn program_line(&mut self, l: &str) -> bool {
        let Some((head, rest)) = l.split_once(':') else { return false };
        if head.is_empty() || !head.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+/".contains(&b)) {
            return false;
        }
        let name = head.rsplit('/').next().unwrap_or(head);
        let tool = program(name);
        let r = rest.trim_start();
        match tool {
            Tool::Gcc => self.gcc += 1,
            Tool::Clang => self.clang += 1,
            _ => {}
        }
        if r.contains("all warnings being treated as errors") {
            self.notes.push("Warnings are treated as errors (-Werror).".into());
            return true;
        }
        // A shell script's: "./configure: line 12: syntax error near unexpected token".
        if let Some(rest) = r.strip_prefix("line ")
            && let Some((num, msg)) = rest.split_once(": ")
            && let Ok(num) = num.parse::<u32>()
        {
            let at = self.place(head, Some(num), None);
            self.push(Sev::Error, tool, msg, None, Some(at));
            self.label(name);
            return true;
        }
        let Some((sev, msg)) = kind_of(r).or_else(|| r.strip_prefix("fatal: ").map(|m| (Sev::Error, m))) else { return false };
        if matches!(tool, Tool::Gcc | Tool::Clang | Tool::Cc) && (msg.contains("ld returned") || msg.contains("linker command failed")) {
            self.linker_failed = Some(self.linker_failed.unwrap_or(Tool::Ld));
            return true;
        }
        if sev == Sev::Note {
            self.add(&format!("note: {msg}"), None, false);
            return true;
        }
        let (msg, code) = split_code(msg);
        self.push(sev, tool, &msg, code, None);
        self.label(name);
        self.mode = Mode::Gnu;
        true
    }

    /// The problem just added, shown by the name of the program that said it: one not known
    /// here, or one of Autotools' many ("configure", "libtool").
    fn label(&mut self, name: &str) {
        if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
            && matches!(p.tool, Tool::Other | Tool::Autotools)
        {
            p.by = name.to_string();
        }
    }

    /// A linker's lines: bfd's and gold's ("in function", "undefined reference"), lld's and mold's.
    fn linker_line(&mut self, l: &str) -> bool {
        let (tool, rest) = match linker_prefix(l) {
            Some(x) => x,
            None => {
                // bfd's next reference, without its prefix: "main.c:(.text+0xa): undefined reference to `x'".
                if !l.starts_with(char::is_whitespace) && (l.contains(": undefined reference to ") || l.contains(": multiple definition of ")) {
                    self.bfd_reference(Tool::Ld, l);
                    return true;
                }
                self.ld_func = None;
                return false;
            }
        };
        if let Some(f) = rest.strip_suffix("':").and_then(|r| r.split_once(": in function `")) {
            self.ld_func = Some(f.1.to_string());
            self.saw(tool);
            return true;
        }
        if rest.contains(": undefined reference to ") || rest.contains(": multiple definition of ") {
            self.bfd_reference(tool, rest);
            return true;
        }
        if let Some(msg) = rest.strip_prefix("error: ") {
            self.push(Sev::Error, tool, msg, None, None);
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
                p.by_msg = msg.starts_with("undefined symbol: ") || msg.starts_with("duplicate symbol: ");
            }
            self.mode = Mode::Linker;
            return true;
        }
        if let Some(msg) = rest.strip_prefix("warning: ") {
            self.push(Sev::Warning, tool, msg, None, None);
            self.mode = Mode::Linker;
            return true;
        }
        if let Some(msg) = rest.strip_prefix("note: ") {
            self.add(&format!("note: {msg}"), None, false);
            return true;
        }
        let msg = rest.trim_end_matches(": No such file or directory");
        self.push(Sev::Error, tool, msg, None, None);
        true
    }

    /// bfd's "file.c:(.text+0x1a): undefined reference to `x'" (with debug info, its line).
    fn bfd_reference(&mut self, tool: Tool, s: &str) {
        let at_word = s.find(": undefined reference to ").or_else(|| s.find(": multiple definition of ")).unwrap_or(0);
        let (loc, msg) = (&s[..at_word], &s[at_word + 2..]);
        let loc = match loc.rfind(":(") {
            Some(k) => &loc[..k],
            None => loc,
        };
        let loc = loc.trim_end_matches(':');
        let (file, line) = match loc.rsplit_once(':') {
            Some((f, n)) if n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty() => (f, n.parse().ok()),
            _ => (loc, None),
        };
        // "multiple definition of `x'; a.o:a.c:(.bss+0x0): first defined here": the first's place a note.
        let (msg, first) = match msg.split_once("; ") {
            Some((m, f)) => (m, Some(f)),
            None => (msg, None),
        };
        let file = file.rsplit_once(':').map_or(file, |(_, f)| f);
        let at = (!file.is_empty()).then(|| self.place(file, line, None));
        self.ctx.clear();
        self.push(Sev::Error, tool, msg, None, at.clone());
        let said = match &self.ld_func {
            Some(f) => format!("referenced in function {f}"),
            None => "referenced here".to_string(),
        };
        self.add(&said, at, false);
        if let Some(f) = first {
            self.add(f, None, false);
        }
        if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
            p.by_msg = true;
        }
    }

    /// lld's and mold's ">>> referenced by main.c:5" lines.
    fn linker_more(&mut self, l: &str) -> bool {
        let Some(r) = l.strip_prefix(">>> ") else { return false };
        let t = r.trim();
        if let Some(by) = t.strip_prefix("referenced by ").or_else(|| t.strip_prefix("defined at ")) {
            let (file, line) = match by.rsplit_once(':') {
                Some((f, n)) if n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty() => (f, n.parse().ok()),
                _ => (by, None),
            };
            let at = (!file.contains(' ') && !file.contains('(')).then(|| self.place(file, line, None));
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
                && p.at.is_none()
                && t.starts_with("referenced by ")
            {
                p.at = at.clone();
            }
            self.add(t, at, false);
        } else {
            self.add(t, None, false);
        }
        true
    }

    /// Tests' lines: Rust's, Go's, pytest's; Python's tracebacks.
    /// PowerShell's errors, in either of its views, and Pester's failed tests and its count.
    fn pwsh_line(&mut self, all: &[String], i: usize) -> bool {
        let l = all[i].as_str();
        let next = all.get(i + 1).map(|s| s.trim()).unwrap_or("");
        // pwsh 7's: "Get-Thing: /path/x.ps1:12" (or nothing after it, typed), then "Line |".
        if next == "Line |"
            && let Some((name, rest)) = l.split_once(':')
            && !name.is_empty()
            && !name.contains(char::is_whitespace)
        {
            let at = rest.trim().rsplit_once(':').and_then(|(f, n)| Some((f, n.parse::<u32>().ok()?))).map(|(f, n)| self.place(f, Some(n), None));
            self.push(Sev::Error, Tool::PowerShell, "", Some(name.to_string()), at);
            self.mode = Mode::Pwsh;
            return true;
        }
        // The older view's "At /path/x.ps1:3 char:1": its message is the lines before it.
        if let Some(r) = l.strip_prefix("At ")
            && let Some((fl, c)) = r.rsplit_once(" char:")
            && let Ok(col) = c.trim().parse::<u32>()
            && let Some((f, n)) = fl.rsplit_once(':')
            && let Ok(n) = n.parse::<u32>()
        {
            let mut said: Vec<&str> = Vec::new();
            for j in (i.saturating_sub(8)..i).rev() {
                let t = all[j].trim();
                if t.is_empty() || t.starts_with('+') || t.starts_with("At ") {
                    break;
                }
                said.push(t);
            }
            said.reverse();
            // It starts where "Name : message" does (what's before is the program's own output).
            let head = said.iter().rposition(|t| t.split_once(" : ").is_some_and(|(n, _)| !n.is_empty() && !n.contains(' ')));
            let said = match head {
                Some(k) => &said[k..],
                None => &said[said.len().saturating_sub(2)..],
            };
            let mut msg = said.join(" ");
            let mut code = None;
            if let Some((name, m)) = msg.split_once(" : ").filter(|(n, _)| !n.contains(' ')) {
                code = Some(name.to_string());
                msg = m.to_string();
            }
            let at = self.place(f, Some(n), Some(col));
            self.push(Sev::Error, Tool::PowerShell, &msg, code, Some(at));
            self.mode = Mode::PwshNormal;
            return true;
        }
        let t = l.trim_start();
        // Pester's: "[-] Describe.It 44ms (40ms|4ms)", then what it said, indented.
        if let Some(r) = t.strip_prefix("[-] ") {
            let mut words: Vec<&str> = r.split_whitespace().collect();
            while let Some(w) = words.last() {
                let time = w.trim_end_matches("ms").trim_end_matches('s');
                if words.len() > 1 && ((w.ends_with('s') && !time.is_empty() && time.bytes().all(|b| b.is_ascii_digit() || b == b'.')) || (w.starts_with('(') && w.ends_with(')') && w.contains("ms")))
                {
                    words.pop();
                } else {
                    break;
                }
            }
            let name = words.join(" ");
            self.saw(Tool::Pester);
            self.failed.push(name.clone());
            self.ctx.clear();
            self.ctx.push(Line { text: format!("test {name}"), place: None, code: false });
            self.push(Sev::Error, Tool::Pester, "", None, None);
            self.pester_in = l.len() - t.len();
            self.mode = Mode::Pester;
            return true;
        }
        if let Some(r) = t.strip_prefix("Tests Passed: ") {
            let count = |s: Option<&str>| s.and_then(|x| x.split(',').next()).and_then(|x| x.trim().parse::<usize>().ok()).unwrap_or(0);
            self.saw(Tool::Pester);
            self.tests = Some((count(Some(r)), count(r.split("Failed: ").nth(1))));
            return true;
        }
        false
    }

    fn pwsh_more(&mut self, l: &str) -> bool {
        if l.trim() == "Line |" {
            return true;
        }
        let Some((g, rest)) = l.split_once('|') else { return false };
        let g = g.trim();
        if !g.bytes().all(|b| b.is_ascii_digit()) || !l.starts_with(' ') {
            return false;
        }
        let r = rest.trim();
        if !g.is_empty() {
            self.add(l, None, true);
        } else if !r.is_empty() && r.bytes().all(|b| b == b'~') {
            // Its marks: where in the line (the line's shown a space further in).
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
                && let Some(a) = p.at.as_mut()
                && a.col.is_none()
            {
                a.col = rest.find('~').map(|k| k.max(1) as u32 - 1).filter(|c| *c > 0);
            }
            self.add(l, None, true);
        } else if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
            // The message, wrapped to the terminal.
            if !p.msg.is_empty() {
                p.msg.push(' ');
            }
            p.msg.push_str(r);
        }
        true
    }

    fn pwsh_normal_more(&mut self, l: &str) -> bool {
        let Some(r) = l.trim_start().strip_prefix('+') else { return false };
        let r = r.trim_start();
        if let Some(id) = r.strip_prefix("FullyQualifiedErrorId") {
            let id = id.trim_start().trim_start_matches(':').trim().split(',').next().unwrap_or("").to_string();
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
                && p.code.is_none()
                && !id.is_empty()
            {
                p.code = Some(id);
            }
        } else if !r.starts_with("CategoryInfo") {
            self.add(l.trim_start(), None, true);
        }
        true
    }

    fn pester_more(&mut self, l: &str) -> bool {
        let t = l.trim();
        if t.is_empty() || l.len() - l.trim_start().len() <= self.pester_in {
            return false;
        }
        // Where: "at <the line>, /path/x.Tests.ps1:9" (Pester 5), "at <ScriptBlock>, /path: line 9",
        // or "at line: 9 in /path" (Pester 4); the test file's first, not Pester's own.
        if let Some(r) = t.strip_prefix("at ") {
            let found = if let Some((n, f)) = r.strip_prefix("line: ").and_then(|x| x.split_once(" in ")) {
                n.trim().parse::<u32>().ok().map(|n| (None, f.trim(), n))
            } else {
                r.rsplit_once(", ").and_then(|(code, loc)| {
                    let (f, n) = loc.rsplit_once(": line ").or_else(|| loc.rsplit_once(':'))?;
                    Some((Some(code), f, n.trim().parse::<u32>().ok()?))
                })
            };
            if let Some((code, f, n)) = found
                && f.ends_with(".ps1")
                && !f.contains("/Pester/")
                && !f.contains("\\Pester\\")
            {
                let at = self.place(f, Some(n), None);
                if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k))
                    && p.at.is_none()
                {
                    p.at = Some(at);
                    if let Some(c) = code.filter(|c| !c.starts_with('<')) {
                        self.add(&format!("{n} | {c}"), None, true);
                    }
                }
            }
            return true;
        }
        // Pester 4's line: "9: Get-Thing 10 | Should -Be 12".
        if let Some((n, code)) = t.split_once(": ")
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            self.add(&format!("{n} | {code}"), None, true);
            return true;
        }
        match self.cur.and_then(|k| self.out.get_mut(k)) {
            Some(p) if p.msg.is_empty() => p.msg = t.to_string(),
            _ => self.add(t, None, false),
        }
        true
    }

    fn test_line(&mut self, l: &str) -> bool {
        // Rust's test runner.
        if let Some(name) = l.strip_prefix("test ").and_then(|r| r.strip_suffix(" ... FAILED")) {
            self.saw(Tool::RustTests);
            self.tests_failed.push((name.to_string(), String::new()));
            return true;
        }
        if let Some(name) = l.strip_prefix("---- ").and_then(|r| r.strip_suffix(" stdout ----")) {
            self.saw(Tool::RustTests);
            self.ctx.clear();
            self.ctx.push(Line { text: format!("test {name}"), place: None, code: false });
            self.push(Sev::Error, Tool::RustTests, "", None, None);
            self.test = name.to_string();
            self.mode = Mode::RustTest;
            return true;
        }
        if let Some(r) = l.strip_prefix("test result: ") {
            let num = |w: &str| r.split("; ").find_map(|p| p.strip_suffix(w)).and_then(|x| x.rsplit(' ').next()).and_then(|x| x.parse::<usize>().ok()).unwrap_or(0);
            let (p, f) = (num(" passed"), num(" failed"));
            let t = self.tests.get_or_insert((0, 0));
            t.0 += p;
            t.1 += f;
            return true;
        }
        // Go's.
        if let Some(r) = l.strip_prefix("--- FAIL: ") {
            let name = r.split(" (").next().unwrap_or(r);
            self.saw(Tool::GoTests);
            self.tests_failed.push((name.to_string(), String::new()));
            self.test = name.to_string();
            self.mode = Mode::GoTest;
            return true;
        }
        if let Some(r) = l.strip_prefix("FAIL\t") {
            let pkg = r.split('\t').next().unwrap_or(r);
            self.failed.push(pkg.to_string());
            return true;
        }
        // Python's.
        if l == "Traceback (most recent call last):" {
            self.py_at = (None, None);
            self.py_lines.clear();
            self.mode = Mode::Python;
            return true;
        }
        if l.starts_with("  File \"") && l.contains("\", line ") {
            self.py_at = (None, None);
            self.py_lines.clear();
            self.python_more(l);
            self.mode = Mode::Python;
            return true;
        }
        // pytest's.
        if l.starts_with("___") && l.ends_with("___") && l.len() > 8 {
            let name = l.trim_matches('_').trim();
            self.saw(Tool::Pytest);
            self.ctx.clear();
            self.ctx.push(Line { text: format!("test {name}"), place: None, code: false });
            self.push(Sev::Error, Tool::Pytest, "", None, None);
            self.test = name.to_string();
            self.mode = Mode::Pytest;
            return true;
        }
        for w in ["FAILED ", "ERROR "] {
            let pytest = l.strip_prefix(w).is_some_and(|r| r.contains("::") || r.split(' ').next().is_some_and(|f| f.ends_with(".py")));
            if pytest {
                let r = &l[w.len()..];
                let (id, msg) = r.split_once(" - ").unwrap_or((r, ""));
                self.saw(Tool::Pytest);
                self.tests_failed.push((id.to_string(), msg.to_string()));
                return true;
            }
        }
        if (l.starts_with('=') && l.ends_with('=') || !l.contains(' ') || l.chars().next().is_some_and(|c| c.is_ascii_digit()))
            && (l.contains(" passed") || l.contains(" failed"))
            && l.contains(" in ")
        {
            let body = l.trim_matches('=').trim();
            let num = |w: &str| body.split(", ").find_map(|p| p.split(" in ").next().and_then(|p| p.strip_suffix(w))).and_then(|x| x.trim().parse::<usize>().ok()).unwrap_or(0);
            let (p, f) = (num(" passed"), num(" failed") + num(" error") + num(" errors"));
            if p + f > 0 {
                let t = self.tests.get_or_insert((0, 0));
                t.0 += p;
                t.1 += f;
                return true;
            }
        }
        false
    }

    fn rust_test_more(&mut self, l: &str) -> bool {
        if l.starts_with("---- ") || l == "failures:" || l.starts_with("test result:") || l.starts_with("test ") {
            return false;
        }
        let t = l.trim();
        if t.is_empty() || t.starts_with("note: run with `RUST_BACKTRACE") {
            return true;
        }
        if let Some(r) = t.strip_prefix("thread '")
            && let Some(at) = r.find(" panicked at ")
        {
            let r = &r[at + " panicked at ".len()..];
            // Rust ≥ 1.73: "panicked at src/lib.rs:5:17:"; before: "panicked at 'msg', src/lib.rs:5:17".
            let (msg, place) = match r.strip_prefix('\'') {
                Some(q) => match q.rsplit_once("', ") {
                    Some((m, p)) => (Some(m.to_string()), p),
                    None => (None, q),
                },
                None => (None, r.trim_end_matches(':')),
            };
            if let Some((file, ln, col, "")) = gnu_place(&format!("{place}:")).map(|(f, a, b, c)| (f.to_string(), a, b, c.to_string())).as_ref().map(|(f, a, b, c)| (f.clone(), *a, *b, c.as_str())) {
                let at = self.place(&file, Some(ln), col);
                if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
                    p.at = Some(at);
                    if let Some(m) = msg {
                        p.msg = m;
                    }
                }
            }
            return true;
        }
        match self.cur.and_then(|k| self.out.get_mut(k)) {
            Some(p) if p.msg.is_empty() => p.msg = t.to_string(),
            Some(_) => self.add(l, None, true),
            None => {}
        }
        true
    }

    fn go_test_more(&mut self, l: &str) -> bool {
        if !l.starts_with(char::is_whitespace) {
            return false;
        }
        let t = l.trim_start();
        if let Some(r) = t.strip_prefix("--- FAIL: ") {
            self.test = r.split(" (").next().unwrap_or(r).to_string();
            self.tests_failed.push((self.test.clone(), String::new()));
            return true;
        }
        let indent = l.len() - t.len();
        if let Some((file, ln, col, msg)) = gnu_place(t)
            && file.ends_with(".go")
        {
            let at = self.place(file, Some(ln), col);
            self.ctx.push(Line { text: format!("test {}", self.test), place: None, code: false });
            self.push(Sev::Error, Tool::GoTests, msg, None, Some(at));
            return true;
        }
        if indent >= 8 {
            self.add(t, None, true);
        }
        true
    }

    fn python_more(&mut self, l: &str) -> bool {
        if l.trim().is_empty() {
            return true;
        }
        if let Some(r) = l.trim_start().strip_prefix("File \"")
            && let Some((file, rest)) = r.split_once("\", line ")
        {
            let (ln, func) = match rest.split_once(", in ") {
                Some((n, f)) => (n, Some(f)),
                None => (rest, None),
            };
            let at = self.place(file, ln.trim().parse().ok(), None);
            let own = !(file.contains("/site-packages/") || file.contains("/dist-packages/") || file.starts_with("/usr/lib/python") || file.starts_with('<'));
            if own {
                self.py_at.1 = Some(at.clone());
            }
            self.py_at.0 = Some(at.clone());
            let text = match func {
                Some(f) => format!("in {f}"),
                None => String::new(),
            };
            self.py_lines.push(Line { text, place: Some(at), code: false });
            return true;
        }
        if l.starts_with(char::is_whitespace) {
            if self.py_lines.len() < MOST_LINES {
                self.py_lines.push(Line { text: l.to_string(), place: None, code: true });
            }
            return true;
        }
        // The exception: "NameError: name 'x' is not defined".
        let name = l.split(':').next().unwrap_or(l);
        if !name.contains(' ') && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            let at = self.py_at.1.clone().or(self.py_at.0.clone());
            self.push(Sev::Error, Tool::Python, l, None, at);
            let lines = std::mem::take(&mut self.py_lines);
            if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
                p.lines = lines;
            }
            return true;
        }
        false
    }

    fn pytest_more(&mut self, l: &str) -> bool {
        if (l.starts_with("___") && l.ends_with("___")) || (l.starts_with("===") && l.ends_with("===")) {
            return false;
        }
        if let Some(e) = l.strip_prefix("E ") {
            match self.cur.and_then(|k| self.out.get_mut(k)) {
                Some(p) if p.msg.is_empty() => p.msg = e.trim().to_string(),
                Some(_) => self.add(e.trim_start(), None, true),
                None => {}
            }
            return true;
        }
        if let Some((file, ln, col, rest)) = gnu_place(l)
            && file.ends_with(".py")
        {
            let at = self.place(file, Some(ln), col);
            if rest.starts_with("in ") {
                self.add(rest, Some(at), false);
            } else if let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) {
                p.at = Some(at);
            }
            return true;
        }
        if !l.trim().is_empty() {
            self.add(l, None, true);
        }
        true
    }

    /// CMake's message: its first paragraph is what it says; the rest, its lines.
    fn cmake_more(&mut self, l: &str) -> bool {
        if !l.is_empty() && !l.starts_with(char::is_whitespace) && !l.starts_with("Call Stack") {
            return false;
        }
        let Some(p) = self.cur.and_then(|k| self.out.get_mut(k)) else { return true };
        let t = l.trim();
        if p.lines.is_empty() && !t.is_empty() && !p.msg.ends_with('\u{0}') {
            if !p.msg.is_empty() {
                p.msg.push(' ');
            }
            p.msg.push_str(t);
            return true;
        }
        if t.is_empty() {
            if !p.msg.is_empty() && !p.msg.ends_with('\u{0}') && p.lines.is_empty() {
                p.msg.push('\u{0}');
            } else if p.lines.last().is_some_and(|x| !x.text.is_empty()) {
                p.lines.push(Line { text: String::new(), place: None, code: false });
            }
            return true;
        }
        // "  CMakeLists.txt:5 (include)" in a call stack.
        let place = t.split_once(" (").and_then(|(p, _)| p.rsplit_once(':')).filter(|(_, n)| n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty()).map(|(f, n)| (f.to_string(), n.parse().ok()));
        let at = place.map(|(f, n)| self.place(&f, n, None));
        self.add(t, at, false);
        true
    }

    /// tsc's, MSBuild's and dotnet's: "src/a.ts(3,7): error TS2322: msg", "Program.cs(10,13):
    /// error CS0103: msg [proj.csproj]", and tsc's pretty "src/a.ts:3:7 - error TS2322: msg".
    fn paren_line(&mut self, l: &str) -> bool {
        let t = l.trim_start();
        let (file, ln, col, rest) = if let Some(open) = t.find('(')
            && let Some(close) = t[open..].find("): ").map(|c| open + c)
            && !t[..open].contains(' ')
            && !t[..open].is_empty()
            && t[open + 1..close].split(',').all(|x| x.trim().bytes().all(|b| b.is_ascii_digit()) && !x.trim().is_empty())
        {
            let mut nums = t[open + 1..close].split(',').map(|x| x.trim().parse::<u32>().ok());
            (&t[..open], nums.next().flatten(), nums.next().flatten(), &t[close + 3..])
        } else if let Some((place, rest)) = t.split_once(" - ")
            && let Some((file, ln, col, "")) = gnu_place(&format!("{place}:")).map(|(f, a, b, c)| (f.len(), a, b, c.len())).map(|(fl, a, b, cl)| (&place[..fl], a, b, if cl == 0 { "" } else { "x" }))
            && (rest.starts_with("error TS") || rest.starts_with("warning TS"))
        {
            (file, Some(ln), col, rest)
        } else if let Some(r) = t.strip_prefix("MSBUILD : ").or_else(|| t.split_once(" : ").filter(|(h, _)| !h.contains(' ')).map(|(_, r)| r)) {
            ("", None, None, r)
        } else {
            return false;
        };
        let (sev, rest) = if let Some(r) = rest.strip_prefix("error ") {
            (Sev::Error, r)
        } else if let Some(r) = rest.strip_prefix("warning ") {
            (Sev::Warning, r)
        } else if let Some(r) = rest.strip_prefix("info ") {
            (Sev::Note, r)
        } else {
            return false;
        };
        let Some((code, msg)) = rest.split_once(": ") else { return false };
        if code.is_empty() || code.contains(' ') || !code.bytes().any(|b| b.is_ascii_digit()) {
            return false;
        }
        if self.dotnet_done {
            return true;
        }
        let (msg, project) = match msg.rsplit_once(" [") {
            Some((m, p)) if p.ends_with(']') => (m, Some(p.trim_end_matches(']'))),
            _ => (msg, None),
        };
        let tool = if code.starts_with("TS") { Tool::TypeScript } else { Tool::Dotnet };
        let base = project.and_then(|p| Path::new(p).parent().map(Path::to_path_buf));
        let at = (!file.is_empty()).then(|| match &base {
            Some(b) if !file.starts_with('/') => Place { file: resolve(b, file), line: ln, col },
            _ => self.place(file, ln, col),
        });
        self.push(sev, tool, msg, Some(code.to_string()), at);
        true
    }

    fn finish(mut self, lines: &[String]) -> Found {
        // Failed tests with nothing more said of them.
        let failed_tests = std::mem::take(&mut self.tests_failed);
        for (id, msg) in &failed_tests {
            let short = id.rsplit("::").next().unwrap_or(id).replace("::", ".");
            let known = self.out.iter().any(|p| {
                p.tool.tests() && p.context.iter().any(|c| c.text.strip_prefix("test ").is_some_and(|t| t == id || t == short || t.replace('.', "::") == *id || id.ends_with(&format!("::{t}"))))
            });
            if !known {
                let tool = if id.contains(".py") {
                    Tool::Pytest
                } else if self.seen.contains(&Tool::GoTests) {
                    Tool::GoTests
                } else {
                    Tool::RustTests
                };
                let file = id.split("::").next().filter(|f| f.ends_with(".py")).map(|f| self.place(f, None, None));
                self.ctx.push(Line { text: format!("test {id}"), place: None, code: false });
                self.push(Sev::Error, tool, if msg.is_empty() { "failed" } else { msg }, None, file);
            }
        }
        self.failed.extend(failed_tests.into_iter().map(|(id, _)| id));
        for p in &mut self.out {
            if p.tool.tests() && p.msg.is_empty() {
                p.msg = "failed".into();
            }
            if p.tool == Tool::PowerShell && p.msg.is_empty() {
                p.msg = p.code.clone().unwrap_or_else(|| "error".into());
            }
        }
        // A link that failed for what wasn't said in a way known here.
        if let Some(t) = self.linker_failed
            && !self.out.iter().any(|p| p.tool.linker())
        {
            self.push(Sev::Error, t, "the link failed", None, None);
        }
        // Nothing known: "error: …" lines are what there is.
        if self.out.is_empty() {
            for l in std::mem::take(&mut self.loose) {
                self.push(Sev::Error, Tool::Other, &l, None, None);
            }
        }
        // Which C compiler it was.
        let cc = match (self.gcc > 0, self.clang > 0) {
            (true, false) => Tool::Gcc,
            (false, true) => Tool::Clang,
            _ => Tool::Cc,
        };
        for p in &mut self.out {
            if p.tool == Tool::Cc {
                p.tool = cc;
                p.by = cc.short().to_string();
            }
            // Rust's lints: their names from their notes.
            if matches!(p.tool, Tool::Rust) && p.code.is_none() {
                for l in &p.lines {
                    if let Some(at) = l.text.find("index.html#") {
                        p.code = Some(format!("clippy::{}", l.text[at + 11..].trim()));
                        break;
                    }
                    for w in ["#[warn(", "#[deny(", "#[forbid("] {
                        if let Some(at) = l.text.find(w) {
                            let name = l.text[at + w.len()..].split(')').next().unwrap_or("");
                            p.code = Some(name.to_string());
                        }
                    }
                    if p.code.is_some() {
                        break;
                    }
                }
            }
            if p.code.as_deref().is_some_and(|c| c.starts_with("clippy::")) {
                p.tool = Tool::Clippy;
                p.by = Tool::Clippy.short().to_string();
            }
            // CMake's message, its paragraphs joined.
            if p.tool == Tool::Cmake {
                p.msg = p.msg.trim_end_matches('\u{0}').to_string();
                while p.lines.last().is_some_and(|l| l.text.is_empty()) {
                    p.lines.pop();
                }
                if p.msg.is_empty()
                    && let Some(first) = p.lines.first().map(|l| l.text.clone())
                {
                    p.msg = first;
                    p.lines.remove(0);
                }
            }
        }
        // The same said again: one, counted.
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut kept: Vec<Problem> = Vec::new();
        for p in std::mem::take(&mut self.out) {
            match at.get(&p.key()) {
                Some(&k) => {
                    let q = &mut kept[k];
                    q.count += p.count;
                    if q.by_msg && q.lines.len() < MOST_LINES {
                        q.lines.extend(p.lines.into_iter().take(1));
                    }
                }
                None => {
                    at.insert(p.key(), kept.len());
                    kept.push(p);
                }
            }
        }
        // Errors first; a file's together, in its order; files with errors first.
        let group = |p: &Problem| p.at.as_ref().map(|a| a.file.clone()).unwrap_or_else(|| format!("\u{0}{}", p.heading()));
        let mut groups: Vec<(String, bool)> = Vec::new();
        for p in &kept {
            let g = group(p);
            match groups.iter_mut().find(|(k, _)| *k == g) {
                Some(e) => e.1 |= p.sev == Sev::Error,
                None => groups.push((g, p.sev == Sev::Error)),
            }
        }
        let rank = |g: &str| {
            let k = groups.iter().position(|(x, _)| x == g).unwrap_or(0);
            (!groups[k].1, k)
        };
        let mut order: Vec<usize> = (0..kept.len()).collect();
        order.sort_by_key(|&k| {
            let p = &kept[k];
            let g = group(p);
            let same_file_order = if p.at.is_some() { (p.sev, p.at.as_ref().and_then(|a| a.line).unwrap_or(0), p.at.as_ref().and_then(|a| a.col).unwrap_or(0), k) } else { (p.sev, 0, 0, k) };
            (rank(&g), same_file_order)
        });
        let mut slots: Vec<Option<Problem>> = kept.into_iter().map(Some).collect();
        let problems: Vec<Problem> = order.into_iter().filter_map(|k| slots[k].take()).collect();
        // What failed: make's deepest targets (those above only say "my child failed"), ninja's all.
        let deepest = self.targets.iter().filter_map(|(lv, _)| *lv).max();
        let mut failed: Vec<String> = Vec::new();
        for (lv, t) in &self.targets {
            if (lv.is_none() || *lv == deepest) && !failed.contains(t) {
                failed.push(t.clone());
            }
        }
        for f in self.failed {
            if !failed.contains(&f) {
                failed.push(f);
            }
        }
        let mut tools: Vec<String> = Vec::new();
        let seen = self.seen.iter().map(|t| if *t == Tool::Cc { cc } else { *t }).map(|t| t.short().to_string());
        for t in problems.iter().map(|p| p.by.clone()).chain(seen) {
            if !t.is_empty() && !tools.contains(&t) {
                tools.push(t);
            }
        }
        let tail = if problems.is_empty() {
            let mut t: Vec<String> = lines.iter().rev().filter(|l| !l.trim().is_empty()).take(TAIL).map(|l| cut(l, 300)).collect();
            t.reverse();
            t
        } else {
            Vec::new()
        };
        Found { problems, failed, tools, notes: self.notes, tests: self.tests, tail, more: self.more, ..Found::default() }
    }
}

/// Who a program is, by its name ("x86_64-pc-linux-gnu-gcc-15" is gcc); one not known here is
/// Tool::Other, shown by its own name.
fn program(name: &str) -> Tool {
    let base = name.rsplit_once("-linux-gnu-").map_or(name, |(_, n)| n);
    let base = base.rsplit_once('-').filter(|(_, v)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')).map_or(base, |(n, _)| n);
    match base {
        "gcc" | "g++" | "cc1" | "cc1plus" | "collect2" | "lto1" | "lto-wrapper" => Tool::Gcc,
        "clang" | "clang++" | "clang-cl" => Tool::Clang,
        "cc" | "c++" => Tool::Cc,
        "configure" | "config.status" | "autoreconf" | "autoconf" | "autoheader" | "aclocal" | "automake" | "libtoolize" | "libtool" | "autom4te" => Tool::Autotools,
        "meson" => Tool::Meson,
        "cmake" => Tool::Cmake,
        "cargo" | "rustc" => Tool::Rust,
        "go" => Tool::Go,
        "tsc" => Tool::TypeScript,
        "dotnet" | "msbuild" | "MSBuild" => Tool::Dotnet,
        _ => Tool::Other,
    }
}

/// "make", "make[2]", "gmake": make's own line, and how deep it is.
fn make_level(head: &str) -> Option<u32> {
    let name = head.rsplit('/').next().unwrap_or(head);
    let (name, level) = match name.split_once('[') {
        Some((n, l)) => (n, l.strip_suffix(']')?.parse().ok()?),
        None => (name, 0),
    };
    matches!(name, "make" | "gmake" | "mingw32-make").then_some(level)
}

/// "/usr/bin/ld: rest", "ld.lld: rest", "mold: rest": which linker, and the rest.
fn linker_prefix(l: &str) -> Option<(Tool, &str)> {
    let (head, rest) = l.split_once(": ")?;
    if head.contains(' ') {
        return None;
    }
    let name = head.rsplit('/').next()?;
    let name = name.rsplit_once("-linux-gnu-").map_or(name, |(_, n)| n);
    let tool = match name {
        "ld" | "ld.bfd" | "ld.gold" | "gold" => Tool::Ld,
        "ld.lld" | "ld64.lld" | "lld" | "lld-link" | "wasm-ld" => Tool::Lld,
        "mold" | "ld.mold" => Tool::Mold,
        _ => return None,
    };
    Some((tool, rest))
}

/// The problems in a log; relative paths from `base` (the folder it ran in).
pub fn parse(text: &str, base: &Path) -> Found {
    let lines = clean(text);
    let mut p = Parser::new(base);
    p.rusty = lines.iter().any(|l| l.starts_with("   Compiling ") || l.starts_with("    Checking ") || rust_arrow(l).is_some_and(|(f, _, _)| f.ends_with(".rs")));
    p.meson = lines.iter().any(|l| l.starts_with("The Meson build system") || l.contains("meson-logs/meson-log.txt") || l.starts_with("Build dir: ") || l.starts_with("INFO: autodetecting backend"));
    // The C compiler, by how it was run (make and ninja show the commands).
    for l in &lines {
        let words: Vec<&str> = l.split_whitespace().take(3).collect();
        let cmd = words.iter().find(|w| !w.ends_with("ccache")).copied().unwrap_or("");
        let cmd = cmd.rsplit('/').next().unwrap_or(cmd);
        if l.contains(" -c ") || l.contains(" -o ") {
            if cmd.starts_with("clang") {
                p.clang += 1;
            } else if cmd.starts_with("gcc") || cmd.starts_with("g++") || cmd.ends_with("-gcc") || cmd.ends_with("-g++") {
                p.gcc += 1;
            }
        }
    }
    for i in 0..lines.len() {
        p.line(&lines, i);
    }
    p.finish(&lines)
}

// ------------------------------------------------------------------------------ the tool ---

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_problems",
        "description": "Show the user what a build, a check or a test run reported as wrong, in Crud-Code, the app this conversation runs in: compiler errors and warnings (gcc, clang, rustc and clippy, Go, TypeScript, .NET, mypy), linker errors (ld, gold, lld, mold), make, ninja, Meson, CMake and Autotools failures, failed tests (cargo test, go test, pytest, Pester), Python tracebacks and PowerShell errors. Give a PowerShell script, module or manifest (.ps1, .psm1, .psd1) instead of a log to have it checked without running it: PowerShell's parser, PSScriptAnalyzer, commands and parameters the modules installed here don't have, and for Microsoft Graph commands the least-privileged permissions they need (Find-MgGraphCommand's) against what Connect-MgGraph asks for; one call instead of running those yourself. The same problem said many times (a header's warning in every file) is shown once with a count; each with the code and notes the tool printed, grouped by file, with file:line links the user can click to open the file there. Use it whenever you build, compile, check, lint or test something whose output could be long: send the output to a file (`make -j16 > /tmp/build.log 2>&1; echo $?`, `cargo build 2> /tmp/build.log`, `cargo clippy --message-format=json > /tmp/clippy.json`, `pytest > /tmp/test.log 2>&1`) and give its path, instead of reading the output yourself. You get back every error with its notes, the warnings in short, and what failed, not the log; if nothing in it is recognised, its last lines. The user sees the rest, so don't repeat the list.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The log, or a PowerShell script to check: absolute or ~/…."},
                "title": {"type": "string", "description": "What was run, shown as its title: \"make -j16\", \"cargo test\"."},
                "dir": {"type": "string", "description": "The folder it ran in, if not this conversation's (where relative paths in the log start)."},
                "exit_code": {"type": "integer", "description": "The command's exit status, if known."}
            },
            "required": ["path"]
        }
    })
}

/// The call's work, done off the window's thread: the log read and gathered, what Claude hears,
/// and whether that's an error.
pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<Found>) {
    let Some(path) = input.get("path").and_then(Value::as_str).and_then(crate::browse::on_disk) else {
        return ("`path` must be an absolute path (or ~/…).".into(), true, None);
    };
    let dir = match input.get("dir").and_then(Value::as_str).filter(|d| !d.trim().is_empty()) {
        Some(d) => match crate::browse::on_disk(d) {
            Some(d) => d,
            None if !d.starts_with('/') && !d.starts_with('~') => cwd.join(d),
            None => return (format!("`dir` {d} isn't a folder (absolute, or ~/…)."), true, None),
        },
        None => cwd.to_path_buf(),
    };
    // A PowerShell script, module or manifest: checked (not run).
    if pwsh::is_script(&path) {
        return match pwsh::check(&path, sandbox) {
            Err(e) => (e, true, None),
            Ok(mut found) => {
                found.title = input.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
                found.shorten(cwd);
                let said = found.reply();
                (said, false, Some(found))
            }
        };
    }
    match crate::sanitizer::read(&path, sandbox, false) {
        Err(e) => (e, true, None),
        Ok((text, cut)) => {
            let mut found = parse(&text, &dir);
            found.path = crate::config::tilde(&path);
            found.title = input.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
            found.exit = input.get("exit_code").and_then(Value::as_i64);
            if cut {
                found.notes.push(format!("Only its first {} MB was read.", MOST_BYTES >> 20));
            }
            found.shorten(cwd);
            let said = found.reply();
            (said, false, Some(found))
        }
    }
}

/// The call's header in the conversation: what was run, else the log.
pub fn summary(input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let t = s("title");
    if !t.is_empty() { t } else { crate::config::tilde(Path::new(&s("path"))) }
}

// ------------------------------------------------------------------------------- copying ---

/// What a copy button puts on the clipboard: formatted (0), or Markdown (1).
pub fn clip(s: &Shown, k: u8) -> Clip {
    if k == 1 { Clip::Text(markdown(&s.found)) } else { Clip::Rich { html: html(&s.found), plain: plain(&s.found) } }
}

/// The groups the problems are in: (heading, first problem, end).
fn groups(f: &Found) -> Vec<(String, usize, usize)> {
    let mut out: Vec<(String, usize, usize)> = Vec::new();
    for (k, p) in f.problems.iter().enumerate() {
        let name = p.group();
        match out.last_mut() {
            Some(g) if g.0 == name => g.2 = k + 1,
            _ => out.push((name, k, k + 1)),
        }
    }
    out
}

/// The lines under the title: the counts, what failed, the tests.
fn said_lines(f: &Found) -> Vec<String> {
    let mut out = vec![{
        let mut s = f.counts();
        if let Some(c) = s.get_mut(0..1) {
            c.make_ascii_uppercase();
        }
        s
    }];
    if !f.failed.is_empty() {
        out.push(format!("Failed: {}", f.failed.join(", ")));
    }
    if let Some(t) = f.tests_said() {
        out.push(format!("Tests: {t}"));
    }
    out
}

/// The code kept with an error, as a block (at most 12 lines).
fn code_of(p: &Problem) -> Vec<&str> {
    p.lines.iter().filter(|l| l.code).take(12).map(|l| l.text.as_str()).collect()
}

fn markdown(f: &Found) -> String {
    let mut out = format!("**{}**", f.name());
    for l in said_lines(f) {
        out.push_str(&format!("  \n{l}"));
    }
    for (name, a, b) in groups(f) {
        out.push_str(&format!("\n\n`{name}`"));
        for p in &f.problems[a..b] {
            out.push_str(&format!("\n- **{}**", p.sev.word()));
            if let Some(at) = p.at.as_ref().map(Place::short).filter(|s| !s.is_empty()) {
                out.push_str(&format!(" `{at}`"));
            }
            out.push_str(&format!(" {}", p.msg));
            if let Some(c) = &p.code {
                out.push_str(&format!(" (`{c}`)"));
            }
            if p.count > 1 {
                out.push_str(&format!(" ×{}", p.count));
            }
            let code = code_of(p);
            if p.sev == Sev::Error && !code.is_empty() {
                out.push_str("\n  ```\n");
                for l in code {
                    out.push_str(&format!("  {l}\n"));
                }
                out.push_str("  ```");
            }
        }
    }
    out
}

fn plain(f: &Found) -> String {
    let mut out = vec![f.name()];
    out.extend(said_lines(f));
    for p in &f.problems {
        let at = p.at.as_ref().map(|a| format!("{}: ", a.show())).unwrap_or_default();
        let code = p.code.as_ref().map(|c| format!(" [{c}]")).unwrap_or_default();
        let count = if p.count > 1 { format!(" ×{}", p.count) } else { String::new() };
        out.push(format!("{} {at}{}{code}{count}", p.sev.word(), p.msg));
    }
    out.join("\n")
}

fn html(f: &Found) -> String {
    use crate::copy::{DIM, FONT, escape};
    let mut h = format!("<div style=\"{FONT}\"><div style=\"font-size:16px;font-weight:600;margin-bottom:4px\">{}</div>", escape(&f.name()));
    for l in said_lines(f) {
        h.push_str(&format!("<div style=\"color:{DIM}\">{}</div>", escape(&l)));
    }
    for (name, a, b) in groups(f) {
        h.push_str(&format!("<div style=\"margin-top:12px;font-weight:600;font-family:Consolas,Menlo,monospace;font-size:13px\">{}</div><ul style=\"margin:4px 0;padding-left:20px\">", escape(&name)));
        for p in &f.problems[a..b] {
            let colour = match p.sev {
                Sev::Error => "#cf222e",
                Sev::Warning => "#9a6700",
                Sev::Note => DIM,
            };
            h.push_str(&format!("<li style=\"margin:3px 0\"><span style=\"color:{colour};font-weight:600\">{}</span> ", p.sev.word()));
            if let Some(at) = p.at.as_ref().map(Place::short).filter(|s| !s.is_empty()) {
                h.push_str(&format!("<code style=\"font-family:Consolas,Menlo,monospace;font-size:12px;color:{DIM}\">{}</code> ", escape(&at)));
            }
            h.push_str(&escape(&p.msg));
            if let Some(c) = &p.code {
                h.push_str(&format!(" <span style=\"color:{DIM}\">[{}]</span>", escape(c)));
            }
            if p.count > 1 {
                h.push_str(&format!(" <span style=\"color:{DIM}\">×{}</span>", p.count));
            }
            let code = code_of(p);
            if p.sev == Sev::Error && !code.is_empty() {
                h.push_str(
                    "<pre style=\"background:#f6f8fa;border:1px solid #d0d7de;border-radius:6px;padding:6px 8px;margin:4px 0;font-family:Consolas,Menlo,monospace;font-size:12px;white-space:pre\">",
                );
                h.push_str(&escape(&code.join("\n")));
                h.push_str("</pre>");
            }
            h.push_str("</li>");
        }
        h.push_str("</ul>");
    }
    h.push_str("</div>");
    h
}

// ------------------------------------------------------------------------------- drawing ---

/// Problems shown until asked for the rest.
const SHOWN: usize = 10;

/// A log as shown: which problems are open, whether all are listed, warnings hidden, copied.
#[derive(Debug)]
pub struct Shown {
    pub found: Found,
    pub view: std::sync::Mutex<View>,
    pub fit: crate::panel::Fit,
}

#[derive(Debug, Default)]
pub struct View {
    /// Every problem open (but those in `open`), or none (but those).
    pub code: bool,
    pub open: Vec<usize>,
    pub all: bool,
    pub errors_only: bool,
    pub copied: Option<(Instant, u8)>,
}

impl View {
    fn is_open(&self, k: usize) -> bool {
        self.code != self.open.contains(&k)
    }
}

impl Shown {
    pub fn new(found: Found) -> Shown {
        Shown { found, view: std::sync::Mutex::new(View::default()), fit: crate::panel::Fit::default() }
    }
    /// Rows it might take before it's drawn and known.
    pub fn guess(&self) -> usize {
        let f = &self.found;
        let shown = f.problems.len().min(SHOWN);
        let groups = groups(f).iter().filter(|g| g.1 < shown).count();
        let tail = if f.problems.is_empty() { f.tail.len() as f32 * 0.8 + 1.5 } else { 0.0 };
        (4.0 + shown as f32 * 1.5 + groups as f32 * 1.4 + tail + if f.problems.len() > SHOWN { 1.7 } else { 0.0 }).ceil() as usize
    }
}

/// A click: a problem opened or shut, all of them, every problem, warnings hidden, copied.
pub fn act(s: &Shown, a: Act) {
    let Ok(mut v) = s.view.lock() else { return };
    match a {
        Act::Open(k) => {
            let k = k as usize;
            match v.open.iter().position(|&o| o == k) {
                Some(at) => {
                    v.open.remove(at);
                }
                None => v.open.push(k),
            }
        }
        Act::More => v.all = true,
        Act::Stacks => {
            v.code = !v.code;
            v.open.clear();
        }
        Act::Filter => v.errors_only = !v.errors_only,
        Act::Copy(k) => v.copied = Some((Instant::now(), k)),
        _ => {}
    }
}

/// The place a click opens: the problem's own (0), one of its lines' (1) or its context's (2).
pub fn place(s: &Shown, k: u32, which: u16, j: u16) -> Option<&Place> {
    let p = s.found.problems.get(k as usize)?;
    match which {
        0 => p.at.as_ref(),
        1 => p.lines.get(j as usize)?.place.as_ref(),
        _ => p.context.get(j as usize)?.place.as_ref(),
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
        let mut hit = |r: Rect, act: Act| {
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

/// A mark on a soft disc: ✗ (red), ! (amber), i, ✓ (green).
fn disc(d: &mut crate::desk::Desk, cx: f32, cy: f32, r: f32, mark: &str, c: u32, pt: f32) {
    let l = d.look;
    d.fill(crate::desk::Rect::new((cx - r).round(), (cy - r).round(), 2.0 * r, 2.0 * r), r, crate::desk::mix(l.card, c, if l.light { 0.16 } else { 0.24 }));
    let w = d.width(mark, pt, true);
    d.text(cx - w / 2.0, cy, mark, pt, true, c);
}

fn sev_look(l: &crate::desk::Look, s: Sev) -> (&'static str, u32) {
    match s {
        Sev::Error => ("✗", l.err),
        Sev::Warning => ("!", l.warn),
        Sev::Note => ("i", l.dim),
    }
}

/// A link to a place (underlined under the pointer), from `x`, at most to `right`: its width.
#[allow(clippy::too_many_arguments)]
fn link(d: &mut crate::desk::Desk, hit: &mut dyn FnMut(crate::desk::Rect, Act), text: &str, x: f32, right: f32, cy: f32, pt: f32, bold: bool, c: u32, act: Act, mouse: Option<(f32, f32)>) -> f32 {
    use crate::desk::Rect;
    let t = d.fit_start(text, pt, bold, (right - x).max(0.0));
    let w = d.width(&t, pt, bold);
    let h = d.line_h(pt) + d.u(6.0);
    let q = Rect::new(x - d.u(2.0), cy - h / 2.0, w + d.u(4.0), h);
    let lit = mouse.is_some_and(|(mx, my)| q.contains(mx, my));
    d.text(x, cy, &t, pt, bold, if lit { d.look.accent } else { c });
    if lit {
        let th = d.u(1.0).max(1.0);
        let below = (cy + d.line_h(pt) / 2.0 + d.u(2.0)).round();
        let accent = d.look.accent;
        d.fill(Rect::new(x, below, w, th), 0.0, accent);
    }
    hit(q, act);
    w
}

/// A line of code as the tool printed it: its gutter faint, its carets in the problem's colour.
fn code_line(d: &mut crate::desk::Desk, text: &str, dedent: usize, x: f32, top: f32, right: f32, sev_c: u32) {
    let l = d.look;
    let lead = text.len() - text.trim_start_matches(' ').len();
    let text = &text[lead.min(dedent)..];
    let cw = d.cell().0;
    let most = ((right - x) / cw).floor().max(1.0) as usize;
    let text: String = if text.chars().count() > most { text.chars().take(most.saturating_sub(1)).collect::<String>() + "…" } else { text.to_string() };
    // The gutter: "  7 |", "   |", Rust's "  = note:".
    let gutter = match text.find('|') {
        Some(k) if text[..k].trim().bytes().all(|b| b.is_ascii_digit()) => k + 1,
        _ => 0,
    };
    let (g, rest) = text.split_at(gutter);
    if !g.is_empty() {
        d.mono(x, top, g, l.faint);
    }
    let rx = x + g.chars().count() as f32 * cw;
    let t = rest.trim_start();
    // rustc's suggested change: "4 -     old", "4 +     new".
    let sign = (gutter == 0).then(|| text.trim_start().split_once(' ')).flatten().filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).and_then(|(_, r)| r.chars().next());
    let c = if carets(rest) || (gutter > 0 && t.starts_with(['^', '~']) || t.starts_with("---") && t.contains('^')) {
        // Where, marked (and its label after: "^^^ expected `i32`").
        sev_c
    } else if t.starts_with("= ") || t.starts_with("...") {
        l.dim
    } else if sign == Some('+') || t.starts_with("help:") {
        l.ok
    } else if sign == Some('-') {
        crate::desk::mix(l.fg, l.err, 0.6)
    } else {
        l.fg
    };
    d.mono(rx, top, rest, c);
}

/// The log drawn from (x, top), `w` wide: its height. `hit`: something to click.
fn lay(d: &mut crate::desk::Desk, s: &Shown, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(crate::desk::Rect, Act)) -> f32 {
    use crate::desk::{self, Btn, Rect};
    let l = d.look;
    let f = &s.found;
    let (code_all, all, errors_only, copied, open): (bool, bool, bool, Option<(Instant, u8)>, Vec<bool>) = match s.view.lock() {
        Ok(v) => (v.code, v.all, v.errors_only, v.copied, (0..f.problems.len()).map(|k| v.is_open(k)).collect()),
        Err(_) => (false, false, false, None, vec![false; f.problems.len()]),
    };
    let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
    let pad = d.u(16.0);
    let bp = (d.line_h(desk::BODY) * 1.32).round();
    let sp = (d.line_h(desk::SMALL) * 1.45).round();
    let ch = d.cell().1;
    let mut y = top + d.u(4.0);

    // The header: how it went, what was run, the counts, what failed, the buttons.
    let (errors, warnings) = (f.errors(), f.warnings());
    let worst = if errors > 0 || (f.problems.is_empty() && f.failed_run()) {
        ("✗", l.err)
    } else if warnings > 0 {
        ("!", l.warn)
    } else {
        ("✓", l.ok)
    };
    let vp = d.u(10.0);
    let icon = d.u(15.0);
    let tx = x + pad + icon * 2.0 + d.u(12.0);
    let tp = (d.line_h(desk::BIG) * 1.3).round();
    let mut right = x + w - pad;
    let mut info: Vec<(String, u32)> = Vec::new();
    if !f.failed.is_empty() {
        info.push((format!("Failed: {}", f.failed.join(", ")), l.err));
    }
    if let Some(t) = f.tests_said() {
        info.push((format!("Tests: {t}"), if f.tests.is_some_and(|t| t.1 > 0) { l.err } else { l.ok }));
    }
    if let Some(e) = f.exit.filter(|e| *e != 0) {
        info.push((format!("Exited with {e}"), l.dim));
    }
    for n in &f.notes {
        info.push((n.clone(), if n.starts_with("Only") || n.contains("-Werror") { l.warn } else { l.dim }));
    }
    // What failed, the tests, the exit and the notes: on a line together, as many as fit.
    let info_w = x + w - pad - tx;
    let sep_w = d.width(" · ", desk::SMALL, false);
    let mut info_lines: Vec<Vec<(String, u32)>> = Vec::new();
    let mut used = 0.0;
    for (t, c) in &info {
        let tw = d.width(t, desk::SMALL, false);
        match info_lines.last_mut() {
            Some(line) if used + sep_w + tw <= info_w => {
                line.push((t.clone(), *c));
                used += sep_w + tw;
            }
            _ => {
                let t = d.fit(t, desk::SMALL, false, info_w);
                used = d.width(&t, desk::SMALL, false);
                info_lines.push(vec![(t, *c)]);
            }
        }
    }
    let text_h = tp + bp + info_lines.len() as f32 * sp;
    let hh = vp * 2.0 + text_h.max(icon * 2.0);
    d.card(Rect::new(x, y, w, hh));
    disc(d, x + pad + icon, y + vp + icon, icon, worst.0, worst.1, desk::BIG);
    let ty = y + vp + ((icon * 2.0 - text_h).max(0.0) / 2.0).round();
    let by = (ty + tp / 2.0 - d.u(15.0)).round();
    if !f.problems.is_empty() {
        right = copy::buttons(d, right, by, copied, mouse, hit) - d.u(8.0);
        // The view's switches, while there's room for them and a title.
        let has_code = f.problems.iter().any(Problem::opens);
        let mut toggles: Vec<(&str, Act)> = Vec::new();
        if has_code {
            toggles.push((if code_all { "Hide code" } else { "Show code" }, Act::Stacks));
        }
        if errors > 0 && warnings + (f.problems.len() - errors - warnings) > 0 {
            toggles.push((if errors_only { "All problems" } else { "Errors only" }, Act::Filter));
        }
        for (label, act) in toggles {
            let bw = d.width(label, desk::BODY, true) + d.u(26.0);
            if right - bw < tx + d.u(180.0) {
                break;
            }
            let q = Rect::new(right - bw, by, bw, d.u(30.0));
            d.button(q, label, Btn::Normal, under(&q));
            hit(q, act);
            right = q.x - d.u(8.0);
        }
    }
    let title = d.fit(&f.name(), desk::BIG, true, (right - tx - d.u(8.0)).max(d.u(40.0)));
    d.text(tx, ty + tp / 2.0, &title, desk::BIG, true, l.fg);
    // The counts, then who said them as pills.
    let counts = if f.problems.is_empty() && !f.failed_run() {
        "No problems found".to_string()
    } else if f.problems.is_empty() {
        "Nothing recognised as an error".to_string()
    } else {
        said_lines(f)[0].clone()
    };
    let mut cx = tx + d.text(tx, ty + tp + bp / 2.0, &counts, desk::BODY, false, l.dim) + d.u(12.0);
    for t in &f.tools {
        let name = t.as_str();
        if name.is_empty() {
            continue;
        }
        let tw = d.width(name, desk::SMALL, true) + d.u(16.0);
        if cx + tw > x + w - pad {
            break;
        }
        let q = Rect::new(cx, (ty + tp + bp / 2.0 - d.u(10.0)).round(), tw, d.u(20.0));
        d.fill(q, q.h / 2.0, desk::mix(l.card, l.fg, if l.light { 0.07 } else { 0.09 }));
        d.text(q.x + d.u(8.0), q.cy(), name, desk::SMALL, true, l.dim);
        cx = q.r() + d.u(6.0);
    }
    for (k, line) in info_lines.iter().enumerate() {
        let cy = ty + tp + bp + k as f32 * sp + sp / 2.0;
        let mut ix = tx;
        for (j, (t, c)) in line.iter().enumerate() {
            if j > 0 {
                ix += d.text(ix, cy, " · ", desk::SMALL, false, l.faint);
            }
            ix += d.text(ix, cy, t, desk::SMALL, false, *c);
        }
    }
    y += hh + d.u(8.0);

    // Nothing recognised: the log's end, as it was.
    if f.problems.is_empty() {
        if f.tail.is_empty() {
            return y - top;
        }
        let card_top = y;
        let mark = d.ops.len();
        y += d.u(10.0);
        d.text(x + pad, y + sp / 2.0, "The log ends:", desk::SMALL, true, l.dim);
        y += sp + d.u(4.0);
        for t in &f.tail {
            code_line(d, t, 0, x + pad, y, x + w - pad, l.err);
            y += ch;
        }
        y += d.u(10.0);
        let over: Vec<desk::Op> = d.ops.drain(mark..).collect();
        d.card(Rect::new(x, card_top, w, y - card_top));
        d.ops.extend(over);
        return y + d.u(6.0) - top;
    }

    // The problems, by file, in one card.
    let mark = d.ops.len();
    let card_top = y;
    let visible: Vec<usize> = (0..f.problems.len()).filter(|&k| !errors_only || f.problems[k].sev == Sev::Error).collect();
    let shown = if all { visible.len() } else { visible.len().min(SHOWN) };
    let (ix, iw) = (x + pad, w - 2.0 * pad);
    let mx = ix + d.u(30.0);
    // One column for where in its file each is.
    let place_w = visible[..shown].iter().filter_map(|&k| f.problems[k].at.as_ref().map(Place::short)).map(|s| d.width(&s, desk::SMALL, false)).fold(0.0, f32::max);
    let place_w = if place_w > 0.0 { place_w.min(d.u(90.0)) + d.u(14.0) } else { 0.0 };
    let mut group: Option<String> = None;
    for (row, &k) in visible[..shown].iter().enumerate() {
        let p = &f.problems[k];
        let name = p.group();
        // A file's heading: its name, its folder, its counts; the name opens it.
        if group.as_deref() != Some(name.as_str()) {
            if row > 0 {
                d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
            }
            let gh = d.u(28.0);
            let cy = y + gh / 2.0 + d.u(1.0);
            let in_group: Vec<&Problem> = f.problems.iter().filter(|q| q.group() == name).collect();
            let (ge, gw) = (in_group.iter().filter(|q| q.sev == Sev::Error).count(), in_group.iter().filter(|q| q.sev == Sev::Warning).count());
            let mut tally = Vec::new();
            if ge > 0 {
                tally.push((n(ge, "error"), l.err));
            }
            if gw > 0 {
                tally.push((n(gw, "warning"), l.warn));
            }
            let mut tr = ix + iw;
            for (t, c) in tally.iter().rev() {
                tr = d.text_right(tr, cy, t, desk::SMALL, false, *c) - d.u(12.0);
            }
            let (dir, file) = match name.rsplit_once('/') {
                Some((dd, ff)) if p.file().is_some() => (format!("{dd}/"), ff.to_string()),
                _ => (String::new(), name.clone()),
            };
            let fw = if p.at.is_some() { link(d, hit, &file, ix, tr, cy, desk::BODY, true, l.fg, Act::Place(k as u32, 0, 0), mouse) } else { d.text(ix, cy, &file, desk::BODY, true, l.fg) };
            if !dir.is_empty() {
                let dw = (tr - (ix + fw + d.u(10.0))).max(0.0);
                let dir = d.fit_start(&dir, desk::SMALL, false, dw);
                d.text(ix + fw + d.u(10.0), cy, &dir, desk::SMALL, false, l.faint);
            }
            y += gh;
            group = Some(name);
        }
        // Its line: a mark, where, what; its flag and count; whether it opens.
        let (mark_s, c) = sev_look(&l, p.sev);
        let lh = d.u(26.0);
        let q = Rect::new(x + d.u(5.0), y, w - d.u(10.0), lh);
        let opens = p.opens();
        if opens {
            if under(&q) {
                d.fill(q, d.u(7.0), l.hover);
            }
            hit(q, Act::Open(k as u32));
        }
        let cy = y + lh / 2.0;
        disc(d, ix + d.u(10.0), cy, d.u(8.0), mark_s, c, desk::SMALL);
        let mut right = ix + iw - if opens { d.u(22.0) } else { 0.0 };
        if p.count > 1 {
            let t = format!("×{}", p.count);
            let pw = d.width(&t, desk::SMALL, true) + d.u(14.0);
            let r = Rect::new(right - pw, (cy - d.u(9.0)).round(), pw, d.u(18.0));
            d.fill(r, r.h / 2.0, desk::mix(l.card, c, if l.light { 0.14 } else { 0.2 }));
            d.text(r.x + d.u(7.0), cy, &t, desk::SMALL, true, c);
            right = r.x - d.u(6.0);
        }
        if let Some(code) = &p.code {
            let cw = (d.width(code, desk::SMALL, false) + d.u(16.0)).min(d.u(200.0)).min((right - mx) * 0.4);
            if cw > d.u(40.0) {
                let t = d.fit(code, desk::SMALL, false, cw - d.u(16.0));
                let r = Rect::new(right - cw, (cy - d.u(9.0)).round(), cw, d.u(18.0));
                d.fill(r, r.h / 2.0, desk::mix(l.card, l.fg, if l.light { 0.06 } else { 0.08 }));
                d.text(r.x + d.u(8.0), cy, &t, desk::SMALL, false, l.dim);
                right = r.x - d.u(8.0);
            }
        }
        let mut msg_x = mx;
        if place_w > 0.0 {
            if let Some(at) = p.at.as_ref().map(Place::short).filter(|s| !s.is_empty()) {
                link(d, hit, &at, mx, mx + place_w - d.u(12.0), cy, desk::SMALL, false, l.dim, Act::Place(k as u32, 0, 0), mouse);
            }
            msg_x += place_w;
        }
        let is_open = open[k];
        let msg_lines = if is_open { d.wrap(&p.msg, desk::BODY, false, (right - msg_x).max(d.u(60.0))) } else { vec![d.fit(&p.msg, desk::BODY, false, (right - msg_x).max(d.u(40.0)))] };
        d.text(msg_x, cy, msg_lines.first().map_or("", String::as_str), desk::BODY, false, l.fg);
        if opens {
            if is_open {
                d.chevron_down(ix + iw - d.u(6.0), cy, l.dim);
            } else {
                d.text_right(ix + iw - d.u(2.0), cy, "›", desk::BIG, false, l.dim);
            }
        }
        y += lh;
        if is_open {
            for m in msg_lines.iter().skip(1) {
                d.text(msg_x, y + bp / 2.0 - d.u(4.0), m, desk::BODY, false, l.fg);
                y += bp;
            }
            // Where it came from, then its code and notes; the code as far left as it goes.
            let lx = msg_x;
            let dedent = p.lines.iter().chain(&p.context).filter(|l| l.code && !l.text.trim().is_empty()).map(|l| l.text.len() - l.text.trim_start_matches(' ').len()).min().unwrap_or(0);
            // (A place in its own file: where in it, as its row says.)
            let label = |pl: &Place| if pl.line.is_some() && p.file() == Some(pl.file.as_str()) { pl.short() } else { pl.show() };
            for (j, cl) in p.context.iter().enumerate() {
                let cy = y + sp / 2.0;
                if cl.code {
                    code_line(d, &cl.text, dedent, lx, y + (sp - ch) / 2.0, ix + iw, c);
                } else {
                    let t = d.fit(&cl.text, desk::SMALL, false, (ix + iw - lx) * 0.6);
                    let tw = d.text(lx, cy, &t, desk::SMALL, false, l.faint);
                    if let Some(pl) = &cl.place {
                        link(d, hit, &label(pl), lx + tw + d.u(8.0), ix + iw, cy, desk::SMALL, false, l.dim, Act::Place(k as u32, 2, j as u16), mouse);
                    }
                }
                y += sp;
            }
            if !p.context.is_empty() {
                y += d.u(2.0);
            }
            for (j, ln) in p.lines.iter().enumerate() {
                // rustc's empty gutter lines: height, nothing more.
                if ln.code && ln.text.trim() == "|" {
                    continue;
                }
                if ln.code {
                    code_line(d, &ln.text, dedent, lx, y, ix + iw, c);
                    y += ch;
                } else if ln.text.is_empty() {
                    y += sp / 2.0;
                } else {
                    let cy = y + sp / 2.0;
                    let room = ix + iw - lx;
                    let text_w = if ln.place.is_some() { room * 0.7 } else { room };
                    let lines = d.wrap(&ln.text, desk::SMALL, false, text_w);
                    let mut tw = 0.0;
                    for (m, t) in lines.iter().take(4).enumerate() {
                        tw = d.text(lx, cy + m as f32 * sp, t, desk::SMALL, false, l.dim);
                    }
                    if let Some(pl) = &ln.place
                        && !ln.text.contains(&pl.show())
                        && p.at.as_ref() != Some(pl)
                    {
                        link(d, hit, &label(pl), lx + tw + d.u(10.0), ix + iw, cy + (lines.len().clamp(1, 4) - 1) as f32 * sp, desk::SMALL, false, l.faint, Act::Place(k as u32, 1, j as u16), mouse);
                    } else if ln.place.is_some() {
                        hit(Rect::new(lx, y, tw, sp), Act::Place(k as u32, 1, j as u16));
                    }
                    y += sp * lines.len().clamp(1, 4) as f32;
                }
            }
            y += d.u(6.0);
        }
    }
    if shown < visible.len() {
        d.row_line(x + d.u(1.0), x + w - d.u(1.0), y);
        let rh = d.u(32.0);
        let q = Rect::new(x + d.u(5.0), y + d.u(3.0), w - d.u(10.0), rh - d.u(6.0));
        if under(&q) {
            d.fill(q, d.u(7.0), l.hover);
        }
        hit(q, Act::More);
        let more = visible.len() - shown;
        d.text(mx, y + rh / 2.0, &format!("Show {} more", n(more, "problem")), desk::BODY, true, l.accent);
        y += rh;
    }
    y += d.u(4.0);
    let over: Vec<desk::Op> = d.ops.drain(mark..).collect();
    d.card(Rect::new(x, card_top, w, y - card_top));
    d.ops.extend(over);
    y + d.u(6.0) - top
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::{self, Desk};

    // Real logs (gcc 16, clang 23, binutils 2.47, LLD 23, make 4.4, ninja 1.13, Meson 1.12,
    // CMake 4.5, autoconf 2.73, Rust, Go 1.27, pytest), their folders made /p.
    const MAKE_GCC_LOG: &str = r#"make -C src -k CFLAGS="-Wall -Wextra -I../lib"
make[1]: Entering directory '/p/src'
cc -Wall -Wextra -I../lib -c main.c -o main.o
In file included from main.c:2:
../lib/util.h: In function ‘helper’:
../lib/util.h:3:32: warning: unused variable ‘unused’ [-Wunused-variable]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |                                ^~~~~~
main.c: In function ‘main’:
main.c:7:13: error: initialization of ‘int’ from ‘char *’ makes integer from pointer without a cast [-Wint-conversion]
    7 |     int x = "text";
      |             ^~~~~~
main.c:9:12: error: ‘undeclared_thing’ undeclared (first use in this function)
    9 |     return undeclared_thing;
      |            ^~~~~~~~~~~~~~~~
main.c:9:12: note: each undeclared identifier is reported only once for each function it appears in
main.c:7:9: warning: unused variable ‘x’ [-Wunused-variable]
    7 |     int x = "text";
      |         ^
../lib/util.h: At top level:
../lib/util.h:3:12: warning: ‘helper’ defined but not used [-Wunused-function]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |            ^~~~~~
make[1]: *** [Makefile:3: main.o] Error 1
cc -Wall -Wextra -I../lib -c other.c -o other.o
In file included from other.c:1:
../lib/util.h: In function ‘helper’:
../lib/util.h:3:32: warning: unused variable ‘unused’ [-Wunused-variable]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |                                ^~~~~~
other.c: In function ‘add’:
other.c:2:29: warning: unused variable ‘z’ [-Wunused-variable]
    2 | int add(int a, int b) { int z; return a + b; }
      |                             ^
../lib/util.h: At top level:
../lib/util.h:3:12: warning: ‘helper’ defined but not used [-Wunused-function]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |            ^~~~~~
make[1]: Target 'all' not remade because of errors.
make[1]: Leaving directory '/p/src'
make: *** [Makefile:2: all] Error 2
"#;
    const CLANG_LOG: &str = r#"In file included from main.c:2:
../lib/util.h:3:32: warning: unused variable 'unused' [-Wunused-variable]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |                                ^~~~~~
main.c:7:9: error: incompatible pointer to integer conversion initializing 'int' with an expression of type 'char[5]' [-Wint-conversion]
    7 |     int x = "text";
      |         ^   ~~~~~~
main.c:9:12: error: use of undeclared identifier 'undeclared_thing'
    9 |     return undeclared_thing;
      |            ^~~~~~~~~~~~~~~~
1 warning and 2 errors generated.
"#;
    const GXX_LOG: &str = r#"tmpl.cpp: In function ‘int main()’:
tmpl.cpp:4:85: error: no matching function for call to ‘push_back(const char [2])’
    4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
      |                                                                          ~~~~~~~~~~~^~~~~
  • there are 2 candidates
In file included from /usr/include/c++/16/vector:68,
                 from tmpl.cpp:1:
    • candidate 1: ‘constexpr void std::vector<_Tp, _Alloc>::push_back(const value_type&) [with _Tp = int; _Alloc = std::allocator<int>; value_type = int]’ (near match)
      /usr/include/c++/16/bits/stl_vector.h:1406:7:
       1406 |       push_back(const value_type& __x)
            |       ^~~~~~~~~
      • conversion of argument 1 would be ill-formed:
      • error: invalid conversion from ‘const char*’ to ‘std::vector<int>::value_type’ {aka ‘int’} [-fpermissive]
        tmpl.cpp:4:86:
            4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
              |                                                                                      ^~~
              |                                                                                      |
              |                                                                                      const char*
    • candidate 2: ‘constexpr void std::vector<_Tp, _Alloc>::push_back(value_type&&) [with _Tp = int; _Alloc = std::allocator<int>; value_type = int]’ (near match)
      /usr/include/c++/16/bits/stl_vector.h:1423:7:
       1423 |       push_back(value_type&& __x)
            |       ^~~~~~~~~
      • conversion of argument 1 would be ill-formed:
      • error: invalid conversion from ‘const char*’ to ‘std::vector<int>::value_type’ {aka ‘int’} [-fpermissive]
        tmpl.cpp:4:86:
            4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
              |                                                                                      ^~~
              |                                                                                      |
              |                                                                                      const char*
tmpl.cpp: In instantiation of ‘T twice(T) [with T = std::__cxx11::basic_string<char>]’:
tmpl.cpp:4:49:   required from here
    4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
      |                                            ~~~~~^~~
tmpl.cpp:3:47: error: no match for ‘operator*’ (operand types are ‘std::__cxx11::basic_string<char>’ and ‘int’)
    3 | template <typename T> T twice(T v) { return v * 2; }
      |                                             ~~^~~
"#;
    const CLANGXX_LOG: &str = r#"tmpl.cpp:4:76: error: no matching member function for call to 'push_back'
    4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
      |                                                                          ~~^~~~~~~~~
/usr/bin/../lib64/gcc/x86_64-pc-linux-gnu/16/../../../../include/c++/16/bits/stl_vector.h:1406:7: note: candidate function not viable: no known conversion from 'const char[2]' to 'const value_type' (aka 'const int') for 1st argument
 1406 |       push_back(const value_type& __x)
      |       ^         ~~~~~~~~~~~~~~~~~~~~~
/usr/bin/../lib64/gcc/x86_64-pc-linux-gnu/16/../../../../include/c++/16/bits/stl_vector.h:1423:7: note: candidate function not viable: no known conversion from 'const char[2]' to 'value_type' (aka 'int') for 1st argument
 1423 |       push_back(value_type&& __x)
      |       ^         ~~~~~~~~~~~~~~~~
tmpl.cpp:3:47: error: invalid operands to binary expression ('std::basic_string<char>' and 'int')
    3 | template <typename T> T twice(T v) { return v * 2; }
      |                                             ~ ^ ~
tmpl.cpp:4:44: note: in instantiation of function template specialization 'twice<std::basic_string<char>>' requested here
    4 | int main() { std::string s = "a"; auto t = twice(s); std::vector<int> v; v.push_back("x"); return 0; }
      |                                            ^
2 errors generated.
"#;
    const LD_LOG: &str = r#"/usr/bin/ld: /tmp/cc5JMnp5.o: in function `main':
link.c:(.text+0xa): undefined reference to `missing'
/usr/bin/ld: link.c:(.text+0x16): undefined reference to `nowhere'
collect2: error: ld returned 1 exit status
"#;
    const LLD_LOG: &str = r#"ld.lld: error: undefined symbol: missing
>>> referenced by link.c
>>>               /tmp/link-f76a30.o:(main)

ld.lld: error: undefined symbol: nowhere
>>> referenced by link.c
>>>               /tmp/link-f76a30.o:(main)
clang: error: linker command failed with exit code 1 (use -v to see invocation)
"#;
    const LD2_LOG: &str = r#"/usr/bin/ld: cannot find -lnosuchlib: No such file or directory
collect2: error: ld returned 1 exit status
"#;
    const MESON_COMPILE_LOG: &str = r#"ninja: Entering directory `/p/builddir'
[1/2] Compiling C object main.p/src_main.c.o
FAILED: [code=1] main.p/src_main.c.o 
/usr/bin/ccache cc -Imain.p -I. -I.. -I../lib -fdiagnostics-color=always -D_FILE_OFFSET_BITS=64 -Wall -Winvalid-pch -O0 -g -Wall -MD -MQ main.p/src_main.c.o -MF main.p/src_main.c.o.d -o main.p/src_main.c.o -c ../src/main.c
In file included from ../src/main.c:2:
../lib/util.h: In function ‘helper’:
../lib/util.h:3:32: warning: unused variable ‘unused’ [-Wunused-variable]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |                                ^~~~~~
../src/main.c: In function ‘main’:
../src/main.c:7:13: error: initialization of ‘int’ from ‘char *’ makes integer from pointer without a cast [-Wint-conversion]
    7 |     int x = "text";
      |             ^~~~~~
../src/main.c:9:12: error: ‘undeclared_thing’ undeclared (first use in this function)
    9 |     return undeclared_thing;
      |            ^~~~~~~~~~~~~~~~
../src/main.c:9:12: note: each undeclared identifier is reported only once for each function it appears in
../src/main.c:7:9: warning: unused variable ‘x’ [-Wunused-variable]
    7 |     int x = "text";
      |         ^
../lib/util.h: At top level:
../lib/util.h:3:12: warning: ‘helper’ defined but not used [-Wunused-function]
    3 | static int helper(int x) { int unused = 3; return x * 2; }
      |            ^~~~~~
ninja: build stopped: subcommand failed.
INFO: autodetecting backend as ninja
INFO: calculating backend command to run: /usr/bin/ninja -C /p/builddir
"#;
    const MESON_DEP_LOG: &str = r#"The Meson build system
Version: 1.12.1
Source dir: /p
Build dir: /p/b
Build type: native build

meson.build:3:11: ERROR: Expecting rparen got eof.
foo = bar(
         ^_^

A full log can be found at /p/b/meson-logs/meson-log.txt
"#;
    const MESON_DEP2_LOG: &str = r#"The Meson build system
Version: 1.12.1
Source dir: /p
Build dir: /p/b2
Build type: native build
Project name: bad
Project version: undefined
C compiler for the host machine: /usr/bin/ccache cc (gcc 16.2.1 "cc (GCC) 16.2.1 20260810")
C linker for the host machine: cc ld.bfd 2.47
Host machine cpu family: x86_64
Host machine cpu: x86_64
Found pkg-config: YES (/usr/bin/pkg-config) 3.0.11
Found CMake: /usr/bin/cmake (4.5.1)
Run-time dependency nosuchdep-xyz found: NO  (tried pkg-config and cmake)

meson.build:2:6: ERROR: Dependency "nosuchdep-xyz" not found (tried pkg-config and cmake)

A full log can be found at /p/b2/meson-logs/meson-log.txt
"#;
    const CMAKE_LOG: &str = r#"-- The C compiler identification is GNU 16.2.1
-- Detecting C compiler ABI info
-- Detecting C compiler ABI info - done
-- Check for working C compiler: /usr/bin/cc - skipped
-- Detecting C compile features
-- Detecting C compile features - done
CMake Error at CMakeLists.txt:3 (find_package):
  By not providing "FindNoSuchPackageXyz.cmake" in CMAKE_MODULE_PATH this
  project has asked CMake to find a package configuration file provided by
  "NoSuchPackageXyz", but CMake did not find one.

  Could not find a package configuration file provided by "NoSuchPackageXyz"
  with any of the following names:

    NoSuchPackageXyz.cps
    nosuchpackagexyz.cps
    NoSuchPackageXyzConfig.cmake
    nosuchpackagexyz-config.cmake

  Add the installation prefix of "NoSuchPackageXyz" to CMAKE_PREFIX_PATH or
  set "NoSuchPackageXyz_DIR" to a directory containing one of the above
  files.  If "NoSuchPackageXyz" provides a separate development package or
  SDK, be sure it has been installed.


-- Configuring incomplete, errors occurred!
"#;
    const CMAKE_BUILD_LOG: &str = r#"[ 50%] Building C object CMakeFiles/x.dir/main.c.o
/p/main.c: In function ‘main’:
/p/main.c:1:24: error: ‘nope’ undeclared (first use in this function)
    1 | int main(void){ return nope; }
      |                        ^~~~
/p/main.c:1:24: note: each undeclared identifier is reported only once for each function it appears in
make[2]: *** [CMakeFiles/x.dir/build.make:79: CMakeFiles/x.dir/main.c.o] Error 1
make[1]: *** [CMakeFiles/Makefile2:87: CMakeFiles/x.dir/all] Error 2
make: *** [Makefile:91: all] Error 2
"#;
    const CMAKE_WARN_LOG: &str = r#"-- The C compiler identification is GNU 16.2.1
-- Detecting C compiler ABI info
-- Detecting C compiler ABI info - done
-- Check for working C compiler: /usr/bin/cc - skipped
-- Detecting C compile features
-- Detecting C compile features - done
CMake Warning at CMakeLists.txt:4 (message):
  something odd


-- Configuring done (0.1s)
-- Generating done (0.0s)
-- Build files have been written to: /p/b3
"#;
    const CONFIGURE_LOG: &str = r#"checking for a BSD-compatible install... /usr/bin/install -c
checking whether sleep supports fractional seconds... yes
checking filesystem timestamp resolution... 0.01
checking whether build environment is sane... yes
checking for a race-free mkdir -p... /usr/bin/mkdir -p
checking for gawk... gawk
checking whether make sets $(MAKE)... yes
checking whether make supports nested variables... yes
checking xargs -n works... yes
checking whether UID '1000' is supported by ustar format... yes
checking whether GID '1000' is supported by ustar format... yes
checking how to create a ustar tar archive... gnutar
checking for gcc... gcc
checking whether the C compiler works... yes
checking for C compiler default output file name... a.out
checking for suffix of executables... 
checking whether we are cross compiling... no
checking for suffix of object files... o
checking whether the compiler supports GNU C... yes
checking whether gcc accepts -g... yes
checking for gcc option to enable C23 features... none needed
checking whether gcc understands -c and -o together... yes
checking whether make supports the include directive... yes (GNU style)
checking dependency style of gcc... gcc3
checking for main in -lnosuchlibxyz... no
configure: error: libnosuchlibxyz is required
"#;
    const MAKE_SEP_LOG: &str = r#"Bad.mk:2: *** missing separator.  Stop.
"#;
    const CARGO_LOG: &str = r#"   Compiling probs v0.1.0 (/p)
error[E0425]: cannot find value `y` in this scope
 --> src/main.rs:4:20
  |
4 |     println!("{}", y);
  |                    ^ not found in this scope
  |
help: a local variable with a similar name exists
  |
4 -     println!("{}", y);
4 +     println!("{}", x);
  |

error[E0308]: mismatched types
 --> src/main.rs:3:18
  |
3 |     let x: i32 = "a";
  |            ---   ^^^ expected `i32`, found `&str`
  |            |
  |            expected due to this

Some errors have detailed explanations: E0308, E0425.
For more information about an error, try `rustc --explain E0308`.
error: could not compile `probs` (bin "probs") due to 2 previous errors
"#;
    const CARGO_WARN_LOG: &str = r#"   Compiling probs v0.1.0 (/p)
warning: unused variable: `unused`
 --> src/main.rs:2:9
  |
2 |     let unused = 5;
  |         ^^^^^^ help: if this is intentional, prefix it with an underscore: `_unused`
  |
  = note: `#[warn(unused_variables)]` (part of `#[warn(unused)]`) on by default

warning: `probs` (bin "probs") generated 1 warning (run `cargo fix --bin "probs" -p probs` to apply 1 suggestion)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.07s
"#;
    const CARGO_TEST_LOG: &str = r#"   Compiling probs v0.1.0 (/p)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.09s
     Running unittests src/lib.rs (target/debug/build/probs/b09d58ec31e786f8/out/probs-b09d58ec31e786f8)

running 2 tests
test tests::fine ... ok
test tests::adds ... FAILED

failures:

---- tests::adds stdout ----

thread 'tests::adds' (450075) panicked at src/lib.rs:5:17:
assertion `left == right` failed
  left: 0
 right: 4
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    tests::adds

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--lib`
"#;
    const CLIPPY_JSON: &str = r#"{"reason":"compiler-artifact","package_id":"path+file:///p#probs@0.1.0","manifest_path":"/p/Cargo.toml","target":{"kind":["lib"],"crate_types":["lib"],"name":"probs","src_path":"/p/src/lib.rs","edition":"2024","doc":true,"doctest":true,"test":true},"profile":{"opt_level":"0","debuginfo":2,"debug_assertions":true,"overflow_checks":true,"test":false},"features":[],"filenames":["/p/target/debug/build/probs/ef25116d045fa1c4/out/libprobs-ef25116d045fa1c4.rmeta"],"executable":null,"fresh":false}
{"reason":"compiler-message","package_id":"path+file:///p#probs@0.1.0","manifest_path":"/p/Cargo.toml","target":{"kind":["bin"],"crate_types":["bin"],"name":"probs","src_path":"/p/src/main.rs","edition":"2024","doc":true,"doctest":false,"test":true},"message":{"rendered":"warning: unused variable: `unused`\n --> src/main.rs:2:9\n  |\n2 |     let unused = 5;\n  |         ^^^^^^ help: if this is intentional, prefix it with an underscore: `_unused`\n  |\n  = note: `#[warn(unused_variables)]` (part of `#[warn(unused)]`) on by default\n\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"note","message":"`#[warn(unused_variables)]` (part of `#[warn(unused)]`) on by default","rendered":null,"spans":[]},{"children":[],"code":null,"level":"help","message":"if this is intentional, prefix it with an underscore","rendered":null,"spans":[{"byte_end":26,"byte_start":20,"column_end":15,"column_start":9,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":2,"line_start":2,"suggested_replacement":"_unused","suggestion_applicability":"MachineApplicable","text":[{"highlight_end":15,"highlight_start":9,"text":"    let unused = 5;"}]}]}],"level":"warning","message":"unused variable: `unused`","spans":[{"byte_end":26,"byte_start":20,"column_end":15,"column_start":9,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":2,"line_start":2,"suggested_replacement":null,"suggestion_applicability":null,"text":[{"highlight_end":15,"highlight_start":9,"text":"    let unused = 5;"}]}],"code":{"code":"unused_variables","explanation":null}}}
{"reason":"compiler-message","package_id":"path+file:///p#probs@0.1.0","manifest_path":"/p/Cargo.toml","target":{"kind":["bin"],"crate_types":["bin"],"name":"probs","src_path":"/p/src/main.rs","edition":"2024","doc":true,"doctest":false,"test":true},"message":{"rendered":"warning: length comparison to zero\n --> src/main.rs:4:8\n  |\n4 |     if v.len() == 0 { println!(\"empty\"); }\n  |        ^^^^^^^^^^^^ help: using `is_empty` is clearer and more explicit: `v.is_empty()`\n  |\n  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.100.0/index.html#len_zero\n  = note: `#[warn(clippy::len_zero)]` on by default\n\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"help","message":"for further information visit https://rust-lang.github.io/rust-clippy/rust-1.100.0/index.html#len_zero","rendered":null,"spans":[]},{"children":[],"code":null,"level":"note","message":"`#[warn(clippy::len_zero)]` on by default","rendered":null,"spans":[]},{"children":[],"code":null,"level":"help","message":"using `is_empty` is clearer and more explicit","rendered":null,"spans":[{"byte_end":72,"byte_start":60,"column_end":20,"column_start":8,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":4,"line_start":4,"suggested_replacement":"v.is_empty()","suggestion_applicability":"MachineApplicable","text":[{"highlight_end":20,"highlight_start":8,"text":"    if v.len() == 0 { println!(\"empty\"); }"}]}]}],"level":"warning","message":"length comparison to zero","spans":[{"byte_end":72,"byte_start":60,"column_end":20,"column_start":8,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":4,"line_start":4,"suggested_replacement":null,"suggestion_applicability":null,"text":[{"highlight_end":20,"highlight_start":8,"text":"    if v.len() == 0 { println!(\"empty\"); }"}]}],"code":{"code":"clippy::len_zero","explanation":null}}}
{"reason":"compiler-message","package_id":"path+file:///p#probs@0.1.0","manifest_path":"/p/Cargo.toml","target":{"kind":["bin"],"crate_types":["bin"],"name":"probs","src_path":"/p/src/main.rs","edition":"2024","doc":true,"doctest":false,"test":true},"message":{"rendered":"warning: useless use of `vec!`\n --> src/main.rs:3:13\n  |\n3 |     let v = vec![1];\n  |             ^^^^^^^ help: you can use an array directly: `[1]`\n  |\n  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.100.0/index.html#useless_vec\n  = note: `#[warn(clippy::useless_vec)]` on by default\n\n","$message_type":"diagnostic","children":[{"children":[],"code":null,"level":"help","message":"for further information visit https://rust-lang.github.io/rust-clippy/rust-1.100.0/index.html#useless_vec","rendered":null,"spans":[]},{"children":[],"code":null,"level":"note","message":"`#[warn(clippy::useless_vec)]` on by default","rendered":null,"spans":[]},{"children":[],"code":null,"level":"help","message":"you can use an array directly","rendered":null,"spans":[{"byte_end":51,"byte_start":44,"column_end":20,"column_start":13,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":3,"line_start":3,"suggested_replacement":"[1]","suggestion_applicability":"MachineApplicable","text":[{"highlight_end":20,"highlight_start":13,"text":"    let v = vec![1];"}]}]}],"level":"warning","message":"useless use of `vec!`","spans":[{"byte_end":51,"byte_start":44,"column_end":20,"column_start":13,"expansion":null,"file_name":"src/main.rs","is_primary":true,"label":null,"line_end":3,"line_start":3,"suggested_replacement":null,"suggestion_applicability":null,"text":[{"highlight_end":20,"highlight_start":13,"text":"    let v = vec![1];"}]}],"code":{"code":"clippy::useless_vec","explanation":null}}}
{"reason":"compiler-artifact","package_id":"path+file:///p#probs@0.1.0","manifest_path":"/p/Cargo.toml","target":{"kind":["bin"],"crate_types":["bin"],"name":"probs","src_path":"/p/src/main.rs","edition":"2024","doc":true,"doctest":false,"test":true},"profile":{"opt_level":"0","debuginfo":2,"debug_assertions":true,"overflow_checks":true,"test":false},"features":[],"filenames":["/p/target/debug/build/probs/2c70044396820e4a/out/libprobs-2c70044396820e4a.rmeta"],"executable":null,"fresh":false}
{"reason":"build-finished","success":true}
"#;
    const GO_LOG: &str = r#"# probs
./main.go:6:2: declared and not used: x
./main.go:7:14: undefined: y
"#;
    const PYTEST_LOG: &str = r#"F.F                                                                      [100%]
=================================== FAILURES ===================================
___________________________________ test_add ___________________________________

    def test_add():
>       assert add(2, 2) == 4
E       assert 0 == 4
E        +  where 0 = add(2, 2)

tests/test_calc.py:4: AssertionError
___________________________________ test_err ___________________________________

    def test_err():
>       raise ValueError("bad value")
E       ValueError: bad value

tests/test_calc.py:10: ValueError
=========================== short test summary info ============================
FAILED tests/test_calc.py::test_add - assert 0 == 4
FAILED tests/test_calc.py::test_err - ValueError: bad value
2 failed, 1 passed in 0.01s
"#;
    const PYTRACE_LOG: &str = r#"Traceback (most recent call last):
  File "/p/crash.py", line 4, in <module>
    f()
    ~^^
  File "/p/crash.py", line 3, in f
    return undefined_name
           ^^^^^^^^^^^^^^
NameError: name 'undefined_name' is not defined
"#;

    fn parsed(text: &str, base: &str) -> Found {
        parse(text, Path::new(base))
    }

    fn one<'a>(f: &'a Found, msg: &str) -> &'a Problem {
        f.problems.iter().find(|p| p.msg.contains(msg)).unwrap_or_else(|| panic!("{msg} in {:#?}", f.problems.iter().map(|p| &p.msg).collect::<Vec<_>>()))
    }

    #[test]
    fn gcc_through_make_its_repeats_once_its_function_its_folders_and_what_failed() {
        let f = parsed(MAKE_GCC_LOG, "/p");
        assert_eq!((f.errors(), f.warnings(), f.files()), (2, 4, 3));
        assert_eq!(f.tools, ["gcc", "make"]);
        assert_eq!(f.failed, ["main.o"], "make's own target, not the ones above it saying their child failed");
        // Errors first, a file's together, in its order; paths from the folder make entered.
        let e = &f.problems[0];
        assert_eq!((e.sev, e.at.as_ref().unwrap().show().as_str()), (Sev::Error, "/p/src/main.c:7:13"));
        assert_eq!(e.msg, "initialization of ‘int’ from ‘char *’ makes integer from pointer without a cast");
        assert_eq!(e.code.as_deref(), Some("-Wint-conversion"));
        assert_eq!(e.context[0].text, "In function ‘main’");
        assert!(e.lines.iter().any(|l| l.code && l.text.contains("int x = \"text\";")) && e.lines.iter().any(|l| carets(&l.text)));
        let undeclared = one(&f, "‘undeclared_thing’ undeclared");
        assert_eq!(undeclared.context[0].text, "In function ‘main’", "a function's context holds for each problem in it");
        assert!(undeclared.lines.iter().any(|l| l.text.starts_with("note: each undeclared") && !l.code));
        // The header's warnings, from both files that include it: once each, counted.
        let unused = one(&f, "unused variable ‘unused’");
        assert_eq!((unused.count, unused.at.as_ref().unwrap().show().as_str()), (2, "/p/lib/util.h:3:32"));
        assert_eq!(unused.context.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["In function ‘helper’", "included from"]);
        assert_eq!(unused.context[1].place.as_ref().unwrap().show(), "/p/src/main.c:2");
        assert_eq!(one(&f, "defined but not used").count, 2);
        assert_eq!(one(&f, "unused variable ‘z’").context[0].text, "In function ‘add’");
    }

    #[test]
    fn clang_and_gcc_16s_nested_notes_and_templates() {
        let c = parsed(CLANG_LOG, "/p/src");
        assert_eq!((c.errors(), c.warnings()), (2, 1));
        assert_eq!(c.tools, ["clang"], "told by its \"N warnings and M errors generated.\"");
        assert_eq!(one(&c, "use of undeclared identifier").at.as_ref().unwrap().show(), "/p/src/main.c:9:12");
        let g = parsed(GXX_LOG, "/p/src");
        assert_eq!((g.errors(), g.tools.clone()), (2, vec!["gcc".to_string()]));
        let push = one(&g, "no matching function for call to ‘push_back");
        assert!(push.lines.iter().any(|l| l.text == "• there are 2 candidates" && !l.code));
        assert!(push.lines.iter().any(|l| l.text == "included from" && l.place.as_ref().is_some_and(|p| p.show() == "/usr/include/c++/16/vector:68")));
        assert!(push.lines.iter().any(|l| l.place.as_ref().is_some_and(|p| p.show() == "/usr/include/c++/16/bits/stl_vector.h:1406:7")), "gcc 16's place on a line of its own");
        let times = one(&g, "no match for ‘operator*’");
        assert!(times.context.iter().any(|c| c.text.starts_with("In instantiation of ‘T twice(T)")));
        assert!(times.context.iter().any(|c| c.text == "required from here" && c.place.as_ref().is_some_and(|p| p.show() == "/p/src/tmpl.cpp:4:49")));
        let cx = parsed(CLANGXX_LOG, "/p/src");
        let ops = one(&cx, "invalid operands to binary expression");
        assert!(ops.lines.iter().any(|l| l.text.starts_with("note: in instantiation of function template") && l.place.as_ref().is_some_and(|p| p.show() == "/p/src/tmpl.cpp:4:44")));
    }

    #[test]
    fn linkers_a_symbol_once_with_where_its_wanted() {
        let bfd = parsed(LD_LOG, "/p/src");
        assert_eq!((bfd.errors(), bfd.tools.clone()), (2, vec!["ld".to_string()]));
        let m = one(&bfd, "undefined reference to `missing'");
        assert_eq!(m.at.as_ref().unwrap().show(), "/p/src/link.c");
        assert_eq!(m.lines[0].text, "referenced in function main");
        assert_eq!(one(&bfd, "`nowhere'").lines[0].text, "referenced in function main", "the function holds for the references after it");
        let lld = parsed(LLD_LOG, "/p/src");
        let m = one(&lld, "undefined symbol: missing");
        assert_eq!((m.tool, m.at.as_ref().unwrap().show().as_str()), (Tool::Lld, "/p/src/link.c"));
        assert!(m.lines.iter().any(|l| l.text == "/tmp/link-f76a30.o:(main)"));
        assert_eq!(lld.errors(), 2, "clang's \"linker command failed\" is the link failing, said already");
        let lib = parsed(LD2_LOG, "/p");
        assert_eq!(lib.problems.iter().map(|p| p.msg.as_str()).collect::<Vec<_>>(), ["cannot find -lnosuchlib"]);
        // The same symbol from many places: one problem, each place a line.
        let many = "/usr/bin/ld: a.o: in function `f':\na.c:(.text+0x5): undefined reference to `gone'\n/usr/bin/ld: b.o: in function `g':\nb.c:(.text+0x9): undefined reference to `gone'\ncollect2: error: ld returned 1 exit status\n";
        let f = parsed(many, "/p");
        assert_eq!((f.problems.len(), f.problems[0].count), (1, 2));
        assert_eq!(f.problems[0].lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["referenced in function f", "referenced in function g"]);
        // Only the driver's word that it failed: that much is known.
        let bare = parsed("collect2: error: ld returned 1 exit status\n", "/p");
        assert_eq!(bare.problems[0].msg, "the link failed");
    }

    #[test]
    fn meson_ninja_cmake_configure_and_make_their_own_ways() {
        let m = parsed(MESON_COMPILE_LOG, "/p");
        assert_eq!((m.errors(), m.warnings()), (2, 3));
        assert_eq!(m.failed, ["main.p/src_main.c.o"]);
        assert_eq!(one(&m, "undeclared").at.as_ref().unwrap().file, "/p/src/main.c", "from ninja's folder, the build dir");
        assert!(m.tools.contains(&"ninja".to_string()));
        let dep = parsed(MESON_DEP2_LOG, "/p");
        let d = one(&dep, "Dependency \"nosuchdep-xyz\" not found");
        assert_eq!((d.tool, d.at.as_ref().unwrap().show().as_str()), (Tool::Meson, "/p/meson.build:2:6"));
        assert_eq!(d.context[0].text, "Run-time dependency nosuchdep-xyz found: NO");
        assert!(dep.notes[0].starts_with("Meson's full log: /p/b2/meson-logs/meson-log.txt"));
        let syntax = parsed(MESON_DEP_LOG, "/p");
        assert_eq!(one(&syntax, "Expecting rparen").lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["foo = bar(", "         ^_^"]);
        let c = parsed(CMAKE_LOG, "/p");
        let e = &c.problems[0];
        assert_eq!((e.tool, e.code.as_deref(), e.at.as_ref().unwrap().show().as_str()), (Tool::Cmake, Some("find_package"), "/p/CMakeLists.txt:3"));
        assert!(e.msg.starts_with("By not providing \"FindNoSuchPackageXyz.cmake\" in CMAKE_MODULE_PATH this project") && e.msg.ends_with("but CMake did not find one."));
        assert!(e.lines.iter().any(|l| l.text == "NoSuchPackageXyzConfig.cmake"));
        assert_eq!(parsed(CMAKE_WARN_LOG, "/p").problems[0].msg, "something odd");
        let b = parsed(CMAKE_BUILD_LOG, "/p");
        assert_eq!((b.errors(), b.failed.clone()), (1, vec!["CMakeFiles/x.dir/main.c.o".to_string()]));
        let conf = parsed(CONFIGURE_LOG, "/p");
        let e = &conf.problems[0];
        assert_eq!((e.tool, e.msg.as_str(), e.context[0].text.as_str()), (Tool::Autotools, "libnosuchlibxyz is required", "checking for main in -lnosuchlibxyz... no"));
        let sep = parsed(MAKE_SEP_LOG, "/p");
        assert_eq!((sep.problems[0].msg.as_str(), sep.problems[0].at.as_ref().unwrap().show().as_str()), ("missing separator", "/p/Bad.mk:2"));
    }

    #[test]
    fn rust_as_people_read_it_as_cargo_writes_json_and_its_tests() {
        let r = parsed(CARGO_LOG, "/p");
        assert_eq!(r.failed, ["probs"]);
        let e = one(&r, "cannot find value `y` in this scope");
        assert_eq!((e.code.as_deref(), e.at.as_ref().unwrap().show().as_str()), (Some("E0425"), "/p/src/main.rs:4:20"));
        assert!(e.lines.iter().any(|l| l.text == "help: a local variable with a similar name exists" && !l.code));
        assert!(e.lines.iter().any(|l| l.code && l.text.contains("println!(\"{}\", y);")));
        assert_eq!(r.errors(), 2, "not \"could not compile\" nor \"Some errors have detailed explanations\"");
        let w = parsed(CARGO_WARN_LOG, "/p");
        assert_eq!((w.warnings(), w.problems[0].code.as_deref()), (1, Some("unused_variables")), "the lint, from its note");
        // JSON: paths from the workspace (the target's own file, less its name).
        let j = parsed(CLIPPY_JSON, "/elsewhere");
        assert_eq!(j.warnings(), 3);
        let len = one(&j, "length comparison to zero");
        assert_eq!((len.tool, len.code.as_deref(), len.at.as_ref().unwrap().show().as_str()), (Tool::Clippy, Some("clippy::len_zero"), "/p/src/main.rs:4:8"));
        assert!(len.lines.iter().any(|l| l.code && l.text.contains("if v.len() == 0")));
        assert_eq!(j.tools, ["rustc", "clippy"]);
        let t = parsed(CARGO_TEST_LOG, "/p");
        assert_eq!((t.tests, t.failed.clone()), (Some((1, 1)), vec!["tests::adds".to_string()]));
        let e = &t.problems[0];
        assert_eq!((e.msg.as_str(), e.at.as_ref().unwrap().show().as_str()), ("assertion `left == right` failed", "/p/src/lib.rs:5:17"));
        assert_eq!(e.context[0].text, "test tests::adds");
        assert_eq!(e.lines.iter().map(|l| l.text.trim()).collect::<Vec<_>>(), ["left: 0", "right: 4"]);
    }

    #[test]
    fn go_python_pytest_typescript_and_dotnet() {
        let g = parsed(GO_LOG, "/p");
        assert_eq!(
            g.problems.iter().map(|p| (p.at.as_ref().unwrap().show(), p.msg.as_str())).collect::<Vec<_>>(),
            [("/p/main.go:6:2".to_string(), "declared and not used: x"), ("/p/main.go:7:14".to_string(), "undefined: y")]
        );
        let tb = parsed(PYTRACE_LOG, "/p");
        let e = &tb.problems[0];
        assert_eq!((e.msg.as_str(), e.at.as_ref().unwrap().show().as_str()), ("NameError: name 'undefined_name' is not defined", "/p/crash.py:3"));
        assert!(e.lines.iter().any(|l| l.text == "in f" && l.place.is_some()));
        let py = parsed(PYTEST_LOG, "/p");
        assert_eq!((py.errors(), py.tests), (2, Some((1, 2))));
        let a = one(&py, "assert 0 == 4");
        assert_eq!((a.at.as_ref().unwrap().show().as_str(), a.context[0].text.as_str()), ("/p/tests/test_calc.py:4", "test test_add"));
        assert!(a.lines.iter().any(|l| l.text.contains("where 0 = add(2, 2)")));
        assert_eq!(py.failed, ["tests/test_calc.py::test_add", "tests/test_calc.py::test_err"]);
        // tsc (both ways) and dotnet, its summary's repeats not counted again.
        let ts = parsed("src/a.ts(3,7): error TS2322: Type 'string' is not assignable to type 'number'.\nsrc/b.ts:9:1 - error TS2304: Cannot find name 'x'.\n", "/p");
        assert_eq!(
            ts.problems.iter().map(|p| (p.tool, p.code.clone().unwrap(), p.at.as_ref().unwrap().show())).collect::<Vec<_>>(),
            [(Tool::TypeScript, "TS2322".into(), "/p/src/a.ts:3:7".into()), (Tool::TypeScript, "TS2304".into(), "/p/src/b.ts:9:1".into())]
        );
        let dn = "/p/App/Program.cs(10,13): error CS0103: The name 'x' does not exist in the current context [/p/App/App.csproj]\n/p/App/Program.cs(4,8): warning CS0168: The variable 'e' is declared but never used [/p/App/App.csproj]\n\nBuild FAILED.\n\n/p/App/Program.cs(4,8): warning CS0168: The variable 'e' is declared but never used [/p/App/App.csproj]\n/p/App/Program.cs(10,13): error CS0103: The name 'x' does not exist in the current context [/p/App/App.csproj]\n    1 Warning(s)\n    1 Error(s)\n";
        let d = parsed(dn, "/p");
        assert_eq!((d.errors(), d.warnings(), d.problems[0].count, d.tools.clone()), (1, 1, 1, vec![".NET".to_string()]));
    }

    // pwsh 7.7's errors as it prints them (its own view, then the older one) and Pester 6.2's
    // failed tests, colours and all; folders made /p.
    const PWSH_LOG: &str = "start
\x1b[31;1mGet-FooBarThing: \x1b[0m/p/runtime.ps1:2
\x1b[36;1mLine |\x1b[0m
\x1b[36;1m\x1b[36;1m   2 | \x1b[0m \x1b[36;1mGet-FooBarThing\x1b[0m -Name x
\x1b[36;1m     | \x1b[31;1m ~~~~~~~~~~~~~~~\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mThe term 'Get-FooBarThing' is not recognized as a name of a cmdlet,\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mfunction, script file, or executable program. Check the spelling of the\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mname, or if a path was included, verify that the path is correct and try\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1magain.\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[0m
\x1b[31;1mRuntimeException: \x1b[0m/p/runtime.ps1:3
\x1b[36;1mLine |\x1b[0m
\x1b[36;1m\x1b[36;1m   3 | \x1b[0m \x1b[36;1m$x = 1 / 0\x1b[0m
\x1b[36;1m     | \x1b[31;1m ~~~~~~~~~~\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mAttempted to divide by zero.\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[0m
\x1b[31;1mGet-ChildItem: \x1b[0m/p/runtime.ps1:4
\x1b[36;1mLine |\x1b[0m
\x1b[36;1m\x1b[36;1m   4 | \x1b[0m \x1b[36;1mGet-ChildItem -Path /nonexistent/thing -ErrorAction Continue\x1b[0m
\x1b[36;1m     | \x1b[31;1m ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mCannot find path '/nonexistent/thing' because it does not exist.\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[0m
\x1b[31;1mException: \x1b[0m/p/runtime.ps1:5
\x1b[36;1mLine |\x1b[0m
\x1b[36;1m\x1b[36;1m   5 | \x1b[0m \x1b[36;1mthrow \"custom failure here\"\x1b[0m
\x1b[36;1m     | \x1b[31;1m ~~~~~~~~~~~~~~~~~~~~~~~~~~~\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mcustom failure here\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[0m
";
    const PWSH_PARSE_LOG: &str = "\x1b[31;1mParserError: \x1b[0m/p/broken.ps1:2
\x1b[36;1mLine |\x1b[0m
\x1b[36;1m\x1b[36;1m   2 | \x1b[0m     param([string]$Name\x1b[36;1m\x1b[0m
\x1b[36;1m\x1b[0m\x1b[36;1m     | \x1b[31;1m                        ~\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1mMissing ')' in function parameter list.\x1b[0m
\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[0m
";
    const PWSH_NORMAL_LOG: &str = "start
\x1b[31;1mGet-FooBarThing : \x1b[31;1mThe term 'Get-FooBarThing' is not recognized as a name of a cmdlet, function, script file, or executable program.\x1b[0m
\x1b[31;1m\x1b[31;1mCheck the spelling of the name, or if a path was included, verify that the path is correct and try again.\x1b[0m
\x1b[31;1m\x1b[31;1mAt /p/runtime.ps1:2 char:1\x1b[0m
\x1b[31;1m\x1b[31;1m+ Get-FooBarThing -Name x\x1b[0m
\x1b[31;1m\x1b[31;1m+ ~~~~~~~~~~~~~~~\x1b[0m
\x1b[31;1m\x1b[31;1m+ CategoryInfo          : ObjectNotFound: (Get-FooBarThing:String) [], CommandNotFoundException\x1b[0m
\x1b[31;1m\x1b[31;1m+ FullyQualifiedErrorId : CommandNotFoundException\x1b[0m
\x1b[31;1m\x1b[31;1mAttempted to divide by zero.\x1b[0m
\x1b[31;1m\x1b[31;1mAt /p/runtime.ps1:3 char:1\x1b[0m
\x1b[31;1m\x1b[31;1m+ $x = 1 / 0\x1b[0m
\x1b[31;1m\x1b[31;1m+ ~~~~~~~~~~\x1b[0m
\x1b[31;1m\x1b[31;1m+ CategoryInfo          : NotSpecified: (:) [], RuntimeException\x1b[0m
\x1b[31;1m\x1b[31;1m+ FullyQualifiedErrorId : RuntimeException\x1b[0m
\x1b[31;1mGet-ChildItem : \x1b[31;1mCannot find path '/nonexistent/thing' because it does not exist.\x1b[0m
\x1b[31;1m\x1b[31;1mAt /p/runtime.ps1:4 char:1\x1b[0m
\x1b[31;1m\x1b[31;1m+ Get-ChildItem -Path /nonexistent/thing -ErrorAction Continue\x1b[0m
\x1b[31;1m\x1b[31;1m+ ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~\x1b[0m
\x1b[31;1m\x1b[31;1m+ CategoryInfo          : ObjectNotFound: (/nonexistent/thing:String) [Get-ChildItem], ItemNotFoundException\x1b[0m
\x1b[31;1m\x1b[31;1m+ FullyQualifiedErrorId : PathNotFound,Microsoft.PowerShell.Commands.GetChildItemCommand\x1b[0m
\x1b[31;1m\x1b[31;1mcustom failure here\x1b[0m
\x1b[31;1m\x1b[31;1mAt /p/runtime.ps1:5 char:1\x1b[0m
\x1b[31;1m\x1b[31;1m+ throw \"custom failure here\"\x1b[0m
\x1b[31;1m\x1b[31;1m+ ~~~~~~~~~~~~~~~~~~~~~~~~~~~\x1b[0m
\x1b[31;1m\x1b[31;1m+ CategoryInfo          : OperationStopped: (custom failure here:String) [], RuntimeException\x1b[0m
\x1b[31;1m\x1b[31;1m+ FullyQualifiedErrorId : custom failure here\x1b[0m
";
    const PESTER_LOG: &str = "\x1b[95m
\x1b[95mRunning tests from 1 files.\x1b[0m
\x1b[91m[-] Get-Thing.adds one to ten\x1b[0m\x1b[90m 44ms\x1b[0m
\x1b[91m Expected 12, but got 11.
\x1b[91m at Get-Thing 10 | Should -Be 12, /p/thing.Tests.ps1:9\x1b[0m
\x1b[91m[-] Get-Thing.with strings.throws on null\x1b[0m\x1b[90m 25ms\x1b[0m
\x1b[91m Expected an exception to be thrown, but no exception was thrown.
\x1b[91m at { Get-Thing $null } | Should -Throw, /p/thing.Tests.ps1:13\x1b[0m
\x1b[97mTests completed in 599ms\x1b[0m
\x1b[97mTests Passed: 1, \x1b[0m\x1b[91mFailed: 2, \x1b[0m\x1b[90mSkipped: 0, \x1b[0m\x1b[90mInconclusive: 0, \x1b[0m\x1b[90mNotRun: 0\x1b[0m
";

    #[test]
    fn powershell_and_pester_as_they_print() {
        let r = parsed(PWSH_LOG, "/p");
        assert_eq!(
            r.problems.iter().map(|p| (p.at.as_ref().unwrap().show(), p.code.clone().unwrap(), p.msg.as_str())).collect::<Vec<_>>(),
            [
                (
                    "/p/runtime.ps1:2:1".to_string(),
                    "Get-FooBarThing".to_string(),
                    "The term 'Get-FooBarThing' is not recognized as a name of a cmdlet, function, script file, or executable program. Check the spelling of the name, or if a path was included, verify that the path is correct and try again."
                ),
                ("/p/runtime.ps1:3:1".into(), "RuntimeException".into(), "Attempted to divide by zero."),
                ("/p/runtime.ps1:4:1".into(), "Get-ChildItem".into(), "Cannot find path '/nonexistent/thing' because it does not exist."),
                ("/p/runtime.ps1:5:1".into(), "Exception".into(), "custom failure here"),
            ]
        );
        assert_eq!(r.tools, ["PowerShell"]);
        assert!(r.problems[0].lines.iter().all(|l| l.code) && r.problems[0].lines.len() == 2, "its line and its marks");
        // A parse error: where in the line, from its mark.
        let pe = parsed(PWSH_PARSE_LOG, "/p");
        assert_eq!((pe.problems[0].at.as_ref().unwrap().show(), pe.problems[0].code.as_deref()), ("/p/broken.ps1:2:24".to_string(), Some("ParserError")));
        // The older view: the message before "At", the program's own output not in it.
        let n = parsed(PWSH_NORMAL_LOG, "/p");
        assert_eq!(n.errors(), 4);
        let first = &n.problems[0];
        assert_eq!((first.at.as_ref().unwrap().show().as_str(), first.code.as_deref()), ("/p/runtime.ps1:2:1", Some("Get-FooBarThing")));
        assert!(first.msg.starts_with("The term 'Get-FooBarThing'") && first.msg.ends_with("try again."), "{}", first.msg);
        assert_eq!(n.problems[3].code.as_deref(), Some("custom failure here"));
        assert!(n.problems.iter().all(|p| !p.lines.iter().any(|l| l.text.contains("CategoryInfo"))));
        // Windows PowerShell's, indented, on a Windows path.
        let w = parsed(
            "Get-FooBarThing : The term 'Get-FooBarThing' is not recognized as the name of a cmdlet.\nAt C:\\scripts\\run.ps1:2 char:5\n+     Get-FooBarThing -Name x\n+     ~~~~~~~~~~~~~~~\n    + CategoryInfo          : ObjectNotFound: (Get-FooBarThing:String) [], CommandNotFoundException\n    + FullyQualifiedErrorId : CommandNotFoundException\n",
            "/p",
        );
        let e = &w.problems[0];
        assert_eq!((e.at.as_ref().unwrap().line, e.at.as_ref().unwrap().col, e.code.as_deref()), (Some(2), Some(5), Some("Get-FooBarThing")));
        assert!(e.at.as_ref().unwrap().file.ends_with("run.ps1") && e.lines.len() == 2);
        // Pester: each failed test, where in the test file, and the count.
        let t = parsed(PESTER_LOG, "/p");
        assert_eq!((t.tests, t.failed.clone()), (Some((1, 2)), vec!["Get-Thing.adds one to ten".to_string(), "Get-Thing.with strings.throws on null".to_string()]));
        let a = &t.problems[0];
        assert_eq!((a.tool, a.msg.as_str(), a.at.as_ref().unwrap().show().as_str()), (Tool::Pester, "Expected 12, but got 11.", "/p/thing.Tests.ps1:9"));
        assert_eq!(a.context[0].text, "test Get-Thing.adds one to ten");
        assert!(a.lines.iter().any(|l| l.code && l.text.contains("Should -Be 12")));
        assert!(t.reply().contains("Tests: 1 passed, 2 failed."));
    }

    #[test]
    fn any_program_by_its_own_name_and_the_logs_end_when_nothing_is_known() {
        let f = parsed(
            "pkg-config: error: Package 'gtk5' was not found\nlibtool:   error: cannot find the library 'libz.la'\n\x1b[01m\x1b[Ksrc/a.c:3:1:\x1b[m\x1b[K \x1b[01;31m\x1b[Kerror: \x1b[m\x1b[Kexpected ‘;’\n",
            "/p",
        );
        assert_eq!(
            f.problems.iter().map(|p| (p.by.as_str(), p.msg.as_str())).collect::<Vec<_>>(),
            [("pkg-config", "Package 'gtk5' was not found"), ("libtool", "cannot find the library 'libz.la'"), ("C/C++", "expected ‘;’")],
            "a file's after those in none, as they came"
        );
        assert_eq!((f.problems[0].heading().as_str(), f.problems[1].tool), ("pkg-config", Tool::Autotools));
        // A log nothing in is known: its "error:" lines, else its end.
        let loose = parsed("Downloading…\nerror: externally-managed-environment\n", "/p");
        assert_eq!(loose.problems[0].msg, "externally-managed-environment");
        assert_eq!(parsed("step 1 ok\nSegmentation fault (core dumped)\n", "/p").problems[0].msg, "Segmentation fault (core dumped)");
        let mut quiet = parsed("step 1\nstep 2\n\nall done\n", "/p");
        quiet.exit = Some(0);
        assert!(quiet.problems.is_empty() && quiet.tail == ["step 1", "step 2", "all done"]);
        assert!(quiet.reply().contains("no errors or warnings. Its last lines:\nstep 1"));
        quiet.exit = Some(3);
        assert!(quiet.reply().contains("It exited with 3. Nothing in the log was recognised as an error."));
        // A progress line's last state; grep's output isn't a problem.
        assert!(parsed("src/a.c:12:    let x = 1;\nREADME.md:3:fix this\n", "/p").problems.is_empty());
        assert_eq!(clean("50%\r100%\r\nok\n"), ["100%", "ok", ""]);
    }

    #[test]
    fn claude_hears_the_errors_in_full_and_the_warnings_in_short() {
        let mut f = parsed(MAKE_GCC_LOG, "/p");
        f.title = "make -k".into();
        f.exit = Some(2);
        f.shorten(Path::new("/p"));
        let said = f.reply();
        assert!(said.starts_with("Shown to the user: make -k (gcc, make): 2 errors, 4 warnings in 3 files. It exited with 2. Failed: main.o.\nErrors:\n1. src/main.c:7:13: initialization of ‘int’ from ‘char *’ makes integer from pointer without a cast [-Wint-conversion] (In function ‘main’)\n2. src/main.c:9:12: ‘undeclared_thing’ undeclared (first use in this function) (In function ‘main’)\n   note: each undeclared identifier is reported only once for each function it appears in\nWarnings, in short:\n"), "{said}");
        assert!(said.contains("\n- lib/util.h:3:32: unused variable ‘unused’ [-Wunused-variable] ×2 (In function ‘helper’)"), "{said}");
        // Many warnings: the first few, then the rest by flag.
        let many: String = (1..=30).map(|k| format!("a.c:{k}:1: warning: thing {k} [-W{}]\n", if k % 3 == 0 { "three" } else { "other" })).collect();
        let said = parsed(&many, "/p").reply();
        assert!(said.contains("… and 18 more (-Wother ×12, -Wthree ×6)."), "{said}");
        // Notes among the warnings are said to be notes.
        let mut f = parsed("a.c:1:1: warning: thing [-Wother]\n", "/p");
        f.problems.push(Problem::new(Sev::Note, Tool::Graph, "Its Graph commands need User.Read"));
        let said = f.reply();
        assert!(said.contains("\nWarnings and notes:\n- /p/a.c:1:1: thing [-Wother]\n- note: Its Graph commands need User.Read"), "{said}");
        f.problems.remove(0);
        assert!(f.reply().contains("\nNotes:\n- Its Graph"), "{}", f.reply());
    }

    #[test]
    fn it_draws_by_file_opens_filters_and_copies() {
        let mut f = desk::test_fonts();
        let look = desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut found = parsed(MAKE_GCC_LOG, "/p");
        found.title = "make -k".into();
        found.shorten(Path::new("/p"));
        let s = Shown::new(found);
        let draw = |f: &mut crate::fonts::Fonts, w: f32| {
            let mut d = Desk::new(f, look, 1.0);
            let mut acts = Vec::new();
            let h = lay(&mut d, &s, 0.0, 0.0, w, None, &mut |r, a| acts.push((r, a)));
            let texts: Vec<String> = d.ops.iter().filter_map(|o| if let desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect();
            (h, acts, texts)
        };
        let (h, acts, texts) = draw(&mut f, 1100.0);
        for want in ["make -k", "2 errors, 4 warnings in 3 files", "Failed: main.o", "main.c", "util.h", "7:13", "-Wint-conversion", "×2", "Copy", "Errors only", "Show code"] {
            assert!(texts.iter().any(|t| t.contains(want)), "{want} in {texts:?}");
        }
        for a in [Act::Copy(0), Act::Copy(1), Act::Filter, Act::Stacks, Act::Open(0), Act::Place(0, 0, 0)] {
            assert!(acts.iter().any(|x| x.1 == a), "{a:?}");
        }
        assert_eq!(place(&s, 0, 0, 0).unwrap().show(), "src/main.c:7:13");
        // Open: taller, its code shown; errors only: shorter.
        act(&s, Act::Open(0));
        let (open_h, _, _) = draw(&mut f, 1100.0);
        assert!(open_h > h + 40.0, "{open_h} {h}");
        act(&s, Act::Open(0));
        act(&s, Act::Filter);
        let (only_h, _, texts) = draw(&mut f, 1100.0);
        assert!(only_h < h && !texts.iter().any(|t| t.contains("unused variable ‘z’")) && texts.iter().any(|t| t == "All problems"));
        // Narrow: the switches give way to the title; Copy stays.
        let (_, acts, _) = draw(&mut f, 520.0);
        assert!(acts.iter().any(|x| x.1 == Act::Copy(0)) && !acts.iter().any(|x| x.1 == Act::Stacks));
        // Copied: Markdown with the errors' code; HTML for mail and chat.
        let Clip::Text(md) = clip(&s, 1) else { panic!() };
        assert!(md.starts_with("**make -k**  \n2 errors, 4 warnings in 3 files  \nFailed: main.o\n\n`src/main.c`\n- **error** `7:13` initialization of"), "{md}");
        assert!(md.contains("  ```\n      7 |     int x = \"text\";\n"), "{md}");
        let Clip::Rich { html, plain } = clip(&s, 0) else { panic!() };
        assert!(html.contains("<pre style=") && html.contains(">error</span>") && html.contains("src/main.c"));
        assert!(plain.contains("\nerror src/main.c:7:13: initialization of"), "{plain}");
    }

    #[test]
    fn it_reads_the_log_given_from_the_folder_given() {
        let dir = std::env::temp_dir().join(format!("crud-problems-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("build.log"), "../src/x.c:2:5: error: oops\n").unwrap();
        let log = dir.join("build.log").to_string_lossy().into_owned();
        let (said, bad, f) = run(&serde_json::json!({"path": log, "dir": "build", "title": "ninja", "exit_code": 1}), &dir, None);
        assert!(!bad && said.starts_with("Shown to the user: ninja (C/C++): 1 error in 1 file. It exited with 1.\nErrors:\n1. src/x.c:2:5: oops"), "{said}");
        assert_eq!(f.unwrap().exit, Some(1));
        assert!(run(&serde_json::json!({"path": "build.log"}), &dir, None).1, "a relative path isn't taken");
        let (said, bad, _) = run(&serde_json::json!({"path": dir.join("none.log").to_string_lossy()}), &dir, None);
        assert!(bad && said.starts_with("Not found"), "{said}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
