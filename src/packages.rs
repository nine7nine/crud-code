//! show_packages: this Arch system's packages, answered here. The system at a glance, packages
//! in detail (why each is installed, what it needs and what needs it, its linked libraries,
//! files and history), searches, lists, the package that owns a file, pacman's history, and a
//! built package or a PKGBUILD checked. It reads pacman's own database and log and asks pacman
//! and its tools the rest, so Claude needn't run them one by one. It's drawn as a report: bars
//! that open.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__show_packages";
/// Rows of a list in the panel at most.
const MOST: usize = 300;
/// What Claude hears back of a list, unless it asks for more or fewer.
const LIMIT: usize = 40;
/// Transactions of the history, unless asked otherwise.
const TRANSACTIONS: usize = 12;

/// Whether this is an Arch system (pacman and its database are here).
pub fn available() -> bool {
    crate::sandbox::which("pacman").is_some() && Path::new("/var/lib/pacman/local").is_dir()
}

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    json!({
        "name": "show_packages",
        "description": "Answer questions about this Arch Linux system's packages in Crud-Code, the app this conversation runs in, instead of running pacman, pactree, checkupdates, readelf, grep or ls yourself: one call reads pacman's database, log and tools here and shows the answer to the user as a panel (bars that open), and you get the facts back in short. Views: overview (counts and sizes, updates waiting, orphans, packages not from the repositories, the biggest, recent changes, the kernel and whether a restart is due, the package cache, .pacnew files); package (names, installed or in the repositories: version, why it's installed, what it needs and what needs it, optional ones, its linked libraries against its depends, its files, its history); search (query, in names and descriptions, in the repositories and installed); list (installed ones, by filter and sort); owns (names: paths or commands: the package that owns each, or would); history (pacman's log: its transactions, or these names' changes, since a date); check (names: a built package, a PKGBUILD, or a folder with one: its dependencies here, linked libraries against its depends, and the installed version against it). With no view: names make it package, a query search, else overview. The user sees the panel, so don't repeat it; answer from what you get back.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "view": {"type": "string", "enum": ["overview", "package", "search", "list", "owns", "history", "check"]},
                "names": {"type": "array", "items": {"type": "string"}, "description": "Packages (package, history), paths or commands (owns), or a file or folder (check)."},
                "query": {"type": "string", "description": "search: words to find in names and descriptions, installed or not (all of them; pacman's regular expressions). list: only installed ones whose names or descriptions have these words."},
                "filter": {"type": "string", "description": "list: explicit, dependencies, foreign (not from the repositories), orphans, upgradable, or a repository's or group's name. Left out: all."},
                "sort": {"type": "string", "enum": ["name", "size", "installed"], "description": "list: by name (the default), size (biggest first) or when installed or upgraded (latest first)."},
                "since": {"type": "string", "description": "history: changes since; list: installed or upgraded since. A date (2026-12-01), or how long ago (7d, 12h, 2w)."},
                "refresh": {"type": "boolean", "description": "Updates checked against the mirrors now (checkupdates), not as of the last sync."},
                "limit": {"type": "integer", "description": "How many rows you get back at most (40 if left out)."}
            }
        }
    })
}

/// The call's header: what it looks at.
pub fn summary(input: &Value) -> String {
    let names = names(input);
    let q = input.get("query").and_then(Value::as_str).unwrap_or("").trim();
    match view(input).as_str() {
        "overview" => "this system".into(),
        "search" => format!("\u{201c}{q}\u{201d}"),
        "list" => match input.get("filter").and_then(Value::as_str).map(str::trim).filter(|f| !f.is_empty()) {
            Some(f) => format!("{f} packages"),
            None => "installed packages".into(),
        },
        "history" if names.is_empty() => "pacman's log".into(),
        "check" => names.first().map(|n| crate::config::tilde(Path::new(n))).unwrap_or_default(),
        _ => names.join(", "),
    }
}

fn names(input: &Value) -> Vec<String> {
    let mut v: Vec<String> = input.get("names").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    v.dedup();
    v
}

fn view(input: &Value) -> String {
    match input.get("view").and_then(Value::as_str).map(str::trim) {
        Some(v) if !v.is_empty() => v.to_lowercase(),
        _ if !names(input).is_empty() => "package".into(),
        _ if input.get("query").and_then(Value::as_str).is_some_and(|q| !q.trim().is_empty()) => "search".into(),
        _ => "overview".into(),
    }
}

/// The call answered: what Claude hears back, whether that's an error, and the panel.
pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<crate::report::Report>) {
    if !available() {
        return ("pacman isn't here: this isn't an Arch system, so there are no packages to show.".into(), true, None);
    }
    let limit = input.get("limit").and_then(Value::as_u64).map_or(LIMIT, |n| (n as usize).clamp(1, MOST));
    let names = names(input);
    let paths = Paths::ask();
    let out = match view(input).as_str() {
        "overview" => overview(&paths, limit),
        "package" if names.is_empty() => Err("Give the packages' names.".into()),
        "package" => package(&paths, &names, sandbox),
        "search" => search(&paths, input.get("query").and_then(Value::as_str).unwrap_or("").trim(), limit),
        "list" => {
            let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").trim();
            let ask = Ask {
                filter: s("filter"),
                query: s("query"),
                since: s("since"),
                sort: if s("sort").is_empty() { "name" } else { s("sort") },
                fresh: input.get("refresh").and_then(Value::as_bool).unwrap_or(false),
            };
            list(&paths, &ask, limit)
        }
        "owns" if names.is_empty() => Err("Give the paths or commands.".into()),
        "owns" => owns(&paths, &names, cwd, sandbox),
        "history" => history(&paths, &names, input.get("since").and_then(Value::as_str).unwrap_or("").trim(), input.get("limit").and_then(Value::as_u64).map(|n| n as usize)),
        "check" => match names.first() {
            Some(p) => check(&paths, &absolute(p, cwd), sandbox),
            None => Err("Give the package file, the PKGBUILD, or the folder with one.".into()),
        },
        v => Err(format!("There's no view \u{201c}{v}\u{201d}: overview, package, search, list, owns, history or check.")),
    };
    match out {
        Ok((text, report)) => (format!("{text}\nShown to the user as a panel: don't repeat it; answer from this."), false, Some(crate::report::Report::new(&report))),
        Err(e) => (e, true, None),
    }
}

fn absolute(p: &str, cwd: &Path) -> PathBuf {
    let p = crate::config::expand(p);
    if p.is_absolute() { p } else { cwd.join(p) }
}

// ------------------------------------------------------------------------------ pacman's own ---

/// Where pacman keeps its database, log and downloads (as pacman-conf says).
struct Paths {
    db: PathBuf,
    log: PathBuf,
    cache: Vec<PathBuf>,
}

impl Paths {
    fn ask() -> Paths {
        let mut p = Paths { db: "/var/lib/pacman".into(), log: "/var/log/pacman.log".into(), cache: Vec::new() };
        if let Ok(o) = cmd("pacman-conf", &["DBPath", "LogFile", "CacheDir"], None, None, 5) {
            for line in o.lines() {
                match line.split_once(" = ") {
                    Some(("DBPath", v)) => p.db = v.trim().into(),
                    Some(("LogFile", v)) => p.log = v.trim().into(),
                    Some(("CacheDir", v)) => p.cache.push(v.trim().into()),
                    _ => {}
                }
            }
        }
        if p.cache.is_empty() {
            p.cache.push("/var/cache/pacman/pkg".into());
        }
        p
    }
    /// When the repositories' lists were last synced (seconds).
    fn synced(&self) -> Option<i64> {
        std::fs::read_dir(self.db.join("sync"))
            .ok()?
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "db"))
            .filter_map(|e| e.metadata().ok()?.modified().ok())
            .max()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
    }
    /// Whether pacman's lists of the repositories' files are here (`pacman -Fy`).
    fn has_files(&self) -> bool {
        std::fs::read_dir(self.db.join("sync")).into_iter().flatten().flatten().any(|e| e.path().extension().is_some_and(|x| x == "files"))
    }
}

/// `prog args`, its words in English (in the tab's sandbox, without the network, if `sandbox`;
/// in `dir`), given `secs` at most: what it printed. Err: it couldn't run, or failed saying
/// nothing.
fn cmd(prog: &str, args: &[&str], sandbox: Option<&[String]>, dir: Option<&Path>, secs: u64) -> Result<String, String> {
    let (stdout, stderr, ok) = cmd_full(prog, args, sandbox, dir, secs)?;
    if !ok && stdout.trim().is_empty() {
        return Err(stderr.trim().to_string());
    }
    Ok(stdout)
}

fn cmd_full(prog: &str, args: &[&str], sandbox: Option<&[String]>, dir: Option<&Path>, secs: u64) -> Result<(String, String, bool), String> {
    cmd_env(prog, args, sandbox, dir, secs, &[])
}

/// As cmd_full, with these variables set.
fn cmd_env(prog: &str, args: &[&str], sandbox: Option<&[String]>, dir: Option<&Path>, secs: u64, env: &[(&str, &str)]) -> Result<(String, String, bool), String> {
    command(prog, args, sandbox, dir, secs, env, false)
}

/// `prog` run (in the tab's sandbox if any, with the network only if `net`), for at most `secs`:
/// its output, its errors, whether it succeeded.
pub(crate) fn command(prog: &str, args: &[&str], sandbox: Option<&[String]>, dir: Option<&Path>, secs: u64, env: &[(&str, &str)], net: bool) -> Result<(String, String, bool), String> {
    let mut c = match sandbox {
        Some(sb) => {
            let mut c = Command::new("bwrap");
            c.args(sb);
            if !net {
                c.arg("--unshare-net");
            }
            if let Some(d) = dir {
                c.arg("--chdir").arg(d);
            }
            c.arg("--").arg(prog).args(args);
            c
        }
        None => {
            let mut c = Command::new(prog);
            c.args(args);
            if let Some(d) = dir {
                c.current_dir(d);
            }
            c
        }
    };
    c.envs(env.iter().copied()).env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::platform::die_with_parent(&mut c);
    let mut child = c.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { format!("{prog} isn't installed here.") } else { format!("Couldn't run {prog}: {e}.") })?;
    let take = |s: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut s) = s {
                let _ = s.by_ref().take(256 << 20).read_to_end(&mut v);
            }
            v
        })
    };
    let out = take(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = take(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + Duration::from_secs(secs);
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{prog} took longer than {secs} seconds, so it was stopped."));
            }
        }
    };
    let s = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();
    Ok((s(out.join().unwrap_or_default()), s(err.join().unwrap_or_default()), ok))
}

/// An installed package, as pacman's database has it.
#[derive(Debug, Default, Clone)]
struct Pkg {
    name: String,
    version: String,
    desc: String,
    url: String,
    build: i64,
    installed: i64,
    size: u64,
    explicit: bool,
    packager: String,
    licenses: Vec<String>,
    groups: Vec<String>,
    depends: Vec<String>,
    optdepends: Vec<String>,
    provides: Vec<String>,
    conflicts: Vec<String>,
    replaces: Vec<String>,
    dir: PathBuf,
}

/// A database entry's `desc` (or a repository's `pacman -Si`, read as the same fields).
fn parse_desc(text: &str) -> Pkg {
    let mut p = Pkg { explicit: true, ..Pkg::default() };
    let mut key = "";
    for line in text.lines() {
        if line.starts_with('%') && line.ends_with('%') && line.len() > 2 {
            key = &line[1..line.len() - 1];
            continue;
        }
        if line.is_empty() {
            key = "";
            continue;
        }
        let v = line.to_string();
        match key {
            "NAME" => p.name = v,
            "VERSION" => p.version = v,
            "DESC" => p.desc = v,
            "URL" => p.url = v,
            "BUILDDATE" => p.build = v.parse().unwrap_or(0),
            "INSTALLDATE" => p.installed = v.parse().unwrap_or(0),
            "SIZE" => p.size = v.parse().unwrap_or(0),
            "REASON" => p.explicit = v.trim() != "1",
            "PACKAGER" => p.packager = v,
            "LICENSE" => p.licenses.push(v),
            "GROUPS" => p.groups.push(v),
            "DEPENDS" => p.depends.push(v),
            "OPTDEPENDS" => p.optdepends.push(v),
            "PROVIDES" => p.provides.push(v),
            "CONFLICTS" => p.conflicts.push(v),
            "REPLACES" => p.replaces.push(v),
            _ => {}
        }
    }
    p
}

/// A dependency's name, without its version or reason ("glibc>=2.38", "git: for /diff").
fn dep_name(spec: &str) -> &str {
    spec.split(['<', '>', '=', ':']).next().unwrap_or("").trim()
}

/// What's installed: every package, and who needs whom.
struct Local {
    pkgs: Vec<Pkg>,
    by: HashMap<String, usize>,
    gives: HashMap<String, Vec<usize>>,
    /// Who depends on each (required by), and who'd like it (optional for).
    needs: Vec<Vec<usize>>,
    wants: Vec<Vec<usize>>,
}

impl Local {
    fn load(db: &Path) -> Result<Local, String> {
        let dirs = std::fs::read_dir(db.join("local")).map_err(|e| format!("Couldn't read pacman's database ({}): {e}.", db.join("local").display()))?;
        let mut pkgs: Vec<Pkg> = dirs
            .flatten()
            .filter_map(|e| {
                let text = std::fs::read_to_string(e.path().join("desc")).ok()?;
                let mut p = parse_desc(&text);
                p.dir = e.path();
                (!p.name.is_empty()).then_some(p)
            })
            .collect();
        pkgs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Local::index(pkgs))
    }

    fn index(pkgs: Vec<Pkg>) -> Local {
        let by: HashMap<String, usize> = pkgs.iter().enumerate().map(|(i, p)| (p.name.clone(), i)).collect();
        let mut gives: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, p) in pkgs.iter().enumerate() {
            for g in &p.provides {
                gives.entry(dep_name(g).to_string()).or_default().push(i);
            }
        }
        let mut l = Local { needs: vec![Vec::new(); pkgs.len()], wants: vec![Vec::new(); pkgs.len()], pkgs, by, gives };
        for j in 0..l.pkgs.len() {
            for t in l.pkgs[j].depends.iter().flat_map(|d| l.resolve(d)).collect::<HashSet<_>>() {
                if t != j {
                    l.needs[t].push(j);
                }
            }
            for t in l.pkgs[j].optdepends.iter().flat_map(|d| l.resolve(d)).collect::<HashSet<_>>() {
                if t != j {
                    l.wants[t].push(j);
                }
            }
        }
        for v in l.needs.iter_mut().chain(l.wants.iter_mut()) {
            v.sort_unstable();
        }
        l
    }

    /// The installed packages that meet a dependency ("glibc>=2.38", "libcrypto.so=4-64", "sh"),
    /// by their name and version or by what they provide, as pacman matches them.
    fn resolve(&self, spec: &str) -> Vec<usize> {
        let d = Dep::parse(spec);
        let mut out: Vec<usize> = self.by.get(d.name).copied().filter(|&i| d.met_by(&self.pkgs[i].version)).into_iter().collect();
        for &i in self.gives.get(d.name).into_iter().flatten() {
            if !out.contains(&i) && self.pkgs[i].provides.iter().map(|g| Dep::parse(g)).any(|g| g.name == d.name && (d.op.is_none() || g.op == Some("=") && d.met_by(g.version))) {
                out.push(i);
            }
        }
        out
    }

    fn get(&self, name: &str) -> Option<&Pkg> {
        self.by.get(name).map(|&i| &self.pkgs[i])
    }

    fn orphan(&self, i: usize) -> bool {
        !self.pkgs[i].explicit && self.needs[i].is_empty() && self.wants[i].is_empty()
    }

    /// The packages installed explicitly that need `i`, directly or through others.
    fn roots(&self, i: usize) -> Vec<usize> {
        let mut seen = HashSet::from([i]);
        let mut q = VecDeque::from([i]);
        let mut roots = Vec::new();
        while let Some(k) = q.pop_front() {
            for &j in &self.needs[k] {
                if seen.insert(j) {
                    if self.pkgs[j].explicit {
                        roots.push(j);
                    } else {
                        q.push_back(j);
                    }
                }
            }
        }
        roots.sort_by(|&a, &b| self.pkgs[a].name.cmp(&self.pkgs[b].name));
        roots
    }

    /// A package's files (paths from /, folders left out).
    fn files(&self, i: usize) -> Vec<String> {
        let text = std::fs::read_to_string(self.pkgs[i].dir.join("files")).unwrap_or_default();
        let mut on = false;
        let mut out = Vec::new();
        for line in text.lines() {
            if line.starts_with('%') {
                on = line == "%FILES%";
                continue;
            }
            if on && !line.is_empty() && !line.ends_with('/') {
                out.push(format!("/{line}"));
            }
        }
        out
    }

    /// The installed packages with each library in /usr/lib, by their files.
    fn lib_owners(&self) -> HashMap<String, Vec<usize>> {
        let mut m: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, p) in self.pkgs.iter().enumerate() {
            let text = std::fs::read_to_string(p.dir.join("files")).unwrap_or_default();
            for line in text.lines() {
                // (64-bit libraries: the ones read here.)
                if let Some(rest) = line.strip_prefix("usr/lib/")
                    && !rest.contains('/')
                    && rest.contains(".so")
                {
                    m.entry(rest.to_string()).or_default().push(i);
                }
            }
        }
        m
    }

    /// Whether `dep` (a depends entry) is met here: by which package.
    fn met(&self, dep: &str) -> Option<&Pkg> {
        self.resolve(dep).first().map(|&i| &self.pkgs[i])
    }
}

/// Every package in the repositories: name → (repository, version).
fn repos() -> HashMap<String, (String, String)> {
    let mut m = HashMap::new();
    if let Ok(o) = cmd("pacman", &["-Sl"], None, None, 30) {
        for line in o.lines() {
            let mut w = line.split_whitespace();
            if let (Some(repo), Some(name), Some(ver)) = (w.next(), w.next(), w.next()) {
                m.entry(name.to_string()).or_insert((repo.to_string(), ver.to_string()));
            }
        }
    }
    m
}

/// The repositories, in pacman.conf's order.
fn repo_list() -> Vec<String> {
    cmd("pacman-conf", &["--repo-list"], None, None, 5).map(|o| o.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()).unwrap_or_default()
}

/// Updates waiting: name → (installed, new). Fresh from the mirrors (checkupdates) if `fresh`,
/// else as of the last sync.
fn updates(fresh: bool) -> Result<Vec<(String, String, String)>, String> {
    let out = if fresh {
        match cmd_full("checkupdates", &[], None, None, 90)? {
            // (2: nothing to update.)
            (o, e, ok) if !ok && o.trim().is_empty() && !e.trim().is_empty() => return Err(format!("checkupdates failed: {}", e.trim())),
            (o, _, _) => o,
        }
    } else {
        cmd_full("pacman", &["-Qu"], None, None, 30)?.0
    };
    Ok(out
        .lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            (w.len() >= 4 && w[2] == "->").then(|| (w[0].to_string(), w[1].to_string(), w[3].to_string()))
        })
        .collect())
}

/// A dependency: its name, and the versions it takes ("glibc>=2.38": ">=", "2.38").
struct Dep<'a> {
    name: &'a str,
    op: Option<&'a str>,
    version: &'a str,
}

impl<'a> Dep<'a> {
    fn parse(spec: &'a str) -> Dep<'a> {
        // (An optional one's reason follows ": ".)
        let spec = spec.split_once(": ").map_or(spec, |(d, _)| d).trim();
        for op in [">=", "<=", "=", "<", ">"] {
            if let Some((name, version)) = spec.split_once(op) {
                return Dep { name: name.trim(), op: Some(op), version: version.trim() };
            }
        }
        Dep { name: spec, op: None, version: "" }
    }
    /// Whether `version` is one it takes.
    fn met_by(&self, version: &str) -> bool {
        let c = vercmp(version, self.version);
        match self.op {
            None => true,
            Some("=") => c == 0,
            Some(">=") => c >= 0,
            Some("<=") => c <= 0,
            Some("<") => c < 0,
            Some(">") => c > 0,
            Some(_) => true,
        }
    }
}

/// `a` against `b`, as pacman orders versions (its vercmp): -1, 0 or 1. Epoch first, then the
/// version, then the release if both have one.
fn vercmp(a: &str, b: &str) -> i32 {
    if a == b {
        return 0;
    }
    // [epoch:]version[-release]
    let evr = |s: &'_ str| -> (String, String, Option<String>) {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        let (epoch, rest) = if s[digits..].starts_with(':') { (if digits == 0 { "0" } else { &s[..digits] }, &s[digits + 1..]) } else { ("0", s) };
        match rest.rsplit_once('-') {
            Some((v, r)) => (epoch.into(), v.into(), Some(r.into())),
            None => (epoch.into(), rest.into(), None),
        }
    };
    let (e1, v1, r1) = evr(a);
    let (e2, v2, r2) = evr(b);
    let mut c = rpmvercmp(&e1, &e2);
    if c == 0 {
        c = rpmvercmp(&v1, &v2);
        if c == 0
            && let (Some(r1), Some(r2)) = (r1, r2)
        {
            c = rpmvercmp(&r1, &r2);
        }
    }
    c
}

/// Versions compared a piece at a time (numbers as numbers, letters as words; letters before
/// numbers, and a trailing word older than nothing), as rpm and pacman do.
fn rpmvercmp(a: &str, b: &str) -> i32 {
    if a == b {
        return 0;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    let alnum = |c: u8| c.is_ascii_alphanumeric();
    while i < a.len() && j < b.len() {
        let (si, sj) = (i, j);
        while i < a.len() && !alnum(a[i]) {
            i += 1;
        }
        while j < b.len() && !alnum(b[j]) {
            j += 1;
        }
        if i >= a.len() || j >= b.len() {
            break;
        }
        // Separators of different lengths: the longer is newer.
        if i - si != j - sj {
            return if i - si < j - sj { -1 } else { 1 };
        }
        let (pi, pj) = (i, j);
        let num = a[i].is_ascii_digit();
        let kind = |c: u8| if num { c.is_ascii_digit() } else { c.is_ascii_alphabetic() };
        while i < a.len() && kind(a[i]) {
            i += 1;
        }
        while j < b.len() && kind(b[j]) {
            j += 1;
        }
        if pj == j {
            // A number against a word: the number is newer.
            return if num { 1 } else { -1 };
        }
        let (mut x, mut y) = (&a[pi..i], &b[pj..j]);
        if num {
            while x.len() > 1 && x[0] == b'0' {
                x = &x[1..];
            }
            while y.len() > 1 && y[0] == b'0' {
                y = &y[1..];
            }
            if x.len() != y.len() {
                return if x.len() > y.len() { 1 } else { -1 };
            }
        }
        match x.cmp(y) {
            std::cmp::Ordering::Less => return -1,
            std::cmp::Ordering::Greater => return 1,
            std::cmp::Ordering::Equal => {}
        }
    }
    let (ra, rb) = (&a[i.min(a.len())..], &b[j.min(b.len())..]);
    if ra.is_empty() && rb.is_empty() {
        return 0;
    }
    // A word left over is older than nothing; anything else left over is newer.
    if (ra.is_empty() && !rb[0].is_ascii_alphabetic()) || ra.first().is_some_and(u8::is_ascii_alphabetic) { -1 } else { 1 }
}

// ------------------------------------------------------------------------ the libraries linked ---

/// The libraries an ELF file asks for (its DT_NEEDED), if it's a 64-bit little-endian one.
fn needed<R: Read + Seek>(r: &mut R) -> Option<Vec<String>> {
    let mut at = |off: u64, n: usize| -> Option<Vec<u8>> {
        r.seek(SeekFrom::Start(off)).ok()?;
        let mut b = vec![0; n];
        r.read_exact(&mut b).ok()?;
        Some(b)
    };
    let h = at(0, 64)?;
    if &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        return None;
    }
    let u16_ = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32_ = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4])) as u64;
    let u64_ = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
    let (shoff, shsize, shnum) = (u64_(&h, 0x28), u16_(&h, 0x3a), u16_(&h, 0x3c));
    if shsize < 64 || shnum == 0 || shnum > 4096 {
        return None;
    }
    let sh = at(shoff, shsize * shnum)?;
    let sect = |k: usize| &sh[k * shsize..k * shsize + 64];
    let dynamic = (0..shnum).find(|&k| u32_(sect(k), 4) == 6)?;
    let d = sect(dynamic);
    let (off, size, link) = (u64_(d, 0x18), u64_(d, 0x20), u32_(d, 0x28) as usize);
    if link >= shnum || size > 1 << 20 {
        return Some(Vec::new());
    }
    let s = sect(link);
    let (str_off, str_size) = (u64_(s, 0x18), u64_(s, 0x20));
    if str_size > 16 << 20 {
        return Some(Vec::new());
    }
    let dy = at(off, size as usize)?;
    let strs = at(str_off, str_size as usize)?;
    let mut out = Vec::new();
    for e in dy.as_chunks::<16>().0 {
        let e = &e[..];
        match u64_(e, 0) {
            0 => break,
            1 => {
                let v = u64_(e, 8) as usize;
                if let Some(rest) = strs.get(v..) {
                    let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
                    out.push(String::from_utf8_lossy(&rest[..end]).into_owned());
                }
            }
            _ => {}
        }
    }
    Some(out)
}

/// The libraries a file asks for, if it's a 64-bit ELF file (itself, not a link to another).
fn needs_of(path: &Path) -> Option<Vec<String>> {
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    needed(&mut std::fs::File::open(path).ok()?)
}

/// Whether a path is where programs and libraries go.
fn may_link(p: &str) -> bool {
    let p = p.trim_start_matches('/');
    (p.starts_with("usr/bin/") || p.starts_with("usr/lib/") || p.starts_with("usr/lib32/") || p.starts_with("opt/")) && !p.ends_with(".a") && !p.ends_with(".py") && !p.ends_with(".h")
}

/// What a package is, to weigh what it links: its name, depends, optional ones and files.
struct Linker<'a> {
    name: &'a str,
    depends: &'a [String],
    optdepends: &'a [String],
    files: &'a [String],
}

/// What these packages depend on, all the way down: each with the one of them it's through.
fn below(l: &Local, from: &HashSet<usize>) -> HashMap<usize, usize> {
    let mut through: HashMap<usize, usize> = HashMap::new();
    let mut q: VecDeque<(usize, usize)> = from.iter().map(|&d| (d, d)).collect();
    while let Some((k, via)) = q.pop_front() {
        for dep in &l.pkgs[k].depends {
            for t in l.resolve(dep) {
                if !from.contains(&t) && !through.contains_key(&t) {
                    through.insert(t, via);
                    q.push_back((t, via));
                }
            }
        }
    }
    through
}

/// A package's linked libraries against what it depends on: (library, its package, how).
fn linking(l: &Local, owners: &HashMap<String, Vec<usize>>, wanted: &HashSet<String>, p: &Linker) -> Vec<(String, String, Link)> {
    let direct: HashSet<usize> = p.depends.iter().flat_map(|d| l.resolve(d)).collect();
    let through = below(l, &direct);
    let optional: HashSet<usize> = p.optdepends.iter().flat_map(|d| l.resolve(d)).collect();
    let mut opt_through = below(l, &optional);
    opt_through.extend(optional.iter().map(|&i| (i, i)));
    // Its own libraries, wherever it keeps them (found by its rpath).
    let own: HashSet<&str> = p.files.iter().filter_map(|f| f.rsplit('/').next()).filter(|b| b.contains(".so")).collect();
    let mut out: Vec<(String, String, Link)> = wanted
        .iter()
        .map(|lib| {
            if own.contains(lib.as_str()) {
                return (lib.clone(), p.name.to_string(), Link::Own);
            }
            // Of the packages with it, the one it's best met by.
            let how = |i: usize| match () {
                _ if l.pkgs[i].name == p.name => Link::Own,
                _ if direct.contains(&i) => Link::Direct,
                _ => match (through.get(&i), opt_through.get(&i)) {
                    (Some(&via), _) => Link::Through(l.pkgs[via].name.clone()),
                    (None, Some(&via)) => Link::Optional(l.pkgs[via].name.clone()),
                    _ => Link::Missing,
                },
            };
            match owners.get(lib).into_iter().flatten().map(|&i| (i, how(i))).max_by_key(|(_, k)| k.rank()) {
                None => (lib.clone(), String::new(), Link::Unknown),
                Some((i, k)) => (lib.clone(), l.pkgs[i].name.clone(), k),
            }
        })
        .collect();
    out.sort_by(|a, b| a.2.rank().cmp(&b.2.rank()).then(a.0.cmp(&b.0)));
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Link {
    /// Not depended on at all.
    Missing,
    /// No installed package has it.
    Unknown,
    /// Through an optional dependency.
    Optional(String),
    Through(String),
    Direct,
    Own,
}

impl Link {
    fn rank(&self) -> u8 {
        match self {
            Link::Missing => 0,
            Link::Unknown => 1,
            Link::Optional(_) => 2,
            Link::Through(_) => 3,
            Link::Direct => 4,
            Link::Own => 5,
        }
    }
    fn cell(&self) -> Value {
        match self {
            Link::Missing => json!({"text": "not in its depends", "status": "warning"}),
            Link::Unknown => json!({"text": "no installed package has it", "status": "failed"}),
            Link::Optional(via) => json!({"text": format!("optional, through {via}"), "status": "info"}),
            Link::Through(via) => json!({"text": format!("through {via}"), "status": "done"}),
            Link::Direct => json!({"text": "in its depends", "status": "done"}),
            Link::Own => json!({"text": "its own", "status": "done"}),
        }
    }
}

// ----------------------------------------------------------------------------------- words ---

pub(crate) fn size(n: u64) -> String {
    match n {
        0..1_000 => format!("{n} bytes"),
        1_000..1_000_000 => format!("{:.0} kB", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.1} GB", n as f64 / 1e9),
    }
}

/// "Dec 12, 2026" (this year: "Dec 12, 15:01").
fn date(t: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(t) else { return String::new() };
    let tz = jiff::tz::TimeZone::system();
    let z = ts.to_zoned(tz.clone());
    let this_year = jiff::Timestamp::now().to_zoned(tz).year();
    z.strftime(if z.year() == this_year { "%b %-d, %H:%M" } else { "%b %-d, %Y" }).to_string()
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { many })
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `items` joined, the first `most` of them ("and 12 more").
fn some(items: &[String], most: usize) -> String {
    if items.len() <= most {
        return items.join(", ");
    }
    format!("{}, and {} more", items[..most].join(", "), items.len() - most)
}

fn why(l: &Local, i: usize) -> String {
    if l.pkgs[i].explicit { "explicitly".into() } else { "as a dependency".into() }
}

fn section(title: &str, columns: &[&str], rows: Vec<Value>) -> Value {
    json!({"title": title, "columns": columns, "rows": rows})
}

/// A section, its bar showing this of it while it's closed.
fn glimpse(mut section: Value, preview: String) -> Value {
    section["preview"] = json!(preview);
    section
}

// -------------------------------------------------------------------------------- overview ---

fn overview(paths: &Paths, limit: usize) -> Result<(String, Value), String> {
    let l = Local::load(&paths.db)?;
    let repos = repos();
    let order = repo_list();
    let total: u64 = l.pkgs.iter().map(|p| p.size).sum();
    let explicit = l.pkgs.iter().filter(|p| p.explicit).count();
    let foreign: Vec<usize> = (0..l.pkgs.len()).filter(|&i| !repos.is_empty() && !repos.contains_key(&l.pkgs[i].name)).collect();
    let orphans: Vec<usize> = (0..l.pkgs.len()).filter(|&i| l.orphan(i)).collect();
    let ups = updates(false).unwrap_or_default();
    let synced = paths.synced();
    let mut text = Vec::new();
    let mut sections = Vec::new();
    let mut warn = false;
    let when_synced = synced.map_or_else(|| "never synced".to_string(), |t| format!("last synced {}", crate::gitview::ago(t, now())));
    let summary = format!(
        "{} ({} explicitly, {} as dependencies), {} in all. {} waiting ({when_synced}).",
        count(l.pkgs.len(), "package", "packages"),
        thousands(explicit),
        thousands(l.pkgs.len() - explicit),
        size(total),
        match ups.len() {
            0 => "No updates".to_string(),
            n => count(n, "update", "updates"),
        }
    );
    text.push(summary.clone());
    if !ups.is_empty() {
        sections.push(json!({"title": "Updates waiting", "columns": ["Package", "Installed", "New"], "rows": ups.iter().map(|(n, a, b)| json!([n, a, b])).collect::<Vec<_>>(), "open": true}));
        text.push(format!("Updates: {}.", some(&ups.iter().map(|(n, a, b)| format!("{n} {a} -> {b}")).collect::<Vec<_>>(), limit)));
    }
    // The kernel: the one running, and whether its modules are still here.
    if let Some(k) = kernel(&l) {
        let row = |a: &str, b: Value| json!([a, b]);
        let mut rows = vec![row("Running", json!(k.running))];
        if let Some((name, ver)) = &k.package {
            rows.push(row("Package", json!(format!("{name} {ver}"))));
        }
        let status = if k.gone {
            warn = true;
            json!({"text": "its modules are gone: an upgrade replaced it; restart to use the new one", "status": "warning"})
        } else {
            json!({"text": "its modules are here", "status": "done"})
        };
        rows.push(row("State", status));
        let glimpse = format!("{}  ·  {}", k.running, if k.gone { "restart to use the new one" } else { "its modules are here" });
        sections.push(json!({"title": "Kernel", "columns": ["", ""], "rows": rows, "open": k.gone, "preview": glimpse}));
        text.push(format!(
            "Kernel: running {}{}; {}.",
            k.running,
            k.package.as_ref().map_or(String::new(), |(n, v)| format!(" ({n} {v} installed)")),
            if k.gone { "its modules are gone, so an upgrade replaced it: a restart is due" } else { "its modules are here" }
        ));
    }
    let pac = pacnew();
    if !pac.is_empty() {
        warn = true;
        sections.push(json!({"title": ".pacnew and .pacsave files", "bullets": pac.iter().map(|p| json!({"text": format!("`{p}`"), "status": "warning"})).collect::<Vec<_>>()}));
        text.push(format!(".pacnew/.pacsave files to merge: {}.", some(&pac, limit)));
    }
    let mut big: Vec<usize> = (0..l.pkgs.len()).collect();
    big.sort_by(|&a, &b| l.pkgs[b].size.cmp(&l.pkgs[a].size));
    big.truncate(15);
    sections.push(glimpse(
        section("Biggest", &["Package", "Size", "Installed"], big.iter().map(|&i| json!([l.pkgs[i].name, size(l.pkgs[i].size), why(&l, i)])).collect()),
        big.iter().map(|&i| format!("{} {}", l.pkgs[i].name, size(l.pkgs[i].size))).collect::<Vec<_>>().join(", "),
    ));
    text.push(format!("Biggest: {}.", big.iter().take(10).map(|&i| format!("{} {}", l.pkgs[i].name, size(l.pkgs[i].size))).collect::<Vec<_>>().join(", ")));
    if !foreign.is_empty() {
        sections.push(section(
            "Not from the repositories",
            &["Package", "Version", "Installed"],
            foreign.iter().map(|&i| json!([l.pkgs[i].name, l.pkgs[i].version, date(l.pkgs[i].installed)])).collect(),
        ));
        text.push(format!("Not from the repositories (AUR or built here): {}.", some(&foreign.iter().map(|&i| format!("{} {}", l.pkgs[i].name, l.pkgs[i].version)).collect::<Vec<_>>(), limit)));
    }
    if !orphans.is_empty() {
        let freed: u64 = orphans.iter().map(|&i| l.pkgs[i].size).sum();
        sections.push(glimpse(
            section("Orphans", &["Package", "Size", "Installed"], orphans.iter().map(|&i| json!([l.pkgs[i].name, size(l.pkgs[i].size), date(l.pkgs[i].installed)])).collect()),
            format!("{}: {}", size(freed), orphans.iter().map(|&i| l.pkgs[i].name.as_str()).collect::<Vec<_>>().join(", ")),
        ));
        text.push(format!("Orphans (dependencies nothing needs, {}): {}.", size(freed), some(&orphans.iter().map(|&i| l.pkgs[i].name.clone()).collect::<Vec<_>>(), limit)));
    } else {
        text.push("No orphans.".into());
    }
    // Recent changes, from pacman's log.
    let log = Log::read(&paths.log);
    if let Some(log) = &log {
        let recent: Vec<&Tx> = log.txs.iter().rev().filter(|t| !t.events.is_empty()).take(6).collect();
        if !recent.is_empty() {
            sections.push(glimpse(
                section("Recent changes", &["When", "Ran", "Changes"], recent.iter().map(|t| json!([date(t.at), format!("`{}`", short_cmd(&t.cmd)), t.said()])).collect()),
                recent.iter().map(|t| format!("{}: {}", crate::gitview::ago(t.at, now()), t.said())).collect::<Vec<_>>().join("  ·  "),
            ));
        }
        if let Some(t) = log.txs.iter().rev().find(|t| upgrade_all(&t.cmd)) {
            text.push(format!("Last full upgrade: {} ({}).", date(t.at), crate::gitview::ago(t.at, now())));
        }
        if let Some(t) = recent.first() {
            text.push(format!("Last change: {} — {} ({}).", date(t.at), t.said(), short_cmd(&t.cmd)));
        }
    }
    // The repositories, and how many of their packages are here.
    if !repos.is_empty() {
        let mut here: HashMap<&str, usize> = HashMap::new();
        let mut all: HashMap<&str, usize> = HashMap::new();
        for (name, (repo, _)) in &repos {
            *all.entry(repo.as_str()).or_default() += 1;
            if l.by.contains_key(name) {
                *here.entry(repo.as_str()).or_default() += 1;
            }
        }
        let names: Vec<&str> = if order.is_empty() { all.keys().copied().collect() } else { order.iter().map(String::as_str).collect() };
        sections.push(glimpse(
            section(
                "Repositories",
                &["Repository", "Installed from it", "Packages in it"],
                names.iter().map(|r| json!([r, here.get(r).copied().unwrap_or(0), all.get(r).copied().unwrap_or(0)])).collect(),
            ),
            names.iter().map(|r| format!("{r} {}", thousands(here.get(r).copied().unwrap_or(0)))).collect::<Vec<_>>().join("  ·  "),
        ));
        text.push(format!("Repositories: {}.", names.iter().map(|r| format!("{r} ({} installed)", here.get(r).copied().unwrap_or(0))).collect::<Vec<_>>().join(", ")));
    }
    // The package cache: what's kept, and what of it isn't installed.
    if let Some(c) = cache(&paths.cache, &l) {
        let said = format!("{} in {} files  ·  other versions {}  ·  not installed {}", size(c.bytes), thousands(c.files), size(c.old.1), size(c.gone.1));
        sections.push(glimpse(
            section(
                "Package cache",
                &["", "Files", "Size"],
                vec![
                    json!(["In all", c.files, size(c.bytes)]),
                    json!(["The installed versions", c.current.0, size(c.current.1)]),
                    json!(["Other versions", c.old.0, size(c.old.1)]),
                    json!(["Packages not installed", c.gone.0, size(c.gone.1)]),
                ],
            ),
            said,
        ));
        text.push(format!(
            "Package cache ({}): {} files, {}; other versions {}, packages not installed {}.",
            paths.cache.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
            c.files,
            size(c.bytes),
            size(c.old.1),
            size(c.gone.1)
        ));
    }
    let report = json!({"title": "This system's packages", "status": if warn { Some("warning") } else { None }, "summary": summary, "sections": sections});
    Ok((text.join("\n"), report))
}

struct Kernel {
    running: String,
    package: Option<(String, String)>,
    gone: bool,
}

/// The kernel running: its release, its package, and whether its modules are still here.
fn kernel(l: &Local) -> Option<Kernel> {
    let running = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?.trim().to_string();
    let dir = Path::new("/usr/lib/modules").join(&running);
    let base = std::fs::read_to_string(dir.join("pkgbase")).ok().map(|s| s.trim().to_string());
    let package = base.and_then(|b| l.get(&b).map(|p| (p.name.clone(), p.version.clone())));
    Some(Kernel { gone: !dir.is_dir(), running, package })
}

/// .pacnew and .pacsave files under /etc.
fn pacnew() -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::from("/etc")];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "pacnew" || x == "pacsave") {
                out.push(p.display().to_string());
            }
        }
        if out.len() > 200 {
            break;
        }
    }
    out.sort();
    out
}

struct Cache {
    files: usize,
    bytes: u64,
    current: (usize, u64),
    old: (usize, u64),
    gone: (usize, u64),
}

fn cache(dirs: &[PathBuf], l: &Local) -> Option<Cache> {
    let mut c = Cache { files: 0, bytes: 0, current: (0, 0), old: (0, 0), gone: (0, 0) };
    let mut any = false;
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        any = true;
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.split_once(".pkg.tar").filter(|(_, rest)| !rest.ends_with(".sig")).map(|(s, _)| s) else { continue };
            let n = e.metadata().map(|m| m.len()).unwrap_or(0);
            c.files += 1;
            c.bytes += n;
            // name-version-release-arch
            let parts: Vec<&str> = stem.rsplitn(4, '-').collect();
            let slot = match parts.as_slice() {
                [_arch, rel, ver, name] => match l.get(name) {
                    Some(p) if p.version == format!("{ver}-{rel}") => &mut c.current,
                    Some(_) => &mut c.old,
                    None => &mut c.gone,
                },
                _ => &mut c.old,
            };
            slot.0 += 1;
            slot.1 += n;
        }
    }
    any.then_some(c)
}

// --------------------------------------------------------------------------------- the log ---

/// pacman's log, as transactions.
struct Log {
    txs: Vec<Tx>,
}

/// One transaction: when, the command that ran it, what it changed.
struct Tx {
    at: i64,
    cmd: String,
    events: Vec<Event>,
}

#[derive(Debug, Clone)]
struct Event {
    at: i64,
    what: String,
    name: String,
    versions: String,
}

impl Tx {
    /// "upgraded 12, installed 2".
    fn said(&self) -> String {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for e in &self.events {
            match counts.iter_mut().find(|(w, _)| *w == e.what) {
                Some(c) => c.1 += 1,
                None => counts.push((&e.what, 1)),
            }
        }
        if self.events.len() <= 3 {
            return self.events.iter().map(|e| format!("{} {} {}", e.what, e.name, e.versions)).collect::<Vec<_>>().join(", ");
        }
        counts.iter().map(|(w, n)| format!("{w} {n}")).collect::<Vec<_>>().join(", ")
    }
}

/// A log line's time ("[2026-12-13T20:35:27-0500]", or the old "[2019-01-01 12:00]").
fn log_time(s: &str) -> Option<i64> {
    if let Ok(t) = jiff::fmt::strtime::parse("%Y-%m-%dT%H:%M:%S%z", s).and_then(|t| t.to_timestamp()) {
        return Some(t.as_second());
    }
    let dt = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", s).ok()?;
    dt.to_zoned(jiff::tz::TimeZone::system()).ok().map(|z| z.timestamp().as_second())
}

impl Log {
    fn read(path: &Path) -> Option<Log> {
        let text = std::fs::read(path).ok()?;
        let text = String::from_utf8_lossy(&text);
        let mut txs: Vec<Tx> = Vec::new();
        let mut cmd = String::new();
        let mut open = false;
        for line in text.lines() {
            let Some(rest) = line.strip_prefix('[') else { continue };
            let Some((ts, rest)) = rest.split_once("] ") else { continue };
            let Some(at) = log_time(ts) else { continue };
            if let Some(c) = rest.strip_prefix("[PACMAN] Running '") {
                cmd = c.trim_end_matches('\'').to_string();
                continue;
            }
            let Some(msg) = rest.strip_prefix("[ALPM] ") else { continue };
            if msg == "transaction started" {
                txs.push(Tx { at, cmd: std::mem::take(&mut cmd), events: Vec::new() });
                open = true;
                continue;
            }
            if msg.starts_with("transaction ") {
                open = false;
                continue;
            }
            let Some((what, rest)) = msg.split_once(' ') else { continue };
            if !matches!(what, "installed" | "upgraded" | "downgraded" | "reinstalled" | "removed") {
                continue;
            }
            let Some((name, versions)) = rest.split_once(' ') else { continue };
            if !open {
                txs.push(Tx { at, cmd: std::mem::take(&mut cmd), events: Vec::new() });
                open = true;
            }
            if let Some(t) = txs.last_mut() {
                t.events.push(Event { at, what: what.to_string(), name: name.to_string(), versions: versions.trim_matches(|c| c == '(' || c == ')').to_string() });
            }
        }
        Some(Log { txs })
    }
}

/// Whether a command upgraded everything (pacman -Syu, or a helper's -Syu).
fn upgrade_all(cmd: &str) -> bool {
    cmd.split_whitespace().any(|w| w == "--sysupgrade" || (w.starts_with("-S") && !w.starts_with("--") && w.contains('u')))
}

/// A command without the long paths of its packages' files.
fn short_cmd(cmd: &str) -> String {
    let words: Vec<String> = cmd.split_whitespace().map(|w| if w.contains('/') && w.contains(".pkg.tar") { w.rsplit('/').next().unwrap_or(w).to_string() } else { w.to_string() }).collect();
    let s = words.join(" ");
    if s.chars().count() > 90 { format!("{}…", s.chars().take(89).collect::<String>()) } else { s }
}

/// "7d", "12h", "2026-12-01": since when.
fn since(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let unit = |u: char| match u {
        'h' => Some(3600),
        'd' => Some(86_400),
        'w' => Some(7 * 86_400),
        _ => None,
    };
    if let Some(u) = s.chars().last().and_then(unit)
        && let Ok(n) = s[..s.len() - 1].trim().parse::<i64>()
    {
        return Some(now() - n * u);
    }
    let d = jiff::civil::Date::strptime("%Y-%m-%d", s).ok()?;
    d.to_zoned(jiff::tz::TimeZone::system()).ok().map(|z| z.timestamp().as_second())
}

fn history(paths: &Paths, names: &[String], since_s: &str, limit: Option<usize>) -> Result<(String, Value), String> {
    let log = Log::read(&paths.log).ok_or_else(|| format!("Couldn't read pacman's log ({}).", paths.log.display()))?;
    let from = since(since_s);
    if !since_s.is_empty() && from.is_none() {
        return Err(format!("\u{201c}{since_s}\u{201d} isn't a date (2026-12-01) or a time ago (7d, 12h)."));
    }
    let txs: Vec<&Tx> = log.txs.iter().filter(|t| !t.events.is_empty() && from.is_none_or(|f| t.at >= f)).collect();
    let mut text = Vec::new();
    if !names.is_empty() {
        // These packages' changes, newest first.
        let want: HashSet<&str> = names.iter().map(String::as_str).collect();
        let events: Vec<(&Event, &Tx)> = txs.iter().rev().flat_map(|t| t.events.iter().filter(|e| want.contains(e.name.as_str())).map(move |e| (e, *t))).collect();
        let n = limit.unwrap_or(LIMIT);
        for (e, t) in events.iter().take(n) {
            text.push(format!("{}: {} {} {} ({})", date(e.at), e.what, e.name, e.versions, short_cmd(&t.cmd)));
        }
        if events.is_empty() {
            text.push(format!("pacman's log has nothing for {}{}.", names.join(", "), if from.is_some() { " in that time" } else { "" }));
        }
        let rows: Vec<Value> = events.iter().take(MOST).map(|(e, t)| json!([date(e.at), e.name, e.what, e.versions, format!("`{}`", short_cmd(&t.cmd))])).collect();
        let summary = format!("{} in pacman's log{}.", count(events.len(), "change", "changes"), from.map_or(String::new(), |f| format!(" since {}", date(f))));
        let report = json!({"title": format!("History of {}", names.join(", ")), "summary": summary, "sections": [{"title": "Changes", "columns": ["When", "Package", "What", "Versions", "Ran"], "rows": rows}]});
        return Ok((text.join("\n"), report));
    }
    // Transactions, newest first: each a bar of what it changed.
    let n = limit.unwrap_or(TRANSACTIONS).min(60);
    let shown: Vec<&Tx> = txs.iter().rev().take(n).copied().collect();
    let mut sections = Vec::new();
    for t in &shown {
        text.push(format!("{} ({}): {}", date(t.at), short_cmd(&t.cmd), some(&t.events.iter().map(|e| format!("{} {} {}", e.what, e.name, e.versions)).collect::<Vec<_>>(), 15)));
        sections.push(json!({
            "title": format!("{} · {}", date(t.at), short_cmd(&t.cmd)),
            "columns": ["Package", "What", "Versions"],
            "rows": t.events.iter().map(|e| json!([e.name, e.what, e.versions])).collect::<Vec<_>>()
        }));
    }
    if shown.is_empty() {
        text.push("No changes in that time.".into());
    }
    let summary =
        format!("The last {} of {} in pacman's log{}.", count(shown.len(), "transaction", "transactions"), thousands(txs.len()), from.map_or(String::new(), |f| format!(" since {}", date(f))));
    Ok((text.join("\n"), json!({"title": "pacman's history", "summary": summary, "sections": sections})))
}

// --------------------------------------------------------------------------------- package ---

/// A repository's package, as `pacman -Si` says (its fields read as the database's).
fn repo_info(name: &str) -> Option<(String, Pkg)> {
    let o = cmd("pacman", &["-Si", name], None, None, 20).ok()?;
    let mut repo = String::new();
    let mut p = Pkg { explicit: false, ..Pkg::default() };
    let mut key = String::new();
    for line in o.lines() {
        if line.trim().is_empty() {
            if !p.name.is_empty() {
                break;
            }
            continue;
        }
        let (k, v) = match line.split_once(" : ") {
            Some((k, v)) if !k.starts_with(' ') => (k.trim().to_string(), v.trim()),
            _ => (key.clone(), line.trim()),
        };
        key = k.clone();
        let list = |v: &str| -> Vec<String> { if v == "None" { Vec::new() } else { v.split_whitespace().map(String::from).collect() } };
        match k.as_str() {
            "Repository" => repo = v.to_string(),
            "Name" => p.name = v.to_string(),
            "Version" => p.version = v.to_string(),
            "Description" => p.desc = v.to_string(),
            "URL" => p.url = v.to_string(),
            "Licenses" => p.licenses.extend(list(v)),
            "Groups" => p.groups.extend(list(v)),
            "Provides" => p.provides.extend(list(v)),
            "Depends On" => p.depends.extend(list(v)),
            "Optional Deps" if v != "None" => p.optdepends.push(v.to_string()),
            "Conflicts With" => p.conflicts.extend(list(v)),
            "Replaces" => p.replaces.extend(list(v)),
            "Installed Size" => p.size = parse_size(v),
            "Packager" => p.packager = v.to_string(),
            _ => {}
        }
    }
    (!p.name.is_empty()).then_some((repo, p))
}

/// "12.34 MiB" in bytes.
fn parse_size(v: &str) -> u64 {
    let mut w = v.split_whitespace();
    let n: f64 = w.next().and_then(|n| n.parse().ok()).unwrap_or(0.0);
    let k = match w.next().unwrap_or("B") {
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    (n * k) as u64
}

fn package(paths: &Paths, names: &[String], sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let _ = sandbox;
    let l = Local::load(&paths.db)?;
    let repos = repos();
    if names.len() == 1 {
        return one_package(paths, &l, &repos, &names[0]);
    }
    // Several: a bar each, its facts inside.
    let mut text = Vec::new();
    let mut sections = Vec::new();
    for n in names {
        match (l.by.get(n.as_str()).copied(), repos.get(n.as_str())) {
            (Some(i), repo) => {
                let p = &l.pkgs[i];
                let newer = repo.filter(|(_, v)| v != &p.version && vercmp(v, &p.version) > 0).map(|(_, v)| v.clone());
                text.push(format!(
                    "{} {} installed {} ({}), {}; {}{}; required by {}.",
                    p.name,
                    p.version,
                    why(&l, i),
                    date(p.installed),
                    size(p.size),
                    repo.map_or("not from the repositories".to_string(), |(r, _)| format!("from {r}")),
                    newer.as_ref().map_or(String::new(), |v| format!(", update {v} waiting")),
                    if l.needs[i].is_empty() { "nothing".to_string() } else { some(&l.needs[i].iter().map(|&j| l.pkgs[j].name.clone()).collect::<Vec<_>>(), 8) }
                ));
                sections.push(json!({"title": format!("{} {}", p.name, p.version), "columns": ["", ""], "rows": facts(&l, i, repo, newer.as_deref())}));
            }
            (None, Some((repo, ver))) => {
                text.push(format!("{n} {ver}: not installed; in {repo}."));
                sections.push(json!({"title": format!("{n} {ver}"), "columns": ["", ""], "rows": [["Installed", {"text": "no", "status": "skipped"}], ["Repository", repo]]}));
            }
            (None, None) => {
                text.push(format!("{n}: not installed, and in no repository here."));
                sections.push(json!({"title": n, "columns": ["", ""], "rows": [["Installed", {"text": "no, and in no repository here", "status": "failed"}]]}));
            }
        }
    }
    let summary = format!("{} looked up.", count(names.len(), "package", "packages"));
    Ok((text.join("\n"), json!({"title": names.join(", "), "summary": summary, "sections": sections})))
}

/// An installed package's facts, as rows.
fn facts(l: &Local, i: usize, repo: Option<&(String, String)>, newer: Option<&str>) -> Vec<Value> {
    let p = &l.pkgs[i];
    let mut rows = vec![json!([
        "Version",
        match newer {
            Some(v) => json!({"text": format!("{} (update {v} waiting)", p.version), "status": "warning"}),
            None => json!(p.version),
        }
    ])];
    rows.push(json!(["Repository", repo.map_or("not from the repositories (AUR, or built here)".to_string(), |(r, _)| r.clone())]));
    if !p.desc.is_empty() {
        rows.push(json!(["About", p.desc]));
    }
    let roots = l.roots(i);
    rows.push(json!([
        "Installed",
        format!(
            "{} {}{}",
            date(p.installed),
            why(l, i),
            if p.explicit || roots.is_empty() { String::new() } else { format!(", for {}", some(&roots.iter().map(|&j| l.pkgs[j].name.clone()).collect::<Vec<_>>(), 6)) }
        )
    ]));
    if l.orphan(i) {
        rows.push(json!(["Orphan", {"text": "a dependency nothing needs now", "status": "warning"}]));
    }
    rows.push(json!(["Size", size(p.size)]));
    rows.push(json!(["Built", format!("{}{}", date(p.build), if p.packager.is_empty() || p.packager == "Unknown Packager" { String::new() } else { format!(" by {}", p.packager) })]));
    if !p.url.is_empty() {
        rows.push(json!(["Home", p.url]));
    }
    if !p.licenses.is_empty() {
        rows.push(json!(["Licences", p.licenses.join(", ")]));
    }
    for (k, v) in [("Groups", &p.groups), ("Provides", &p.provides), ("Conflicts", &p.conflicts), ("Replaces", &p.replaces)] {
        if !v.is_empty() {
            rows.push(json!([k, v.join(", ")]));
        }
    }
    rows
}

fn one_package(paths: &Paths, l: &Local, repos: &HashMap<String, (String, String)>, name: &str) -> Result<(String, Value), String> {
    let Some(&i) = l.by.get(name) else {
        // Not installed: as the repositories have it.
        let Some((repo, p)) = repo_info(name) else {
            let found = cmd("pacman", &["-Ssq", &format!("^{}", regex_quote(name))], None, None, 20).unwrap_or_default();
            let near: Vec<String> = found.lines().take(8).map(String::from).collect();
            return Err(format!("{name} isn't installed, and no repository here has it.{}", if near.is_empty() { String::new() } else { format!(" Near it: {}.", near.join(", ")) }));
        };
        let mut text = vec![format!("{} {}: not installed; in {repo}. {}. Installs {}.", p.name, p.version, p.desc, size(p.size))];
        let deps: Vec<Value> = p.depends.iter().map(|d| dep_row(l, repos, d)).collect();
        let missing: Vec<String> = p.depends.iter().filter(|d| l.met(d).is_none()).cloned().collect();
        text.push(format!("Depends on: {}. {}", p.depends.join(", "), if missing.is_empty() { "All installed.".to_string() } else { format!("Not installed yet: {}.", missing.join(", ")) }));
        let mut sections = vec![json!({"title": "About", "columns": ["", ""], "open": true, "rows": [
            ["Version", p.version], ["Repository", repo], ["About", p.desc], ["Installed", {"text": "no", "status": "skipped"}],
            ["Size", size(p.size)], ["Home", p.url], ["Licences", p.licenses.join(", ")]
        ]})];
        if !deps.is_empty() {
            sections.push(json!({"title": "Depends on", "columns": ["Package", "Here"], "rows": deps}));
        }
        if !p.optdepends.is_empty() {
            sections.push(json!({"title": "Optional", "columns": ["Package", "Here", "For"], "rows": p.optdepends.iter().map(|o| opt_row(l, o)).collect::<Vec<_>>()}));
        }
        let summary = format!("{} {} isn't installed; {repo} has it.", p.name, p.version);
        return Ok((text.join("\n"), json!({"title": p.name, "summary": summary, "sections": sections})));
    };
    let p = &l.pkgs[i];
    let repo = repos.get(name);
    let newer = repo.filter(|(_, v)| v != &p.version && vercmp(v, &p.version) > 0).map(|(_, v)| v.clone());
    let mut text = Vec::new();
    let roots = l.roots(i);
    text.push(format!(
        "{} {}: {}. Installed {} {}{}; {}; {}{}.",
        p.name,
        p.version,
        p.desc,
        date(p.installed),
        why(l, i),
        if p.explicit || roots.is_empty() { String::new() } else { format!(" (for {})", some(&roots.iter().map(|&j| l.pkgs[j].name.clone()).collect::<Vec<_>>(), 10)) },
        size(p.size),
        repo.map_or("not from the repositories".to_string(), |(r, _)| format!("from {r}")),
        newer.as_ref().map_or(String::new(), |v| format!("; update {v} waiting"))
    ));
    let mut sections = vec![json!({"title": "About", "columns": ["", ""], "open": true, "rows": facts(l, i, repo, newer.as_deref())})];
    // What it depends on, and whether each is here.
    if !p.depends.is_empty() {
        let missing: Vec<&String> = p.depends.iter().filter(|d| l.met(d).is_none()).collect();
        text.push(format!(
            "Depends on: {}.{}",
            p.depends.join(", "),
            if missing.is_empty() { String::new() } else { format!(" Missing: {}.", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
        ));
        sections.push(json!({"title": "Depends on", "columns": ["Package", "Here"], "rows": p.depends.iter().map(|d| dep_row(l, repos, d)).collect::<Vec<_>>()}));
    }
    let req: Vec<String> = l.needs[i].iter().map(|&j| l.pkgs[j].name.clone()).collect();
    text.push(format!("Required by: {}.", if req.is_empty() { "nothing".to_string() } else { some(&req, 30) }));
    if !req.is_empty() {
        sections.push(json!({"title": "Required by", "columns": ["Package", "Installed"], "rows": l.needs[i].iter().map(|&j| json!([l.pkgs[j].name, why(l, j)])).collect::<Vec<_>>()}));
    }
    let opt_for: Vec<String> = l.wants[i].iter().map(|&j| l.pkgs[j].name.clone()).collect();
    if !opt_for.is_empty() {
        text.push(format!("Optional for: {}.", some(&opt_for, 20)));
        sections.push(json!({"title": "Optional for", "bullets": opt_for}));
    }
    if !p.optdepends.is_empty() {
        let rows: Vec<Value> = p.optdepends.iter().map(|o| opt_row(l, o)).collect();
        text.push(format!("Optional: {}.", p.optdepends.iter().map(|o| format!("{}{}", o, if l.met(o).is_some() { " [installed]" } else { "" })).collect::<Vec<_>>().join("; ")));
        sections.push(json!({"title": "Optional", "columns": ["Package", "Here", "For"], "rows": rows}));
    }
    // Its files, and the libraries its programs and libraries link.
    let files = l.files(i);
    let mut wanted: HashSet<String> = HashSet::new();
    let mut looked = 0;
    for f in files.iter().filter(|f| may_link(f)) {
        if looked >= 400 {
            break;
        }
        if let Some(libs) = needs_of(Path::new(f)) {
            looked += 1;
            wanted.extend(libs);
        }
    }
    if !wanted.is_empty() {
        let owners = l.lib_owners();
        let links = linking(l, &owners, &wanted, &Linker { name: &p.name, depends: &p.depends, optdepends: &p.optdepends, files: &files });
        let odd: Vec<String> =
            links.iter().filter(|(_, _, k)| matches!(k, Link::Missing | Link::Unknown)).map(|(lib, pk, _)| if pk.is_empty() { lib.clone() } else { format!("{lib} ({pk})") }).collect();
        text.push(format!(
            "Links {} from {} of its files{}.",
            count(links.len(), "library", "libraries"),
            looked,
            if odd.is_empty() { "; every one is in its depends, or theirs".to_string() } else { format!("; not in its depends: {}", odd.join(", ")) }
        ));
        sections.push(json!({"title": "Linked libraries", "columns": ["Library", "Package", "Depends"], "rows": links.iter().map(|(lib, pk, k)| json!([lib, pk, k.cell()])).collect::<Vec<_>>()}));
    }
    text.push(format!("Files: {} (in {}).", thousands(files.len()), p.dir.display()));
    if !files.is_empty() {
        sections.push(json!({"title": "Files", "bullets": files.iter().take(MOST).map(|f| format!("`{f}`")).collect::<Vec<_>>()}));
    }
    if let Some(log) = Log::read(&paths.log) {
        let events: Vec<&Event> = log.txs.iter().rev().flat_map(|t| t.events.iter().filter(|e| e.name == p.name)).collect();
        if !events.is_empty() {
            text.push(format!("History: {}.", some(&events.iter().map(|e| format!("{} {} {}", date(e.at), e.what, e.versions)).collect::<Vec<_>>(), 6)));
            sections.push(glimpse(
                json!({"title": "History", "columns": ["When", "What", "Versions"], "rows": events.iter().take(MOST).map(|e| json!([date(e.at), e.what, e.versions])).collect::<Vec<_>>()}),
                events.iter().take(4).map(|e| format!("{}: {} {}", date(e.at), e.what, e.versions)).collect::<Vec<_>>().join("  ·  "),
            ));
        }
    }
    let summary = format!("{} {}, installed {} {}.", p.name, p.version, date(p.installed), why(l, i));
    Ok((text.join("\n"), json!({"title": p.name, "status": newer.as_ref().map(|_| "warning"), "summary": summary, "sections": sections})))
}

/// A dependency, and whether it's here: (name, what has it).
fn dep_row(l: &Local, repos: &HashMap<String, (String, String)>, d: &str) -> Value {
    match l.met(d) {
        Some(p) if p.name == dep_name(d) => json!([d, {"text": p.version, "status": "done"}]),
        Some(p) => json!([d, {"text": format!("{} {}", p.name, p.version), "status": "done"}]),
        None => match repos.get(dep_name(d)) {
            Some((r, v)) => json!([d, {"text": format!("not installed ({r} has {v})"), "status": "failed"}]),
            None => json!([d, {"text": "not installed, and in no repository here", "status": "failed"}]),
        },
    }
}

fn opt_row(l: &Local, o: &str) -> Value {
    let (name, why) = o.split_once(':').map_or((o, ""), |(a, b)| (a, b.trim()));
    let here = match l.met(name) {
        Some(p) => json!({"text": p.version, "status": "done"}),
        None => json!({"text": "no", "status": "skipped"}),
    };
    json!([name.trim(), here, why])
}

/// `s` with a regular expression's own characters escaped.
fn regex_quote(s: &str) -> String {
    s.chars().flat_map(|c| if "\\^$.|?*+()[]{}".contains(c) { vec!['\\', c] } else { vec![c] }).collect()
}

// ---------------------------------------------------------------------------- search, list ---

fn search(paths: &Paths, query: &str, limit: usize) -> Result<(String, Value), String> {
    if query.is_empty() {
        return Err("Give the words to search for.".into());
    }
    let l = Local::load(&paths.db)?;
    let words: Vec<&str> = query.split_whitespace().collect();
    let (out, err, _) = cmd_full("pacman", &[&["-Ss"], words.as_slice()].concat(), None, None, 30)?;
    if out.trim().is_empty() && err.contains("invalid regular expression") {
        return Err(format!("\u{201c}{query}\u{201d} isn't a regular expression pacman takes."));
    }
    // repo/name version [installed]\n    description
    let mut found: Vec<(String, String, String, String)> = Vec::new();
    let mut lines = out.lines().peekable();
    while let Some(head) = lines.next() {
        if head.starts_with(' ') {
            continue;
        }
        let mut w = head.split_whitespace();
        let (Some(rn), Some(ver)) = (w.next(), w.next()) else { continue };
        let Some((repo, name)) = rn.split_once('/') else { continue };
        let desc = lines.next_if(|l| l.starts_with(' ')).map(|l| l.trim().to_string()).unwrap_or_default();
        found.push((name.to_string(), ver.to_string(), repo.to_string(), desc));
    }
    // And what's installed from nowhere else (the AUR, built here).
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let known: HashSet<String> = found.iter().map(|f| f.0.clone()).collect();
    let repo_names = repos();
    for p in &l.pkgs {
        let hay = format!("{} {}", p.name, p.desc).to_lowercase();
        if !known.contains(&p.name) && !repo_names.contains_key(&p.name) && lower.iter().all(|w| hay.contains(w.as_str())) {
            found.push((p.name.clone(), p.version.clone(), "(not from a repository)".into(), p.desc.clone()));
        }
    }
    // Names that match first, then installed ones.
    let q = lower.join(" ");
    found.sort_by_key(|f| (!f.0.to_lowercase().contains(&q), !l.by.contains_key(&f.0), f.0.clone()));
    let mut text = vec![format!("{} for \u{201c}{query}\u{201d}:", count(found.len(), "match", "matches"))];
    for f in found.iter().take(limit) {
        let here = l.get(&f.0).map_or(String::new(), |p| if p.version == f.1 { " [installed]".into() } else { format!(" [installed {}]", p.version) });
        text.push(format!("{}/{} {}{here}: {}", f.2, f.0, f.1, f.3));
    }
    if found.len() > limit {
        text.push(format!("…and {} more.", found.len() - limit));
    }
    let rows: Vec<Value> = found
        .iter()
        .take(MOST)
        .map(|f| {
            let here = match l.get(&f.0) {
                Some(p) => json!({"text": if p.version == f.1 { "installed".to_string() } else { format!("{} installed", p.version) }, "status": "done"}),
                None => json!(""),
            };
            json!([f.0, f.1, f.2, here, f.3])
        })
        .collect();
    let installed = found.iter().filter(|f| l.by.contains_key(&f.0)).count();
    let summary = format!("{} for \u{201c}{query}\u{201d}, {} installed.", count(found.len(), "match", "matches"), thousands(installed));
    Ok((text.join("\n"), json!({"title": query, "summary": summary, "sections": [{"title": "Matches", "columns": ["Package", "Version", "Repository", "Here", "About"], "rows": rows}]})))
}

/// What a list is to hold.
struct Ask<'a> {
    filter: &'a str,
    /// Words its names or descriptions have.
    query: &'a str,
    /// Installed or upgraded since.
    since: &'a str,
    sort: &'a str,
    fresh: bool,
}

fn list(paths: &Paths, ask: &Ask, limit: usize) -> Result<(String, Value), String> {
    let (filter, sort, fresh) = (ask.filter, ask.sort, ask.fresh);
    let l = Local::load(&paths.db)?;
    let f = filter.to_lowercase();
    let from = since(ask.since);
    if !ask.since.is_empty() && from.is_none() {
        return Err(format!("\u{201c}{}\u{201d} isn't a date (2026-12-01) or a time ago (7d, 12h).", ask.since));
    }
    let words: Vec<String> = ask.query.split_whitespace().map(str::to_lowercase).collect();
    let mut text = Vec::new();
    if f == "upgradable" || f == "updates" {
        let ups = updates(fresh)?;
        let when = if fresh {
            "checked against the mirrors now".to_string()
        } else {
            paths.synced().map_or("as of the last sync".into(), |t| format!("as of the last sync, {}", crate::gitview::ago(t, now())))
        };
        text.push(format!("{} waiting ({when}).", count(ups.len(), "update", "updates")));
        for (n, a, b) in ups.iter().take(limit) {
            text.push(format!("{n} {a} -> {b}"));
        }
        let summary = format!("{} waiting, {when}.", count(ups.len(), "update", "updates"));
        let rows: Vec<Value> = ups.iter().map(|(n, a, b)| json!([n, a, b, l.get(n).map_or(String::new(), |p| size(p.size))])).collect();
        return Ok((text.join("\n"), json!({"title": "Updates", "summary": summary, "sections": [{"title": "Updates", "columns": ["Package", "Installed", "New", "Size"], "rows": rows}]})));
    }
    let repos = if f == "foreign" || f.is_empty() || !matches!(f.as_str(), "explicit" | "dependencies" | "deps" | "orphans") { repos() } else { HashMap::new() };
    let groups: HashSet<&str> = l.pkgs.iter().flat_map(|p| p.groups.iter().map(String::as_str)).collect();
    let keep = |i: usize| -> bool {
        let p = &l.pkgs[i];
        match f.as_str() {
            "" | "all" => true,
            "explicit" => p.explicit,
            "dependencies" | "deps" => !p.explicit,
            "foreign" => !repos.contains_key(&p.name),
            "orphans" => l.orphan(i),
            g if groups.contains(g) => p.groups.iter().any(|x| x == g),
            r => repos.get(&p.name).is_some_and(|(repo, _)| repo == r),
        }
    };
    let known = matches!(f.as_str(), "" | "all" | "explicit" | "dependencies" | "deps" | "foreign" | "orphans") || groups.contains(f.as_str()) || repos.values().any(|(r, _)| *r == f);
    if !known {
        return Err(format!("\u{201c}{filter}\u{201d} isn't a filter: explicit, dependencies, foreign, orphans, upgradable, or a repository's or group's name."));
    }
    let has = |i: usize| {
        let hay = format!("{} {}", l.pkgs[i].name, l.pkgs[i].desc).to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    };
    let mut picked: Vec<usize> = (0..l.pkgs.len()).filter(|&i| keep(i) && has(i) && from.is_none_or(|t| l.pkgs[i].installed >= t)).collect();
    match sort {
        "size" => picked.sort_by(|&a, &b| l.pkgs[b].size.cmp(&l.pkgs[a].size)),
        "installed" => picked.sort_by(|&a, &b| l.pkgs[b].installed.cmp(&l.pkgs[a].installed)),
        _ => {}
    }
    let total: u64 = picked.iter().map(|&i| l.pkgs[i].size).sum();
    let mut what = if f.is_empty() { "installed".to_string() } else { f.clone() };
    if !ask.query.is_empty() {
        what += &format!(", with \u{201c}{}\u{201d}", ask.query);
    }
    if let Some(t) = from {
        what += &format!(", installed or upgraded since {}", date(t));
    }
    text.push(format!("{} ({what}), {} in all:", count(picked.len(), "package", "packages"), size(total)));
    for &i in picked.iter().take(limit) {
        let p = &l.pkgs[i];
        text.push(format!("{} {} {} {}", p.name, p.version, size(p.size), date(p.installed)));
    }
    if picked.len() > limit {
        text.push(format!("…and {} more.", picked.len() - limit));
    }
    let rows: Vec<Value> = picked.iter().take(MOST).map(|&i| json!([l.pkgs[i].name, l.pkgs[i].version, size(l.pkgs[i].size), date(l.pkgs[i].installed), why(&l, i)])).collect();
    let summary = format!("{} ({what}), {} in all.", count(picked.len(), "package", "packages"), size(total));
    Ok((text.join("\n"), json!({"title": what, "summary": summary, "sections": [{"title": "Packages", "columns": ["Package", "Version", "Size", "Installed", "Why"], "rows": rows}]})))
}

// -------------------------------------------------------------------------------------- owns ---

fn owns(paths: &Paths, names: &[String], cwd: &Path, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let mut text = Vec::new();
    let mut rows = Vec::new();
    let files_db = paths.has_files();
    for n in names {
        // A command: where it is on the PATH.
        let path = if n.contains('/') || n.starts_with('~') { Some(absolute(n, cwd)) } else { crate::sandbox::which(n) };
        let owner = path.as_ref().and_then(|p| {
            let o = cmd("pacman", &["-Qo", &p.to_string_lossy()], sandbox, None, 20).ok()?;
            let rest = o.lines().next()?.split_once(" is owned by ")?.1.to_string();
            let mut w = rest.split_whitespace();
            Some((w.next()?.to_string(), w.next().unwrap_or("").to_string()))
        });
        match (&path, owner) {
            (Some(p), Some((pkg, ver))) => {
                text.push(format!("{} is {pkg}'s ({ver}).", p.display()));
                rows.push(json!([n, format!("`{}`", p.display()), pkg, {"text": ver, "status": "done"}]));
            }
            _ => {
                // Not installed (or no one's): who'd have it, by the repositories' file lists.
                let target = path.as_ref().map_or(format!("usr/bin/{n}"), |p| p.to_string_lossy().trim_start_matches('/').to_string());
                let would = if files_db {
                    cmd("pacman", &["-F", &target], None, None, 30)
                        .ok()
                        .map(|o| o.lines().filter(|l| !l.starts_with(' ')).map(|l| l.split_whitespace().take(2).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let said = match (&path, would.is_empty()) {
                    (Some(p), true) if p.exists() => format!("{} is no package's.", p.display()),
                    (_, false) => format!("{n} isn't here; {} would bring it.", would.join(", ")),
                    (_, true) if !files_db => format!("{n} isn't here, and pacman's lists of the repositories' files aren't downloaded (sudo pacman -Fy), so who'd have it can't be told."),
                    _ => format!("{n} isn't here, and no repository's package has it."),
                };
                let cell = if would.is_empty() {
                    json!({"text": if path.as_ref().is_some_and(|p| p.exists()) { "no package's" } else { "not here" }, "status": "warning"})
                } else {
                    json!({"text": format!("not installed: {}", would.join(", ")), "status": "skipped"})
                };
                text.push(said);
                rows.push(json!([n, path.map_or(String::new(), |p| format!("`{}`", p.display())), "", cell]));
            }
        }
    }
    let report = json!({"title": names.join(", "), "sections": [{"title": "Owners", "columns": ["Asked", "Path", "Package", "Version"], "rows": rows}]});
    Ok((text.join("\n"), report))
}

// ------------------------------------------------------------------------------------- check ---

fn check(paths: &Paths, path: &Path, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let target = if path.is_dir() || sandbox.is_some() && !path.to_string_lossy().contains(".pkg.tar") && !path.ends_with("PKGBUILD") {
        // A folder: its PKGBUILD, else its newest built package.
        let listing = match sandbox {
            Some(_) => cmd("ls", &["-1t", &path.to_string_lossy()], sandbox, None, 10)?,
            None => {
                let mut v: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(path)
                    .map_err(|e| format!("Couldn't read {}: {e}.", path.display()))?
                    .flatten()
                    .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.file_name().to_string_lossy().into_owned()))
                    .collect();
                v.sort_by_key(|e| std::cmp::Reverse(e.0));
                v.into_iter().map(|(_, n)| n).collect::<Vec<_>>().join("\n")
            }
        };
        let names: Vec<&str> = listing.lines().collect();
        if names.contains(&"PKGBUILD") {
            path.join("PKGBUILD")
        } else if let Some(p) = names.iter().find(|n| n.contains(".pkg.tar") && !n.ends_with(".sig")) {
            path.join(p)
        } else {
            return Err(format!("{} has no PKGBUILD or built package in it.", path.display()));
        }
    } else {
        path.to_path_buf()
    };
    let l = Local::load(&paths.db)?;
    if target.file_name().is_some_and(|n| n == "PKGBUILD") { pkgbuild(&l, &target, sandbox) } else { built(&l, &target, sandbox) }
}

/// A built package: what it says it is, its dependencies here, its linked libraries against
/// its depends, and against the installed version.
fn built(l: &Local, path: &Path, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    // Read it as the tab may (inside its sandbox), into a copy of our own to look into.
    let tmp = std::env::temp_dir().join(format!("crud-pkg-{}-{}", std::process::id(), now()));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("Couldn't make a folder to look into it: {e}."))?;
    let _gone = Gone(tmp.clone());
    let file = match sandbox {
        None => path.to_path_buf(),
        Some(_) => {
            let (out, err, ok) = cmd_bytes("cat", &[&path.to_string_lossy()], sandbox)?;
            if !ok {
                return Err(format!("Couldn't read {}: {}", path.display(), err.trim()));
            }
            let f = tmp.join("pkg");
            std::fs::write(&f, out).map_err(|e| format!("Couldn't copy it: {e}."))?;
            f
        }
    };
    let f = file.to_string_lossy().into_owned();
    let info = cmd("bsdtar", &["-xOf", &f, ".PKGINFO"], None, None, 60).map_err(|e| format!("{} isn't a package pacman would install: {e}", path.display()))?;
    let mut kv: Vec<(String, String)> = Vec::new();
    for line in info.lines() {
        if let Some((k, v)) = line.split_once(" = ") {
            kv.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let get = |k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let all = |k: &str| kv.iter().filter(|(a, _)| a == k).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let (name, ver) = (get("pkgname"), get("pkgver"));
    if name.is_empty() {
        return Err(format!("{} has no .PKGINFO: it isn't a package pacman would install.", path.display()));
    }
    let depends = all("depend");
    let optdepends = all("optdepend");
    let bytes: u64 = get("size").parse().unwrap_or(0);
    let list = cmd("bsdtar", &["-tf", &f], None, None, 60).unwrap_or_default();
    let files: Vec<String> = list.lines().filter(|p| !p.starts_with('.') && !p.ends_with('/')).map(|p| format!("/{p}")).collect();
    // Its programs and libraries, unpacked here to read what they link.
    let into = tmp.join("x");
    let _ = std::fs::create_dir_all(&into);
    let want: Vec<&str> = list.lines().filter(|p| !p.ends_with('/') && may_link(p)).take(400).collect();
    let mut wanted: HashSet<String> = HashSet::new();
    let mut looked = 0;
    if !want.is_empty() {
        let mut args = vec!["-xf", &f, "-C"];
        let into_s = into.to_string_lossy().into_owned();
        args.push(&into_s);
        args.extend(want.iter().copied());
        let _ = cmd_full("bsdtar", &args, None, None, 120);
        for p in &want {
            if let Some(libs) = needs_of(&into.join(p)) {
                looked += 1;
                wanted.extend(libs);
            }
        }
    }
    let mut text = vec![format!("{name} {ver} ({}), {} installed, {} files.", path.display(), size(bytes), thousands(files.len()))];
    let mut sections = Vec::new();
    let mut rows = vec![json!(["Version", ver]), json!(["About", get("pkgdesc")]), json!(["Size", size(bytes)]), json!(["Built", date(get("builddate").parse().unwrap_or(0))])];
    let mut status = None;
    // Against what's installed.
    let installed = l.get(&name);
    if let Some(p) = installed {
        let c = vercmp(&ver, &p.version);
        let said = match c {
            1 => format!("{} installed: this is newer", p.version),
            -1 => format!("{} installed: this is older", p.version),
            _ => format!("{} installed: the same version", p.version),
        };
        rows.push(json!(["Installed", said]));
        text.push(format!("Installed: {}.", said));
        let was: HashSet<&str> = p.depends.iter().map(|d| d.as_str()).collect();
        let now_: HashSet<&str> = depends.iter().map(String::as_str).collect();
        let added: Vec<&str> = now_.difference(&was).copied().collect();
        let dropped: Vec<&str> = was.difference(&now_).copied().collect();
        let old_files: HashSet<String> = l.files(l.by[&name]).into_iter().collect();
        let new_files: HashSet<String> = files.iter().cloned().collect();
        let gained = new_files.difference(&old_files).count();
        let lost = old_files.difference(&new_files).count();
        let mut diff = vec![
            json!(["Depends added", if added.is_empty() { "none".to_string() } else { added.join(", ") }]),
            json!(["Depends dropped", if dropped.is_empty() { "none".to_string() } else { dropped.join(", ") }]),
            json!(["Files", format!("{} new, {} gone", gained, lost)]),
            json!(["Size", format!("{} → {}", size(p.size), size(bytes))]),
        ];
        if c == 0 {
            diff.retain(|r| r[0] != "Size" || p.size != bytes);
        }
        text.push(format!(
            "Against it: depends added {}, dropped {}; files {} new, {} gone; size {} -> {}.",
            if added.is_empty() { "none".into() } else { added.join(", ") },
            if dropped.is_empty() { "none".into() } else { dropped.join(", ") },
            gained,
            lost,
            size(p.size),
            size(bytes)
        ));
        sections.push(json!({"title": "Against the installed one", "columns": ["", ""], "rows": diff}));
    } else {
        rows.push(json!(["Installed", {"text": "no", "status": "skipped"}]));
    }
    sections.insert(0, json!({"title": "About", "columns": ["", ""], "rows": rows, "open": true}));
    let repos = repos();
    let missing: Vec<&String> = depends.iter().filter(|d| l.met(d).is_none()).collect();
    if !depends.is_empty() {
        text.push(format!(
            "Depends: {}.{}",
            depends.join(", "),
            if missing.is_empty() { " All installed.".to_string() } else { format!(" Not installed: {}.", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
        ));
        sections.push(json!({"title": "Depends on", "columns": ["Package", "Here"], "rows": depends.iter().map(|d| dep_row(l, &repos, d)).collect::<Vec<_>>()}));
    }
    if !optdepends.is_empty() {
        sections.push(json!({"title": "Optional", "columns": ["Package", "Here", "For"], "rows": optdepends.iter().map(|o| opt_row(l, o)).collect::<Vec<_>>()}));
    }
    if !wanted.is_empty() {
        let owners = l.lib_owners();
        let links = linking(l, &owners, &wanted, &Linker { name: &name, depends: &depends, optdepends: &optdepends, files: &files });
        let odd: Vec<String> =
            links.iter().filter(|(_, _, k)| matches!(k, Link::Missing | Link::Unknown)).map(|(lib, pk, _)| if pk.is_empty() { lib.clone() } else { format!("{lib} ({pk})") }).collect();
        if !odd.is_empty() {
            status = Some("warning");
        }
        text.push(format!(
            "Links {} from {looked} of its files{}.",
            count(links.len(), "library", "libraries"),
            if odd.is_empty() { "; every one comes from its depends, or theirs".to_string() } else { format!("; not from its depends: {}", odd.join(", ")) }
        ));
        sections.push(json!({"title": "Linked libraries", "columns": ["Library", "Package", "Depends"], "rows": links.iter().map(|(lib, pk, k)| json!([lib, pk, k.cell()])).collect::<Vec<_>>(), "open": !odd.is_empty()}));
    }
    if !missing.is_empty() {
        status = Some("warning");
    }
    sections.push(json!({"title": "Files", "bullets": files.iter().take(MOST).map(|f| format!("`{f}`")).collect::<Vec<_>>()}));
    let summary = format!(
        "{name} {ver}: {}{}.",
        if missing.is_empty() { "its dependencies are all installed".to_string() } else { format!("{} not installed", count(missing.len(), "dependency", "dependencies")) },
        installed.map_or(String::new(), |p| format!("; {} installed", p.version))
    );
    Ok((text.join("\n"), json!({"title": name, "status": status, "summary": summary, "sections": sections})))
}

/// A PKGBUILD, read by makepkg (in a sandbox without the network, read-only, as it runs the
/// PKGBUILD's code): what it builds, its dependencies here, and the installed version.
fn pkgbuild(l: &Local, path: &Path, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    let own: Vec<String> = ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--unshare-pid", "--die-with-parent", "--new-session"].map(String::from).to_vec();
    let sb = sandbox.unwrap_or(&own);
    // (makepkg wants its folders writable: the sandbox's own /tmp.)
    let tmp = [("BUILDDIR", "/tmp"), ("PKGDEST", "/tmp"), ("SRCDEST", "/tmp"), ("SRCPKGDEST", "/tmp"), ("LOGDEST", "/tmp")];
    let (out, err, ok) = cmd_env("makepkg", &["--printsrcinfo"], Some(sb), Some(dir), 60, &tmp)?;
    if !ok || out.trim().is_empty() {
        return Err(format!("makepkg couldn't read {}: {}", path.display(), err.trim().lines().last().unwrap_or("it said nothing")));
    }
    // .SRCINFO: the base's keys, then each package's.
    let mut base: Vec<(String, String)> = Vec::new();
    let mut pkgs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in out.lines() {
        let Some((k, v)) = line.trim().split_once(" = ") else { continue };
        let (k, v) = (k.trim().to_string(), v.trim().to_string());
        if k == "pkgname" {
            pkgs.push((v, Vec::new()));
        } else if let Some(p) = pkgs.last_mut() {
            p.1.push((k, v));
        } else {
            base.push((k, v));
        }
    }
    let get = |k: &str| base.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let all = |k: &str, own: &[(String, String)]| -> Vec<String> {
        let mine: Vec<String> = own.iter().filter(|(a, _)| a == k).map(|(_, v)| v.clone()).collect();
        if mine.is_empty() { base.iter().filter(|(a, _)| a == k).map(|(_, v)| v.clone()).collect() } else { mine }
    };
    let epoch = get("epoch");
    let ver = format!("{}{}-{}", if epoch.is_empty() { String::new() } else { format!("{epoch}:") }, get("pkgver"), get("pkgrel"));
    let names: Vec<String> = pkgs.iter().map(|(n, _)| n.clone()).collect();
    let repos = repos();
    let mut text = vec![format!("{} {ver} builds {} ({}).", get("pkgbase"), names.join(", "), path.display())];
    let mut sections = Vec::new();
    let mut rows = vec![
        json!(["Version", ver]),
        json!(["Builds", names.join(", ")]),
        json!(["About", get("pkgdesc")]),
        json!(["Home", get("url")]),
        json!(["Licences", all("license", &[]).join(", ")]),
        json!(["Arch", all("arch", &[]).join(", ")]),
    ];
    for n in &names {
        if let Some(p) = l.get(n) {
            let said = match vercmp(&ver, &p.version) {
                1 => format!("{n} {} installed: this is newer", p.version),
                -1 => format!("{n} {} installed: this is older", p.version),
                _ => format!("{n} {} installed: the same version", p.version),
            };
            text.push(format!("{said}."));
            rows.push(json!(["Installed", said]));
        }
    }
    sections.push(json!({"title": "About", "columns": ["", ""], "rows": rows, "open": true}));
    let mut missing_all = Vec::new();
    for (key, title) in [("depends", "Depends on"), ("makedepends", "Needs to build"), ("checkdepends", "Needs to test")] {
        let mut deps: Vec<String> = Vec::new();
        for (_, own) in &pkgs {
            for d in all(key, own) {
                if !deps.contains(&d) {
                    deps.push(d);
                }
            }
        }
        if pkgs.is_empty() {
            deps = all(key, &[]);
        }
        if deps.is_empty() {
            continue;
        }
        let missing: Vec<String> = deps.iter().filter(|d| l.met(d).is_none()).cloned().collect();
        let aur: Vec<String> = missing.iter().filter(|d| !repos.contains_key(dep_name(d))).cloned().collect();
        text.push(format!(
            "{title}: {}.{}{}",
            deps.join(", "),
            if missing.is_empty() { " All installed.".to_string() } else { format!(" Not installed: {}.", missing.join(", ")) },
            if aur.is_empty() { String::new() } else { format!(" In no repository here (AUR?): {}.", aur.join(", ")) }
        ));
        missing_all.extend(missing);
        sections.push(json!({"title": title, "columns": ["Package", "Here"], "rows": deps.iter().map(|d| dep_row(l, &repos, d)).collect::<Vec<_>>()}));
    }
    let opts: Vec<String> = pkgs.iter().flat_map(|(_, own)| all("optdepends", own)).collect::<Vec<_>>();
    if !opts.is_empty() {
        sections.push(json!({"title": "Optional", "columns": ["Package", "Here", "For"], "rows": opts.iter().map(|o| opt_row(l, o)).collect::<Vec<_>>()}));
    }
    let sources = all("source", &[]);
    if !sources.is_empty() {
        text.push(format!("Sources: {}.", sources.join(", ")));
        sections.push(json!({"title": "Sources", "bullets": sources.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>()}));
    }
    let summary = format!(
        "{} {ver}: {}.",
        get("pkgbase"),
        if missing_all.is_empty() { "everything it needs is installed".to_string() } else { format!("{} not installed", count(missing_all.len(), "dependency", "dependencies")) }
    );
    let status = (!missing_all.is_empty()).then_some("warning");
    Ok((text.join("\n"), json!({"title": get("pkgbase"), "status": status, "summary": summary, "sections": sections})))
}

/// Raw output of `prog args` in the sandbox (for a file's bytes).
fn cmd_bytes(prog: &str, args: &[&str], sandbox: Option<&[String]>) -> Result<(Vec<u8>, String, bool), String> {
    let mut c = match sandbox {
        Some(sb) => {
            let mut c = Command::new("bwrap");
            c.args(sb).arg("--unshare-net").arg("--").arg(prog).args(args);
            c
        }
        None => {
            let mut c = Command::new(prog);
            c.args(args);
            c
        }
    };
    c.stdin(Stdio::null());
    crate::platform::die_with_parent(&mut c);
    let o = c.output().map_err(|e| format!("Couldn't run {prog}: {e}."))?;
    Ok((o.stdout, String::from_utf8_lossy(&o.stderr).into_owned(), o.status.success()))
}

/// A folder removed when this goes.
struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, explicit: bool, depends: &[&str], provides: &[&str]) -> Pkg {
        Pkg {
            name: name.into(),
            version: "1.0-1".into(),
            explicit,
            depends: depends.iter().map(|s| s.to_string()).collect(),
            provides: provides.iter().map(|s| s.to_string()).collect(),
            ..Pkg::default()
        }
    }

    #[test]
    fn a_database_entry_is_read() {
        let p = parse_desc("%NAME%\nwayland\n\n%VERSION%\n1.26.0-1\n\n%SIZE%\n897135\n\n%REASON%\n1\n\n%DEPENDS%\nglibc\nlibffi\n\n%PROVIDES%\nlibwayland-client.so=0-64\n");
        assert_eq!((p.name.as_str(), p.version.as_str(), p.size, p.explicit), ("wayland", "1.26.0-1", 897_135, false));
        assert_eq!(p.depends, ["glibc", "libffi"]);
        assert_eq!(dep_name("glibc>=2.38"), "glibc");
        assert_eq!(dep_name("libwayland-client.so=0-64"), "libwayland-client.so");
        assert_eq!(dep_name("git: the branch in the header"), "git");
    }

    #[test]
    fn who_needs_whom_and_why_a_package_is_here() {
        let l = Local::index(vec![
            pkg("app", true, &["libui", "sh"], &[]),
            pkg("bash", false, &[], &["sh"]),
            pkg("libui", false, &["libbase>=1"], &[]),
            pkg("libbase", false, &[], &[]),
            pkg("lonely", false, &[], &[]),
        ]);
        let i = |n: &str| l.by[n];
        assert_eq!(l.needs[i("bash")], [i("app")], "through what it provides");
        assert_eq!(l.roots(i("libbase")), [i("app")], "needed by app, through libui");
        assert!(l.orphan(i("lonely")) && !l.orphan(i("libbase")) && !l.orphan(i("app")));
        // Linking: in its depends, through them, or not at all.
        let owners: HashMap<String, Vec<usize>> =
            [("libui.so.1", i("libui")), ("libbase.so.2", i("libbase")), ("liblonely.so", i("lonely"))].into_iter().map(|(a, b)| (a.to_string(), vec![b])).collect();
        let wanted: HashSet<String> = ["libui.so.1", "libbase.so.2", "liblonely.so", "libnowhere.so", "libapp.so.1"].map(String::from).into();
        let links = linking(&l, &owners, &wanted, &Linker { name: "app", depends: &["libui".into()], optdepends: &[], files: &["/usr/lib/app/libapp.so.1".into()] });
        let how = |lib: &str| links.iter().find(|x| x.0 == lib).map(|x| x.2.clone()).unwrap();
        assert_eq!(how("libui.so.1"), Link::Direct);
        assert_eq!(how("libbase.so.2"), Link::Through("libui".into()));
        assert_eq!(how("liblonely.so"), Link::Missing);
        assert_eq!(how("libnowhere.so"), Link::Unknown);
        assert_eq!(how("libapp.so.1"), Link::Own, "its own, in a folder of its own");
        assert_eq!(links[0].2, Link::Missing, "what's wrong first");
    }

    #[test]
    fn the_log_reads_as_transactions() {
        let dir = std::env::temp_dir().join(format!("crud-pkglog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("pacman.log");
        std::fs::write(
            &f,
            "[2026-12-13T19:58:00-0500] [PACMAN] Running 'pacman -Syu'\n[2026-12-13T19:58:00-0500] [ALPM] transaction started\n[2026-12-13T19:58:01-0500] [ALPM] upgraded foo (1.0-1 -> 1.1-1)\n[2026-12-13T19:58:01-0500] [ALPM] installed bar (2.0-1)\n[2026-12-13T19:58:02-0500] [ALPM] transaction completed\n[2026-12-13T20:35:25-0500] [PACMAN] Running 'pacman -U /tmp/x/foo-1.2-1-x86_64.pkg.tar.zst'\n[2026-12-13T20:35:27-0500] [ALPM] transaction started\n[2026-12-13T20:35:27-0500] [ALPM] upgraded foo (1.1-1 -> 1.2-1)\n[2026-12-13T20:35:27-0500] [ALPM] transaction completed\n",
        )
        .unwrap();
        let log = Log::read(&f).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(log.txs.len(), 2);
        assert_eq!((log.txs[0].cmd.as_str(), log.txs[0].events.len()), ("pacman -Syu", 2));
        assert!(upgrade_all(&log.txs[0].cmd) && !upgrade_all(&log.txs[1].cmd));
        assert_eq!(short_cmd(&log.txs[1].cmd), "pacman -U foo-1.2-1-x86_64.pkg.tar.zst");
        assert_eq!(log.txs[0].said(), "upgraded foo 1.0-1 -> 1.1-1, installed bar 2.0-1");
        assert_eq!(log.txs[1].at - log.txs[0].at, 37 * 60 + 27);
        assert!(since("7d").is_some_and(|t| now() - t == 7 * 86_400) && since("2026-12-01").is_some() && since("soon").is_none());
    }

    #[test]
    fn an_elf_files_libraries_are_read() {
        // This very program links some.
        let me = std::env::current_exe().unwrap();
        let libs = needed(&mut std::fs::File::open(me).unwrap()).unwrap();
        assert!(libs.iter().any(|l| l.starts_with("libc.so")), "{libs:?}");
        assert!(needed(&mut std::io::Cursor::new(b"#!/bin/sh\necho hi\n".to_vec())).is_none());
    }

    #[test]
    fn versions_compare_as_pacman_compares_them() {
        let pairs = [
            ("1.0", "1.0"),
            ("1.0", "1.1"),
            ("1.0.1", "1.0"),
            ("1.0a", "1.0"),
            ("1.0", "1.0.a"),
            ("1.0alpha", "1.0beta"),
            ("1:1.0", "2.0"),
            ("1.0-1", "1.0-2"),
            ("1.0-1", "1.0"),
            ("2.0", "1.0-9"),
            ("1.01", "1.1"),
            ("1.002", "1.1"),
            ("1.0.r12.g1234", "1.0.r9.gffff"),
            ("0.14.0.r191.ge3e7dcb-1", "0.13.0.r188.ga8a884c-1"),
            ("1.0_1", "1.0.1"),
            ("1..0", "1.0"),
            ("1.0rc1", "1.0"),
            ("r2392.8f4fcf39-1", "r13.e760698-2"),
            (":1.0", "0:1.0"),
            ("4-64", "1.1-64"),
            ("1.4.363.0", "1.4.363"),
            ("2024.10a", "2024.10.1"),
        ];
        let real = crate::platform::which("vercmp").is_some();
        for (a, b) in pairs {
            let mine = vercmp(a, b);
            assert_eq!(mine, -vercmp(b, a), "{a} {b}: either way round");
            if real {
                let theirs: i32 = cmd("vercmp", &[a, b], None, None, 5).unwrap().trim().parse().unwrap();
                assert_eq!(mine, theirs, "{a} against {b}");
            }
        }
        // A dependency's version: met by the package's own, or by what another provides.
        let l = Local::index(vec![
            pkg("openssl", false, &[], &["libcrypto.so=4-64"]),
            Pkg { version: "1.1.1.w-14".into(), ..pkg("openssl-1.1", false, &[], &["libcrypto.so=1.1-64"]) },
            pkg("curl", true, &["libcrypto.so=4-64", "openssl>=0.9"], &[]),
            pkg("old", true, &["openssl<1"], &[]),
        ]);
        assert_eq!(l.resolve("libcrypto.so=4-64"), [l.by["openssl"]]);
        assert_eq!(l.resolve("libcrypto.so").len(), 2);
        assert!(l.orphan(l.by["openssl-1.1"]) && l.needs[l.by["openssl"]] == [l.by["curl"]], "old wants openssl<1, which 1.0-1 isn't");
        assert_eq!(Dep::parse("python: the registry tools").name, "python");
    }

    #[test]
    fn words_for_sizes_counts_and_views() {
        assert_eq!((size(897_135), size(9_834_981), thousands(1822), thousands(15816)), ("897 kB".into(), "9.8 MB".into(), "1,822".into(), "15,816".into()));
        assert_eq!(some(&["a".into(), "b".into(), "c".into()], 2), "a, b, and 1 more");
        assert_eq!(view(&json!({"names": ["glibc"]})), "package");
        assert_eq!(view(&json!({"query": "rust"})), "search");
        assert_eq!(view(&json!({})), "overview");
        assert_eq!(parse_size("1.50 MiB"), 1_572_864);
        assert_eq!(regex_quote("gtk+3"), "gtk\\+3");
    }
}
