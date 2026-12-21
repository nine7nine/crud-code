//! The file editor: Claude Code's and Crud-Code's config files and memory, edited in place
//! (Settings › Files, and Enter on /memory's list); and any text file, to look at (a file shown,
//! a path clicked in the conversation, /open) and to change once you choose Edit.
//!
//! A file opened to look at is coloured as the conversation colours code. Its selection can be
//! quoted into the message (its path and lines with it), so Claude gets those lines rather than
//! reading the file. Saving it keeps the version before in Crud-Code's state folder, not beside
//! it.
//!
//! Its toolbar and keys are the usual ones: undo and redo, find (Ctrl+F) and replace (Ctrl+H) in
//! a bar over the text's corner (so the text keeps its size), and go to a line (Ctrl+G).
//!
//! It checks as you type (filecheck.rs): the JSON, keys set twice, misspelt settings, and for
//! Claude Code's settings, Claude Code's own reading of the draft (a tenth of a second, in a
//! sandbox, a moment after you stop typing). Saving refuses JSON that doesn't parse, asks first
//! when Claude Code would ignore the file or when it changed on disk since it was opened (Claude
//! Code writes settings.local.json itself), and keeps the old version as <file>.bak. A file that
//! changes on disk while there's nothing unsaved is loaded again.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::desk::{BODY, Btn, Desk, Rect, SMALL, TITLE, mix};
use crate::engine::Waker;
use crate::filecheck::{self, Diag, Sev, Tok, Verdict};
use crate::keys::{Key, Mods};
use crate::scroll::BarId;
use crate::textarea::{self, Did, TextArea};
use crate::ui::{Mouse, Pointer};

/// What's in the file, for its checks and colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Claude Code's settings.json or settings.local.json (an account's or a project's).
    Claude,
    /// Crud-Code's config.json.
    Config,
    /// CLAUDE.md, rules, auto memory: Markdown.
    Memory,
    Json,
    Text,
}

impl Kind {
    pub fn of(path: &Path, config: &Path) -> Kind {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path == config {
            Kind::Config
        } else if matches!(name, "settings.json" | "settings.local.json") {
            Kind::Claude
        } else if name.ends_with(".md") {
            Kind::Memory
        } else if name.ends_with(".json") {
            Kind::Json
        } else {
            Kind::Text
        }
    }

    fn json(self) -> bool {
        matches!(self, Kind::Claude | Kind::Config | Kind::Json)
    }
}

/// Files the editor never opens: credentials.
pub fn refused(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.contains("credential")
        || name.ends_with(".key")
        || name.ends_with(".pem")
        || matches!(name.as_str(), "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519" | "id_ecdsa_sk" | "id_ed25519_sk" | ".netrc" | ".pgpass")
}

/// Most a file opened to look at can be.
const MOST_VIEWED: u64 = 8 << 20;

/// Whether `path` opens here to look at: a file of text, not too big, and not keys or
/// credentials (which aren't shown, so never quoted to Claude either).
pub fn viewable(path: &Path) -> bool {
    if refused(path) {
        return false;
    }
    let Ok(m) = fs::metadata(path) else { return false };
    if !m.is_file() || m.len() > MOST_VIEWED {
        return false;
    }
    let mut head = vec![0u8; 8192];
    let Ok(n) = fs::File::open(path).and_then(|mut f| f.read(&mut head)) else { return false };
    let head = &head[..n];
    let text = match std::str::from_utf8(head) {
        Ok(s) => s,
        // Cut off in a character's middle: what's before it.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or(""),
        Err(_) => return false,
    };
    !text.contains('\0') && !text.contains("PRIVATE KEY-----")
}

/// A question waiting for Enter (yes) or Esc (no).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Discard,
    Reload,
    SaveAnyway,
    Overwrite,
}

/// What the page around the editor should do.
#[derive(Default, Debug)]
pub struct Out {
    pub close: bool,
    /// The selection, with its path and lines, for the message.
    pub quote: Option<String>,
    /// The file was written (tabs reload their settings; config.json is read again).
    pub saved: bool,
    pub copy: Option<String>,
    /// Open the file with the desktop's editor.
    pub open: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Edit,
    Quote,
    Save,
    Format,
    Bak,
    Reload,
    Close,
    Open,
    Yes,
    No,
    Undo,
    Redo,
    Find,
    Replace,
    GoLine,
    Prev,
    Next,
    Case,
    ReplaceOne,
    ReplaceAll,
    Go,
    BarClose,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Btn(Act),
    Problem(usize),
    Text,
    Field(Field),
    /// The bar's own ground (a click there does nothing).
    Bar,
}

/// The bar over the text's top right corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bar {
    Find,
    Replace,
    Line,
}

/// A field of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    What,
    With,
    Line,
}

/// Find and replace, and go to a line: what's typed in the bar, and where it's found.
struct Finder {
    bar: Option<Bar>,
    /// Where the keys go: a field of the bar, or (None) the text.
    focus: Option<Field>,
    what: TextArea,
    with: TextArea,
    line: TextArea,
    /// Upper and lower case apart.
    case: bool,
    /// Where finding starts while you type: the cursor when the bar opened.
    origin: usize,
    found: Vec<(usize, usize)>,
    /// What `found` is for: the text's revision, what was looked for, and `case`.
    found_for: Option<(u64, String, bool)>,
    /// Each field's character edges on screen, from the last frame (for clicks).
    edges: Vec<(Field, Vec<(usize, f32)>)>,
}

impl Finder {
    fn new() -> Finder {
        Finder { bar: None, focus: None, what: TextArea::new(""), with: TextArea::new(""), line: TextArea::new(""), case: false, origin: 0, found: Vec::new(), found_for: None, edges: Vec::new() }
    }

    fn field(&mut self, f: Field) -> &mut TextArea {
        match f {
            Field::What => &mut self.what,
            Field::With => &mut self.with,
            Field::Line => &mut self.line,
        }
    }
}

/// Text for a field of the bar: one line.
fn one_line(t: &str) -> &str {
    t.split(['\n', '\r']).next().unwrap_or("")
}

/// The text's box on screen, from the last frame.
#[derive(Clone, Copy, Default)]
struct Box_ {
    r: Rect,
    x0: f32,
    y0: f32,
    cw: f32,
    ch: f32,
    rows: usize,
}

pub struct FileEditor {
    pub path: PathBuf,
    /// "settings.json", and whose it is ("personal", "Crud-Code", a project's folder).
    pub title: String,
    pub who: String,
    pub kind: Kind,
    /// Not written (Claude Code's own state file, or one that couldn't be read).
    pub read_only: bool,
    /// Any file opened to look at (not a config): the language it's coloured in.
    pub lang: Option<crate::markup::Lang>,
    /// Opened to look at: Edit (Ctrl+E) to change it.
    viewing: bool,
    /// Another computer's file, read there: shown as it was read (never the one here).
    away: bool,
    /// How many lines the text has, at which revision.
    lines: (Option<u64>, usize),
    /// The cursor's line wants to be a third of the way down (a line asked for, with what's
    /// around it), not at an edge.
    centre: bool,
    /// Where the version before a save is kept, for files opened to look at.
    keep_in: PathBuf,
    /// Another computer's file, changed there: saved through its tab's host.
    there: Option<crate::place::Place>,
    ta: TextArea,
    /// The file as last read or written (None: it isn't there).
    disk: Option<String>,
    mtime: Option<SystemTime>,
    saved_rev: u64,
    // The local checks and colours, for `checked` (a text revision).
    checked: Option<u64>,
    local: Vec<Diag>,
    toks: Vec<(usize, usize, Tok)>,
    value: Option<Value>,
    // Claude Code's own check.
    claude_bin: String,
    due: Option<Instant>,
    running: Option<u64>,
    verdict: Option<(u64, Result<Verdict, String>)>,
    tx: Sender<(u64, Result<Verdict, String>)>,
    rx: Receiver<(u64, Result<Verdict, String>)>,
    wake: Waker,
    scroll: usize,
    follow: bool,
    pub ask: Option<Ask>,
    /// Ctrl+S before Claude Code had checked this text: saved (or asked about) once it has.
    save_after_check: bool,
    /// What a save made in the background asks of the page (see `take_out`).
    later: Option<Out>,
    status: Option<(String, u32, Instant)>,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    tb: Box_,
    dragging: bool,
    last_stat: Instant,
    fd: Finder,
    /// The cursor moved somewhere it may not be in view (a match, a line gone to): centre it
    /// if it isn't.
    reveal: bool,
}

impl FileEditor {
    pub fn open(path: &Path, title: String, who: String, kind: Kind, claude_bin: &str, wake: Waker) -> FileEditor {
        FileEditor::build(path, title, who, kind, claude_bin, wake, fs::read_to_string(path), false)
    }

    /// Another computer's file (`text`, read there): to look at, not to change.
    pub fn view_away(path: &Path, text: String, line: Option<u32>, computer: &str, claude_bin: &str, wake: Waker) -> FileEditor {
        let who = format!("{} on {computer}", path.parent().map(|p| p.display().to_string()).unwrap_or_default());
        let mut fe = FileEditor::build(path, name(path), who, Kind::Text, claude_bin, wake, Ok(text), true);
        fe.lang = Some(crate::markup::Lang::from_path(&path.to_string_lossy()));
        fe.viewing = true;
        fe.read_only = true;
        fe.ta.read_only = true;
        if let Some(n) = line.filter(|n| *n > 0) {
            fe.goto_line(n as usize);
            fe.centre = true;
        }
        fe
    }

    /// Another computer's file (`text`, read there; None: not there yet), to change there:
    /// saved through `there`, its tab's place.
    pub fn edit_away(path: &Path, text: Option<String>, computer: &str, claude_bin: &str, wake: Waker, there: crate::place::Place) -> FileEditor {
        let who = format!("{} on {computer}", path.parent().map(|p| p.display().to_string()).unwrap_or_default());
        let read = text.ok_or_else(|| std::io::Error::from(ErrorKind::NotFound));
        let mut fe = FileEditor::build(path, name(path), who, Kind::of(path, Path::new("")), claude_bin, wake, read, true);
        fe.there = Some(there);
        fe
    }

    #[allow(clippy::too_many_arguments)]
    fn build(path: &Path, title: String, who: String, kind: Kind, claude_bin: &str, wake: Waker, read: std::io::Result<String>, away: bool) -> FileEditor {
        let (tx, rx) = channel();
        let (text, disk, mut read_only, status) = match read {
            Ok(s) => (s.clone(), Some(s), false, None),
            Err(e) if e.kind() == ErrorKind::NotFound => (String::new(), None, false, Some(("A new file: saving creates it.".to_string(), 0))),
            Err(e) => (String::new(), None, true, Some((format!("Can't read it: {e}"), 2))),
        };
        // Claude Code rewrites its state file while it runs: look, don't touch.
        if path.file_name().is_some_and(|n| n == ".claude.json") {
            read_only = true;
        }
        let mut ta = TextArea::new(&text);
        ta.read_only = read_only;
        let mut fe = FileEditor {
            path: path.to_path_buf(),
            title,
            who,
            kind,
            read_only,
            lang: None,
            viewing: false,
            away,
            lines: (None, 0),
            centre: false,
            keep_in: crate::config::state_dir().join("saved"),
            there: None,
            saved_rev: ta.rev,
            ta,
            disk,
            mtime: if away { None } else { fs::metadata(path).and_then(|m| m.modified()).ok() },
            checked: None,
            local: Vec::new(),
            toks: Vec::new(),
            value: None,
            claude_bin: claude_bin.to_string(),
            due: (kind == Kind::Claude).then(Instant::now),
            running: None,
            verdict: None,
            tx,
            rx,
            wake,
            scroll: 0,
            follow: true,
            ask: None,
            save_after_check: false,
            later: None,
            status: None,
            hits: Vec::new(),
            hover: None,
            tb: Box_::default(),
            dragging: false,
            last_stat: Instant::now(),
            fd: Finder::new(),
            reveal: false,
        };
        if let Some((s, sev)) = status {
            fe.say(s, sev);
        }
        fe
    }

    #[cfg(test)]
    pub fn text(&self) -> &str {
        self.ta.text()
    }

    /// Unsaved changes.
    pub fn dirty(&self) -> bool {
        !self.read_only && self.ta.rev != self.saved_rev && Some(self.ta.text()) != self.disk.as_deref()
    }

    /// Put the cursor on 1-based `line`.
    /// Go to the line where `"key":` is first set (else stay put).
    pub fn find_key(&mut self, key: &str) {
        let pat = format!("\"{key}\"");
        if let Some(n) = self.ta.text().lines().position(|l| l.trim_start().starts_with(&pat)) {
            self.goto_line(n + 1);
        }
    }

    /// Any text file, to look at (Edit to change it); at `line` if one is given.
    pub fn view(path: &Path, line: Option<u32>, claude_bin: &str, wake: Waker) -> FileEditor {
        // Text, whatever it is: JSON with comments (tsconfig.json) still saves.
        let who = path.parent().map(crate::config::tilde).unwrap_or_default();
        let mut fe = FileEditor::open(path, name(path), who, Kind::Text, claude_bin, wake);
        fe.lang = Some(crate::markup::Lang::from_path(&path.to_string_lossy()));
        fe.viewing = true;
        fe.ta.read_only = true;
        if let Some(n) = line.filter(|n| *n > 0) {
            fe.goto_line(n as usize);
            fe.centre = true;
        }
        fe
    }

    /// The selection, for the message: where it's from, then it, fenced.
    fn quote(&self) -> Option<String> {
        let (a, b) = self.ta.selection().filter(|(a, b)| a < b)?;
        let t = self.ta.text();
        let sel = t.get(a..b)?.trim_end_matches('\n');
        let (l0, l1) = (textarea::line_col(t, a).0, textarea::line_col(t, a + sel.len().saturating_sub(1)).0);
        let lines = if l0 == l1 { format!("line {l0}") } else { format!("lines {l0}–{l1}") };
        let run = sel.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(run.max(2) + 1);
        let tag = self.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        Some(format!("{} ({lines}):\n{fence}{tag}\n{sel}\n{fence}\n", self.path.display()))
    }

    pub fn goto_line(&mut self, line: usize) {
        let at = textarea::offset_of(self.ta.text(), line, 1);
        self.ta.select(at, at);
        self.follow = true;
    }

    /// 0 note, 1 good, 2 problem, 3 warning.
    fn say(&mut self, s: impl Into<String>, sev: u8) {
        self.status = Some((s.into(), sev as u32, Instant::now()));
    }

    // ------------------------------------------------------------------ checks ---

    fn refresh(&mut self) {
        if self.checked == Some(self.ta.rev) {
            return;
        }
        self.checked = Some(self.ta.rev);
        let t = self.ta.text();
        self.local.clear();
        self.value = None;
        if self.kind.json() {
            let scan = filecheck::scan_json(t);
            match filecheck::json_syntax(t) {
                Some(d) if !t.trim().is_empty() => self.local.push(d),
                Some(_) => {}
                None => {
                    let v: Value = serde_json::from_str(t).unwrap_or(Value::Null);
                    self.local.extend(scan.dups.iter().cloned());
                    match self.kind {
                        Kind::Claude if !v.is_object() => self.local.push(Diag { at: 0, end: 0, sev: Sev::Error, msg: "Claude Code's settings are an object: { … }.".into() }),
                        Kind::Claude => self.local.extend(filecheck::claude_typos(&v, &scan)),
                        Kind::Config => {
                            if let Some((m, line, col)) = crate::config::parse_error(t) {
                                let at = textarea::offset_of(t, line, col);
                                self.local.push(Diag { at, end: at, sev: Sev::Error, msg: format!("Crud-Code can't read this, so it would start with its defaults: {m}.") });
                            } else if let Err(e) = crate::settings::check_config(&v) {
                                self.local.push(Diag { at: 0, end: 0, sev: Sev::Error, msg: format!("Crud-Code can't use this: {e}.") });
                            }
                            self.local.extend(filecheck::config_unknown(&v, &scan));
                        }
                        _ => {}
                    }
                    self.value = Some(v);
                }
            }
            self.toks = scan.toks;
        } else if self.kind == Kind::Memory {
            let dir = self.path.parent().unwrap_or(Path::new("/"));
            self.local = filecheck::md_imports(t, dir, &crate::config::home());
            self.toks = filecheck::md_toks(t);
        } else if self.lang == Some(crate::markup::Lang::Markdown) {
            self.toks = filecheck::md_toks(t);
        } else if let Some(lang) = self.lang.filter(|_| t.len() <= MOST_COLOURED) {
            self.toks = crate::markup::code_colours(t, lang).into_iter().map(|(a, b, c)| (a, b, Tok::Colour(c))).collect();
        } else {
            self.toks.clear();
        }
    }

    /// Everything wrong, in order: Claude Code's findings (when they're for this text) and the
    /// local ones not at the same place.
    fn diags(&mut self) -> Vec<Diag> {
        self.refresh();
        let mut v: Vec<Diag> = Vec::new();
        if let (Some((rev, Ok(verdict))), Some(val)) = (&self.verdict, &self.value)
            && *rev == self.ta.rev
        {
            v = filecheck::verdict_diags(verdict, val, &filecheck::scan_json(self.ta.text()));
        }
        for d in &self.local {
            if !v.iter().any(|c| c.at == d.at) {
                v.push(d.clone());
            }
        }
        v.sort_by_key(|d| (d.at, d.sev));
        v
    }

    /// Claude Code's verdict on the text as it is now (None: not checked yet, or not this kind).
    fn verdict_now(&self) -> Option<&Result<Verdict, String>> {
        self.verdict.as_ref().filter(|(rev, _)| *rev == self.ta.rev).map(|(_, v)| v)
    }

    /// Background results, the check's timer, and the file changing on disk. True if anything
    /// changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok((rev, res)) = self.rx.try_recv() {
            self.running = None;
            self.verdict = Some((rev, res));
            if rev != self.ta.rev {
                self.due = Some(Instant::now());
            } else if std::mem::take(&mut self.save_after_check) {
                let out = self.save(false, false);
                if out.saved {
                    self.later = Some(out);
                }
            }
            changed = true;
        }
        if self.due.is_some_and(|t| Instant::now() >= t) && self.running.is_none() {
            self.due = None;
            self.refresh();
            if let Some(v) = self.value.clone().filter(|v| v.is_object()) {
                let (rev, tx, wake, bin) = (self.ta.rev, self.tx.clone(), self.wake.clone(), self.claude_bin.clone());
                self.running = Some(rev);
                let _ = std::thread::Builder::new().name("settings-check".into()).spawn(move || {
                    let _ = tx.send((rev, filecheck::claude_check(&bin, &v)));
                    wake();
                });
            }
            changed = true;
        }
        if self.last_stat.elapsed() >= Duration::from_secs(1) {
            self.last_stat = Instant::now();
            changed |= self.watch();
        }
        changed
    }

    /// What a save that waited for Claude Code's check asks of the page, once.
    pub fn take_out(&mut self) -> Option<Out> {
        self.later.take()
    }

    /// The check is waiting for its moment, or running: keep the frames coming until it's in.
    pub fn animating(&self) -> bool {
        self.due.is_some() || self.running.is_some()
    }

    /// The file changed on disk: load it if nothing's unsaved, else say so.
    fn watch(&mut self) -> bool {
        if self.away {
            return false;
        }
        let m = fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if m == self.mtime {
            return false;
        }
        self.mtime = m;
        let now = fs::read_to_string(&self.path).ok();
        if now == self.disk {
            return false;
        }
        if self.dirty() {
            self.say("The file changed on disk since you opened it. Saving asks before overwriting; Reload shows the new version.", 3);
        } else if let Some(s) = &now {
            self.ta.set_text(s);
            self.saved_rev = self.ta.rev;
            self.disk = now;
            self.on_change();
            self.say("Loaded again: the file changed on disk.", 0);
        }
        true
    }

    fn on_change(&mut self) {
        self.follow = true;
        // A save waiting on the check was for the text as it was.
        if std::mem::take(&mut self.save_after_check) {
            self.say("Not saved: the text changed while Claude Code was checking it. Ctrl+S again.", 3);
        }
        if self.kind == Kind::Claude {
            self.due = Some(Instant::now() + Duration::from_millis(300));
        }
    }

    // ------------------------------------------------------------------ actions ---

    fn act(&mut self, a: Act) -> Out {
        match a {
            Act::Edit => {
                self.viewing = false;
                self.ta.read_only = self.read_only;
                self.say("Editing: Ctrl+S saves (the version before is kept), Esc closes.", 0);
                Out::default()
            }
            Act::Quote => Out { quote: self.quote(), close: true, ..Out::default() },
            Act::Save => self.save(false, false),
            Act::Format => self.format(),
            Act::Bak => self.load_bak(),
            Act::Reload => {
                if self.dirty() {
                    self.ask = Some(Ask::Reload);
                    Out::default()
                } else {
                    self.reload()
                }
            }
            Act::Close => {
                if self.dirty() {
                    self.ask = Some(Ask::Discard);
                    Out::default()
                } else {
                    Out { close: true, ..Out::default() }
                }
            }
            Act::Open if self.away => Out::default(),
            Act::Open => Out { open: Some(if self.path.exists() { self.path.clone() } else { self.path.parent().map(Path::to_path_buf).unwrap_or_default() }), ..Out::default() },
            Act::Yes => match self.ask.take() {
                Some(Ask::Discard) => Out { close: true, ..Out::default() },
                Some(Ask::Reload) => self.reload(),
                Some(Ask::SaveAnyway) => self.save(true, false),
                Some(Ask::Overwrite) => self.save(true, true),
                None => Out::default(),
            },
            Act::No => {
                self.ask = None;
                Out::default()
            }
            Act::Undo | Act::Redo => {
                if !self.ta.read_only && (if a == Act::Undo { self.ta.undo() } else { self.ta.redo() }) == Did::Changed {
                    self.on_change();
                }
                Out::default()
            }
            Act::Find => self.open_bar(Bar::Find),
            Act::Replace => self.open_bar(Bar::Replace),
            Act::GoLine => self.open_bar(Bar::Line),
            Act::Prev | Act::Next => {
                self.step(a == Act::Next);
                Out::default()
            }
            Act::Case => {
                self.fd.case = !self.fd.case;
                let from = self.ta.selection().map_or(self.ta.cursor(), |s| s.0);
                self.find_from(from, true);
                Out::default()
            }
            Act::ReplaceOne => {
                self.replace_one();
                Out::default()
            }
            Act::ReplaceAll => {
                self.replace_all();
                Out::default()
            }
            Act::Go => {
                self.go_line();
                Out::default()
            }
            Act::BarClose => {
                self.cancel_bar();
                Out::default()
            }
        }
    }

    // --------------------------------------------------------- find and replace ---

    /// Open the bar (Ctrl+F, Ctrl+H, Ctrl+G), its field with the keys. Finding starts with the
    /// selection, when it's on one line; replacing is only for a file being edited.
    fn open_bar(&mut self, bar: Bar) -> Out {
        let editing = !self.ta.read_only;
        let bar = if bar == Bar::Replace && !editing { Bar::Find } else { bar };
        self.fd.bar = Some(bar);
        if bar == Bar::Line {
            self.fd.line.set_text("");
            self.fd.focus = Some(Field::Line);
            self.fd.origin = self.ta.cursor();
            return Out::default();
        }
        let sel = self.ta.selection();
        let seed = self.ta.selected().filter(|s| !s.contains('\n')).map(str::to_string);
        if let Some(s) = seed
            && self.found().binary_search(&sel.unwrap_or_default()).is_err()
        {
            self.fd.what.set_text(&s);
        }
        let n = self.fd.what.text().len();
        self.fd.what.select(0, n);
        self.fd.origin = sel.map_or(self.ta.cursor(), |s| s.0);
        self.fd.focus = Some(if bar == Bar::Replace && n > 0 { Field::With } else { Field::What });
        if bar == Bar::Replace {
            let m = self.fd.with.text().len();
            self.fd.with.select(0, m);
        }
        Out::default()
    }

    fn close_bar(&mut self) {
        self.fd.bar = None;
        self.fd.focus = None;
    }

    /// Esc on the bar: it goes; going to a line puts the cursor back where it was.
    fn cancel_bar(&mut self) {
        if self.fd.bar == Some(Bar::Line) && !self.fd.line.text().is_empty() {
            let o = self.fd.origin.min(self.ta.text().len());
            self.ta.select(o, o);
            self.reveal = true;
        }
        self.close_bar();
    }

    /// Where what's looked for is, for the text as it is.
    fn found(&mut self) -> &[(usize, usize)] {
        let fresh = self.fd.found_for.as_ref().is_some_and(|(rev, what, case)| *rev == self.ta.rev && what == self.fd.what.text() && *case == self.fd.case);
        if !fresh {
            self.fd.found = textarea::find_all(self.ta.text(), self.fd.what.text(), self.fd.case);
            self.fd.found_for = Some((self.ta.rev, self.fd.what.text().to_string(), self.fd.case));
        }
        &self.fd.found
    }

    /// Select the first match at or after `from` (`forward`, round to the top after the last),
    /// or the last before it.
    fn find_from(&mut self, from: usize, forward: bool) -> bool {
        let found = self.found();
        if found.is_empty() {
            return false;
        }
        let i = found.partition_point(|m| m.0 < from);
        let i = if forward {
            if i == found.len() { 0 } else { i }
        } else if i == 0 {
            found.len() - 1
        } else {
            i - 1
        };
        let (a, b) = found[i];
        self.ta.select(a, b);
        self.reveal = true;
        true
    }

    /// The next match (F3, Enter in the bar) or the one before.
    fn step(&mut self, forward: bool) {
        if self.fd.what.text().is_empty() {
            self.open_bar(Bar::Find);
            return;
        }
        let from = match self.ta.selection() {
            Some((a, _)) if forward => a + 1,
            Some((a, _)) => a,
            None => self.ta.cursor(),
        };
        if !self.find_from(from, forward) {
            self.say(format!("“{}” isn't in the file.", self.fd.what.text()), 3);
        }
    }

    /// What's looked for changed (typed): the first match from where the bar opened.
    fn find_typed(&mut self) {
        let o = self.fd.origin.min(self.ta.text().len());
        if !self.find_from(o, true) {
            self.ta.select(o, o);
        }
    }

    /// Replace the match that's selected and go to the next (if the selection isn't a match:
    /// to the next, to look at it first).
    fn replace_one(&mut self) {
        if self.ta.read_only {
            return;
        }
        let sel = self.ta.selection();
        match sel.filter(|s| self.found().binary_search(s).is_ok()) {
            Some((a, b)) => {
                let with = self.fd.with.text().to_string();
                self.ta.replace_at(a, b, &with);
                self.on_change();
                self.find_from(a + with.len(), true);
            }
            None => self.step(true),
        }
    }

    fn replace_all(&mut self) {
        if self.ta.read_only {
            return;
        }
        let found = self.found().to_vec();
        if found.is_empty() {
            self.say(format!("“{}” isn't in the file.", self.fd.what.text()), 3);
            return;
        }
        let with = self.fd.with.text().to_string();
        self.ta.replace_all(&found, &with);
        self.on_change();
        let n = found.len();
        self.say(format!("Replaced {n} match{}. Ctrl+Z puts them back.", if n == 1 { "" } else { "es" }), 1);
    }

    /// Go to what's typed in the bar (a line, or line:column), and close it.
    fn go_line(&mut self) {
        if self.show_line() {
            self.close_bar();
        } else {
            self.say("A line number: 120, or 120:8 for a column in it.", 2);
        }
    }

    /// The cursor to the line typed in the bar, as it's typed (false: it isn't a line).
    fn show_line(&mut self) -> bool {
        let t = self.fd.line.text().trim().to_string();
        let (ln, col) = t.split_once([':', ',']).map_or((t.as_str(), None), |(l, c)| (l, Some(c)));
        let Ok(n) = ln.trim().parse::<usize>() else { return false };
        let text = self.ta.text();
        let start = textarea::offset_of(text, n.max(1), 1);
        let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        let col = col.and_then(|c| c.trim().parse::<usize>().ok()).unwrap_or(1).max(1);
        let at = text[start..end].char_indices().nth(col - 1).map_or(end, |(i, _)| start + i);
        self.ta.select(at, at);
        self.reveal = true;
        true
    }

    /// A field's text changed: what's found, or the line shown, follows it.
    fn field_changed(&mut self, f: Field) {
        match f {
            Field::What => self.find_typed(),
            Field::Line => {
                self.show_line();
            }
            Field::With => {}
        }
    }

    /// A key for the bar's field `f`: Enter does the field's thing, Tab goes between find and
    /// replace; the rest edits it.
    fn field_key(&mut self, f: Field, k: Key, m: Mods) -> Out {
        match k {
            Key::Enter => match f {
                Field::What => self.step(!m.shift),
                Field::With if m.ctrl && m.alt => self.replace_all(),
                Field::With => self.replace_one(),
                Field::Line => self.go_line(),
            },
            Key::Tab if self.fd.bar == Some(Bar::Replace) => {
                let to = if f == Field::What { Field::With } else { Field::What };
                self.fd.focus = Some(to);
                let ta = self.fd.field(to);
                let n = ta.text().len();
                ta.select(0, n);
            }
            Key::Left | Key::Right | Key::Home | Key::End | Key::Backspace | Key::Del | Key::Insert => return self.field_edit(f, k, m),
            Key::Char('a' | 'c' | 'x' | 'z' | 'y') if m.ctrl => return self.field_edit(f, k, m),
            _ => {}
        }
        Out::default()
    }

    fn field_edit(&mut self, f: Field, k: Key, m: Mods) -> Out {
        match self.fd.field(f).key(k, m, 1) {
            Did::Changed => self.field_changed(f),
            Did::Copy(s) => return Out { copy: Some(s), ..Out::default() },
            Did::Cut(s) => {
                self.field_changed(f);
                return Out { copy: Some(s), ..Out::default() };
            }
            Did::Moved | Did::Unhandled => {}
        }
        Out::default()
    }

    fn reload(&mut self) -> Out {
        // (Another computer's: as it was read there.)
        if self.away {
            return Out::default();
        }
        match fs::read_to_string(&self.path) {
            Ok(s) => {
                self.ta.set_text(&s);
                self.disk = Some(s);
                self.saved_rev = self.ta.rev;
                self.mtime = fs::metadata(&self.path).and_then(|m| m.modified()).ok();
                self.on_change();
                self.say("Loaded from disk. Ctrl+Z brings your changes back.", 0);
            }
            Err(e) => self.say(format!("Can't read it: {e}"), 2),
        }
        Out::default()
    }

    fn load_bak(&mut self) -> Out {
        if self.read_only {
            return Out::default();
        }
        let bak = crate::settings::bak_of(&crate::settings::resolve(&self.path));
        match fs::read_to_string(&bak) {
            Ok(s) => {
                self.ta.set_text(&s);
                self.on_change();
                self.say(format!("Loaded {}. Ctrl+S saves it over the file; Ctrl+Z puts yours back.", name(&bak)), 0);
            }
            Err(e) => self.say(format!("No backup to load ({}: {e}).", name(&bak)), 2),
        }
        Out::default()
    }

    fn format(&mut self) -> Out {
        if !self.kind.json() || self.read_only {
            return Out::default();
        }
        match serde_json::from_str::<Value>(self.ta.text()) {
            Ok(v) => {
                let unit = textarea::indent_unit(self.ta.text());
                let mut buf = Vec::new();
                let mut ser = serde_json::Serializer::with_formatter(&mut buf, serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes()));
                if serde::Serialize::serialize(&v, &mut ser).is_ok() {
                    let mut s = String::from_utf8(buf).unwrap_or_default();
                    s.push('\n');
                    self.ta.set_text(&s);
                    self.on_change();
                    self.say("Formatted. Ctrl+Z undoes it.", 0);
                }
            }
            Err(_) => self.say("It isn't valid JSON yet, so it can't be formatted: fix what's marked first.", 2),
        }
        Out::default()
    }

    /// Save: never JSON that doesn't parse; ask first if Claude Code would ignore the file
    /// (`errors_ok` once asked) or it changed on disk since (`overwrite` once asked).
    fn save(&mut self, errors_ok: bool, overwrite: bool) -> Out {
        if self.read_only {
            self.say("This file is only for looking at here.", 0);
            return Out::default();
        }
        if !self.dirty() && self.disk.is_some() {
            self.say("Nothing to save: it's as on disk.", 0);
            return Out::default();
        }
        let diags = self.diags();
        if let Some(d) = diags.iter().find(|d| d.sev == Sev::Error && (d.msg.starts_with("Not valid JSON") || d.msg.starts_with("Crud-Code can"))) {
            let (at, msg) = (d.at, d.msg.clone());
            self.ta.select(at, at);
            self.follow = true;
            self.say(format!("Not saved. {msg}"), 2);
            return Out::default();
        }
        if !errors_ok && self.kind == Kind::Claude {
            match self.verdict_now() {
                Some(Ok(v)) if !v.errors.is_empty() => {
                    self.ask = Some(Ask::SaveAnyway);
                    self.status = None;
                    return Out::default();
                }
                // Not checked yet: check, then save (a tenth of a second).
                None if self.value.as_ref().is_some_and(Value::is_object) => {
                    self.save_after_check = true;
                    if self.running.is_none() {
                        self.due = Some(Instant::now());
                    }
                    self.say("Checking with Claude Code before saving…", 0);
                    return Out::default();
                }
                // Checked and fine, or the check can't run: save.
                _ => {}
            }
        }
        let (text, code) = (self.ta.text(), self.lang.is_some());
        let r = match &self.there {
            Some(p) => p.save(&self.path, text, self.disk.as_deref(), overwrite, code),
            None => write_file(&self.path, text, self.disk.as_deref(), overwrite, code, &self.keep_in),
        };
        let kept = match r {
            Ok(kept) => kept,
            Err(Unsaved::Changed) => {
                self.ask = Some(Ask::Overwrite);
                self.status = None;
                return Out::default();
            }
            Err(Unsaved::Failed(e)) => {
                self.say(format!("Not saved: {e}"), 2);
                return Out::default();
            }
        };
        self.disk = Some(self.ta.text().to_string());
        self.saved_rev = self.ta.rev;
        if !self.away {
            self.mtime = fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        }
        self.say(
            match kept {
                Some(p) => format!("Saved. The previous version is in {}.", crate::config::tilde(&p)),
                None => "Saved (a new file).".to_string(),
            },
            1,
        );
        Out { saved: true, ..Out::default() }
    }

    /// Jump to the next problem after the cursor (or the first).
    fn next_problem(&mut self) {
        let ds = self.diags();
        let c = self.ta.cursor();
        if let Some(d) = ds.iter().find(|d| d.at > c).or(ds.first()) {
            let (a, b) = (d.at, d.end.max(d.at));
            self.ta.select(a, b);
            self.follow = true;
        }
    }

    // -------------------------------------------------------------------- input ---

    pub fn key(&mut self, k: Key, m: Mods) -> Out {
        if self.ask.is_some() {
            return match k {
                Key::Enter => self.act(Act::Yes),
                Key::Char('s') if m.ctrl && matches!(self.ask, Some(Ask::SaveAnyway | Ask::Overwrite)) => self.act(Act::Yes),
                _ => self.act(Act::No),
            };
        }
        match k {
            Key::Char('e') if m.ctrl && self.viewing && !self.read_only => return self.act(Act::Edit),
            Key::Char('s') if m.ctrl => return self.save(false, false),
            Key::Char('f') if m.ctrl && m.shift => return self.format(),
            Key::Char('f') if m.ctrl => return self.open_bar(Bar::Find),
            Key::Char('h') if m.ctrl => return self.open_bar(Bar::Replace),
            Key::Char('g') if m.ctrl => return self.open_bar(Bar::Line),
            Key::Char('c') if m.alt && !m.ctrl && matches!(self.fd.bar, Some(Bar::Find | Bar::Replace)) => return self.act(Act::Case),
            Key::F(3) => {
                self.step(!m.shift);
                return Out::default();
            }
            Key::F(8) => {
                self.next_problem();
                return Out::default();
            }
            // The bar first, then the file.
            Key::Esc if self.fd.bar.is_some() => {
                self.cancel_bar();
                return Out::default();
            }
            Key::Esc => return self.act(Act::Close),
            _ => {}
        }
        if let Some(f) = self.fd.focus {
            return self.field_key(f, k, m);
        }
        // Ctrl+arrows up and down: the view moves, the cursor stays.
        if matches!(k, Key::Up | Key::Down) && m.ctrl && !m.alt {
            let max = self.ta.rows().len().saturating_sub(self.tb.rows.max(1));
            self.scroll = if k == Key::Up { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
            return Out::default();
        }
        let page = self.tb.rows.saturating_sub(1).max(1);
        match self.ta.key(k, m, page) {
            Did::Changed => self.on_change(),
            Did::Copy(s) => return Out { copy: Some(s), ..Out::default() },
            Did::Cut(s) => {
                self.on_change();
                return Out { copy: Some(s), ..Out::default() };
            }
            Did::Moved => self.follow = true,
            Did::Unhandled => {}
        }
        Out::default()
    }

    pub fn text_input(&mut self, t: &str) {
        if self.ask.is_some() {
            self.ask = None;
        }
        if let Some(f) = self.fd.focus {
            if self.fd.field(f).insert(one_line(t)) == Did::Changed {
                self.field_changed(f);
            }
            return;
        }
        if self.ta.insert(t) == Did::Changed {
            self.on_change();
        }
    }

    pub fn paste(&mut self, t: &str) {
        if let Some(f) = self.fd.focus {
            if self.fd.field(f).paste(one_line(t)) == Did::Changed {
                self.field_changed(f);
            }
            return;
        }
        if self.ta.paste(t) == Did::Changed {
            self.on_change();
        }
    }

    /// The scrollbar dragged: this far down (whole rows; the next draw keeps it in the text).
    pub fn scroll_to(&mut self, px: f32) {
        self.scroll = (px / self.tb.ch.max(1.0)).round().max(0.0) as usize;
        self.follow = false;
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// (row, column) under (x, y) in the text, rows counted from the top of the file.
    fn cell_at(&self, x: f32, y: f32) -> (usize, usize) {
        let b = self.tb;
        let row = ((y - b.y0) / b.ch).floor().max(0.0) as usize + self.scroll;
        let col = ((x - b.x0) / b.cw).round().max(0.0) as usize;
        (row, col)
    }

    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> Out {
        match ev {
            Mouse::Hover => {
                self.hover = self.hit(x, y);
            }
            Mouse::Press { clicks } => match self.hit(x, y) {
                Some(Hit::Btn(a)) => return self.act(a),
                Some(Hit::Problem(i)) => {
                    let ds = self.diags();
                    if let Some(d) = ds.get(i) {
                        let (a, b) = (d.at, d.end.max(d.at));
                        self.ta.select(a, b);
                        self.follow = true;
                    }
                }
                Some(Hit::Text) => {
                    let (row, col) = self.cell_at(x, y);
                    self.ta.click(row, col, false, clicks);
                    self.dragging = clicks == 1;
                    self.ask = None;
                    // The keys go back to the text (going to a line was left).
                    self.fd.focus = None;
                    if self.fd.bar == Some(Bar::Line) {
                        self.close_bar();
                    }
                }
                Some(Hit::Field(f)) => {
                    self.fd.focus = Some(f);
                    let edges = self.fd.edges.iter().find(|e| e.0 == f).map(|e| e.1.clone()).unwrap_or_default();
                    let ta = self.fd.field(f);
                    if clicks >= 2 {
                        let n = ta.text().len();
                        ta.select(0, n);
                    } else if let Some(&(at, _)) = edges.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())) {
                        ta.select(at, at);
                    }
                }
                Some(Hit::Bar) | None => {}
            },
            Mouse::Drag if self.dragging => {
                // Past the box's edge: scroll a row that way.
                let b = self.tb;
                if y < b.r.y && self.scroll > 0 {
                    self.scroll -= 1;
                } else if y > b.r.b() && self.scroll + b.rows < self.ta.rows().len() {
                    self.scroll += 1;
                }
                let (row, col) = self.cell_at(x, y.clamp(b.y0, b.y0 + (b.rows.max(1) - 1) as f32 * b.ch));
                self.ta.drag(row, col);
            }
            Mouse::Drag => {}
            Mouse::Release => {
                self.dragging = false;
            }
            Mouse::Wheel(n) => {
                if self.tb.r.contains(x, y) {
                    let max = self.ta.rows().len().saturating_sub(self.tb.rows.max(1));
                    self.scroll = (self.scroll as i64 - n as i64 * 3).clamp(0, max as i64) as usize;
                    self.follow = false;
                }
            }
        }
        Out::default()
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        match self.hit(x, y) {
            Some(Hit::Text | Hit::Field(_)) => Pointer::Text,
            Some(Hit::Bar) | None => Pointer::Arrow,
            Some(_) => Pointer::Hand,
        }
    }

    // --------------------------------------------------------------------- draw ---

    /// Draw into `area` (the page's content side; its footer is the last 46 points).
    /// `map`: the conversation's colours (code here is coloured as it is there).
    pub fn draw(&mut self, d: &mut Desk, area: Rect, now: Instant, map: &crate::theme::ColourMap) {
        self.hits.clear();
        if self.status.as_ref().is_some_and(|s| now.saturating_duration_since(s.2) > Duration::from_secs(12)) {
            self.status = None;
        }
        let l = d.look;
        let diags = self.diags();
        let (x0, x1) = (area.x, area.r());

        // ---- the title, whose file it is, and the buttons ----
        let th = d.line_h(TITLE);
        let bh = d.u(34.0);
        let by = area.y + th / 2.0 - bh / 2.0;
        let mut bx = x1;
        let mut btns: Vec<(Act, &str, Btn)> = vec![(Act::Close, "Close", Btn::Normal)];
        if self.viewing {
            if !self.read_only {
                btns.push((Act::Edit, "Edit", Btn::Normal));
            }
        } else if !self.read_only {
            btns.push((Act::Save, "Save", if self.dirty() { Btn::Suggested } else { Btn::Normal }));
        }
        if self.ta.selection().is_some_and(|(a, b)| a < b) && self.lang.is_some() {
            btns.push((Act::Quote, "Quote in message", Btn::Normal));
        }
        if !self.viewing {
            btns.push((Act::Reload, "Reload", Btn::Normal));
        }
        if !self.read_only && self.lang.is_none() && crate::settings::bak_of(&crate::settings::resolve(&self.path)).exists() {
            btns.push((Act::Bak, "Load .bak", Btn::Normal));
        }
        if self.kind.json() && !self.read_only {
            btns.push((Act::Format, "Format", Btn::Normal));
        }
        // (Not one on another computer: it isn't here to open.)
        if !self.away {
            btns.push((Act::Open, "Open elsewhere", Btn::Flat));
        }
        let title_min = d.width(&self.title, TITLE, true) + d.u(24.0);
        for (a, label, kind) in btns {
            let w = d.button_w(label);
            if bx - w < x0 + title_min {
                break;
            }
            bx -= w;
            let r = Rect::new(bx, by, w, bh);
            d.button(r, label, kind, self.hover == Some(Hit::Btn(a)));
            self.hits.push((r, Hit::Btn(a)));
            bx -= d.u(8.0);
        }
        let t = d.fit(&self.title, TITLE, true, bx - x0 - d.u(12.0));
        let tw = d.text(x0, area.y + th / 2.0, &t, TITLE, true, l.fg);
        if tw + d.u(16.0) < bx - x0 {
            let who = d.fit(&format!("  {}", self.who), BODY, false, bx - x0 - tw - d.u(16.0));
            d.text(x0 + tw, area.y + th / 2.0 + d.u(2.0), &who, BODY, false, l.dim);
        }
        let mut y = area.y + th + d.u(4.0);
        let (state, sc) = if self.read_only {
            ("read-only here".to_string(), l.dim)
        } else if self.viewing {
            ("for looking: Edit (Ctrl+E) to change it".to_string(), l.dim)
        } else if self.dirty() {
            ("unsaved changes".to_string(), l.warn)
        } else if self.disk.is_none() {
            ("not there yet: saving creates it".to_string(), l.dim)
        } else {
            ("saved".to_string(), l.dim)
        };
        // The tools, at the right of the path's line.
        let tools_x = self.draw_tools(d, x1, y + d.u(10.0));
        let path = crate::config::tilde(&self.path);
        let room = tools_x - d.u(16.0) - x0;
        let sw = d.width(&state, BODY, false);
        if room > sw + d.u(80.0) {
            let pf = d.fit_start(&path, BODY, false, room - sw - d.u(24.0));
            let pw = d.text(x0, y + d.u(10.0), &pf, BODY, false, l.dim);
            d.text(x0 + pw + d.u(10.0), y + d.u(10.0), "·", BODY, false, l.faint);
            d.text(x0 + pw + d.u(22.0), y + d.u(10.0), &state, BODY, false, sc);
        } else if room > d.u(40.0) {
            let st = d.fit(&state, BODY, false, room);
            d.text(x0, y + d.u(10.0), &st, BODY, false, sc);
        }
        y += d.u(30.0);

        // ---- the problems, under the text ----
        let foot_h = d.u(46.0);
        let line_h = d.u(24.0);
        let shown = diags.len().min(4);
        let checking = self.kind == Kind::Claude && (self.running.is_some() || self.due.is_some() || self.verdict_now().is_none()) && self.value.as_ref().is_some_and(Value::is_object);
        let has_head = self.kind != Kind::Text;
        let prob_h = if has_head { d.u(34.0) + shown as f32 * line_h + if diags.len() > shown { line_h } else { 0.0 } } else { 0.0 };
        let bottom = area.b() - foot_h - d.u(10.0);
        let box_r = Rect::new(x0, y, x1 - x0, (bottom - prob_h - y).max(d.u(60.0)));
        self.draw_text(d, box_r, &diags, map);
        self.draw_bar(d, box_r);

        if has_head {
            let mut py = box_r.b() + d.u(10.0);
            let ignored = matches!(self.verdict_now(), Some(Ok(v)) if v.kept.is_none() && !v.errors.is_empty());
            let (head, hc) = if let Some(ask) = self.ask {
                (self.ask_text(ask), l.warn)
            } else if ignored {
                (
                    format!(
                        "Claude Code ignores this whole file while it has {} error{}.",
                        diags.iter().filter(|d| d.sev == Sev::Error).count(),
                        if diags.iter().filter(|d| d.sev == Sev::Error).count() == 1 { "" } else { "s" }
                    ),
                    l.err,
                )
            } else if diags.is_empty() && checking {
                ("Checking with Claude Code…".to_string(), l.dim)
            } else if diags.is_empty() {
                let by = match (self.kind, self.verdict_now()) {
                    (Kind::Claude, Some(Ok(v))) if !v.version.is_empty() => format!(": Claude Code {} reads it as written", v.version),
                    (Kind::Claude, Some(Err(e))) => format!(" found here (Claude Code's own check couldn't run: {e})"),
                    (Kind::Config, _) => ": Crud-Code reads it as written".into(),
                    _ => String::new(),
                };
                (format!("No problems{by}."), l.ok)
            } else {
                let n = diags.len();
                (
                    format!("{n} problem{}{}", if n == 1 { "" } else { "s" }, if checking { " · checking with Claude Code…" } else { "" }),
                    if diags.iter().any(|d| d.sev == Sev::Error) { l.err } else { l.warn },
                )
            };
            let mut hx = x0;
            if self.ask.is_some() {
                // The question's answers, at the right.
                let mut ax = x1;
                for (a, label, kind) in [(Act::No, "Cancel", Btn::Normal), (Act::Yes, self.ask_yes(), Btn::Danger)] {
                    let w = d.button_w(label);
                    ax -= w;
                    let r = Rect::new(ax, py + d.u(17.0) - d.u(15.0), w, d.u(30.0));
                    d.button(r, label, kind, self.hover == Some(Hit::Btn(a)));
                    self.hits.push((r, Hit::Btn(a)));
                    ax -= d.u(8.0);
                }
                let h = d.fit(&head, BODY, true, ax - x0 - d.u(12.0));
                d.text(x0, py + d.u(17.0), &h, BODY, true, hc);
            } else {
                if !diags.is_empty() || ignored {
                    d.fill(Rect::new(hx, py + d.u(17.0) - d.u(4.0), d.u(8.0), d.u(8.0)), d.u(4.0), hc);
                    hx += d.u(16.0);
                }
                let h = d.fit(&head, BODY, true, x1 - hx);
                d.text(hx, py + d.u(17.0), &h, BODY, true, hc);
            }
            py += d.u(34.0);
            for (i, dg) in diags.iter().take(shown).enumerate() {
                let r = Rect::new(x0, py, x1 - x0, line_h);
                if self.hover == Some(Hit::Problem(i)) {
                    d.fill(r, d.u(6.0), l.hover);
                }
                let (ln, _) = textarea::line_col(self.ta.text(), dg.at);
                let c = if dg.sev == Sev::Error { l.err } else { l.warn };
                d.fill(Rect::new(x0 + d.u(8.0), r.cy() - d.u(3.0), d.u(6.0), d.u(6.0)), d.u(3.0), c);
                let lw = d.text(x0 + d.u(22.0), r.cy(), &format!("line {ln}"), SMALL, true, l.dim);
                let m = d.fit(&dg.msg, SMALL, false, x1 - x0 - lw - d.u(40.0));
                d.text(x0 + d.u(22.0) + lw + d.u(12.0), r.cy(), &m, SMALL, false, l.fg);
                self.hits.push((r, Hit::Problem(i)));
                py += line_h;
            }
            if diags.len() > shown {
                d.text(x0 + d.u(22.0), py + line_h / 2.0, &format!("and {} more (F8 goes to each in turn)", diags.len() - shown), SMALL, false, l.dim);
            }
        }

        // ---- the bottom: what's said, the problem under the cursor, the keys ----
        let fy = area.b() - foot_h / 2.0;
        let (ln, col) = self.ta.line_col();
        let here = diags.iter().find(|dg| dg.at <= self.ta.cursor() && self.ta.cursor() <= dg.end.max(dg.at + 1));
        let (msg, mc) = match (&self.status, here) {
            (Some((s, sev, _)), _) => (s.clone(), [l.dim, l.ok, l.err, l.warn][*sev as usize % 4]),
            (None, Some(dg)) => (dg.msg.clone(), if dg.sev == Sev::Error { l.err } else { l.warn }),
            (None, None) => (String::new(), l.dim),
        };
        let keys: Vec<(&str, &str)> = if self.ask.is_some() {
            vec![("Enter", self.ask_yes()), ("Esc", "cancel")]
        } else if let Some(f) = self.fd.focus {
            match f {
                Field::What => vec![("Enter", "next"), ("Shift+Enter", "previous"), ("Alt+C", "match case"), ("Esc", "close the bar")],
                Field::With => vec![("Enter", "replace"), ("Ctrl+Alt+Enter", "replace all"), ("Esc", "close the bar")],
                Field::Line => vec![("Enter", "go"), ("Esc", "cancel")],
            }
        } else if self.read_only {
            vec![("Ctrl+F", "find"), ("Ctrl+C", "copy"), ("Esc", "close")]
        } else if self.viewing {
            vec![("Ctrl+F", "find"), ("Ctrl+E", "edit"), ("Esc", "close")]
        } else if self.lang.is_some() {
            vec![("Ctrl+S", "save"), ("Ctrl+F", "find"), ("Ctrl+Z", "undo"), ("Esc", "close")]
        } else {
            vec![("Ctrl+S", "save"), ("Ctrl+F", "find"), ("F8", "next problem"), ("Esc", "close")]
        };
        let pos = format!("Ln {ln}, Col {col}");
        let pw = d.width(&pos, SMALL, false);
        let kw: f32 = keys.iter().map(|(k, w)| d.width(k, SMALL, true) + d.u(36.0) + d.width(w, SMALL, false)).sum();
        let kx = (x1 - kw - pw - d.u(16.0)).max(x0 + (x1 - x0) / 2.0);
        let msg = d.fit(&msg, SMALL, false, kx - x0 - d.u(16.0));
        d.text(x0, fy, &msg, SMALL, false, mc);
        let end = d.key_hints(kx, fy, &keys, x1 - pw - d.u(8.0));
        d.text_right(x1, fy, &pos, SMALL, false, l.dim);
        let _ = end;
    }

    /// The toolbar, ending at `right` on the line at `cy`: undo and redo (when editing), find,
    /// replace (when editing), go to a line. Where it starts.
    fn draw_tools(&mut self, d: &mut Desk, right: f32, cy: f32) -> f32 {
        let l = d.look;
        let editing = !self.ta.read_only;
        let bar = self.fd.bar;
        let mut groups: Vec<Vec<(Act, &str, bool, bool)>> = Vec::new();
        if editing {
            groups.push(vec![(Act::Undo, "Undo", self.ta.can_undo(), false), (Act::Redo, "Redo", self.ta.can_redo(), false)]);
        }
        let mut find = vec![(Act::Find, "Find", true, bar == Some(Bar::Find))];
        if editing {
            find.push((Act::Replace, "Replace", true, bar == Some(Bar::Replace)));
        }
        find.push((Act::GoLine, "Go to line", true, bar == Some(Bar::Line)));
        groups.push(find);
        let h = d.u(26.0);
        let mut x = right;
        for (gi, g) in groups.iter().rev().enumerate() {
            if gi > 0 {
                x -= d.u(8.0);
                d.fill(Rect::new(x - d.u(1.0), cy - d.u(8.0), d.u(1.0), d.u(16.0)), 0.0, l.card_line);
                x -= d.u(9.0);
            }
            for &(a, label, on, lit) in g.iter().rev() {
                let w = d.width(label, SMALL, true) + d.u(20.0);
                x -= w;
                let r = Rect::new(x, cy - h / 2.0, w, h);
                let hot = on && self.hover == Some(Hit::Btn(a));
                if lit {
                    d.fill(r, d.u(6.0), mix(l.bg, l.accent, if hot { 0.24 } else { 0.16 }));
                } else if hot {
                    d.fill(r, d.u(6.0), l.hover);
                }
                let c = if lit {
                    l.accent
                } else if on {
                    l.fg
                } else {
                    l.faint
                };
                d.text(x + d.u(10.0), cy, label, SMALL, true, c);
                if on {
                    self.hits.push((r, Hit::Btn(a)));
                }
                x -= d.u(2.0);
            }
        }
        x
    }

    /// The bar over the text's top right: find (and replace), or go to a line.
    fn draw_bar(&mut self, d: &mut Desk, r: Rect) {
        self.fd.edges.clear();
        let Some(bar) = self.fd.bar else { return };
        let l = d.look;
        let pad = d.u(8.0);
        let fh = d.u(30.0);
        let gap = d.u(6.0);
        let rows = if bar == Bar::Replace { 2.0 } else { 1.0 };
        let w = d.u(if bar == Bar::Line { 380.0 } else { 480.0 }).min(r.w - d.u(40.0)).max(d.u(200.0));
        let br = Rect::new(r.r() - d.u(18.0) - w, r.y + d.u(8.0), w, pad * 2.0 + rows * fh + (rows - 1.0) * gap);
        d.shadow(br, d.u(10.0));
        d.frame(br, d.u(10.0), l.card, l.card_line);
        self.hits.push((br, Hit::Bar));
        let mut y = br.y + pad;
        let x0 = br.x + pad;
        let mut x1 = br.r() - pad;
        let hover = self.hover;
        // A square button of the bar: a glyph (or the cross), lit when on.
        let square = |d: &mut Desk, hits: &mut Vec<(Rect, Hit)>, x1: &mut f32, y: f32, a: Act, glyph: &str, lit: bool| {
            let r = Rect::new(*x1 - fh, y, fh, fh);
            let hot = hover == Some(Hit::Btn(a));
            if lit {
                d.fill(r, d.u(6.0), mix(l.card, l.accent, if hot { 0.28 } else { 0.18 }));
            } else if hot {
                d.fill(r, d.u(6.0), l.hover);
            }
            let c = if lit { l.accent } else { l.fg };
            if glyph == "×" {
                d.cross(r.x + fh / 2.0, r.cy(), c);
            } else {
                let gw = d.width(glyph, SMALL, true);
                d.text(r.x + (fh - gw) / 2.0, r.cy(), glyph, SMALL, true, c);
            }
            hits.push((r, Hit::Btn(a)));
            *x1 -= fh + d.u(2.0);
        };
        // A button of the bar with a word.
        let word = |d: &mut Desk, hits: &mut Vec<(Rect, Hit)>, b: Rect, a: Act, label: &str| {
            d.frame(b, d.u(6.0), if hover == Some(Hit::Btn(a)) { l.hover } else { l.card }, l.card_line);
            let tw = d.width(label, SMALL, true);
            d.text(b.x + (b.w - tw) / 2.0, b.cy(), label, SMALL, true, l.fg);
            hits.push((b, Hit::Btn(a)));
        };
        if bar == Bar::Line {
            square(d, &mut self.hits, &mut x1, y, Act::BarClose, "×", false);
            let gw = d.width("Go", SMALL, true) + d.u(28.0);
            let go = Rect::new(x1 - gw, y, gw, fh);
            word(d, &mut self.hits, go, Act::Go, "Go");
            let lines = self.ta.text().matches('\n').count() + 1;
            let fr = Rect::new(x0, y, go.x - gap - x0, fh);
            let ph = format!("A line, 1 to {lines} (or line:column)");
            self.draw_field(d, fr, Field::Line, &ph);
            return;
        }
        // Find: the field, match case, how many, previous, next, close.
        square(d, &mut self.hits, &mut x1, y, Act::BarClose, "×", false);
        square(d, &mut self.hits, &mut x1, y, Act::Next, "↓", false);
        square(d, &mut self.hits, &mut x1, y, Act::Prev, "↑", false);
        let what = self.fd.what.text().to_string();
        let (count, cc) = if what.is_empty() {
            (String::new(), l.dim)
        } else {
            let sel = self.ta.selection();
            let found = self.found();
            match (found.len(), sel.and_then(|s| found.binary_search(&s).ok())) {
                (0, _) => ("No matches".to_string(), l.err),
                (n, Some(i)) => (format!("{} of {n}", i + 1), l.dim),
                (n, None) => (format!("{n} found"), l.dim),
            }
        };
        let cw = d.width("888 of 888", SMALL, false).max(d.width(&count, SMALL, false)) + d.u(8.0);
        d.text_right(x1 - d.u(4.0), y + fh / 2.0, &count, SMALL, false, cc);
        x1 -= cw;
        let case = self.fd.case;
        square(d, &mut self.hits, &mut x1, y, Act::Case, "Aa", case);
        let fr = Rect::new(x0, y, (x1 - gap + d.u(2.0) - x0).max(d.u(60.0)), fh);
        self.draw_field(d, fr, Field::What, "Find");
        if bar == Bar::Replace {
            y += fh + gap;
            let all_w = d.width("All", SMALL, true) + d.u(24.0);
            let one_w = d.width("Replace", SMALL, true) + d.u(24.0);
            let rr = br.r() - pad;
            let all = Rect::new(rr - all_w, y, all_w, fh);
            let one = Rect::new(all.x - d.u(6.0) - one_w, y, one_w, fh);
            word(d, &mut self.hits, one, Act::ReplaceOne, "Replace");
            word(d, &mut self.hits, all, Act::ReplaceAll, "All");
            let fr = Rect::new(x0, y, fr.w, fh);
            self.draw_field(d, fr, Field::With, "Replace with");
        }
    }

    /// A field of the bar in `r`: its text (along so the caret shows), its selection, and the
    /// caret while it has the keys.
    fn draw_field(&mut self, d: &mut Desk, r: Rect, f: Field, placeholder: &str) {
        let l = d.look;
        let focused = self.fd.focus == Some(f);
        d.frame(r, d.u(6.0), l.field, if focused { l.accent } else { l.field_line });
        self.hits.push((r, Hit::Field(f)));
        let pad = d.u(9.0);
        let room = r.w - 2.0 * pad;
        let ta = self.fd.field(f);
        let text = ta.text().to_string();
        let (sel, caret) = (ta.selection(), ta.cursor());
        // Each character's edge, from the field's text start.
        let mut edges: Vec<(usize, f32)> = Vec::with_capacity(text.len() + 1);
        let mut w = 0.0;
        for (i, ch) in text.char_indices() {
            edges.push((i, w));
            w += d.width(ch.encode_utf8(&mut [0; 4]), SMALL, false);
        }
        edges.push((text.len(), w));
        let at = |o: usize| edges.iter().find(|e| e.0 >= o).map_or(w, |e| e.1);
        let shift = (at(caret) - room + d.u(2.0)).max(0.0);
        let tx = r.x + pad - shift;
        d.clip(Some(r.inset(d.u(2.0), d.u(2.0))));
        if let Some((a, b)) = sel.filter(|_| focused) {
            d.fill(Rect::new(tx + at(a), r.y + d.u(5.0), at(b) - at(a), r.h - d.u(10.0)), d.u(2.0), mix(l.field, l.accent, 0.35));
        }
        if text.is_empty() {
            let p = d.fit(placeholder, SMALL, false, room);
            d.text(r.x + pad, r.cy(), &p, SMALL, false, l.faint);
        } else {
            d.text(tx, r.cy(), &text, SMALL, false, l.fg);
        }
        if focused {
            let h = d.u(16.0);
            d.fill(Rect::new((tx + at(caret)).round(), (r.cy() - h / 2.0).round(), d.u(1.5).max(1.0), h), 0.0, l.fg);
        }
        d.clip(None);
        self.fd.edges.push((f, edges.into_iter().map(|(i, x)| (i, tx + x)).collect()));
    }

    fn ask_text(&self, a: Ask) -> String {
        match a {
            Ask::Discard => format!("Close {} without saving your changes?", self.title),
            Ask::Reload => "Load the file from disk? Your changes go (Ctrl+Z brings them back).".into(),
            Ask::SaveAnyway => "Claude Code would ignore this whole file while it has errors. Save it anyway?".into(),
            Ask::Overwrite => "The file changed on disk since you opened it (Claude Code may have written it). Save over it?".into(),
        }
    }

    fn ask_yes(&self) -> &'static str {
        match self.ask {
            Some(Ask::Discard) => "Discard",
            Some(Ask::Reload) => "Reload",
            Some(Ask::SaveAnyway) => "Save anyway",
            Some(Ask::Overwrite) => "Overwrite",
            None => "Yes",
        }
    }

    /// The text in its box: line numbers, the current line, the selection, colours, problems
    /// underlined, the cursor.
    fn draw_text(&mut self, d: &mut Desk, r: Rect, diags: &[Diag], map: &crate::theme::ColourMap) {
        let l = d.look;
        d.frame(r, d.u(8.0), l.field, l.field_line);
        self.hits.push((r, Hit::Text));
        let (cw, ch) = d.cell();
        let pad = d.u(10.0);
        // Counted again only when the text changes (a big file, every frame, would show).
        if self.lines.0 != Some(self.ta.rev) {
            self.lines = (Some(self.ta.rev), self.ta.text().matches('\n').count() + 1);
        }
        let digits = self.lines.1.to_string().len().max(2);
        let gutter = (digits + 3) as f32 * cw;
        let x0 = r.x + pad + gutter;
        let y0 = r.y + pad;
        let cols = ((r.r() - pad - d.u(10.0) - x0) / cw).floor().max(8.0) as usize;
        let nrows = ((r.h - pad * 2.0) / ch).floor().max(1.0) as usize;
        self.ta.layout(cols);
        self.tb = Box_ { r, x0, y0, cw, ch, rows: nrows };
        let cur_row = self.ta.row_of(self.ta.cursor());
        // Somewhere out of view (a match, a line gone to), or under the bar: a third of the way
        // down.
        let under_bar = match self.fd.bar {
            Some(b) => {
                let rows = if b == Bar::Replace { 2.0 } else { 1.0 };
                ((d.u(8.0) + d.u(16.0) + rows * d.u(30.0) + (rows - 1.0) * d.u(6.0) - pad) / ch).ceil() as usize
            }
            None => 0,
        };
        if std::mem::take(&mut self.reveal) && (cur_row < self.scroll + under_bar.min(nrows / 3) || cur_row >= self.scroll + nrows) {
            self.centre = true;
        }
        if std::mem::take(&mut self.centre) {
            self.scroll = cur_row.saturating_sub(nrows / 3);
            self.follow = false;
        }
        if self.follow {
            if cur_row < self.scroll {
                self.scroll = cur_row;
            } else if cur_row >= self.scroll + nrows {
                self.scroll = cur_row + 1 - nrows;
            }
            self.follow = false;
        }
        self.scroll = self.scroll.min(self.ta.rows().len().saturating_sub(nrows));
        // The matches in view, while finding.
        let mut marks: Vec<(usize, usize)> = Vec::new();
        if matches!(self.fd.bar, Some(Bar::Find | Bar::Replace)) && !self.ta.rows().is_empty() {
            let rs = self.ta.rows();
            let (lo, hi) = (rs[self.scroll.min(rs.len() - 1)].start, rs[(self.scroll + nrows).min(rs.len()) - 1].end);
            let f = self.found();
            let i = f.partition_point(|m| m.1 < lo);
            marks = f[i..].iter().take_while(|m| m.0 <= hi).copied().collect();
        }
        let (rows, text) = (self.ta.rows(), self.ta.text());
        let sel = self.ta.selection();
        let cur_line = rows.get(cur_row).map_or(0, |r| r.line);
        let bad_lines: Vec<(usize, Sev)> = diags.iter().map(|dg| (textarea::line_col(text, dg.at).0 - 1, dg.sev)).collect();
        d.clip(Some(r.inset(d.u(1.0), d.u(1.0))));
        for (i, vr) in rows.iter().enumerate().skip(self.scroll).take(nrows) {
            let top = y0 + (i - self.scroll) as f32 * ch;
            // The cursor's line.
            if vr.line == cur_line && !self.read_only && !self.viewing {
                d.fill(Rect::new(r.x + d.u(1.0), top, r.w - d.u(2.0), ch), 0.0, mix(l.field, l.fg, 0.035));
            }
            // The line number, on a line's first row; a dot where there's a problem.
            if vr.first {
                let n = (vr.line + 1).to_string();
                let nx = r.x + pad + (1 + digits - n.len()) as f32 * cw;
                d.mono(nx, top, &n, if vr.line == cur_line { l.dim } else { l.faint });
                if let Some(&(_, sev)) = bad_lines.iter().filter(|(ln, _)| *ln == vr.line).min_by_key(|x| x.1) {
                    let c = if sev == Sev::Error { l.err } else { l.warn };
                    d.fill(Rect::new(r.x + pad + cw / 2.0 - d.u(3.0), top + ch / 2.0 - d.u(3.0), d.u(6.0), d.u(6.0)), d.u(3.0), c);
                }
            }
            // What's found.
            for &(a, b) in &marks {
                let (s0, s1) = (a.max(vr.start), b.min(vr.end));
                if s0 < s1 {
                    let xa = x0 + self.ta.col_in(i, s0) as f32 * cw;
                    let xb = x0 + self.ta.col_in(i, s1) as f32 * cw;
                    d.fill(Rect::new(xa, top, xb - xa, ch), d.u(2.0), mix(l.field, l.warn, 0.30));
                }
            }
            // The selection.
            if let Some((a, b)) = sel {
                let (s0, s1) = (a.max(vr.start), b.min(vr.end));
                let nl = b > vr.end && a <= vr.end && self.ta.rows().get(i + 1).is_none_or(|n| n.line != vr.line);
                if s0 < s1 || nl {
                    let xa = x0 + self.ta.col_in(i, s0.min(vr.end)) as f32 * cw;
                    let xb = x0 + self.ta.col_in(i, s1.max(s0).min(vr.end)) as f32 * cw + if nl { cw } else { 0.0 };
                    d.fill(Rect::new(xa, top, xb - xa, ch), 0.0, mix(l.field, l.accent, 0.35));
                }
            }
            // The text, in colours.
            let k0 = self.toks.partition_point(|t| t.1 <= vr.start);
            let mut at = vr.start;
            let mut spans: Vec<(usize, usize, u32)> = Vec::new();
            // Uncoloured text: the text colours' own, if chosen.
            let plain = map.plain(l.fg);
            for &(a, b, tk) in self.toks[k0..].iter().take_while(|t| t.0 < vr.end) {
                let (a, b) = (a.max(vr.start), b.min(vr.end));
                if a > at {
                    spans.push((at, a, plain));
                }
                spans.push((a.max(at), b, tok_colour(tk, &l, map)));
                at = at.max(b);
            }
            if at < vr.end {
                spans.push((at, vr.end, plain));
            }
            for (a, b, c) in spans {
                if a >= b {
                    continue;
                }
                let s = text[a..b].replace('\t', &" ".repeat(textarea::TAB));
                d.mono(x0 + self.ta.col_in(i, a) as f32 * cw, top, &s, c);
            }
            // Problems, underlined.
            for dg in diags {
                let (a, b) = (dg.at.max(vr.start), dg.end.max(dg.at).min(vr.end));
                if dg.at > vr.end || dg.end.max(dg.at) < vr.start || (a > b) {
                    continue;
                }
                let xa = x0 + self.ta.col_in(i, a) as f32 * cw;
                let xb = (x0 + self.ta.col_in(i, b) as f32 * cw).max(xa + cw);
                let c = if dg.sev == Sev::Error { l.err } else { l.warn };
                d.fill(Rect::new(xa, top + ch - d.u(2.0), xb - xa, d.u(2.0)), 0.0, c);
            }
        }
        // The cursor.
        if cur_row >= self.scroll && cur_row < self.scroll + nrows {
            let top = y0 + (cur_row - self.scroll) as f32 * ch;
            let x = x0 + self.ta.col_in(cur_row, self.ta.cursor()) as f32 * cw;
            let lit = !(self.read_only || self.viewing || self.fd.focus.is_some());
            d.fill(Rect::new(x - d.u(1.0), top + d.u(1.0), d.u(2.0), ch - d.u(2.0)), 0.0, if lit { l.accent } else { l.dim });
        }
        d.clip(None);
        d.scrollbar(BarId::Page, Rect::new(r.x, r.y + d.u(4.0), r.w - d.u(3.0), r.h - d.u(8.0)), rows.len() as f32 * ch, nrows as f32 * ch, self.scroll as f32 * ch);
    }
}

fn tok_colour(t: Tok, l: &crate::desk::Look, map: &crate::theme::ColourMap) -> u32 {
    match t {
        Tok::Key => l.accent,
        Tok::Str => l.ok,
        Tok::Num => l.work,
        Tok::Lit => mix(l.accent, l.err, 0.5),
        Tok::Punct => l.dim,
        Tok::Bad => l.err,
        // The conversation's colours, as the theme and the text colours give them.
        Tok::Colour(c) => map.fg(c),
    }
}

/// Bigger than this, a file opened to look at isn't coloured (it would be on every change).
const MOST_COLOURED: usize = 1 << 20;

/// How many earlier versions of files saved here are kept.
const MOST_KEPT: usize = 100;

/// A copy of `target` as it is, in `dir` (Crud-Code's state folder's "saved", only its owner
/// can read it), the oldest let go past MOST_KEPT: where it went.
/// Why a file wasn't saved.
#[derive(Debug, PartialEq)]
pub enum Unsaved {
    /// It changed on disk since it was read.
    Changed,
    Failed(String),
}

/// `text` saved to `path` (a link: to what it points at), unless it's changed on disk since it
/// was read as `was` (None: it wasn't there) and not `overwrite`. The version before is kept: a
/// code file's in `keep_in`, so none are left among the user's files; any other's beside it
/// (.bak). Where that is, if there was one.
pub fn write_file(path: &Path, text: &str, was: Option<&str>, overwrite: bool, code: bool, keep_in: &Path) -> Result<Option<PathBuf>, Unsaved> {
    if !overwrite && fs::read_to_string(path).ok().as_deref() != was {
        return Err(Unsaved::Changed);
    }
    let target = crate::settings::resolve(path);
    if let Some(dir) = target.parent()
        && !dir.is_dir()
        && let Err(e) = fs::create_dir_all(dir)
    {
        return Err(Unsaved::Failed(format!("can't make {}: {e}", dir.display())));
    }
    let kept = if !target.exists() {
        None
    } else if code {
        Some(keep_previous(&target, keep_in).map_err(|e| Unsaved::Failed(format!("couldn't keep the version before first: {e}")))?)
    } else {
        let bak = crate::settings::bak_of(&target);
        fs::copy(&target, &bak).map_err(|e| Unsaved::Failed(format!("couldn't keep a backup first: {e}")))?;
        Some(bak)
    };
    crate::settings::write_atomic(&target, text.as_bytes()).map_err(|e| Unsaved::Failed(e.to_string()))?;
    Ok(kept)
}

fn keep_previous(target: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let to = dir.join(format!("{ms}-{}", name(target)));
    fs::copy(target, &to)?;
    let mut all: Vec<PathBuf> = fs::read_dir(dir)?.flatten().map(|e| e.path()).collect();
    if all.len() > MOST_KEPT {
        all.sort();
        for old in &all[..all.len() - MOST_KEPT] {
            let _ = fs::remove_file(old);
        }
    }
    Ok(to)
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const NO: Mods = Mods { ctrl: false, shift: false, alt: false, sup: false };
    const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false, sup: false };

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crud-fe.{}.{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn ed(path: &Path, kind: Kind) -> FileEditor {
        // No claude here: the editor's own checks only.
        FileEditor::open(path, "f".into(), "test".into(), kind, "/nonexistent/claude", Arc::new(|| {}))
    }

    #[test]
    fn text_files_open_to_look_at_and_keys_dont() {
        let d = temp("viewable");
        let w = |n: &str, b: &[u8]| {
            fs::write(d.join(n), b).unwrap();
            d.join(n)
        };
        assert!(viewable(&w("notes.txt", "café\n".as_bytes())));
        assert!(viewable(&w("empty", b"")));
        assert!(viewable(&w("Makefile", b"all:\n\tcc x.c\n")));
        // Cut off in a character's middle at the end of what's sniffed: still text.
        let mut long = vec![b'a'; 8191];
        long.extend_from_slice("é and more".as_bytes());
        assert!(viewable(&w("long.txt", &long)));
        assert!(!viewable(&w("a.bin", b"\x7fELF\0\0")), "not text");
        assert!(!viewable(&w("latin1.txt", b"caf\xe9 au lait")), "not UTF-8");
        assert!(!viewable(&w("deploy", b"-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn\n")), "a key, whatever it's called");
        assert!(!viewable(&w("id_ed25519", b"x")));
        assert!(!viewable(&w(".credentials.json", b"{}")));
        assert!(!viewable(&d), "a folder");
        assert!(!viewable(&d.join("gone.txt")));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_opened_to_look_at_quotes_lines_and_edits_once_asked() {
        let d = temp("view");
        let f = d.join("calc.rs");
        fs::write(&f, "fn one() {}\nfn two() {}\nfn three() {}\n").unwrap();
        let mut fe = FileEditor::view(&f, Some(2), "/nonexistent/claude", Arc::new(|| {}));
        fe.keep_in = d.join("saved");
        // Looking: typing changes nothing; colours as the conversation's.
        fe.text_input("x");
        assert!(!fe.dirty());
        fe.refresh();
        assert!(fe.toks.iter().any(|t| matches!(t.2, Tok::Colour(_))));
        // At line 2; its two lines selected and quoted, with where they're from.
        assert_eq!(fe.ta.line_col().0, 2);
        let (a, b) = (fe.ta.cursor(), fe.ta.text().len());
        fe.ta.select(a, b);
        let out = fe.act(Act::Quote);
        assert!(out.close);
        assert_eq!(out.quote.unwrap(), format!("{} (lines 2–3):\n```rs\nfn two() {{}}\nfn three() {{}}\n```\n", f.display()));
        // Edit: it can be changed and saved; the version before is kept away from it.
        fe.key(Key::Char('e'), CTRL);
        fe.ta.select(0, 0);
        fe.text_input("// sums\n");
        assert!(fe.dirty());
        assert!(save(&mut fe));
        assert!(fs::read_to_string(&f).unwrap().starts_with("// sums\nfn one"));
        let kept: Vec<PathBuf> = fs::read_dir(d.join("saved")).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "fn one() {}\nfn two() {}\nfn three() {}\n");
        assert!(!d.join("calc.rs.bak").exists(), "nothing left beside it");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_quote_fences_past_the_backticks_it_has() {
        let d = temp("quote");
        let f = d.join("notes");
        fs::write(&f, "use ```rust\n").unwrap();
        let mut fe = FileEditor::view(&f, None, "/nonexistent/claude", Arc::new(|| {}));
        fe.ta.select(0, 11);
        assert_eq!(fe.quote().unwrap(), format!("{} (line 1):\n````\nuse ```rust\n````\n", f.display()));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Ctrl+S, and the check it waits for (which can't run here: no claude) to come back.
    fn save(fe: &mut FileEditor) -> bool {
        if fe.key(Key::Char('s'), CTRL).saved {
            return true;
        }
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && (fe.running.is_some() || fe.due.is_some() || fe.save_after_check) {
            fe.pump();
            if let Some(o) = fe.take_out() {
                return o.saved;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn type_at_end(fe: &mut FileEditor, s: &str) {
        fe.ta.key(Key::End, CTRL, 1);
        fe.text_input(s);
    }

    #[test]
    fn another_computers_settings_are_changed_there() {
        let d = temp("away");
        let f = d.join("settings.json");
        fs::write(&f, "{\n  \"model\": \"opus\"\n}\n").unwrap();
        // Its host: what a window asks, answered as the host answers it (here, as text).
        let host = crate::place::Place::There(Arc::new(|q: serde_json::Value| {
            let account = crate::config::Account { name: "t".into(), config_dir: Some("/nonexistent".into()), work: false };
            let here = crate::place::Here { account, cwd: "/".into(), session: String::new(), opts: Default::default() };
            let q: serde_json::Value = serde_json::from_str(&q.to_string()).unwrap();
            let a = crate::place::serve(&here, &q).unwrap();
            if a["ev"] == "error" { Err(a["error"].as_str().unwrap_or("").to_string()) } else { Ok(a) }
        }));
        let mut fe = FileEditor::edit_away(&f, Some(fs::read_to_string(&f).unwrap()), "other", "/nonexistent/claude", Arc::new(|| {}), host.clone());
        assert!(!fe.read_only && fe.kind == Kind::Claude);
        fe.ta.select(1, 1);
        fe.text_input("\n  \"effortLevel\": \"high\",");
        assert!(save(&mut fe));
        assert!(fs::read_to_string(&f).unwrap().contains("effortLevel"));
        assert_eq!(fs::read_to_string(d.join("settings.json.bak")).unwrap(), "{\n  \"model\": \"opus\"\n}\n");
        // Changed there meanwhile: asked first, as here.
        fs::write(&f, "{}").unwrap();
        fe.text_input(" ");
        assert!(!save(&mut fe));
        assert_eq!(fe.ask, Some(Ask::Overwrite));
        assert_eq!(fs::read_to_string(&f).unwrap(), "{}");
        // Not there yet: made.
        let new = d.join("sub/settings.json");
        let mut fe = FileEditor::edit_away(&new, None, "other", "/nonexistent/claude", Arc::new(|| {}), host);
        fe.text_input("{}");
        assert!(save(&mut fe));
        assert_eq!(fs::read_to_string(&new).unwrap(), "{}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn saving_keeps_a_backup_and_never_writes_broken_json() {
        let d = temp("save");
        let f = d.join("settings.json");
        fs::write(&f, "{\n  \"model\": \"opus\"\n}\n").unwrap();
        let mut fe = ed(&f, Kind::Claude);
        assert!(!fe.dirty());
        // Broken: refused, and the cursor goes to the problem.
        fe.ta.select(0, 0);
        fe.text_input("x");
        assert!(fe.dirty());
        assert!(!save(&mut fe));
        assert_eq!(fs::read_to_string(&f).unwrap(), "{\n  \"model\": \"opus\"\n}\n");
        assert!(fe.status.as_ref().unwrap().0.starts_with("Not saved. Not valid JSON"));
        // Fixed: saved, the old version in .bak.
        fe.ta.key(Key::Char('z'), CTRL, 1);
        fe.ta.select(1, 1);
        fe.text_input("\n  \"effortLevel\": \"high\",");
        assert!(save(&mut fe));
        assert!(fs::read_to_string(&f).unwrap().contains("effortLevel"));
        assert_eq!(fs::read_to_string(d.join("settings.json.bak")).unwrap(), "{\n  \"model\": \"opus\"\n}\n");
        assert!(!fe.dirty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_changed_on_disk_is_never_overwritten_without_asking() {
        let d = temp("conflict");
        let f = d.join("settings.local.json");
        fs::write(&f, "{}\n").unwrap();
        let mut fe = ed(&f, Kind::Claude);
        fe.ta.select(1, 1);
        fe.text_input("\"model\": \"opus\"");
        // Claude Code writes the file meanwhile.
        fs::write(&f, "{\"permissions\": {\"allow\": [\"Bash(ls:*)\"]}}\n").unwrap();
        assert!(!save(&mut fe));
        assert_eq!(fe.ask, Some(Ask::Overwrite));
        // Esc: nothing written.
        fe.key(Key::Esc, NO);
        assert!(fs::read_to_string(&f).unwrap().contains("Bash(ls:*)"));
        // Asked and answered: written.
        assert!(!save(&mut fe));
        assert!(fe.key(Key::Enter, NO).saved);
        assert!(fs::read_to_string(&f).unwrap().contains("opus"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn closing_with_changes_asks_and_a_clean_file_reloads_by_itself() {
        let d = temp("close");
        let f = d.join("CLAUDE.md");
        fs::write(&f, "# Notes\n").unwrap();
        let mut fe = ed(&f, Kind::Memory);
        type_at_end(&mut fe, "more\n");
        assert!(!fe.key(Key::Esc, NO).close);
        assert_eq!(fe.ask, Some(Ask::Discard));
        assert!(fe.key(Key::Enter, NO).close);
        // Unchanged here, changed on disk: loaded again.
        let mut fe = ed(&f, Kind::Memory);
        fs::write(&f, "# Notes\nfrom elsewhere\n").unwrap();
        fe.mtime = None;
        assert!(fe.watch());
        assert_eq!(fe.text(), "# Notes\nfrom elsewhere\n");
        assert!(!fe.dirty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_checks_find_problems_and_format_tidies() {
        let d = temp("checks");
        let f = d.join("config.json");
        fs::write(&f, "{\"font_size\": \"big\", \"themme\": \"x\"}").unwrap();
        let mut fe = ed(&f, Kind::Config);
        let ds = fe.diags();
        assert!(ds.iter().any(|x| x.sev == Sev::Error && x.msg.contains("would start with its defaults")), "{ds:?}");
        assert!(ds.iter().any(|x| x.msg.contains("Did you mean “theme”")), "{ds:?}");
        // Refused: Crud-Code couldn't read it.
        fe.text_input(" ");
        assert!(!fe.key(Key::Char('s'), CTRL).saved);
        let g = d.join("settings.json");
        fs::write(&g, "{\"modle\":\"opus\",\"permissions\":{\"allow\":[]}}").unwrap();
        let mut fe = ed(&g, Kind::Claude);
        fe.format();
        assert_eq!(fe.text(), "{\n  \"modle\": \"opus\",\n  \"permissions\": {\n    \"allow\": []\n  }\n}\n");
        assert!(fe.diags().iter().any(|x| x.msg.contains("Did you mean “model”")));
        // F8 goes to it.
        fe.ta.select(0, 0);
        fe.key(Key::F(8), NO);
        assert_eq!(fe.ta.selected(), Some("\"modle\""));
        // Credentials are never opened.
        assert!(refused(Path::new("/home/x/.claude/.credentials.json")));
        assert!(!refused(Path::new("/home/x/.claude/settings.json")));
        assert_eq!(Kind::of(Path::new("/p/.claude/settings.local.json"), &f), Kind::Claude);
        assert_eq!(Kind::of(&f, &f), Kind::Config);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn claude_codes_state_file_is_only_looked_at() {
        let d = temp("state");
        let f = d.join(".claude.json");
        fs::write(&f, "{\"numStartups\": 3}").unwrap();
        let mut fe = ed(&f, Kind::Json);
        assert!(fe.read_only);
        fe.text_input("x");
        fe.key(Key::Char('s'), CTRL);
        assert_eq!(fs::read_to_string(&f).unwrap(), "{\"numStartups\": 3}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn find_replace_and_go_to_a_line_from_the_bar() {
        let d = temp("find");
        let f = d.join("notes.txt");
        fs::write(&f, "alpha beta\nBeta gamma\nbeta delta\n").unwrap();
        let mut fe = ed(&f, Kind::Text);
        let shift = Mods { shift: true, ..NO };
        // Ctrl+F: typing goes to the bar and finds from the cursor on, any case.
        fe.key(Key::Char('f'), CTRL);
        assert_eq!(fe.fd.focus, Some(Field::What));
        fe.text_input("beta");
        assert_eq!(fe.text(), "alpha beta\nBeta gamma\nbeta delta\n", "the text isn't typed in");
        assert_eq!(fe.ta.selection(), Some((6, 10)));
        assert_eq!(fe.found().len(), 3);
        // Enter and F3 go on (round to the top after the last); Shift goes back.
        fe.key(Key::Enter, NO);
        assert_eq!(fe.ta.selected(), Some("Beta"));
        fe.key(Key::F(3), NO);
        fe.key(Key::F(3), NO);
        assert_eq!(fe.ta.selection(), Some((6, 10)));
        fe.key(Key::Enter, shift);
        assert_eq!(fe.ta.selection(), Some((22, 26)));
        // Match case: only "beta".
        fe.key(Key::Char('c'), Mods { alt: true, ..NO });
        assert_eq!(fe.found().len(), 2);
        fe.act(Act::Case);
        // Ctrl+H: replacing, the match selected; Enter replaces it and goes to the next.
        fe.ta.select(0, 0);
        fe.key(Key::F(3), NO);
        fe.key(Key::Char('h'), CTRL);
        assert_eq!(fe.fd.focus, Some(Field::With));
        fe.text_input("B");
        fe.key(Key::Enter, NO);
        assert_eq!(fe.text(), "alpha B\nBeta gamma\nbeta delta\n");
        assert_eq!(fe.ta.selected(), Some("Beta"));
        // All the rest at once, one undo step.
        fe.key(Key::Enter, Mods { ctrl: true, alt: true, ..NO });
        assert_eq!(fe.text(), "alpha B\nB gamma\nB delta\n");
        fe.act(Act::Undo);
        assert_eq!(fe.text(), "alpha B\nBeta gamma\nbeta delta\n");
        fe.act(Act::Redo);
        assert_eq!(fe.text(), "alpha B\nB gamma\nB delta\n");
        // Tab goes between the two fields.
        fe.key(Key::Tab, NO);
        assert_eq!(fe.fd.focus, Some(Field::What));
        // Esc closes the bar; the file stays open, and typing goes to the text again.
        assert!(!fe.key(Key::Esc, NO).close);
        assert_eq!(fe.fd.bar, None);
        fe.ta.select(0, 0);
        fe.text_input("#");
        assert!(fe.text().starts_with("#alpha"));
        // Ctrl+G: the line as it's typed (and its column); Enter stays there, Esc goes back.
        fe.key(Key::Char('g'), CTRL);
        fe.text_input("3:3");
        assert_eq!(fe.ta.line_col(), (3, 3));
        fe.key(Key::Enter, NO);
        assert_eq!(fe.fd.bar, None);
        assert_eq!(fe.ta.line_col(), (3, 3));
        fe.key(Key::Char('g'), CTRL);
        fe.text_input("2");
        assert_eq!(fe.ta.line_col(), (2, 1));
        fe.key(Key::Esc, NO);
        assert_eq!(fe.ta.line_col(), (3, 3));
        // Then Esc closes the file.
        fe.save(true, true);
        assert!(fe.key(Key::Esc, NO).close);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_only_looked_at_finds_but_never_replaces() {
        let d = temp("find-view");
        let f = d.join("a.rs");
        fs::write(&f, "let x = 1;\nlet y = x;\n").unwrap();
        let mut fe = FileEditor::view(&f, None, "/nonexistent/claude", Arc::new(|| {}));
        // Ctrl+H is finding here; Ctrl+F starts from what's selected.
        fe.ta.select(4, 5);
        fe.key(Key::Char('h'), CTRL);
        assert_eq!(fe.fd.bar, Some(Bar::Find));
        assert_eq!(fe.fd.what.text(), "x");
        fe.key(Key::Enter, NO);
        assert_eq!(fe.ta.selection(), Some((19, 20)));
        fe.replace_one();
        fe.replace_all();
        fe.act(Act::Undo);
        assert_eq!(fe.text(), "let x = 1;\nlet y = x;\n");
        // Pasted into the bar: its first line only.
        fe.paste("y\nmore");
        assert_eq!(fe.fd.what.text(), "y");
        assert_eq!(fe.ta.selected(), Some("y"));
        fs::remove_dir_all(&d).unwrap();
    }
}
