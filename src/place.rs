//! Where a tab's things are: this computer, or the one its host runs on.
//!
//! Each thing a tab's commands need from its computer (its saved conversations, a transcript,
//! the prompts typed in its folder, `claude mcp`, a file…) is one method of `Place`, written
//! once: `Here` does it on this computer; `There` asks the tab's host, whose answer is its own
//! `Here` doing it (`serve`, which host.rs calls for these questions). The questions and answers
//! are made and read only in this file, so the two sides can't drift apart: the tests ask each
//! one both ways and want the same.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::Account;
use crate::engine::SpawnOpts;
use crate::history::{self, StoredSession};

/// A question to a tab's host and its answer (an `{"ev": "error"}` one as Err).
pub type Ask = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

#[derive(Clone)]
pub enum Place {
    Here(Box<Here>),
    There(Ask),
}

/// A tab on this computer, as its commands need it.
#[derive(Clone, Debug)]
pub struct Here {
    pub account: Account,
    pub cwd: PathBuf,
    /// The conversation it's on (empty: none yet).
    pub session: String,
    /// How its engine runs: `claude` for /mcp and /logout runs as the tab's (its account, its
    /// sandbox).
    pub opts: SpawnOpts,
}

/// A path read for a viewer.
#[derive(Clone, Debug, PartialEq)]
pub enum Read {
    Folder(PathBuf),
    Text(PathBuf, String),
}

/// The most of a transcript sent to another computer (its end).
const TRANSCRIPT_MAX: u64 = 8 << 20;

impl Here {
    pub fn of(s: &crate::session::Session) -> Here {
        Here { account: s.account.clone(), cwd: s.cwd.clone(), session: s.session_id.clone(), opts: s.opts.clone() }
    }

    /// The folder's saved conversations, newest first; `id`: that one (the folder's, if it
    /// isn't there).
    fn sessions(&self, id: Option<&str>) -> Vec<StoredSession> {
        match id.and_then(|id| history::session(&self.account, &self.cwd, id)) {
            Some(st) => vec![st],
            None => history::list(&self.account, &self.cwd, 200),
        }
    }

    fn prompts(&self) -> Vec<String> {
        history::prompt_history(&self.account, &self.cwd, 1000)
    }

    fn rename(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if self.session.is_empty() || name.is_empty() {
            return Err("no active session yet: send a message first, then /rename <name>".into());
        }
        history::set_name(&self.account, &self.cwd, &self.session, name).map_err(|e| format!("couldn't rename: {e}"))
    }

    fn export(&self, name: &str, text: &str) -> Result<(), String> {
        if name.is_empty() || Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) {
            return Err("not a file name".into());
        }
        std::fs::write(self.cwd.join(name), text).map_err(|e| format!("could not write export file: {e}"))
    }

    /// `!command`: run in the tab's folder and sandbox, its output and errors together.
    fn bang(&self, cmd: &str) -> (bool, String) {
        let mut c = match &self.opts.sandbox {
            Some(sb) => {
                let mut c = std::process::Command::new("bwrap");
                c.args(sb).arg("--chdir").arg(&self.cwd).arg("--").arg("sh");
                c
            }
            None => {
                let mut c = std::process::Command::new("sh");
                c.current_dir(&self.cwd);
                c
            }
        };
        // (Errors with the output, for every command in it, not only the last.)
        match c.arg("-c").arg(format!("exec 2>&1\n{cmd}")).stdin(std::process::Stdio::null()).output() {
            Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()),
            Err(e) => (false, format!("failed to run: {e}")),
        }
    }

    /// `#note`: a line added to the folder's CLAUDE.md.
    fn memory(&self, note: &str) -> Result<(), String> {
        use std::io::Write;
        let note = note.trim();
        if note.is_empty() {
            return Err("nothing to add".into());
        }
        std::fs::OpenOptions::new().create(true).append(true).open(self.cwd.join("CLAUDE.md")).and_then(|mut f| writeln!(f, "- {note}")).map_err(|e| format!("could not write ./CLAUDE.md: {e}"))
    }

    /// The account's own settings.json, and what's in it (None: not there yet).
    fn settings_file(&self) -> (PathBuf, Option<String>) {
        let p = self.account.dir().join("settings.json");
        let text = std::fs::read_to_string(&p).ok();
        (p, text)
    }

    fn mcp(&self, args: &[String]) -> (bool, String) {
        let mut cmd = self.opts.claude_command();
        cmd.arg("mcp").args(args);
        match cmd.output() {
            Ok(o) => (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
            Err(e) => (false, e.to_string()),
        }
    }

    fn logout(&self) -> (bool, String) {
        crate::ui::logout_run(&self.opts.bin, self.opts.config_dir.as_deref())
    }

    /// Claude Code's release notes, as it saved them for the account.
    fn release_notes(&self) -> Option<String> {
        std::fs::read_to_string(self.account.dir().join("cache").join("changelog.md")).ok()
    }

    fn read(&self, path: &Path) -> Result<Read, String> {
        read(&self.cwd, path)
    }
}

impl Place {
    /// Its host's questions (None: this computer's own tab).
    pub fn ask(&self) -> Option<Ask> {
        match self {
            Place::Here(_) => None,
            Place::There(a) => Some(a.clone()),
        }
    }

    /// The folder's saved conversations, newest first; `id`: that one (the folder's, if it
    /// isn't there).
    pub fn sessions(&self, id: Option<&str>) -> Result<Vec<StoredSession>, String> {
        match self {
            Place::Here(h) => Ok(h.sessions(id)),
            Place::There(ask) => Ok(ask(json!({"op": "sessions", "session": id}))?["list"].as_array().into_iter().flatten().filter_map(StoredSession::from_wire).collect()),
        }
    }

    /// A saved conversation's transcript, as a file here to load: its own, or (another
    /// computer's) its end written to `into`.
    pub fn transcript(&self, st: &StoredSession, into: &Path) -> Result<PathBuf, String> {
        match self {
            Place::Here(_) => Ok(st.path.clone()),
            Place::There(ask) => {
                let v = ask(json!({"op": "history", "session": st.id}))?;
                if let Some(dir) = into.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
                std::fs::write(into, v["text"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
                Ok(into.to_path_buf())
            }
        }
    }

    /// The prompts typed in the folder, newest last (↑).
    pub fn prompts(&self) -> Vec<String> {
        match self {
            Place::Here(h) => h.prompts(),
            Place::There(ask) => ask(json!({"op": "prompts"})).map(|v| strings(&v["prompts"])).unwrap_or_default(),
        }
    }

    /// /rename: the conversation it's on saved under `name`.
    pub fn rename(&self, name: &str) -> Result<(), String> {
        match self {
            Place::Here(h) => h.rename(name),
            Place::There(ask) => ask(json!({"op": "rename", "name": name})).map(drop),
        }
    }

    /// /export: `text` written into the folder as `name`.
    pub fn export(&self, name: &str, text: &str) -> Result<(), String> {
        match self {
            Place::Here(h) => h.export(name, text),
            Place::There(ask) => ask(json!({"op": "export", "name": name, "text": text})).map(drop),
        }
    }

    /// `!command` in the tab's folder (and sandbox), on its computer: whether it worked, and
    /// what it said (an hour at most from another computer).
    pub fn bang(&self, cmd: &str) -> (bool, String) {
        match self {
            Place::Here(h) => h.bang(cmd),
            Place::There(ask) => outcome(ask(json!({"op": "bang", "cmd": cmd, "wait": 3600}))),
        }
    }

    /// `/worktree list`: the worktrees of the folder's repository, on its computer.
    pub fn worktrees(&self) -> Result<String, String> {
        match self {
            Place::Here(h) => Ok(crate::worktree::listing(&h.cwd)),
            Place::There(ask) => Ok(ask(json!({"op": "worktrees"}))?["text"].as_str().unwrap_or("").to_string()),
        }
    }

    /// The tab's account's own settings.json on its computer (/hooks, /permissions), and what's
    /// in it (None: not there yet).
    pub fn settings_file(&self) -> Result<(PathBuf, Option<String>), String> {
        match self {
            Place::Here(h) => Ok(h.settings_file()),
            Place::There(ask) => {
                let v = ask(json!({"op": "settings"}))?;
                Ok((PathBuf::from(v["path"].as_str().unwrap_or("")), v["text"].as_str().map(String::from)))
            }
        }
    }

    /// A file on the tab's computer saved from an editor here (fileedit::write_file there):
    /// where the version before is kept, if there was one.
    pub fn save(&self, path: &Path, text: &str, was: Option<&str>, overwrite: bool, code: bool) -> Result<Option<PathBuf>, crate::fileedit::Unsaved> {
        use crate::fileedit::Unsaved;
        match self {
            Place::Here(_) => save_here(path, text, was, overwrite, code),
            Place::There(ask) => match ask(json!({"op": "save", "path": path, "text": text, "was": was, "overwrite": overwrite, "code": code})) {
                Ok(v) if v["changed"] == true => Err(Unsaved::Changed),
                Ok(v) => Ok(v["kept"].as_str().map(PathBuf::from)),
                Err(e) => Err(Unsaved::Failed(e)),
            },
        }
    }

    /// `#note`: a line added to the folder's CLAUDE.md, on its computer.
    pub fn memory(&self, note: &str) -> Result<(), String> {
        match self {
            Place::Here(h) => h.memory(note),
            Place::There(ask) => ask(json!({"op": "memory", "note": note})).map(drop),
        }
    }

    /// `claude mcp <args>` on the tab's account: whether it worked, and what it said.
    pub fn mcp(&self, args: &[String]) -> (bool, String) {
        match self {
            Place::Here(h) => h.mcp(args),
            Place::There(ask) => outcome(ask(json!({"op": "mcp", "args": args}))),
        }
    }

    /// /logout: the tab's account logged out.
    pub fn logout(&self) -> (bool, String) {
        match self {
            Place::Here(h) => h.logout(),
            Place::There(ask) => outcome(ask(json!({"op": "logout"}))),
        }
    }

    /// Claude Code's release notes, as it saved them for the tab's account.
    pub fn release_notes(&self) -> Option<String> {
        match self {
            Place::Here(h) => h.release_notes(),
            Place::There(ask) => ask(json!({"op": "notes"})).ok().and_then(|v| v["text"].as_str().map(String::from)),
        }
    }

    /// A folder's entries (name, whether it's a folder), sorted (~: the home there): @
    /// completing a path.
    pub fn entries(&self, dir: &Path) -> Vec<(String, bool)> {
        match self {
            Place::Here(_) => entries(&crate::config::expand(&dir.to_string_lossy()), true),
            Place::There(ask) => ask(json!({"op": "ls", "path": dir, "files": true}))
                .map(|v| v["entries"].as_array().into_iter().flatten().filter_map(|e| Some((e[0].as_str()?.to_string(), e[1] == true))).collect())
                .unwrap_or_default(),
        }
    }

    /// A file for a viewer (relative to the tab's folder): its text, or that it's a folder.
    pub fn read(&self, path: &Path) -> Result<Read, String> {
        match self {
            Place::Here(h) => h.read(path),
            Place::There(ask) => {
                let v = ask(json!({"op": "read", "path": path}))?;
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                Ok(if v["folder"] == true { Read::Folder(path) } else { Read::Text(path, v["text"].as_str().unwrap_or("").to_string()) })
            }
        }
    }
}

/// The host's answer to a window's question about one of its tabs: `here` doing it. None: not a
/// question of these.
pub fn serve(here: &Here, v: &Value) -> Option<Value> {
    let error = |e: String| json!({"ev": "error", "error": e});
    let done = |r: Result<(), String>| r.map_or_else(error, |()| json!({"ev": "ok"}));
    let ran = |ev: &str, (ok, out): (bool, String)| json!({"ev": ev, "ok": ok, "out": out});
    Some(match v["op"].as_str()? {
        // (`session`, not `id`: that's each question's own number.)
        "sessions" => json!({"ev": "sessions", "list": here.sessions(v["session"].as_str()).iter().map(StoredSession::wire).collect::<Vec<_>>()}),
        // (Without `session`: what the tab resumed, which only its host knows.)
        "history" => {
            let st = history::session(&here.account, &here.cwd, v["session"].as_str()?);
            let text = st.and_then(|st| Some(transcript_end(&st.path, std::fs::metadata(&st.path).ok()?.len()))).unwrap_or_default();
            json!({"ev": "history", "text": text})
        }
        "prompts" => json!({"ev": "prompts", "prompts": here.prompts()}),
        "rename" => done(here.rename(v["name"].as_str().unwrap_or(""))),
        "export" => done(here.export(v["name"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""))),
        "bang" => ran("bang", here.bang(v["cmd"].as_str().unwrap_or(""))),
        "memory" => done(here.memory(v["note"].as_str().unwrap_or(""))),
        "worktrees" => json!({"ev": "worktrees", "text": crate::worktree::listing(&here.cwd)}),
        "settings" => {
            let (path, text) = here.settings_file();
            json!({"ev": "settings", "path": path, "text": text})
        }
        "save" => match save_here(Path::new(v["path"].as_str().unwrap_or("")), v["text"].as_str().unwrap_or(""), v["was"].as_str(), v["overwrite"] == true, v["code"] == true) {
            Ok(kept) => json!({"ev": "saved", "kept": kept}),
            Err(crate::fileedit::Unsaved::Changed) => json!({"ev": "saved", "changed": true}),
            Err(crate::fileedit::Unsaved::Failed(e)) => error(e),
        },
        "mcp" => ran("mcp", here.mcp(&strings(&v["args"]))),
        "logout" => ran("logout", here.logout()),
        "notes" => json!({"ev": "notes", "text": here.release_notes()}),
        "read" => read_answer(&here.cwd, v),
        "ls" => ls_answer(v),
        _ => return None,
    })
}

/// A file saved here from an editor (its own computer's or another's): a full path, and never a
/// credentials file (the editor doesn't open those).
fn save_here(path: &Path, text: &str, was: Option<&str>, overwrite: bool, code: bool) -> Result<Option<PathBuf>, crate::fileedit::Unsaved> {
    use crate::fileedit::Unsaved;
    if !path.is_absolute() || crate::fileedit::refused(path) {
        return Err(Unsaved::Failed(format!("{} isn't a file to save from here", path.display())));
    }
    crate::fileedit::write_file(path, text, was, overwrite, code, &crate::config::state_dir().join("saved"))
}

/// `ls`: a folder's subfolders (a path typed on the New tab page), or with `files` its entries
/// too, each with whether it's a folder (@ completing a path).
pub fn ls_answer(v: &Value) -> Value {
    let dir = crate::config::expand(v["path"].as_str().unwrap_or("~"));
    let files = v["files"] == true;
    let all = entries(&dir, files);
    let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
    let listed: Vec<Value> = if files { all.iter().map(|(n, d)| json!([n, d])).collect() } else { Vec::new() };
    json!({"ev": "ls", "dir": dir, "ok": dir.is_dir(), "names": names, "entries": listed})
}

/// `read`: a path (relative to `base`, ~ its home) for a viewer.
pub fn read_answer(base: &Path, v: &Value) -> Value {
    match read(base, Path::new(v["path"].as_str().unwrap_or(""))) {
        Ok(Read::Folder(p)) => json!({"ev": "read", "path": p, "folder": true}),
        Ok(Read::Text(p, text)) => json!({"ev": "read", "path": p, "text": text}),
        Err(e) => json!({"ev": "error", "error": e}),
    }
}

/// A folder's entries, sorted (at most 2000): folders only unless `files`.
fn entries(dir: &Path, files: bool) -> Vec<(String, bool)> {
    let mut names: Vec<(String, bool)> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir()))).filter(|(_, d)| files || *d).collect();
    names.sort();
    names.truncate(2000);
    names
}

fn read(base: &Path, path: &Path) -> Result<Read, String> {
    const MOST: u64 = 16 << 20;
    let p = crate::config::expand(&path.to_string_lossy());
    let path = if p.is_absolute() { p } else { base.join(p) };
    let shown = crate::config::tilde(&path);
    let m = std::fs::metadata(&path).map_err(|e| format!("{shown}: {e}"))?;
    if m.is_dir() {
        return Ok(Read::Folder(path));
    }
    if m.len() > MOST || crate::fileedit::refused(&path) {
        return Err(format!("{shown} isn't shown here"));
    }
    let b = std::fs::read(&path).map_err(|e| format!("{shown}: {e}"))?;
    if b.contains(&0) {
        return Err(format!("{shown} isn't text"));
    }
    Ok(Read::Text(path, String::from_utf8_lossy(&b).into_owned()))
}

/// `/check`'s command run in `cwd` (inside `sandbox`, if any), all it says (out and err) in the
/// folder's own log in `logs`: the log, and its exit code (None: it didn't start, or a signal ended
/// it).
pub fn run_check(cmd: &str, cwd: &Path, sandbox: Option<&[String]>, logs: &Path) -> (PathBuf, Option<i32>) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cwd.hash(&mut h);
    let _ = std::fs::create_dir_all(logs);
    let log = logs.join(format!("{:016x}.log", h.finish()));
    let (out, err) = match std::fs::File::create(&log).and_then(|f| Ok((f.try_clone()?, f))) {
        Ok(f) => f,
        Err(_) => return (log, None),
    };
    let mut c = match sandbox {
        Some(sb) => {
            let mut c = std::process::Command::new("bwrap");
            c.args(sb).arg("--chdir").arg(cwd).arg("--").arg("sh");
            c
        }
        None => {
            let mut c = std::process::Command::new("sh");
            c.current_dir(cwd);
            c
        }
    };
    let ran = c.arg("-c").arg(cmd).stdin(std::process::Stdio::null()).stdout(out).stderr(err).status();
    match ran {
        Ok(s) => (log, s.code()),
        Err(e) => {
            let _ = std::fs::write(&log, format!("couldn't run it: {e}\n"));
            (log, None)
        }
    }
}

// ------------------------------------------------- a computer's, for the New tab page ---
//
// Not a tab's: what a computer has to start tabs with. The page keeps its own state for each
// computer while it asks; the questions and answers are these.

/// What the New tab page needs to start tabs on a computer: its accounts (`default` first
/// picked), the folder mappings, the folders worth offering (launcher.rs reads them) and its home.
pub struct Info {
    pub accounts: Vec<Account>,
    pub default: String,
    pub folders: Vec<(PathBuf, String)>,
    pub entries: Value,
    pub home: PathBuf,
}

/// `launcher`: this computer's.
pub fn info_answer(cfg: &crate::config::Config) -> Value {
    let accounts: Vec<Value> = cfg.accounts.iter().map(|a| json!({"name": a.name, "work": a.is_work()})).collect();
    let folders: Vec<Value> = cfg.folders.iter().map(|(p, a)| json!([p, a])).collect();
    json!({"ev": "launcher", "accounts": accounts, "default": cfg.default_account, "folders": folders, "entries": crate::launcher::gather_wire(cfg), "home": crate::config::home()})
}

/// Another computer's (its accounts' folders are there: none of them here).
pub fn read_info(v: &Value) -> Info {
    Info {
        accounts: v["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some(Account { name: a["name"].as_str()?.to_string(), config_dir: None, work: a["work"].as_bool() == Some(true) }))
            .collect(),
        default: v["default"].as_str().unwrap_or("").to_string(),
        folders: v["folders"].as_array().into_iter().flatten().filter_map(|f| Some((PathBuf::from(f[0].as_str()?), f[1].as_str()?.to_string()))).collect(),
        entries: v["entries"].clone(),
        home: PathBuf::from(v["home"].as_str().unwrap_or("/")),
    }
}

/// `running`: the sessions running there, and which of them are its host's tabs (`mine`: by
/// either id a tab is known by; that tab's number, each in the sessions' order).
pub fn running_answer(live: &[crate::running::Live], mine: &std::collections::HashMap<String, u64>, errors: &[String]) -> Value {
    let tabs: Vec<Option<u64>> = live.iter().map(|l| mine.get(&l.session).copied()).collect();
    json!({"ev": "running", "live": live, "tabs": tabs, "errors": errors})
}

pub fn read_running(v: &Value) -> (Vec<crate::running::Live>, Vec<Option<u64>>, Vec<String>) {
    (
        serde_json::from_value(v["live"].clone()).unwrap_or_default(),
        v["tabs"].as_array().into_iter().flatten().map(Value::as_u64).collect(),
        serde_json::from_value(v["errors"].clone()).unwrap_or_default(),
    )
}

/// `search`: past conversations there with `words`.
pub fn search_answer(words: &str, found: &[crate::search::Found]) -> Value {
    json!({"ev": "search", "words": words, "found": found})
}

pub fn read_search(v: &Value) -> (String, Vec<crate::search::Found>) {
    (v["words"].as_str().unwrap_or("").to_string(), serde_json::from_value(v["found"].clone()).unwrap_or_default())
}

/// `past`: every past conversation there, by name, on any account.
pub fn past_answer(past: &[crate::sessions::Past]) -> Value {
    json!({"ev": "past", "past": past})
}

pub fn read_past(v: &Value) -> Vec<crate::sessions::Past> {
    serde_json::from_value(v["past"].clone()).unwrap_or_default()
}

/// `ls` without files: whether the folder is there, and its folders.
pub fn read_dirs(v: &Value) -> (bool, Vec<String>) {
    (v["ok"].as_bool() == Some(true), serde_json::from_value(v["names"].clone()).unwrap_or_default())
}

/// A transcript's first `len` bytes (at most its last TRANSCRIPT_MAX of them, from a line's
/// start).
pub fn transcript_end(path: &Path, len: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let from = len.saturating_sub(TRANSCRIPT_MAX);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.take(len - from).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let start = if from > 0 { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) } else { 0 };
    String::from_utf8_lossy(&buf[start..]).into_owned()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// A command run there: whether it worked, and what it said (or why it couldn't be asked).
fn outcome(r: Result<Value, String>) -> (bool, String) {
    match r {
        Ok(v) => (v["ok"] == true, v["out"].as_str().unwrap_or("").to_string()),
        Err(e) => (false, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tab's account and folder in a folder of their own: two saved conversations (one named),
    /// prompts typed there, Claude Code's release notes, and a few files.
    fn here(name: &str) -> (PathBuf, Here) {
        let root = std::env::temp_dir().join(format!("crud-place-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let account = Account { name: "personal".into(), config_dir: Some(root.join("cfg")), work: false };
        let cwd = root.join("proj");
        let saved = account.projects_dir(&cwd);
        for d in [&saved, &cwd.join("sub"), &root.join("cfg/cache")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let said = |text: &str| {
            format!(
                "{}\n{}\n",
                json!({"type": "user", "uuid": "u1", "parentUuid": null, "message": {"role": "user", "content": text}}),
                json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": {"role": "assistant", "content": [{"type": "text", "text": "noted"}]}})
            )
        };
        std::fs::write(saved.join("abc.jsonl"), said("the first")).unwrap();
        std::fs::write(saved.join("def.jsonl"), format!("{}{}\n", said("the second"), json!({"type": "custom-title", "customTitle": "Second", "sessionId": "def"}))).unwrap();
        let typed = |d: &str| json!({"display": d, "project": cwd.to_string_lossy()}).to_string();
        std::fs::write(root.join("cfg/history.jsonl"), [typed("one"), typed("two"), json!({"display": "elsewhere", "project": "/x"}).to_string()].join("\n")).unwrap();
        std::fs::write(root.join("cfg/cache/changelog.md"), "## 2.1.346\n- things\n").unwrap();
        std::fs::write(cwd.join("notes.txt"), "notes here").unwrap();
        std::fs::write(cwd.join("bin.dat"), b"a\0b").unwrap();
        // `claude` standing in: what it's asked, said back.
        let opts = SpawnOpts { bin: "echo".into(), config_dir: account.config_dir.clone(), cwd: cwd.clone(), ..Default::default() };
        (root, Here { account, cwd, session: "def".into(), opts })
    }

    /// The same tab asked through its host: `serve` answering, its question and answer as text,
    /// an error answer as Err (as a window takes them).
    fn through_host(h: &Here) -> Place {
        let (h, n) = (h.clone(), std::sync::atomic::AtomicU64::new(0));
        Place::There(Arc::new(move |mut q| {
            // (Numbered as a window numbers what it asks.)
            q["id"] = json!(1000 + n.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            let q: Value = serde_json::from_str(&q.to_string()).unwrap();
            let a: Value = serde_json::from_str(&serve(&h, &q).expect("a question the host answers").to_string()).unwrap();
            if a["ev"] == "error" { Err(a["error"].as_str().unwrap_or("").to_string()) } else { Ok(a) }
        }))
    }

    fn shown(l: Result<Vec<StoredSession>, String>) -> Vec<(String, String, Option<String>, usize, u64)> {
        l.unwrap().into_iter().map(|s| (s.id, s.label, s.name, s.messages, s.modified.duration_since(std::time::SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64)).collect()
    }

    #[test]
    fn every_question_is_answered_the_same_here_and_through_a_host() {
        let (root, h) = here("same");
        let (here, there) = (Place::Here(Box::new(h.clone())), through_host(&h));
        let both = [&here, &there];
        // Saved conversations: all, one, and one that isn't there (the folder's, then).
        for id in [None, Some("def"), Some("nope")] {
            let [a, b] = both.map(|p| shown(p.sessions(id)));
            assert_eq!(a, b, "sessions {id:?}");
            assert_eq!(a.len(), if id == Some("def") { 1 } else { 2 });
        }
        let def = here.sessions(Some("def")).unwrap().remove(0);
        assert_eq!(def.name.as_deref(), Some("Second"));
        let [a, b] = [here.transcript(&def, &root.join("t1")), there.transcript(&def, &root.join("t2"))].map(|p| std::fs::read_to_string(p.unwrap()).unwrap());
        assert_eq!(a, b);
        let [a, b] = both.map(|p| p.prompts());
        assert_eq!((&a, &b), (&vec!["one".to_string(), "two".into()], &a));
        let [a, b] = both.map(|p| p.release_notes());
        assert!(a.as_deref().is_some_and(|t| t.contains("2.1.346")) && a == b);
        let [a, b] = both.map(|p| p.entries(&h.cwd));
        assert_eq!(a, b);
        assert!(a.contains(&("sub".into(), true)) && a.contains(&("notes.txt".into(), false)));
        for f in ["notes.txt", "sub", "bin.dat", "missing", "~/nowhere"] {
            let [a, b] = both.map(|p| p.read(Path::new(f)));
            assert_eq!(a, b, "read {f}");
        }
        assert_eq!(here.read(Path::new("notes.txt")), Ok(Read::Text(h.cwd.join("notes.txt"), "notes here".into())));
        assert_eq!(here.read(Path::new("sub")), Ok(Read::Folder(h.cwd.join("sub"))));
        for name in ["out.md", "../out.md", ""] {
            let [a, b] = both.map(|p| p.export(name, "# exported"));
            assert_eq!(a, b, "export {name:?}");
        }
        assert_eq!(std::fs::read_to_string(h.cwd.join("out.md")).unwrap(), "# exported");
        // `!` in the tab's folder, what it said and whether it worked; `#` in its CLAUDE.md.
        let [a, b] = both.map(|p| p.bang("pwd; echo oops >&2; false"));
        assert_eq!((&a, &b), (&(false, format!("{}\noops\n", h.cwd.display())), &a));
        let [a, b] = both.map(|p| p.bang("cat notes.txt"));
        assert_eq!((&a, &b), (&(true, "notes here".to_string()), &a));
        for note in ["first", "  second  ", " "] {
            let [a, b] = both.map(|p| p.memory(note));
            assert_eq!(a, b, "memory {note:?}");
        }
        assert_eq!(std::fs::read_to_string(h.cwd.join("CLAUDE.md")).unwrap(), "- first\n- first\n- second\n- second\n");
        // The account's settings.json (not there yet, then there), and a file saved from an
        // editor: new, changed meanwhile, over it, and never a credentials file or a relative path.
        let [a, b] = both.map(|p| p.settings_file());
        assert_eq!((&a, &b), (&Ok((h.account.dir().join("settings.json"), None)), &a));
        std::fs::write(h.account.dir().join("settings.json"), "{}").unwrap();
        let [a, b] = both.map(|p| p.settings_file());
        assert_eq!((&a, &b), (&Ok((h.account.dir().join("settings.json"), Some("{}".to_string()))), &a));
        use crate::fileedit::Unsaved;
        for (i, p) in both.iter().enumerate() {
            let f = h.cwd.join(format!("saved{i}.json"));
            assert_eq!(p.save(&f, "{\"a\": 1}", None, false, false), Ok(None), "a new file");
            assert_eq!(p.save(&f, "{\"a\": 2}", Some("{}"), false, false), Err(Unsaved::Changed), "changed since it was read");
            assert_eq!(p.save(&f, "{\"a\": 2}", Some("{\"a\": 1}"), false, false), Ok(Some(crate::settings::bak_of(&f))));
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\": 2}");
            assert_eq!(std::fs::read_to_string(crate::settings::bak_of(&f)).unwrap(), "{\"a\": 1}");
            assert_eq!(p.save(&f, "{}", Some("old"), true, false).map(|k| k.is_some()), Ok(true), "over it");
            assert!(matches!(p.save(Path::new("rel.json"), "{}", None, false, false), Err(Unsaved::Failed(_))));
            assert!(matches!(p.save(&h.account.dir().join(".credentials.json"), "{}", None, true, false), Err(Unsaved::Failed(_))));
        }
        assert!(!h.account.dir().join(".credentials.json").exists());
        let [a, b] = both.map(|p| p.mcp(&["list".into()]));
        assert_eq!((&a, &b), (&(true, "mcp list\n".to_string()), &a));
        let [a, b] = both.map(|p| p.logout());
        assert_eq!((&a, &b), (&(true, "auth logout\n".to_string()), &a));
        // /rename (an engine without its own; one that titled it keeps its title): the
        // conversation it's on, renamed; none yet: said so, the same both ways.
        let on_abc = Here { session: "abc".into(), ..h.clone() };
        for (p, name) in [(Place::Here(Box::new(on_abc.clone())), "Renamed here"), (through_host(&on_abc), "Renamed there")] {
            p.rename(name).unwrap();
            assert_eq!(here.sessions(Some("abc")).unwrap()[0].name.as_deref(), Some(name));
        }
        let none = Here { session: String::new(), ..h.clone() };
        let [a, b] = [Place::Here(Box::new(none.clone())), through_host(&none)].map(|p| p.rename("x"));
        assert!(a.is_err() && a == b);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// What the New tab page asks a computer reads back, from the host's answer sent as text, as
    /// what the computer has.
    #[test]
    fn a_computers_answers_read_back_as_what_it_has() {
        let wire = |v: Value| -> Value { serde_json::from_str(&v.to_string()).unwrap() };
        let (root, h) = here("computer");
        // Its accounts, folders and home.
        let mut cfg = crate::config::Config::load_from(&root.join("none.json"));
        cfg.accounts = vec![h.account.clone(), Account { name: "work".into(), config_dir: Some(root.join("w")), work: true }];
        cfg.default_account = "work".into();
        cfg.folders = vec![(h.cwd.clone(), "personal".into())];
        let sent = info_answer(&cfg);
        let i = read_info(&wire(sent.clone()));
        assert_eq!(i.accounts.iter().map(|a| (a.name.as_str(), a.work)).collect::<Vec<_>>(), [("personal", false), ("work", true)]);
        assert_eq!((i.default.as_str(), i.folders.as_slice(), i.home), ("work", cfg.folders.as_slice(), crate::config::home()));
        assert_eq!(i.entries, sent["entries"]);
        // What runs there, and which of them are its tabs: by conversation, or by the id one runs
        // under before it has one.
        let live = crate::running::parse_live(
            1,
            r#"[{"pid":7,"sessionId":"s-old","name":"a","cwd":"/p","kind":"interactive","status":"idle","startedAt":1},
                {"pid":8,"sessionId":"s-new","name":"","cwd":"/q","kind":"interactive","status":"busy","startedAt":2},
                {"pid":9,"sessionId":"s-other","name":"b","cwd":"/r","kind":"background","status":"idle","startedAt":3}]"#,
        );
        assert_eq!(live.len(), 3);
        let mine = [("s-old".to_string(), 4), ("s-new".to_string(), 5)].into_iter().collect();
        let (l, tabs, errors) = read_running(&wire(running_answer(&live, &mine, &["work: not logged in".into()])));
        assert_eq!((l, tabs, errors), (live, vec![Some(4), Some(5), None], vec!["work: not logged in".to_string()]));
        // Past conversations with the words.
        let found = crate::search::Index::default().search(std::slice::from_ref(&h.account), "second", 10);
        assert_eq!(found.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["def"]);
        assert_eq!(read_search(&wire(search_answer("second", &found))), ("second".to_string(), found));
        // Past conversations by name.
        let past = vec![crate::sessions::Past { account: 1, id: "s".into(), cwd: "/p/ü x".into(), label: "a “name”".into(), modified: std::time::SystemTime::now(), scratch: true, gone: true }];
        assert_eq!(read_past(&wire(past_answer(&past))), past);
        // A folder's folders (a host answers `ls` for both pages).
        let (ok, names) = read_dirs(&wire(ls_answer(&json!({"path": h.cwd}))));
        assert!(ok);
        assert!(names.contains(&"sub".to_string()) && !names.contains(&"notes.txt".to_string()), "{names:?}");
        assert!(!read_dirs(&wire(ls_answer(&json!({"path": root.join("gone")})))).0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_check_says_everything_in_its_folders_log_and_how_it_ended() {
        let (root, h) = here("check");
        let logs = root.join("logs");
        let (log, code) = run_check("echo out; echo err >&2; exit 3", &h.cwd, None, &logs);
        assert_eq!((std::fs::read_to_string(&log).unwrap().as_str(), code), ("out\nerr\n", Some(3)));
        let (again, code) = run_check("pwd", &h.cwd, None, &logs);
        assert_eq!((again, code), (log.clone(), Some(0)), "the folder's own log, over again");
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), h.cwd.to_string_lossy());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_transcript_sent_starts_at_a_whole_line() {
        let (root, _) = here("whole");
        let p = root.join("t.jsonl");
        std::fs::write(&p, "{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n").unwrap();
        assert_eq!(transcript_end(&p, 16), "{\"a\":1}\n{\"b\":2}\n");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
