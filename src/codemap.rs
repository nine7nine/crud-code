//! Project memory, first part: a map of a project's files, for `lookup` and for the card Claude
//! is given at a conversation's first prompt and after each compaction (so it needn't grep its
//! way back to where things are). The map holds each source file's definitions (where each
//! starts and ends, and what it's inside), the other text files' parts (a document's headings, a
//! config's sections and keys, a Makefile's targets, a patch's files) and what each says it's for,
//! and which files recent commits touched. It's worked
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
/// Said by each prompt (the card says it at the start): left to itself, Claude keeps to grep and
/// sed, but told by the prompt, it uses lookup.
pub const REMINDER: &str =
    "Crud-Code: `lookup` answers names, files, file#part and patterns (*midi*, src/net/*) in one call, with their code or outlines: use it before grep, sed or find to find code or read definitions.";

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
/// A pattern's answer at most (about two thousand tokens): past that, it says to narrow it.
const MOST_PATTERN: usize = 8_000;
const MOST_BODY: usize = 80;
/// The card's size at most (about a thousand tokens), and with what was worked on.
const MOST_CARD: usize = 4_000;
const MOST_WORKED: usize = 2_400;

pub fn definition() -> Value {
    serde_json::json!({
        "name": NAME,
        "description": "Where things are in this project and their code, from Crud-Code's map of it (kept on this computer, current as files change). Several names in one call: a symbol (Session::mcp, mcp, MAX_ROWS) gets its file, lines and code; a file (src/ui.rs, README.md, Cargo.toml) gets its size, what it's for and its outline (a document's headings, a config's sections); a part of one (README.md#Install, src/ui.rs#render) gets its text; a pattern with * (*midi*, jack_port_*) gets every file and definition it names, and a folder's (src/net/*) its files with what's in each, for finding the code on a subject. A path in another project (~/Github/other/src/*, or its folder for an overview) is answered from that project's map. Use it before grep, sed or find to find code or read definitions; it doesn't search what code says (grep does).",
        "inputSchema": {
            "type": "object",
            "properties": {"names": {"type": "array", "items": {"type": "string"}, "description": "Symbols, files or patterns."}},
            "required": ["names"]
        }
    })
}

pub fn map_definition() -> Value {
    serde_json::json!({
        "name": MAP_COMMAND,
        "description": "Show Crud-Code's map of a project in a panel: its files, most active first, with what each is for, what was left out, and the card you're given. Use it when the user wants to see a project's map; you get a one-line summary back.",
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

/// What a conversation worked on since its last compaction: files (as its tools named them, the
/// latest first), names it looked for, what it changed (a file and a line of the new text) and
/// where it read (a file and a line).
#[derive(Clone, Debug, Default)]
pub struct Worked {
    pub files: Vec<String>,
    pub words: Vec<String>,
    pub edits: Vec<(String, String)>,
    pub reads: Vec<(String, u32)>,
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
    Md,
    Conf,
    Yaml,
    Json,
    Make,
    Cmake,
    Patch,
    Text,
}

/// Files that aren't text, or are text no one reads (locks, minified, generated maps): left out
/// unread.
const NOT_TEXT: [&str; 42] = [
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "tif", "tiff", "svg", "psd", "xcf", "ttf", "otf", "woff", "woff2", "pdf", "zip", "gz", "xz", "zst", "bz2", "7z", "tar", "so", "a", "o", "dll",
    "exe", "bin", "wasm", "spv", "mp3", "ogg", "wav", "flac", "mp4", "webm", "mkv", "mov", "lock", "map",
];
const NOT_READ: [&str; 6] = ["package-lock.json", "pnpm-lock.yaml", "go.sum", "Pipfile.lock", "npm-shrinkwrap.json", ".SRCINFO"];

impl Lang {
    fn of(path: &str) -> Option<Lang> {
        let name = path.rsplit('/').next().unwrap_or(path);
        if NOT_READ.contains(&name) || name.contains(".min.") {
            return None;
        }
        match name {
            "PKGBUILD" | "APKBUILD" | "configure" => return Some(Lang::Sh),
            "Makefile" | "GNUmakefile" | "makefile" => return Some(Lang::Make),
            "CMakeLists.txt" => return Some(Lang::Cmake),
            "wscript" | "SConstruct" | "SConscript" => return Some(Lang::Py),
            _ => {}
        }
        let Some((_, ext)) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) else { return Some(Lang::Text) };
        let ext = ext.to_ascii_lowercase();
        if NOT_TEXT.contains(&ext.as_str()) {
            return None;
        }
        Some(match ext.as_str() {
            "rs" => Lang::Rust,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ino" | "java" | "kt" | "kts" | "cs" | "swift" | "scala" | "dart" | "m" | "mm" | "glsl" | "vert" | "frag" | "comp" | "geom"
            | "hlsl" | "wgsl" => Lang::C,
            "go" => Lang::Go,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::Js,
            "py" | "pyi" => Lang::Py,
            "sh" | "bash" | "zsh" | "install" => Lang::Sh,
            "ps1" | "psm1" => Lang::Ps,
            "md" | "markdown" => Lang::Md,
            "toml" | "ini" | "cfg" | "conf" | "desktop" | "service" | "socket" | "timer" | "target" | "editorconfig" => Lang::Conf,
            "yml" | "yaml" => Lang::Yaml,
            "json" | "jsonc" => Lang::Json,
            "mk" | "mak" => Lang::Make,
            "cmake" => Lang::Cmake,
            "patch" | "diff" => Lang::Patch,
            _ => Lang::Text,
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
            Lang::Md => "Markdown",
            Lang::Conf => "config",
            Lang::Yaml => "YAML",
            Lang::Json => "JSON",
            Lang::Make => "Makefile",
            Lang::Cmake => "CMake",
            Lang::Patch => "patch",
            Lang::Text => "text",
        }
    }
    /// Code (lexed, its definitions found), not a document, a config or other text.
    fn code(self) -> bool {
        matches!(self, Lang::Rust | Lang::C | Lang::Go | Lang::Js | Lang::Py | Lang::Sh | Lang::Ps)
    }
}

/// A part of a document or config rather than a definition in code.
fn doc_kind(kind: &str) -> bool {
    kind.starts_with('#') || matches!(kind, "section" | "key" | "target" | "file")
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
    /// As it's shown: a heading or a section by its own name (its level says where it is).
    fn shown(&self) -> String {
        if doc_kind(self.kind) { self.name.clone() } else { self.full() }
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
    /// Vendored folders mapped all the same: those the project's own commits change (a fork it
    /// keeps), and those a map was asked for from inside.
    forks: Vec<String>,
    asked: Vec<String>,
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
                forks: Vec::new(),
                asked: Vec::new(),
            };
            (Arc::new(Mutex::new(m)), Instant::now())
        });
        e.1 = Instant::now();
        e.0.clone()
    };
    if let Ok(mut m) = shared.lock() {
        let t = Instant::now();
        // Asked from inside a vendored folder: that one is mapped too.
        let inside = scope.cwd.strip_prefix(&m.root).ok().and_then(|r| vendored_root(&format!("{}/-", r.display())));
        if let Some(v) = inside.filter(|v| !m.asked.contains(v)) {
            m.asked.push(v);
            m.listed = None;
        }
        m.refresh(scope);
        m.took.get_or_insert(t.elapsed());
    }
    shared
}

/// Whether the project `scope` is in has anything mapped (brought up to date).
pub fn mapped(scope: &Scope) -> bool {
    get(scope).lock().is_ok_and(|m| !m.files.is_empty())
}

/// Builds the map ahead of the first prompt (off the window's thread).
pub fn warm(scope: Scope) {
    std::thread::spawn(move || {
        get(&scope);
    });
}

impl Map {
    fn refresh(&mut self, scope: &Scope) {
        self.read_log(scope);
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
    }

    /// The project's source files: git's (tracked, and new ones it doesn't ignore), else a walk.
    fn list(&mut self, scope: &Scope) {
        self.listed = Some(Instant::now());
        let git = crate::packages::command("git", &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], scope.sandbox.as_deref(), Some(&self.root), 20, &[], false);
        let mut all: Vec<String> = match git {
            Ok((out, _, true)) => out.split('\0').filter(|p| !p.is_empty()).map(String::from).collect(),
            _ => walk(&self.root),
        };
        // (Dot folders are tools' own, but for CI's.)
        all.retain(|p| Lang::of(p).is_some() && !p.split('/').any(|c| c.starts_with('.') && !matches!(c, ".github" | ".gitlab" | ".forgejo" | ".gitea" | ".circleci")));
        let n = all.len();
        all.retain(|p| vendored_root(p).is_none_or(|v| self.forks.contains(&v) || self.asked.contains(&v)));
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
        let mut forks: HashMap<String, u32> = HashMap::new();
        for (k, commit) in out.split('\u{1}').filter(|c| !c.trim().is_empty()).enumerate() {
            let files: Vec<&str> = commit.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            // (One touching half the tree says nothing about what goes together; it's mostly an
            // import.)
            if files.len() > 30 {
                continue;
            }
            let mut touched: Vec<String> = files.iter().filter_map(|f| vendored_root(f)).collect();
            touched.dedup();
            for v in touched {
                *forks.entry(v).or_default() += 1;
            }
            for f in files {
                *self.activity.entry(f.to_string()).or_default() += 1.0 / (1.0 + k as f32 / 20.0);
            }
        }
        let mut forks: Vec<String> = forks.into_iter().filter(|f| f.1 >= FORK_COMMITS).map(|f| f.0).collect();
        forks.sort();
        if forks != self.forks {
            self.forks = forks;
            self.listed = None;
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

/// A file read and its definitions (or parts) found.
fn read_file(path: &Path, rel: &str, size: u64, mtime: Option<SystemTime>) -> Option<File> {
    let mut lang = Lang::of(rel)?;
    if size > MOST_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    // A script without an extension: what its #! says it is.
    if lang == Lang::Text
        && let Some(bang) = text.lines().next().and_then(|l| l.strip_prefix("#!"))
    {
        if bang.contains("python") {
            lang = Lang::Py;
        } else if ["sh", "bash", "zsh", "dash"].iter().any(|s| bang.split(['/', ' ']).any(|w| w == *s)) {
            lang = Lang::Sh;
        } else if bang.contains("pwsh") {
            lang = Lang::Ps;
        }
    }
    if !lang.code() {
        let syms = parts(&text, lang);
        return Some(File { size, mtime, lang, lines: text.lines().count() as u32, doc: doc_text(&text, lang), syms });
    }
    let lex = lex(&text, lang);
    let syms = match lang {
        Lang::Rust => rust(&lex),
        Lang::Py => python(&lex),
        _ => clike(&lex, lang, matches!(rel.rsplit_once('.').map(|e| e.1), Some("h" | "hpp" | "hh" | "hxx"))),
    };
    Some(File { size, mtime, lang, lines: lex.clean.len() as u32, doc: doc_line(&text), syms })
}

/// What a document or other text file says it's for: a document's first heading (else its first
/// line of text), a config's first comment, other text's first line.
fn doc_text(text: &str, lang: Lang) -> String {
    let first = || {
        text.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("---") && !l.starts_with("<") && !l.starts_with("[![") && !l.starts_with("#!"))
            .map_or(String::new(), |l| cut(l.trim_start_matches(['#', ' ']), 110))
    };
    match lang {
        Lang::Md => text.lines().find_map(|l| l.strip_prefix('#').map(|h| cut(h.trim_start_matches('#').trim(), 110))).filter(|h| !h.is_empty()).unwrap_or_else(first),
        Lang::Text => first(),
        Lang::Json | Lang::Patch => String::new(),
        _ => doc_line(text),
    }
}

/// A document's or config's parts: headings (each to the next as high), sections, top keys (and
/// a workflow's jobs), Makefile targets, CMake functions, the files a patch changes.
fn parts(text: &str, lang: Lang) -> Vec<Sym> {
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    let mut out: Vec<Sym> = Vec::new();
    // Each part to the line before the next at its level or higher, its blank lines after it left out.
    let close = |out: &mut Vec<Sym>, level: &dyn Fn(&Sym) -> usize| {
        for k in 0..out.len() {
            let l = level(&out[k]);
            let next = out[k + 1..].iter().find(|s| level(s) <= l).map_or(n, |s| s.start as usize);
            let end = (out[k].start as usize..next).rev().find(|&j| !lines[j].trim().is_empty()).unwrap_or(out[k].start as usize);
            out[k].end = end as u32;
        }
    };
    match lang {
        Lang::Md => {
            const LEVELS: [&str; 6] = ["#", "##", "###", "####", "#####", "######"];
            let mut fence: Option<&str> = None;
            let mut open: Vec<(usize, String)> = Vec::new();
            for (i, l) in lines.iter().enumerate() {
                let t = l.trim_start();
                if let Some(f) = fence {
                    if t.starts_with(f) {
                        fence = None;
                    }
                    continue;
                }
                if t.starts_with("```") || t.starts_with("~~~") {
                    fence = Some(&t[..3]);
                    continue;
                }
                let hashes = l.chars().take_while(|&c| c == '#').count();
                let Some(title) = l.get(hashes..).filter(|r| (1..=6).contains(&hashes) && r.starts_with(' ')) else { continue };
                let title = title.trim().trim_end_matches('#').trim();
                if title.is_empty() {
                    continue;
                }
                while open.last().is_some_and(|o| o.0 >= hashes) {
                    open.pop();
                }
                out.push(Sym { name: cut(title, 80), parent: open.last().map(|o| o.1.clone()), kind: LEVELS[hashes - 1], start: i as u32, end: i as u32 });
                open.push((hashes, cut(title, 80)));
            }
            close(&mut out, &|s| s.kind.len());
        }
        Lang::Conf => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(name) = l.strip_prefix('[').and_then(|r| r.trim_start_matches('[').split(']').next()).map(str::trim).filter(|n| !n.is_empty()) {
                    out.push(Sym { name: name.to_string(), parent: None, kind: "section", start: i as u32, end: i as u32 });
                }
            }
            close(&mut out, &|_| 0);
        }
        Lang::Yaml => {
            // Top keys; a workflow's jobs and a compose file's services under theirs.
            let mut top: Option<String> = None;
            for (i, l) in lines.iter().enumerate() {
                let key = |l: &str| l.split_once(':').map(|(k, _)| k.trim().trim_matches(['"', '\'']).to_string()).filter(|k| !k.is_empty() && !k.contains(' ') && !k.starts_with(['#', '-']));
                if !l.starts_with([' ', '\t', '#', '-']) && !l.trim().is_empty() {
                    top = key(l);
                    if let Some(k) = &top {
                        out.push(Sym { name: k.clone(), parent: None, kind: "key", start: i as u32, end: i as u32 });
                    }
                } else if let Some(t) = top.as_deref().filter(|t| matches!(*t, "jobs" | "services"))
                    && l.starts_with("  ")
                    && !l.starts_with("   ")
                    && let Some(k) = key(l)
                {
                    out.push(Sym { name: k, parent: Some(t.to_string()), kind: "key", start: i as u32, end: i as u32 });
                }
            }
            close(&mut out, &|s| usize::from(s.parent.is_some()));
        }
        Lang::Json => {
            // Top keys: a string at depth one followed by a colon.
            let (mut depth, mut i) = (0i32, 0usize);
            let mut key: Option<(String, usize)> = None;
            let mut chars = text.chars().peekable();
            let mut s = String::new();
            let mut in_str = false;
            while let Some(c) = chars.next() {
                if c == '\n' {
                    i += 1;
                }
                if in_str {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' => {
                            in_str = false;
                            if depth == 1 {
                                key = Some((std::mem::take(&mut s), i));
                            }
                        }
                        _ if depth == 1 => s.push(c),
                        _ => {}
                    }
                    continue;
                }
                match c {
                    '"' => {
                        in_str = true;
                        s.clear();
                    }
                    '{' | '[' => depth += 1,
                    '}' | ']' => depth -= 1,
                    ':' if depth == 1 => {
                        if let Some((k, at)) = key.take() {
                            out.push(Sym { name: cut(&k, 80), parent: None, kind: "key", start: at as u32, end: at as u32 });
                        }
                    }
                    c if !c.is_whitespace() => key = None,
                    _ => {}
                }
            }
            close(&mut out, &|_| 0);
        }
        Lang::Make => {
            for (i, l) in lines.iter().enumerate() {
                if l.starts_with(['\t', ' ', '#', '.']) {
                    continue;
                }
                let Some((head, rest)) = l.split_once(':') else { continue };
                if rest.starts_with('=') || head.contains('=') || head.trim().is_empty() || head.contains('$') {
                    continue;
                }
                let mut end = i;
                while end + 1 < n && lines[end + 1].starts_with('\t') {
                    end += 1;
                }
                for target in head.split_whitespace() {
                    out.push(Sym { name: target.to_string(), parent: None, kind: "target", start: i as u32, end: end as u32 });
                }
            }
        }
        Lang::Cmake => {
            for (i, l) in lines.iter().enumerate() {
                let t = l.trim_start().to_ascii_lowercase();
                let Some(r) = t.strip_prefix("function").or_else(|| t.strip_prefix("macro")) else { continue };
                let Some(lower) = r.trim_start().strip_prefix('(').and_then(ident) else { continue };
                // (As written, not lowercased.)
                let lt = l.trim_start();
                let name = t.find(lower).and_then(|k| lt.get(k..k + lower.len())).unwrap_or(lower).to_string();
                let end = (i + 1..n).find(|&j| lines[j].trim_start().to_ascii_lowercase().starts_with("end")).unwrap_or(i);
                out.push(Sym { name, parent: None, kind: "fn", start: i as u32, end: end as u32 });
            }
        }
        Lang::Patch => {
            for (i, l) in lines.iter().enumerate() {
                if let Some(r) = l.strip_prefix("diff --git ") {
                    let file = r.rsplit_once(" b/").map_or(r, |(_, b)| b);
                    out.push(Sym { name: file.to_string(), parent: None, kind: "file", start: i as u32, end: i as u32 });
                }
            }
            close(&mut out, &|_| 0);
        }
        _ => {}
    }
    out
}

/// Folders a walk (a project without git) leaves out: built and installed things.
const SKIP: [&str; 6] = ["target", "build", "dist", "out", "venv", "__pycache__"];
/// Others' code kept in a project (in git too): not the project's own, so not mapped, unless
/// this many of its recent commits change it (it's a fork the project keeps).
const VENDORED: [&str; 8] = ["third_party", "thirdparty", "3rdparty", "vendor", "vendored", "external", "node_modules", "deps"];
const FORK_COMMITS: u32 = 3;

/// The vendored folder a path is in (`third_party/cranelift`), if it's in one.
fn vendored_root(rel: &str) -> Option<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let k = parts.iter().take(parts.len().saturating_sub(1)).position(|c| VENDORED.contains(c))?;
    Some(parts[..(k + 2).min(parts.len())].join("/"))
}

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
    // What it's inside (an impl's type, a trait, a module), the depth in it, and its last line.
    let mut stack: Vec<(Option<String>, i32, usize)> = Vec::new();
    for i in 0..x.clean.len() {
        while stack.last().is_some_and(|c| i > c.2) {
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
                let (end, body) = body_end(x, i);
                if body {
                    stack.push((Some(impl_type(rest)), x.d0[i] + 1, end));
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
            stack.push((Some(name.to_string()), x.d0[i] + 1, end));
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

fn clike(x: &Lexed, lang: Lang, header: bool) -> Vec<Sym> {
    let mut out = Vec::new();
    // What it's inside: a class's name (none for a namespace or extern "C"), the depth in it, and
    // its last line.
    let mut stack: Vec<(Option<String>, i32, usize)> = Vec::new();
    let n = x.clean.len();
    let mut i = 0;
    while i < n {
        while stack.last().is_some_and(|c| i > c.2) {
            stack.pop();
        }
        let inner = stack.last().map_or(0, |c| c.1);
        let raw = x.clean[i].trim();
        let parent = stack.iter().rev().find_map(|c| c.0.clone());
        // C's macros, at any depth (a header's include guard isn't one).
        if lang == Lang::C
            && let Some(r) = raw.strip_prefix('#').map(str::trim_start).and_then(|r| r.strip_prefix("define"))
        {
            if let Some(name) = ident(r) {
                let bare = r.trim_start()[name.len()..].trim().is_empty();
                let before = (0..i).rev().map(|k| x.clean[k].trim()).find(|l| !l.is_empty());
                let guard = bare && before.and_then(|l| l.strip_prefix('#')).and_then(|l| l.trim_start().strip_prefix("ifndef")).is_some_and(|l| l.trim() == name);
                let mut end = i;
                while end + 1 < n && x.clean[end].trim_end().ends_with('\\') {
                    end += 1;
                }
                if !guard {
                    out.push(Sym { name: name.to_string(), parent: None, kind: "macro", start: i as u32, end: end as u32 });
                }
                // (Its lines go on past a backslash: they're its own.)
                i = end;
            }
            i += 1;
            continue;
        }
        if x.d0[i] != inner || raw.is_empty() || raw.starts_with(['}', '#', '@', '[']) {
            i += 1;
            continue;
        }
        // extern "C" { … }: what's in it is as if it weren't.
        if lang == Lang::C && raw.starts_with("extern \"\"") {
            let (end, body) = body_end(x, i);
            if body {
                stack.push((None, x.d0[i] + 1, end));
            }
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
        // typedef … name;  (a typedef with a body is named after its closing brace)
        let typedef_name = || {
            let (end, body) = body_end(x, i);
            let tail = if body { x.clean[end].rsplit('}').next().unwrap_or("") } else { x.clean[end].as_str() };
            let nm = tail.split(|c: char| !(c.is_alphanumeric() || c == '_')).rfind(|w| !w.is_empty() && ident(w).is_some());
            nm.map(|nm| (nm.to_string(), "type", None, false))
        };
        let found: Option<(String, &'static str, Option<String>, bool)> = match kw {
            "class" | "struct" | "union" | "enum" | "interface" | "namespace" | "record" | "trait" | "object" if !sh_fn => {
                let kind = match kw {
                    "namespace" => "namespace",
                    "class" | "record" | "object" => "class",
                    "struct" => "struct",
                    "union" => "union",
                    "enum" => "enum",
                    _ => "interface",
                };
                match head(strip_words(rest, &["class", "struct"])) {
                    Head::Named(name) => Some((name, kind, None, true)),
                    // struct foo *make(void) { … }: a function.
                    Head::Function => function_name(t).map(|(nm, owner)| (nm, "fn", owner, false)),
                    Head::Variable if typedef => typedef_name(),
                    Head::Variable => None,
                }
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
            _ if typedef => typedef_name(),
            _ => function_name(t).map(|(nm, owner)| (nm, "fn", owner, false)),
        };
        let Some((name, kind, owner, container)) = found else {
            i += 1;
            continue;
        };
        let (end, body) = body_end(x, i);
        // A function or class without a body is a declaration (or a variable): not a definition,
        // but a header's functions are its API.
        let decl = !body && kind == "fn" && header && !macro_like(&name);
        if !decl && !body && (kind == "fn" && lang != Lang::Go || container) && !(kind == "fn" && lang == Lang::Js) {
            i += 1;
            continue;
        }
        if container {
            stack.push(((kind != "namespace").then(|| name.clone()).filter(|n| !n.is_empty()), x.d0[i] + 1, end));
        }
        // typedef struct tag { … } name;  is known by its name.
        let after = if typedef && body { x.clean[end].rsplit('}').next().and_then(|t| t.split(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty())) } else { None };
        let (name, kind) = match after {
            Some(a) => (a.to_string(), "type"),
            None if decl => (name, "decl"),
            None => (name, kind),
        };
        // A return type (or `Class::`) on a line of its own above the name is part of it.
        let above = (i > 0 && x.d0[i - 1] == inner && matches!(kind, "fn" | "decl")).then(|| x.clean[i - 1].trim());
        let class = above.and_then(|p| p.strip_suffix("::")).and_then(|p| p.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next()).filter(|w| !w.is_empty() && owner.is_none());
        let start = i - usize::from(class.is_some() || above.is_some_and(type_line));
        if !name.is_empty() && kind != "namespace" {
            out.push(Sym { name, parent: owner.or(class.map(String::from)).or(parent), kind, start: start as u32, end: end as u32 });
        }
        // (A function's head can go on over lines, a base class's constructor called on one.)
        i = if container { i + 1 } else { end.max(i) + 1 };
    }
    out
}

/// What a class-like keyword is followed by: a name, or (it's a type in front of one) a function
/// or a variable.
enum Head {
    Named(String),
    Function,
    Variable,
}

fn head(r: &str) -> Head {
    let mut chain: Vec<&str> = Vec::new();
    let mut r = r.trim_start();
    loop {
        // Attributes: passed over.
        if let Some(a) = ["__attribute__", "__declspec", "alignas"].iter().find_map(|w| r.strip_prefix(w)) {
            r = past_parens(a);
            continue;
        }
        if let Some(a) = r.strip_prefix("[[") {
            r = a.split_once("]]").map_or("", |(_, b)| b).trim_start();
            continue;
        }
        let Some(w) = ident(r) else { break };
        if !chain.is_empty() && matches!(w, "extends" | "implements" | "where" | "final" | "sealed") {
            break;
        }
        chain.push(w);
        r = r[w.len()..].trim_start();
    }
    // (struct SERVER_EXPORT Buffer: the last word before what follows is its name.)
    match r.chars().next() {
        Some('*' | '&') => Head::Function,
        Some('(') if chain.len() >= 2 => Head::Function,
        Some('=' | '[') => Head::Variable,
        Some(';' | ',') if chain.len() >= 2 => Head::Variable,
        _ => Head::Named(chain.last().map_or_else(String::new, |s| s.to_string())),
    }
}

fn past_parens(s: &str) -> &str {
    let s = s.trim_start();
    if !s.starts_with('(') {
        return s;
    }
    let mut d = 0;
    for (k, ch) in s.char_indices() {
        match ch {
            '(' => d += 1,
            ')' => {
                d -= 1;
                if d == 0 {
                    return s[k + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    ""
}

/// A macro's name (all capitals): a call of one isn't a declaration.
fn macro_like(name: &str) -> bool {
    name.len() > 1 && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// A line that's only a type (or words in front of one): `static int`, `SERVER_EXPORT void*`.
fn type_line(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty() && !t.ends_with(':') && t.chars().all(|c| c.is_alphanumeric() || " _*&:<>".contains(c)) && !NOT_NAMES.iter().any(|w| t.split_whitespace().any(|x| x == *w))
}

/// A C-like function definition's name (and its class, for `Class::name`), from its line.
fn function_name(t: &str) -> Option<(String, Option<String>)> {
    let open = t.find('(')?;
    // void (*callback)(int): a pointer to one.
    if t[open + 1..].trim_start().starts_with(['*', '^']) {
        return None;
    }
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
pub fn lookup(input: &Value, scope: &Scope, places: &[String]) -> (String, bool) {
    let names: Vec<String> = match &input["names"] {
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        Value::String(s) => s.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        return ("`names` lists symbols or files.".into(), true);
    }
    let here = get(scope);
    // Names and files first: a pattern's answer can be long.
    let mut names = names;
    names.truncate(20);
    names.sort_by_key(|n| n.contains(['*', '?']));
    let mut out = String::new();
    let mut others: Option<Vec<Scope>> = None;
    for name in &names {
        if out.len() > MOST_ANSWER {
            out.push_str(&format!("… ({name} and the rest: ask again)\n"));
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        // A path in another project (~/Github/other/src/*) is answered from that one's map.
        let (shared, asked) = match elsewhere(name, scope) {
            // (This project's own, named by its path.)
            Some((other, rel)) if other.cwd == root_of(scope) && !rel.is_empty() => (here.clone(), rel),
            Some((other, rel)) => {
                out.push_str(&format!("{name} · in {}:\n", other.cwd.display()));
                if rel.is_empty() {
                    out.push_str(&card(&other, None, None).unwrap_or_else(|| "nothing mapped there.".into()));
                    out.push('\n');
                    continue;
                }
                (get(&other), rel)
            }
            None => (here.clone(), name.clone()),
        };
        let mut said = String::new();
        let found = match shared.lock() {
            Ok(m) => answer(&m, &asked, &mut said),
            Err(_) => return ("The map is unavailable.".into(), true),
        };
        // Not in this project: the other projects this conversation has named by their paths
        // (the code it's about often lives in another repository than the tab's folder).
        if !found && !name.starts_with(['/', '~']) {
            let others = others.get_or_insert_with(|| other_projects(scope, places));
            let there = others.iter().find_map(|o| {
                let mut s = String::new();
                let m = get(o);
                let m = m.lock().ok()?;
                answer(&m, name, &mut s).then(|| format!("{name} · not in this project; in {}:\n{s}", o.cwd.display()))
            });
            if let Some(t) = there {
                said = t;
            }
        }
        out.push_str(&said);
    }
    (out.trim_end().to_string(), false)
}

/// A name with a path (~/Github/other/Cargo.toml, /p/other/src/*, or a project's folder): the
/// project it's in, as a scope of its own (a repository the tab may see), and the name as that
/// project's map has it (empty for the project itself).
fn elsewhere(name: &str, scope: &Scope) -> Option<(Scope, String)> {
    if !name.starts_with(['/', '~']) {
        return None;
    }
    let (path, part) = name.split_once('#').map_or((name, None), |(p, q)| (p, Some(q)));
    // The longest folder it starts with.
    let mut cut = path.find(['*', '?']).map_or(path.len(), |i| path[..i].rfind('/').unwrap_or(0));
    let dir = loop {
        let head = path[..cut].trim_end_matches('/');
        if head.is_empty() || head == "~" {
            return None;
        }
        if let Some(d) = crate::browse::on_disk(head).filter(|d| d.is_dir()) {
            break d;
        }
        cut = head.rfind('/')?;
    };
    if !(scope.sees)(&dir) {
        return None;
    }
    let root = root_of(&Scope { cwd: dir.clone(), ..scope.clone() });
    if !root.join(".git").exists() {
        return None;
    }
    let inside = dir.strip_prefix(&root).ok()?.to_string_lossy().into_owned();
    let mut rel = [inside.as_str(), path[cut..].trim_matches('/')].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/");
    if let Some(q) = part {
        rel = format!("{rel}#{q}");
    }
    Some((Scope { cwd: root, ..scope.clone() }, rel))
}

/// What lookup says of a name; false when nothing was found.
fn answer(m: &Map, name: &str, out: &mut String) -> bool {
    if let Some(rel) = m.rel(name) {
        outline(m, &rel, out);
        return true;
    }
    if name.contains(['*', '?']) {
        return matching(m, name, out);
    }
    // README.md#Install, src/ui.rs#render: a part of one file.
    if let Some((f, part)) = name.split_once('#')
        && let Some(rel) = m.rel(f)
    {
        let file = &m.files[&rel];
        let hits: Vec<&Sym> = file.syms.iter().filter(|s| s.name.eq_ignore_ascii_case(part.trim()) || s.full().eq_ignore_ascii_case(part.trim())).collect();
        if hits.is_empty() {
            out.push_str(&format!("{name}: nothing in {rel} is called that; its outline:\n"));
            outline(m, &rel, out);
            return true;
        }
        for s in hits.into_iter().take(3) {
            code(m, &rel, s, out);
        }
        return true;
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
        .filter(|(rel, s)| {
            // Type::name, or module::name (a file's stem).
            parent.is_none_or(|p| {
                s.parent.as_deref().is_some_and(|q| q.eq_ignore_ascii_case(p)) || rel.rsplit('/').next().and_then(|f| f.split('.').next()).is_some_and(|stem| stem.eq_ignore_ascii_case(p))
            })
        })
        .collect();
    // The exact case first, then not tests, definitions before declarations, then the shorter
    // path.
    hits.sort_by_key(|(rel, s)| (s.name != leaf, s.test(), doc_kind(s.kind), s.kind == "decl", rel.len(), s.start));
    if hits.iter().any(|(_, s)| s.name == leaf) {
        hits.retain(|(_, s)| s.name == leaf);
    }
    // A header's declaration doesn't stand in the way of its definition's code: it's named
    // after it. Overloads named in full (Type::name) can't be named any closer, so their code
    // comes whole when it isn't long.
    let (defs, decls): (Vec<_>, Vec<_>) = hits.iter().partition(|(_, s)| s.kind != "decl");
    let shown = if defs.is_empty() { &decls } else { &defs };
    let lines: u32 = shown.iter().map(|(_, s)| s.end - s.start + 1).sum();
    let short = shown.iter().all(|(_, s)| s.end - s.start < 30) || parent.is_some() && lines <= 200;
    match shown.len() {
        0 => {
            let more = if m.capped { " (the map holds this project's first 20,000 files)" } else { "" };
            out.push_str(&format!("{name}: no definition of it in this project's files{more}; grep finds its uses.\n"));
            near(m, leaf, out);
            return false;
        }
        n if n == 1 || n <= 3 && short => {
            for (rel, s) in shown {
                code(m, rel, s, out);
            }
            if !defs.is_empty() && !decls.is_empty() {
                let at: Vec<String> = decls.iter().map(|(rel, s)| format!("{rel}:{}", s.start + 1)).collect();
                out.push_str(&format!("(declared at {})\n", at.join(", ")));
            }
        }
        _ => {
            let k = hits.len();
            let pick = if parent.is_some() {
                format!(" (file#{leaf} gives one file's)")
            } else if hits.iter().any(|(_, s)| s.parent.is_some()) {
                format!(" (name one as Parent::{leaf} for its code)")
            } else {
                String::new()
            };
            out.push_str(&format!("{name}: {k} definitions{pick}\n"));
            for (rel, s) in hits.iter().take(15) {
                out.push_str(&format!("  {} {} {rel}:{}-{}\n", s.kind, s.full(), s.start + 1, s.end + 1));
            }
            if k > 15 {
                out.push_str(&format!("  … {} more\n", k - 15));
            }
        }
    }
    true
}

/// Names like one not found, the closest first: the same but for case, `_` or `-`
/// (get_buffer for GetBuffer), then names holding it or held in it.
fn near(m: &Map, leaf: &str, out: &mut String) {
    let norm = |s: &str| s.to_lowercase().replace(['_', '-'], "");
    let q = norm(leaf);
    if q.len() < 3 {
        return;
    }
    let mut close: Vec<(bool, usize, &str)> = m
        .names
        .keys()
        .filter_map(|k| {
            let n = norm(k);
            (n == q || n.contains(&q) || n.len() >= 4 && n.len() * 2 >= q.len() && q.contains(&n)).then(|| (n != q, n.len().abs_diff(q.len()), k.as_str()))
        })
        .collect();
    close.sort();
    let each: Vec<String> = close
        .iter()
        .take(8)
        .filter_map(|(_, _, k)| {
            let (rel, i) = m.names.get(*k)?.first()?;
            let s = m.sym(rel, *i)?;
            Some(format!("{} {rel}:{}", s.full(), s.start + 1))
        })
        .collect();
    if !each.is_empty() {
        out.push_str(&format!("  close: {}\n", each.join(" · ")));
    }
}

/// The other repositories this conversation has named by their paths (the latest first, three
/// at most), for a name not in the tab's own project.
fn other_projects(scope: &Scope, places: &[String]) -> Vec<Scope> {
    let own = root_of(scope);
    let mut found: Vec<Scope> = Vec::new();
    for p in places {
        if let Some((s, _)) = elsewhere(p, scope)
            && s.cwd != own
            && !found.iter().any(|f| f.cwd == s.cwd)
        {
            found.push(s);
            if found.len() == 3 {
                break;
            }
        }
    }
    found
}

/// The paths (starting with / or ~/) in what a conversation said and its tools were given, the
/// latest first: where its other projects are.
pub fn places<'a>(texts: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        for w in t.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '=' | '(' | ')' | ',' | ';' | '<' | '>' | '|')) {
            let w = w.trim_end_matches(['.', ':', '\\']);
            if (w.starts_with('/') && w.len() > 2 || w.starts_with("~/")) && !["/dev/", "/proc/", "/sys/"].iter().any(|s| w.starts_with(s)) && !out.iter().any(|o| o == w) {
                out.push(w.to_string());
                if out.len() == 40 {
                    return out;
                }
            }
        }
    }
    out
}

/// A pattern's matches (any case): the files it names (with what each is for), and the
/// definitions it names, file by file. With a `/`, it's matched against files' paths only.
fn matching(m: &Map, pat: &str, out: &mut String) -> bool {
    let p = pat.to_lowercase();
    let paths = p.contains('/');
    let mut by_file: std::collections::BTreeMap<&str, Vec<&Sym>> = std::collections::BTreeMap::new();
    for (rel, f) in &m.files {
        let r = rel.to_lowercase();
        if glob(&p, if paths { &r } else { r.rsplit('/').next().unwrap_or(&r) }) || paths && glob(&format!("{p}/**"), &r) {
            // (Files named by their path: what's in each, its tests left out.)
            let e = by_file.entry(rel).or_default();
            if paths {
                e.extend(f.syms.iter().filter(|s| !s.test()));
            }
        }
        if !paths {
            let syms: Vec<&Sym> = f.syms.iter().filter(|s| glob(&p, &s.name.to_lowercase())).collect();
            if !syms.is_empty() {
                by_file.entry(rel).or_default().extend(syms);
            }
        }
    }
    if by_file.is_empty() {
        out.push_str(&format!("{pat}: no file or definition in this project's files matches it.\n"));
        // A path guessed wrong (linux/alsa_seqmidi/* for linux/alsa/alsa_seqmidi.c): the files
        // its last name is in.
        let last = p.split('/').rev().map(|w| w.trim_matches(['*', '?'])).find(|w| w.len() > 2 && !w.contains(['*', '?']));
        if paths && let Some(w) = last {
            let mut near: Vec<&String> = m.files.keys().filter(|rel| rel.to_lowercase().contains(w)).collect();
            near.sort();
            near.truncate(8);
            if !near.is_empty() {
                out.push_str(&format!("  paths with {w} in them: {}\n", near.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
        return false;
    }
    let defs: usize = by_file.values().map(Vec::len).sum();
    // Not tests first, then by path.
    let mut files: Vec<(&str, Vec<&Sym>)> = by_file.into_iter().collect();
    files.sort_by_key(|(rel, _)| (rel.contains("test"), *rel));
    out.push_str(&format!("{pat}: {} files, {} definitions\n", thousands(files.len()), thousands(defs)));
    let room = out.len() + MOST_PATTERN;
    for (k, (rel, syms)) in files.iter().enumerate() {
        let Some(f) = m.files.get(*rel) else { continue };
        let mut line = format!("{rel} ({} lines)", thousands(f.lines as usize));
        if !f.doc.is_empty() {
            line.push_str(&format!(": {}", f.doc));
        }
        line.push('\n');
        if !syms.is_empty() {
            let most = if paths { 16 } else { 40 };
            let each: Vec<String> = syms
                .iter()
                .take(most)
                .map(|s| if matches!(s.kind, "fn" | "def" | "decl") { format!("{} {}", s.full(), s.start + 1) } else { format!("{} {} {}", s.kind, s.shown(), s.start + 1) })
                .collect();
            line.push_str(&format!("  {}", each.join(" · ")));
            if syms.len() > most {
                line.push_str(&format!(" · … {} more (lookup the file for all)", syms.len() - most));
            }
            line.push('\n');
        }
        if out.len() + line.len() > room {
            out.push_str(&format!("… {} more files: narrow the pattern\n", files.len() - k));
            break;
        }
        out.push_str(&line);
    }
    true
}

/// A definition's place and its code (a long one's start, and where the rest is).
fn code(m: &Map, rel: &str, s: &Sym, out: &mut String) {
    let (a, b) = (s.start as usize, s.end as usize);
    out.push_str(&format!("{} {} · {rel}:{}-{}\n", s.kind, s.shown(), a + 1, b + 1));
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
        out.push_str(&format!("  {} {} {}\n", s.start + 1, s.kind, s.shown()));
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
        "Crud-Code's map of this project ({name}, {} files: {langs}), kept on this computer and current as files change. `lookup` takes several names, files (README.md#Install for a part of one) or patterns (*midi*, src/net/*) at once and gives where each is with its code or outline: use it before grep, sed or find to find code or read a definition.\n",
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
            let mut shown = Vec::new();
            for rel in touched.iter().take(14) {
                let f = &m.files[rel];
                // What it changed and read there (found where it is now), and what it looked for.
                let text = if w.edits.iter().any(|e| m.rel(&e.0).as_ref() == Some(rel)) { std::fs::read_to_string(m.root.join(rel)).unwrap_or_default() } else { String::new() };
                let mut found: Vec<&Sym> = Vec::new();
                for (_, l) in w.edits.iter().filter(|e| m.rel(&e.0).as_ref() == Some(rel)) {
                    found.extend(text.lines().position(|t| t.contains(l.as_str())).and_then(|k| around(f, k as u32)));
                }
                for (_, o) in w.reads.iter().filter(|r| m.rel(&r.0).as_ref() == Some(rel)) {
                    found.extend(around(f, o.saturating_sub(1)));
                }
                found.extend(f.syms.iter().filter(|s| w.words.iter().any(|wd| wd == &s.name || *wd == s.full())));
                let mut picked: Vec<&Sym> = Vec::new();
                for s in found {
                    if picked.len() < 8 && !picked.iter().any(|p| std::ptr::eq(*p, s)) {
                        picked.push(s);
                    }
                }
                picked.sort_by_key(|s| s.start);
                let syms: Vec<String> = picked.iter().map(|s| format!("{} {}-{}", s.full(), s.start + 1, s.end + 1)).collect();
                let line = if syms.is_empty() { format!("{rel} ({} lines)\n", f.lines) } else { format!("{rel}: {}\n", syms.join(" · ")) };
                if part.len() + line.len() > MOST_WORKED {
                    break;
                }
                part.push_str(&line);
                shown.push(rel.clone());
            }
            touched = shown;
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

/// `/map`: the map as a report (what it holds, what it left out, the card exactly as Claude is
/// given it, and how this conversation found its way). Asked for a folder inside the project,
/// that folder's files.
pub fn report(scope: &Scope, used: Option<&Used>) -> Value {
    let card = card(scope, None, crate::checks::get("", &scope.cwd).as_deref());
    let shared = get(scope);
    let Ok(m) = shared.lock() else { return serde_json::json!({"title": "Project map", "status": "failed", "summary": "The map is unavailable."}) };
    let mut name = m.root.file_name().map_or_else(|| m.root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let focus = scope.cwd.strip_prefix(&m.root).ok().map(|r| r.to_string_lossy().into_owned()).filter(|r| !r.is_empty());
    let mut files: Vec<(&String, &File)> = m.files.iter().filter(|(rel, _)| focus.as_ref().is_none_or(|f| rel.starts_with(&format!("{f}/")))).collect();
    let defs: usize = files.iter().map(|(_, f)| f.syms.len()).sum();
    let took = m.took.map_or(String::new(), |t| format!(", made in {:.1} s", t.as_secs_f32()));
    let mut summary = format!("{} files and {} definitions and parts{took}; kept in memory, nothing on disk.", thousands(files.len()), thousands(defs));
    let mut out = Vec::new();
    match &focus {
        Some(f) => name = format!("{name}/{f}"),
        None => {
            let mine: Vec<&String> = m.forks.iter().chain(&m.asked).collect();
            if !mine.is_empty() {
                summary.push_str(&format!(" Vendored but in it: {} (this project's commits change it).", mine.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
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
            if !parts.is_empty() {
                summary.push_str(&format!(" Left out: {}.", parts.join(", ")));
            }
        }
    }
    if let Some(u) = used.filter(|u| u.lookups + u.searches + u.reads > 0) {
        let tokens = |chars: usize| serde_json::json!((chars / 4) as u64);
        let mut sec = serde_json::json!({
            "title": format!("This conversation · {} lookup{}, {} search{}", u.lookups, if u.lookups == 1 { "" } else { "s" }, u.searches, if u.searches == 1 { "" } else { "es" }),
            "columns": ["", "Calls", "Names", "Tokens back"],
            "rows": [
                ["lookup", u.lookups, u.names, tokens(u.lookup_chars)],
                ["grep, sed, find…", u.searches, "", tokens(u.search_chars)],
                ["Read", u.reads, "", tokens(u.read_chars)],
            ],
            "open": true
        });
        if !u.missed.is_empty() {
            sec["text"] = Value::from(format!("Not found by lookup: {}", u.missed.join(", ")));
        }
        out.push(sec);
    }
    if let Some(c) = card.as_ref().filter(|_| focus.is_none()) {
        out.push(serde_json::json!({"title": format!("What Claude is given · about {} tokens", thousands(c.len() / 4)), "text": c}));
    }
    files.sort_by(|a, b| m.activity.get(b.0).copied().unwrap_or(0.0).total_cmp(&m.activity.get(a.0).copied().unwrap_or(0.0)).then(a.0.cmp(b.0)));
    let cut = |r: &str| focus.as_ref().and_then(|f| r.strip_prefix(&format!("{f}/"))).unwrap_or(r).to_string();
    let rows: Vec<Value> = files.iter().map(|(rel, f)| serde_json::json!([cut(rel), f.lines, f.syms.len(), f.doc])).collect();
    out.push(serde_json::json!({"title": "Files, most active first", "columns": ["File", "Lines", "Definitions", "What it's for"], "rows": rows}));
    serde_json::json!({"title": format!("Project map · {name}"), "status": "info", "summary": summary, "sections": out})
}

/// How a conversation found its way about: its lookups (names asked, those not found) and the
/// other ways (searches in the shell or with Grep, Reads), with how much each brought back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Used {
    pub lookups: usize,
    pub names: usize,
    pub missed: Vec<String>,
    pub lookup_chars: usize,
    pub searches: usize,
    pub search_chars: usize,
    pub reads: usize,
    pub read_chars: usize,
}

/// `calls`: each tool's name, input and what came back.
pub fn used<'a>(calls: impl Iterator<Item = (&'a str, &'a Value, &'a str)>) -> Used {
    const SEARCHERS: [&str; 10] = ["grep", "rg", "ag", "ack", "find", "fd", "sed", "awk", "ls-files", "git-grep"];
    let mut u = Used::default();
    for (tool, input, back) in calls {
        match tool {
            TOOL => {
                u.lookups += 1;
                u.names += input["names"].as_array().map_or(0, Vec::len);
                u.lookup_chars += back.len();
                for l in back.lines() {
                    if let Some((n, _)) = l.split_once(": no definition of it").or_else(|| l.split_once(": no file or definition")) {
                        u.missed.push(n.to_string());
                    }
                }
            }
            "Grep" | "Glob" => (u.searches, u.search_chars) = (u.searches + 1, u.search_chars + back.len()),
            "Read" => (u.reads, u.read_chars) = (u.reads + 1, u.read_chars + back.len()),
            "Bash" => {
                let cmd = input["command"].as_str().unwrap_or("");
                let cmd = cmd.split_once("<<").map_or(cmd, |c| c.0);
                if cmd.split(|c: char| c.is_whitespace() || "|;&()$`".contains(c)).any(|w| SEARCHERS.contains(&w)) {
                    (u.searches, u.search_chars) = (u.searches + 1, u.search_chars + back.len());
                }
            }
            _ => {}
        }
    }
    u
}

/// What a conversation's tool calls worked on (`calls`: each tool's name and input, oldest first).
pub fn worked<'a>(calls: impl Iterator<Item = (&'a str, &'a Value)>) -> Worked {
    let calls: Vec<(&str, &Value)> = calls.collect();
    let mut w = Worked::default();
    let add = |v: &mut Vec<String>, s: &str| {
        if !s.is_empty() && !v.iter().any(|x| x == s) {
            v.push(s.to_string());
        }
    };
    let words = |s: &str| s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).map(|w| w.trim_matches(':').to_string()).filter(|w| w.len() >= 4).collect::<Vec<_>>();
    // In a shell command, only what reads as code (snake_case, CamelCase, Type::name).
    let code = |w: &String| w.contains('_') || w.contains("::") || w.chars().skip(1).any(|c| c.is_ascii_uppercase()) && w.chars().any(|c| c.is_ascii_lowercase());
    for (tool, input) in calls.into_iter().rev() {
        let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
        match tool {
            "Edit" | "MultiEdit" | "Write" => {
                add(&mut w.files, s("file_path"));
                let new = input["new_string"].as_str().or_else(|| input["edits"][0]["new_string"].as_str()).unwrap_or("");
                if let Some(l) = new.lines().map(str::trim).find(|l| l.len() >= 8) {
                    w.edits.push((s("file_path").to_string(), l.to_string()));
                }
            }
            "Read" => {
                add(&mut w.files, s("file_path"));
                if let Some(o) = input["offset"].as_u64() {
                    w.reads.push((s("file_path").to_string(), o as u32));
                }
            }
            "NotebookEdit" => add(&mut w.files, s("notebook_path")),
            "Grep" => {
                add(&mut w.files, s("path"));
                for wd in words(s("pattern")) {
                    add(&mut w.words, &wd);
                }
            }
            "Bash" => {
                let cmd = s("command");
                let cmd = cmd.split_once("<<").map_or(cmd, |c| c.0);
                for tok in cmd.split_whitespace() {
                    if tok.contains('.') && tok.contains(|c: char| c.is_alphabetic()) && !tok.starts_with('-') {
                        add(&mut w.files, tok);
                    }
                }
                for wd in words(cmd).iter().filter(|w| code(w)) {
                    add(&mut w.words, wd);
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

/// The innermost definition line `l` (from 0) is in.
fn around(f: &File, l: u32) -> Option<&Sym> {
    f.syms.iter().filter(|s| s.start <= l && l <= s.end).min_by_key(|s| s.end - s.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syms(text: &str, lang: Lang) -> Vec<(String, &'static str, u32, u32)> {
        let x = lex(text, lang);
        let s = match lang {
            Lang::Rust => rust(&x),
            Lang::Py => python(&x),
            _ => clike(&x, lang, true),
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
        assert_eq!(
            syms(c, Lang::C),
            t(&[("MAX", "macro", 1, 2), ("node_t", "type", 3, 5), ("add", "fn", 6, 12), ("proto", "decl", 13, 13), ("Box", "class", 15, 17), ("Box::get", "fn", 16, 16), ("Box::size", "fn", 18, 18)])
        );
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
    fn c_and_cpp_as_libraries_write_them() {
        // A header: its guard isn't a macro, extern "C" hides nothing, prototypes are its API,
        // exported classes are known by their names, and a pointer to a function isn't one.
        let h = "#ifndef __port_h__\n#define __port_h__\n#ifdef __cplusplus\nextern \"C\" {\n#endif\nuint32_t\nport_count(void* buf) WEAK_EXPORT;\nDECLARE_THING(x);\n#ifdef __cplusplus\n}\n#endif\nnamespace Jack\n{\nclass SERVER_EXPORT Driver : public Base\n{\n  protected:\n    virtual int Read();\n    void (*callback)(int);\n    int count;\n};\nstruct __attribute__((packed)) Event { int t; };\nstruct Event *make_event(void) { return 0; }\n}\n#endif\n";
        assert_eq!(syms(h, Lang::C), t(&[("port_count", "decl", 6, 7), ("Driver", "class", 14, 20), ("Driver::Read", "decl", 17, 17), ("Event", "struct", 21, 21), ("make_event", "fn", 22, 22)]));
        // A constructor whose class is on the line above, its head over lines, a base's called.
        let cpp = "Queue::\nQueue(size_t a,\n      size_t b):\n    Base(a, b)\n{\n}\nstatic struct option opts[] = {\n  {0}\n};\n";
        assert_eq!(syms(cpp, Lang::C), t(&[("Queue::Queue", "fn", 1, 6)]));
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
        let (a, err) = lookup(&serde_json::json!({"names": ["Pane::new", "helper", "new", "src/lib.rs", "nothing"]}), &scope, &[]);
        assert!(!err);
        assert!(a.contains("fn Pane::new · src/lib.rs:4-6\n    pub fn new() -> Pane {\n        Pane\n    }\n"), "{a}");
        assert!(a.contains("fn helper · src/lib.rs:8-8\nfn helper() {}\n"), "{a}");
        assert!(a.contains("fn Tab::new · src/other.rs:3-3"), "both short ones shown: {a}");
        assert!(a.contains("src/lib.rs · 8 lines · The library.\n  2 struct Pane\n  4 fn Pane::new\n  8 fn helper\n"), "{a}");
        assert!(a.contains("nothing: no definition of it"), "{a}");
        // A change is seen at the next use.
        std::fs::write(dir.join("src/lib.rs"), "//! The library.\n\nfn helper() {}\n").unwrap();
        let (a, _) = lookup(&serde_json::json!({"names": ["helper"]}), &scope, &[]);
        assert!(a.contains("src/lib.rs:3-3"), "{a}");
        let calls = [
            ("Read", serde_json::json!({"file_path": dir.join("src/other.rs").to_string_lossy()})),
            ("Bash", serde_json::json!({"command": "grep -n 'fn new' src/other.rs; cat <<EOF\nlib.rs Pane helper\nEOF"})),
            ("Edit", serde_json::json!({"file_path": dir.join("src/other.rs").to_string_lossy(), "old_string": "x", "new_string": "    fn new() -> Tab { Tab }"})),
        ];
        let w = worked(calls.iter().map(|(t, v)| (*t, v)));
        let c = card(&scope, Some(&w), Some("cargo test")).unwrap();
        assert!(c.contains("2 files: Rust 2"), "{c}");
        assert!(c.contains("Before the compaction you worked in (where things are now):\nsrc/other.rs: Tab::new 3-3\n"), "{c}");
        assert!(c.contains("Most active files:\nsrc/lib.rs (3 lines): The library.\n"), "{c}");
        assert!(c.ends_with("Its checks: cargo test") && !c.contains(".env"), "{c}");
        // A pattern: the files and definitions it names, file by file.
        let (a, _) = lookup(&serde_json::json!({"names": ["*ELP*", "src/oth*", "*zzz*"]}), &scope, &[]);
        assert!(a.contains("*ELP*: 1 files, 1 definitions\nsrc/lib.rs (3 lines): The library.\n  helper 3\n"), "{a}");
        assert!(a.contains("src/oth*: 1 files, 2 definitions\nsrc/other.rs (4 lines)\n  struct Tab 1 · Tab::new 3\n"), "{a}");
        // What the conversation did, for /map to say.
        let back = format!("{a}\nnothing: no definition of it in this project's files; grep finds its uses.");
        let calls = [
            ("mcp__crud__lookup", serde_json::json!({"names": ["*ELP*", "nothing"]}), back.as_str()),
            ("Bash", serde_json::json!({"command": "cd x && git ls-files | grep -i midi"}), "a\nb"),
            ("Bash", serde_json::json!({"command": "cargo test 2>&1 | tail -3"}), "ok"),
            ("Read", serde_json::json!({"file_path": "src/lib.rs"}), "12345678"),
        ];
        let u = used(calls.iter().map(|(t, v, b)| (*t, v, *b)));
        assert_eq!((u.lookups, u.names, u.searches, u.search_chars, u.reads, u.read_chars), (1, 2, 1, 3, 1, 8));
        // A long definition comes with its code though a header declares it too, and so do
        // overloads named in full; the declarations are named after them.
        let cpp = dir.join("cpp");
        let scope_cpp = Scope { cwd: cpp.clone(), ..scope.clone() };
        std::fs::create_dir_all(cpp.join("src")).unwrap();
        std::fs::write(cpp.join("src/graph.h"), "class Graph {\n    int Get(int a);\n    int Get();\n};\n").unwrap();
        let long: String = (0..40).map(|i| format!("    x = {i};\n")).collect();
        std::fs::write(cpp.join("src/graph.cpp"), format!("int Graph::Get(int a)\n{{\n{long}}}\nint Graph::Get()\n{{\n    return 0;\n}}\n")).unwrap();
        let (a, _) = lookup(&serde_json::json!({"names": ["Graph::Get"]}), &scope_cpp, &[]);
        assert!(a.contains("fn Graph::Get · src/graph.cpp:1-43\nint Graph::Get(int a)\n") && a.contains("fn Graph::Get · src/graph.cpp:44-47\n"), "{a}");
        assert!(a.ends_with("(declared at src/graph.h:2, src/graph.h:3)"), "{a}");
        // A path guessed wrong names the files its last name is in.
        let (a, _) = lookup(&serde_json::json!({"names": ["lib/graph/*"]}), &scope_cpp, &[]);
        assert!(a.ends_with("lib/graph/*: no file or definition in this project's files matches it.\n  paths with graph in them: src/graph.cpp, src/graph.h"), "{a}");
        // Another project named by its path is answered from its own map: a file, a pattern,
        // and the folder itself for its card.
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&cpp).status().unwrap().success());
        let c = cpp.display();
        let (a, _) = lookup(&serde_json::json!({"names": [format!("{c}/src/graph.h"), format!("{c}/src/*.cpp"), format!("{c}")]}), &scope, &[]);
        assert!(a.contains(&format!("{c}/src/graph.h · in {c}:\nsrc/graph.h · 4 lines")), "{a}");
        assert!(a.contains(&format!("{c}/src/*.cpp · in {c}:\nsrc/*.cpp: 1 files, 2 definitions\nsrc/graph.cpp")), "{a}");
        assert!(a.contains(&format!("{c} · in {c}:\nCrud-Code's map of this project (cpp, 2 files")), "{a}");
        assert_eq!(u.missed, ["*zzz*", "nothing"]);
        // A name not in this project is looked for in the ones the conversation named by their
        // paths; one still not found gets the names close to it.
        let other = std::env::temp_dir().join(format!("crud-codemap-other-{}", std::process::id()));
        std::fs::create_dir_all(other.join("src")).unwrap();
        std::fs::write(other.join("src/cell.rs"), "pub struct CellProgram;\nfn get_buffer() {}\n").unwrap();
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&other).status().unwrap().success());
        let said = places(["cd ~/x && grep -n y /dev/null", &format!("{}/src/cell.rs:2", other.display()), "'/a/b.rs'."].into_iter());
        assert_eq!(said, ["~/x", &format!("{}/src/cell.rs:2", other.display()), "/a/b.rs"]);
        let (a, _) = lookup(&serde_json::json!({"names": ["CellProgram"]}), &scope_cpp, &said);
        assert!(a.starts_with(&format!("CellProgram · not in this project; in {}:\nstruct CellProgram · src/cell.rs:1", other.display())), "{a}");
        let (a, _) = lookup(&serde_json::json!({"names": ["GetBuffer", "zzz"]}), &Scope { cwd: other.clone(), ..scope_cpp.clone() }, &[]);
        assert!(a.contains("GetBuffer: no definition of it in this project's files; grep finds its uses.\n  close: get_buffer src/cell.rs:2\n"), "{a}");
        assert!(a.ends_with("zzz: no definition of it in this project's files; grep finds its uses."), "{a}");
        std::fs::remove_dir_all(&other).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn documents_configs_and_build_files_have_parts() {
        let names = |text: &str, lang: Lang| parts(text, lang).into_iter().map(|s| (s.full(), s.kind, s.start + 1, s.end + 1)).collect::<Vec<_>>();
        let md = "# Crud-Code\nIntro.\n\n## Install\n```sh\n# not a heading\n```\n\n### Arch\nyay\n\n## Use\nGo.\n";
        assert_eq!(names(md, Lang::Md), t(&[("Crud-Code", "#", 1, 13), ("Crud-Code::Install", "##", 4, 10), ("Install::Arch", "###", 9, 10), ("Crud-Code::Use", "##", 12, 13)]));
        assert_eq!(doc_text(md, Lang::Md), "Crud-Code");
        assert_eq!(names("[package]\nname = \"x\"\n\n[[bin]]\nname = \"y\"\n", Lang::Conf), t(&[("package", "section", 1, 2), ("bin", "section", 4, 5)]));
        assert_eq!(
            names("name: CI\non: push\njobs:\n  build:\n    runs-on: x\n  test:\n    steps: []\n", Lang::Yaml),
            t(&[("name", "key", 1, 1), ("on", "key", 2, 2), ("jobs", "key", 3, 7), ("jobs::build", "key", 4, 5), ("jobs::test", "key", 6, 7)])
        );
        assert_eq!(names("{\n  \"name\": \"x\",\n  \"scripts\": {\n    \"a\": \"b:c\"\n  }\n}\n", Lang::Json), t(&[("name", "key", 2, 2), ("scripts", "key", 3, 6)]));
        assert_eq!(names("CC := gcc\n.PHONY: all\nall: app\n\t$(CC) -o app\napp test: x.c\n\tcc x.c\n", Lang::Make), t(&[("all", "target", 3, 4), ("app", "target", 5, 6), ("test", "target", 5, 6)]));
        assert_eq!(names("Function(Add_Thing x)\n  message(x)\nendfunction()\n", Lang::Cmake), t(&[("Add_Thing", "fn", 1, 3)]));
        assert_eq!(names("diff --git a/src/a.c b/src/a.c\n+x\ndiff --git a/b.h b/b.h\n-y\n", Lang::Patch), t(&[("src/a.c", "file", 1, 2), ("b.h", "file", 3, 4)]));
        // What each file is, by its name; what's left out unread.
        let of = |p: &str| Lang::of(p).map(Lang::word);
        assert_eq!(
            [of("PKGBUILD"), of("a/Makefile"), of("CMakeLists.txt"), of("wscript"), of("shaders/ui.frag"), of("README"), of("doc/jack.0"), of("Cargo.lock"), of("icon.png"), of("x.min.js")],
            [Some("shell"), Some("Makefile"), Some("CMake"), Some("Python"), Some("C-like"), Some("text"), Some("text"), None, None, None]
        );
    }

    #[test]
    fn vendored_folders_are_known_by_their_top() {
        assert_eq!(vendored_root("third_party/cranelift/codegen/src/lib.rs").as_deref(), Some("third_party/cranelift"));
        assert_eq!(vendored_root("a/vendor/x.c").as_deref(), Some("a/vendor/x.c"));
        assert_eq!(vendored_root("src/vendor.rs"), None);
        assert_eq!(vendored_root("src/main.rs"), None);
    }
}
