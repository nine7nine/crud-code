//! Project memory, first part: a map of a project's source code, for `lookup` and for the card
//! Claude is given at a conversation's first prompt and after each compaction (so it needn't
//! grep its way back to where things are). The map holds each source file's definitions (where
//! each starts and ends, and what it's inside) and which files recent commits touched. It's worked
//! out here, at no plan cost, from what the tab may see; kept in memory, brought up to date by
//! files' sizes and times as they're used, and never written anywhere. Code is read from the
//! files when it's asked for.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

/// The tool, as Claude Code names it, and as Crud-Code's server lists it (and its switch).
pub const TOOL: &str = "mcp__crud__lookup";
pub const NAME: &str = "lookup";
/// show_map (and `/map`): the map shown in a panel. Under project memory's switch.
pub const MAP_COMMAND: &str = "show_map";
pub const MAP_TOOL: &str = "mcp__crud__show_map";
/// How long a card is waited for (a big project's first map can take longer): past that, it
/// comes with the next prompt.
pub const CARD_WAIT: Duration = Duration::from_millis(1500);

/// Source files a map holds at most (a bigger project's first ones), and a file's size at most
/// (bigger ones are generated, or data).
const MOST_FILES: usize = 20_000;
const MOST_BYTES: u64 = 1_000_000;
/// How often the project's files are listed again (new and removed ones); changed ones are seen
/// at every use.
const RELIST: Duration = Duration::from_secs(20);
/// How often recent commits are read again, if the repository's HEAD log can't be watched.
const REREAD_LOG: Duration = Duration::from_secs(300);
/// An answer's size at most, and a definition's lines shown whole at most.
const MOST_ANSWER: usize = 14_000;
const MOST_BODY: usize = 80;
/// The card's size at most (about a thousand tokens), and with what was worked on.
const MOST_CARD: usize = 4_000;
const MOST_WORKED: usize = 2_400;

pub fn definition() -> Value {
    serde_json::json!({
        "name": NAME,
        "description": "Where things are in this project and their code, from Crud-Code's map of it (kept on this computer, current as files change). Several names in one call: a symbol (Session::mcp, mcp, MAX_ROWS) gets its file, lines and code; a file (src/ui.rs) gets its size, what it's for and its outline. Use it before grep or sed to find or read a definition.",
        "inputSchema": {
            "type": "object",
            "properties": {"names": {"type": "array", "items": {"type": "string"}, "description": "Symbols or files."}},
            "required": ["names"]
        }
    })
}

pub fn map_definition() -> Value {
    serde_json::json!({
        "name": MAP_COMMAND,
        "description": "Show Crud-Code's map of a project's code in a panel: its source files, most active first, with what each is for, what was left out, and the card you're given. Use it when the user wants to see a project's map; you get a one-line summary back.",
        "inputSchema": {
            "type": "object",
            "properties": {"path": {"type": "string", "description": "A folder in the project (~/ and any case); left out: this tab's."}}
        }
    })
}

/// A folder as named (~/, absolute, or in `cwd`), if it is one.
pub fn folder(name: &str, cwd: &Path) -> Option<PathBuf> {
    let p = if name.starts_with('/') || name.starts_with('~') { crate::browse::on_disk(name)? } else { cwd.join(name) };
    p.is_dir().then_some(p)
}

pub fn summary(input: &Value) -> String {
    if let Some(p) = input["path"].as_str() {
        return p.to_string();
    }
    input["names"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

/// What a tab may see of a project: its account, folder, sandbox (to run git in) and the paths
/// it may read.
#[derive(Clone)]
pub struct Scope {
    pub account: String,
    pub config_dir: PathBuf,
    pub cwd: PathBuf,
    pub sandbox: Option<Vec<String>>,
    pub sees: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

/// What a conversation worked on since its last compaction: files (as its tools named them),
/// and names it looked for.
#[derive(Clone, Debug, Default)]
pub struct Worked {
    pub files: Vec<String>,
    pub words: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Lang {
    Rust,
    C,
    Go,
    Js,
    Py,
    Sh,
    Ps,
}

impl Lang {
    fn of(path: &str) -> Option<Lang> {
        let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Lang::Rust,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ino" | "java" | "kt" | "kts" | "cs" | "swift" | "scala" | "dart" | "m" | "mm" => Lang::C,
            "go" => Lang::Go,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::Js,
            "py" | "pyi" => Lang::Py,
            "sh" | "bash" | "zsh" => Lang::Sh,
            "ps1" | "psm1" => Lang::Ps,
            _ => return None,
        })
    }
    fn word(self) -> &'static str {
        match self {
            Lang::Rust => "Rust",
            Lang::C => "C-like",
            Lang::Go => "Go",
            Lang::Js => "JS/TS",
            Lang::Py => "Python",
            Lang::Sh => "shell",
            Lang::Ps => "PowerShell",
        }
    }
}

/// A definition: its name, what it's inside, its kind, and its first and last lines (from 0).
#[derive(Clone, Debug, PartialEq)]
struct Sym {
    name: String,
    parent: Option<String>,
    kind: &'static str,
    start: u32,
    end: u32,
}

impl Sym {
    fn full(&self) -> String {
        match &self.parent {
            Some(p) => format!("{p}::{}", self.name),
            None => self.name.clone(),
        }
    }
    fn test(&self) -> bool {
        self.parent.as_deref() == Some("tests")
    }
}

struct File {
    size: u64,
    mtime: Option<SystemTime>,
    lang: Lang,
    lines: u32,
    doc: String,
    syms: Vec<Sym>,
}

struct Map {
    root: PathBuf,
    files: HashMap<String, File>,
    paths: Vec<String>,
    listed: Option<Instant>,
    capped: bool,
    /// Recent commits' weight for each file (the newest count most).
    activity: HashMap<String, f32>,
    head: Option<SystemTime>,
    log_read: Option<Instant>,
    /// Definitions by lowercase name: (file, index).
    names: HashMap<String, Vec<(String, usize)>>,
    deny: Vec<String>,
    /// How long it took to make, the first time.
    took: Option<Duration>,
    /// Source files left out: others' (vendored), and hidden (secrets, deny rules, the sandbox).
    vendored: usize,
    hidden: usize,
}

type Shared = Arc<Mutex<Map>>;

static MAPS: LazyLock<Mutex<HashMap<String, (Shared, Instant)>>> = LazyLock::new(Default::default);
static ROOTS: LazyLock<Mutex<HashMap<PathBuf, PathBuf>>> = LazyLock::new(Default::default);

/// The project a folder is in: its repository's top, else the folder.
fn root_of(scope: &Scope) -> PathBuf {
    if let Some(r) = ROOTS.lock().ok().and_then(|m| m.get(&scope.cwd).cloned()) {
        return r;
    }
    let top = crate::packages::command("git", &["rev-parse", "--show-toplevel"], scope.sandbox.as_deref(), Some(&scope.cwd), 10, &[], false)
        .ok()
        .filter(|o| o.2)
        .map(|o| PathBuf::from(o.0.trim()))
        .filter(|p| !p.as_os_str().is_empty() && (scope.sees)(p))
        .unwrap_or_else(|| scope.cwd.clone());
    if let Ok(mut m) = ROOTS.lock() {
        m.insert(scope.cwd.clone(), top.clone());
    }
    top
}

/// The map of the project `scope` is in, brought up to date.
fn get(scope: &Scope) -> Shared {
    let root = root_of(scope);
    let key = format!("{}\n{}", scope.account, root.display());
    let shared = {
        let mut maps = MAPS.lock().unwrap_or_else(|e| e.into_inner());
        // Maps no tab has used for an hour go.
        maps.retain(|k, (m, used)| *k == key || Arc::strong_count(m) > 1 || used.elapsed() < Duration::from_secs(3600));
        let e = maps.entry(key).or_insert_with(|| {
            let deny = deny_rules(&scope.config_dir, &root);
            let m = Map {
                root,
                files: HashMap::new(),
                paths: Vec::new(),
                listed: None,
                capped: false,
                activity: HashMap::new(),
                head: None,
                log_read: None,
                names: HashMap::new(),
                deny,
                took: None,
                vendored: 0,
                hidden: 0,
            };
            (Arc::new(Mutex::new(m)), Instant::now())
        });
        e.1 = Instant::now();
        e.0.clone()
    };
    if let Ok(mut m) = shared.lock() {
        let t = Instant::now();
        m.refresh(scope);
        m.took.get_or_insert(t.elapsed());
    }
    shared
}

/// Builds the map ahead of the first prompt (off the window's thread).
pub fn warm(scope: Scope) {
    std::thread::spawn(move || {
        get(&scope);
    });
}

impl Map {
    fn refresh(&mut self, scope: &Scope) {
        if self.listed.is_none_or(|t| t.elapsed() > RELIST) {
            self.list(scope);
        }
        let mut changed = false;
        let paths = std::mem::take(&mut self.paths);
        for rel in &paths {
            let path = self.root.join(rel);
            let Ok(meta) = std::fs::metadata(&path) else {
                changed |= self.files.remove(rel).is_some();
                continue;
            };
            let mtime = meta.modified().ok();
            if self.files.get(rel).is_some_and(|f| f.size == meta.len() && f.mtime == mtime) {
                continue;
            }
            changed = true;
            match read_file(&path, rel, meta.len(), mtime) {
                Some(f) => {
                    self.files.insert(rel.clone(), f);
                }
                None => {
                    self.files.remove(rel);
                }
            }
        }
        self.paths = paths;
        if self.files.len() > self.paths.len() {
            let keep: std::collections::HashSet<&String> = self.paths.iter().collect();
            self.files.retain(|k, _| keep.contains(k));
            changed = true;
        }
        if changed || self.names.is_empty() {
            self.names.clear();
            for (rel, f) in &self.files {
                for (i, s) in f.syms.iter().enumerate() {
                    self.names.entry(s.name.to_lowercase()).or_default().push((rel.clone(), i));
                }
            }
        }
        self.read_log(scope);
    }

    /// The project's source files: git's (tracked, and new ones it doesn't ignore), else a walk.
    fn list(&mut self, scope: &Scope) {
        self.listed = Some(Instant::now());
        let git = crate::packages::command("git", &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], scope.sandbox.as_deref(), Some(&self.root), 20, &[], false);
        let mut all: Vec<String> = match git {
            Ok((out, _, true)) => out.split('\0').filter(|p| !p.is_empty()).map(String::from).collect(),
            _ => walk(&self.root),
        };
        all.retain(|p| Lang::of(p).is_some());
        let n = all.len();
        all.retain(|p| !p.split('/').any(|c| VENDORED.contains(&c)));
        self.vendored = n - all.len();
        let n = all.len();
        all.retain(|p| !secret(p) && !denied(&self.deny, &self.root, p) && (scope.sees)(&self.root.join(p)));
        self.hidden = n - all.len();
        all.sort();
        all.dedup();
        self.capped = all.len() > MOST_FILES;
        all.truncate(MOST_FILES);
        self.paths = all;
    }

    /// Recent commits' files, again when HEAD moves.
    fn read_log(&mut self, scope: &Scope) {
        let head = std::fs::metadata(self.root.join(".git/logs/HEAD")).and_then(|m| m.modified()).ok();
        let due = match (head, self.head) {
            (Some(h), Some(was)) => h != was,
            (Some(_), None) => true,
            (None, _) => self.log_read.is_none_or(|t| t.elapsed() > REREAD_LOG),
        };
        if !due {
            return;
        }
        (self.head, self.log_read) = (head, Some(Instant::now()));
        let Ok((out, _, true)) = crate::packages::command("git", &["log", "--no-merges", "--name-only", "--format=%x01", "-n", "300"], scope.sandbox.as_deref(), Some(&self.root), 20, &[], false)
        else {
            return;
        };
        self.activity.clear();
        for (k, commit) in out.split('\u{1}').filter(|c| !c.trim().is_empty()).enumerate() {
            let files: Vec<&str> = commit.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            // (One touching half the tree says nothing about what goes together.)
            if files.len() > 30 {
                continue;
            }
            for f in files {
                *self.activity.entry(f.to_string()).or_default() += 1.0 / (1.0 + k as f32 / 20.0);
            }
        }
    }

    fn sym(&self, rel: &str, i: usize) -> Option<&Sym> {
        self.files.get(rel)?.syms.get(i)
    }

    /// A path as a tool named it (absolute, relative, or with :line), if the map holds it.
    fn rel(&self, p: &str) -> Option<String> {
        let p = p.trim().trim_matches(|c| c == '\'' || c == '"' || c == '`');
        let p = p.split_once(':').filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit() || c == '-' || c == ',')).map_or(p, |(a, _)| a);
        let p = p.strip_prefix(&*self.root.to_string_lossy()).map_or(p, |r| r.trim_start_matches('/'));
        let p = p.strip_prefix("./").unwrap_or(p);
        self.files.contains_key(p).then(|| p.to_string())
    }
}

/// A source file read and its definitions found.
fn read_file(path: &Path, rel: &str, size: u64, mtime: Option<SystemTime>) -> Option<File> {
    let lang = Lang::of(rel)?;
    if size > MOST_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let lex = lex(&text, lang);
    let syms = match lang {
        Lang::Rust => rust(&lex),
        Lang::Py => python(&lex),
        _ => clike(&lex, lang),
    };
    Some(File { size, mtime, lang, lines: lex.clean.len() as u32, doc: doc_line(&text), syms })
}

/// Folders a walk (a project without git) leaves out: built and installed things.
const SKIP: [&str; 6] = ["target", "build", "dist", "out", "venv", "__pycache__"];
/// Others' code kept in a project (in git too): not the project's own, so not mapped.
const VENDORED: [&str; 8] = ["third_party", "thirdparty", "3rdparty", "vendor", "vendored", "external", "node_modules", "deps"];

fn walk(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(root.join(&rel)) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIP.contains(&name.as_str()) || VENDORED.contains(&name.as_str()) {
                continue;
            }
            let Ok(t) = e.file_type() else { continue };
            let r = rel.join(&name);
            if t.is_dir() {
                todo.push(r);
            } else if t.is_file() {
                out.push(r.to_string_lossy().into_owned());
                if out.len() > MOST_FILES * 2 {
                    return out;
                }
            }
        }
    }
    out
}

/// Files never read, whatever their extension: keys and secrets.
fn secret(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    name.starts_with(".env") || name.contains("secret") || name.contains("credential") || rel.split('/').any(|c| c == "secrets" || c == ".ssh")
}

/// The account's and the project's `Read(…)` deny rules (what Claude may not read, the map
/// doesn't either).
fn deny_rules(config_dir: &Path, root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for f in [config_dir.join("settings.json"), root.join(".claude/settings.json"), root.join(".claude/settings.local.json")] {
        let Some(v) = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        for r in v["permissions"]["deny"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if let Some(p) = r.strip_prefix("Read(").and_then(|p| p.strip_suffix(')')) {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// Whether a deny rule's pattern covers `rel` (gitignore's way: a pattern without a slash is a
/// name anywhere; `//` is absolute, `~/` the home folder's, else from the project's top).
fn denied(rules: &[String], root: &Path, rel: &str) -> bool {
    let abs = root.join(rel).to_string_lossy().into_owned();
    rules.iter().any(|p| {
        if let Some(a) = p.strip_prefix("//") {
            glob(&format!("/{a}"), &abs)
        } else if let Some(h) = p.strip_prefix("~/") {
            glob(&format!("{}/{h}", crate::config::home().display()), &abs)
        } else {
            let p = p.trim_start_matches("./").trim_start_matches('/');
            if p.contains('/') { glob(p, rel) || glob(&format!("{p}/**"), rel) } else { rel.split('/').any(|part| glob(p, part)) }
        }
    })
}

/// `*` within a name, `**` across folders, `?` one character.
fn glob(p: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some(b'*') if p.get(1) == Some(&b'*') => {
                let rest = p[2..].strip_prefix(b"/").unwrap_or(&p[2..]);
                (0..=s.len()).any(|k| go(rest, &s[k..]))
            }
            Some(b'*') => (0..=s.len()).take_while(|&k| k == 0 || s[k - 1] != b'/').any(|k| go(&p[1..], &s[k..])),
            Some(b'?') => s.first().is_some_and(|&c| c != b'/') && go(&p[1..], &s[1..]),
            Some(&c) => s.first() == Some(&c) && go(&p[1..], &s[1..]),
        }
    }
    go(p.as_bytes(), s.as_bytes())
}

/// What a file says it's for: its first comment line that isn't a licence's.
fn doc_line(text: &str) -> String {
    for l in text.lines().take(40) {
        let t = l.trim();
        if t.is_empty() || t.starts_with("#!") || t.starts_with("#[") || t.starts_with("#![") {
            continue;
        }
        let body = ["//!", "///", "//", "/**", "/*", "#", "\"\"\"", "'''", "*", "<#"].iter().find_map(|m| t.strip_prefix(m));
        let Some(body) = body else { break };
        let body = body.trim().trim_end_matches("*/").trim_end_matches("\"\"\"").trim();
        let lower = body.to_ascii_lowercase();
        if body.len() < 4 || lower.contains("spdx") || lower.contains("copyright") || lower.contains("license") || lower.starts_with("-*-") || lower.starts_with("@file") {
            continue;
        }
        return cut(body, 110);
    }
    String::new()
}

fn cut(s: &str, most: usize) -> String {
    if s.chars().count() <= most {
        return s.to_string();
    }
    format!("{}…", s.chars().take(most - 1).collect::<String>().trim_end())
}

/// A file's lines with comments and the insides of strings blanked, and the brace depth at
/// each line's start and end.
struct Lexed {
    clean: Vec<String>,
    d0: Vec<i32>,
    d1: Vec<i32>,
}

fn lex(text: &str, lang: Lang) -> Lexed {
    #[derive(Clone, Copy, PartialEq)]
    enum St {
        Code,
        Block(u32),
        Str(char, Option<char>),
        Raw(usize),
        Triple(char),
    }
    let c: Vec<char> = text.chars().collect();
    let n = c.len();
    let (slash, hash, nest) = (matches!(lang, Lang::Rust | Lang::C | Lang::Go | Lang::Js), matches!(lang, Lang::Py | Lang::Sh | Lang::Ps), lang == Lang::Rust);
    let at = |i: usize, a: char, b: char| c[i] == a && c.get(i + 1) == Some(&b);
    let (mut out, mut d0, mut d1) = (Vec::new(), Vec::new(), Vec::new());
    let (mut line, mut depth, mut start) = (String::new(), 0i32, 0i32);
    let mut st = St::Code;
    let mut i = 0;
    while i < n {
        let ch = c[i];
        if ch == '\n' {
            out.push(std::mem::take(&mut line));
            d0.push(start);
            d1.push(depth);
            start = depth;
            i += 1;
            continue;
        }
        match st {
            St::Code => {
                let word_start = line.chars().next_back().is_none_or(char::is_whitespace);
                if (slash && at(i, '/', '/')) || (hash && ch == '#' && (lang == Lang::Py || word_start) && !(lang == Lang::Ps && at(i, '#', '>'))) {
                    while i < n && c[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                if (slash && at(i, '/', '*')) || (lang == Lang::Ps && at(i, '<', '#')) {
                    st = St::Block(1);
                    i += 2;
                    continue;
                }
                let prev_ident = i > 0 && (c[i - 1].is_alphanumeric() || c[i - 1] == '_');
                if lang == Lang::Rust && ch == 'r' && !prev_ident && matches!(c.get(i + 1), Some('"' | '#')) {
                    let hashes = c[i + 1..].iter().take_while(|&&h| h == '#').count();
                    if c.get(i + 1 + hashes) == Some(&'"') {
                        st = St::Raw(hashes);
                        line.push('"');
                        i += 2 + hashes;
                        continue;
                    }
                }
                if lang == Lang::Py && (ch == '"' || ch == '\'') && c.get(i + 1) == Some(&ch) && c.get(i + 2) == Some(&ch) {
                    st = St::Triple(ch);
                    line.push('"');
                    i += 3;
                    continue;
                }
                match ch {
                    '"' => {
                        st = St::Str('"', Some(if lang == Lang::Ps { '`' } else { '\\' }));
                        line.push('"');
                    }
                    '\'' if matches!(lang, Lang::Rust | Lang::C | Lang::Go) => {
                        // A character ('x', '\n'), or in Rust a lifetime ('a).
                        if c.get(i + 1) == Some(&'\\') {
                            let close = (i + 2..(i + 12).min(n)).find(|&k| c[k] == '\'');
                            if let Some(k) = close {
                                line.push_str("' '");
                                i = k + 1;
                                continue;
                            }
                        } else if c.get(i + 2) == Some(&'\'') && c.get(i + 1) != Some(&'\n') {
                            line.push_str("' '");
                            i += 3;
                            continue;
                        }
                        line.push('\'');
                    }
                    '\'' => {
                        st = St::Str('\'', if lang == Lang::Sh || lang == Lang::Ps { None } else { Some('\\') });
                        line.push('\'');
                    }
                    '`' if lang == Lang::Js || lang == Lang::Go => {
                        st = St::Str('`', if lang == Lang::Js { Some('\\') } else { None });
                        line.push('`');
                    }
                    '{' => {
                        depth += 1;
                        line.push('{');
                    }
                    '}' => {
                        depth -= 1;
                        line.push('}');
                    }
                    _ => line.push(ch),
                }
                i += 1;
            }
            St::Block(d) => {
                if (slash && at(i, '*', '/')) || (lang == Lang::Ps && at(i, '#', '>')) {
                    st = if d > 1 { St::Block(d - 1) } else { St::Code };
                    i += 2;
                } else if nest && at(i, '/', '*') {
                    st = St::Block(d + 1);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            St::Str(q, esc) => {
                if esc == Some(ch) && c.get(i + 1).is_some_and(|&x| x != '\n') {
                    i += 2;
                } else {
                    if ch == q {
                        st = St::Code;
                        line.push(q);
                    }
                    i += 1;
                }
            }
            St::Raw(h) => {
                if ch == '"' && (1..=h).all(|k| c.get(i + k) == Some(&'#')) {
                    st = St::Code;
                    line.push('"');
                    i += 1 + h;
                } else {
                    i += 1;
                }
            }
            St::Triple(q) => {
                if ch == q && c.get(i + 1) == Some(&q) && c.get(i + 2) == Some(&q) {
                    st = St::Code;
                    line.push('"');
                    i += 3;
                } else {
                    i += 1;
                }
            }
        }
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
        d0.push(start);
        d1.push(depth);
    }
    Lexed { clean: out, d0, d1 }
}

fn ident(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len());
    (end > 0 && !s.starts_with(|c: char| c.is_ascii_digit())).then(|| &s[..end])
}

/// Where a definition starting on line `i` ends: its body's closing line, or the line its `;`
/// ends it on (no body). Whether it has a body.
fn body_end(x: &Lexed, i: usize) -> (usize, bool) {
    let mut p = 0i32;
    for j in i..(i + 40).min(x.clean.len()) {
        for ch in x.clean[j].chars() {
            match ch {
                '(' | '[' => p += 1,
                ')' | ']' => p -= 1,
                ';' if p <= 0 => return (j, false),
                '{' if p <= 0 => {
                    let end = (j..x.clean.len()).find(|&k| x.d1[k] <= x.d0[i]).unwrap_or(x.clean.len() - 1);
                    return (end, true);
                }
                _ => {}
            }
        }
    }
    (i, false)
}

/// Words that start a definition's line without being part of what it is.
fn strip_words<'a>(mut t: &'a str, words: &[&str]) -> &'a str {
    loop {
        let before = t;
        if let Some(r) = t.strip_prefix("pub(") {
            t = r.split_once(')').map_or(r, |(_, a)| a).trim_start();
        }
        for w in words {
            if let Some(r) = t.strip_prefix(w).filter(|r| r.starts_with(char::is_whitespace)) {
                t = r.trim_start();
            }
        }
        if t == before {
            return t;
        }
    }
}

fn rust(x: &Lexed) -> Vec<Sym> {
    let mut out = Vec::new();
    let mut stack: Vec<(Option<String>, i32)> = Vec::new();
    for i in 0..x.clean.len() {
        while stack.last().is_some_and(|c| x.d0[i] < c.1) {
            stack.pop();
        }
        if x.d0[i] != stack.last().map_or(0, |c| c.1) {
            continue;
        }
        let mut t = x.clean[i].trim_start();
        while t.starts_with("#[") {
            t = t.split_once(']').map_or("", |(_, r)| r).trim_start();
        }
        let t = strip_words(t, &["pub", "async", "unsafe", "default", "extern \"\"", "extern"]);
        let t = if t.starts_with("const fn") || t.starts_with("const unsafe") || t.starts_with("const async") { &t[6..] } else { t };
        let t = strip_words(t, &["async", "unsafe", "extern \"\"", "extern"]);
        let Some(kw) = ident(t) else { continue };
        let rest = &t[kw.len()..];
        let parent = stack.iter().rev().find_map(|c| c.0.clone());
        let (name, kind) = match kw {
            "fn" | "struct" | "enum" | "union" | "trait" | "type" | "mod" => {
                let kind = ["fn", "struct", "enum", "union", "trait", "type", "mod"].into_iter().find(|k| *k == kw).unwrap_or("fn");
                (ident(rest), kind)
            }
            "const" | "static" => (ident(rest.trim_start().strip_prefix("mut ").unwrap_or(rest)).filter(|_| rest.contains(':')), if kw == "const" { "const" } else { "static" }),
            "macro_rules" => (ident(rest.trim_start().trim_start_matches('!')), "macro"),
            "impl" => {
                let (_, body) = body_end(x, i);
                if body {
                    stack.push((Some(impl_type(rest)), x.d0[i] + 1));
                }
                continue;
            }
            _ => continue,
        };
        let Some(name) = name.filter(|n| *n != "_") else { continue };
        let (end, body) = body_end(x, i);
        if kind == "mod" && !body {
            continue;
        }
        if body && matches!(kind, "trait" | "mod") {
            stack.push((Some(name.to_string()), x.d0[i] + 1));
        }
        let end = if body || kind != "fn" { end } else { i };
        out.push(Sym { name: name.to_string(), parent, kind, start: i as u32, end: end as u32 });
    }
    out
}

/// The type an `impl` line is for: `impl<T> Trait for Foo<T>` is Foo's.
fn impl_type(rest: &str) -> String {
    let mut r = rest.trim_start();
    if r.starts_with('<') {
        let mut d = 0;
        for (k, ch) in r.char_indices() {
            match ch {
                '<' => d += 1,
                '>' => {
                    d -= 1;
                    if d == 0 {
                        r = &r[k + 1..];
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    let r = r.split(['{']).next().unwrap_or(r);
    let r = r.split(" where").next().unwrap_or(r);
    let r = r.rsplit_once(" for ").map_or(r, |(_, t)| t);
    let r = r.trim().trim_start_matches('&').trim_start_matches("dyn ").trim_start_matches("mut ");
    let path = r.split('<').next().unwrap_or(r).trim();
    path.rsplit("::").next().unwrap_or(path).trim().to_string()
}

fn python(x: &Lexed) -> Vec<Sym> {
    let mut out: Vec<Sym> = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let n = x.clean.len();
    let indent = |l: &str| l.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
    for i in 0..n {
        let l = &x.clean[i];
        if l.trim().is_empty() {
            continue;
        }
        let ind = indent(l);
        while stack.last().is_some_and(|s| s.0 >= ind) {
            stack.pop();
        }
        let t = strip_words(l.trim_start(), &["async"]);
        let kind = if t.starts_with("def ") {
            "def"
        } else if t.starts_with("class ") {
            "class"
        } else {
            continue;
        };
        let Some(name) = ident(&t[kind.len()..]) else { continue };
        let end = (i + 1..n).find(|&k| !x.clean[k].trim().is_empty() && indent(&x.clean[k]) <= ind).map_or(n - 1, |k| k - 1);
        let end = (i..=end).rev().find(|&k| !x.clean[k].trim().is_empty()).unwrap_or(i);
        out.push(Sym { name: name.to_string(), parent: stack.last().map(|s| s.1.clone()), kind, start: i as u32, end: end as u32 });
        stack.push((ind, name.to_string()));
    }
    out
}

/// Words that may come before a C-like definition's name or kind.
const C_WORDS: [&str; 27] = [
    "export",
    "default",
    "declare",
    "public",
    "private",
    "protected",
    "internal",
    "static",
    "final",
    "abstract",
    "sealed",
    "partial",
    "inline",
    "extern",
    "virtual",
    "constexpr",
    "override",
    "async",
    "unsafe",
    "open",
    "data",
    "readonly",
    "local",
    "global",
    "filter",
    "function",
    "typedef",
];

const NOT_NAMES: [&str; 16] = ["if", "for", "while", "switch", "catch", "return", "sizeof", "new", "delete", "else", "do", "case", "throw", "foreach", "using", "lock"];

fn clike(x: &Lexed, lang: Lang) -> Vec<Sym> {
    let mut out = Vec::new();
    let mut stack: Vec<(Option<String>, i32)> = Vec::new();
    let n = x.clean.len();
    let mut i = 0;
    while i < n {
        while stack.last().is_some_and(|c| x.d0[i] < c.1) {
            stack.pop();
        }
        let inner = stack.last().map_or(0, |c| c.1);
        let raw = x.clean[i].trim();
        let parent = stack.iter().rev().find_map(|c| c.0.clone());
        // C's macros, at any depth.
        if lang == Lang::C
            && let Some(r) = raw.strip_prefix('#').map(str::trim_start).and_then(|r| r.strip_prefix("define"))
        {
            if let Some(name) = ident(r) {
                let mut end = i;
                while end + 1 < n && x.clean[end].trim_end().ends_with('\\') {
                    end += 1;
                }
                out.push(Sym { name: name.to_string(), parent: None, kind: "macro", start: i as u32, end: end as u32 });
            }
            i += 1;
            continue;
        }
        if x.d0[i] != inner || raw.is_empty() || raw.starts_with(['}', '#', '@', '[']) {
            i += 1;
            continue;
        }
        let typedef = raw.starts_with("typedef");
        let mut t = strip_words(raw, &C_WORDS);
        if let Some(r) = t.strip_prefix("template") {
            t = strip_words(r.split_once('>').map_or("", |(_, a)| a), &C_WORDS);
        }
        let Some(kw) = ident(t) else {
            i += 1;
            continue;
        };
        let rest = t[kw.len()..].trim_start();
        let sh_fn = matches!(lang, Lang::Sh | Lang::Ps) && (raw.starts_with("function ") || raw.starts_with("filter ") || rest.starts_with("()"));
        let found: Option<(String, &'static str, Option<String>, bool)> = match kw {
            "class" | "struct" | "union" | "enum" | "interface" | "namespace" | "record" | "trait" | "object" if !sh_fn => {
                let r = strip_words(rest, &["class", "struct"]);
                let name = ident(r).map(String::from);
                let kind = match kw {
                    "namespace" => "namespace",
                    "class" | "record" | "object" => "class",
                    "struct" => "struct",
                    "union" => "union",
                    "enum" => "enum",
                    _ => "interface",
                };
                Some((name.unwrap_or_default(), kind, None, true))
            }
            "type" if lang == Lang::Go || lang == Lang::Js => ident(rest).map(|nm| (nm.to_string(), "type", None, false)),
            "func" if lang == Lang::Go => {
                let (recv, r) = match rest.strip_prefix('(') {
                    Some(r) => {
                        let (inside, after) = r.split_once(')').unwrap_or((r, ""));
                        let ty = inside.split_whitespace().last().unwrap_or("").trim_start_matches('*');
                        (ident(ty).map(String::from), after)
                    }
                    None => (None, rest),
                };
                ident(r).map(|nm| (nm.to_string(), "fn", recv, false))
            }
            "const" | "let" | "var" if lang == Lang::Js => {
                let nm = ident(rest);
                let after = rest.split_once('=').map_or("", |(_, a)| a).trim_start();
                let fnish = after.starts_with("function") || after.starts_with("async") || after.contains("=>");
                nm.filter(|_| fnish).map(|nm| (nm.to_string(), "fn", None, false))
            }
            _ if sh_fn => {
                let nm = if raw.starts_with("function ") || raw.starts_with("filter ") { ident(raw.split_once(' ').map_or("", |(_, a)| a)) } else { Some(kw) };
                nm.map(|nm| (nm.to_string(), "fn", None, false))
            }
            _ if typedef => {
                // typedef … name;  (a typedef with a body is named after its closing brace)
                let (end, body) = body_end(x, i);
                let tail = if body { x.clean[end].rsplit('}').next().unwrap_or("") } else { x.clean[end].as_str() };
                let nm = tail.split(|c: char| !(c.is_alphanumeric() || c == '_')).rfind(|w| !w.is_empty() && ident(w).is_some());
                nm.map(|nm| (nm.to_string(), "type", None, false))
            }
            _ => function_name(t).map(|(nm, owner)| (nm, "fn", owner, false)),
        };
        let Some((name, kind, owner, container)) = found else {
            i += 1;
            continue;
        };
        let (end, body) = body_end(x, i);
        // A function or class without a body is a declaration (or a variable): not a definition.
        if !body && (kind == "fn" && lang != Lang::Go || container) && !(kind == "fn" && lang == Lang::Js) {
            i += 1;
            continue;
        }
        if container {
            stack.push(((kind != "namespace").then(|| name.clone()).filter(|n| !n.is_empty()), x.d0[i] + 1));
        }
        // typedef struct tag { … } name;  is known by its name.
        let after = if typedef && body { x.clean[end].rsplit('}').next().and_then(|t| t.split(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty())) } else { None };
        let (name, kind) = match after {
            Some(a) => (a.to_string(), "type"),
            None => (name, kind),
        };
        if !name.is_empty() && kind != "namespace" {
            out.push(Sym { name, parent: owner.or(parent), kind, start: i as u32, end: end as u32 });
        }
        i += 1;
    }
    out
}

/// A C-like function definition's name (and its class, for `Class::name`), from its line.
fn function_name(t: &str) -> Option<(String, Option<String>)> {
    let open = t.find('(')?;
    let head = t[..open].trim_end();
    if head.contains('=') && !head.contains("operator") {
        return None;
    }
    let start = head.rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':' || c == '~')).map_or(0, |k| k + 1);
    if head[..start].ends_with('.') || head[..start].ends_with("->") {
        return None;
    }
    let full = &head[start..];
    let (owner, name) = match full.rsplit_once("::") {
        Some((o, n)) => (Some(o.rsplit("::").next().unwrap_or(o).to_string()).filter(|o| !o.is_empty()), n),
        None => (None, full),
    };
    let name = name.trim_start_matches('~');
    if ident(name).is_none_or(|i| i.len() != name.len()) || NOT_NAMES.contains(&name) {
        return None;
    }
    Some((name.to_string(), owner))
}

/// `lookup`'s answer: each name's place and code, or each file's outline.
pub fn lookup(input: &Value, scope: &Scope) -> (String, bool) {
    let names: Vec<String> = match &input["names"] {
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        Value::String(s) => s.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        return ("`names` lists symbols or files.".into(), true);
    }
    let shared = get(scope);
    let Ok(m) = shared.lock() else { return ("The map is unavailable.".into(), true) };
    let mut out = String::new();
    for name in names.iter().take(20) {
        if out.len() > MOST_ANSWER {
            out.push_str(&format!("… ({name} and the rest: ask again)\n"));
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        answer(&m, name, &mut out);
    }
    (out.trim_end().to_string(), false)
}

fn answer(m: &Map, name: &str, out: &mut String) {
    if let Some(rel) = m.rel(name) {
        return outline(m, &rel, out);
    }
    let (parent, leaf) = match name.rsplit_once("::").or_else(|| name.rsplit_once('.')) {
        Some((p, l)) if !p.is_empty() => (Some(p.rsplit("::").next().unwrap_or(p)), l),
        _ => (None, name),
    };
    let mut hits: Vec<(&str, &Sym)> = m
        .names
        .get(&leaf.to_lowercase())
        .into_iter()
        .flatten()
        .filter_map(|(rel, i)| Some((rel.as_str(), m.sym(rel, *i)?)))
        .filter(|(_, s)| parent.is_none_or(|p| s.parent.as_deref().is_some_and(|q| q.eq_ignore_ascii_case(p))))
        .collect();
    // The exact case first, then not tests, then the shorter path.
    hits.sort_by_key(|(rel, s)| (s.name != leaf, s.test(), rel.len(), s.start));
    if hits.iter().any(|(_, s)| s.name == leaf) {
        hits.retain(|(_, s)| s.name == leaf);
    }
    match hits.len() {
        0 => {
            let more = if m.capped { " (the map holds this project's first 20,000 source files)" } else { "" };
            out.push_str(&format!("{name}: no definition of it in this project's source{more}; grep finds its uses.\n"));
        }
        1..=3 if hits.iter().all(|(_, s)| (s.end - s.start) < 30) || hits.len() == 1 => {
            for (rel, s) in hits {
                code(m, rel, s, out);
            }
        }
        k => {
            let pick = if hits.iter().any(|(_, s)| s.parent.is_some()) { format!(" (name one as Parent::{leaf} for its code)") } else { String::new() };
            out.push_str(&format!("{name}: {k} definitions{pick}\n"));
            for (rel, s) in hits.iter().take(15) {
                out.push_str(&format!("  {} {} {rel}:{}-{}\n", s.kind, s.full(), s.start + 1, s.end + 1));
            }
            if k > 15 {
                out.push_str(&format!("  … {} more\n", k - 15));
            }
        }
    }
}

/// A definition's place and its code (a long one's start, and where the rest is).
fn code(m: &Map, rel: &str, s: &Sym, out: &mut String) {
    let (a, b) = (s.start as usize, s.end as usize);
    out.push_str(&format!("{} {} · {rel}:{}-{}\n", s.kind, s.full(), a + 1, b + 1));
    let Ok(text) = std::fs::read_to_string(m.root.join(rel)) else { return };
    let lines: Vec<&str> = text.lines().collect();
    let shown = if b - a < MOST_BODY { b } else { a + MOST_BODY / 2 - 1 };
    for l in lines.iter().take(shown + 1).skip(a) {
        out.push_str(l);
        out.push('\n');
    }
    if shown < b {
        out.push_str(&format!("… lines {}-{} not shown\n", shown + 2, b + 1));
    }
}

/// A file's size, what it's for, and its definitions in order.
fn outline(m: &Map, rel: &str, out: &mut String) {
    let Some(f) = m.files.get(rel) else { return };
    out.push_str(&format!("{rel} · {} lines", thousands(f.lines as usize)));
    if !f.doc.is_empty() {
        out.push_str(&format!(" · {}", f.doc));
    }
    out.push('\n');
    let tests = f.syms.iter().filter(|s| s.test()).count();
    for s in f.syms.iter().filter(|s| !s.test()).take(120) {
        out.push_str(&format!("  {} {} {}\n", s.start + 1, s.kind, s.full()));
    }
    let more = f.syms.iter().filter(|s| !s.test()).count().saturating_sub(120);
    if more > 0 {
        out.push_str(&format!("  … {more} more\n"));
    }
    if tests > 0 {
        out.push_str(&format!("  ({tests} in its tests)\n"));
    }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (k, ch) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The card: the project, its most active files and what each is for, the check that runs it,
/// and (after a compaction) where what was worked on is now. None if there's no source here.
pub fn card(scope: &Scope, worked: Option<&Worked>, check: Option<&str>) -> Option<String> {
    let shared = get(scope);
    let m = shared.lock().ok()?;
    if m.files.is_empty() {
        return None;
    }
    let name = m.root.file_name().map_or_else(|| m.root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut langs: Vec<(&str, usize)> = Vec::new();
    for f in m.files.values() {
        match langs.iter_mut().find(|l| l.0 == f.lang.word()) {
            Some(l) => l.1 += 1,
            None => langs.push((f.lang.word(), 1)),
        }
    }
    langs.sort_by_key(|l| std::cmp::Reverse(l.1));
    let langs = langs.iter().take(4).map(|(l, k)| format!("{l} {k}")).collect::<Vec<_>>().join(", ");
    let mut out = format!(
        "Crud-Code's map of this project ({name}, {} source files: {langs}), kept on this computer and current as files change. `lookup` takes several symbols or files at once and gives where each is with its code: use it before grep or sed for a definition.\n",
        thousands(m.files.len())
    );
    // What it worked on: files, newest first, with the definitions it looked for in them.
    let mut touched: Vec<String> = Vec::new();
    if let Some(w) = worked {
        for f in &w.files {
            if let Some(rel) = m.rel(f)
                && !touched.contains(&rel)
            {
                touched.push(rel);
            }
        }
        if !touched.is_empty() {
            let mut part = String::from("\nBefore the compaction you worked in (where things are now):\n");
            for rel in touched.iter().take(14) {
                let f = &m.files[rel];
                let syms: Vec<String> =
                    f.syms.iter().filter(|s| w.words.iter().any(|wd| wd == &s.name || *wd == s.full())).take(8).map(|s| format!("{} {}-{}", s.full(), s.start + 1, s.end + 1)).collect();
                let line = if syms.is_empty() { format!("{rel} ({} lines)\n", f.lines) } else { format!("{rel}: {}\n", syms.join(" · ")) };
                if part.len() + line.len() > MOST_WORKED {
                    break;
                }
                part.push_str(&line);
            }
            out.push_str(&part);
        }
    }
    // The most active files (recent commits, then size).
    let mut files: Vec<(&String, &File)> = m.files.iter().filter(|(rel, _)| !touched.contains(rel)).collect();
    files.sort_by(|a, b| {
        let w = |(rel, f): &(&String, &File)| m.activity.get(*rel).copied().unwrap_or(0.0) + (f.syms.len() as f32).sqrt() / 40.0;
        w(b).total_cmp(&w(a)).then(a.0.cmp(b.0))
    });
    let room = MOST_CARD + if touched.is_empty() { 0 } else { MOST_WORKED };
    out.push_str("\nMost active files:\n");
    for (rel, f) in files.iter().take(25) {
        let line = if f.doc.is_empty() { format!("{rel} ({} lines)\n", f.lines) } else { format!("{rel} ({} lines): {}\n", f.lines, f.doc) };
        if out.len() + line.len() > room {
            break;
        }
        out.push_str(&line);
    }
    if let Some(c) = check {
        out.push_str(&format!("\nIts checks: {c}\n"));
    }
    Some(out.trim_end().to_string())
}

/// `/map`: the map as a report (what it holds, what it left out, and the card exactly as Claude
/// is given it).
pub fn report(scope: &Scope) -> Value {
    let card = card(scope, None, crate::checks::get("", &scope.cwd).as_deref());
    let shared = get(scope);
    let Ok(m) = shared.lock() else { return serde_json::json!({"title": "Project map", "status": "failed", "summary": "The map is unavailable."}) };
    let name = m.root.file_name().map_or_else(|| m.root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let defs: usize = m.files.values().map(|f| f.syms.len()).sum();
    let took = m.took.map_or(String::new(), |t| format!(", made in {:.1} s", t.as_secs_f32()));
    let mut summary = format!("{} source files and {} definitions{took}; kept in memory, nothing on disk.", thousands(m.files.len()), thousands(defs));
    let mut out = Vec::new();
    if m.vendored + m.hidden > 0 || m.capped {
        let mut parts = Vec::new();
        if m.vendored > 0 {
            parts.push(format!("{} vendored", thousands(m.vendored)));
        }
        if m.hidden > 0 {
            parts.push(format!("{} hidden (secrets, deny rules or the sandbox)", thousands(m.hidden)));
        }
        if m.capped {
            parts.push(format!("all past the first {}", thousands(MOST_FILES)));
        }
        summary.push_str(&format!(" Left out: {}.", parts.join(", ")));
    }
    if let Some(c) = &card {
        out.push(serde_json::json!({"title": format!("What Claude is given · about {} tokens", thousands(c.len() / 4)), "text": c}));
    }
    let mut files: Vec<(&String, &File)> = m.files.iter().collect();
    files.sort_by(|a, b| m.activity.get(b.0).copied().unwrap_or(0.0).total_cmp(&m.activity.get(a.0).copied().unwrap_or(0.0)).then(a.0.cmp(b.0)));
    let rows: Vec<Value> = files.iter().map(|(rel, f)| serde_json::json!([rel, f.lines, f.syms.len(), f.lang.word(), f.doc])).collect();
    out.push(serde_json::json!({"title": "Files, most active first", "columns": ["File", "Lines", "Definitions", "Language", "What it's for"], "rows": rows}));
    serde_json::json!({"title": format!("Project map · {name}"), "status": "info", "summary": summary, "sections": out})
}

/// What a conversation's tool calls worked on (`calls`: each tool's name and input).
pub fn worked<'a>(calls: impl Iterator<Item = (&'a str, &'a Value)>) -> Worked {
    let mut w = Worked::default();
    let add = |v: &mut Vec<String>, s: &str| {
        if !s.is_empty() && !v.iter().any(|x| x == s) {
            v.push(s.to_string());
        }
    };
    let words = |s: &str| s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).filter(|w| w.len() >= 3).map(|w| w.trim_matches(':').to_string()).collect::<Vec<_>>();
    for (tool, input) in calls {
        let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
        match tool {
            "Read" | "Edit" | "Write" | "MultiEdit" => add(&mut w.files, s("file_path")),
            "NotebookEdit" => add(&mut w.files, s("notebook_path")),
            "Grep" => {
                add(&mut w.files, s("path"));
                for wd in words(s("pattern")) {
                    add(&mut w.words, &wd);
                }
            }
            "Bash" => {
                for tok in s("command").split_whitespace() {
                    if tok.contains('.') && tok.contains(|c: char| c.is_alphabetic()) && !tok.starts_with('-') {
                        add(&mut w.files, tok);
                    }
                }
                for wd in words(s("command")) {
                    add(&mut w.words, &wd);
                }
            }
            TOOL => {
                for n in input["names"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    add(&mut w.files, n);
                    add(&mut w.words, n);
                    if let Some((_, leaf)) = n.rsplit_once("::") {
                        add(&mut w.words, leaf);
                    }
                }
            }
            _ => {}
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syms(text: &str, lang: Lang) -> Vec<(String, &'static str, u32, u32)> {
        let x = lex(text, lang);
        let s = match lang {
            Lang::Rust => rust(&x),
            Lang::Py => python(&x),
            _ => clike(&x, lang),
        };
        s.into_iter().map(|s| (s.full(), s.kind, s.start + 1, s.end + 1)).collect()
    }

    fn t(v: &[(&str, &'static str, u32, u32)]) -> Vec<(String, &'static str, u32, u32)> {
        v.iter().map(|(a, b, c, d)| (a.to_string(), *b, *c, *d)).collect()
    }

    #[test]
    fn rust_definitions_and_where_they_end() {
        let src = r##"//! A module.
pub const MOST: usize = 3;
static NAME: &str = "a { brace";
pub struct Map {
    files: Vec<u8>,
}
impl<'a> fmt::Display for Map<'a> {
    fn fmt(&self, f: &mut Formatter) -> Result {
        let c = '{';
        let s = r#"}}}"#;
        write!(f, "{}", '}')
    }
}
pub(crate) async fn run(x: [u8; 4]) -> u8 {
    /* { nested /* } */ } */
    x[0]
}
macro_rules! show { () => {} }
#[cfg(test)]
mod tests {
    fn a_test() {}
}
"##;
        assert_eq!(
            syms(src, Lang::Rust),
            t(&[
                ("MOST", "const", 2, 2),
                ("NAME", "static", 3, 3),
                ("Map", "struct", 4, 6),
                ("Map::fmt", "fn", 8, 12),
                ("run", "fn", 14, 17),
                ("show", "macro", 18, 18),
                ("tests", "mod", 20, 22),
                ("tests::a_test", "fn", 21, 21),
            ])
        );
    }

    #[test]
    fn c_go_js_python_and_shell_definitions() {
        let c = "#define MAX(a, b) \\\n  ((a) > (b) ? (a) : (b))\ntypedef struct node {\n  int v;\n} node_t;\nstatic int\nadd(int a,\n    int b)\n{\n  if (a) { return a; }\n  return b;\n}\nint proto(int);\nnamespace ns {\nclass Box {\n  int get() const { return 1; }\n};\nint Box::size() { return 2; }\n}\n";
        assert_eq!(syms(c, Lang::C), t(&[("MAX", "macro", 1, 2), ("node_t", "type", 3, 5), ("add", "fn", 7, 12), ("Box", "class", 15, 17), ("Box::get", "fn", 16, 16), ("Box::size", "fn", 18, 18)]));
        let go = "package x\ntype Server struct {\n\tn int\n}\nfunc (s *Server) Serve(addr string) error {\n\treturn nil\n}\nfunc main() {\n}\n";
        assert_eq!(syms(go, Lang::Go), t(&[("Server", "type", 2, 4), ("Server::Serve", "fn", 5, 7), ("main", "fn", 8, 9)]));
        let js = "export class View {\n  render(x) {\n    if (x) { draw(`${x}}`); }\n  }\n}\nconst go = async (a) => {\n  a.then(function() {});\n};\nexport default function main() {}\n";
        assert_eq!(syms(js, Lang::Js), t(&[("View", "class", 1, 5), ("View::render", "fn", 2, 4), ("go", "fn", 6, 8), ("main", "fn", 9, 9)]));
        let py = "class Shop:\n    \"\"\"A shop. def nope():\"\"\"\n    def buy(self):\n        return 1\n\n    async def sell(self):\n        pass\ndef main():\n    pass\n";
        assert_eq!(syms(py, Lang::Py), t(&[("Shop", "class", 1, 7), ("Shop::buy", "def", 3, 4), ("Shop::sell", "def", 6, 7), ("main", "def", 8, 9)]));
        let sh = "# x {\nbuild() {\n  echo \"}\"\n}\nfunction clean {\n  rm -f x\n}\n";
        assert_eq!(syms(sh, Lang::Sh), t(&[("build", "fn", 2, 4), ("clean", "fn", 5, 7)]));
    }

    #[test]
    fn deny_rules_and_secrets_keep_files_out() {
        let root = Path::new("/p");
        let rules = vec!["./.env".to_string(), "secrets/**".to_string(), "src/private/*.rs".to_string(), "*.key".to_string()];
        assert!(denied(&rules, root, ".env") && denied(&rules, root, "secrets/a/b.rs") && denied(&rules, root, "src/private/x.rs") && denied(&rules, root, "a/b/c.key"));
        assert!(!denied(&rules, root, "src/main.rs") && !denied(&rules, root, "src/private/deep/x.rs"));
        assert!(secret(".env.local") && secret("conf/secrets/x.py") && secret("src/aws_credentials.py") && !secret("src/main.rs"));
        assert!(glob("**/*.rs", "a/b.rs") && glob("**/*.rs", "b.rs") && !glob("*.rs", "a/b.rs"));
    }

    #[test]
    fn lookup_answers_names_and_files_and_the_card_says_what_was_worked_on() {
        let dir = std::env::temp_dir().join(format!("crud-codemap-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "//! The library.\npub struct Pane;\nimpl Pane {\n    pub fn new() -> Pane {\n        Pane\n    }\n}\nfn helper() {}\n").unwrap();
        std::fs::write(dir.join("src/other.rs"), "struct Tab;\nimpl Tab {\n    fn new() -> Tab { Tab }\n}\n").unwrap();
        std::fs::write(dir.join(".env"), "KEY=1\n").unwrap();
        let scope = Scope { account: "t".into(), config_dir: dir.join("none"), cwd: dir.clone(), sandbox: None, sees: Arc::new(|_| true) };
        let (a, err) = lookup(&serde_json::json!({"names": ["Pane::new", "helper", "new", "src/lib.rs", "nothing"]}), &scope);
        assert!(!err);
        assert!(a.contains("fn Pane::new · src/lib.rs:4-6\n    pub fn new() -> Pane {\n        Pane\n    }\n"), "{a}");
        assert!(a.contains("fn helper · src/lib.rs:8-8\nfn helper() {}\n"), "{a}");
        assert!(a.contains("fn Tab::new · src/other.rs:3-3"), "both short ones shown: {a}");
        assert!(a.contains("src/lib.rs · 8 lines · The library.\n  2 struct Pane\n  4 fn Pane::new\n  8 fn helper\n"), "{a}");
        assert!(a.contains("nothing: no definition of it"), "{a}");
        // A change is seen at the next use.
        std::fs::write(dir.join("src/lib.rs"), "//! The library.\n\nfn helper() {}\n").unwrap();
        let (a, _) = lookup(&serde_json::json!({"names": ["helper"]}), &scope);
        assert!(a.contains("src/lib.rs:3-3"), "{a}");
        let calls = [("Read", serde_json::json!({"file_path": dir.join("src/other.rs").to_string_lossy()})), ("Bash", serde_json::json!({"command": "grep -n 'fn new' src/other.rs"}))];
        let w = worked(calls.iter().map(|(t, v)| (*t, v)));
        let c = card(&scope, Some(&w), Some("cargo test")).unwrap();
        assert!(c.contains("2 source files: Rust 2"), "{c}");
        assert!(c.contains("Before the compaction you worked in (where things are now):\nsrc/other.rs: Tab::new 3-3\n"), "{c}");
        assert!(c.contains("Most active files:\nsrc/lib.rs (3 lines): The library.\n"), "{c}");
        assert!(c.ends_with("Its checks: cargo test") && !c.contains(".env"), "{c}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
