//! Crud-Edit, the user's document app: its tools for Claude through Crud-Code, and files opened
//! in it.
//!
//! Its MCP tools are relayed by an in-process server of Crud-Code's own (`crud-edit`): each call
//! is an MCP session of its own with the running app's socket (started if it isn't running, as
//! `crud-edit mcp` would), named for the tab, so the app's Changes panel says which tab made each
//! change. For a sandboxed tab, every path argument (marked `x-crud-path`: read or write, in the
//! tool's schema) is taken as the sandbox names it, found where it really is (symlinks and `..`
//! resolved) and checked there: what the sandbox couldn't read or write is refused, saying why,
//! and the app is given the real path. Such a tab works only on the documents in its sandbox (and
//! those it made), and doesn't see the window.
//!
//! What the app lists is kept (in the state folder), so a tab's engine has the tools without the
//! app running.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::sandbox::{Kind, Policy};

/// The server's name: its tools are `mcp__crud-edit__…`, as `claude mcp add crud-edit` would make them.
pub const SERVER: &str = "crud-edit";
/// Its switch among the built-in tools.
pub const SWITCH: &str = "crud_edit";
const PROGRAM: &str = "crud-edit";
const PROTOCOL: &str = "2025-11-25";
/// How long a started app has to open its socket.
const START_WAIT: Duration = Duration::from_secs(20);
const WINDOW_TOOL: &str = "view_window";
const LIST_TOOL: &str = "list_documents";

/// Said before the app has been seen.
const DEFAULT_INSTRUCTIONS: &str = "Crud-Edit is the user's document app (PDF): its tools act on what's open in its window, list_documents first.";
const SANDBOXED: &str = "This tab is sandboxed: paths are its sandbox's, list_documents lists only the documents in it, and view_window isn't offered.";

/// Where the running app listens (as Crud-Edit makes it).
pub fn socket_path() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = tests::SOCKET.lock().unwrap().clone() {
        return p;
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("crud-edit/mcp.sock"),
        None => std::env::temp_dir().join(format!("crud-edit-{}/mcp.sock", rustix::process::getuid().as_raw())),
    }
}

/// What the app said of itself when last seen: its program, its instructions and its tools.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Known {
    exe: Option<PathBuf>,
    instructions: String,
    tools: Vec<Value>,
}

static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(|| Mutex::new(kept_file().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()));
/// Bumped when the tools change: an engine that listed them is told.
static CHANGED: AtomicU64 = AtomicU64::new(0);
/// The app (its pid) whose tools are the ones known: another one is asked again.
static ASKED: Mutex<Option<u32>> = Mutex::new(None);

fn kept_file() -> Option<PathBuf> {
    if cfg!(test) { None } else { Some(crate::config::state_dir().join("crud-edit.json")) }
}

fn with_known<R>(f: impl FnOnce(&Known) -> R) -> R {
    match KNOWN.lock() {
        Ok(k) => f(&k),
        Err(e) => f(&e.into_inner()),
    }
}

pub fn changed() -> u64 {
    CHANGED.load(Ordering::Relaxed)
}

/// The program: on PATH, else the one last seen running.
pub fn program() -> Option<PathBuf> {
    crate::platform::which(PROGRAM).or_else(|| with_known(|k| k.exe.clone()).filter(|p| p.is_file()))
}

/// Whether Crud-Edit is here: installed, seen, or running.
pub fn available() -> bool {
    !cfg!(test) && (program().is_some() || socket_path().exists())
}

/// Crud-Edit's own folder in the runtime dir, made if it isn't there (as the app makes it): for a
/// sandbox that sees the rest of the runtime dir to hide (its engine reaches the app through
/// Crud-Code, checked, not straight).
#[cfg_attr(test, allow(dead_code))]
pub fn socket_dir() -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = socket_path().parent()?.to_path_buf();
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    dir.is_dir().then_some(dir)
}

/// The server's instructions for a tab (sandboxed or not).
pub fn instructions(sandboxed: bool) -> String {
    let own = with_known(|k| k.instructions.clone());
    let own = if own.is_empty() { DEFAULT_INSTRUCTIONS.to_string() } else { own };
    if sandboxed { format!("{own} {SANDBOXED}") } else { own }
}

/// The tools for a tab, as last seen (none before the app has been).
pub fn tools(sandboxed: bool) -> Vec<Value> {
    let mut t = with_known(|k| k.tools.clone());
    if sandboxed {
        t.retain(|t| t["name"] != WINDOW_TOOL);
    }
    t
}

/// Its tools asked of the app if it's running (not started), off the caller's thread.
pub fn look() {
    if with_known(|k| k.tools.is_empty()) && socket_path().exists() {
        std::thread::spawn(|| {
            let _ = Conn::open("Crud-Code", false);
        });
    }
}

// ------------------------------------------------------------------------ the connection ---

struct Conn {
    r: BufReader<UnixStream>,
    w: UnixStream,
    next: u64,
    pid: u32,
}

/// The running app's socket, if it's yours: the stream and the app's pid.
fn connect() -> Result<(UnixStream, u32), String> {
    let s = UnixStream::connect(socket_path()).map_err(|e| format!("Crud-Edit isn't running ({e})"))?;
    let cred = rustix::net::sockopt::socket_peercred(&s).map_err(|e| format!("Crud-Edit's socket: {e}"))?;
    if cred.uid != rustix::process::getuid() {
        return Err(format!("{} isn't your Crud-Edit's", socket_path().display()));
    }
    Ok((s, cred.pid.as_raw_pid() as u32))
}

/// Starts the app (detached; reaped when it ends).
fn launch() -> Result<(), String> {
    let prog = program().ok_or("Crud-Edit isn't installed here (no crud-edit on PATH)")?;
    let mut child = Command::new(&prog).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn().map_err(|e| format!("couldn't start {}: {e}", prog.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

impl Conn {
    /// A session with the app as `name` (`start`: starting it if it isn't running). The app's
    /// tools are asked again the first time it's met.
    fn open(name: &str, start: bool) -> Result<Conn, String> {
        let (s, pid) = match connect() {
            Ok(x) => x,
            Err(e) if !start => return Err(e),
            Err(_) => {
                launch()?;
                let until = Instant::now() + START_WAIT;
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    if let Ok(x) = connect() {
                        break x;
                    }
                    if Instant::now() > until {
                        return Err(format!("Crud-Edit started, but its socket ({}) never appeared", socket_path().display()));
                    }
                }
            }
        };
        let w = s.try_clone().map_err(|e| e.to_string())?;
        let mut c = Conn { r: BufReader::new(s), w, next: 0, pid };
        let client = json!({"name": "crud-code", "title": name, "version": env!("CARGO_PKG_VERSION")});
        let init = c.ask("initialize", json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": client}))?;
        writeln!(c.w, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).map_err(|e| e.to_string())?;
        let met = ASKED.lock().is_ok_and(|a| *a == Some(pid));
        if !met {
            c.learn(init["instructions"].as_str().unwrap_or(""))?;
        }
        Ok(c)
    }

    /// A request's result, or its error said.
    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        writeln!(self.w, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).map_err(|e| format!("Crud-Edit: {e}"))?;
        loop {
            let mut line = String::new();
            if self.r.read_line(&mut line).map_err(|e| format!("Crud-Edit: {e}"))? == 0 {
                return Err("Crud-Edit closed the connection before it answered".into());
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v["id"] == id && v.get("method").is_none() {
                return match v.get("error") {
                    Some(e) => Err(format!("Crud-Edit: {}", e["message"].as_str().unwrap_or("it refused"))),
                    None => Ok(v["result"].clone()),
                };
            }
            // Its own requests (none are expected): not something this client does.
            if let (Some(rid), Some(_)) = (v.get("id"), v.get("method")) {
                let _ = writeln!(self.w, "{}", json!({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "not supported"}}));
            }
        }
    }

    /// A tool's result.
    fn tool(&mut self, name: &str, args: Value) -> Result<Value, String> {
        self.ask("tools/call", json!({"name": name, "arguments": args}))
    }

    /// The app's tools and program, kept; engines told if they changed.
    fn learn(&mut self, instructions: &str) -> Result<(), String> {
        let mut tools = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let r = self.ask("tools/list", params)?;
            tools.extend(r["tools"].as_array().cloned().unwrap_or_default());
            cursor = r.get("nextCursor").cloned().unwrap_or(Value::Null);
            if cursor.is_null() || tools.len() > 1000 {
                break;
            }
        }
        // (A rebuilt program reads as "… (deleted)" until it's started again.)
        let exe = std::fs::read_link(format!("/proc/{}/exe", self.pid)).ok().map(|p| PathBuf::from(p.to_string_lossy().trim_end_matches(" (deleted)"))).filter(|p| !cfg!(test) && p.is_file());
        let new = Known { exe: exe.or_else(|| with_known(|k| k.exe.clone())), instructions: instructions.to_string(), tools };
        if let Ok(mut k) = KNOWN.lock()
            && *k != new
        {
            if k.tools != new.tools {
                CHANGED.fetch_add(1, Ordering::Relaxed);
            }
            *k = new.clone();
            if let (Some(f), Ok(b)) = (kept_file(), serde_json::to_vec(&new)) {
                let _ = std::fs::write(f, b);
            }
        }
        if let Ok(mut a) = ASKED.lock() {
            *a = Some(self.pid);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------- the calls ---

/// Who asks, and what its sandbox lets it reach.
#[derive(Clone)]
pub struct Asker {
    /// Its name to the app (the tab's).
    pub name: String,
    pub sandbox: Option<Policy>,
    pub home: PathBuf,
    pub uid: u32,
    /// Documents it made (the app's pid, the doc_id), not saved anywhere yet: its own.
    pub made: Arc<Mutex<Vec<(u32, u64)>>>,
}

fn said(text: &str, error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": error})
}

/// A tool call relayed to the app: its result, as the app's (a refusal as an error result).
pub fn call(asker: &Asker, tool: &str, args: Value) -> Value {
    relay(asker, tool, args).unwrap_or_else(|why| said(&why, true))
}

fn schema(tool: &str) -> Option<Value> {
    with_known(|k| k.tools.iter().find(|t| t["name"] == tool).cloned())
}

fn relay(asker: &Asker, tool: &str, mut args: Value) -> Result<Value, String> {
    if !args.is_object() {
        args = json!({});
    }
    let Some(p) = asker.sandbox.as_ref() else {
        return Conn::open(&asker.name, true)?.tool(tool, args);
    };
    if tool == WINDOW_TOOL {
        return Err("view_window isn't offered to a sandboxed tab: the window shows documents from outside its sandbox.".into());
    }
    // Its paths checked by the schema of the app it goes to (learnt on connecting to an app
    // not met yet), never one kept from before: a path a newer app marks is checked too.
    let mut c = Conn::open(&asker.name, true)?;
    let schema = schema(tool).ok_or_else(|| format!("Crud-Edit has no tool {tool}"))?;
    paths(p, &asker.home, asker.uid, &schema, &mut args)?;
    // The documents it may work on: those in its sandbox, and those it made.
    let listed = c.tool(LIST_TOOL, json!({}))?;
    let mut docs: Value = listed["content"][0]["text"].as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_else(|| json!({"documents": []}));
    let made = asker.made.lock().map(|m| m.clone()).unwrap_or_default();
    let pid = c.pid;
    if let Some(list) = docs["documents"].as_array_mut() {
        list.retain_mut(|d| {
            let id = d["doc_id"].as_u64().unwrap_or(u64::MAX);
            match d["path"].as_str().filter(|s| !s.is_empty()) {
                Some(real) if reaches(p, &asker.home, asker.uid, Path::new(real), false) => {
                    d["path"] = json!(inside(p, &asker.home, asker.uid, Path::new(real)).display().to_string());
                    true
                }
                Some(_) => false,
                None => made.contains(&(pid, id)),
            }
        });
    }
    let doc = |id: u64| docs["documents"].as_array().and_then(|l| l.iter().find(|d| d["doc_id"].as_u64() == Some(id)).cloned());
    if tool == LIST_TOOL {
        return Ok(said(&serde_json::to_string_pretty(&docs).unwrap_or_default(), false));
    }
    if let Some(id) = args.get("doc_id").filter(|v| !v.is_null()) {
        let Some(d) = id.as_u64().and_then(doc) else {
            return Err(format!("document {id} isn't one this tab can use: list_documents lists those in its sandbox (and those it made)."));
        };
        // Saved in place: where it is must be somewhere the sandbox writes.
        if tool == "save_document" && args.get("save_as").is_none_or(Value::is_null) {
            let real = d["path"].as_str().and_then(|s| real_path(p, &asker.home, asker.uid, s, true).ok());
            if d["path"].as_str().is_some_and(|s| !s.is_empty()) && real.is_none() {
                return Err(format!("{} is read-only to this tab's sandbox: save it with save_as somewhere it writes.", d["path"].as_str().unwrap_or("")));
            }
        }
    }
    let r = c.tool(tool, args)?;
    // A document it made or opened, made its own if it has no file yet.
    if r["isError"] != true
        && let Some(id) = r["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| v["doc_id"].as_u64())
        && let Ok(mut m) = asker.made.lock()
        && !m.contains(&(pid, id))
    {
        m.push((pid, id));
    }
    Ok(r)
}

/// Each path argument `schema` marks, checked for the sandbox and made its real path.
fn paths(p: &Policy, home: &Path, uid: u32, schema: &Value, args: &mut Value) -> Result<(), String> {
    let Some(props) = schema["inputSchema"]["properties"].as_object() else { return Ok(()) };
    for (key, prop) in props {
        let Some(mark) = prop.get("x-crud-path").or_else(|| prop["items"].get("x-crud-path")).and_then(Value::as_str) else { continue };
        // (Anything but read is held to what the sandbox writes.)
        let write = mark != "read";
        let Some(v) = args.get_mut(key) else { continue };
        match v {
            Value::String(s) => *s = real_path(p, home, uid, s, write)?.display().to_string(),
            Value::Array(list) => {
                for x in list {
                    match x {
                        Value::String(s) => *s = real_path(p, home, uid, s, write)?.display().to_string(),
                        _ => return Err(format!("{key}: paths are strings")),
                    }
                }
            }
            Value::Null => {}
            _ => return Err(format!("{key}: a path is a string")),
        }
    }
    Ok(())
}

/// `given`, a path as the sandbox names it, where it really is (canonical; a file to write: its
/// folder's), if the sandbox can read it (or write there); else why not.
pub fn real_path(p: &Policy, home: &Path, uid: u32, given: &str, write: bool) -> Result<PathBuf, String> {
    let path = Path::new(given);
    if !path.is_absolute() {
        return Err(format!("{given}: not an absolute path"));
    }
    let refused = || {
        if write {
            format!("{given}: not somewhere this tab's sandbox can write (outside it, read-only to it, or its folder isn't there)")
        } else {
            format!("{given}: not a file this tab's sandbox can read (outside it, or not there)")
        }
    };
    let out = outside(p, home, uid, path).ok_or_else(refused)?;
    let real = if write {
        let (Some(dir), Some(name)) = (out.parent(), out.file_name()) else { return Err(refused()) };
        std::fs::canonicalize(dir).map_err(|_| refused())?.join(name)
    } else {
        std::fs::canonicalize(&out).map_err(|_| refused())?
    };
    if reaches(p, home, uid, &real, write) { Ok(real) } else { Err(refused()) }
}

/// Where `path`, as the sandbox names it, is outside it (before symlinks): the same path, or in
/// the account's own /tmp, runtime dir or home. None: somewhere empty to it.
fn outside(p: &Policy, home: &Path, uid: u32, path: &Path) -> Option<PathBuf> {
    if p.kind == Kind::Hide || p.rw.iter().chain(&p.ro).any(|b| path.starts_with(b)) {
        return Some(path.to_path_buf());
    }
    let run = PathBuf::from(format!("/run/user/{uid}"));
    let own = [(Path::new("/tmp"), &p.shared.tmp), (run.as_path(), &p.shared.run), (home, &p.home)];
    // (The deepest: they don't nest, but a test's might.)
    match own.into_iter().filter(|(at, _)| path.starts_with(at)).max_by_key(|(at, _)| at.components().count()) {
        Some((at, own)) => own.as_ref().map(|o| o.join(path.strip_prefix(at).unwrap_or(path))),
        None => Some(path.to_path_buf()),
    }
}

/// `real` (a real path) as the sandbox names it.
fn inside(p: &Policy, home: &Path, uid: u32, real: &Path) -> PathBuf {
    if p.kind == Kind::Allow && !p.rw.iter().chain(&p.ro).any(|b| real.starts_with(b)) {
        let run = PathBuf::from(format!("/run/user/{uid}"));
        let own = [(Path::new("/tmp"), &p.shared.tmp), (run.as_path(), &p.shared.run), (home, &p.home)];
        let found = own.into_iter().filter_map(|(at, o)| Some((at, o.as_ref().filter(|o| real.starts_with(o))?))).max_by_key(|(_, o)| o.components().count());
        if let Some((at, o)) = found {
            return at.join(real.strip_prefix(o).unwrap_or(real));
        }
    }
    real.to_path_buf()
}

/// Whether the sandbox reads (or writes) what's really at `real` (canonical).
fn reaches(p: &Policy, home: &Path, uid: u32, real: &Path, write: bool) -> bool {
    if p.hide.iter().any(|h| real.starts_with(h)) {
        return false;
    }
    match p.kind {
        Kind::Hide => true,
        Kind::Allow => {
            // The deepest folder bound in decides.
            let bound = p.rw.iter().map(|b| (b, true)).chain(p.ro.iter().map(|b| (b, false))).filter(|(b, _)| real.starts_with(b)).max_by_key(|(b, rw)| (b.components().count(), *rw));
            if let Some((_, rw)) = bound {
                return rw || !write;
            }
            if [&p.shared.tmp, &p.shared.run, &p.home].into_iter().flatten().any(|o| real.starts_with(o)) {
                return true;
            }
            // The rest of the system, read-only; home, /tmp and the runtime dir are its own.
            !write && !(real.starts_with(home) || real.starts_with("/tmp") || real.starts_with(format!("/run/user/{uid}")))
        }
    }
}

// --------------------------------------------------------------------- files opened in it ---

/// Whether Crud-Edit opens files like `path` (PDFs, for now).
pub fn opens(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf")) && program().is_some()
}

/// `path` opened in Crud-Edit (off the caller's thread): the running app is handed it and comes
/// forward; with none running, it starts with it. Err: what the app said.
pub fn open(path: &Path) -> Result<(), String> {
    let prog = program().ok_or("Crud-Edit isn't installed here (no crud-edit on PATH)")?;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut c = Command::new(&prog);
    c.arg(&path).stdin(Stdio::null()).stdout(Stdio::null());
    if connect().is_err() {
        // This one becomes the app.
        let mut child = c.stderr(Stdio::null()).process_group(0).spawn().map_err(|e| format!("couldn't start {}: {e}", prog.display()))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }
    let mut child = c.stderr(Stdio::piped()).spawn().map_err(|e| format!("couldn't run {}: {e}", prog.display()))?;
    let mut err = String::new();
    // (Read to its end: should the app have gone meanwhile, this one is it, and keeps writing.)
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    match child.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err(err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("Crud-Edit couldn't open it").trim().to_string()),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::sandbox::Shared;

    /// A stand-in app's socket.
    pub static SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);

    fn allow(root: &Path) -> Policy {
        Policy {
            kind: Kind::Allow,
            rw: vec![root.join("home/me/job")],
            ro: vec![root.join("home/me/job/ro"), root.join("home/me/.cargo")],
            hide: vec![root.join("home/me/job/secret")],
            gpg: None,
            home: Some(root.join("acct/home")),
            shared: Shared { ns: None, tmp: Some(root.join("tmp/crud/work")), run: None },
        }
    }

    #[test]
    fn a_sandboxed_path_is_found_where_it_really_is_and_held_to_what_the_sandbox_reaches() {
        let t = std::env::temp_dir().join(format!("crud-edit-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        let root = std::fs::canonicalize(&t).unwrap();
        let home = root.join("home/me");
        for d in ["home/me/job/ro", "home/me/job/secret", "home/me/.cargo", "home/me/private", "acct/home/docs", "tmp/crud/work", "tmp/crud/personal"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["home/me/job/a.pdf", "home/me/job/ro/b.pdf", "home/me/job/secret/c.pdf", "home/me/private/d.pdf", "acct/home/docs/e.pdf", "tmp/crud/work/f.pdf", "tmp/crud/personal/g.pdf"] {
            std::fs::write(root.join(f), b"%PDF").unwrap();
        }
        std::os::unix::fs::symlink(root.join("home/me/private/d.pdf"), root.join("home/me/job/link.pdf")).unwrap();
        let p = allow(&root);
        let s = |p: &Path| p.display().to_string();
        let real = |given: &str, write: bool| real_path(&p, &home, 7, given, write);
        // Its folder: read and written, as it is.
        assert_eq!(real(&s(&root.join("home/me/job/a.pdf")), false).unwrap(), root.join("home/me/job/a.pdf"));
        assert_eq!(real(&s(&root.join("home/me/job/new.pdf")), true).unwrap(), root.join("home/me/job/new.pdf"));
        // Read-only inside it, hidden inside it, and outside it through a link or `..`.
        assert!(real(&s(&root.join("home/me/job/ro/b.pdf")), false).is_ok());
        assert!(real(&s(&root.join("home/me/job/ro/new.pdf")), true).unwrap_err().contains("can write"));
        assert!(real(&s(&root.join("home/me/job/secret/c.pdf")), false).unwrap_err().contains("can read"));
        assert!(real(&s(&root.join("home/me/job/link.pdf")), false).is_err());
        assert!(real(&format!("{}/home/me/job/../private/d.pdf", s(&root)), false).is_err());
        assert!(real(&format!("{}/home/me/job/../private/new.pdf", s(&root)), true).is_err());
        // Its home is its own: ~/docs is the account's.
        assert_eq!(real(&s(&home.join("docs/e.pdf")), false).unwrap(), root.join("acct/home/docs/e.pdf"));
        assert!(real(&s(&home.join("private/d.pdf")), false).is_err());
        // Relative, and a folder to write to that isn't there.
        assert!(real("job/a.pdf", false).unwrap_err().contains("absolute"));
        assert!(real(&s(&root.join("home/me/job/none/x.pdf")), true).is_err());
        // Its own /tmp, as it names it, and back.
        let mut q = p.clone();
        let at = |rest: &str| PathBuf::from("/tmp").join(rest);
        assert_eq!(outside(&q, &home, 7, &at("f.pdf")), Some(root.join("tmp/crud/work/f.pdf")));
        assert_eq!(real_path(&q, &home, 7, "/tmp/f.pdf", false).unwrap(), root.join("tmp/crud/work/f.pdf"));
        assert_eq!(inside(&q, &home, 7, &root.join("tmp/crud/work/f.pdf")), at("f.pdf"));
        assert_eq!(inside(&q, &home, 7, &root.join("acct/home/docs/e.pdf")), home.join("docs/e.pdf"));
        q.shared.tmp = None;
        assert_eq!(outside(&q, &home, 7, &at("f.pdf")), None);
        // The system: read, never written.
        assert!(reaches(&p, &home, 7, Path::new("/usr/share/doc/x.pdf"), false));
        assert!(!reaches(&p, &home, 7, Path::new("/usr/share/doc/x.pdf"), true));
        // Hiding others: all but what's hidden.
        let h = Policy { kind: Kind::Hide, rw: vec![], ro: vec![], hide: vec![root.join("home/me/private")], gpg: None, home: None, shared: Shared::default() };
        assert!(real_path(&h, &home, 7, &s(&root.join("home/me/job/a.pdf")), true).is_ok());
        assert!(real_path(&h, &home, 7, &s(&root.join("home/me/job/link.pdf")), false).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn marked_arguments_are_checked_and_given_as_their_real_paths() {
        let t = std::env::temp_dir().join(format!("crud-edit-args-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("crud-edit-args-{}", std::process::id()));
        let home = root.join("home/me");
        std::fs::create_dir_all(root.join("home/me/job")).unwrap();
        std::fs::create_dir_all(root.join("home/me/private")).unwrap();
        std::fs::write(root.join("home/me/job/a.png"), b"x").unwrap();
        std::fs::write(root.join("home/me/private/b.png"), b"x").unwrap();
        let p = allow(&root);
        let schema = json!({"name": "create_pdf", "inputSchema": {"properties": {
            "images": {"type": "array", "items": {"type": "string"}, "x-crud-path": "read"},
            "save_as": {"type": ["string", "null"], "x-crud-path": "write"},
            "title": {"type": "string"}
        }}});
        let job = |f: &str| root.join("home/me/job").join(f).display().to_string();
        let mut args = json!({"images": [format!("{}/home/me/job/./a.png", root.display())], "save_as": job("out.pdf"), "title": "/etc/shadow"});
        paths(&p, &home, 7, &schema, &mut args).unwrap();
        assert_eq!(args["images"][0], job("a.png"));
        assert_eq!(args["save_as"], job("out.pdf"));
        assert_eq!(args["title"], "/etc/shadow");
        let mut args = json!({"images": [job("a.png"), root.join("home/me/private/b.png").display().to_string()], "save_as": null});
        assert!(paths(&p, &home, 7, &schema, &mut args).unwrap_err().contains("b.png"));
        let mut args = json!({"images": [job("a.png")], "save_as": root.join("home/me/private/out.pdf").display().to_string()});
        assert!(paths(&p, &home, 7, &schema, &mut args).unwrap_err().contains("can write"));
        let mut args = json!({"images": [7]});
        assert!(paths(&p, &home, 7, &schema, &mut args).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A stand-in for the app: its tools, its documents, and each call it was given.
    fn fake_app(dir: &Path, docs: Value) -> Arc<Mutex<Vec<(String, Value)>>> {
        let sock = dir.join("mcp.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        *SOCKET.lock().unwrap() = Some(sock);
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = calls.clone();
        let read = json!({"type": "string", "x-crud-path": "read"});
        let write = json!({"type": ["string", "null"], "x-crud-path": "write"});
        let tools = json!([
            {"name": "list_documents", "inputSchema": {"type": "object", "properties": {}}},
            {"name": "open_document", "inputSchema": {"type": "object", "properties": {"path": read}}},
            {"name": "create_pdf", "inputSchema": {"type": "object", "properties": {"images": {"type": "array", "items": {"type": "string"}, "x-crud-path": "read"}, "save_as": write}}},
            {"name": "get_text", "inputSchema": {"type": "object", "properties": {"doc_id": {"type": "integer"}}}},
            {"name": "save_document", "inputSchema": {"type": "object", "properties": {"doc_id": {"type": "integer"}, "save_as": write}}},
            {"name": "view_window", "inputSchema": {"type": "object", "properties": {}}}
        ]);
        std::thread::spawn(move || {
            for c in listener.incoming() {
                let Ok(c) = c else { return };
                let (calls, docs, tools) = (seen.clone(), docs.clone(), tools.clone());
                std::thread::spawn(move || {
                    let mut w = c.try_clone().unwrap();
                    for line in BufReader::new(c).lines() {
                        let Ok(v) = serde_json::from_str::<Value>(&line.unwrap_or_default()) else { return };
                        let result = match v["method"].as_str().unwrap_or("") {
                            "initialize" => json!({"protocolVersion": PROTOCOL, "capabilities": {"tools": {}}, "instructions": "The stand-in."}),
                            "tools/list" => json!({"tools": tools}),
                            "tools/call" => {
                                let (name, args) = (v["params"]["name"].as_str().unwrap_or("").to_string(), v["params"]["arguments"].clone());
                                calls.lock().unwrap().push((name.clone(), args.clone()));
                                let text = match name.as_str() {
                                    "list_documents" => docs.to_string(),
                                    "create_pdf" => json!({"doc_id": 9, "pages": 1}).to_string(),
                                    _ => json!({"ok": name, "args": args}).to_string(),
                                };
                                json!({"content": [{"type": "text", "text": text}], "isError": false})
                            }
                            _ => continue,
                        };
                        writeln!(w, "{}", json!({"jsonrpc": "2.0", "id": v["id"], "result": result})).unwrap();
                    }
                });
            }
        });
        calls
    }

    #[test]
    fn a_sandboxed_tab_works_only_on_its_own_documents_and_never_sees_the_window() {
        let root = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("crud-edit-relay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home/me");
        for d in ["home/me/job", "home/me/private", "acct/home", "tmp/crud/work", "app"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let at = |f: &str| root.join(f).display().to_string();
        for f in ["home/me/job/a.pdf", "home/me/private/b.pdf", "home/me/job/pic.png"] {
            std::fs::write(root.join(f), b"%PDF").unwrap();
        }
        let docs = json!({"documents": [
            {"doc_id": 1, "path": at("home/me/job/a.pdf"), "title": "A"},
            {"doc_id": 2, "path": at("home/me/private/b.pdf"), "title": "B"},
            {"doc_id": 9, "path": null, "title": "made"},
            {"doc_id": 10, "path": null, "title": "someone else's"}
        ]});
        let calls = fake_app(&root.join("app"), docs);
        let asker = Asker { name: "Claude (work, job)".into(), sandbox: Some(allow(&root)), home: home.clone(), uid: 7, made: Arc::default() };
        let text = |r: &Value| r["content"][0]["text"].as_str().unwrap_or("").to_string();
        let err = |r: &Value| (r["isError"] == true).then(|| text(r));

        // Its own documents only (and the app's tools learnt on the way).
        let r = call(&asker, "list_documents", json!({}));
        let listed: Value = serde_json::from_str(&text(&r)).unwrap();
        let ids: Vec<u64> = listed["documents"].as_array().unwrap().iter().map(|d| d["doc_id"].as_u64().unwrap()).collect();
        assert_eq!(ids, [1]);
        assert!(tools(true).iter().all(|t| t["name"] != "view_window") && tools(false).iter().any(|t| t["name"] == "view_window"));
        assert!(instructions(true).starts_with("The stand-in.") && instructions(true).contains("sandboxed"));

        // Not the window, not another's document; a path outside refused before the app sees it.
        assert!(err(&call(&asker, "view_window", json!({}))).unwrap().contains("sandboxed"));
        assert!(err(&call(&asker, "get_text", json!({"doc_id": 2}))).unwrap().contains("isn't one this tab can use"));
        assert!(err(&call(&asker, "get_text", json!({"doc_id": 10}))).is_some());
        let before = calls.lock().unwrap().len();
        assert!(err(&call(&asker, "open_document", json!({"path": at("home/me/private/b.pdf")}))).unwrap().contains("can read"));
        assert_eq!(calls.lock().unwrap().len(), before, "nothing reached the app");
        // A list kept from an older app (its path unmarked) isn't what's checked by.
        let marked = with_known(|k| k.tools.clone());
        if let Ok(mut k) = KNOWN.lock() {
            k.tools.iter_mut().for_each(|t| t["inputSchema"]["properties"]["path"] = json!({"type": "string"}));
        }
        *ASKED.lock().unwrap() = None;
        assert!(err(&call(&asker, "open_document", json!({"path": at("home/me/private/b.pdf")}))).unwrap().contains("can read"));
        assert_eq!(with_known(|k| k.tools.clone()), marked, "learnt again");
        assert_eq!(calls.lock().unwrap().len(), before, "nothing reached the app");

        // Its own: relayed with real paths; one it makes is its own after.
        assert!(err(&call(&asker, "get_text", json!({"doc_id": 1}))).is_none());
        assert!(err(&call(&asker, "create_pdf", json!({"images": ["/tmp/../tmp/x.png"]}))).is_some(), "its /tmp has no x.png");
        let r = call(&asker, "create_pdf", json!({"images": [format!("{}/home/me/job/./pic.png", root.display())]}));
        assert!(err(&r).is_none(), "{r}");
        assert_eq!(calls.lock().unwrap().last().unwrap().1["images"][0], at("home/me/job/pic.png"));
        assert!(err(&call(&asker, "get_text", json!({"doc_id": 9}))).is_none());
        assert!(err(&call(&asker, "save_document", json!({"doc_id": 1, "save_as": at("home/me/private/c.pdf")}))).unwrap().contains("can write"));
        assert!(err(&call(&asker, "save_document", json!({"doc_id": 1}))).is_none());

        // A tab that isn't sandboxed: everything, as given.
        let free = Asker { sandbox: None, ..asker.clone() };
        assert!(err(&call(&free, "view_window", json!({}))).is_none());
        assert!(err(&call(&free, "get_text", json!({"doc_id": 2}))).is_none());
        *SOCKET.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&root);
    }
}
