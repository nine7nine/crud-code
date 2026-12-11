//! Scratch tabs: quick questions that aren't kept, on any account. A scratch tab runs in its
//! account's own scratch folder (`~/.local/share/crud-code/scratch/<account>`: it can't touch a
//! project unless you point it at one, and a sandboxed work tab never sees personal scratch files),
//! stays out of the recents, and when it closes its sessions are deleted: the transcript, its file
//! checkpoints and the engine's per-session leftovers. `/keep` keeps it like any other session.
//!
//! Each scratch session is written down (`scratch.json` in the state folder) as soon as the engine
//! names it, and crossed off when it's kept or deleted; whatever is still listed at the next start
//! (a crash, a kill) is deleted then. Only files named by those ids are ever removed, and only in
//! that account's own folder.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config;

/// The scratch folders' parent.
pub fn dir() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| config::home().join(".local/share"));
    data.join("crud-code/scratch")
}

/// Where an account's scratch tabs work (one folder each: accounts don't share scratch files).
pub fn dir_for(account: &config::Account) -> PathBuf {
    let name: String = account.name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    dir().join(if name.is_empty() { "_".into() } else { name })
}

fn list_path() -> PathBuf {
    config::state_dir().join("scratch.json")
}

/// A session id as the engine makes them: a UUID. Nothing else is ever turned into a path.
fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One listed session: its account folder, its id, and the Crud-Code process it belongs to.
type Entry = (PathBuf, String, u32);

fn read_list() -> Vec<Entry> {
    let Ok(t) = std::fs::read_to_string(list_path()) else { return Vec::new() };
    let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&t) else { return Vec::new() };
    a.iter().filter_map(|e| Some((PathBuf::from(e.get("dir")?.as_str()?), e.get("session")?.as_str()?.to_string(), e.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32))).filter(|(_, s, _)| is_uuid(s)).collect()
}

fn write_list(v: &[Entry]) {
    let path = list_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let a: Vec<Value> = v.iter().map(|(d, s, pid)| json!({"dir": d.to_string_lossy(), "session": s, "pid": pid})).collect();
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_string_pretty(&a).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Note a scratch session (in the account folder `account_dir`) to delete later.
pub fn remember(account_dir: &Path, session: &str) {
    if !is_uuid(session) {
        return;
    }
    let _g = LOCK.lock();
    let mut v = read_list();
    if !v.iter().any(|(_, s, _)| s == session) {
        v.push((account_dir.to_path_buf(), session.to_string(), std::process::id()));
        write_list(&v);
    }
}

/// `/keep`: these sessions stay.
pub fn keep(sessions: &[String]) {
    let _g = LOCK.lock();
    let mut v = read_list();
    v.retain(|(_, s, _)| !sessions.contains(s));
    write_list(&v);
}

/// Delete a scratch session's files (its engine must have stopped) and cross it off.
pub fn forget(account_dir: &Path, session: &str) {
    if !is_uuid(session) {
        return;
    }
    remove_files(account_dir, session);
    let _g = LOCK.lock();
    let mut v = read_list();
    v.retain(|(_, s, _)| s != session);
    write_list(&v);
}

/// At startup: delete the scratch sessions still listed whose Crud-Code has gone (it stopped
/// without cleaning up). Another window's open scratch tabs are left alone.
pub fn sweep() {
    let left = {
        let _g = LOCK.lock();
        read_list()
    };
    for (d, s, pid) in left {
        if !alive(pid) {
            forget(&d, &s);
        }
    }
}

/// Is that process still running (and not us: a fresh start owns nothing yet)?
fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        pid != 0 && pid != std::process::id() && (unsafe { libc::kill(pid as i32, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Everything the engine keeps under a session's id: the transcript (in whichever project folder)
/// and its folder of tool results, file checkpoints, its environment, its todo lists.
fn remove_files(account_dir: &Path, session: &str) {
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
    fn forgetting_removes_only_that_sessions_files() {
        let root = std::env::temp_dir().join(format!("crud-scratch-{}", std::process::id()));
        let acct = root.join("acct");
        let sid = "0123abcd-0000-4000-8000-00000000beef";
        let other = "99999999-0000-4000-8000-000000000000";
        for p in [format!("projects/-scratch/{sid}.jsonl"), format!("projects/-scratch/{other}.jsonl"), format!("projects/-scratch/{sid}/tool-results/a.txt"), format!("file-history/{sid}/x"), format!("session-env/{sid}/y"), format!("todos/{sid}-agent-{sid}.json"), format!("todos/{other}-agent.json")] {
            let f = acct.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "x").unwrap();
        }
        remove_files(&acct, sid);
        assert!(!acct.join(format!("projects/-scratch/{sid}.jsonl")).exists());
        assert!(!acct.join(format!("projects/-scratch/{sid}")).exists());
        assert!(!acct.join(format!("file-history/{sid}")).exists());
        assert!(!acct.join(format!("todos/{sid}-agent-{sid}.json")).exists());
        assert!(acct.join(format!("projects/-scratch/{other}.jsonl")).exists(), "another session's transcript stays");
        assert!(acct.join(format!("todos/{other}-agent.json")).exists());
        // Never a path from something that isn't a session id.
        assert!(!is_uuid("../../etc") && !is_uuid("") && is_uuid(sid));
        forget(&acct, "../projects");
        assert!(acct.join("projects").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
