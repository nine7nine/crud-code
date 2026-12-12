//! Sessions on your other devices (Remote Control) and in the cloud, found by asking Claude Code.
//!
//! Claude Code lists them only from inside a session that has Remote Control on, through its
//! ListAgents tool ("Remote Control sessions on other machines and cloud sessions, each row
//! labeled by kind"), and it doesn't say which device each one is on. So a lookup starts a small
//! engine on the account:
//! - unsaved (`--no-session-persistence`), with ListAgents its only tool and a one-line system
//!   prompt, on Haiku;
//! - it turns Remote Control on, asks for the list once, reads the tool's structured result, turns
//!   Remote Control off and exits.
//!
//! It signs in as the account's tabs do (the subscription; API keys are removed from its
//! environment), and a work account's lookup runs in the work sandbox like a work tab.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::Config;
use crate::engine::{Engine, Ev, SpawnOpts};

/// A Remote Control session on another device, or a cloud session.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    /// Which of Crud-Code's accounts found it.
    pub account: usize,
    pub name: String,
    /// The short id other sessions use to message it.
    pub reference: String,
    /// "idle", "busy", "offline", …
    pub status: String,
    /// In the cloud (Claude Code on the web), not on a device.
    pub cloud: bool,
}

impl Remote {
    /// Its device isn't connected: nothing can reach it until it is.
    pub fn offline(&self) -> bool {
        matches!(self.status.as_str(), "offline" | "disconnected")
    }
}

/// Where another device's session (or a cloud one) can be opened and carried on: Crud-Code can't
/// connect to one itself, and the listing gives no link to each.
pub const WEB: &str = "https://claude.ai/code";

/// How long Remote Control gets to connect.
const CONNECT: Duration = Duration::from_secs(30);

const PROMPT: &str = "You list Claude Code sessions. Call the ListAgents tool once, then reply with just: done";

/// The sessions on other devices and in the cloud, in a ListAgents result (`tool_use_result`).
/// This computer's own sessions are listed there as other kinds, and left out.
pub fn remote_rows(v: &Value) -> Vec<Row> {
    let s = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    v.get("sections")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|sec| sec.get("kind").and_then(Value::as_str) == Some("sessions"))
        .flat_map(|sec| sec.get("rows").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter_map(|r| {
            // Remote Control sessions are on other devices (this computer's are "interactive",
            // and come from `claude agents`); a cloud session's kind says so.
            let ty = s(&r, "type").to_lowercase();
            let cloud = ty.contains("cloud");
            (ty == "remote_control" || cloud).then(|| Row { name: s(&r, "name"), reference: s(&r, "ref"), status: s(&r, "status"), cloud })
        })
        .filter(|r| !r.name.is_empty() || !r.reference.is_empty())
        .collect()
}

/// A row of ListAgents' listing that's on another device or in the cloud.
#[derive(Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub reference: String,
    pub status: String,
    pub cloud: bool,
}

/// Look up account `i`'s sessions on other devices and in the cloud. `dir`: an empty folder for
/// the engine to run in. Blocks (up to a couple of minutes): run it on a thread.
pub fn lookup(cfg: &Config, bin: &str, i: usize, dir: &Path) -> Result<Vec<Remote>, String> {
    let a = cfg.accounts.get(i).ok_or("no such account")?;
    let mut opts = SpawnOpts {
        bin: bin.to_string(),
        config_dir: a.config_dir.clone(),
        cwd: dir.to_path_buf(),
        model: Some("haiku".into()),
        extra: ["--no-session-persistence", "--tools", "ListAgents", "--allowedTools", "ListAgents", "--system-prompt", PROMPT].map(String::from).to_vec(),
        ..SpawnOpts::default()
    };
    if let Some(p) = crate::sandbox::policy(cfg, a, dir, &[]) {
        if !crate::sandbox::available() {
            return Err("its tabs run sandboxed, and bubblewrap (bwrap) isn't installed".into());
        }
        opts.sandbox = Some(crate::sandbox::bwrap_args(&p, &crate::config::home(), crate::sandbox::uid()));
    }
    let mut e = Engine::spawn(&opts, std::sync::Arc::new(|| {})).map_err(|err| format!("couldn't start {bin} ({err})"))?;
    let mut rows: Option<Vec<Row>> = None;
    let mut asked = false;
    let started = Instant::now();
    // When Remote Control was asked to come on: it must connect within CONNECT.
    let mut rc_at: Option<Instant> = None;
    e.send(&crate::protocol::initialize("init"));
    loop {
        if started.elapsed() > Duration::from_secs(90) {
            return Err("Claude Code didn't answer in time".into());
        }
        if !asked && rc_at.is_some_and(|t| t.elapsed() > CONNECT) {
            return Err("Remote Control didn't connect in time".into());
        }
        let evs = e.drain();
        if evs.is_empty() {
            std::thread::sleep(Duration::from_millis(40));
            continue;
        }
        for ev in evs {
            let v = match ev {
                Ev::Line(v) => v,
                Ev::Junk(_) => continue,
                Ev::Closed => {
                    return match rows {
                        Some(r) => Ok(to_remote(i, r)),
                        None => Err(e.stderr_tail().last().cloned().unwrap_or_else(|| "Claude Code stopped before it answered".into())),
                    };
                }
            };
            let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
            match ty {
                "control_response" => {
                    let r = &v["response"];
                    let id = r.get("request_id").and_then(Value::as_str).unwrap_or("");
                    let err = (r.get("subtype").and_then(Value::as_str) == Some("error")).then(|| r.get("error").and_then(Value::as_str).unwrap_or("failed").to_string());
                    match id {
                        "init" => {
                            if let Some(err) = err {
                                return Err(err);
                            }
                            if r["response"].get("remote_control_available").and_then(Value::as_bool) == Some(false) {
                                return Err("Remote Control isn't available on this account (on a Team or Enterprise plan, an Owner has to allow it)".into());
                            }
                            e.send(&crate::protocol::control("rc-on", json!({"subtype": "remote_control", "enabled": true})));
                            rc_at = Some(Instant::now());
                        }
                        "rc-on" => {
                            if let Some(err) = err {
                                return Err(format!("Remote Control couldn't be turned on: {err}"));
                            }
                        }
                        // Off again: done.
                        "rc-off" => return Ok(to_remote(i, rows.take().unwrap_or_default())),
                        _ => {}
                    }
                }
                "system" if v.get("subtype").and_then(Value::as_str) == Some("bridge_state") => match v.get("state").and_then(Value::as_str).unwrap_or("") {
                    "connected" if !asked => {
                        asked = true;
                        e.send(&crate::protocol::user_message("List the sessions.", &[], &crate::protocol::new_uuid()));
                    }
                    // It won't connect: say why, if Claude Code did.
                    st @ ("failed" | "disabled" | "error") if !asked => {
                        let why = ["error", "detail", "message", "reason"].iter().find_map(|k| v.get(*k).and_then(Value::as_str)).filter(|w| !w.is_empty());
                        return Err(match why {
                            Some(w) => format!("Remote Control couldn't connect: {w}"),
                            None => format!("Remote Control couldn't connect ({st})"),
                        });
                    }
                    _ => {}
                },
                // Only ListAgents may run.
                "control_request" => {
                    let id = v.get("request_id").and_then(Value::as_str).unwrap_or("").to_string();
                    let req = &v["request"];
                    if req.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
                        let ok = req.get("tool_name").and_then(Value::as_str) == Some("ListAgents");
                        let answer = if ok { json!({"behavior": "allow", "updatedInput": req.get("input").cloned().unwrap_or(json!({}))}) } else { json!({"behavior": "deny", "message": "Only ListAgents is allowed here."}) };
                        e.send(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": answer}}));
                    } else {
                        e.send(&json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": "not supported"}}));
                    }
                }
                "user" => {
                    // A long listing comes in pages: each adds its rows.
                    if let Some(t) = v.get("tool_use_result").filter(|t| t.get("sections").is_some()) {
                        rows.get_or_insert_with(Vec::new).extend(remote_rows(t));
                    }
                }
                "result" => {
                    if rows.is_none() {
                        return Err("Claude Code didn't list the sessions".into());
                    }
                    e.send(&crate::protocol::control("rc-off", json!({"subtype": "remote_control", "enabled": false})));
                }
                _ => {}
            }
        }
    }
}

fn to_remote(account: usize, rows: Vec<Row>) -> Vec<Remote> {
    let mut out: Vec<Remote> = Vec::new();
    for r in rows {
        if !out.iter().any(|o| o.reference == r.reference && o.name == r.name) {
            out.push(Remote { account, name: r.name, reference: r.reference, status: r.status, cloud: r.cloud });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_control_sessions_are_other_devices_and_cloud_ones_the_cloud() {
        // As ListAgents reported it (Claude Code 2.1.345), and a cloud session.
        let v = json!({"listing": "…", "sections": [{"kind": "sessions", "total": 4, "rows": [
            {"name": "crud-cli multi-account Claude frontend", "ref": "e42dff", "type": "interactive", "status": "busy"},
            {"name": "CEF build for Teams-SDL-CEF", "ref": "5be30b", "type": "remote_control", "status": "idle"},
            {"name": "Per-instrument effects architecture", "ref": "9079a1", "type": "remote_control", "status": "offline"},
            {"name": "Fix the flaky upload test", "ref": "c10ud1", "type": "cloud", "status": "busy"}]}], "notes": []});
        let row = |n: &str, r: &str, st: &str, cloud| Row { name: n.into(), reference: r.into(), status: st.into(), cloud };
        assert_eq!(
            remote_rows(&v),
            vec![
                row("CEF build for Teams-SDL-CEF", "5be30b", "idle", false),
                row("Per-instrument effects architecture", "9079a1", "offline", false),
                row("Fix the flaky upload test", "c10ud1", "busy", true)
            ]
        );
        assert!(remote_rows(&json!({"listing": "No peers"})).is_empty());
        assert!(remote_rows(&json!({"sections": [{"kind": "teams", "rows": [{"name": "x", "ref": "y", "type": "remote_control"}]}]})).is_empty());
    }
}
