//! Reopening the tabs: with the title bar's switch on, the tabs open are kept as they change
//! (each one's account, folder and conversation), and Crud-Code started from the desktop opens
//! them again. The switch and the tabs are kept together in the state folder's tabs.json.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A tab to open again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The account's name.
    pub account: String,
    pub cwd: PathBuf,
    /// Its conversation's id (empty: none yet; it opens new).
    pub session: String,
    /// Remote Control: on, turned off in the tab, or neither (session::Remote::kept).
    pub remote: Option<bool>,
}

/// The switch, and the tabs as they were last (none with the switch off).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub on: bool,
    pub tabs: Vec<Saved>,
    /// The tab in front.
    pub current: usize,
}

fn file() -> PathBuf {
    crate::config::state_dir().join("tabs.json")
}

/// As kept (off, and none, if never).
pub fn load() -> State {
    read(&file())
}

/// Keep `s` for next time.
pub fn save(s: &State) {
    write(&file(), s);
}

fn read(path: &Path) -> State {
    let Some(v) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return State::default() };
    let tab = |t: &Value| {
        Some(Saved {
            account: t.get("account")?.as_str()?.to_string(),
            cwd: PathBuf::from(t.get("cwd")?.as_str()?),
            session: t.get("session").and_then(Value::as_str).unwrap_or("").to_string(),
            remote: t.get("remote").and_then(Value::as_bool),
        })
    };
    State {
        on: v.get("on").and_then(Value::as_bool).unwrap_or(false),
        tabs: v.get("tabs").and_then(Value::as_array).map(|a| a.iter().filter_map(tab).collect()).unwrap_or_default(),
        current: v.get("current").and_then(Value::as_u64).unwrap_or(0) as usize,
    }
}

/// Written aside, then moved over (never half a file). With the switch off, no tabs are kept.
fn write(path: &Path, s: &State) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tabs: Vec<Value> = if s.on {
        s.tabs
            .iter()
            .map(|t| {
                let mut v = json!({"account": t.account, "cwd": t.cwd.to_string_lossy(), "session": t.session});
                if let Some(r) = t.remote {
                    v["remote"] = json!(r);
                }
                v
            })
            .collect()
    } else {
        Vec::new()
    };
    let v = json!({"on": s.on, "tabs": tabs, "current": if s.on { s.current } else { 0 }});
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tabs_kept_come_back_as_they_were_and_none_with_the_switch_off() {
        let dir = std::env::temp_dir().join(format!("crud-reopen-{}", std::process::id()));
        let path = dir.join("tabs.json");
        assert_eq!(read(&path), State::default(), "never kept: off, none");
        let tabs = vec![
            Saved { account: "personal".into(), cwd: "/home/u/proj".into(), session: "0b0b0b0b-1111-4222-8333-444455556666".into(), remote: Some(true) },
            Saved { account: "work".into(), cwd: "/home/u/work repo".into(), session: String::new(), remote: None },
            Saved { account: "work".into(), cwd: "/home/u/other".into(), session: String::new(), remote: Some(false) },
        ];
        let on = State { on: true, tabs, current: 1 };
        write(&path, &on);
        assert_eq!(read(&path), on);
        write(&path, &State { on: false, ..on.clone() });
        assert_eq!(read(&path), State::default(), "off: the tabs aren't kept");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(read(&path), State::default(), "a broken file: off");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
