//! Scratch chats: quick questions that aren't kept, on any account. Each one works in a fresh
//! folder of its own (`~/.local/share/crud-code/scratch/<account>/<id>`), so two open at once never
//! share files, it can't touch a project unless you point it at one, and a sandboxed work chat
//! never sees personal scratch files. It stays out of the recents.
//!
//! Closing it deletes it: its sessions (transcript, file checkpoints, the engine's per-session
//! leftovers), the engine's project folder for that folder, and the folder itself. `/keep` keeps
//! it instead, under a name, and the launcher offers it again.
//!
//! Every scratch chat is written down (`scratch.json` in the state folder) before its folder is
//! made, with its sessions added as the engine names them. One not kept whose Crud-Code has gone
//! (a crash, a kill) is deleted at the next start. Only folders made here and files named by
//! those session ids are ever removed.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config;

/// The scratch folders' parent.
pub fn dir() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| config::home().join(".local/share"));
    data.join("crud-code/scratch")
}

/// Is `path` a scratch folder (or in one)? Those only ever hold scratch chats, never recents.
pub fn is_scratch(path: &Path) -> bool {
    path.starts_with(dir())
}

/// An account's scratch chats' parent folder.
fn dir_for(account: &config::Account) -> PathBuf {
    let name: String = account.name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    dir().join(if name.is_empty() { "_".into() } else { name })
}

/// Is `p` exactly a chat's folder (`<scratch>/<account>/<id>`), the only kind ever deleted whole?
fn is_chat_folder(p: &Path) -> bool {
    p.parent().and_then(Path::parent) == Some(dir().as_path()) && p.file_name().is_some_and(|n| n.len() == 8 && n.to_string_lossy().chars().all(|c| c.is_ascii_hexdigit()))
}

fn list_path() -> PathBuf {
    config::state_dir().join("scratch.json")
}

/// A session id as the engine makes them: a UUID. Nothing else is ever turned into a path.
fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A scratch chat, as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
    pub folder: PathBuf,
    pub account: String,
    account_dir: PathBuf,
    sessions: Vec<String>,
    /// The Crud-Code it's open in (0: none).
    pid: u32,
    pub kept: bool,
    pub name: String,
    /// When it was kept, ms since the epoch.
    pub at: i64,
}

fn read_list() -> Vec<Chat> {
    let Ok(t) = std::fs::read_to_string(list_path()) else { return Vec::new() };
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&t) else { return Vec::new() };
    let s = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).map(String::from);
    a.iter()
        .filter_map(|e| {
            Some(Chat {
                folder: PathBuf::from(s(e, "folder")?),
                account: s(e, "account")?,
                account_dir: PathBuf::from(s(e, "account_dir")?),
                sessions: e.get("sessions").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).filter(|x| is_uuid(x)).map(String::from).collect()).unwrap_or_default(),
                pid: e.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32,
                kept: e.get("kept").and_then(Value::as_bool).unwrap_or(false),
                name: s(e, "name").unwrap_or_default(),
                at: e.get("at").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .filter(|c| is_chat_folder(&c.folder))
        .collect()
}

fn write_list(v: &[Chat]) {
    let path = list_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let a: Vec<Value> = v
        .iter()
        .map(|c| json!({"folder": c.folder.to_string_lossy(), "account": c.account, "account_dir": c.account_dir.to_string_lossy(), "sessions": c.sessions, "pid": c.pid, "kept": c.kept, "name": c.name, "at": c.at}))
        .collect();
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_string_pretty(&a).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn update(f: impl FnOnce(&mut Vec<Chat>)) {
    let _g = LOCK.lock();
    let mut v = read_list();
    f(&mut v);
    write_list(&v);
}

/// A new scratch chat on `account`: listed first, then its folder made. Its folder.
pub fn open(account: &config::Account) -> std::io::Result<PathBuf> {
    let parent = dir_for(account);
    std::fs::create_dir_all(&parent)?;
    for _ in 0..8 {
        let id: String = crate::protocol::new_uuid().chars().filter(|c| *c != '-').take(8).collect();
        let folder = parent.join(id);
        if folder.exists() {
            continue;
        }
        let chat = Chat { folder: folder.clone(), account: account.name.clone(), account_dir: account.dir(), sessions: Vec::new(), pid: std::process::id(), kept: false, name: String::new(), at: 0 };
        update(|v| v.push(chat));
        std::fs::create_dir(&folder)?;
        return Ok(folder);
    }
    Err(std::io::Error::other("couldn't pick a fresh folder"))
}

/// `folder`'s chat is this Crud-Code's now (a host took the tab over): it's deleted when it's
/// closed here, and not while this one runs.
pub fn adopt(folder: &Path) {
    update(|v| {
        if let Some(c) = v.iter_mut().find(|c| c.folder == folder) {
            c.pid = std::process::id();
        }
    });
}

/// The engine named a session in `folder`'s chat.
pub fn add_session(folder: &Path, session: &str) {
    if !is_uuid(session) {
        return;
    }
    update(|v| {
        if let Some(c) = v.iter_mut().find(|c| c.folder == folder)
            && !c.sessions.iter().any(|s| s == session)
        {
            c.sessions.push(session.to_string());
        }
    });
}

/// `/keep`: `folder`'s chat stays, as `name`.
pub fn keep(folder: &Path, name: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    update(|v| {
        if let Some(c) = v.iter_mut().find(|c| c.folder == folder) {
            c.kept = true;
            c.name = name.to_string();
            c.at = now;
        }
    });
}

/// A short name for a kept chat that wasn't given one: `scratch-N`, one past the highest in
/// use (N from 1).
pub fn next_name() -> String {
    format!("scratch-{}", next_number(read_list().iter().filter(|c| c.kept).map(|c| c.name.as_str())))
}

fn next_number<'a>(names: impl Iterator<Item = &'a str>) -> u32 {
    names.filter_map(|n| n.strip_prefix("scratch-")?.parse::<u32>().ok()).max().unwrap_or(0) + 1
}

/// The kept chats whose folders are still there, newest first.
pub fn kept() -> Vec<Chat> {
    let _g = LOCK.lock();
    let mut v: Vec<Chat> = read_list().into_iter().filter(|c| c.kept && c.folder.is_dir()).collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.at));
    v
}

/// The kept chat in `folder`, if it is one.
pub fn kept_in(folder: &Path) -> Option<Chat> {
    kept().into_iter().find(|c| c.folder == folder)
}

/// A chat's tab closed (its engine must have stopped): unless it was kept, delete it all.
pub fn discard(folder: &Path) {
    let chat = {
        let _g = LOCK.lock();
        read_list().into_iter().find(|c| c.folder == folder)
    };
    match chat {
        Some(c) if !c.kept => remove_chat(&c),
        // Never listed (or kept): nothing here may be deleted.
        _ => {}
    }
}

fn remove_chat(c: &Chat) {
    for s in &c.sessions {
        remove_session(&c.account_dir, s);
    }
    if is_chat_folder(&c.folder) {
        // The engine's own folders for this one folder: nobody else's (its name is fresh).
        let slug = config::project_slug(&c.folder);
        let _ = std::fs::remove_dir_all(c.account_dir.join("projects").join(&slug));
        #[cfg(unix)]
        {
            let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("claude-{}", rustix::process::getuid().as_raw())).join(&slug));
        }
        let _ = std::fs::remove_dir_all(&c.folder);
    }
    update(|v| v.retain(|x| x.folder != c.folder));
}

/// At startup: delete the chats not kept whose Crud-Code has gone (it stopped without cleaning
/// up). Another window's open scratch chats are left alone.
pub fn sweep() {
    let left = {
        let _g = LOCK.lock();
        read_list()
    };
    for c in left.iter().filter(|c| !c.kept && !alive(c.pid)) {
        remove_chat(c);
    }
}

/// Is that process still running (and not us: a fresh start owns nothing yet)?
pub(crate) fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0 only asks whether it exists ("not permitted" means it does, as someone else).
        let p = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw);
        pid != std::process::id() && p.is_some_and(|p| matches!(rustix::process::test_kill_process(p), Ok(()) | Err(rustix::io::Errno::PERM)))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Everything the engine keeps under a session's id: the transcript (in whichever project folder)
/// and its folder of tool results, file checkpoints, its environment, its todo lists.
fn remove_session(account_dir: &Path, session: &str) {
    if !is_uuid(session) {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(account_dir.join("projects")) {
        for p in rd.flatten() {
            let _ = std::fs::remove_file(p.path().join(format!("{session}.jsonl")));
            let _ = std::fs::remove_dir_all(p.path().join(session));
        }
    }
    for sub in ["file-history", "session-env", "tasks"] {
        let _ = std::fs::remove_dir_all(account_dir.join(sub).join(session));
    }
    if let Ok(rd) = std::fs::read_dir(account_dir.join("todos")) {
        for p in rd.flatten() {
            if p.file_name().to_string_lossy().starts_with(&format!("{session}-")) {
                let _ = std::fs::remove_file(p.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unnamed_kept_chats_count_up_from_the_highest() {
        assert_eq!(next_number([].into_iter()), 1);
        assert_eq!(next_number(["lero-scan", "scratch-2", "scratch-x", "scratch-7"].into_iter()), 8);
    }

    #[test]
    fn alive_is_another_running_process() {
        assert!(!alive(0));
        assert!(!alive(std::process::id()), "we don't count");
        // Someone else's (init): not ours to signal, but running.
        assert!(alive(1));
        let mut c = std::process::Command::new("true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        assert!(!alive(pid), "reaped");
        assert!(!alive(u32::MAX));
    }

    #[test]
    fn removing_a_session_takes_only_its_files() {
        let root = std::env::temp_dir().join(format!("crud-scratch-{}", std::process::id()));
        let acct = root.join("acct");
        let sid = "0123abcd-0000-4000-8000-00000000beef";
        let other = "99999999-0000-4000-8000-000000000000";
        for p in [
            format!("projects/-p/{sid}.jsonl"),
            format!("projects/-p/{other}.jsonl"),
            format!("projects/-p/{sid}/tool-results/a.txt"),
            format!("file-history/{sid}/x"),
            format!("session-env/{sid}/y"),
            format!("todos/{sid}-agent-{sid}.json"),
            format!("todos/{other}-agent.json"),
        ] {
            let f = acct.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "x").unwrap();
        }
        remove_session(&acct, sid);
        assert!(!acct.join(format!("projects/-p/{sid}.jsonl")).exists());
        assert!(!acct.join(format!("projects/-p/{sid}")).exists());
        assert!(!acct.join(format!("file-history/{sid}")).exists());
        assert!(!acct.join(format!("todos/{sid}-agent-{sid}.json")).exists());
        assert!(acct.join(format!("projects/-p/{other}.jsonl")).exists(), "another session's transcript stays");
        assert!(acct.join(format!("todos/{other}-agent.json")).exists());
        // Never a path from something that isn't a session id.
        assert!(!is_uuid("../../etc") && !is_uuid("") && is_uuid(sid));
        remove_session(&acct, "../projects");
        assert!(acct.join("projects").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_chats_own_folder_is_ever_deleted_whole() {
        let d = dir();
        assert!(is_chat_folder(&d.join("personal/0a1b2c3d")));
        assert!(!is_chat_folder(&d.join("personal")));
        assert!(!is_chat_folder(&d.join("personal/0a1b2c3d/sub")));
        assert!(!is_chat_folder(&d.join("personal/notes")));
        assert!(!is_chat_folder(Path::new("/home/x/0a1b2c3d")));
    }
}
