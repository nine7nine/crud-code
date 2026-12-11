//! Personal → work handoffs: a personal tab's `ask_work` tool call becomes a turn in a work tab,
//! and that turn's answer becomes the tool's result, with the user approving each crossing and
//! every step written to an audit log (`~/.local/state/crud-cli/handoffs.jsonl`).
//!
//! Only personal tabs get the tool; a work tab has no way to reach personal. A task runs only in
//! a folder that's the work account's (mapped to it in config.json, or a work tab the user
//! opened), never in a personal folder.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::config::{self, Account, Config, tilde};
use crate::session::{Kind, McpCall, Session};
use crate::ui::{AskKind, HandoffAsk, Pane};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Waiting for the user to let the task go.
    AskOut,
    /// Running in the work tab.
    Running,
    /// Work answered; waiting for the user to let the answer back.
    AskBack,
    Done,
}

struct Handoff {
    id: u64,
    /// The personal tab that asked.
    from: u64,
    call: McpCall,
    /// Where it runs: the work account and folder, and the tab once it's running.
    account: Account,
    folder: PathBuf,
    to: Option<u64>,
    answer: Option<(String, bool)>,
    state: State,
}

pub struct Handoffs {
    list: Vec<Handoff>,
    next: u64,
    /// Tabs to switch to (the user chose "send and show it").
    pub switch_to: Option<u64>,
}

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| config::home().join(".local/state")).join("crud-cli")
}

pub fn audit_path() -> PathBuf {
    state_dir().join("handoffs.jsonl")
}

fn audit(event: &str, h: &Handoff, from: Option<&Session>, extra: Value) {
    let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let mut line = json!({
        "at": at,
        "id": h.id,
        "event": event,
        "to": {"account": h.account.name, "folder": h.folder.to_string_lossy()},
    });
    if let Some(s) = from {
        line["from"] = json!({"account": s.account.name, "folder": s.cwd.to_string_lossy(), "session": s.session_id});
    }
    if let (Value::Object(m), Value::Object(e)) = (&mut line, extra) {
        m.extend(e);
    }
    let path = audit_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

/// The first paragraph of an answer, at most ~400 characters.
fn summary(text: &str) -> String {
    let para = text.trim().split("\n\n").next().unwrap_or("").trim();
    if para.chars().count() <= 400 {
        para.to_string()
    } else {
        let cut: String = para.chars().take(397).collect();
        format!("{cut}…")
    }
}

fn pane_by_id(panes: &mut [Pane], id: u64) -> Option<&mut Pane> {
    panes.iter_mut().find(|p| p.id == id)
}

impl Handoffs {
    pub fn new() -> Handoffs {
        // Ids are unique across runs too (the audit log outlives the window): start at the clock.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(1);
        Handoffs { list: Vec::new(), next: now, switch_to: None }
    }

    /// Where a task should run: an open work tab, or a work folder. `folder` is the model's pick.
    fn target(cfg: &Config, panes: &[Pane], mru: &[u64], folder: Option<&str>) -> Result<(Account, PathBuf), String> {
        let works: Vec<&Account> = cfg.accounts.iter().filter(|a| a.is_work()).collect();
        if works.is_empty() {
            return Err("crud-cli has no work account configured, so there is no work session to hand this to.".into());
        }
        let open_work = |p: &Pane| p.s.account.is_work();
        if let Some(f) = folder {
            let path = config::expand(f);
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            // A folder a work tab already has open, or one mapped to a work account; never a
            // personal one (the work session mustn't see personal files).
            if let Some(p) = panes.iter().find(|p| open_work(p) && p.s.cwd == path) {
                return Ok((p.s.account.clone(), path));
            }
            if !path.is_dir() {
                return Err(format!("{} isn't a folder.", tilde(&path)));
            }
            let mapped = cfg.account_for(&path);
            if cfg.folders.iter().any(|(m, _)| path.starts_with(m)) && mapped.is_work() {
                return Ok((mapped.clone(), path));
            }
            return Err(format!("{} isn't one of the work account's folders (the user can map it in crud-cli's settings → Folders, or open a work tab there).", tilde(&path)));
        }
        // The work tab used most recently, else the first open one, else a mapped work folder.
        let by_mru = mru.iter().rev().filter_map(|id| panes.iter().find(|p| p.id == *id && open_work(p))).next();
        if let Some(p) = by_mru.or_else(|| panes.iter().find(|p| open_work(p))) {
            return Ok((p.s.account.clone(), p.s.cwd.clone()));
        }
        if let Some((f, a)) = cfg.folders.iter().find(|(f, a)| cfg.account(a).is_some_and(|a| a.is_work()) && f.is_dir()) {
            return Ok((cfg.account(a).cloned().unwrap_or_else(|| works[0].clone()), f.clone()));
        }
        Err("No work tab is open and no folder is mapped to the work account. Ask the user to open a work tab (or map a work folder in crud-cli's settings), then try again.".into())
    }

    /// Take in what the tabs produced: new `ask_work` calls, cancelled ones, finished work turns.
    /// Returns tabs to open: (account, folder, handoff id) — main opens them and calls `started`.
    pub fn pump(&mut self, cfg: &Config, panes: &mut [Pane], mru: &[u64]) -> Vec<(Account, PathBuf, u64)> {
        let mut open = Vec::new();
        // New calls from personal tabs.
        for i in 0..panes.len() {
            let calls = std::mem::take(&mut panes[i].s.mcp_calls);
            for call in calls {
                let from = panes[i].id;
                self.next += 1;
                let id = self.next;
                match Self::target(cfg, panes, mru, call.folder.as_deref()) {
                    Err(why) => {
                        panes[i].s.mcp_result(&call, &why, true);
                        panes[i].s.note(Kind::Sys, format!("⇄ handoff refused: {why}"));
                        let h = Handoff { id, from, call, account: Account { name: String::new(), config_dir: None, work: true }, folder: PathBuf::new(), to: None, answer: None, state: State::Done };
                        audit("refused", &h, Some(&panes[i].s), json!({"reason": why, "task": h.call.task}));
                    }
                    Ok((account, folder)) => {
                        let h = Handoff { id, from, call, account, folder, to: None, answer: None, state: State::AskOut };
                        audit("requested", &h, Some(&panes[i].s), json!({"task": h.call.task}));
                        self.list.push(h);
                        if !cfg.handoff.approve_out {
                            open.extend(self.send(id, panes, false));
                        }
                    }
                }
            }
        }
        // Calls the personal engine gave up on (its turn was interrupted).
        for i in 0..panes.len() {
            let gone = std::mem::take(&mut panes[i].s.mcp_cancelled);
            for rpc in gone {
                let pid = panes[i].id;
                if let Some(h) = self.list.iter_mut().find(|h| h.from == pid && h.call.rpc_id == rpc && h.state != State::Done) {
                    h.state = State::Done;
                    let hid = h.id;
                    if panes[i].handoff.as_ref().is_some_and(|a| a.id == hid) {
                        panes[i].handoff = None;
                    }
                    panes[i].s.note(Kind::Sys, "⇄ handoff cancelled (the turn was interrupted); the work tab keeps what it was doing");
                    let h = self.list.iter().find(|h| h.id == hid).unwrap();
                    audit("cancelled", h, Some(&panes[i].s), json!({}));
                }
            }
        }
        // Work turns that finished.
        for i in 0..panes.len() {
            let done = std::mem::take(&mut panes[i].s.tagged_done);
            for (tag, text, err) in done {
                if let Some(h) = self.list.iter_mut().find(|h| h.id == tag && h.state == State::Running) {
                    h.answer = Some((text, err));
                    h.state = State::AskBack;
                    let hid = h.id;
                    let to_s = &panes[i].s;
                    let h = self.list.iter().find(|h| h.id == hid).unwrap();
                    audit("answered", h, None, json!({"from_work_session": to_s.session_id, "chars": h.answer.as_ref().map_or(0, |a| a.0.chars().count()), "error": err}));
                    if !cfg.handoff.approve_back {
                        let choice = if cfg.handoff.return_full { 0 } else { 1 };
                        self.give_back(hid, choice, panes);
                    }
                }
            }
        }
        // Handoffs whose personal tab is gone; work tabs that went away mid-task.
        let live: Vec<u64> = panes.iter().map(|p| p.id).collect();
        for h in self.list.iter_mut().filter(|h| h.state != State::Done) {
            if !live.contains(&h.from) {
                h.state = State::Done;
                audit("abandoned", h, None, json!({"why": "the personal tab was closed"}));
            } else if h.state == State::Running && h.to.is_some_and(|t| !live.contains(&t)) {
                h.answer = Some(("The work tab was closed before it finished.".into(), true));
                h.state = State::AskBack;
            }
        }
        self.list.retain(|h| h.state != State::Done);
        self.show_prompts(cfg, panes);
        open
    }

    /// Put the next waiting question in front of each personal tab that has one.
    fn show_prompts(&mut self, cfg: &Config, panes: &mut [Pane]) {
        for h in &self.list {
            let Some(p) = pane_by_id(panes, h.from) else { continue };
            if p.handoff.is_some() {
                continue;
            }
            match h.state {
                State::AskOut if cfg.handoff.approve_out => {
                    p.handoff = Some(HandoffAsk {
                        id: h.id,
                        kind: AskKind::Out,
                        question: format!("▌ Send this task to work?  → {} · {}", h.account.name, tilde(&h.folder)),
                        body: h.call.task.clone(),
                        options: vec!["Send it to work".into(), "Send it, and show me the work tab".into(), "Don't send it".into()],
                        sel: 0,
                    });
                    p.s.attention = true;
                }
                State::AskBack if cfg.handoff.approve_back || h.answer.as_ref().is_some_and(|a| a.1) => {
                    let (text, err) = h.answer.clone().unwrap_or_default();
                    p.handoff = Some(HandoffAsk {
                        id: h.id,
                        kind: AskKind::Back,
                        question: if err { "▌ The work turn didn't finish cleanly. Tell Claude?".into() } else { format!("▌ Return work's answer to this conversation?  ({} chars)", text.chars().count()) },
                        body: if text.trim().is_empty() { "(no answer)".into() } else { text },
                        options: vec!["Return the full answer".into(), "Return only its first paragraph".into(), "Don't return it".into()],
                        sel: if cfg.handoff.return_full { 0 } else { 1 },
                    });
                    p.s.attention = true;
                }
                _ => {}
            }
        }
    }

    /// The user answered a handoff prompt in a tab.
    pub fn answer(&mut self, cfg: &Config, panes: &mut [Pane], id: u64, choice: usize) -> Vec<(Account, PathBuf, u64)> {
        let mut open = Vec::new();
        let Some(h) = self.list.iter().find(|h| h.id == id) else { return open };
        let (from, state) = (h.from, h.state);
        if let Some(p) = pane_by_id(panes, from) {
            p.handoff = None;
        }
        match state {
            State::AskOut if choice < 2 => open.extend(self.send(id, panes, choice == 1)),
            State::AskOut => {
                if let Some(p) = pane_by_id(panes, from) {
                    let call = self.list.iter().find(|h| h.id == id).unwrap().call.clone();
                    p.s.mcp_result(&call, "The user declined to send this task to the work session.", true);
                    p.s.note(Kind::Sys, "⇄ not sent to work");
                    audit("declined", self.list.iter().find(|h| h.id == id).unwrap(), Some(&p.s), json!({}));
                }
                if let Some(h) = self.list.iter_mut().find(|h| h.id == id) {
                    h.state = State::Done;
                }
            }
            State::AskBack => self.give_back(id, choice, panes),
            _ => {}
        }
        self.list.retain(|h| h.state != State::Done);
        self.show_prompts(cfg, panes);
        open
    }

    /// Send a task to work: into an open work tab in its folder, else a new one (main opens it
    /// and calls `started`).
    fn send(&mut self, id: u64, panes: &mut [Pane], show: bool) -> Option<(Account, PathBuf, u64)> {
        let h = self.list.iter().find(|h| h.id == id)?;
        let (account, folder) = (h.account.clone(), h.folder.clone());
        match panes.iter().position(|p| p.s.account.is_work() && p.s.account.name == account.name && p.s.cwd == folder) {
            Some(i) => {
                self.started(id, panes, panes[i].id);
                if show {
                    self.switch_to = Some(panes[i].id);
                }
                None
            }
            None => {
                if show {
                    self.switch_to = Some(u64::MAX);
                }
                Some((account, folder, id))
            }
        }
    }

    /// The work tab for handoff `id` exists (tab `to`): give it the task.
    pub fn started(&mut self, id: u64, panes: &mut [Pane], to: u64) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.to = Some(to);
        h.state = State::Running;
        let (from, task) = (h.from, h.call.task.clone());
        let from_where = pane_by_id(panes, from).map(|p| tilde(&p.s.cwd)).unwrap_or_default();
        let to_where = pane_by_id(panes, to).map(|p| format!("{} · {}", p.s.account.name, p.s.title())).unwrap_or_default();
        if let Some(w) = pane_by_id(panes, to) {
            w.s.note(Kind::Sys, format!("⇄ task from your personal tab ({from_where}); its answer goes back there after you approve it"));
            w.s.submit_tagged(&format!("[Handed over from my personal Claude Code session via crud-cli. Reply with the complete answer; it is returned to that session.]\n\n{task}"), Vec::new(), id);
        }
        let h = self.list.iter().find(|h| h.id == id).unwrap();
        if let Some(p) = pane_by_id(panes, from) {
            p.s.note(Kind::Sys, format!("⇄ sent to work ({to_where}); waiting for its answer"));
            audit("sent", h, Some(&p.s), json!({}));
        }
    }

    /// Return work's answer (0 full, 1 first paragraph, 2 nothing) to the personal tab.
    fn give_back(&mut self, id: u64, choice: usize, panes: &mut [Pane]) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.state = State::Done;
        let (text, err) = h.answer.clone().unwrap_or_default();
        let (out, is_err, what) = match choice {
            0 => (text.clone(), err, "the full answer"),
            1 => (summary(&text), err, "its first paragraph"),
            _ => ("The user chose not to share the work session's answer.".to_string(), true, "nothing"),
        };
        let h = self.list.iter().find(|h| h.id == id).unwrap();
        if let Some(p) = pane_by_id(panes, h.from) {
            p.s.mcp_result(&h.call, &out, is_err);
            p.s.note(Kind::Sys, format!("⇄ returned {what} from work ({} chars)", if choice == 2 { 0 } else { out.chars().count() }));
            audit("returned", h, Some(&p.s), json!({"returned": what, "text": if choice == 2 { String::new() } else { out.clone() }}));
        }
    }
}

/// True if handoffs are possible at all: on, and a work account to hand to.
pub fn available(cfg: &Config) -> bool {
    cfg.handoff.enabled && cfg.accounts.iter().any(|a| a.is_work())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_takes_the_first_paragraph() {
        assert_eq!(summary("one\ntwo\n\nthree"), "one\ntwo");
        let long = "x".repeat(500);
        assert_eq!(summary(&long).chars().count(), 398);
    }
}
