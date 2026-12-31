//! Messages between tabs. Two ways:
//!
//! - **`/send <message>`**, typed in any tab: it goes to another tab, on any account (`@name`
//!   or `@2` narrows it to an account or a tab). It always asks first, showing where it would go,
//!   and the reply is shown back in the tab that sent it, with a choice to give it to Claude
//!   there with the next message.
//! - **The `ask_work` tool** Claude has in personal tabs: the user approves the task (and picks
//!   the work tab) before it goes, and work's answer before it becomes the tool's result.
//! - **The `ask_scratch` tool**: the task goes to a new scratch tab on the asking tab's own
//!   account (Claude Code asks for the call as for any tool), or one open that it names, and its
//!   answer comes straight back.
//! - **The `ask_tab` tool**: the task goes to an open tab of the same account that it names, on
//!   this computer or another's host, with files if it has any (crate::share copies them there
//!   first), and its answer comes straight back. A host's tab naming one it doesn't have is
//!   handed to the window showing it, which has the others.
//!
//! Only the user sends between accounts: Claude's only tool for it goes personal → work, so a
//! work engine has no way to reach personal on its own. An answer coming into a work tab from
//! another tab is always shown for approval before Claude there gets it. Every step is
//! written to an audit log (`~/.local/state/crud-code/handoffs.jsonl`). A task runs where the user
//! approves: an open tab, a folder, or a new scratch tab; never in another account's folder.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::config::{self, Account, Config, tilde};
use crate::ipc::{Event, Tab};
use crate::session::{Kind, McpCall, Session};
use crate::ui::{AskKind, HandoffAsk, Pane};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Waiting for the user to let the task go (and pick where).
    AskOut,
    /// Its files on their way to the tab it goes to.
    Copying,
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
    /// A new scratch tab on the asking tab's account (`ask_scratch`).
    Scratch(Account),
}

/// A tab for main to open for a handoff, then call `started` (or `failed`): in `folder`, or
/// (None) a new scratch chat, on `model` if one's named.
pub struct Open {
    pub account: Account,
    pub folder: Option<PathBuf>,
    pub model: Option<String>,
    /// A scratch tab's topic (its name).
    pub topic: Option<String>,
    pub id: u64,
}

impl Handoff {
    fn scratch(&self) -> bool {
        self.call.as_ref().is_some_and(|c| c.scratch)
    }

    /// ask_tab's: to a tab it named.
    fn peer(&self) -> bool {
        self.call.as_ref().is_some_and(|c| c.peer)
    }

    /// On the asking tab's own account, which Claude Code let go: its answer comes straight back.
    fn own(&self) -> bool {
        self.scratch() || self.peer()
    }
}

/// Files copied (or not), for handoff `id`: what's said of them, or why they didn't go.
type Carried = (u64, Result<String, String>);

struct Handoff {
    id: u64,
    /// The tab that asked, and its account.
    from: u64,
    from_account: Account,
    task: String,
    /// The `ask_work` call it answers; None: the user's own `/send`.
    call: Option<McpCall>,
    /// Where it could go (the outbound prompt's options), the default first-lit one.
    targets: Vec<Target>,
    pick: usize,
    /// Where it went: the account and folder, and the tab.
    account: Account,
    folder: PathBuf,
    to: Option<u64>,
    answer: Option<(String, bool)>,
    state: State,
    /// The tab it went to was waiting for the user when last looked at.
    waiting: bool,
    /// Claude's call was answered once it was handed over (in the background): the answer goes
    /// to the tab that asked as a message.
    bg: bool,
    /// Where its files are, for the tab it goes to (said after the task).
    files_said: String,
}

pub struct Handoffs {
    list: Vec<Handoff>,
    next: u64,
    /// A tab to switch to (the user chose "send and show it"; u64::MAX: the tab being opened).
    pub switch_to: Option<u64>,
    carried: (Sender<Carried>, Receiver<Carried>),
}

/// Who a task's targets are for: Claude's `ask_work` (work only, maybe a folder it named), or the
/// user's `/send` from tab `from` (any other tab; `only`: an account's name or kind, or a tab's
/// number).
enum Who<'a> {
    Tool(Option<&'a str>),
    User { from: u64, only: Option<&'a str> },
}

/// Does `only` (from `/send @only`) pick tab `p` (number `n`, 1-based)?
fn picks(cfg: &Config, only: &str, a: &Account, n: Option<usize>) -> bool {
    if let Ok(k) = only.parse::<usize>() {
        return n == Some(k);
    }
    if cfg.accounts.iter().any(|x| x.name.eq_ignore_ascii_case(only)) {
        return a.name.eq_ignore_ascii_case(only);
    }
    match only.to_ascii_lowercase().as_str() {
        "work" => a.is_work(),
        "personal" => !a.is_work(),
        _ => false,
    }
}

/// This process is a host (`crud-code --host`): its handoffs' audit lines say so.
pub static ON_HOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn audit_path() -> PathBuf {
    // (Tests' handoffs aren't the user's.)
    #[cfg(test)]
    return std::env::temp_dir().join(format!("crud-handoffs-test-{}.jsonl", std::process::id()));
    #[cfg(not(test))]
    config::state_dir().join("handoffs.jsonl")
}

fn audit(event: &str, h: &Handoff, from: Option<&Session>, extra: Value) {
    let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let mut line = json!({
        "at": at,
        "id": h.id,
        "event": event,
        "by": if h.call.is_some() { "claude" } else { "you" },
        "to": {"account": h.account.name, "folder": h.folder.to_string_lossy()},
        "from_account": h.from_account.name,
        "on": if ON_HOST.load(std::sync::atomic::Ordering::Relaxed) { "host" } else { "window" },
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
    // (One write: a window's and its computer's host's lines never come apart.)
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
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

fn tab_by_id<T: Tab>(panes: &mut [T], id: u64) -> Option<&mut T> {
    panes.iter_mut().find(|p| p.id() == id)
}

/// "work · title", and its tab number where the user sees a row of them.
fn named<T: Tab>(panes: &[T], i: usize) -> String {
    let s = panes[i].s();
    if T::NUMBERED { format!("{} · {}, tab {}", s.account.name, s.title(), i + 1) } else { format!("{} · {}", s.account.name, s.title()) }
}

/// The open scratch tab on `account` named `name` (not tab `from`; the last used of two), or why
/// there's none, naming those that are open.
fn scratch_named<'a, T: Tab>(panes: &'a [T], mru: &[u64], from: u64, account: &Account, name: &str) -> Result<&'a T, String> {
    let open: Vec<&T> = panes.iter().filter(|p| p.s().scratch && p.id() != from && p.s().account.name == account.name).collect();
    let named = |p: &&T| [p.s().own_title(), p.s().plain_title()].iter().any(|t| t.trim().eq_ignore_ascii_case(name.trim()));
    let last = |p: &&T| mru.iter().position(|id| *id == p.id());
    if let Some(p) = open.iter().copied().filter(named).max_by_key(last) {
        return Ok(p);
    }
    let names: Vec<String> = open.iter().map(|p| format!("“{}”", p.s().own_title())).collect();
    Err(if names.is_empty() {
        format!("No scratch tab named “{name}” is open (none is): leave tab out for a new one.")
    } else {
        format!("No scratch tab named “{name}” is open. Open ones: {}.", names.join(", "))
    })
}

/// What ask_tab's name finds among the open tabs.
pub enum Found<'a, T> {
    One(&'a T),
    /// More than one: which (said back).
    Many(String),
    /// None (said back, with the ones open).
    None(String),
}

/// The open tab on `account` (not tab `from`) that `name` names: its title, or its title and the
/// computer it's on (`name@computer`; `here` is the computer this runs on).
pub fn tab_named<'a, T: Tab>(panes: &'a [T], from: u64, account: &Account, name: &str) -> Found<'a, T> {
    let open: Vec<&T> = panes.iter().filter(|p| p.id() != from && p.s().account.name == account.name).collect();
    let name = name.trim();
    let here = crate::host::own_name();
    let is = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    let titled = |p: &T, n: &str| [p.s().own_title(), p.s().plain_title()].iter().any(|t| is(t, n));
    let on = |p: &T, c: &str| match &p.s().remote_name {
        Some(r) => is(r, c),
        None => is(c, "here") || is(c, &here),
    };
    let mut hits: Vec<&T> = open.iter().copied().filter(|p| titled(p, name)).collect();
    if hits.is_empty()
        && let Some((n, c)) = name.rsplit_once('@')
    {
        hits = open.iter().copied().filter(|p| titled(p, n) && on(p, c)).collect();
    }
    let shown = |p: &T| format!("“{}”", p.s().title());
    match hits.as_slice() {
        [one] => Found::One(one),
        [] if open.is_empty() => Found::None(format!("No tab named “{name}” is open on this account (no other tab is).")),
        [] => Found::None(format!("No tab named “{name}” is open on this account. Open ones: {}.", open.iter().map(|p| shown(p)).collect::<Vec<_>>().join(", "))),
        many => Found::Many(format!("{} open tabs are named “{name}”: {}. Name one as name@computer.", many.len(), many.iter().map(|p| shown(p)).collect::<Vec<_>>().join(", "))),
    }
}

/// The tab ask_tab named, if a task can go there now; else why not.
fn peer_target<'a, T: Tab>(panes: &'a [T], from: u64, account: &Account, name: &str) -> Result<&'a T, String> {
    match tab_named(panes, from, account, name) {
        Found::One(p) if !p.s().alive => Err(format!("“{}” has no engine running.", p.s().title())),
        // (Each waiting on the other would wait for ever.)
        Found::One(p) if p.s().handing_off() => Err(format!("“{}” is waiting on a handoff of its own: ask again when it's done.", p.s().title())),
        Found::One(p) => Ok(p),
        Found::Many(why) | Found::None(why) => Err(why),
    }
}

/// Where a tab's files are read or written: a host's tab over its link (its sandbox there), or
/// here.
fn source<T: Tab>(p: &T) -> crate::share::Source {
    match p.s().link() {
        Some(l) => crate::share::Source::Away(l.remote.clone(), l.tab),
        None => crate::share::Source::Here(p.s().sandbox.clone().map(Box::new)),
    }
}

fn dest<T: Tab>(p: &T) -> crate::share::Dest {
    match p.s().link() {
        Some(l) => crate::share::Dest::Away(l.remote.clone(), l.tab),
        None => crate::share::Dest::Here(p.s().cwd.clone(), p.s().sandbox.clone().map(Box::new)),
    }
}

/// How a target reads in the picker: which account, folder and tab, and what that tab is about.
fn label<T: Tab>(t: &Target, panes: &[T]) -> String {
    match t {
        Target::Tab(id, a, f) => match panes.iter().position(|p| p.id() == *id) {
            Some(i) => {
                let s = panes[i].s();
                // What the tab is about: its first prompt of its own (not a message sent or relayed).
                let about = s.blocks.iter().find(|b| b.kind == Kind::User && !b.text.starts_with(['⇄', '['])).map(|b| {
                    let line = b.text.lines().next().unwrap_or("").trim();
                    let short: String = line.chars().take(40).collect();
                    format!(" — “{short}{}”", if line.chars().count() > 40 { "…" } else { "" })
                });
                let n = if T::NUMBERED { format!("  (tab {})", i + 1) } else { String::new() };
                format!("{} · {}{n}{}", a.name, s.title(), about.unwrap_or_default())
            }
            None => format!("a new {} tab in {}", a.name, tilde(f)),
        },
        Target::Folder(a, f) => format!("a new {} tab in {}", a.name, tilde(f)),
        Target::Scratch(a) => format!("a new {} scratch tab", a.name),
    }
}

impl Handoffs {
    pub fn new() -> Handoffs {
        // Ids are unique across runs too (the audit log outlives the window): start at the clock.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(1);
        Handoffs { list: Vec::new(), next: now, switch_to: None, carried: channel() }
    }

    /// Where a task can go, and which one is the default. Claude's (`Who::Tool`): the open work
    /// tabs (most recently used first), the folders mapped to a work account that no work tab has
    /// open, then a new work scratch tab; a folder it named, if work may have it (never a personal
    /// folder or another account's). The user's
    /// (`Who::User`): every other open tab, then the mapped folders with no tab, narrowed by `only`.
    fn targets<T: Tab>(cfg: &Config, panes: &[T], mru: &[u64], who: Who) -> Result<(Vec<Target>, usize), String> {
        let tool = matches!(who, Who::Tool(_));
        if tool && !cfg.accounts.iter().any(|a| a.is_work()) {
            return Err("Crud-Code has no work account configured, so there is no work session to hand this to.".into());
        }
        let (from, only) = match &who {
            Who::User { from, only } => (Some(*from), *only),
            Who::Tool(_) => (None, None),
        };
        let number = |id: u64| panes.iter().position(|p| p.id() == id).map(|i| i + 1);
        let fits = |a: &Account, id: Option<u64>| -> bool {
            if tool {
                return a.is_work();
            }
            if id.is_some() && id == from {
                return false;
            }
            only.is_none_or(|o| picks(cfg, o, a, id.and_then(number)))
        };
        let mut tabs: Vec<&T> = mru.iter().rev().filter_map(|id| panes.iter().find(|p| p.id() == *id && fits(&p.s().account, Some(p.id())))).collect();
        for p in panes.iter().filter(|p| fits(&p.s().account, Some(p.id()))) {
            if !tabs.iter().any(|t| t.id() == p.id()) {
                tabs.push(p);
            }
        }
        let mut v: Vec<Target> = tabs.iter().map(|p| Target::Tab(p.id(), p.s().account.clone(), p.s().cwd.clone())).collect();
        // A tab number names a tab, not a folder.
        if only.is_none_or(|o| o.parse::<usize>().is_err()) {
            for (f, a) in &cfg.folders {
                if let Some(acc) = cfg.account(a).filter(|a| fits(a, None))
                    && f.is_dir()
                    && !panes.iter().any(|p| &p.s().cwd == f && p.s().account.name == acc.name)
                {
                    v.push(Target::Folder(acc.clone(), f.clone()));
                }
            }
        }
        let work = cfg.accounts.iter().find(|a| a.is_work()).cloned();
        if tool && let Some(w) = &work {
            v.push(Target::Scratch(w.clone()));
        }
        let mut pick = 0;
        if let Who::Tool(Some(f)) = who {
            let path = config::expand(f);
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let at = v.iter().position(|t| match t {
                Target::Tab(_, _, c) | Target::Folder(_, c) => *c == path,
                Target::Scratch(_) => false,
            });
            match at {
                Some(i) => pick = i,
                None => {
                    let Some(w) = work.filter(|_| path.is_dir()) else { return Err(format!("{} isn't a folder.", tilde(&path))) };
                    crate::sandbox::may_add(cfg, &w, &path)?;
                    v.push(Target::Folder(w, path));
                    pick = v.len() - 1;
                }
            }
        }
        if v.is_empty() {
            return Err(match (tool, only) {
                (true, _) => "No work tab is open and no folder is mapped to the work account: open a work tab (Ctrl+T, pick a folder, Tab to choose work) or map a work folder in Settings → Folders, then try again.".into(),
                (false, Some(o)) if o.parse::<usize>().is_ok() => format!("There's no other tab {o} to send to."),
                (false, Some(o)) => format!("No other {o} tab is open (and no folder is mapped to it). Open one with +, then send again."),
                (false, None) => "There's no other tab to send to. Open one with +, then send again.".into(),
            });
        }
        Ok((v, pick))
    }

    fn add(&mut self, from: (u64, Account), task: String, call: Option<McpCall>, targets: Vec<Target>, pick: usize) -> u64 {
        self.next += 1;
        let (account, folder) = match targets.get(pick) {
            Some(Target::Tab(_, a, f)) | Some(Target::Folder(a, f)) => (a.clone(), f.clone()),
            Some(Target::Scratch(a)) => (a.clone(), PathBuf::new()),
            None => (Account { name: String::new(), config_dir: None, work: true }, PathBuf::new()),
        };
        self.list.push(Handoff {
            id: self.next,
            from: from.0,
            from_account: from.1,
            task,
            call,
            targets,
            pick,
            account,
            folder,
            to: None,
            answer: None,
            state: State::AskOut,
            waiting: false,
            bg: false,
            files_said: String::new(),
        });
        self.next
    }

    /// Must the user approve `h`'s answer before Claude in the sending tab gets it? Always for
    /// the user's own `/send`; for Claude's `ask_work`, as the settings say; never for a scratch
    /// tab's (the same account's).
    fn must_ask(cfg: &Config, h: &Handoff) -> bool {
        !h.own() && (h.call.is_none() || cfg.handoff.approve_back)
    }

    fn get(&self, id: u64) -> Option<&Handoff> {
        self.list.iter().find(|h| h.id == id)
    }

    /// Is handoff `id` asking a question of kind `kind` now (where to send it, or whether its
    /// answer goes back)?
    pub fn asking(&self, id: u64, kind: AskKind) -> bool {
        self.get(id).is_some_and(|h| matches!((h.state, kind), (State::AskOut, AskKind::Out) | (State::AskBack, AskKind::Back)))
    }

    /// `/send` alone in tab `from`: say where its next message would go, in the tab's input box,
    /// or why it can't go anywhere.
    pub fn where_to(&self, cfg: &Config, panes: &mut [Pane], mru: &[u64], from: u64, only: Option<&str>) {
        let res = Self::targets(cfg, panes, mru, Who::User { from, only });
        let Some(p) = panes.iter().position(|p| p.id == from) else { return };
        match res {
            Ok((targets, _)) => {
                let (dest, work) = match targets.as_slice() {
                    [Target::Tab(id, a, _)] => match panes.iter().position(|q| q.id == *id) {
                        Some(i) => (format!("{} · {} (tab {})", a.name, panes[i].s.title(), i + 1), a.is_work()),
                        None => (a.name.clone(), a.is_work()),
                    },
                    [Target::Folder(a, f)] => (format!("a new {} tab in {}", a.name, tilde(f)), a.is_work()),
                    many => (
                        match only {
                            Some(o) => format!("a {o} tab (you'll pick which)"),
                            None => "another tab (you'll pick which)".into(),
                        },
                        many.iter().all(|t| matches!(t, Target::Tab(_, a, _) | Target::Folder(a, _) if a.is_work())),
                    ),
                };
                panes[p].s.note(Kind::Sys, format!("⇄ Type your message and press Enter. It goes to **{dest}**, and the reply comes back here. Esc cancels."));
                panes[p].sending = Some(crate::ui::SendMode { only: only.map(String::from), dest, work });
            }
            Err(why) => {
                panes[p].sending = None;
                panes[p].s.note(Kind::Error, format!("⇄ {why}"));
            }
        }
    }

    /// `/send <message>` from tab `from` (`only`: as in `/send @only`). The user always says
    /// where (or whether) it goes, even when there's one place. Returns tabs to open (see `pump`).
    pub fn user_task(&mut self, cfg: &Config, panes: &mut [Pane], mru: &[u64], from: u64, only: Option<&str>, task: String) -> Vec<Open> {
        let Some(from_account) = panes.iter().find(|p| p.id == from).map(|p| p.s.account.clone()) else { return Vec::new() };
        match Self::targets(cfg, panes, mru, Who::User { from, only }) {
            Err(why) => {
                if let Some(p) = tab_by_id(panes, from) {
                    p.s.note(Kind::Error, format!("⇄ {why}"));
                }
                Vec::new()
            }
            Ok((targets, pick)) => {
                let id = self.add((from, from_account), task, None, targets, pick);
                if let Some(p) = panes.iter().find(|p| p.id == from) {
                    audit("requested", self.get(id).unwrap(), Some(&p.s), json!({"task": self.get(id).unwrap().task}));
                }
                self.show_prompts(cfg, panes);
                Vec::new()
            }
        }
    }

    /// Take in what the tabs produced: new `ask_work` calls, cancelled ones, finished work turns.
    /// Returns tabs to open: (account, folder, handoff id) — main opens them and calls `started`.
    pub fn pump<T: Tab>(&mut self, cfg: &Config, panes: &mut [T], mru: &[u64]) -> Vec<Open> {
        let mut open = Vec::new();
        // New calls from personal tabs.
        for i in 0..panes.len() {
            let calls = std::mem::take(&mut panes[i].s_mut().mcp_calls);
            for call in calls {
                let from = (panes[i].id(), panes[i].s().account.clone());
                // Another open tab, named: sent now (Claude Code asked for the call).
                if call.peer {
                    let name = call.tab.clone().unwrap_or_default();
                    let to = match peer_target(panes, from.0, &from.1, &name) {
                        Ok(p) => vec![Target::Tab(p.id(), p.s().account.clone(), p.s().cwd.clone())],
                        Err(why) => {
                            panes[i].s_mut().mcp_result(&call, &why, true);
                            continue;
                        }
                    };
                    let id = self.add(from, call.task.clone(), Some(call), to, 0);
                    let h = self.get(id).unwrap();
                    audit("requested", h, Some(panes[i].s()), json!({"task": h.task, "tab": name, "files": h.call.as_ref().map(|c| c.files.clone())}));
                    open.extend(self.send(id, 0, panes, false));
                    continue;
                }
                // A scratch tab: on this tab's account, sent now (Claude Code asked for the call); a
                // new one, or one open that it names.
                if call.scratch {
                    let to = match &call.tab {
                        None => vec![Target::Scratch(from.1.clone())],
                        Some(name) => match scratch_named(panes, mru, from.0, &from.1, name) {
                            Ok(p) => vec![Target::Tab(p.id(), p.s().account.clone(), p.s().cwd.clone())],
                            Err(why) => {
                                panes[i].s_mut().mcp_result(&call, &why, true);
                                continue;
                            }
                        },
                    };
                    let id = self.add(from, call.task.clone(), Some(call), to, 0);
                    audit("requested", self.get(id).unwrap(), Some(panes[i].s()), json!({"task": self.get(id).unwrap().task, "scratch": true}));
                    open.extend(self.send(id, 0, panes, false));
                    continue;
                }
                match Self::targets(cfg, panes, mru, Who::Tool(call.folder.as_deref())) {
                    Err(why) => {
                        panes[i].s_mut().mcp_result(&call, &why, true);
                        panes[i].s_mut().tell(Event::Note(Kind::Sys, format!("⇄ handoff refused: {why}")));
                        let id = self.add(from, call.task.clone(), Some(call), Vec::new(), 0);
                        audit("refused", self.get(id).unwrap(), Some(panes[i].s()), json!({"reason": why, "task": self.get(id).unwrap().task}));
                        self.list.retain(|h| h.id != id);
                    }
                    Ok((targets, pick)) => {
                        let id = self.add(from, call.task.clone(), Some(call), targets, pick);
                        audit("requested", self.get(id).unwrap(), Some(panes[i].s()), json!({"task": self.get(id).unwrap().task}));
                        if !cfg.handoff.approve_out {
                            open.extend(self.send(id, pick, panes, false));
                        }
                    }
                }
            }
        }
        // Calls the personal engine gave up on (its turn was interrupted), or that died with it
        // (it started again).
        for p in panes.iter_mut() {
            let gone = std::mem::take(&mut p.s_mut().mcp_cancelled);
            let (pid, now) = (p.id(), p.s().engine_gen);
            let dead: Vec<(u64, &str)> = self
                .list
                .iter()
                // (One in the background isn't waited on: it goes on.)
                .filter(|h| h.from == pid && h.state != State::Done && !h.bg)
                .filter_map(|h| {
                    let c = h.call.as_ref()?;
                    if gone.contains(&c.rpc_id) {
                        Some((h.id, "the turn was interrupted"))
                    } else if c.engine != now {
                        Some((h.id, "the engine started again"))
                    } else {
                        None
                    }
                })
                .collect();
            for (hid, why) in dead {
                if let Some(h) = self.list.iter_mut().find(|h| h.id == hid) {
                    h.state = State::Done;
                }
                if p.ask().is_some_and(|a| a.id == hid) {
                    p.set_ask(None);
                }
                p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ handoff cancelled ({why}); the tab it went to keeps what it was doing")));
                audit("cancelled", self.get(hid).unwrap(), Some(p.s()), json!({"why": why}));
            }
        }
        // Files that went (or didn't): the task follows them.
        while let Ok((id, r)) = self.carried.1.try_recv() {
            let Some(h) = self.list.iter_mut().find(|h| h.id == id && h.state == State::Copying) else { continue };
            match (r, h.to) {
                (Ok(said), Some(to)) if panes.iter().any(|p| p.id() == to) => {
                    h.files_said = said;
                    self.started(id, panes, to);
                }
                (r, _) => {
                    let why = r.err().unwrap_or_else(|| "The tab it went to was closed before its files got there.".into());
                    h.answer = Some((format!("The files didn't go, so neither did the task: {why}"), true));
                    h.state = State::AskBack;
                    self.arrived(cfg, id, panes);
                }
            }
        }
        // Work turns that finished.
        for i in 0..panes.len() {
            let done = std::mem::take(&mut panes[i].s_mut().tagged_done);
            for (tag, text, err) in done {
                let Some(h) = self.list.iter_mut().find(|h| h.id == tag && h.state == State::Running) else { continue };
                h.answer = Some((text, err));
                h.state = State::AskBack;
                let hid = h.id;
                let h = self.get(hid).unwrap();
                audit("answered", h, None, json!({"from_session": panes[i].s().session_id, "chars": h.answer.as_ref().map_or(0, |a| a.0.chars().count()), "error": err}));
                self.arrived(cfg, hid, panes);
            }
        }
        // A tab doing a task that starts waiting for the user (a permission, a question): the tab
        // that asked, waiting on it, says so (and shows it if it's the one in front).
        let mut waits = Vec::new();
        for h in self.list.iter_mut().filter(|h| h.state == State::Running) {
            let Some(w) = h.to.and_then(|t| panes.iter().find(|p| p.id() == t)) else { continue };
            let now = w.s().perm.is_some() || w.ask().is_some();
            if now && !h.waiting {
                waits.push((h.from, w.id(), w.s().own_title()));
            }
            h.waiting = now;
        }
        for (from, to, name) in waits {
            if let Some(p) = tab_by_id(panes, from) {
                p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ “{name}” is waiting for you")));
                p.s_mut().tell(Event::Waiting(to));
            }
        }
        // Handoffs whose personal tab is gone; work tabs that went away mid-task.
        let live: Vec<u64> = panes.iter().map(|p| p.id()).collect();
        let mut lost = Vec::new();
        for h in self.list.iter_mut().filter(|h| h.state != State::Done) {
            if !live.contains(&h.from) {
                h.state = State::Done;
                audit("abandoned", h, None, json!({"why": "the tab that sent it was closed"}));
            } else if matches!(h.state, State::Running | State::Copying) && h.to.is_some_and(|t| !live.contains(&t)) {
                h.answer = Some(("The tab it went to was closed before it finished.".into(), true));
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

    /// Handoff `id` was answered: a `/send` answer is shown in the tab that sent it right away;
    /// when it needn't be approved, it goes back as the settings say.
    fn arrived<T: Tab>(&mut self, cfg: &Config, id: u64, panes: &mut [T]) {
        let Some(h) = self.get(id) else { return };
        let (text, err) = h.answer.clone().unwrap_or_default();
        let ask = Self::must_ask(cfg, h);
        if h.call.is_none() && panes.iter().any(|p| p.id() == h.from) {
            let whence = h.to.and_then(|t| panes.iter().position(|q| q.id() == t)).map_or_else(|| tilde(&h.folder), |i| named(panes, i));
            let who = h.account.name.clone();
            let Some(p) = tab_by_id(panes, h.from) else { return };
            p.s_mut().tell(Event::Note(if err { Kind::Error } else { Kind::Assistant }, format!("**From {who}** ({whence}):\n\n{text}")));
            p.s_mut().tell(Event::Notice(format!("{who} answered"), text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(140).collect()));
        }
        // (A scratch tab's, or another tab's it named, goes back whole, as it is, even when it
        // didn't finish cleanly.)
        let own = h.own();
        if own || (!ask && !err) {
            let choice = if own || cfg.handoff.return_full { 0 } else { 1 };
            self.give_back(id, choice, panes);
        }
    }

    /// Put the next waiting question in front of each personal tab that has one.
    fn show_prompts<T: Tab>(&mut self, cfg: &Config, panes: &mut [T]) {
        for h in &self.list {
            let Some(at) = panes.iter().position(|p| p.id() == h.from) else { continue };
            if panes[at].ask().is_some() {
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
                        question: match (h.call.is_some(), h.targets.len()) {
                            (true, _) => "▌ Send this task to work?  (shift+enter: send and show the tab)".into(),
                            (false, 1) => "▌ Send it?  (shift+enter: send and show the tab)".into(),
                            (false, _) => "▌ Send it to which tab?  (shift+enter: send and show it)".into(),
                        },
                        body: h.task.clone(),
                        options,
                        sel: h.pick,
                        // Each target in its account's colour; "don't send it" in neither.
                        tints: h
                            .targets
                            .iter()
                            .map(|t| match t {
                                Target::Tab(_, a, _) | Target::Folder(a, _) | Target::Scratch(a) => Some(a.is_work()),
                            })
                            .chain([None])
                            .collect(),
                    }
                }
                State::AskBack if Self::must_ask(cfg, h) || h.answer.as_ref().is_some_and(|a| a.1) => {
                    let (text, err) = h.answer.clone().unwrap_or_default();
                    let mine = h.call.is_none();
                    let who = h.account.name.clone();
                    HandoffAsk {
                        id: h.id,
                        kind: AskKind::Back,
                        question: match (err, mine) {
                            (true, false) => "▌ The work turn didn't finish cleanly. Tell Claude?".into(),
                            (true, true) => format!("▌ The {who} turn didn't finish cleanly (shown above)."),
                            (false, false) => format!("▌ Return work's answer to this conversation?  ({} chars)", text.chars().count()),
                            (false, true) => format!("▌ {who} answered (shown above, {} chars). Give it to Claude here too?", text.chars().count()),
                        },
                        body: if mine {
                            String::new()
                        } else if text.trim().is_empty() {
                            "(no answer)".into()
                        } else {
                            text
                        },
                        options: if mine {
                            vec!["Give it to Claude with my next message".into(), "Give Claude only its first paragraph".into(), "Just keep it here".into()]
                        } else {
                            vec!["Return the full answer".into(), "Return only its first paragraph".into(), "Don't return it".into()]
                        },
                        sel: if mine && err {
                            2
                        } else if cfg.handoff.return_full {
                            0
                        } else {
                            1
                        },
                        tints: vec![Some(h.account.is_work()), Some(h.account.is_work()), None],
                    }
                }
                _ => continue,
            };
            let q = ask.question.clone();
            panes[at].set_ask(Some(ask));
            panes[at].s_mut().tell(Event::Notice("Handoff waiting".into(), q));
        }
    }

    /// The user answered a handoff prompt (`show`: and switch to the work tab).
    pub fn answer<T: Tab>(&mut self, cfg: &Config, panes: &mut [T], id: u64, choice: usize, show: bool) -> Vec<Open> {
        let mut open = Vec::new();
        let Some(h) = self.get(id) else { return open };
        let (from, state, n) = (h.from, h.state, h.targets.len());
        if let Some(p) = tab_by_id(panes, from)
            && p.ask().is_some_and(|a| a.id == id)
        {
            p.set_ask(None);
        }
        match state {
            State::AskOut if choice < n => open.extend(self.send(id, choice, panes, show)),
            State::AskOut => {
                let call = self.get(id).and_then(|h| h.call.clone());
                if let Some(p) = tab_by_id(panes, from) {
                    if let Some(call) = &call {
                        p.s_mut().mcp_result(call, "The user declined to send this task to the work session.", true);
                    }
                    p.s_mut().tell(Event::Note(Kind::Sys, "⇄ not sent".into()));
                    audit("declined", self.get(id).unwrap(), Some(p.s()), json!({}));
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
    fn send<T: Tab>(&mut self, id: u64, choice: usize, panes: &mut [T], show: bool) -> Option<Open> {
        let h = self.list.iter_mut().find(|h| h.id == id)?;
        let t = h.targets.get(choice)?.clone();
        let (Target::Tab(_, a, _) | Target::Folder(a, _) | Target::Scratch(a)) = &t;
        h.account = a.clone();
        if let Target::Tab(_, _, f) | Target::Folder(_, f) = &t {
            h.folder = f.clone();
        }
        let (model, topic) = h.call.as_ref().map_or((None, None), |c| (c.model.clone(), c.topic.clone()));
        // On its way: no more asking where (a tab being opened gets it in `started`).
        h.state = State::Running;
        let from = h.from;
        if let Some(p) = tab_by_id(panes, from)
            && p.ask().is_some_and(|a| a.id == id)
        {
            p.set_ask(None);
        }
        match t {
            Target::Tab(tab, ..) if panes.iter().any(|p| p.id() == tab) => {
                let files = h.call.as_ref().map(|c| c.files.clone()).unwrap_or_default();
                if files.is_empty() {
                    self.started(id, panes, tab);
                } else {
                    self.carry(id, panes, from, tab, files);
                }
                if show {
                    self.switch_to = Some(tab);
                }
                None
            }
            // (ask_tab's tab, closed meanwhile: not opened again, maybe on another computer.)
            // (Found closed by the next pump, and said back.)
            Target::Tab(tab, ..) if h.peer() => {
                h.to = Some(tab);
                None
            }
            Target::Tab(_, a, f) | Target::Folder(a, f) => {
                if show {
                    self.switch_to = Some(u64::MAX);
                }
                Some(Open { account: a, folder: Some(f), model: None, topic: None, id })
            }
            Target::Scratch(a) => Some(Open { account: a, folder: None, model, topic, id }),
        }
    }

    /// Handoff `id`'s files, from tab `from` to tab `to`, on a thread; the task follows them (see
    /// `pump`).
    fn carry<T: Tab>(&mut self, id: u64, panes: &mut [T], from: u64, to: u64, files: Vec<String>) {
        let (Some(f), Some(t)) = (panes.iter().find(|p| p.id() == from), panes.iter().find(|p| p.id() == to)) else { return };
        let (src, dst, wake) = (source(f), dest(t), f.s().waker());
        let away = !matches!((&src, &dst), (crate::share::Source::Here(_), crate::share::Dest::Here(..)));
        let to_where = t.s().title();
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        (h.state, h.to) = (State::Copying, Some(to));
        let tx = self.carried.0.clone();
        let n = files.len();
        std::thread::spawn(move || {
            let r = crate::share::carry(&src, &dst, &files).map(|put| crate::share::said(&put, away));
            let _ = tx.send((id, r));
            wake();
        });
        if let Some(p) = tab_by_id(panes, from) {
            let what = if n == 1 { "its file".to_string() } else { format!("its {n} files") };
            p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ {} {what} to “{to_where}”…", if away { "copying" } else { "handing over" })));
        }
        // Not waited on: the tab that asked goes on, and hears how it went as a message.
        if away {
            self.go_background(id, panes);
        }
    }

    /// The work tab for handoff `id` exists (tab `to`): give it the task.
    pub fn started<T: Tab>(&mut self, id: u64, panes: &mut [T], to: u64) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.to = Some(to);
        h.state = State::Running;
        let (from, task, tool, from_name, scratch, peer) = (h.from, h.task.clone(), h.call.is_some(), h.from_account.name.clone(), h.scratch(), h.peer());
        let from_where = panes.iter().position(|p| p.id() == from).map(|i| named(panes, i)).unwrap_or_default();
        let to_where = panes.iter().position(|p| p.id() == to).map(|i| named(panes, i)).unwrap_or_default();
        let asker = panes.iter().find(|p| p.id() == from).map(|p| p.s().title()).unwrap_or_default();
        if let Some(w) = tab_by_id(panes, to) {
            w.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ {} from your {from_where}; its answer goes back there", if tool { "task" } else { "message" })));
            let head = if peer {
                format!("[A task from my “{asker}” Claude Code tab, handed over via Crud-Code. Reply with the complete answer; it is returned to that tab.]")
            } else if scratch {
                "[A task handed over from another of my Claude Code conversations via Crud-Code. Reply with the complete answer; it is returned to that conversation.]".to_string()
            } else if tool {
                "[Handed over from my personal Claude Code session via Crud-Code. Reply with the complete answer; it is returned to that session.]".to_string()
            } else {
                format!("[Sent from my {from_name} Claude Code session via Crud-Code. Reply with the complete answer; it is returned to that session.]")
            };
            let files = self.get(id).map(|h| h.files_said.clone()).filter(|f| !f.is_empty()).map(|f| format!("\n\n{f}")).unwrap_or_default();
            w.s_mut().submit_tagged(&format!("{head}\n\n{task}{files}"), Vec::new(), id);
        }
        if let Some(h) = self.list.iter_mut().find(|h| h.id == id)
            && let Some(w) = panes.iter().find(|p| p.id() == to)
        {
            h.account = w.s().account.clone();
            h.folder = w.s().cwd.clone();
        }
        let h = self.get(id).unwrap();
        let background = h.call.as_ref().map(|c| c.background || h.bg);
        if let Some(p) = tab_by_id(panes, from) {
            let waits = match background {
                Some(false) => "; waiting for its answer (ctrl+b: don't wait)",
                Some(true) => "",
                None => "; waiting for its answer",
            };
            p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ sent to {to_where}{waits}")));
            p.s_mut().tell(Event::Opened(to));
            audit("sent", h, Some(p.s()), json!({}));
        }
        if background == Some(true) {
            self.go_background(id, panes);
        }
    }

    /// Claude in tab `from` stops waiting on its handoffs running (the user's Ctrl+B): each call
    /// is answered now, and its answer comes later as a message. False if none was waited on.
    pub fn background<T: Tab>(&mut self, panes: &mut [T], from: u64) -> bool {
        let ids: Vec<u64> = self.list.iter().filter(|h| h.from == from && matches!(h.state, State::Running | State::Copying) && h.call.is_some() && !h.bg).map(|h| h.id).collect();
        let mut any = false;
        for id in ids {
            any |= self.go_background(id, panes);
        }
        any
    }

    /// Handoff `id`'s call answered now: the task's on its way, its answer comes as a message.
    fn go_background<T: Tab>(&mut self, id: u64, panes: &mut [T]) -> bool {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id && matches!(h.state, State::Running | State::Copying) && !h.bg) else { return false };
        let Some(call) = h.call.clone() else { return false };
        h.bg = true;
        let (from, to) = (h.from, h.to);
        let name = to.and_then(|t| panes.iter().find(|p| p.id() == t)).map(|p| p.s().own_title());
        let copying = h.state == State::Copying;
        let text = match (call.scratch, &name) {
            _ if call.peer && copying => format!(
                "Handed over to “{}”: its files are being copied there first, then it works on it in the background. Its answer (or why the files didn't go) comes to this conversation as a message.",
                name.clone().unwrap_or_default()
            ),
            _ if call.peer => {
                format!("Handed over to “{}”: it works on it in the background, and its answer comes to this conversation as a message when it's done.", name.clone().unwrap_or_default())
            }
            (true, Some(n)) => format!("Handed over to scratch tab “{n}”: it works on it in the background, and its answer comes to this conversation as a message when it's done."),
            (true, None) => "Handed over to a new scratch tab: it works on it in the background, and its answer comes to this conversation as a message when it's done.".to_string(),
            (false, _) => "Handed over to the work session: it works on it in the background, and its answer comes to this conversation as a message when it's done.".to_string(),
        };
        let Some(p) = tab_by_id(panes, from) else { return true };
        p.s_mut().mcp_result(&call, &text, false);
        p.s_mut().tell(Event::Note(Kind::Sys, "⇄ in the background: its answer comes here as a message".into()));
        audit("background", self.get(id).unwrap(), Some(p.s()), json!({}));
        true
    }

    /// The tab for handoff `id` couldn't be opened (`why`): said back as its answer.
    pub fn failed<T: Tab>(&mut self, cfg: &Config, id: u64, panes: &mut [T], why: String) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.answer = Some((why, true));
        h.state = State::AskBack;
        self.arrived(cfg, id, panes);
        self.list.retain(|h| h.state != State::Done);
        self.show_prompts(cfg, panes);
    }

    /// The answer back to the tab that sent it: 0 all of it, 1 its first paragraph, 2 nothing. For
    /// Claude's `ask_work`, it's the tool's result; for `/send`, context for the next message.
    fn give_back<T: Tab>(&mut self, id: u64, choice: usize, panes: &mut [T]) {
        let Some(h) = self.list.iter_mut().find(|h| h.id == id) else { return };
        h.state = State::Done;
        let (text, err) = h.answer.clone().unwrap_or_default();
        let (out, what) = match choice {
            0 => (text.clone(), "the full answer"),
            1 => (summary(&text), "its first paragraph"),
            _ => (String::new(), "nothing"),
        };
        let h = self.get(id).unwrap();
        if tab_by_id(panes, h.from).is_none() {
            return;
        }
        match &h.call {
            // Claude went on meanwhile: the answer comes as a message (or, not shared, a word of
            // that with the user's next one).
            Some(call) if h.bg => {
                let name = h.to.and_then(|t| panes.iter().find(|q| q.id() == t)).map(|t| t.s().own_title());
                let whence = match (call.scratch, name) {
                    (_, Some(n)) if call.peer => format!("tab “{n}”"),
                    (true, Some(n)) => format!("scratch tab “{n}”"),
                    (true, None) => "the scratch tab".to_string(),
                    (false, _) => "the work session".to_string(),
                };
                let task: String = h.task.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
                let more = if h.task.chars().count() > 80 { "…" } else { "" };
                let Some(p) = tab_by_id(panes, h.from) else { return };
                if choice >= 2 {
                    p.queue_context(&format!("[The answer from {whence} to the task handed over in the background (“{task}{more}”) wasn't shared with you.]\n\n"));
                    p.s_mut().tell(Event::Note(Kind::Sys, "⇄ not returned; Claude hears so with your next message".into()));
                } else {
                    let how = if err { ", which didn't finish cleanly" } else { "" };
                    p.s_mut().submit(&format!("[The answer from {whence}{how}, to the task handed over in the background (“{task}{more}”)]\n\n{out}"), Vec::new());
                    p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ {what} from {whence} came back ({} chars)", out.chars().count())));
                }
            }
            Some(call) => {
                let (mut body, is_err) = if choice >= 2 { ("The user chose not to share the work session's answer.".to_string(), true) } else { (out.clone(), err) };
                // A scratch tab's, under its name: what `tab` takes to go on there.
                if call.scratch
                    && let Some(t) = h.to.and_then(|t| panes.iter().find(|q| q.id() == t))
                {
                    body = format!("[Scratch tab “{}”]\n\n{body}", t.s().own_title());
                }
                let peer = h.to.and_then(|t| panes.iter().find(|q| q.id() == t)).map(|t| t.s().title()).filter(|_| call.peer);
                let Some(p) = tab_by_id(panes, h.from) else { return };
                p.s_mut().mcp_result(call, &body, is_err);
                let whence = match &peer {
                    Some(n) => format!("“{n}”"),
                    None if call.scratch => "the scratch tab".into(),
                    None => "work".into(),
                };
                p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ returned {what} from {whence} ({} chars)", if choice >= 2 { 0 } else { out.chars().count() })));
            }
            None if choice < 2 => {
                let (who, task) = (h.account.name.clone(), h.task.clone());
                let Some(p) = tab_by_id(panes, h.from) else { return };
                p.queue_context(&format!("[The answer from my {who} Claude Code session to \"{task}\"]\n{out}\n\n"));
                p.s_mut().tell(Event::Note(Kind::Sys, format!("⇄ Claude gets {what} with your next message")));
            }
            None => {
                if let Some(p) = tab_by_id(panes, h.from) {
                    p.s_mut().tell(Event::Note(Kind::Sys, "⇄ kept here only; Claude doesn't see it".into()));
                }
            }
        }
        let Some(p) = panes.iter().find(|p| p.id() == h.from) else { return };
        audit("returned", h, Some(p.s()), json!({"returned": what, "text": if choice >= 2 { String::new() } else { out.clone() }}));
    }
}

/// What `/send @…` can name from tab `from`, for its menu: the accounts, then the other tabs by
/// number.
pub fn peers(cfg: &Config, panes: &[Pane], from: u64) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for a in &cfg.accounts {
        let n = panes.iter().filter(|p| p.id != from && p.s.account.name == a.name).count();
        let open = match n {
            0 => "no other tab open".to_string(),
            1 => "1 tab open".to_string(),
            n => format!("{n} tabs open, you'll pick"),
        };
        v.push((format!("@{}", a.name), format!("{} account · {open}", if a.is_work() { "work" } else { "personal" })));
    }
    for (i, p) in panes.iter().enumerate().filter(|(_, p)| p.id != from) {
        v.push((format!("@{}", i + 1), format!("tab {} · {} · {}", i + 1, p.s.account.name, p.s.title())));
    }
    v
}

/// True if handoffs are possible at all: on, and a work account to hand to.
pub fn available(cfg: &Config) -> bool {
    cfg.handoff.enabled && cfg.accounts.iter().any(|a| a.is_work())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn tab(name: &str, work: bool, cwd: &str) -> Pane {
        let a = Account { name: name.into(), config_dir: Some("/nonexistent".into()), work };
        Pane::bare(Session::new(a, cwd.into(), "true".into(), std::sync::Arc::new(|| {})), std::sync::Arc::new(|| {}))
    }

    fn names(v: &[Target], panes: &[Pane]) -> Vec<String> {
        v.iter()
            .map(|t| match t {
                Target::Tab(id, a, _) => format!("{} tab {}", a.name, panes.iter().position(|p| p.id == *id).unwrap() + 1),
                Target::Folder(a, f) => format!("{} in {}", a.name, f.display()),
                Target::Scratch(a) => format!("{} scratch", a.name),
            })
            .collect()
    }

    #[test]
    fn send_goes_anywhere_but_claude_only_to_work() {
        let dir = std::env::temp_dir().join(format!("crud-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mapped = dir.join("acme");
        std::fs::create_dir_all(&mapped).unwrap();
        let path = dir.join("config.json");
        let body = json!({"accounts": {"personal": {}, "work": {}, "side": {"role": "personal"}}, "folders": {mapped.to_string_lossy(): "work"}});
        std::fs::write(&path, body.to_string()).unwrap();
        let cfg = Config::load_from(&path);
        let panes = vec![tab("personal", false, "/tmp"), tab("work", true, "/tmp"), tab("personal", false, "/"), tab("side", false, "/tmp")];
        let ids: Vec<u64> = panes.iter().map(|p| p.id).collect();
        let user = |from: usize, only: Option<&str>| Handoffs::targets(&cfg, &panes, &[], Who::User { from: ids[from], only }).map(|(v, _)| names(&v, &panes));
        let acme = format!("work in {}", mapped.display());
        // From a work tab: every other tab, any account, and the mapped folder; never itself.
        assert_eq!(user(1, None).unwrap(), vec!["personal tab 1".to_string(), "personal tab 3".into(), "side tab 4".into(), acme.clone()]);
        // Narrowed: by account name, by kind, by tab number.
        assert_eq!(user(0, Some("personal")).unwrap(), vec!["personal tab 3"]);
        assert_eq!(user(1, Some("side")).unwrap(), vec!["side tab 4"]);
        assert_eq!(user(0, Some("work")).unwrap(), vec!["work tab 2".to_string(), acme.clone()]);
        assert_eq!(user(0, Some("4")).unwrap(), vec!["side tab 4"]);
        // Nowhere to go: said plainly.
        assert!(user(0, Some("1")).unwrap_err().contains("no other tab 1"));
        assert!(user(3, Some("side")).unwrap_err().contains("No other side tab"));
        // Claude's ask_work still only reaches work, from wherever.
        let tool = Handoffs::targets(&cfg, &panes, &[], Who::Tool(None)).map(|(v, _)| names(&v, &panes)).unwrap();
        assert_eq!(tool, vec!["work tab 2".to_string(), acme, "work scratch".into()]);
        // A folder it names: any work may have, never a personal one.
        let named = |f: &Path| Handoffs::targets(&cfg, &panes, &[], Who::Tool(Some(&f.to_string_lossy()))).map(|(v, i)| names(&v, &panes)[i].clone());
        assert_eq!(named(&dir).unwrap(), format!("work in {}", dir.display()));
        assert!(named(&crate::config::home()).unwrap_err().contains("the personal account's Claude folder"));
        assert!(named(Path::new("/nonexistent-crud")).is_err());
        // With nothing open: a scratch tab.
        let none = Handoffs::targets::<Pane>(&cfg, &[], &[], Who::Tool(None)).map(|(v, _)| names(&v, &[])).unwrap();
        assert_eq!(none, vec![format!("work in {}", mapped.display()), "work scratch".into()]);
        // The @ menu: the accounts, then the other tabs.
        let peers: Vec<String> = peers(&cfg, &panes, ids[0]).into_iter().map(|(n, _)| n).collect();
        assert_eq!(peers, vec!["@personal", "@side", "@work", "@2", "@3", "@4"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scratch_tab_is_opened_on_the_same_account_and_its_whole_answer_comes_back() {
        let cfg = Config::load_from(std::path::Path::new("/nonexistent/config.json"));
        let mut panes = vec![tab("work", true, "/tmp")];
        panes[0].s.sink = Some(Vec::new());
        let call = McpCall {
            request_id: "r9".into(),
            rpc_id: json!(7),
            task: "find out".into(),
            folder: None,
            scratch: true,
            model: Some("haiku".into()),
            topic: Some("finding out".into()),
            tab: None,
            engine: 0,
            background: false,
            ..Default::default()
        };
        panes[0].s.mcp_calls.push(call);
        let mut h = Handoffs::new();
        // Sent now, nothing asked: a new scratch tab on the asking tab's account and its model.
        let open = h.pump(&cfg, &mut panes, &[]);
        assert_eq!(open.len(), 1);
        let o = &open[0];
        assert!(o.folder.is_none() && o.account.name == "work" && o.model.as_deref() == Some("haiku") && o.topic.as_deref() == Some("finding out"));
        assert!(panes[0].handoff.is_none(), "no prompt");
        let id = o.id;
        panes.push(tab("work", true, "/tmp/scratch"));
        let to = panes[1].id;
        h.started(id, &mut panes, to);
        assert!(matches!(panes[0].s.events.as_slice(), [(crate::ipc::Event::Opened(t), false)] if *t == to), "the asking tab's told it's open");
        panes[0].s.events.clear();
        // It waits for the user: the tab that asked says so, once (it shows it if it's in front).
        let perm = crate::protocol::PermissionRequest { request_id: "p1".into(), tool: "Bash".into(), input: json!({}), description: String::new(), suggestions: Vec::new(), agent: None };
        panes[1].s.perm = Some(perm);
        h.pump(&cfg, &mut panes, &[]);
        h.pump(&cfg, &mut panes, &[]);
        assert!(matches!(panes[0].s.events.as_slice(), [(crate::ipc::Event::Waiting(t), false)] if *t == to));
        assert_eq!(panes[0].s.blocks.iter().filter(|b| b.text == "⇄ “scratch” is waiting for you").count(), 1);
        panes[1].s.perm = None;
        // It finished, not cleanly: back whole as it is, with no prompt in between.
        panes[1].s.tagged_done.push((id, "half of it\n\nand the rest".into(), true));
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].handoff.is_none());
        let sent = panes[0].s.sink.take().unwrap();
        let r = &sent.last().unwrap()["response"]["response"]["mcp_response"];
        assert_eq!((r["id"].clone(), r["result"]["isError"].clone()), (json!(7), json!(true)));
        assert_eq!(r["result"]["content"][0]["text"], "[Scratch tab “scratch”]\n\nhalf of it\n\nand the rest");
        assert!(h.list.is_empty());
    }

    #[test]
    fn a_handoff_dies_with_the_engine_that_asked() {
        let dir = std::env::temp_dir().join(format!("crud-handoff-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, json!({"accounts": {"personal": {}, "work": {}}}).to_string()).unwrap();
        let cfg = Config::load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        let mut panes = vec![tab("personal", false, "/tmp"), tab("work", true, "/tmp")];
        panes[0].s.sink = Some(Vec::new());
        let call = McpCall {
            request_id: "r1".into(),
            rpc_id: json!(1),
            task: "look".into(),
            folder: None,
            scratch: false,
            model: None,
            topic: None,
            tab: None,
            engine: 0,
            background: false,
            ..Default::default()
        };
        panes[0].s.mcp_calls.push(call);
        let mut h = Handoffs::new();
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].handoff.as_ref().is_some_and(|a| a.kind == AskKind::Out), "asked where to");
        let id = h.list[0].id;
        assert!(h.asking(id, AskKind::Out) && !h.asking(id, AskKind::Back) && !h.asking(id + 1, AskKind::Out));
        // Its engine started again (the call's gone with the old one): the question goes, said.
        panes[0].s.engine_gen += 1;
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].handoff.is_none() && h.list.is_empty() && !h.asking(id, AskKind::Out));
        assert!(panes[0].s.blocks.iter().any(|b| b.text.starts_with("⇄ handoff cancelled (the engine started again)")));
        // One called by the engine running now goes on.
        let call = McpCall {
            request_id: "r2".into(),
            rpc_id: json!(2),
            task: "look".into(),
            folder: None,
            scratch: false,
            model: None,
            topic: None,
            tab: None,
            engine: 1,
            background: false,
            ..Default::default()
        };
        panes[0].s.mcp_calls.push(call);
        h.pump(&cfg, &mut panes, &[]);
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].handoff.is_some() && h.list.len() == 1);
    }

    /// What tab `p`'s engine was last sent, and every user message it was sent.
    fn sent(p: &Pane) -> (Value, Vec<String>) {
        let sink = p.s.sink.as_ref().unwrap();
        let users = sink.iter().filter(|v| v["type"] == "user").map(|v| v["message"]["content"].to_string()).collect();
        (sink.last().cloned().unwrap_or_default(), users)
    }

    fn result(v: &Value) -> (String, bool) {
        let r = &v["response"]["response"]["mcp_response"]["result"];
        (r["content"][0]["text"].as_str().unwrap_or("").to_string(), r["isError"] == true)
    }

    #[test]
    fn a_handoff_in_the_background_answers_at_once_and_its_answer_comes_as_a_message() {
        let cfg = Config::load_from(Path::new("/nonexistent/config.json"));
        let mut panes = vec![tab("personal", false, "/tmp")];
        (panes[0].s.sink, panes[0].s.alive) = (Some(Vec::new()), true);
        let call = McpCall {
            request_id: "r1".into(),
            rpc_id: json!(5),
            task: "survey the disks".into(),
            folder: None,
            scratch: true,
            model: None,
            topic: Some("Survey".into()),
            tab: None,
            engine: 0,
            background: true,
            ..Default::default()
        };
        panes[0].s.mcp_calls.push(call);
        let mut h = Handoffs::new();
        let id = h.pump(&cfg, &mut panes, &[])[0].id;
        // Not answered before it's handed over.
        assert!(panes[0].s.sink.as_ref().unwrap().is_empty());
        panes.push(tab("personal", false, "/tmp/scratch"));
        (panes[1].s.scratch, panes[1].s.topic) = (true, Some("Survey".into()));
        let to = panes[1].id;
        h.started(id, &mut panes, to);
        let (last, _) = sent(&panes[0]);
        assert_eq!(result(&last), ("Handed over to scratch tab “Survey”: it works on it in the background, and its answer comes to this conversation as a message when it's done.".into(), false));
        assert!(panes[0].s.blocks.iter().any(|b| b.text == "⇄ sent to personal · Survey, tab 2"), "no wait said");
        // Claude's turn ends (or is interrupted) meanwhile: the task goes on.
        panes[0].s.mcp_cancelled.push(json!(5));
        h.pump(&cfg, &mut panes, &[]);
        assert_eq!(h.list.len(), 1);
        // Done: its answer comes as a message (a turn of its own).
        panes[1].s.tagged_done.push((id, "two disks, both fine".into(), false));
        h.pump(&cfg, &mut panes, &[]);
        assert!(h.list.is_empty());
        let (_, users) = sent(&panes[0]);
        assert_eq!(users.len(), 1);
        assert!(users[0].contains("[The answer from scratch tab “Survey”, to the task handed over in the background (“survey the disks”)]") && users[0].contains("two disks, both fine"), "{users:?}");
        assert!(panes[0].s.busy && panes[0].s.blocks.iter().any(|b| b.text == "⇄ the full answer from scratch tab “Survey” came back (20 chars)"));
        assert!(!panes[0].s.blocks.iter().any(|b| b.text.starts_with("⇄ handoff cancelled")));
    }

    #[test]
    fn a_handoff_waited_on_goes_to_the_background_when_the_user_says() {
        let dir = std::env::temp_dir().join(format!("crud-handoff-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, json!({"accounts": {"personal": {}, "work": {}}}).to_string()).unwrap();
        let cfg = Config::load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        let mut panes = vec![tab("personal", false, "/tmp"), tab("work", true, "/tmp")];
        (panes[0].s.sink, panes[0].s.alive) = (Some(Vec::new()), true);
        let (from, to) = (panes[0].id, panes[1].id);
        let mut h = Handoffs::new();
        let call = |rpc: u64| McpCall {
            request_id: format!("r{rpc}"),
            rpc_id: json!(rpc),
            task: "check the build\n\nand the tests".into(),
            folder: None,
            scratch: false,
            model: None,
            topic: None,
            tab: None,
            engine: 0,
            background: false,
            ..Default::default()
        };
        // Asked, sent (the user approves), and waited on.
        panes[0].s.mcp_calls.push(call(1));
        h.pump(&cfg, &mut panes, &[]);
        let id = panes[0].handoff.as_ref().unwrap().id;
        h.answer(&cfg, &mut panes, id, 0, false);
        assert!(panes[0].s.blocks.iter().any(|b| b.text.ends_with("waiting for its answer (ctrl+b: don't wait)")));
        assert!(panes[0].s.sink.as_ref().unwrap().is_empty());
        // Ctrl+B: answered now; a second does nothing.
        assert!(h.background(&mut panes, from));
        assert_eq!(result(&sent(&panes[0]).0).0, "Handed over to the work session: it works on it in the background, and its answer comes to this conversation as a message when it's done.");
        assert!(!h.background(&mut panes, from));
        // Work's answer is approved first, then comes as a message: its first paragraph, as picked.
        panes[1].s.tagged_done.push((id, "it builds\n\nall 12 tests pass".into(), false));
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].handoff.as_ref().is_some_and(|a| a.kind == AskKind::Back));
        h.answer(&cfg, &mut panes, id, 1, false);
        let (_, users) = sent(&panes[0]);
        assert!(
            users.len() == 1
                && users[0].contains("[The answer from the work session, to the task handed over in the background (“check the build and the tests”)]")
                && users[0].contains("it builds")
                && !users[0].contains("12 tests"),
            "{users:?}"
        );
        // Another, not shared: nothing starts; Claude hears so with the user's next message.
        panes[0].s.busy = false;
        panes[0].s.mcp_calls.push(call(2));
        h.pump(&cfg, &mut panes, &[]);
        let id = panes[0].handoff.as_ref().unwrap().id;
        h.answer(&cfg, &mut panes, id, 0, false);
        h.background(&mut panes, from);
        panes[1].s.tagged_done.push((id, "secret".into(), false));
        h.pump(&cfg, &mut panes, &[]);
        h.answer(&cfg, &mut panes, id, 2, false);
        assert_eq!(sent(&panes[0]).1.len(), 1);
        assert!(panes[0].bash_ctx.contains("wasn't shared with you") && !panes[0].bash_ctx.contains("secret"));
        assert!(h.list.is_empty() && panes[1].id == to);
    }

    #[test]
    fn more_goes_on_in_a_scratch_tab_named() {
        let cfg = Config::load_from(std::path::Path::new("/nonexistent/config.json"));
        let mut panes = vec![tab("personal", false, "/tmp"), tab("personal", false, "/tmp/s1"), tab("work", true, "/tmp/s2")];
        panes[0].s.sink = Some(Vec::new());
        (panes[1].s.scratch, panes[1].s.topic) = (true, Some("Disk survey".into()));
        (panes[2].s.scratch, panes[2].s.topic) = (true, Some("Work survey".into()));
        let call = |tab: &str| McpCall {
            request_id: "r1".into(),
            rpc_id: json!(3),
            task: "and the logs".into(),
            folder: None,
            scratch: true,
            model: None,
            topic: Some("logs".into()),
            tab: Some(tab.into()),
            engine: 0,
            background: false,
            ..Default::default()
        };
        let mut h = Handoffs::new();
        // Named (in any case): the task goes on there, no new tab.
        panes[0].s.mcp_calls.push(call("disk SURVEY"));
        assert!(h.pump(&cfg, &mut panes, &[]).is_empty());
        let id = h.list[0].id;
        assert_eq!(h.list[0].to, Some(panes[1].id));
        assert!(panes[1].s.blocks.iter().any(|b| b.kind == Kind::User && b.text.ends_with("and the logs")));
        panes[1].s.tagged_done.push((id, "found them".into(), false));
        h.pump(&cfg, &mut panes, &[]);
        let r = |panes: &mut Vec<Pane>| panes[0].s.sink.as_ref().unwrap().last().unwrap()["response"]["response"]["mcp_response"]["result"].clone();
        assert_eq!(r(&mut panes)["content"][0]["text"], "[Scratch tab “Disk survey”]\n\nfound them");
        // Another account's, or one not open: refused, naming those that are.
        panes[0].s.mcp_calls.push(call("Work survey"));
        assert!(h.pump(&cfg, &mut panes, &[]).is_empty() && h.list.is_empty());
        assert_eq!(r(&mut panes)["isError"], json!(true));
        assert_eq!(r(&mut panes)["content"][0]["text"], "No scratch tab named “Work survey” is open. Open ones: “Disk survey”.");
    }

    #[test]
    fn summary_takes_the_first_paragraph() {
        assert_eq!(summary("one\ntwo\n\nthree"), "one\ntwo");
        let long = "x".repeat(500);
        assert_eq!(summary(&long).chars().count(), 398);
    }

    #[test]
    fn ask_tab_goes_to_the_tab_named_and_its_answer_comes_straight_back() {
        let cfg = Config::load_from(Path::new("/nonexistent/config.json"));
        let mut panes = vec![tab("personal", false, "/tmp/crud-edit"), tab("personal", false, "/tmp/teams-sdl-cef"), tab("work", true, "/tmp/acme")];
        for p in &mut panes {
            (p.s.sink, p.s.alive) = (Some(Vec::new()), true);
        }
        panes[1].s.remote_name = Some("Arch-AMD".into());
        let call = |tab: &str, files: Vec<String>| McpCall { request_id: "r1".into(), rpc_id: json!(4), task: "read the log".into(), tab: Some(tab.into()), peer: true, files, ..Default::default() };
        let mut h = Handoffs::new();
        // Not another account's, nor a name that's not open: said back, naming the open ones.
        panes[0].s.mcp_calls.push(call("acme", Vec::new()));
        h.pump(&cfg, &mut panes, &[]);
        assert_eq!(result(&sent(&panes[0]).0), ("No tab named “acme” is open on this account. Open ones: “teams-sdl-cef@Arch-AMD”.".into(), true));
        // By its name, as the sidebar shows it, or with its computer.
        for name in ["TEAMS-sdl-cef", "teams-sdl-cef@arch-amd"] {
            panes[0].s.mcp_calls.push(call(name, Vec::new()));
            assert!(h.pump(&cfg, &mut panes, &[]).is_empty(), "no tab opened");
            let id = h.list[0].id;
            let (_, users) = sent(&panes[1]);
            assert!(users.last().unwrap().contains("[A task from my “crud-edit” Claude Code tab, handed over via Crud-Code."), "{users:?}");
            assert!(panes[0].s.blocks.iter().any(|b| b.text.starts_with("⇄ sent to personal · teams-sdl-cef@Arch-AMD, tab 2; waiting")));
            // Its answer, whole, as the result (no question in between).
            panes[1].s.tagged_done.push((id, "it's a TLS error\n\nat 13:29".into(), false));
            h.pump(&cfg, &mut panes, &[]);
            assert!(panes[0].handoff.is_none() && h.list.is_empty());
            assert_eq!(result(&sent(&panes[0]).0), ("it's a TLS error\n\nat 13:29".into(), false));
        }
        // Two of that name: said which.
        panes[2].s.account = panes[0].s.account.clone();
        panes[2].s.cwd = "/srv/teams-sdl-cef".into();
        panes[0].s.mcp_calls.push(call("teams-sdl-cef", Vec::new()));
        h.pump(&cfg, &mut panes, &[]);
        assert_eq!(result(&sent(&panes[0]).0), ("2 open tabs are named “teams-sdl-cef”: “teams-sdl-cef@Arch-AMD”, “teams-sdl-cef”. Name one as name@computer.".into(), true));
        // One waiting on a handoff of its own (maybe this one's) would wait for ever.
        let mut asking = crate::session::Block::new(Kind::Tool, "mcp__crud__ask_tab");
        (asking.tool, asking.tool_use_id) = (Some("mcp__crud__ask_tab".into()), Some("t1".into()));
        panes[1].s.blocks.push(asking);
        panes[0].s.mcp_calls.push(call("teams-sdl-cef@Arch-AMD", Vec::new()));
        h.pump(&cfg, &mut panes, &[]);
        assert_eq!(result(&sent(&panes[0]).0), ("“teams-sdl-cef@Arch-AMD” is waiting on a handoff of its own: ask again when it's done.".into(), true));
    }

    #[test]
    fn ask_tabs_files_go_first_and_the_task_says_where_they_are() {
        let cfg = Config::load_from(Path::new("/nonexistent/config.json"));
        let dir = std::env::temp_dir().join(format!("crud-ask-tab-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (here, there) = (dir.join("crud-edit"), dir.join("teams"));
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(here.join("net.log"), "x".repeat(3000)).unwrap();
        let mut panes = vec![tab("personal", false, &here.to_string_lossy()), tab("personal", false, &there.to_string_lossy())];
        for p in &mut panes {
            (p.s.sink, p.s.alive) = (Some(Vec::new()), true);
        }
        // The tab it goes to doesn't see the file (its sandbox): it's put in its inbox.
        panes[1].s.sandbox =
            Some(crate::sandbox::Policy { kind: crate::sandbox::Kind::Hide, rw: Vec::new(), ro: Vec::new(), hide: vec![here.clone()], gpg: None, home: None, shared: Default::default() });
        let file = here.join("net.log").to_string_lossy().into_owned();
        let call = |files: Vec<String>| McpCall { request_id: "r1".into(), rpc_id: json!(4), task: "read it".into(), tab: Some("teams".into()), peer: true, files, ..Default::default() };
        panes[0].s.mcp_calls.push(call(vec![file.clone()]));
        let mut h = Handoffs::new();
        h.pump(&cfg, &mut panes, &[]);
        assert!(panes[0].s.blocks.iter().any(|b| b.text == "⇄ handing over its file to “teams”…"));
        assert!(sent(&panes[1]).1.is_empty(), "the task waits for its file");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while sent(&panes[1]).1.is_empty() {
            assert!(std::time::Instant::now() < until, "the file never went");
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.pump(&cfg, &mut panes, &[]);
        }
        let inbox = there.join(crate::share::INBOX).join("net.log");
        assert_eq!(std::fs::read_to_string(&inbox).unwrap().len(), 3000);
        let task = sent(&panes[1]).1.pop().unwrap();
        assert!(task.contains(&format!("read it\\n\\nFiles sent with it:\\n- {} (3 KB)", inbox.display())), "{task}");
        // One that isn't there: nothing goes, and Claude's told why.
        let id = h.list[0].id;
        panes[1].s.tagged_done.push((id, "ok".into(), false));
        h.pump(&cfg, &mut panes, &[]);
        panes[0].s.mcp_calls.push(call(vec![format!("{file}-gone")]));
        h.pump(&cfg, &mut panes, &[]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !h.list.is_empty() {
            assert!(std::time::Instant::now() < until, "never said back");
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.pump(&cfg, &mut panes, &[]);
        }
        assert_eq!(result(&sent(&panes[0]).0), (format!("The files didn't go, so neither did the task: {file}-gone: not found"), true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
