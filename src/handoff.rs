//! Personal → work handoffs. A task gets from a personal tab to a work tab two ways:
//!
//! - **`/work <task>`**, typed in a personal tab: it goes to the work tab (with several, the user
//!   picks which), and work's answer is shown in the personal tab, with a choice to give it to
//!   Claude there with the next message.
//! - **The `ask_work` tool** Claude has in personal tabs: the user approves the task (and picks
//!   the work tab) before it goes, and work's answer before it becomes the tool's result.
//!
//! Every step is written to an audit log (`~/.local/state/crud-code/handoffs.jsonl`). Only personal
//! tabs can send; a work tab has no way to reach personal. A task runs only in a work tab the user
//! opened or a folder mapped to a work account, never in a personal folder.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::config::{self, Account, Config, tilde};
use crate::session::{Kind, McpCall, Session};
use crate::ui::{AskKind, HandoffAsk, Pane};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Waiting for the user to let the task go (and pick where).
    AskOut,
    /// Running in the work tab.
    Running,
    /// Work answered; waiting for the user to let the answer back.
    AskBack,
    Done,
}

/// Where a task can go.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// An open work tab (its account and folder, to reopen it if it's closed meanwhile).
    Tab(u64, Account, PathBuf),
    /// A new work tab in a folder mapped to a work account.
    Folder(Account, PathBuf),
}

struct Handoff {
    id: u64,
    /// The personal tab that asked.
    from: u64,
    task: String,
    /// The `ask_work` call it answers; None: the user's own `/work`.
    call: Option<McpCall>,
    /// Where it could go (the outbound prompt's options), the default first-lit one.
    targets: Vec<Target>,
    pick: usize,
    /// Where it went: the work account and folder, and the tab.
    account: Account,
    folder: PathBuf,
    to: Option<u64>,
    answer: Option<(String, bool)>,
    state: State,
}

pub struct Handoffs {
    list: Vec<Handoff>,
    next: u64,
    /// A tab to switch to (the user chose "send and show it"; u64::MAX: the tab being opened).
    pub switch_to: Option<u64>,
}

fn state_dir() -> PathBuf {
    config::state_dir()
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
        "by": if h.call.is_some() { "claude" } else { "you" },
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

/// How a target reads in the picker: which account, folder and tab, and what that tab is about.
fn label(t: &Target, panes: &[Pane]) -> String {
    match t {
        Target::Tab(id, a, f) => match panes.iter().position(|p| p.id == *id) {
            Some(i) => {
                let p = &panes[i];
                let about = p.s.blocks.iter().find(|b| b.kind == Kind::User).map(|b| {
                    let line = b.text.lines().next().unwrap_or("").trim();
                    let short: String = line.chars().take(40).collect();
                    format!(" — “{short}{}”", if line.chars().count() > 40 { "…" } else { "" })
                });
                format!("{} · {}  (tab {}){}", a.name, p.s.title(), i + 1, about.unwrap_or_default())
            }
            None => format!("a new {} tab in {}", a.name, tilde(f)),
        },
        Target::Folder(a, f) => format!("a new {} tab in {}", a.name, tilde(f)),
    }
}

impl Handoffs {
    pub fn new() -> Handoffs {
        // Ids are unique across runs too (the audit log outlives the window): start at the clock.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(1);
        Handoffs { list: Vec::new(), next: now, switch_to: None }
    }

    /// Where a task can go — the open work tabs (most recently used first), then the folders mapped
    /// to a work account that no work tab has open — and which one is the default. `folder`: the
    /// one Claude named, which must be one of those (never a personal folder).
    fn targets(cfg: &Config, panes: &[Pane], mru: &[u64], folder: Option<&str>) -> Result<(Vec<Target>, usize), String> {
        if !cfg.accounts.iter().any(|a| a.is_work()) {
            return Err("Crud-Code has no work account configured, so there is no work session to hand this to.".into());
        }
        let mut tabs: Vec<&Pane> = mru.iter().rev().filter_map(|id| panes.iter().find(|p| p.id == *id && p.s.account.is_work())).collect();
        for p in panes.iter().filter(|p| p.s.account.is_work()) {
            if !tabs.iter().any(|t| t.id == p.id) {
                tabs.push(p);
            }
        }
        let mut v: Vec<Target> = tabs.iter().map(|p| Target::Tab(p.id, p.s.account.clone(), p.s.cwd.clone())).collect();
        for (f, a) in &cfg.folders {
            if let Some(acc) = cfg.account(a).filter(|a| a.is_work())
                && f.is_dir()
                && !tabs.iter().any(|p| &p.s.cwd == f)
            {
                v.push(Target::Folder(acc.clone(), f.clone()));
            }
        }
        let mut pick = 0;
        if let Some(f) = folder {
            let path = config::expand(f);
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let at = v.iter().position(|t| match t {
                Target::Tab(_, _, c) | Target::Folder(_, c) => *c == path,
            });
            match at {
                Some(i) => pick = i,
                None => {
                    let mapped = cfg.account_for(&path);
                    if path.is_dir() && mapped.is_work() && cfg.folders.iter().any(|(m, _)| path.starts_with(m)) {
                        v.push(Target::Folder(mapped.clone(), path));
                        pick = v.len() - 1;
                    } else {
                        return Err(format!("{} isn't a work folder: work tasks run only in an open work tab or a folder mapped to the work account (Settings → Folders).", tilde(&path)));
                    }
                }
            }
        }
        if v.is_empty() {
            return Err("No work tab is open and no folder is mapped to the work account: open a work tab (Ctrl+T, pick a folder, Tab to choose work) or map a work folder in Settings → Folders, then try again.".into());
        }
        Ok((v, pick))
    }

    fn add(&mut self, from: u64, task: String, call: Option<McpCall>, targets: Vec<Target>, pick: usize) -> u64 {
        self.next += 1;
        let (account, folder) = match targets.get(pick) {
            Some(Target::Tab(_, a, f)) | Some(Target::Folder(a, f)) => (a.clone(), f.clone()),
            None => (Account { name: String::new(), config_dir: None, work: true }, PathBuf::new()),
        };
        self.list.push(Handoff { id: self.next, from, task, call, targets, pick, account, folder, to: None, answer: None, state: State::AskOut });
        self.next
    }

    fn get(&self, id: u64) -> Option<&Handoff> {
        self.list.iter().find(|h| h.id == id)
    }

    /// `/work` alone in personal tab `from`: say where its next message would go, in the tab's
    /// input box, or why it can't go anywhere.
    pub fn where_to(&self, cfg: &Config, panes: &mut [Pane], mru: &[u64], from: u64) {
        let res = Self::targets(cfg, panes, mru, None);
        let Some(p) = panes.iter().position(|p| p.id == from) else { return };
        match res {
            Ok((targets, _)) => {
                let dest = match targets.as_slice() {
                    [Target::Tab(id, a, _)] => match panes.iter().position(|q| q.id == *id) {
                        Some(i) => format!("{} · {} (tab {})", a.name, panes[i].s.title(), i + 1),
                        None => a.name.clone(),
                    },
                    [Target::Folder(a, f)] => format!("a new {} tab in {}", a.name, tilde(f)),
                    _ => "work (you'll pick the tab)".into(),
                };
                panes[p].s.note(Kind::Sys, format!("⇄ Type what you want your work session to do, in plain words, and press Enter. It goes to **{dest}**, and the reply comes back here. Esc cancels."));
                panes[p].to_work = Some(dest);
            }
            Err(_) if !cfg.accounts.iter().any(|a| a.is_work()) => {
                panes[p].to_work = None;
                panes[p].s.note(Kind::Error, "There's no work account set up in Crud-Code yet (Settings → Accounts).");
            }
            Err(_) => {
                panes[p].to_work = None;
                panes[p].s.note(Kind::Error, "There's no work tab open to send to. Open one with + (choose its folder and the work account), then type /work here again.");
            }
        }
    }

    /// `/work <task>` from personal tab `from`. Straight to the work tab when there's one place
    /// to go; otherwise the user picks. Returns tabs to open (see `pump`).
    pub fn user_task(&mut self, cfg: &Config, panes: &mut [Pane], mru: &[u64], from: u64, task: String) -> Vec<(Account, PathBuf, u64)> {
        match Self::targets(cfg, panes, mru, None) {
            Err(why) => {
                if let Some(p) = pane_by_id(panes, from) {
                    p.s.note(Kind::Error, format!("⇄ {why}"));
                }
                Vec::new()
            }
            Ok((targets, pick)) => {
                let one = targets.len() == 1;
                let id = self.add(from, task, None, targets, pick);
                if let Some(p) = panes.iter().find(|p| p.id == from) {
                    audit("requested", self.get(id).unwrap(), Some(&p.s), json!({"task": self.get(id).unwrap().task}));
                }
                let open = if one { self.send(id, 0, panes, false).into_iter().collect() } else { Vec::new() };
                self.show_prompts(cfg, panes);
                open
            }
        }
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
                match Self::targets(cfg, panes, mru, call.folder.as_deref()) {
                    Err(why) => {
                        panes[i].s.mcp_result(&call, &why, true);
                        panes[i].s.note(Kind::Sys, format!("⇄ handoff refused: {why}"));
                        let id = self.add(from, call.task.clone(), Some(call), Vec::new(), 0);
                        audit("refused", self.get(id).unwrap(), Some(&panes[i].s), json!({"reason": why, "task": self.get(id).unwrap().task}));
                        self.list.retain(|h| h.id != id);
                    }
                    Ok((targets, pick)) => {
                        let id = self.add(from, call.task.clone(), Some(call), targets, pick);
                        audit("requested", self.get(id).unwrap(), Some(&panes[i].s), json!({"task": self.get(id).unwrap().task}));
                        if !cfg.handoff.approve_out {
                            open.extend(self.send(id, pick, panes, false));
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
                if let Some(h) = self.list.iter_mut().find(|h| h.from == pid && h.call.as_ref().is_some_and(|c| c.rpc_id == rpc) && h.state != State::Done) {
                    h.state = State::Done;
                    let hid = h.id;
                    if panes[i].handoff.as_ref().is_some_and(|a| a.id == hid) {
                        panes[i].handoff = None;
                    }
                    panes[i].s.note(Kind::Sys, "⇄ handoff cancelled (the turn was interrupted); the work tab keeps what it was doing");
                    audit("cancelled", self.get(hid).unwrap(), Some(&panes[i].s), json!({}));
                }
            }
        }
        // Work turns that finished.
        for i in 0..panes.len() {
            let done = std::mem::take(&mut panes[i].s.tagged_done);
            for (tag, text, err) in done {
                let Some(h) = self.list.iter_mut().find(|h| h.id == tag && h.state == State::Running) else { continue };
                h.answer = Some((text, err));
                h.state = State::AskBack;
                let hid = h.id;
                let h = self.get(hid).unwrap();
                audit("answered", h, None, json!({"from_work_session": panes[i].s.session_id, "chars": h.answer.as_ref().map_or(0, |a| a.0.chars().count()), "error": err}));
                self.arrived(cfg, hid, panes);
            }
        }
        // Handoffs whose personal tab is gone; work tabs that went away mid-task.
        let live: Vec<u64> = panes.iter().map(|p| p.id).collect();
        let mut lost = Vec::new();
        for h in self.list.iter_mut().filter(|h| h.state != State::Done) {
            if !live.contains(&h.from) {
                h.state = State::Done;
                audit("abandoned", h, None, json!({"why": "the personal tab was closed"}));
            } else if h.state == State::Running && h.to.is_some_and(|t| !live.contains(&t)) {
                h.answer = Some(("The work tab was closed before it finished.".into(), true));
                h.state = State::AskBack;
                lost.push(h.id);
            }
        }
        for id in lost {
            self.arrived(cfg, id, panes);
        }
        self.list.retain(|h| h.state != State::Done);
        self.show_prompts(cfg, panes);
        open
    }

    /// Work answered handoff `id`: a `/work` answer is shown in the personal tab right away; with
    /// no return approval, it goes back as the settings say.
    fn arrived(&mut self, cfg: &Config, id: u64, panes: &mut [Pane]) {
        let Some(h) = self.get(id) else { return };
        let (text, err) = h.answer.clone().unwrap_or_default();
        if h.call.is_none()
            && let Some(p) = pane_by_id(panes, h.from)
        {
            let whence = format!("{} · {}", h.account.name, tilde(&h.folder));
            p.s.push(crate::session::Block::new(if err { Kind::Error } else { Kind::Assistant }, format!("**From work** ({whence}):\n\n{text}")));
            p.s.attention = true;
            p.s.notice = Some(("Work answered".into(), text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(140).collect()));
        }
        if !cfg.handoff.approve_back && !err {
            let choice = if cfg.handoff.return_full { 0 } else { 1 };
            self.give_back(id, choice, panes);
        }
    }

    /// Put the next waiting question in front of each personal tab that has one.
    fn show_prompts(&mut self, cfg: &Config, panes: &mut [Pane]) {
        for k in 0..self.list.len() {
            let h = &self.list[k];
            let Some(at) = panes.iter().position(|p| p.id == h.from) else { continue };
            if panes[at].handoff.is_some() {
                continue;
            }
            let ask = match h.state {
                // Claude's task waits for approval; the user's own only when there's a choice.
                State::AskOut if (h.call.is_some() && cfg.handoff.approve_out) || h.call.is_none() => {
                    let mut options: Vec<String> = h.targets.iter().map(|t| format!("Send to {}", label(t, panes))).collect();
                    options.push("Don't send it".into());
                    HandoffAsk {
                        id: h.id,
                        kind: AskKind::Out,
                        question: if h.call.is_some() { "▌ Send this task to work?  (shift+enter: send and show the tab)".into() } else { "▌ Which work tab?  (shift+enter: send and show it)".into() },
                        body: h.task.clone(),
                        options,
                        sel: h.pick,
                    }
                }
                State::AskBack if cfg.handoff.approve_back || h.answer.as_ref().is_some_and(|a| a.1) => {
                    let (text, err) = h.answer.clone().unwrap_or_default();
                    let mine = h.call.is_none();
                    HandoffAsk {
                        id: h.id,
                        kind: AskKind::Back,
                        question: match (err, mine) {
                            (true, false) => "▌ The work turn didn't finish cleanly. Tell Claude?".into(),
                            (true, true) => "▌ The work turn didn't finish cleanly (shown above).".into(),
                            (false, false) => format!("▌ Return work's answer to this conversation?  ({} chars)", text.chars().count()),
                            (false, true) => format!("▌ Work answered (shown above, {} chars). Give it to Claude too?", text.chars().count()),
                        },
                        body: if mine { String::new() } else if text.trim().is_empty() { "(no answer)".into() } else { text },
                        options: if mine {
                            vec!["Give it to Claude with my next message".into(), "Give Claude only its first paragraph".into(), "Just keep it here".into()]
                        } else {
                            vec!["Return the full answer".into(), "Return only its first paragraph".into(), "Don't return it".into()]
                        },
                        sel: if mine && err { 2 } else if cfg.handoff.return_full { 0 } else { 1 },
                    }
                }
                _ => continue,
            };
            panes[at].s.notice = Some(("Handoff waiting".into(), ask.question.clone()));
            panes[at].handoff = Some(ask);
            panes[at].s.attention = true;
        }
    }

    /// The user answered a handoff prompt (`show`: and switch to the work tab).
    pub fn answer(&mut self, cfg: &Config, panes: &mut [Pane], id: u64, choice: usize, show: bool) -> Vec<(Account, PathBuf, u64)> {
        let mut open = Vec::new();
        let Some(h) = self.get(id) else { return open };
        let (from, state, n) = (h.from, h.state, h.targets.len());
        if let Some(p) = pane_by_id(panes, from) {
            p.handoff = None;
        }
        match state {
            State::AskOut if choice < n => open.extend(self.send(id, choice, panes, show)),
            State::AskOut => {
                let call = self.get(id).and_then(|h| h.call.clone());
                if let Some(p) = pane_by_id(panes, from) {
                    if let Some(call) = &call {
                        p.s.mcp_result(call, "The user declined to send this task to the work session.", true);
                    }
                    p.s.note(Kind::Sys, "⇄ not sent to work");
                    audit("declined", self.get(id).unwrap(), Some(&p.s), json!({}));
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

    /// Send handoff `id` to its target number `choice`: an open work tab gets it now; for a folder
    /// (or a tab closed meanwhile) main opens a tab and calls `started`.
    fn send(&mut self, id: u64, choice: usize, panes: &mut [Pane], show: bool) -> Option<(Account, PathBuf, u64)> {
        let h = self.list.iter_mut().find(|h| h.id == id)?;
        let t = h.targets.get(choice)?.clone();
        let (Target::Tab(_, a, f) | Target::Folder(a, f)) = &t;
        h.account = a.clone();
        h.folder = f.clone();
        // On its way: no more asking where (a tab being opened gets it in `started`).
        h.state = State::Running;
        let from = h.from;
        if let Some(p) = pane_by_id(panes, from)
            && p.handoff.as_ref().is_some_and(|a| a.id == id)
        {
            p.handoff = None;
        }
        match t {
            Target::Tab(tab, ..) if panes.iter().any(|p| p.id == tab) => {
                self.started(id, panes, tab);
                if show {
                    self.switch_to = Some(tab);
                }
                None
            }
            Target::Tab(_, a, f) | Target::Folder(a, f) => {
                if show {
                    self.switch_to = Some(u64::MAX);
                }
                Some((a, f, id))
            }
        }
    }

    /// The work tab for handoff `id` exists (tab `to`): give it the task.
    pub fn started(&mut self, id: u64, panes: &mut [Pane], to: u64) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.to = Some(to);
        h.state = State::Running;
        let (from, task) = (h.from, h.task.clone());
        let from_where = pane_by_id(panes, from).map(|p| tilde(&p.s.cwd)).unwrap_or_default();
        let to_at = panes.iter().position(|p| p.id == to);
        let to_where = to_at.map(|i| format!("{} · {}, tab {}", panes[i].s.account.name, panes[i].s.title(), i + 1)).unwrap_or_default();
        if let Some(w) = pane_by_id(panes, to) {
            w.s.note(Kind::Sys, format!("⇄ task from your personal tab ({from_where}); its answer goes back there"));
            w.s.submit_tagged(&format!("[Handed over from my personal Claude Code session via Crud-Code. Reply with the complete answer; it is returned to that session.]\n\n{task}"), Vec::new(), id);
        }
        if let Some(h) = self.list.iter_mut().find(|h| h.id == id)
            && let Some(w) = panes.iter().find(|p| p.id == to)
        {
            h.account = w.s.account.clone();
            h.folder = w.s.cwd.clone();
        }
        let h = self.get(id).unwrap();
        if let Some(p) = pane_by_id(panes, from) {
            p.s.note(Kind::Sys, format!("⇄ sent to work ({to_where}); waiting for its answer"));
            audit("sent", h, Some(&p.s), json!({}));
        }
    }

    /// Work's answer back to the personal tab: 0 all of it, 1 its first paragraph, 2 nothing. For
    /// Claude's `ask_work`, it's the tool's result; for `/work`, context for the next message.
    fn give_back(&mut self, id: u64, choice: usize, panes: &mut [Pane]) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.state = State::Done;
        let (text, err) = h.answer.clone().unwrap_or_default();
        let (out, what) = match choice {
            0 => (text.clone(), "the full answer"),
            1 => (summary(&text), "its first paragraph"),
            _ => (String::new(), "nothing"),
        };
        let h = self.get(id).unwrap();
        let Some(p) = pane_by_id(panes, h.from) else { return };
        match &h.call {
            Some(call) => {
                let (body, is_err) = if choice >= 2 { ("The user chose not to share the work session's answer.".to_string(), true) } else { (out.clone(), err) };
                p.s.mcp_result(call, &body, is_err);
                p.s.note(Kind::Sys, format!("⇄ returned {what} from work ({} chars)", if choice >= 2 { 0 } else { out.chars().count() }));
            }
            None if choice < 2 => {
                p.queue_context(&format!("[My work Claude Code session's answer to \"{}\" ({} · {})]\n{out}\n\n", h.task, h.account.name, tilde(&h.folder)));
                p.s.note(Kind::Sys, format!("⇄ Claude gets {what} with your next message"));
            }
            None => p.s.note(Kind::Sys, "⇄ kept here only; Claude doesn't see it"),
        }
        audit("returned", h, Some(&p.s), json!({"returned": what, "text": if choice >= 2 { String::new() } else { out.clone() }}));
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
