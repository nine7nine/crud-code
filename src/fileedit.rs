//! The file editor: Claude Code's and Crud-Code's config files and memory, edited in place
//! (Settings › Files, and Enter on /memory's list); and any text file, to look at (a file shown,
//! a path clicked in the conversation, /open) and to change once you choose Edit.
//!
//! A file opened to look at is coloured as the conversation colours code. Its selection can be
//! quoted into the message (its path and lines with it), so Claude gets those lines rather than
//! reading the file. Saving it keeps the version before in Crud-Code's state folder, not beside
//! it.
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
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Btn(Act),
    Problem(usize),
    Text,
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
    /// How many lines the text has, at which revision.
    lines: (Option<u64>, usize),
    /// The cursor's line wants to be a third of the way down (a line asked for, with what's
    /// around it), not at an edge.
    centre: bool,
    /// Where the version before a save is kept, for files opened to look at.
    keep_in: PathBuf,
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
}

impl FileEditor {
    pub fn open(path: &Path, title: String, who: String, kind: Kind, claude_bin: &str, wake: Waker) -> FileEditor {
        let (tx, rx) = channel();
        let (text, disk, mut read_only, status) = match fs::read_to_string(path) {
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
            lines: (None, 0),
            centre: false,
            keep_in: crate::config::state_dir().join("saved"),
            saved_rev: ta.rev,
            ta,
            disk,
            mtime: fs::metadata(path).and_then(|m| m.modified()).ok(),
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
        }
    }

    fn reload(&mut self) -> Out {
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
        let now = fs::read_to_string(&self.path).ok();
        if !overwrite && now != self.disk {
            self.ask = Some(Ask::Overwrite);
            self.status = None;
            return Out::default();
        }
        let target = crate::settings::resolve(&self.path);
        if let Some(dir) = target.parent()
            && !dir.is_dir()
            && let Err(e) = fs::create_dir_all(dir)
        {
            self.say(format!("Not saved: can't make {}: {e}", dir.display()), 2);
            return Out::default();
        }
        let had = target.exists();
        // The version before: a config's beside it (.bak); any other file's in Crud-Code's state
        // folder, so none are left among the user's files.
        let kept = if !had {
            None
        } else if self.lang.is_some() {
            match keep_previous(&target, &self.keep_in) {
                Ok(p) => Some(p),
                Err(e) => {
                    self.say(format!("Not saved: couldn't keep the version before first: {e}"), 2);
                    return Out::default();
                }
            }
        } else {
            let bak = crate::settings::bak_of(&target);
            if let Err(e) = fs::copy(&target, &bak) {
                self.say(format!("Not saved: couldn't keep a backup first: {e}"), 2);
                return Out::default();
            }
            Some(bak)
        };
        if let Err(e) = crate::settings::write_atomic(&target, self.ta.text().as_bytes()) {
            self.say(format!("Not saved: {e}"), 2);
            return Out::default();
        }
        self.disk = Some(self.ta.text().to_string());
        self.saved_rev = self.ta.rev;
        self.mtime = fs::metadata(&self.path).and_then(|m| m.modified()).ok();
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
            Key::F(8) => {
                self.next_problem();
                return Out::default();
            }
            Key::Esc => return self.act(Act::Close),
            _ => {}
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
        if self.ta.insert(t) == Did::Changed {
            self.on_change();
        }
    }

    pub fn paste(&mut self, t: &str) {
        if self.ta.paste(t) == Did::Changed {
            self.on_change();
        }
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
                }
                None => {}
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
            Some(Hit::Text) => Pointer::Text,
            Some(_) => Pointer::Hand,
            None => Pointer::Arrow,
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
        btns.push((Act::Open, "Open elsewhere", Btn::Flat));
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
        let path = crate::config::tilde(&self.path);
        let sw = d.width(&state, BODY, false);
        let pf = d.fit_start(&path, BODY, false, (x1 - x0 - sw - d.u(24.0)).max(d.u(40.0)));
        let pw = d.text(x0, y + d.u(10.0), &pf, BODY, false, l.dim);
        d.text(x0 + pw + d.u(10.0), y + d.u(10.0), "·", BODY, false, l.faint);
        d.text(x0 + pw + d.u(22.0), y + d.u(10.0), &state, BODY, false, sc);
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
        } else if self.read_only {
            vec![("Ctrl+C", "copy"), ("Esc", "close")]
        } else if self.viewing {
            vec![("Ctrl+C", "copy"), ("Ctrl+E", "edit"), ("Esc", "close")]
        } else if self.lang.is_some() {
            vec![("Ctrl+S", "save"), ("Ctrl+Z", "undo"), ("Esc", "close")]
        } else {
            vec![("Ctrl+S", "save"), ("Ctrl+Z", "undo"), ("F8", "next problem"), ("Esc", "close")]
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
            d.fill(Rect::new(x - d.u(1.0), top + d.u(1.0), d.u(2.0), ch - d.u(2.0)), 0.0, if self.read_only || self.viewing { l.dim } else { l.accent });
        }
        d.clip(None);
        d.scrollbar(Rect::new(r.x, r.y + d.u(4.0), r.w - d.u(3.0), r.h - d.u(8.0)), rows.len() as f32 * ch, nrows as f32 * ch, self.scroll as f32 * ch);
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
}
