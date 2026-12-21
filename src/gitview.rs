//! The git page: a repository's history as GitHub shows it, and what each commit changed.
//!
//! On the left, the commits newest first, by day ("Commits on Dec 12, 2026"): the subject, who
//! and when, the short hash, and the branches and tags there. Changes not committed yet come
//! first when there are any. On the right, the one chosen: its message, who and when, the files
//! it changed (+ −, in GitHub's five little blocks), then each file's changes with the old and
//! new line numbers, coloured as the conversation colours code. A file in the list jumps to its
//! changes.
//!
//! Git runs in a thread (the page draws meanwhile), in the tab's sandbox when it has one and
//! without the network, and none of the repository's own programs run: no fsmonitor, hooks,
//! external diff, textconv, pager or signature checks. So a repository Claude can write to (its
//! .git/config) can't have the page run something outside the sandbox.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crate::desk::{BIG, BODY, Btn, Desk, Look, Rect, SMALL, TITLE, mix};
use crate::engine::Waker;
use crate::keys::{Key, Mods};
use crate::scroll::BarId;
use crate::theme::ColourMap;
use crate::ui::{Mouse, Pointer};

/// Crud-Code's tool that opens this page (`show_git`), as the engine names it.
pub const GIT_TOOL: &str = "mcp__crud__show_git";

/// Commits asked for at a time (more as the list is scrolled to its end).
const PAGE: usize = 200;
/// Most lines of changes read for one commit: past it, the rest of its files are listed only.
const MOST_LINES: usize = 40_000;
/// Files not tracked yet: how many are shown, and their text up to this size.
const MOST_NEW: usize = 200;
const MOST_NEW_SIZE: u64 = 256 << 10;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub hash: String,
    pub author: String,
    pub when: i64,
    /// Branches and tags here ("HEAD -> main", "tag: v0.4.0"), as git names them.
    pub refs: Vec<String>,
    pub parents: usize,
    pub subject: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineKind {
    Hunk,
    Ctx,
    Add,
    Del,
    /// "No newline at end of file".
    Note,
}

/// A line of a file's changes: its numbers before and after (0: none), its text (tabs expanded),
/// and its code's colours (byte ranges of `text`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DLine {
    pub kind: LineKind,
    pub old: u32,
    pub new: u32,
    pub text: String,
    pub cols: Vec<(usize, usize, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileDiff {
    pub path: String,
    /// What it was called before (renamed).
    pub from: Option<String>,
    /// 'A' added, 'D' deleted, 'R' renamed, 'M' changed, '?' not tracked yet.
    pub status: char,
    pub add: u32,
    pub del: u32,
    pub binary: bool,
    pub lines: Vec<DLine>,
    /// Its changes weren't read (the commit is past MOST_LINES).
    pub cut: bool,
}

/// What the right side shows: a commit, or (no hash) the changes not committed.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Shown {
    pub hash: Option<String>,
    pub author: String,
    pub email: String,
    pub when: i64,
    pub message: String,
    pub parents: Vec<String>,
    pub files: Vec<FileDiff>,
}

impl Shown {
    fn totals(&self) -> (u32, u32) {
        self.files.iter().fold((0, 0), |(a, d), f| (a + f.add, d + f.del))
    }
}

enum Msg {
    Head(Result<(PathBuf, String), String>),
    Changes(usize),
    Log { skip: usize, commits: Vec<Commit>, more: bool },
    Shown(u64, Result<Shown, String>),
}

// ------------------------------------------------------------------------------ git ---

/// How git is run for the page: in `dir`, inside the tab's sandbox (bwrap's arguments) if any;
/// for another computer's tab, there (`away` asks its host).
#[derive(Clone, Debug)]
pub struct Git {
    pub dir: PathBuf,
    pub sandbox: Option<Vec<String>>,
    pub away: Option<Away>,
}

/// A question to the computer a tab runs on, and its answer (or why there's none).
#[derive(Clone)]
pub struct Away(pub crate::place::Ask);

impl std::fmt::Debug for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Away")
    }
}

/// A window on another computer's question about git here (op `git`): asked in its `dir`, in
/// the tab's sandbox.
pub fn serve(v: &serde_json::Value, sandbox: Option<Vec<String>>) -> serde_json::Value {
    Git { dir: crate::config::expand(v["dir"].as_str().unwrap_or("")), sandbox, away: None }.answer(v)
}

impl Git {
    /// What a window on another computer asked this one for (op `git`).
    pub fn answer(&self, v: &serde_json::Value) -> serde_json::Value {
        fn to<T: serde::Serialize>(r: Result<T, String>) -> Result<serde_json::Value, String> {
            r.and_then(|x| serde_json::to_value(x).map_err(|e| e.to_string()))
        }
        let got = match v["do"].as_str() {
            Some("head") => to(self.head()),
            Some("changes") => to(Ok(self.changes())),
            Some("log") => to(self.log(v["skip"].as_u64().unwrap_or(0) as usize)),
            Some("show") => to(self.show(v["hash"].as_str())),
            _ => Err("git: nothing asked".into()),
        };
        match got {
            Ok(g) => serde_json::json!({"ev": "git", "got": g}),
            Err(e) => serde_json::json!({"ev": "error", "error": e}),
        }
    }

    /// Asked of the computer the tab runs on (None: it runs here).
    fn there<T: serde::de::DeserializeOwned>(&self, what: &str, more: serde_json::Value) -> Option<Result<T, String>> {
        let a = self.away.as_ref()?;
        let mut q = serde_json::json!({"op": "git", "do": what, "dir": self.dir});
        if let (Some(q), Some(m)) = (q.as_object_mut(), more.as_object()) {
            q.extend(m.clone());
        }
        Some((a.0)(q).and_then(|r| serde_json::from_value(r["got"].clone()).map_err(|e| e.to_string())))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = match &self.sandbox {
            Some(b) => {
                let mut c = Command::new(crate::sandbox::program(b));
                c.args(b).args(["--unshare-net", "--", "git"]);
                c
            }
            None => Command::new("git"),
        };
        // None of the repository's own programs; paths as they are.
        c.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "log.showSignature=false", "-c", "core.quotePath=false", "--no-pager", "-C"]);
        c.arg(&self.dir).args(args);
        c.current_dir(&self.dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_TERMINAL_PROMPT", "0").env_remove("GIT_EXTERNAL_DIFF").env_remove("GIT_PAGER");
        c
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let o = self.command(args).output().map_err(|e| format!("git couldn't run: {e}"))?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).into_owned())
        } else {
            let e = String::from_utf8_lossy(&o.stderr);
            Err(e.lines().find(|l| !l.trim().is_empty()).unwrap_or("git failed").trim_start_matches("fatal: ").to_string())
        }
    }

    /// Its output's lines, at most `most` (git is stopped there): and whether it was.
    fn lines(&self, args: &[&str], most: usize) -> Result<(Vec<String>, bool), String> {
        let mut child = self.command(args).stderr(Stdio::null()).spawn().map_err(|e| format!("git couldn't run: {e}"))?;
        let Some(out) = child.stdout.take() else { return Err("git couldn't run".into()) };
        let mut r = BufReader::new(out);
        let (mut v, mut buf, mut cut) = (Vec::new(), Vec::new(), false);
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) if v.len() >= most => {
                    cut = true;
                    break;
                }
                Ok(_) => v.push(String::from_utf8_lossy(buf.strip_suffix(b"\n").unwrap_or(&buf)).into_owned()),
            }
        }
        if cut {
            let _ = child.kill();
        }
        let ok = child.wait().is_ok_and(|s| s.success());
        if !ok && !cut && v.is_empty() {
            return Err("git couldn't read it".into());
        }
        Ok((v, cut))
    }

    fn head(&self) -> Result<(PathBuf, String), String> {
        if let Some(r) = self.there("head", serde_json::Value::Null) {
            return r;
        }
        let top = self.run(&["rev-parse", "--show-toplevel"])?;
        let branch = self.run(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
        let branch = match branch.trim() {
            "HEAD" => self.run(&["rev-parse", "--short", "HEAD"]).map(|h| format!("{} (detached)", h.trim())).unwrap_or_default(),
            b => b.to_string(),
        };
        Ok((PathBuf::from(top.trim()), branch))
    }

    fn changes(&self) -> usize {
        if let Some(r) = self.there("changes", serde_json::Value::Null) {
            return r.unwrap_or(0);
        }
        self.run(&["status", "--porcelain", "--untracked-files=normal"]).map_or(0, |s| s.lines().filter(|l| !l.is_empty()).count())
    }

    fn log(&self, skip: usize) -> Result<(Vec<Commit>, bool), String> {
        if let Some(r) = self.there("log", serde_json::json!({"skip": skip})) {
            return r;
        }
        let skip_arg = format!("--skip={skip}");
        let n = format!("--max-count={}", PAGE + 1);
        match self.run(&["log", "--no-show-signature", "--no-color", "--format=%H%x1f%an%x1f%at%x1f%D%x1f%P%x1f%s%x1e", &n, &skip_arg, "HEAD", "--"]) {
            Ok(s) => {
                let mut v = parse_log(&s);
                let more = v.len() > PAGE;
                v.truncate(PAGE);
                Ok((v, more))
            }
            // A repository with no commits yet.
            Err(e) if e.contains("does not have any commits") || e.contains("unknown revision") => Ok((Vec::new(), false)),
            Err(e) => Err(e),
        }
    }

    fn show(&self, hash: Option<&str>) -> Result<Shown, String> {
        if let Some(r) = self.there("show", serde_json::json!({"hash": hash})) {
            return r;
        }
        let diff = ["--no-ext-diff", "--no-textconv", "--no-color", "-M", "--patch", "--unified=3"];
        let Some(h) = hash else { return self.uncommitted(&diff) };
        let meta = self.run(&["show", "--no-patch", "--no-show-signature", "--no-color", "--format=%H%x1f%an%x1f%ae%x1f%at%x1f%P%x1f%B", h])?;
        let f: Vec<&str> = meta.splitn(6, '\x1f').collect();
        if f.len() < 6 {
            return Err("git said something unexpected".into());
        }
        let parents: Vec<String> = f[4].split_whitespace().map(String::from).collect();
        // Against its first parent, as GitHub shows a merge; a first commit, against nothing.
        let mut args: Vec<&str> = if parents.is_empty() { vec!["show", "--root", "--format="] } else { vec!["diff"] };
        args.extend(diff);
        match parents.first() {
            Some(p) => args.extend([p.as_str(), h]),
            None => args.push(h),
        }
        let (lines, cut) = self.lines(&args, MOST_LINES)?;
        let mut files = parse_patch(&lines);
        if cut {
            let mut stat: Vec<&str> = if parents.is_empty() { vec!["show", "--root", "--format="] } else { vec!["diff"] };
            stat.extend(["--no-ext-diff", "--no-textconv", "-M", "--numstat", "-z"]);
            match parents.first() {
                Some(p) => stat.extend([p.as_str(), h]),
                None => stat.push(h),
            }
            add_unread(&mut files, &self.run(&stat).unwrap_or_default());
        }
        colour(&mut files);
        Ok(Shown { hash: Some(f[0].to_string()), author: f[1].to_string(), email: f[2].to_string(), when: f[3].trim().parse().unwrap_or(0), message: f[5].trim_end().to_string(), parents, files })
    }

    /// The changes not committed: the working tree and the index against the last commit, and
    /// the files not tracked yet (their text, if it is).
    fn uncommitted(&self, diff: &[&str]) -> Result<Shown, String> {
        let head = self.run(&["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
        let mut args: Vec<&str> = vec!["diff"];
        args.extend(diff);
        args.push(if head { "HEAD" } else { "--cached" });
        let (lines, cut) = self.lines(&args, MOST_LINES)?;
        let mut files = parse_patch(&lines);
        if cut {
            add_unread(&mut files, &self.run(&["diff", "--no-ext-diff", "--no-textconv", "-M", "--numstat", "-z", if head { "HEAD" } else { "--cached" }]).unwrap_or_default());
        }
        let top = self.run(&["rev-parse", "--show-toplevel"]).map(|t| PathBuf::from(t.trim())).unwrap_or_else(|_| self.dir.clone());
        let others = self.run(&["ls-files", "--others", "--exclude-standard", "-z", "--full-name", ":/"]).unwrap_or_default();
        for p in others.split('\0').filter(|p| !p.is_empty()).take(MOST_NEW) {
            files.push(untracked(&top, p));
        }
        colour(&mut files);
        Ok(Shown { hash: None, author: String::new(), email: String::new(), when: 0, message: "Changes not committed yet".into(), parents: Vec::new(), files })
    }
}

/// A file not tracked yet, as all added (if it's text and not too big).
fn untracked(top: &Path, rel: &str) -> FileDiff {
    let mut f = FileDiff { path: rel.to_string(), status: '?', ..FileDiff::default() };
    let p = top.join(rel);
    let small = std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() <= MOST_NEW_SIZE);
    match std::fs::read(&p).ok().filter(|_| small).and_then(|b| String::from_utf8(b).ok()).filter(|s| !s.contains('\0')) {
        Some(s) if !crate::fileedit::refused(&p) => {
            for (i, l) in s.lines().enumerate() {
                f.lines.push(DLine { kind: LineKind::Add, old: 0, new: i as u32 + 1, text: crate::markup::sanitize(l), cols: Vec::new() });
            }
            f.add = f.lines.len() as u32;
        }
        _ => f.binary = small || !p.is_file(),
    }
    if !small && p.is_file() {
        f.cut = true;
    }
    f
}

/// `git log` with the format above: its commits.
pub fn parse_log(s: &str) -> Vec<Commit> {
    s.split('\x1e')
        .filter_map(|r| {
            let f: Vec<&str> = r.trim_start_matches('\n').splitn(6, '\x1f').collect();
            if f.len() < 6 || f[0].is_empty() {
                return None;
            }
            Some(Commit {
                hash: f[0].to_string(),
                author: f[1].to_string(),
                when: f[2].parse().unwrap_or(0),
                // Where a remote's HEAD is: nothing to show.
                refs: f[3].split(", ").filter(|x| !x.is_empty() && !x.ends_with("/HEAD")).map(String::from).collect(),
                parents: f[4].split_whitespace().count(),
                subject: f[5].trim_end().to_string(),
            })
        })
        .collect()
}

/// A unified diff's files, their lines numbered.
pub fn parse_patch(lines: &[String]) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old, mut new, mut in_hunk) = (0u32, 0u32, false);
    for l in lines {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            files.push(FileDiff { path: git_line_path(rest), status: 'M', ..FileDiff::default() });
            in_hunk = false;
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if let Some(h) = l.strip_prefix("@@ ") {
            (old, new) = hunk_starts(h);
            in_hunk = true;
            // Kept: where it starts, and the function it's in ("@@ -1,2 +1,3 @@ fn x()").
            let context = h.split_once(" @@").map_or("", |(_, c)| c.trim_start());
            f.lines.push(DLine { kind: LineKind::Hunk, old, new, text: crate::markup::sanitize(context), cols: Vec::new() });
            continue;
        }
        if !in_hunk {
            if let Some(p) = l.strip_prefix("rename from ") {
                f.from = Some(p.to_string());
                f.status = 'R';
            } else if let Some(p) = l.strip_prefix("rename to ") {
                f.path = p.to_string();
            } else if l.starts_with("new file mode") {
                f.status = 'A';
            } else if l.starts_with("deleted file mode") {
                f.status = 'D';
            } else if let Some(p) = l.strip_prefix("+++ b/") {
                f.path = p.to_string();
            } else if let Some(p) = l.strip_prefix("--- a/").filter(|_| f.status == 'D') {
                f.path = p.to_string();
            } else if l.starts_with("Binary files ") || l == "GIT binary patch" {
                f.binary = true;
            }
            continue;
        }
        let (kind, o, n) = match l.as_bytes().first() {
            Some(b'+') => {
                f.add += 1;
                new += 1;
                (LineKind::Add, 0, new - 1)
            }
            Some(b'-') => {
                f.del += 1;
                old += 1;
                (LineKind::Del, old - 1, 0)
            }
            Some(b' ') | None => {
                old += 1;
                new += 1;
                (LineKind::Ctx, old - 1, new - 1)
            }
            Some(b'\\') => (LineKind::Note, 0, 0),
            _ => continue,
        };
        let text = if kind == LineKind::Note { l.trim_start_matches("\\ ").to_string() } else { l.get(1..).unwrap_or("").to_string() };
        f.lines.push(DLine { kind, old: o, new: n, text: crate::markup::sanitize(&text), cols: Vec::new() });
    }
    files
}

/// "a/src/x.rs b/src/x.rs": the path (the second, as the file is now).
fn git_line_path(rest: &str) -> String {
    // The same path twice: its half.
    if rest.len() > 5 && rest.starts_with("a/") && (rest.len() - 5).is_multiple_of(2) {
        let n = (rest.len() - 5) / 2;
        if rest.is_char_boundary(2 + n) && rest.get(2..2 + n) == rest.get(2 + n + 3..) && rest.get(2 + n..2 + n + 3) == Some(" b/") {
            return rest[2..2 + n].to_string();
        }
    }
    rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_string()
}

/// "-12,7 +12,8 @@ fn x()": where the hunk starts, before and after.
fn hunk_starts(h: &str) -> (u32, u32) {
    let num = |s: &str| s.split(',').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(1);
    let mut it = h.split_whitespace();
    let o = it.next().and_then(|s| s.strip_prefix('-')).map_or(1, num);
    let n = it.next().and_then(|s| s.strip_prefix('+')).map_or(1, num);
    (o, n)
}

/// Files `--numstat -z` lists that the patch didn't get to: listed, their changes not read.
fn add_unread(files: &mut Vec<FileDiff>, numstat: &str) {
    if let Some(last) = files.last_mut() {
        last.cut = true;
    }
    let mut it = numstat.split('\0');
    while let Some(rec) = it.next() {
        let mut f = rec.splitn(3, '\t');
        let (Some(a), Some(d), Some(p)) = (f.next(), f.next(), f.next()) else { continue };
        // A rename: the path is empty and the two names follow.
        let (path, from) = if p.is_empty() {
            let from = it.next().unwrap_or("").to_string();
            (it.next().unwrap_or("").to_string(), Some(from))
        } else {
            (p.to_string(), None)
        };
        if path.is_empty() || files.iter().any(|x| x.path == path) {
            continue;
        }
        let binary = a == "-";
        let status = if from.is_some() { 'R' } else { 'M' };
        files.push(FileDiff { path, from, status, add: a.parse().unwrap_or(0), del: d.parse().unwrap_or(0), binary, lines: Vec::new(), cut: true });
    }
}

/// Each file's lines in its language's colours.
fn colour(files: &mut [FileDiff]) {
    for f in files {
        let lang = crate::markup::Lang::from_path(&f.path);
        if lang == crate::markup::Lang::Plain {
            continue;
        }
        for l in f.lines.iter_mut().filter(|l| matches!(l.kind, LineKind::Ctx | LineKind::Add | LineKind::Del)) {
            l.cols = crate::markup::code_colours(&l.text, lang);
        }
    }
}

// ----------------------------------------------------------------------------- time ---

/// "Commits on Dec 12, 2026", and which day that is (to group by).
fn day_of(t: i64) -> (i64, String) {
    let tz = jiff::tz::TimeZone::system();
    let Ok(ts) = jiff::Timestamp::from_second(t) else { return (0, String::new()) };
    let z = ts.to_zoned(tz);
    let d = z.date();
    (i64::from(d.year()) * 400 + i64::from(d.day_of_year()), z.strftime("Commits on %b %-d, %Y").to_string())
}

/// "3 hours ago", "yesterday", "on Nov 2".
pub(crate) fn ago(t: i64, now: i64) -> String {
    let s = (now - t).max(0);
    let n = |v: i64, w: &str| format!("{v} {w}{} ago", if v == 1 { "" } else { "s" });
    match s {
        0..60 => "just now".into(),
        60..3600 => n(s / 60, "minute"),
        3600..86_400 => n(s / 3600, "hour"),
        86_400..172_800 => "yesterday".into(),
        172_800..2_592_000 => n(s / 86_400, "day"),
        _ => {
            let tz = jiff::tz::TimeZone::system();
            let Ok(ts) = jiff::Timestamp::from_second(t) else { return String::new() };
            let (z, this_year) = (ts.to_zoned(tz.clone()), jiff::Timestamp::now().to_zoned(tz).year());
            z.strftime(if z.year() == this_year { "on %b %-d" } else { "on %b %-d, %Y" }).to_string()
        }
    }
}

/// "Dec 12, 2026, 15:01".
fn full_date(t: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(t) else { return String::new() };
    ts.to_zoned(jiff::tz::TimeZone::system()).strftime("%b %-d, %Y, %H:%M").to_string()
}

fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

// ----------------------------------------------------------------------------- page ---

/// The row chosen on the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sel {
    Changes,
    Commit(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Row(Sel),
    File(usize),
    Copy,
    Close,
    Refresh,
    Back,
    /// The message's rest shown or not.
    Message,
}

/// What the page around wants done.
#[derive(Default, Debug)]
pub struct Out {
    pub close: bool,
    pub copy: Option<String>,
}

/// A row of the right side, laid out: where it is (from the top), how tall, what.
#[derive(Clone, Debug)]
enum Row {
    Title(String),
    Body(String),
    Meta,
    Summary,
    File(usize),
    Head(usize),
    /// A file's line `line`, its text from byte `a` to `b` (a long line goes on over rows).
    Line {
        file: usize,
        line: usize,
        a: usize,
        b: usize,
        first: bool,
    },
    Binary,
    Cut(usize),
    Gap,
    /// "Show message" / "Hide message".
    Toggle,
}

#[derive(Default)]
struct Laid {
    rows: Vec<(f32, f32, Row)>,
    total: f32,
    /// Each file's changes start here.
    heads: Vec<f32>,
    /// For: the shown's id, the width, the scale.
    key: (u64, u32, u32, bool),
}

pub struct GitPage {
    git: Git,
    wake: Waker,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    top: Option<PathBuf>,
    branch: String,
    failed: Option<String>,
    /// Files changed and not committed.
    changes: usize,
    commits: Vec<Commit>,
    /// Each commit's day: which, and its heading.
    days: Vec<(i64, String)>,
    more: bool,
    loading_log: bool,
    pub sel: Sel,
    /// Each ask for a commit's changes is numbered; only the last one's answer is kept.
    asked: u64,
    shown: Option<(u64, Result<Shown, String>)>,
    laid: Laid,
    list_scroll: f32,
    view_scroll: f32,
    /// The list follows the chosen row (moved with the keys).
    follow: bool,
    /// Narrow: the commit is shown instead of the list.
    narrow_view: bool,
    narrow: bool,
    list_r: Rect,
    view_r: Rect,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    status: Option<(String, Instant)>,
    /// Commits' whole messages shown, not only their titles.
    full_message: bool,
}

impl GitPage {
    /// The history of the repository `git.dir` is in; its uncommitted changes shown first if
    /// `changes_first`.
    pub fn open(git: Git, changes_first: bool, wake: Waker) -> GitPage {
        let (tx, rx) = channel();
        let mut g = GitPage {
            git,
            wake,
            tx,
            rx,
            top: None,
            branch: String::new(),
            failed: None,
            changes: 0,
            commits: Vec::new(),
            days: Vec::new(),
            more: false,
            loading_log: false,
            sel: if changes_first { Sel::Changes } else { Sel::Commit(0) },
            asked: 0,
            shown: None,
            laid: Laid::default(),
            list_scroll: 0.0,
            view_scroll: 0.0,
            follow: true,
            narrow_view: changes_first,
            narrow: false,
            list_r: Rect::default(),
            view_r: Rect::default(),
            hits: Vec::new(),
            hover: None,
            status: None,
            full_message: false,
        };
        g.refresh();
        g
    }

    fn spawn(&self, f: impl FnOnce(&Git) -> Msg + Send + 'static) {
        let (git, tx, wake) = (self.git.clone(), self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f(&git));
            wake();
        });
    }

    /// Everything read again.
    fn refresh(&mut self) {
        self.failed = None;
        self.spawn(|g| Msg::Head(g.head()));
        self.spawn(|g| Msg::Changes(g.changes()));
        self.commits.clear();
        self.days.clear();
        self.more = false;
        self.load_more();
        if self.sel == Sel::Changes {
            self.ask();
        }
    }

    fn load_more(&mut self) {
        if self.loading_log {
            return;
        }
        self.loading_log = true;
        let skip = self.commits.len();
        self.spawn(move |g| match g.log(skip) {
            Ok((commits, more)) => Msg::Log { skip, commits, more },
            Err(e) => Msg::Head(Err(e)),
        });
    }

    /// The chosen row's changes asked for.
    fn ask(&mut self) {
        self.asked += 1;
        let id = self.asked;
        let hash = match self.sel {
            Sel::Changes => None,
            Sel::Commit(i) => match self.commits.get(i) {
                Some(c) => Some(c.hash.clone()),
                None => return,
            },
        };
        self.spawn(move |g| Msg::Shown(id, g.show(hash.as_deref())));
    }

    fn choose(&mut self, s: Sel) {
        if s == self.sel && self.shown.as_ref().is_some_and(|x| x.0 == self.asked) {
            self.narrow_view = true;
            return;
        }
        self.sel = s;
        self.view_scroll = 0.0;
        self.follow = true;
        self.narrow_view = true;
        self.ask();
    }

    /// Up or down the list (`by` rows).
    fn step(&mut self, by: i32) {
        let rows: Vec<Sel> = (self.changes > 0).then_some(Sel::Changes).into_iter().chain((0..self.commits.len()).map(Sel::Commit)).collect();
        if rows.is_empty() {
            return;
        }
        let at = rows.iter().position(|r| *r == self.sel).unwrap_or(0) as i32;
        let to = (at + by).clamp(0, rows.len() as i32 - 1) as usize;
        if rows[to] != self.sel {
            self.choose(rows[to]);
        }
        if to + 5 >= rows.len() && self.more {
            self.load_more();
        }
    }

    pub fn loading(&self) -> bool {
        let waiting = self.shown.as_ref().is_none_or(|s| s.0 != self.asked) && (self.sel == Sel::Changes || !self.commits.is_empty());
        self.failed.is_none() && (self.loading_log || self.top.is_none() || waiting)
    }

    pub fn animating(&self) -> bool {
        self.status.is_some()
    }

    /// Whole messages shown (snapshots).
    pub fn show_messages(&mut self) {
        self.full_message = true;
    }

    /// The changes this far along (their scrollbar dragged).
    pub fn scroll_to(&mut self, px: f32) {
        self.view_scroll = px;
    }

    /// The commits this far along.
    pub fn scroll_list_to(&mut self, px: f32) {
        self.list_scroll = px;
    }

    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Head(Ok((top, branch))) => {
                    self.top = Some(top);
                    self.branch = branch;
                }
                Msg::Head(Err(e)) => {
                    self.loading_log = false;
                    self.failed = Some(if e.contains("not a git repository") { format!("{} isn't in a git repository.", crate::config::tilde(&self.git.dir)) } else { e });
                }
                Msg::Changes(n) => {
                    self.changes = n;
                    if n == 0 && self.sel == Sel::Changes {
                        self.sel = Sel::Commit(0);
                        self.ask();
                    }
                }
                Msg::Log { skip, commits, more } => {
                    self.loading_log = false;
                    if skip != self.commits.len() {
                        continue;
                    }
                    self.days.extend(commits.iter().map(|c| day_of(c.when)));
                    self.commits.extend(commits);
                    self.more = more;
                    if skip == 0 && matches!(self.sel, Sel::Commit(i) if i < self.commits.len()) {
                        self.ask();
                    }
                }
                Msg::Shown(id, r) => {
                    if id == self.asked {
                        self.shown = Some((id, r));
                    }
                }
            }
        }
        if self.status.as_ref().is_some_and(|s| s.1.elapsed() > Duration::from_secs(3)) {
            self.status = None;
            changed = true;
        }
        changed
    }

    fn shown(&self) -> Option<&Shown> {
        match &self.shown {
            Some((id, Ok(s))) if *id == self.asked => Some(s),
            _ => None,
        }
    }

    // -------------------------------------------------------------------------- input ---

    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        let page = (self.view_r.h * 0.9).max(40.0);
        match k {
            Key::Esc if self.narrow && self.narrow_view => self.narrow_view = false,
            Key::Esc => return Out { close: true, ..Out::default() },
            Key::Char('c') if m.ctrl => return self.copy_hash(),
            Key::Char('r') if m.ctrl => self.refresh(),
            Key::F(5) => self.refresh(),
            Key::Up => self.step(-1),
            Key::Down => self.step(1),
            Key::PgUp => self.view_scroll -= page,
            Key::PgDown => self.view_scroll += page,
            Key::Home => self.view_scroll = 0.0,
            Key::End => self.view_scroll = f32::MAX,
            Key::Enter => self.narrow_view = true,
            _ => {}
        }
        Out::default()
    }

    pub fn text(&mut self, t: &str) {
        let page = (self.view_r.h * 0.9).max(40.0);
        match t {
            "j" => self.step(1),
            "k" => self.step(-1),
            " " => self.view_scroll += page,
            "n" | "]" => self.jump_file(1),
            "p" | "[" => self.jump_file(-1),
            "r" => self.refresh(),
            _ => {}
        }
    }

    /// To the next (or previous) file's changes.
    fn jump_file(&mut self, way: i32) {
        let at = self.view_scroll + 2.0;
        let heads = &self.laid.heads;
        let to = if way > 0 { heads.iter().find(|y| **y > at).copied() } else { heads.iter().rev().find(|y| **y < at - 4.0).copied() };
        if let Some(y) = to {
            self.view_scroll = y;
        }
    }

    fn copy_hash(&mut self) -> Out {
        let Some(h) = self.shown().and_then(|s| s.hash.clone()) else { return Out::default() };
        self.status = Some((format!("Copied {}", &h[..h.len().min(12)]), Instant::now()));
        Out { copy: Some(h), ..Out::default() }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        if self.hit(x, y).is_some() { Pointer::Hand } else { Pointer::Arrow }
    }

    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> Out {
        match ev {
            Mouse::Hover | Mouse::Drag => self.hover = self.hit(x, y),
            Mouse::Wheel(n) => {
                if self.list_r.contains(x, y) && !(self.narrow && self.narrow_view) {
                    self.list_scroll -= n as f32 * 60.0;
                } else {
                    self.view_scroll -= n as f32 * 60.0;
                }
            }
            Mouse::Press { .. } => match self.hit(x, y) {
                Some(Hit::Row(s)) => self.choose(s),
                Some(Hit::File(i)) => {
                    if let Some(y) = self.laid.heads.get(i) {
                        self.view_scroll = *y;
                    }
                }
                Some(Hit::Copy) => return self.copy_hash(),
                Some(Hit::Close) => return Out { close: true, ..Out::default() },
                Some(Hit::Refresh) => self.refresh(),
                Some(Hit::Back) => self.narrow_view = false,
                Some(Hit::Message) => self.full_message = !self.full_message,
                None => {}
            },
            Mouse::Release => {}
        }
        Out::default()
    }

    // --------------------------------------------------------------------------- draw ---

    /// `map`: the conversation's colours for the theme (its diffs' and code's, used here too).
    pub fn draw(&mut self, d: &mut Desk, area: Rect, map: &ColourMap) {
        self.hits.clear();
        let l = d.look;
        let pad = d.u(28.0);
        let (x0, x1) = (area.x + pad, area.r() - pad);

        // ---- the title: the repository, its branch; Refresh and Close ----
        let th = d.line_h(TITLE);
        let ty = area.y + d.u(18.0);
        let bh = d.u(34.0);
        let mut bx = x1;
        for (h, label) in [(Hit::Close, "Close"), (Hit::Refresh, "Refresh")] {
            let w = d.button_w(label);
            bx -= w;
            let r = Rect::new(bx, ty + th / 2.0 - bh / 2.0, w, bh);
            d.button(r, label, Btn::Normal, self.hover == Some(h));
            self.hits.push((r, h));
            bx -= d.u(8.0);
        }
        let name = self.top.as_deref().or(Some(self.git.dir.as_path())).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let t = d.fit(&format!("History of {name}"), TITLE, true, bx - x0 - d.u(12.0));
        let tw = d.text(x0, ty + th / 2.0, &t, TITLE, true, l.fg);
        if !self.branch.is_empty() && tw + d.u(24.0) < bx - x0 {
            let b = d.fit(&format!("  on {}", self.branch), BODY, false, bx - x0 - tw - d.u(16.0));
            d.text(x0 + tw, ty + th / 2.0 + d.u(2.0), &b, BODY, false, l.dim);
        }
        let sub_y = ty + th + d.u(14.0);
        let path = crate::config::tilde(self.top.as_deref().unwrap_or(&self.git.dir));
        let sub = match &self.status {
            Some((s, _)) => s.clone(),
            None => path,
        };
        let sub = d.fit(&sub, BODY, false, x1 - x0);
        d.text(x0, sub_y, &sub, BODY, false, if self.status.is_some() { l.ok } else { l.dim });
        let top = sub_y + d.u(18.0);
        let foot_h = d.u(46.0);
        let body = Rect::new(area.x, top, area.w, area.b() - foot_h - top);

        if let Some(e) = &self.failed {
            let e = d.fit(e, BODY, false, x1 - x0);
            d.text(x0, top + d.u(24.0), &e, BODY, false, l.dim);
            self.foot(d, area, foot_h, x0, x1);
            return;
        }

        // ---- the list beside the commit; in a narrow window, one or the other ----
        self.narrow = area.w < d.u(900.0);
        let lw = if self.narrow { x1 - x0 } else { (area.w * 0.36).clamp(d.u(320.0), d.u(480.0)) };
        self.list_r = Rect::new(x0, body.y, lw, body.h);
        self.view_r = if self.narrow { Rect::new(x0, body.y, x1 - x0, body.h) } else { Rect::new(x0 + lw + d.u(20.0), body.y, x1 - x0 - lw - d.u(20.0), body.h) };
        if !self.narrow || !self.narrow_view {
            self.draw_list(d);
        }
        if !self.narrow || self.narrow_view {
            self.draw_view(d, map);
        }
        self.foot(d, area, foot_h, x0, x1);
    }

    fn foot(&mut self, d: &mut Desk, area: Rect, foot_h: f32, x0: f32, x1: f32) {
        let l = d.look;
        d.fill(Rect::new(area.x, area.b() - foot_h, area.w, d.u(1.0).max(1.0)), 0.0, l.sep);
        let cy = area.b() - foot_h / 2.0;
        let keys: &[(&str, &str)] = if self.narrow && self.narrow_view {
            &[("Esc", "back"), ("n p", "files"), ("Ctrl+C", "copy hash")]
        } else {
            &[("↑ ↓", "commits"), ("n p", "files"), ("Space", "page"), ("Ctrl+C", "copy hash"), ("Esc", "close")]
        };
        d.key_hints(x0, cy, keys, x1);
    }

    fn draw_list(&mut self, d: &mut Desk) {
        let l = d.look;
        let r = self.list_r;
        let (hh, rh) = (d.u(34.0), d.u(58.0));
        // Where each row is, from the list's top.
        let mut ys: Vec<(f32, Option<usize>, Sel)> = Vec::with_capacity(self.commits.len() + 2);
        let mut y = 0.0;
        if self.changes > 0 {
            y += d.u(6.0);
            ys.push((y, None, Sel::Changes));
            y += rh + d.u(6.0);
        }
        let mut last_day = None;
        for (i, (day, _)) in self.days.iter().enumerate() {
            if last_day != Some(*day) {
                ys.push((y, Some(i), Sel::Commit(usize::MAX)));
                y += hh;
                last_day = Some(*day);
            }
            ys.push((y, None, Sel::Commit(i)));
            y += rh;
        }
        let total = y + d.u(40.0);
        // The chosen row kept in sight.
        if std::mem::take(&mut self.follow)
            && let Some((sy, ..)) = ys.iter().find(|(_, h, s)| h.is_none() && *s == self.sel)
        {
            if *sy < self.list_scroll {
                self.list_scroll = sy - hh;
            } else if sy + rh > self.list_scroll + r.h {
                self.list_scroll = sy + rh - r.h;
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, (total - r.h).max(0.0));
        if self.more && total - self.list_scroll < r.h * 3.0 {
            self.load_more();
        }
        d.clip(Some(r));
        let now = now_secs();
        let first = ys.partition_point(|(y, ..)| *y + rh < self.list_scroll);
        for &(y, head, s) in ys[first..].iter() {
            let top = r.y + y - self.list_scroll;
            if top > r.b() {
                break;
            }
            if let Some(i) = head {
                d.text(r.x + d.u(4.0), top + hh / 2.0 + d.u(3.0), &self.days[i].1, SMALL, true, l.dim);
                continue;
            }
            let row = Rect::new(r.x, top, r.w - d.u(10.0), rh - d.u(2.0));
            let on = s == self.sel;
            if on {
                d.fill(row, d.u(8.0), l.sel);
            } else if self.hover == Some(Hit::Row(s)) {
                d.fill(row, d.u(8.0), l.hover);
            }
            self.hits.push((row.and(&r), Hit::Row(s)));
            let (tx, tr) = (row.x + d.u(12.0), row.r() - d.u(12.0));
            match s {
                Sel::Changes => {
                    d.fill(Rect::new(tx, top + rh / 2.0 - d.u(4.0), d.u(8.0), d.u(8.0)), d.u(4.0), l.warn);
                    d.text(tx + d.u(18.0), top + d.u(19.0), "Changes not committed", BODY, true, l.fg);
                    let n = format!("{} file{} changed", self.changes, if self.changes == 1 { "" } else { "s" });
                    d.text(tx + d.u(18.0), top + d.u(39.0), &n, SMALL, false, l.dim);
                }
                Sel::Commit(i) => {
                    let c = &self.commits[i];
                    let short = &c.hash[..c.hash.len().min(7)];
                    let hx = d.text_right(tr, top + d.u(19.0), short, SMALL, false, l.faint);
                    let subj = d.fit(&c.subject, BODY, true, hx - tx - d.u(10.0));
                    d.text(tx, top + d.u(19.0), &subj, BODY, true, l.fg);
                    let who = format!("{} · {}", c.author, ago(c.when, now));
                    let mut rx = tr;
                    // Branches and tags, from the right.
                    for name in c.refs.iter().rev().take(3) {
                        let (label, tag) = match name.strip_prefix("tag: ") {
                            Some(t) => (t, true),
                            None => (name.strip_prefix("HEAD -> ").unwrap_or(name), false),
                        };
                        let w = d.width(label, SMALL, true) + d.u(12.0);
                        if rx - w < tx + d.u(120.0) {
                            break;
                        }
                        rx -= w;
                        let tint = if tag { l.work } else { l.accent };
                        let chip = Rect::new(rx, top + d.u(31.0), w, d.u(17.0));
                        d.fill(chip, d.u(8.0), mix(if on { l.sel } else { l.bg }, tint, 0.22));
                        d.text(rx + d.u(6.0), chip.cy(), label, SMALL, true, tint);
                        rx -= d.u(5.0);
                    }
                    let who = d.fit(&who, SMALL, false, rx - tx - d.u(8.0));
                    d.text(tx, top + d.u(39.0), &who, SMALL, false, l.dim);
                }
            }
        }
        if self.commits.is_empty() && self.changes == 0 && !self.loading_log && self.top.is_some() {
            d.text(r.x + d.u(4.0), r.y + d.u(20.0), "No commits yet.", BODY, false, l.dim);
        } else if self.loading_log && self.commits.is_empty() {
            d.text(r.x + d.u(4.0), r.y + d.u(20.0), "Reading the history…", BODY, false, l.dim);
        }
        d.clip(None);
        d.scrollbar(BarId::Commits, r, total, r.h, self.list_scroll);
    }

    fn draw_view(&mut self, d: &mut Desk, map: &ColourMap) {
        let l = d.look;
        let r = self.view_r;
        if self.narrow {
            let w = d.button_w("‹ Commits");
            let b = Rect::new(r.x, r.y, w, d.u(30.0));
            d.button(b, "‹ Commits", Btn::Flat, self.hover == Some(Hit::Back));
            self.hits.push((b, Hit::Back));
        }
        let r = if self.narrow { Rect::new(r.x, r.y + d.u(38.0), r.w, r.h - d.u(38.0)) } else { r };
        // Taken out while it's drawn (and put back): a big commit isn't copied every frame.
        let Some((id, shown)) = self.shown.take().filter(|s| s.0 == self.asked) else {
            if self.sel == Sel::Changes || !self.commits.is_empty() {
                d.text(r.x, r.y + d.u(20.0), "Reading its changes…", BODY, false, l.dim);
            }
            return;
        };
        if let Err(e) = &shown {
            let e = d.fit(e, BODY, false, r.w);
            d.text(r.x, r.y + d.u(20.0), &e, BODY, false, l.err);
        } else if let Ok(s) = &shown {
            self.draw_shown(d, r, s, map);
        }
        self.shown = Some((id, shown));
    }

    fn draw_shown(&mut self, d: &mut Desk, r: Rect, s: &Shown, map: &ColourMap) {
        let l = d.look;
        let inner = r.w - d.u(14.0);
        let key = (self.asked, inner.to_bits(), d.u(100.0).to_bits(), self.full_message);
        if self.laid.key != key {
            self.laid = lay_out(d, inner, s, key);
        }
        let total = self.laid.total + d.u(30.0);
        self.view_scroll = self.view_scroll.clamp(0.0, (total - r.h).max(0.0));
        let cw = d.cell().0;
        let card = l.card;
        let now = now_secs();
        d.clip(Some(r));
        let first = self.laid.rows.partition_point(|(y, h, _)| y + h < self.view_scroll);
        let rows = std::mem::take(&mut self.laid.rows);
        for (y, h, row) in &rows[first..] {
            let top = r.y + y - self.view_scroll;
            if top > r.b() {
                break;
            }
            let x = r.x;
            match row {
                Row::Title(t) => {
                    d.text(x, top + h / 2.0, t, BIG, true, l.fg);
                }
                Row::Toggle => {
                    let label = if self.full_message { "Hide message" } else { "Show message" };
                    let w = d.width(label, SMALL, true) + d.u(18.0);
                    let b = Rect::new(x, top + d.u(4.0), w, d.u(22.0));
                    let hot = self.hover == Some(Hit::Message);
                    d.frame(b, d.u(6.0), if hot { l.hover } else { card }, l.card_line);
                    d.text(b.x + d.u(9.0), b.cy(), label, SMALL, true, l.dim);
                    self.hits.push((b.and(&r), Hit::Message));
                }
                Row::Body(t) => {
                    d.text(x, top + h / 2.0, t, BODY, false, mix(l.fg, l.dim, 0.3));
                }
                Row::Meta => {
                    let cy = top + h / 2.0;
                    let mut mx = x;
                    if s.hash.is_some() {
                        mx += d.text(mx, cy, &s.author, BODY, true, l.fg);
                        let when = format!("  committed {} ({})", ago(s.when, now), full_date(s.when));
                        let when = d.fit(&when, BODY, false, (inner - (mx - x) - d.u(180.0)).max(d.u(40.0)));
                        d.text(mx, cy, &when, BODY, false, l.dim);
                        let hash = s.hash.as_deref().unwrap_or("");
                        let short = &hash[..hash.len().min(10)];
                        let label = if s.parents.len() > 1 { format!("merge {short}") } else { format!("commit {short}") };
                        let bw = d.width(&label, SMALL, true) + d.u(18.0);
                        let b = Rect::new(x + inner - bw, cy - d.u(11.0), bw, d.u(22.0));
                        let hot = self.hover == Some(Hit::Copy);
                        d.frame(b, d.u(6.0), if hot { l.hover } else { card }, l.card_line);
                        d.text(b.x + d.u(9.0), cy, &label, SMALL, true, l.dim);
                        self.hits.push((b.and(&r), Hit::Copy));
                    } else {
                        let what = if self.branch.is_empty() {
                            "In the working tree and the index, against the last commit".to_string()
                        } else {
                            format!("In the working tree and the index, against the last commit on {}", self.branch)
                        };
                        let what = d.fit(&what, BODY, false, inner);
                        d.text(x, cy, &what, BODY, false, l.dim);
                    }
                }
                Row::Summary => {
                    let (a, dl) = s.totals();
                    let n = s.files.len();
                    let t = format!("{n} changed file{} with {a} addition{} and {dl} deletion{}", if n == 1 { "" } else { "s" }, if a == 1 { "" } else { "s" }, if dl == 1 { "" } else { "s" });
                    d.text(x, top + h / 2.0, &t, BODY, true, l.fg);
                }
                Row::File(i) => {
                    let f = &s.files[*i];
                    let row = Rect::new(x, top + d.u(1.0), inner, h - d.u(2.0));
                    if self.hover == Some(Hit::File(*i)) {
                        d.fill(row, d.u(6.0), l.hover);
                    }
                    self.hits.push((row.and(&r), Hit::File(*i)));
                    let cy = top + h / 2.0;
                    let (letter, c) = status_look(f.status, &l);
                    d.text(x + d.u(8.0), cy, letter, SMALL, true, c);
                    let stat_w = self.stat(d, x + inner - d.u(8.0), cy, f);
                    let name = d.fit_start(&file_label(f), BODY, false, inner - stat_w - d.u(48.0));
                    d.text(x + d.u(28.0), cy, &name, BODY, false, l.fg);
                }
                Row::Head(i) => {
                    let f = &s.files[*i];
                    let b = Rect::new(x, top + d.u(6.0), inner, h - d.u(6.0));
                    d.frame(b, d.u(8.0), mix(card, l.fg, 0.03), l.card_line);
                    let cy = b.cy();
                    let (letter, c) = status_look(f.status, &l);
                    d.text(b.x + d.u(12.0), cy, letter, SMALL, true, c);
                    let stat_w = self.stat(d, b.r() - d.u(12.0), cy, f);
                    let name = d.fit_start(&file_label(f), BODY, true, b.w - stat_w - d.u(60.0));
                    d.text(b.x + d.u(32.0), cy, &name, BODY, true, l.fg);
                }
                Row::Binary => {
                    d.text(x + d.u(12.0), top + h / 2.0, "A binary file: not shown.", SMALL, false, l.dim);
                }
                Row::Cut(i) => {
                    let msg = if s.files[*i].lines.is_empty() {
                        "Not shown: this commit's changes are too many to show them all."
                    } else {
                        "The rest isn't shown: this commit's changes are too many to show them all."
                    };
                    let msg = d.fit(msg, SMALL, false, inner);
                    d.text(x + d.u(12.0), top + h / 2.0, &msg, SMALL, false, l.dim);
                }
                Row::Line { file, line, a, b, first } => {
                    // As the conversation draws an edit: dark green and red rows, a light + and −,
                    // dim numbers, ⋯ where lines are left out (with the hunk's function).
                    use crate::markup::{ADD_BG, ADD_GUT, CODE_FG, DEL_BG, DEL_GUT, NUM_FG};
                    let dl = &s.files[*file].lines[*line];
                    let num_c = map.fg(NUM_FG);
                    let (bg, sign, sc) = match dl.kind {
                        LineKind::Add => (Some(map.bg(ADD_BG)), "+", map.fg(ADD_GUT)),
                        LineKind::Del => (Some(map.bg(DEL_BG)), "-", map.fg(DEL_GUT)),
                        _ => (None, "", num_c),
                    };
                    if let Some(c) = bg {
                        d.fill(Rect::new(x, top, inner, *h), 0.0, c);
                    }
                    if *first {
                        if dl.kind == LineKind::Hunk {
                            d.mono(x + 4.0 * cw, top, "⋯", num_c);
                            d.mono(x + 10.0 * cw, top, "⋯", num_c);
                        } else {
                            let num = |n: u32| if n == 0 { String::new() } else { n.to_string() };
                            let (o, n) = (num(dl.old), num(dl.new));
                            d.mono(x + (5 - o.len().min(5)) as f32 * cw, top, &o, num_c);
                            d.mono(x + (11 - n.len().min(5)) as f32 * cw, top, &n, num_c);
                            d.mono(x + 12.5 * cw, top, sign, sc);
                        }
                    }
                    let tx = x + GUTTER_CELLS as f32 * cw;
                    let fg = match dl.kind {
                        LineKind::Hunk | LineKind::Note => num_c,
                        _ => map.fg(CODE_FG),
                    };
                    spans(d, &dl.text, *a, *b, &dl.cols, tx, top, fg, map);
                }
                Row::Gap => {}
            }
        }
        self.laid.rows = rows;
        d.clip(None);
        d.scrollbar(BarId::Changes, r, total, r.h, self.view_scroll);
    }

    /// "+12 −3" and five blocks, ending at `right`: its width.
    fn stat(&mut self, d: &mut Desk, right: f32, cy: f32, f: &FileDiff) -> f32 {
        let l = d.look;
        let bs = d.u(8.0);
        let gap = d.u(2.0);
        let total = f.add + f.del;
        let green = if total == 0 { 0 } else { ((f.add as f32 / total as f32) * 5.0).round() as usize };
        let red = if total == 0 { 0 } else { 5 - green };
        let mut x = right - 5.0 * (bs + gap);
        let start = x;
        for k in 0..5 {
            let c = if k < green {
                l.ok
            } else if k < green + red {
                l.err
            } else {
                l.sep
            };
            d.fill(Rect::new(x, cy - bs / 2.0, bs, bs), d.u(2.0), c);
            x += bs + gap;
        }
        let mut tx = start - d.u(10.0);
        if f.binary && f.add + f.del == 0 {
            tx = d.text_right(tx, cy, "binary", SMALL, false, l.dim);
        } else {
            tx = d.text_right(tx, cy, &format!("−{}", f.del), SMALL, true, l.err) - d.u(6.0);
            tx = d.text_right(tx, cy, &format!("+{}", f.add), SMALL, true, l.ok);
        }
        right - tx
    }
}

/// Cells before a line's text: its numbers before and after, and + or −.
const GUTTER_CELLS: usize = 14;

/// The right side for `s`, `w` wide: rows (text wrapped, long lines going on over rows).
fn lay_out(d: &mut Desk, w: f32, s: &Shown, key: (u64, u32, u32, bool)) -> Laid {
    let mut laid = Laid { key, ..Laid::default() };
    let (cw, ch) = d.cell();
    let mut y = 0.0;
    let mut push = |laid: &mut Laid, h: f32, r: Row| {
        if matches!(r, Row::Head(_)) {
            laid.heads.push(y);
        }
        laid.rows.push((y, h, r));
        y += h;
        laid.total = y;
    };
    let (title, body) = s.message.split_once('\n').unwrap_or((&s.message, ""));
    let (big_h, body_h) = (d.line_h(BIG) + d.u(8.0), d.line_h(BODY) + d.u(6.0));
    for t in d.wrap(title.trim(), BIG, true, w) {
        push(&mut laid, big_h, Row::Title(t));
    }
    // The rest of the message only when asked for (it can be long): its title is enough to go by.
    let body = body.trim();
    if !body.is_empty() {
        push(&mut laid, d.u(30.0), Row::Toggle);
    }
    if !body.is_empty() && key.3 {
        push(&mut laid, d.u(4.0), Row::Gap);
        for para in body.lines() {
            let lines = if para.trim().is_empty() { vec![String::new()] } else { d.wrap(para, BODY, false, w) };
            for t in lines {
                push(&mut laid, body_h, Row::Body(t));
            }
        }
    }
    push(&mut laid, d.u(8.0), Row::Gap);
    push(&mut laid, d.u(30.0), Row::Meta);
    push(&mut laid, d.u(10.0), Row::Gap);
    push(&mut laid, d.u(32.0), Row::Summary);
    for i in 0..s.files.len() {
        push(&mut laid, d.u(26.0), Row::File(i));
    }
    push(&mut laid, d.u(18.0), Row::Gap);
    // Each file's changes: numbers, a sign, then the text, going on over rows if long.
    let cols = (((w - d.u(16.0)) / cw) as usize).saturating_sub(GUTTER_CELLS).max(10);
    for (fi, f) in s.files.iter().enumerate() {
        push(&mut laid, d.u(38.0), Row::Head(fi));
        if f.binary && f.lines.is_empty() {
            push(&mut laid, d.u(30.0), Row::Binary);
        }
        for (li, line) in f.lines.iter().enumerate() {
            // Nothing's left out before a file's first lines.
            if line.kind == LineKind::Hunk && line.old <= 1 && line.new <= 1 && line.text.is_empty() {
                continue;
            }
            for (k, (a, b)) in pieces(&line.text, cols).into_iter().enumerate() {
                push(&mut laid, ch, Row::Line { file: fi, line: li, a, b, first: k == 0 });
            }
        }
        if f.cut {
            push(&mut laid, d.u(30.0), Row::Cut(fi));
        }
        push(&mut laid, d.u(18.0), Row::Gap);
    }
    laid
}

/// `text` cut into rows of at most `cols` cells, after a space where there's one in the row's
/// second half: byte ranges (one, empty, for an empty line).
fn pieces(text: &str, cols: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut start, mut w) = (0, 0);
    // The last space in this row: where after it, and the cells up to there.
    let mut space: Option<(usize, usize)> = None;
    for (i, c) in text.char_indices() {
        let cw = crate::grid::char_width(c).max(0) as usize;
        if w + cw > cols && i > start {
            match space.filter(|s| s.1 * 2 >= cols) {
                Some((at, sw)) => {
                    out.push((start, at));
                    (start, w) = (at, w - sw);
                }
                None => {
                    out.push((start, i));
                    (start, w) = (i, 0);
                }
            }
            space = None;
        }
        w += cw;
        if c == ' ' {
            space = Some((i + 1, w));
        }
    }
    out.push((start, text.len()));
    out
}

/// Text [a, b) of a line at (x, top), in its colours (the rest in `fg`).
#[allow(clippy::too_many_arguments)]
fn spans(d: &mut Desk, text: &str, a: usize, b: usize, cols: &[(usize, usize, u32)], x: f32, top: f32, fg: u32, map: &ColourMap) {
    let cw = d.cell().0;
    let mut at = a;
    let mut col = 0usize;
    let put = |d: &mut Desk, s: usize, e: usize, c: u32, col: &mut usize| {
        if s >= e {
            return;
        }
        let piece = &text[s..e];
        d.mono(x + *col as f32 * cw, top, piece, c);
        *col += piece.chars().map(|ch| crate::grid::char_width(ch).max(0) as usize).sum::<usize>();
    };
    for &(s, e, c) in cols.iter().filter(|(s, e, _)| *e > a && *s < b) {
        let (s, e) = (s.max(a), e.min(b));
        if s > at {
            put(d, at, s, fg, &mut col);
        }
        put(d, s.max(at), e, map.fg(c), &mut col);
        at = at.max(e);
    }
    put(d, at, b, fg, &mut col);
}

fn status_look(s: char, l: &Look) -> (&'static str, u32) {
    match s {
        'A' => ("A", l.ok),
        'D' => ("D", l.err),
        'R' => ("R", l.work),
        '?' => ("N", l.ok),
        _ => ("M", l.accent),
    }
}

fn file_label(f: &FileDiff) -> String {
    let p = crate::markup::sanitize(&f.path);
    match (&f.from, f.status) {
        (Some(from), _) => format!("{} → {p}", crate::markup::sanitize(from)),
        (None, '?') => format!("{p}  (new, not added yet)"),
        _ => p,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    #[test]
    fn a_log_is_read_into_commits() {
        let s = "abc\x1fAda\x1f1700000000\x1fHEAD -> main, tag: v1, origin/HEAD\x1fp1\x1fFirst: the start\x1e\ndef\x1fBo\x1f1690000000\x1f\x1f\x1fRoot\x1e\n";
        let v = parse_log(s);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].refs, ["HEAD -> main", "tag: v1"]);
        assert_eq!((v[0].parents, v[1].parents), (1, 0));
        assert_eq!(v[0].subject, "First: the start");
        assert!(v[1].refs.is_empty());
    }

    #[test]
    fn a_patch_is_read_into_files_and_numbered_lines() {
        let p = lines(
            "diff --git a/src/a b.rs b/src/a b.rs
index 1..2 100644
--- a/src/a b.rs
+++ b/src/a b.rs
@@ -10,3 +10,4 @@ fn x() {
 let a = 1;
-let b = 2;
+let b = 3;
+let c = 4;
 }
\\ No newline at end of file
diff --git a/old.txt b/new.txt
similarity index 90%
rename from old.txt
rename to new.txt
diff --git a/gone.md b/gone.md
deleted file mode 100644
--- a/gone.md
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/logo.png b/logo.png
new file mode 100644
Binary files /dev/null and b/logo.png differ",
        );
        let f = parse_patch(&p);
        assert_eq!(f.len(), 4);
        assert_eq!((f[0].path.as_str(), f[0].status, f[0].add, f[0].del), ("src/a b.rs", 'M', 2, 1));
        let nums: Vec<(LineKind, u32, u32)> = f[0].lines.iter().map(|l| (l.kind, l.old, l.new)).collect();
        assert_eq!(nums, [(LineKind::Hunk, 10, 10), (LineKind::Ctx, 10, 10), (LineKind::Del, 11, 0), (LineKind::Add, 0, 11), (LineKind::Add, 0, 12), (LineKind::Ctx, 12, 13), (LineKind::Note, 0, 0)]);
        assert_eq!(f[0].lines[3].text, "let b = 3;");
        assert_eq!(f[0].lines[0].text, "fn x() {", "a hunk: the function it's in");
        assert_eq!((f[1].path.as_str(), f[1].from.as_deref(), f[1].status), ("new.txt", Some("old.txt"), 'R'));
        assert_eq!((f[2].path.as_str(), f[2].status, f[2].del), ("gone.md", 'D', 1));
        assert!(f[3].binary && f[3].status == 'A');
        // Code coloured as the conversation colours it.
        let mut f = f;
        colour(&mut f);
        assert!(!f[0].lines[1].cols.is_empty(), "let: a keyword");
    }

    #[test]
    fn files_past_the_limit_are_listed_unread() {
        let mut f = parse_patch(&lines("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y"));
        add_unread(&mut f, "1\t1\ta.rs\x005\t0\tb.rs\x00-\t-\tpic.png\x000\t0\t\x00old.rs\x00new.rs\x00");
        let got: Vec<(&str, u32, bool, bool)> = f.iter().map(|f| (f.path.as_str(), f.add, f.binary, f.cut)).collect();
        assert_eq!(got, [("a.rs", 1, false, true), ("b.rs", 5, false, true), ("pic.png", 0, true, true), ("new.rs", 0, false, true)]);
        assert_eq!(f[3].from.as_deref(), Some("old.rs"));
    }

    #[test]
    fn long_lines_go_on_over_rows_by_their_cells() {
        assert_eq!(pieces("", 4), [(0, 0)]);
        assert_eq!(pieces("abcdefghij", 4), [(0, 4), (4, 8), (8, 10)]);
        // After a space when one's in the row's second half; mid-word if not.
        assert_eq!(pieces("let total = sum", 10), [(0, 10), (10, 15)]);
        assert_eq!(pieces("a configuration", 8), [(0, 8), (8, 15)]);
        assert_eq!(pieces("the configs", 8), [(0, 4), (4, 11)]);
        // Wide characters take two cells.
        assert_eq!(pieces("日本語x", 4), [(0, 6), (6, 10)]);
    }

    #[test]
    fn times_read_as_people_say_them() {
        let now = 1_800_000_000;
        assert_eq!(ago(now - 5, now), "just now");
        assert_eq!(ago(now - 60, now), "1 minute ago");
        assert_eq!(ago(now - 7200, now), "2 hours ago");
        assert_eq!(ago(now - 90_000, now), "yesterday");
        assert_eq!(ago(now - 5 * 86_400, now), "5 days ago");
        assert!(day_of(now).1.starts_with("Commits on "));
        assert_eq!(day_of(now).0, day_of(now + 1).0);
    }

    /// git, with nothing of the user's own config, in a folder of its own.
    fn git_in(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn git_answers_the_same_here_and_through_a_host() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("crud-gitview-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git_in(&d, &["init", "-q"]);
        std::fs::write(d.join("a.rs"), "fn a() {}\n").unwrap();
        git_in(&d, &["add", "."]);
        git_in(&d, &["commit", "-q", "-m", "First\n\nThe body."]);
        std::fs::write(d.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        std::fs::write(d.join("new.txt"), "hello\n").unwrap();
        let here = Git { dir: d.clone(), sandbox: None, away: None };
        // Asked as a window asks its host (numbered, as text), answered as the host answers.
        let n = std::sync::atomic::AtomicU64::new(0);
        let there = Git {
            away: Some(Away(std::sync::Arc::new(move |mut q: serde_json::Value| {
                q["id"] = (1000 + n.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).into();
                let q: serde_json::Value = serde_json::from_str(&q.to_string()).unwrap();
                let a: serde_json::Value = serde_json::from_str(&serve(&q, None).to_string()).unwrap();
                if a["ev"] == "error" { Err(a["error"].as_str().unwrap_or("").to_string()) } else { Ok(a) }
            }))),
            ..here.clone()
        };
        fn j<T: serde::Serialize>(r: Result<T, String>) -> Result<serde_json::Value, String> {
            r.map(|x| serde_json::to_value(x).unwrap())
        }
        assert_eq!(here.head(), there.head());
        assert_eq!(here.changes(), there.changes());
        assert_eq!(j(here.log(0)), j(there.log(0)));
        let first = here.log(0).unwrap().0.remove(0).hash;
        for hash in [None, Some(first.as_str()), Some("not-a-commit")] {
            assert_eq!(j(here.show(hash)), j(there.show(hash)), "show {hash:?}");
        }
        assert!(here.head().is_ok() && here.changes() == 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_repository_is_read_its_commits_and_changes() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("crud-gitview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        git_in(&d, &["init", "-q"]);
        std::fs::write(d.join("a.rs"), "fn a() {}\n").unwrap();
        git_in(&d, &["add", "."]);
        git_in(&d, &["commit", "-q", "-m", "First\n\nThe body."]);
        std::fs::write(d.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        git_in(&d, &["commit", "-q", "-am", "Second"]);
        // Not committed: a change, and a file not tracked.
        std::fs::write(d.join("a.rs"), "fn b() {}\n").unwrap();
        std::fs::write(d.join("new.txt"), "hello\n").unwrap();
        // A repository's own diff program never runs.
        let marker = d.join("ran");
        git_in(&d, &["config", "diff.external", &format!("touch {}", marker.display())]);
        let g = Git { dir: d.clone(), sandbox: None, away: None };
        let (top, branch) = g.head().unwrap();
        assert_eq!((top.canonicalize().unwrap(), branch.as_str()), (d.canonicalize().unwrap(), "main"));
        assert_eq!(g.changes(), 2);
        let (log, more) = g.log(0).unwrap();
        assert_eq!(log.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
        assert!(!more);
        let first = g.show(Some(&log[1].hash)).unwrap();
        assert_eq!(first.message, "First\n\nThe body.");
        assert_eq!((first.files.len(), first.files[0].status, first.files[0].add), (1, 'A', 1));
        let second = g.show(Some(&log[0].hash)).unwrap();
        assert_eq!((second.files[0].add, second.files[0].del), (1, 0));
        let now = g.show(None).unwrap();
        let got: Vec<(&str, char, u32, u32)> = now.files.iter().map(|f| (f.path.as_str(), f.status, f.add, f.del)).collect();
        assert_eq!(got, [("a.rs", 'M', 0, 1), ("new.txt", '?', 1, 0)]);
        assert!(!marker.exists(), "the repository's diff.external ran");
        // Not a repository.
        let e = Git { dir: std::env::temp_dir(), sandbox: None, away: None }.head();
        assert!(e.is_err() || e.is_ok_and(|(t, _)| t != std::env::temp_dir()));
        // In a work tab's sandbox: git sees the repository (it's the tab's folder) and runs there.
        if crate::sandbox::available() {
            let home = d.join("home");
            std::fs::create_dir_all(&home).unwrap();
            let p = crate::sandbox::Policy { kind: crate::sandbox::Kind::Allow, rw: vec![d.clone()], ro: Vec::new(), hide: Vec::new(), gpg: None, home: None, shared: Default::default() };
            let boxed = Git { dir: d.clone(), sandbox: Some(crate::sandbox::bwrap_args(&p, &home, crate::sandbox::uid())), away: None };
            let (log, _) = boxed.log(0).unwrap();
            assert_eq!(log.len(), 2);
            assert_eq!(boxed.show(None).unwrap().files.len(), 2);
            assert!(!marker.exists());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
