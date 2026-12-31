//! A session: one tab's conversation, its engine and everything the engine has told us.
//!
//! All the per-conversation state the C version kept in globals lives here, so any number of
//! sessions (on any account) run side by side. The session turns protocol messages into
//! transcript blocks and status; the view draws it; nothing here knows about the window.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use serde_json::Value;

use crate::agents::Relay;
use crate::config::Account;
use crate::engine::{Engine, Ev, SpawnOpts, Waker};
pub use crate::ipc::Event;
use crate::protocol::{self, Image, InitReply, Msg, PermissionRequest, Window};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    User,
    Assistant,
    Thinking,
    Tool,
    Result,
    /// Crud-Code's own notes (model changed, engine restarted, …).
    Sys,
    Error,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub kind: Kind,
    pub text: String,
    /// The tool use it belongs to (tool blocks and their results).
    pub tool_use_id: Option<String>,
    pub tool: Option<String>,
    /// The tool's input (tool blocks), for the view to render (diffs, checklists, …).
    pub input: Option<Value>,
    /// Set when a subagent did it: the subagent's Task tool use.
    pub parent: Option<String>,
    pub is_error: bool,
    /// A user message typed while a turn was running, not sent yet.
    pub queued: bool,
    /// Edit calls: the file line where `old_string` starts, read when the call arrived (before
    /// the edit lands), so the diff shows real line numbers.
    pub line: Option<i64>,
    /// A prompt's message id (ours when typed here; the transcript's when resumed): what a rewind
    /// names.
    pub uuid: Option<String>,
    /// Pictures: a tool's (a Read of an image, a screenshot) or those attached to a prompt; for
    /// files shown (show_files), the files'.
    pub pics: Vec<crate::pics::Pic>,
    /// Files shown, as browsed: the folder, its folders, how far along.
    pub browse: Option<Box<crate::browse::Browse>>,
    /// What a display tool's result shows besides text (a log's problems, …).
    pub panel: Option<std::sync::Arc<crate::panel::Panel>>,
    /// When it arrived (unix seconds; the transcript's time when resumed), for
    /// showMessageTimestamps.
    pub at: Option<i64>,
}

impl Block {
    pub fn new(kind: Kind, text: impl Into<String>) -> Block {
        Block {
            kind,
            text: text.into(),
            tool_use_id: None,
            tool: None,
            input: None,
            parent: None,
            is_error: false,
            queued: false,
            line: None,
            uuid: None,
            pics: Vec::new(),
            browse: None,
            panel: None,
            at: None,
        }
    }
}

/// "12.0s", "3m 5s", "1h 2m".
pub fn human_secs(s: f64) -> String {
    let s = s.max(0.0);
    if s < 60.0 {
        format!("{s:.1}s")
    } else if s < 3600.0 {
        format!("{}m {}s", (s / 60.0) as u64, (s % 60.0) as u64)
    } else {
        format!("{}h {}m", (s / 3600.0) as u64, ((s % 3600.0) / 60.0) as u64)
    }
}

/// The first line of a reply, short enough for a notification.
fn first_line(t: &str) -> String {
    let l = t.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").trim_start_matches(['#', '*', '-', '>', ' ']);
    if l.chars().count() > 140 { format!("{}…", l.chars().take(139).collect::<String>()) } else { l.to_string() }
}

/// A conversation running in another program, as a tab follows it.
pub struct Watch {
    pub pid: u32,
    /// Where: "in a terminal", "in another program".
    pub what: String,
    /// What the thread reading its transcript brings (a window's tab, or a host's).
    rx: Option<std::sync::mpsc::Receiver<Followed>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A host tab's window: what the lines its host sends make.
    follower: Option<crate::history::Follower>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What following a transcript brings.
enum Followed {
    /// All it holds, as it begins.
    Whole(Vec<Block>),
    /// What was added since.
    Blocks(Vec<Block>),
    /// What was added, as its lines (each with where it starts), for a host's windows.
    Lines(Vec<(u64, Vec<u8>)>),
    /// The program running it ended.
    Ended,
}

/// How often a transcript followed is looked at again.
const FOLLOW_EVERY: std::time::Duration = std::time::Duration::from_millis(300);

/// Follow the transcript at `path` (from byte `from`, else from its start, read whole first)
/// while process `pid` runs: what it makes, or its lines (`lines_only`), down `tx`.
fn follow(path: &std::path::Path, from: Option<u64>, lines_only: bool, pid: u32, stop: &std::sync::atomic::AtomicBool, tx: &std::sync::mpsc::Sender<Followed>, wake: &Waker) {
    use std::sync::atomic::Ordering;
    let send = |f: Followed| {
        let ok = tx.send(f).is_ok();
        wake();
        ok
    };
    let (mut follower, mut at) = match from {
        Some(at) => (None, at),
        None if lines_only => (None, std::fs::metadata(path).map_or(0, |m| m.len())),
        None => {
            let (blocks, f) = crate::history::Follower::start(path);
            let at = f.at;
            if !send(Followed::Whole(blocks)) {
                return;
            }
            (Some(f), at)
        }
    };
    loop {
        // (Its last lines once it has ended too.)
        let running = crate::running::running(pid);
        let lines = crate::history::Follower::read_new(path, at, 4 << 20);
        if let Some((last, line)) = lines.last() {
            at = last + line.len() as u64 + 1;
            let f = match follower.as_mut() {
                Some(f) => Followed::Blocks(f.take(&lines)),
                None => Followed::Lines(lines),
            };
            if !send(f) {
                return;
            }
        }
        if !running {
            send(Followed::Ended);
            return;
        }
        std::thread::sleep(FOLLOW_EVERY);
        if stop.load(Ordering::Relaxed) {
            return;
        }
    }
}

/// A permission request in the footer.
fn ask_word(p: &PermissionRequest) -> &'static str {
    match p.tool.as_str() {
        "ExitPlanMode" => "plan ready",
        "AskUserQuestion" => "question for you",
        _ => "permission?",
    }
}

/// A permission request as a notification: what Claude (or its agent `who`) wants to do.
fn perm_notice(p: &protocol::PermissionRequest, who: Option<&str>) -> (String, String) {
    let get = |k: &str| p.input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (title, line) = match p.tool.as_str() {
        "AskUserQuestion" => {
            let q = p.input.get("questions").and_then(Value::as_array).and_then(|a| a.first()).and_then(|q| q.get("question")).and_then(Value::as_str).unwrap_or("");
            ("Claude is asking".into(), first_line(q))
        }
        "ExitPlanMode" => ("Plan ready".into(), "Review the plan, then say go or keep planning.".into()),
        tool => {
            let what = if !p.description.is_empty() {
                p.description.clone()
            } else if !get("command").is_empty() {
                format!("$ {}", get("command"))
            } else {
                get("file_path")
            };
            (format!("Allow {tool}?"), first_line(&what))
        }
    };
    (who.map(|w| format!("{w}: ")).unwrap_or_default() + &title, line)
}

/// The permission modes Shift+Tab cycles through; auto only where the model supports it, bypass
/// never (only a tab started in it has it).
pub const MODES: [&str; 4] = ["default", "acceptEdits", "plan", "auto"];

pub fn mode_label(m: &str) -> &'static str {
    match m {
        "acceptEdits" => "accept edits on",
        "plan" => "plan mode on",
        "bypassPermissions" => "bypass permissions on",
        "auto" => "auto mode on",
        "dontAsk" => "don't ask (allowed rules only)",
        "" => "account default",
        _ => "ask each time",
    }
}

/// The in-process MCP server Crud-Code gives personal engines (its tools are `mcp__crud__*`).
pub const HANDOFF_SERVER: &str = "crud";

/// A display tool's call being worked on off the window's thread (a log read, …): answered when
/// it's done.
struct ToolJob {
    request_id: String,
    rpc_id: Value,
    key: String,
    rx: std::sync::mpsc::Receiver<crate::panel::Done>,
    /// Typed as a command (Session::show_here): its result block's id; nothing goes to Claude.
    here: Option<String>,
}

/// The display tools whose panels are worked out (off the window's thread).
const PANEL_TOOLS: [&str; 15] = [
    "show_sanitizer",
    "show_problems",
    "show_bench",
    "show_processes",
    "show_table",
    "show_github",
    "show_packages",
    "show_system",
    "show_network",
    "show_json",
    "show_profile",
    "local_docs",
    crate::manpage::TOOL,
    crate::codemap::NAME,
    crate::codemap::MAP_COMMAND,
];

type Work = Box<dyn FnOnce() -> crate::panel::Done + Send>;

/// Project memory's card for a hook: made (or nothing to say), or Err if not in time.
type CardMade = Result<Option<String>, ()>;

/// A host's tab: what's typed asked of its host (which shares the panel as Claude's are).
fn asked(a: crate::host::Asker, q: Value) -> Work {
    Box::new(move || match a.ask(q) {
        Ok(_) => crate::panel::Done { text: String::new(), is_error: false, panel: None },
        Err(e) => crate::panel::Done { text: e, is_error: true, panel: None },
    })
}

/// A call to the `ask_work` tool, waiting on the window: approval, then a work tab's answer; or
/// to `ask_scratch` (`scratch`), a new scratch tab's answer.
#[derive(Clone, Debug, Default)]
pub struct McpCall {
    pub request_id: String,
    pub rpc_id: Value,
    pub task: String,
    pub folder: Option<String>,
    pub scratch: bool,
    /// ask_scratch's model for the scratch tab (else the account's).
    pub model: Option<String>,
    /// ask_scratch's topic: the scratch tab's name.
    pub topic: Option<String>,
    /// ask_scratch's tab: an open scratch tab's name, to go on in its conversation.
    pub tab: Option<String>,
    /// The engine that called it (`Session::engine_gen`): a later one can't take its answer.
    pub engine: u64,
    /// Answered at once (the task handed over); its answer comes later as a message.
    pub background: bool,
    /// ask_tab's: to the open tab `tab` names, here or on another computer.
    pub peer: bool,
    /// ask_tab's files, as paths where the asking tab runs.
    pub files: Vec<String>,
    /// A host's tab's call that the host handed to this window (a tab it doesn't have): answered
    /// through the host.
    pub relayed: bool,
}

/// Crud-Code's own tools: what it can do and how it stands (answered by the window, or a host for
/// its tabs), and a scratch tab's answer (handed over where the tab runs).
pub const ABOUT_TOOL: &str = "crud_code";
pub const SCRATCH_TOOL: &str = "ask_scratch";
pub const TAB_TOOL: &str = "ask_tab";

fn ask_tab_tool() -> Value {
    serde_json::json!({
        "name": TAB_TOOL,
        "description": "Hand a task or a question to another open tab of this account, on this computer or on another computer's host, by its name as the sidebar shows it: its Claude works on it there, with what it has and knows, and its answer comes back as the result. Use it when the user asks you to give something to, or ask something of, another of their tabs. It can't see this conversation: put everything it needs in task. Files (logs, captures, builds) go with it in files: on another computer they're copied into its folder's .crud-inbox, and it's told where.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tab": {"type": "string", "description": "The tab's name, as the sidebar shows it (name@computer for one on another computer, when two have the same name)."},
                "task": {"type": "string", "description": "The complete, self-contained request."},
                "files": {"type": "array", "items": {"type": "string"}, "description": "Absolute paths of files here to send with it."},
                "background": {"type": "boolean", "description": "true: don't wait. The call returns once the task is handed over, and the answer comes to this conversation later as a message. Left out: wait for the answer."}
            },
            "required": ["tab", "task"]
        }
    })
}

fn about_tool() -> Value {
    serde_json::json!({
        "name": ABOUT_TOOL,
        "description": "What Crud-Code (the app this conversation runs in) can do, or how it stands. Use it when the user asks about Crud-Code itself: how to do something in it, or why something in it isn't working (an account, a sandbox, another computer that won't connect, a tool that's off).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "view": {"type": "string", "enum": ["features", "status"], "description": "features: its keys, commands, settings pages and built-in tools; status: its version, accounts, this tab, the other computers and why one can't connect, tools switched off."}
            },
            "required": ["view"]
        }
    })
}

fn ask_scratch_tool() -> Value {
    serde_json::json!({
        "name": SCRATCH_TOOL,
        "description": "Hand a task (research, a long investigation) to a new scratch tab: a fresh Claude Code conversation on this account, in a throwaway folder, that the user can watch and steer; its final answer comes back as the result, headed with the tab's name. Use it instead of a sub-agent when the user asks for a scratch tab, or wants to follow the work. It can't see this conversation: put everything it needs in task. With tab, the task goes on in a scratch tab that's open: it has what it was told and found there.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "The complete, self-contained request (with tab: what to do next)."},
                "topic": {"type": "string", "description": "The task's topic in two to four words: a new tab's name."},
                "tab": {"type": "string", "description": "An open scratch tab's name, to go on in its conversation; left out: a new scratch tab."},
                "model": {"type": "string", "description": "Its model (sonnet, haiku, opus or a full id); left out: the account's."},
                "background": {"type": "boolean", "description": "true: don't wait. The call returns once the task is handed over, and the answer comes to this conversation later as a message, so you and the user can go on meanwhile. For a task whose answer you don't need to go on (a side task the user asked for). Left out: wait for the answer."}
            },
            "required": ["task", "topic"]
        }
    })
}

/// ask_tab's arguments: the tab, the task, the files and whether it's in the background; or what's
/// wrong with them.
pub fn tab_call(args: &Value) -> Result<(String, String, Vec<String>, bool), String> {
    let tab = args["tab"].as_str().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
    let task = args["task"].as_str().unwrap_or("").trim().to_string();
    if tab.is_empty() {
        return Err("`tab` is empty: name the tab, as the sidebar shows it".into());
    }
    if task.is_empty() {
        return Err("`task` is empty".into());
    }
    let files = match &args["files"] {
        Value::Null => Vec::new(),
        Value::Array(v) => v.iter().map(|f| f.as_str().map(str::trim).filter(|f| !f.is_empty()).map(String::from).ok_or("`files` must be paths")).collect::<Result<_, _>>()?,
        Value::String(f) if !f.trim().is_empty() => vec![f.trim().to_string()],
        _ => return Err("`files` must be a list of paths".into()),
    };
    if files.len() > crate::share::MOST_FILES {
        return Err(format!("{} files is too many at once (at most {}): send an archive", files.len(), crate::share::MOST_FILES));
    }
    Ok((tab, task, files, args["background"].as_bool().unwrap_or(false)))
}

/// What Claude is asked, to pass `text` on to its agent `a`.
fn relay_text(a: &crate::agents::Agent, text: &str) -> String {
    format!("I'm looking at your agent \"{}\" ({}). Pass this on to it with SendMessage, word for word, and don't do anything else:\n\n{text}", a.name(), a.id)
}

/// The tool an agent ends with: its report (`message`) to whoever started it.
const HANDBACK: &str = "SubagentHandback";

/// Why a SendMessage didn't get there, if it didn't: it says so in its answer, which isn't
/// always an error.
fn not_sent(r: &protocol::ToolResult) -> Option<String> {
    let said: Value = serde_json::from_str(&r.text).unwrap_or_default();
    (r.is_error || said["success"] == false).then(|| first_line(said["message"].as_str().unwrap_or(&r.text)))
}

/// A tool's result that keeps its call's input: a Read's or Bash's path or command picks the
/// highlighting, a question's answers find their chips in it, a report is drawn from it.
fn keeps_input(tool: Option<&str>) -> bool {
    matches!(tool, Some("Read" | "Bash" | "AskUserQuestion" | crate::report::TOOL | crate::tree::TOOL | crate::diagram::TOOL | crate::table::TOOL))
}

/// What Claude is told about Crud-Code (its MCP server's instructions, in Claude's system prompt).
const INSTRUCTIONS: &str = "Crud-Code is the app this conversation runs in. Its show_ tools draw a panel for the user and give you back a short summary: answer from that, and don't repeat or describe what the panel shows. Paths take ~/ and any case. Commands for the user to run themselves go alone in a ```sh block: Crud-Code gives it a button that puts the command in a terminal tab, where sudo and anything else that asks for a password or needs a terminal works. Don't tell them to type a command with a leading ! instead: that runs without a terminal.";

/// Said when local_docs is on: Claude tends to search online first, for other versions.
const DOCS_FIRST: &str =
    "Before searching online for a man page, a C or C++ header's API (the kernel's too) or a PowerShell command's help, look it up with local_docs: it's for the versions installed here.";

/// Said when project memory is on.
const MAP_FIRST: &str =
    "For where a definition is and its code, a file's outline, a part of a document, or the files and definitions on a subject (*midi*), use lookup (several in one call) before grep, sed or find.";

/// Said when show_tree is on: Claude draws trees in code blocks out of habit.
const TREE_FIRST: &str = "For a hierarchy (APIs by layer, a folder's layout, a plan's parts), use show_tree instead of drawing one with ├─ └─ in a code block.";

/// Said when show_diagram is on: Claude draws boxes and arrows with characters out of habit.
const DIAGRAM_FIRST: &str = "To show boxes and how things connect or flow (an architecture, a program's layers, a pipeline, a network, services and who talks to whom), call show_diagram: never draw boxes and arrows with characters (┌─┐ │ ─▶ +--+) in a code block or in text.";

/// The hooks Crud-Code answers for project memory (its card, at the first prompt and after a
/// compaction), as registered at initialize.
const MAP_HOOK: &str = "crud-map";

/// Crud-Code's tools that only show the user something, asking nothing of them.
pub fn only_shows(tool: &str) -> bool {
    matches!(
        tool,
        crate::thumbs::SHOW_TOOL
            | crate::gitview::GIT_TOOL
            | crate::report::TOOL
            | crate::tree::TOOL
            | crate::diagram::TOOL
            | crate::sanitizer::TOOL
            | crate::procs::TOOL
            | crate::profile::TOOL
            | crate::github::TOOL
            | crate::table::TOOL
            | crate::problems::TOOL
            | crate::bench::TOOL
            | crate::packages::TOOL
            | crate::system::TOOL
            | crate::network::TOOL
            | crate::jsonview::TOOL
            | crate::docs::TOOL
            | crate::codemap::TOOL
            | crate::codemap::MAP_TOOL
    )
}

fn show_files_tool() -> Value {
    serde_json::json!({
        "name": "show_files",
        "description": "Show files or folders in a small file browser: thumbnails for pictures, PDFs, office documents, videos, fonts and SVGs, icons for the rest, a path bar to browse. Use it when the user wants to see files or a folder, instead of making thumbnails. Their contents aren't sent to you. Call it straight away: names match in any case (~/github/codename finds ~/Github/CodeName), no need to look first with ls or find.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Files or folders, in order (up to 200). One folder: what's in it."}
            },
            "required": ["paths"]
        }
    })
}

fn show_git_tool() -> Value {
    serde_json::json!({
        "name": "show_git",
        "description": "Show a git repository's history like GitHub's: commits newest first by day, each with its message, files and changes. changes opens on what isn't committed. Use it when the user wants a history, log or diff, instead of git log or git diff. Call it straight away; nothing of it is sent to you.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The repository, or any folder in it."},
                "changes": {"type": "boolean", "description": "Open on the uncommitted changes."}
            },
            "required": ["path"]
        }
    })
}

fn ask_work_tool() -> Value {
    serde_json::json!({
        "name": "ask_work",
        "description": "Hand a task to the user's WORK Claude Code session (a separate account with the work repositories, run in a work tab) and get its final answer back. The user approves the task before it's sent, and the answer before you see it. It can't see this conversation: put everything it needs in task. Use it only for what the work side can do or see; send no personal data it doesn't need.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": {"type": "string", "description": "The complete, self-contained request for the work session."},
                "folder": {"type": "string", "description": "The folder to run it in (default: the open work tab, else a new work scratch tab)."},
                "topic": {"type": "string", "description": "The task's topic in two to four words: a new work scratch tab's name."},
                "background": {"type": "boolean", "description": "true: don't wait. The call returns once the task is handed over, and the answer comes to this conversation later as a message (after the user approves it), so you and the user can go on meanwhile. For a task whose answer you don't need to go on. Left out: wait for the answer."}
            },
            "required": ["task"]
        }
    })
}

/// What a control request we sent was for, so its reply lands in the right place.
#[derive(Clone, Debug)]
enum Req {
    /// get_usage; `show`: print it (/usage), else just fill the meters.
    Usage {
        show: bool,
    },
    /// get_context_usage; `memory`: for /memory's list.
    Context {
        show: bool,
        memory: bool,
    },
    Status,
    Model(String),
    /// get_settings: effective settings and which file set each.
    Settings,
    /// rewind_files for the prompt `uuid` (`dry`: only what would change).
    RewindFiles {
        uuid: String,
        dry: bool,
    },
    RewindConversation {
        uuid: String,
    },
    /// A background task's output so far, for /tasks.
    TaskOutput {
        id: String,
    },
    StopTask {
        id: String,
    },
    /// Ctrl+B: the running command, into the background.
    Background,
    /// /btw: a side question, answered without joining the conversation.
    Side {
        question: String,
    },
    /// Remote Control on or off.
    Remote {
        on: bool,
    },
    /// Interrupt that also withdraws the waiting messages.
    Interrupt,
    /// mcp_status; `show`: open the MCP panel with it.
    McpStatus {
        show: bool,
    },
    /// An MCP server on or off (Claude Code remembers it for the folder).
    McpToggle {
        name: String,
        on: bool,
    },
    McpReconnect {
        name: String,
    },
    /// Sign in to an MCP server (OAuth, done by Claude Code).
    McpAuth {
        name: String,
    },
    /// Withdraw one waiting message (↑ to edit it).
    Withdraw {
        uuid: String,
    },
}

/// /retry's prompt: sent again once its rewind is done (`code`: the files go back first).
#[derive(Clone, Debug)]
struct Retry {
    uuid: String,
    code: bool,
    text: Option<String>,
}

/// A message typed during a turn and sent at once ("next": the engine takes it in at Claude's
/// next step, or runs a turn for it if this one ends first), not yet taken in.
#[derive(Clone, Debug)]
pub struct Waiting {
    pub uuid: String,
    pub text: String,
    pub images: Vec<Image>,
}

/// Remote Control for a tab: it shows in the Claude app and on claude.ai/code, and Claude in it
/// can reach the account's sessions on other devices.
#[derive(Clone, Debug, Default)]
pub struct Remote {
    /// Wanted on (asked for, or the account turns it on for every session); kept across restarts.
    pub on: bool,
    /// The user turned it off in this tab: the account's "for all sessions" doesn't turn it back on.
    pub declined: bool,
    /// The connection, as the engine reports it ("connected", "reconnecting", …); empty: off.
    pub state: String,
    /// The session's page on claude.ai.
    pub url: Option<String>,
}

impl Remote {
    /// What's kept of it when the tab is opened again or handed over: on (true), turned off in
    /// this tab (false), or neither. (Off, nothing reaches the app: what's said meanwhile never
    /// shows there.)
    pub fn kept(&self) -> Option<bool> {
        if self.on { Some(true) } else { self.declined.then_some(false) }
    }

    /// As kept (before its engine starts: it's turned on as the engine says it can be).
    pub fn keep(&mut self, kept: Option<bool>) {
        (self.on, self.declined) = (kept == Some(true), kept == Some(false));
    }
}

/// A task running in the background (a shell command, a subagent, …), as the engine lists them.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    /// "local_bash", "local_agent", …
    pub kind: String,
    pub description: String,
    /// Unix milliseconds.
    pub started: i64,
}

/// What putting the files back before a prompt would do (rewind_files' dry run).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RewindInfo {
    pub uuid: String,
    /// None until the engine answers.
    pub files: Option<Vec<String>>,
    pub insertions: u64,
    pub deletions: u64,
    /// Why the files can't go back (no checkpoint from then), if they can't.
    pub problem: Option<String>,
}

pub struct Session {
    pub account: Account,
    pub cwd: PathBuf,
    pub opts: SpawnOpts,
    engine: Option<Engine>,
    wake: Waker,
    pub alive: bool,
    /// A host's tab (crate::host), opened here: whether the host is this computer. It answers
    /// Claude's requests of Crud-Code itself; this one only sends what the user does.
    pub hosted: Option<bool>,
    /// A tab of another computer's host: that computer's name.
    pub remote_name: Option<String>,
    /// The host's own: every line the engine said ({"o"}) and was sent ({"i"}), restarts and
    /// its end, for the windows following it.
    pub log: Option<Vec<Value>>,
    /// Put in this tab's request ids, so a host's and its windows' never meet.
    id_tag: String,

    // What the engine reports about itself.
    pub init: Option<InitReply>,
    pub remote: Remote,
    pub session_id: String,
    /// The model id in use (from system/init, else resolved from the init reply).
    pub model: String,
    pub permission_mode: String,
    pub mcp_servers: Value,

    // The conversation.
    pub blocks: Vec<Block>,
    cur_text: Option<usize>,
    cur_think: Option<usize>,
    streamed: bool,
    seen_tools: HashSet<String>,
    /// Tool calls shown while Claude writes them, not whole yet: one never finished (the turn
    /// stopped, the message was sent again) goes.
    writing: Vec<String>,
    tool_names: HashMap<String, String>,
    /// Handoff tasks and commands given during a turn, held for its end: (text, images, their
    /// block, handoff tag).
    queue: VecDeque<(String, Vec<Image>, usize, u64)>,
    /// Messages typed during a turn, sent at once and not yet taken in (shown at the end, dim,
    /// until the engine echoes them).
    pub waiting: Vec<Waiting>,
    /// Withdrawn messages, for the input box: (text, images).
    pub put_back: Vec<(String, Vec<Image>)>,
    /// What the engine says it can do (from init).
    pub caps: Vec<String>,
    /// The next start resumes only up to this message (a branch from an earlier point).
    pub resume_at: Option<String>,
    /// /retry under way: the prompt it sends again once the conversation (and the files) are back.
    retry: Option<Retry>,
    /// The last prompt's images (its message id), for /retry to send again.
    last_images: Option<(String, Vec<Image>)>,
    /// Tests: what would have gone to the engine (when set, sending records it here).
    #[cfg(test)]
    pub(crate) sink: Option<Vec<Value>>,

    // Turn state.
    /// A turn is running as far as the user is concerned (spinner on, new messages queue).
    pub busy: bool,
    /// Messages sent whose `result` hasn't come back. An interrupted turn still ends with one,
    /// possibly after the next message went out, so `busy` alone can't tell whose result it is.
    in_flight: u32,
    pub status: String,
    pub turn_started: Option<Instant>,
    pub turn_bytes: usize,
    pub think_est: f64,
    /// The question that's up, and those asked meanwhile (agents work side by side): each gets
    /// its turn.
    pub perm: Option<PermissionRequest>,
    pub perm_sel: usize,
    pub asks: VecDeque<PermissionRequest>,

    // Usage, as the engine reports it (no tokens read, no usage endpoint).
    pub context_tokens: u64,
    pub context_window: Option<u64>,
    /// When the last turn ended: Claude's prompt cache keeps the conversation from then (an hour
    /// on a plan, 5 minutes on extra usage or if set so), and the next message reads it cheaply.
    pub cache_from: Option<i64>,
    /// On extra usage, past the plan's limits (the last rate_limit_event said so).
    pub overage: bool,
    /// This tab's account may go on on extra usage (Config::extra_usage_ok); if not, a turn that
    /// goes onto it is stopped, and what's sent waits, until `held_until` (the limit's reset).
    pub extra_ok: bool,
    pub held_until: Option<i64>,
    /// Where the engine compacts the conversation by itself (None: it doesn't).
    pub compact_at: Option<u64>,
    /// This tab's own limit (/context <size>). From 100k the engine compacts there; below, it
    /// can't, so Crud-Code only says when it's passed.
    pub ctx_limit: Option<u64>,
    /// Said once per climb that the context is near where it compacts (again once it's down).
    nudged: bool,
    /// The memory files came for /memory: the view opens their list.
    pub memory_ready: bool,
    /// /mcp's answer came: open the panel.
    pub mcp_ready: bool,
    /// Continue by itself when the plan's limit resets (the auto_continue setting).
    pub auto_continue: bool,
    /// Ask the engine for a guess at the next prompt after each turn (the prompt_suggestions
    /// setting; from the next engine started).
    pub suggestions: bool,
    /// The plan usage switches' settings for Claude Code (Config::usage_settings).
    pub usage: serde_json::Map<String, Value>,
    /// The engine's latest guess at what the user sends next (shown in the empty input box).
    pub suggestion: Option<String>,
    /// The engine said the plan's limit is reached: when it resets (epoch seconds; 0: not said).
    limited: Option<i64>,
    /// When this tab sends "continue" (epoch seconds), the limit having reset.
    pub continue_at: Option<i64>,
    /// The git worktree this tab works in, if it's one of Claude Code's.
    pub worktree: Option<crate::worktree::Worktree>,
    /// A sign-in page to open in the browser (asked for in /mcp).
    pub open_url: Option<String>,
    pub cost: f64,
    pub duration_ms: f64,
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// When the plan's windows were last heard of (here, or from another tab of the account).
    pub usage_at: Option<Instant>,

    /// Something happened that the user should look at (a question, a finished turn).
    pub attention: bool,
    /// What it was, for a desktop notification: (headline, detail). Taken by the window.
    pub notice: Option<(String, String)>,
    /// /rewind: what putting the files back would do, for the prompt being rewound to.
    pub rewind_info: Option<RewindInfo>,
    /// Text for the input box (a rewound prompt), taken by the view.
    pub prefill: Option<String>,
    /// Tasks running in the background, as the engine last listed them.
    pub tasks: Vec<Task>,
    /// The conversation's agents, running or not.
    pub agents: crate::agents::Agents,
    /// What an agent does and says goes to its own chat (the `agent_views` setting), not here.
    pub agent_views: bool,
    /// The command running in the foreground (task id, tool use id): what Ctrl+B moves.
    pub foreground: Option<(String, String)>,
    /// Ids of tasks that ran in the background (their end gets a note; a foreground one's
    /// result says it).
    backgrounded: HashSet<String>,
    /// /btw's earlier questions and answers, for the next one's context.
    side_history: Vec<(String, String)>,
    /// A scratch tab: its sessions are deleted when it closes, unless kept (/keep).
    pub scratch: bool,
    pub kept: bool,
    /// Every session id a scratch tab has had (a /clear starts another).
    pub scratch_ids: Vec<String>,
    /// A kept scratch chat's name (its tab's title).
    pub scratch_name: Option<String>,
    /// The session's own name (/rename, or the one it had when resumed): the tab shows it.
    pub name: Option<String>,
    /// The name the engine last said this conversation has: it says it again each time it starts
    /// on it, which isn't a rename.
    titled: Option<String>,
    /// The tab shows that name (Settings › Behaviour); off: its folder's.
    pub session_names: bool,
    /// The engine's context breakdown (get_context_usage), for /context and the memory panel.
    pub context_detail: Option<Value>,
    /// The engine's settings (get_settings: `effective`, `sources`, `applied`), for the settings page.
    pub settings_detail: Option<Value>,
    /// Bumped on every change, for the view's caches.
    pub version: u64,
    next_id: u64,
    pending: HashMap<String, Req>,
    /// Offer the `ask_work` tool (personal tabs, when handoffs are on).
    pub handoff_tool: bool,
    /// Built-in tools switched off in the settings: not offered, and refused (set_tools_off).
    tools_off: Vec<String>,
    /// The engine has asked for our tools, so a change to them is told to it.
    tools_listed: bool,
    /// The engine's sandbox (set by the window from the config).
    pub sandbox: Option<crate::sandbox::Policy>,
    /// Its way out to the desktop (links, windows), for the tab's life (door.rs).
    pub door: Option<crate::door::Door>,
    /// Why the engine may not start (a work account that should be sandboxed, without bwrap).
    pub blocked: Option<String>,
    /// Its conversation is running in another program: followed here as it goes, never a
    /// second engine on it (`start` finds so). It ends when that program does, and the tab
    /// carries on with it.
    pub watching: Option<Watch>,
    /// A host's tab resumed: where its history (sent to windows on its own) ends, for following
    /// to start there.
    pub follow_from: Option<u64>,
    sandbox_said: bool,
    /// `ask_work` and `ask_scratch` calls for the window to handle.
    pub mcp_calls: Vec<McpCall>,
    /// Which engine this is (one more each time it starts): its calls die with it.
    pub engine_gen: u64,
    /// Offer SCRATCH_TOOL (handed over where the engine runs: by the window, or a host for its
    /// tabs).
    pub scratch_tool: bool,
    /// Offer `ask_tab`.
    pub tab_tool: bool,
    /// What `tell` leaves for the tab's holder (a question, a tab opened for it), and whether its
    /// host told it (its tab ids are the host's) or this window did.
    pub events: Vec<(Event, bool)>,
    /// Offer ABOUT_TOOL (answered by the window, or a host for its tabs).
    pub about_tool: bool,
    /// `crud_code` calls for the window to answer: the request, the call's id, its view.
    pub about_calls: Vec<(String, Value, String)>,
    /// The git page Claude asked to show the user (show_git): the folder, and its changes first.
    pub git_wanted: Option<(PathBuf, bool)>,
    /// A /check that went wrong: what it found, for the input box (the user sends it, or not).
    pub check_failed: Option<String>,
    /// A host tab another window put on another conversation: its history to be read again.
    pub reload_history: bool,
    /// The id its engine runs under, known from its start (what `claude agents` lists it by): the
    /// conversation resumed, or the one given a new conversation or a copy. (`session_id` is
    /// the conversation there is to resume, once there is one.)
    pub engine_id: String,
    /// Display tools' calls being worked on, and what they'll show, waiting for their results.
    jobs: Vec<ToolJob>,
    /// Crud-Edit's tools offered (its server declared when the engine started).
    edit_on: bool,
    /// The count of Crud-Edit's tool changes when the engine last listed them.
    edit_listed: Option<u64>,
    /// Calls relayed to Crud-Edit: each one's request and its answer when it comes.
    edit_jobs: Vec<(String, std::sync::mpsc::Receiver<Value>)>,
    /// The documents it made in Crud-Edit (not in a file yet): its own.
    edit_made: std::sync::Arc<std::sync::Mutex<Vec<(u32, u64)>>>,
    panels: HashMap<String, std::sync::Arc<crate::panel::Panel>>,
    /// A host tab's live panels, by key: windows on other computers ask for their figures.
    pub shared: HashMap<String, std::sync::Arc<crate::panel::Panel>>,
    /// JSON-RPC ids of calls the engine gave up on (the turn was interrupted).
    pub mcp_cancelled: Vec<Value>,
    /// The tag of the turn now running (a handoff's id), 0 for the user's own.
    cur_tag: u64,
    /// A tagged turn that ended with its background agents still at work: its answer is the
    /// first turn's to end after they're done (Claude Code carries on when they finish).
    held_tag: u64,
    /// A scratch tab's topic, as ask_scratch named it: its title (its icon says it's a scratch tab).
    pub topic: Option<String>,
    /// Project memory's card is due at the next prompt (a conversation's start, or a /clear).
    map_due: bool,
    /// Where the context's current part starts (its last compaction): what was worked on since.
    compacted_at: usize,
    /// Project memory's answers to hooks being worked out: (request id, event, the card, or Err
    /// if it wasn't ready in time).
    hook_jobs: Vec<(String, String, std::sync::mpsc::Receiver<CardMade>)>,
    /// Tagged turns that ended: (tag, final answer, is_error).
    pub tagged_done: Vec<(u64, String, bool)>,
}

impl Session {
    /// Its engine's process, while it has one.
    pub fn engine_pid(&self) -> Option<u32> {
        self.engine.as_ref().map(Engine::pid).filter(|&p| p != 0)
    }

    pub fn new(account: Account, cwd: PathBuf, bin: String, wake: Waker) -> Session {
        // No mode: the engine starts in the account's default and says which in its init reply.
        let opts = SpawnOpts { bin, config_dir: account.config_dir.clone(), cwd: cwd.clone(), permission_mode: String::new(), ..Default::default() };
        Session {
            account,
            cwd,
            opts,
            engine: None,
            hosted: None,
            remote_name: None,
            log: None,
            id_tag: String::new(),
            wake,
            alive: false,
            init: None,
            remote: Remote::default(),
            session_id: String::new(),
            model: String::new(),
            permission_mode: String::new(),
            mcp_servers: Value::Null,
            blocks: Vec::new(),
            cur_text: None,
            cur_think: None,
            streamed: false,
            seen_tools: HashSet::new(),
            writing: Vec::new(),
            tool_names: HashMap::new(),
            queue: VecDeque::new(),
            waiting: Vec::new(),
            put_back: Vec::new(),
            caps: Vec::new(),
            resume_at: None,
            retry: None,
            last_images: None,
            #[cfg(test)]
            sink: None,
            busy: false,
            in_flight: 0,
            status: "starting".into(),
            turn_started: None,
            turn_bytes: 0,
            think_est: 0.0,
            perm: None,
            perm_sel: 0,
            asks: VecDeque::new(),
            context_tokens: 0,
            cache_from: None,
            overage: false,
            extra_ok: false,
            held_until: None,
            context_window: None,
            compact_at: None,
            ctx_limit: None,
            nudged: false,
            memory_ready: false,
            mcp_ready: false,
            auto_continue: false,
            suggestions: false,
            usage: serde_json::Map::new(),
            suggestion: None,
            limited: None,
            continue_at: None,
            worktree: None,
            open_url: None,
            cost: 0.0,
            duration_ms: 0.0,
            five_hour: None,
            usage_at: None,
            seven_day: None,
            attention: false,
            notice: None,
            rewind_info: None,
            prefill: None,
            tasks: Vec::new(),
            agents: Default::default(),
            agent_views: false,
            foreground: None,
            backgrounded: HashSet::new(),
            side_history: Vec::new(),
            scratch: false,
            kept: false,
            scratch_ids: Vec::new(),
            scratch_name: None,
            name: None,
            titled: None,
            session_names: true,
            context_detail: None,
            settings_detail: None,
            version: 0,
            next_id: 0,
            pending: HashMap::new(),
            handoff_tool: false,
            tools_off: Vec::new(),
            tools_listed: false,
            sandbox: None,
            door: None,
            blocked: None,
            watching: None,
            follow_from: None,
            sandbox_said: false,
            mcp_calls: Vec::new(),
            engine_gen: 0,
            scratch_tool: false,
            tab_tool: false,
            events: Vec::new(),
            about_tool: false,
            about_calls: Vec::new(),
            git_wanted: None,
            check_failed: None,
            reload_history: false,
            engine_id: String::new(),
            jobs: Vec::new(),
            edit_on: false,
            edit_listed: None,
            edit_jobs: Vec::new(),
            edit_made: Default::default(),
            panels: HashMap::new(),
            shared: HashMap::new(),
            mcp_cancelled: Vec::new(),
            cur_tag: 0,
            held_tag: 0,
            topic: None,
            map_due: true,
            compacted_at: 0,
            hook_jobs: Vec::new(),
            tagged_done: Vec::new(),
        }
    }

    fn id(&mut self, what: &str) -> String {
        self.next_id += 1;
        format!("crud-code-{}{what}-{}", self.id_tag, self.next_id)
    }

    fn send(&mut self, v: &serde_json::Value) -> bool {
        #[cfg(test)]
        if let Some(sink) = self.sink.as_mut() {
            sink.push(v.clone());
            return true;
        }
        let sent = match self.engine.as_mut() {
            Some(e) => e.send(v),
            None => false,
        };
        if sent && let Some(l) = self.log.as_mut() {
            l.push(serde_json::json!({"i": v, "by": 0}));
        }
        sent
    }

    /// An answer to a request of the engine's that Crud-Code makes by itself: a host's tab
    /// leaves them to the host.
    fn answer_engine(&mut self, v: &Value) -> bool {
        self.hosted.is_none() && self.send(v)
    }

    /// Open a host's tab here: its engine is the host's, and its log (from the start, then live)
    /// builds the tab as it was.
    pub fn attach(&mut self, link: crate::host::Link) {
        self.hosted = Some(link.local());
        self.id_tag = link.tag();
        if !link.local() {
            self.remote_name = Some(link.remote.name());
        }
        self.engine = Some(Engine::hosted(link));
        self.alive = true;
        self.status = "starting".into();
        self.request(Req::Usage { show: false });
        self.request(Req::Context { show: false, memory: false });
        self.request(Req::Settings);
        self.version += 1;
    }

    /// The host link this tab's engine is, if it's a host's tab.
    pub fn link(&self) -> Option<&crate::host::Link> {
        self.engine.as_ref().and_then(Engine::link)
    }

    /// Off its host (the link let go): a tab of its own again, its engine not started yet.
    pub fn unhost(&mut self) {
        self.engine = None;
        self.hosted = None;
        self.remote_name = None;
        self.id_tag.clear();
        self.alive = false;
    }

    /// Its own engine stopped (before a host takes the conversation on).
    pub fn stop_engine(&mut self) {
        self.engine = None;
        self.alive = false;
    }

    /// The host's tab this is, if it's one.
    pub fn host_tab(&self) -> Option<u64> {
        self.engine.as_ref().and_then(Engine::link).map(|l| l.tab)
    }

    /// The host: a line a window sent, to the engine as it is (and in the log as theirs).
    pub fn forward(&mut self, v: Value, by: u64) {
        // (A message, as its conversation runs in another program: it doesn't go, and the tab
        // follows that instead; its windows hear so.)
        if v["type"] == "user" && self.elsewhere_now() {
            return;
        }
        self.took_sent(&v);
        if let Some(e) = self.engine.as_mut() {
            e.send(&v);
        }
        if let Some(l) = self.log.as_mut() {
            l.push(serde_json::json!({"i": v, "by": by}));
        }
        self.version += 1;
    }

    /// Follow conversation `id`, running in another program (`e`): what's shown is its
    /// transcript as it grows (a host's tab: its lines, for its windows to show).
    fn watch(&mut self, id: String, e: crate::running::Elsewhere) {
        self.engine = None;
        self.engine_gen += 1;
        self.agents.engine_gone(crate::agents::now_ms());
        self.pending.clear();
        (self.alive, self.busy) = (false, false);
        self.session_id = id.clone();
        self.status = format!("running {} (pid {})", e.what, e.pid);
        if let Some(l) = self.log.as_mut() {
            l.push(serde_json::json!({"watch": {"pid": e.pid, "what": e.what}}));
        }
        let path = self.account.projects_dir(&self.cwd).join(format!("{id}.jsonl"));
        // A host's tab sends its windows the lines; a window's own shows what they make.
        let from = self.follow_from.take();
        let lines_only = self.log.is_some();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let (halt, wake, pid) = (stop.clone(), self.wake.clone(), e.pid);
        let _ = std::thread::Builder::new().name("follow".into()).spawn(move || follow(&path, from, lines_only, pid, &halt, &tx, &wake));
        self.watching = Some(Watch { pid: e.pid, what: e.what.to_string(), rx: Some(rx), stop, follower: None });
        self.version += 1;
    }

    /// Not following any more (an engine of its own starts, or the tab closes).
    fn end_watch(&mut self) {
        if self.watching.take().is_some()
            && let Some(l) = self.log.as_mut()
        {
            l.push(serde_json::json!({"watch": null}));
        }
    }

    /// Whether its conversation is running in another program now: followed already, or found
    /// so as a message is about to go (one started there again while this tab's engine waited):
    /// then it's followed, its engine stopped. A host's tab: its host knows.
    pub fn elsewhere_now(&mut self) -> bool {
        if self.watching.is_some() {
            return true;
        }
        if self.link().is_some() || self.session_id.is_empty() {
            return false;
        }
        match crate::running::elsewhere(&self.account, &self.session_id) {
            Some(e) => {
                let id = self.session_id.clone();
                self.watch(id, e);
                true
            }
            None => false,
        }
    }

    /// What following has brought: true if anything changed.
    fn pump_watch(&mut self) -> bool {
        let Some(w) = self.watching.as_mut() else { return false };
        let Some(rx) = w.rx.as_ref() else { return false };
        let got: Vec<Followed> = rx.try_iter().collect();
        if got.is_empty() {
            return false;
        }
        for f in got {
            match f {
                Followed::Whole(blocks) => {
                    self.blocks = blocks;
                    self.forget_agents();
                    self.reindex();
                }
                Followed::Blocks(blocks) => {
                    for b in blocks {
                        self.push(b);
                    }
                }
                Followed::Lines(lines) => {
                    if let Some(l) = self.log.as_mut() {
                        let lines: Vec<Value> = lines.into_iter().map(|(at, line)| serde_json::json!([at, String::from_utf8_lossy(&line)])).collect();
                        l.push(serde_json::json!({"w": lines}));
                    }
                }
                Followed::Ended => self.watch_ended(),
            }
        }
        self.version += 1;
        true
    }

    /// The program it was running in ended: the tab carries on with the conversation.
    fn watch_ended(&mut self) {
        self.end_watch();
        self.note(Kind::Sys, "⎿ It ended there: this tab carries on with it.");
        let id = self.session_id.clone();
        self.start(Some(id), false);
    }

    /// A host tab's window: what its host says of following (`watch`: where it runs; None:
    /// no longer), and the lines it follows.
    fn hosted_watch(&mut self, watch: Option<(u32, String)>) {
        match watch {
            Some((pid, what)) => {
                // (A message sent as it was found running there didn't go.)
                if self.busy {
                    self.busy = false;
                    self.note(Kind::Error, format!("⎿ Not sent: it's running {what} (pid {pid})."));
                }
                self.status = format!("running {what} (pid {pid})");
                let follower = crate::history::Follower::from(None, 0, &self.blocks);
                self.watching = Some(Watch { pid, what, rx: None, stop: Default::default(), follower: Some(follower) });
            }
            None => {
                if self.watching.take().is_some() {
                    self.status = "idle".into();
                }
            }
        }
        self.version += 1;
    }

    fn hosted_lines(&mut self, lines: Vec<(u64, Vec<u8>)>) {
        let Some(f) = self.watching.as_mut().and_then(|w| w.follower.as_mut()) else { return };
        for b in f.take(&lines) {
            self.push(b);
        }
    }

    /// A line someone else sent this tab's engine (another window, or the host): what it
    /// changes here, as if it had been sent from here.
    fn took_sent(&mut self, v: &Value) {
        match v["type"].as_str() {
            Some("user") => {
                let uuid = v["uuid"].as_str().unwrap_or("").to_string();
                if !uuid.is_empty() && self.blocks.iter().any(|b| b.uuid.as_deref() == Some(uuid.as_str())) {
                    return;
                }
                let text = match &v["message"]["content"] {
                    Value::String(t) => t.clone(),
                    Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                let mut b = Block::new(Kind::User, text.clone());
                b.uuid = (!uuid.is_empty()).then(|| uuid.clone());
                self.push(b);
                if v["priority"] == "next" && self.busy {
                    self.waiting.push(Waiting { uuid, text, images: Vec::new() });
                } else {
                    self.in_flight += 1;
                    if self.in_flight == 1 {
                        self.streamed = false;
                    }
                    self.busy = true;
                    self.turn_started = Some(Instant::now());
                    self.status = "requesting".into();
                }
            }
            Some("control_response") => {
                let id = v["response"]["request_id"].as_str().unwrap_or("");
                if self.perm.as_ref().is_some_and(|p| p.request_id == id) {
                    self.status = self.after_ask();
                }
                self.keep_asks(|_, p| p.request_id != id);
            }
            Some("control_request") if v["request"]["subtype"] == "stop_task" => {
                self.no_asks_of(v["request"]["task_id"].as_str().unwrap_or(""));
            }
            // (So a host turns it on again when it starts the engine again, or hands it over.)
            Some("control_request") if v["request"]["subtype"] == "remote_control" => {
                self.remote.keep(Some(v["request"]["enabled"] == true));
            }
            Some("control_request") if v["request"]["subtype"] == "interrupt" => {
                self.busy = false;
                self.cur_text = None;
                self.cur_think = None;
                self.status = "interrupted".into();
                self.keep_asks(Session::outlasts);
            }
            _ => {}
        }
        self.version += 1;
    }

    /// What a new engine starts without: turns, questions, what was queued for the old one.
    fn reset_turns(&mut self) {
        self.busy = false;
        self.in_flight = 0;
        self.tools_listed = false;
        self.perm = None;
        self.asks.clear();
        self.cur_text = None;
        self.cur_think = None;
        self.queue.clear();
        // (What the old one was to pass on to an agent, and won't.)
        for w in self.agents.list.iter_mut().flat_map(|a| &mut a.waiting) {
            w.read = !self.waiting.iter().any(|x| x.uuid == w.uuid);
        }
        // A new engine never got them: back to the input box.
        for w in std::mem::take(&mut self.waiting) {
            self.put_back.push((w.text, w.images));
        }
        for b in &mut self.blocks {
            b.queued = false;
        }
        self.agents_untold();
    }

    fn tool_off(&self, name: &str) -> bool {
        // show_map is project memory's too.
        let name = if name == crate::codemap::MAP_COMMAND { crate::codemap::NAME } else { name };
        self.tools_off.iter().any(|t| t == name)
    }

    /// The built-in tools switched off (the settings' `tools`). An engine that has listed them
    /// already is told they changed, and asks again.
    pub fn set_tools_off(&mut self, off: &[String]) {
        if self.tools_off == off {
            return;
        }
        self.tools_off = off.to_vec();
        if self.tools_listed {
            self.tools_changed(HANDOFF_SERVER);
        }
        if self.edit_on && self.edit_listed.take().is_some() {
            self.tools_changed(crate::crudedit::SERVER);
        }
    }

    /// The engine told that `server`'s tools changed (it asks for them again).
    fn tools_changed(&mut self, server: &str) {
        let id = self.id("tools");
        let note = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        self.answer_engine(&protocol::control(&id, serde_json::json!({"subtype": "mcp_message", "server_name": server, "message": note})));
    }

    /// The plan's usage asked for again (shown in the header, not said), unless it's being asked.
    pub fn ask_usage(&mut self) {
        if self.alive && self.init.is_some() && !self.pending.values().any(|r| matches!(r, Req::Usage { .. })) {
            self.request(Req::Usage { show: false });
        }
    }

    fn request(&mut self, r: Req) {
        let (what, msg) = match &r {
            Req::Usage { .. } => ("usage", None),
            Req::Context { .. } => ("context", None),
            Req::Status => ("status", None),
            Req::Settings => ("settings", None),
            Req::Model(m) => ("model", Some(m.clone())),
            Req::RewindFiles { .. } => ("rewind-files", None),
            Req::RewindConversation { .. } => ("rewind", None),
            Req::TaskOutput { .. } => ("task-output", None),
            Req::StopTask { .. } => ("stop-task", None),
            Req::Background => ("background", None),
            Req::Side { .. } => ("side", None),
            Req::Remote { .. } => ("remote", None),
            Req::Interrupt => ("int", None),
            Req::McpStatus { .. } => ("mcp-status", None),
            Req::McpToggle { .. } => ("mcp-toggle", None),
            Req::McpReconnect { .. } => ("mcp-reconnect", None),
            Req::McpAuth { .. } => ("mcp-auth", None),
            Req::Withdraw { .. } => ("withdraw", None),
        };
        let id = self.id(what);
        let v = match (&r, msg) {
            (Req::Model(_), Some(m)) => protocol::set_model(&id, &m),
            (Req::Usage { .. }, _) => protocol::query(&id, "get_usage"),
            (Req::Context { .. }, _) => protocol::query(&id, "get_context_usage"),
            (Req::Settings, _) => protocol::query(&id, "get_settings"),
            (Req::RewindFiles { uuid, dry }, _) => protocol::rewind_files(&id, uuid, *dry),
            (Req::RewindConversation { uuid }, _) => protocol::rewind_conversation(&id, uuid),
            (Req::TaskOutput { id: t }, _) => protocol::control(&id, serde_json::json!({"subtype": "get_task_output", "task_id": t})),
            (Req::StopTask { id: t }, _) => protocol::control(&id, serde_json::json!({"subtype": "stop_task", "task_id": t})),
            (Req::Background, _) => protocol::control(&id, serde_json::json!({"subtype": "background_tasks", "tool_use_id": self.foreground.as_ref().map(|f| f.1.clone()).unwrap_or_default()})),
            (Req::Side { question }, _) => protocol::control(
                &id,
                serde_json::json!({"subtype": "side_question", "question": question, "history": self.side_history.iter().map(|(q, a)| serde_json::json!({"question": q, "response": a})).collect::<Vec<_>>()}),
            ),
            (Req::Remote { on }, _) => protocol::control(&id, serde_json::json!({"subtype": "remote_control", "enabled": on})),
            (Req::Interrupt, _) => protocol::interrupt_cancel_queued(&id),
            (Req::McpStatus { .. }, _) => protocol::query(&id, "mcp_status"),
            (Req::McpToggle { name, on }, _) => protocol::control(&id, serde_json::json!({"subtype": "mcp_toggle", "serverName": name, "enabled": on})),
            (Req::McpReconnect { name }, _) => protocol::control(&id, serde_json::json!({"subtype": "mcp_reconnect", "serverName": name})),
            (Req::McpAuth { name }, _) => protocol::control(&id, serde_json::json!({"subtype": "mcp_authenticate", "serverName": name})),
            (Req::Withdraw { uuid }, _) => protocol::cancel_async_message(&id, uuid),
            _ => protocol::query(&id, "get_status"),
        };
        if self.send(&v) {
            self.pending.insert(id, r);
        }
    }

    /// The handshake and our own queries have all been answered.
    pub fn settled(&self) -> bool {
        self.init.is_some() && self.pending.is_empty()
    }

    /// Claude waits on a handoff (ask_scratch, ask_work): one of this turn's calls of them has no
    /// result yet.
    pub fn handing_off(&self) -> bool {
        let mut answered: Vec<&str> = Vec::new();
        for b in self.blocks.iter().rev() {
            match b.kind {
                Kind::User if !b.queued => return false,
                Kind::Result => answered.extend(b.tool_use_id.as_deref()),
                Kind::Tool
                    if b.tool.as_deref().is_some_and(|t| [SCRATCH_TOOL, TAB_TOOL, "ask_work"].iter().any(|n| t == format!("mcp__{HANDOFF_SERVER}__{n}")))
                        && b.tool_use_id.as_deref().is_some_and(|id| !answered.contains(&id)) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// A tool is running: one of this turn's calls has no result yet (Claude isn't quiet, it's
    /// waiting on the tool).
    pub fn tool_running(&self) -> bool {
        let mut answered: Vec<&str> = Vec::new();
        for b in self.blocks.iter().rev() {
            match b.kind {
                Kind::User if !b.queued => return false,
                Kind::Result => answered.extend(b.tool_use_id.as_deref()),
                Kind::Tool if b.tool_use_id.as_deref().is_some_and(|id| !answered.contains(&id)) => return true,
                _ => {}
            }
        }
        false
    }

    /// /usage: plan limits, printed when the engine answers.
    pub fn show_usage(&mut self) {
        self.request(Req::Usage { show: true });
    }
    /// /context: the engine's breakdown, printed when it answers.
    pub fn show_context(&mut self) {
        self.request(Req::Context { show: true, memory: false });
    }
    /// /memory: the memory files the engine loaded, listed when it answers.
    pub fn show_memory(&mut self) {
        self.request(Req::Context { show: false, memory: true });
    }
    /// /context <size>: this tab's context limit (None: the account's). From 100k the engine
    /// compacts within it, so it restarts on the same conversation with it.
    pub fn set_context_limit(&mut self, limit: Option<u64>) {
        self.ctx_limit = limit;
        self.nudged = false;
        let engine = limit.filter(|&n| n >= 100_000).map(|n| n.to_string());
        if engine != self.opts.autocompact {
            self.opts.autocompact = engine;
            self.compact_at = None;
            match self.link() {
                Some(l) => l.set(serde_json::json!({"autocompact": self.opts.autocompact}), true),
                None => self.restart(),
            }
        }
    }
    /// Where to warn: this tab's own limit when it's under what the engine can do, else a little
    /// before the engine compacts. (tokens, whether it's the tab's limit)
    pub fn nudge_point(&self) -> Option<(u64, bool)> {
        match self.ctx_limit {
            Some(l) if l < 100_000 => Some((l, true)),
            _ => self.compact_at.map(|t| (t, false)),
        }
    }
    /// After a turn: say once when the context nears where it compacts (or passes the tab's own
    /// limit), with how to compact it now.
    fn nudge(&mut self) {
        let Some((point, own)) = self.nudge_point() else { return };
        let t = self.context_tokens;
        if t < point * 6 / 10 {
            self.nudged = false;
            return;
        }
        let near = if own { t >= point } else { t >= point * 85 / 100 };
        if !near || self.nudged {
            return;
        }
        self.nudged = true;
        let how = "/compact now keeps what you choose, e.g. /compact keep the API decisions";
        let text = if own {
            let auto = self.compact_at.map(|c| format!(" (by itself it compacts only at {})", k(c as f64))).unwrap_or_default();
            format!("Context is at {}, past this tab's {} limit. {how}{auto}.", k(t as f64), k(point as f64))
        } else {
            format!("Context is at {}; this tab compacts by itself at {}. {how}.", k(t as f64), k(point as f64))
        };
        self.note(Kind::Sys, text);
    }
    /// Ask the engine for its settings again (after the settings page changed a file).
    pub fn refresh_settings(&mut self) {
        self.request(Req::Settings);
    }

    /// /status: the engine's status rows.
    pub fn show_status(&mut self) {
        self.request(Req::Status);
    }

    fn reply(&mut self, request_id: &str, body: Value) {
        let Some(r) = self.pending.remove(request_id) else { return };
        match r {
            Req::TaskOutput { id } => {
                let out = body.get("output").and_then(Value::as_str).unwrap_or("").trim_end().to_string();
                let name = self.tasks.iter().find(|t| t.id == id).map(|t| t.description.clone()).unwrap_or(id);
                let tail: Vec<&str> = out.lines().collect();
                let shown = tail[tail.len().saturating_sub(40)..].join("\n");
                let cut = if tail.len() > 40 || body.get("truncated").and_then(Value::as_bool) == Some(true) { " (the last 40 lines)" } else { "" };
                self.note(Kind::Sys, if out.is_empty() { format!("“{name}” hasn't printed anything yet.") } else { format!("Output of “{name}” so far{cut}:\n\n```\n{shown}\n```") });
            }
            Req::StopTask { .. } => {}
            Req::McpStatus { show } => {
                if let Some(list) = body.get("mcpServers").filter(|l| l.is_array()) {
                    self.mcp_servers = list.clone();
                }
                self.mcp_ready |= show;
            }
            Req::McpToggle { name, on } => {
                self.note(Kind::Sys, if on { format!("⎿ {name} is on again in this folder.") } else { format!("⎿ {name} is off in this folder (Claude Code remembers it).") });
                self.request(Req::McpStatus { show: false });
            }
            Req::McpReconnect { name } => {
                self.note(Kind::Sys, format!("⎿ {name} reconnected."));
                self.request(Req::McpStatus { show: false });
            }
            Req::McpAuth { name } => {
                // Claude Code hands back a page to sign in on, and waits on this computer for the
                // browser to come back from it.
                match find_url(&body) {
                    Some(u) => {
                        self.note(Kind::Sys, format!("⎿ Sign in to {name} in the browser (it should have opened; if not: {u}). It connects once you're done: /mcp shows it."));
                        self.open_url = Some(u);
                    }
                    None => self.note(Kind::Sys, format!("⎿ {name}: signed in.")),
                }
                self.request(Req::McpStatus { show: false });
            }
            Req::Interrupt => {
                let gone: Vec<&str> = body.get("cancelled").and_then(Value::as_array).map(|c| c.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                let (back, keep): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut self.waiting).into_iter().partition(|w| gone.contains(&w.uuid.as_str()));
                self.waiting = keep;
                self.put_back.extend(back.into_iter().map(|w| (w.text, w.images)));
                self.version += 1;
            }
            Req::Withdraw { uuid } => {
                if body.get("cancelled").and_then(Value::as_bool) == Some(true)
                    && let Some(at) = self.waiting.iter().position(|w| w.uuid == uuid)
                {
                    let w = self.waiting.remove(at);
                    self.put_back.push((w.text, w.images));
                    self.version += 1;
                }
            }
            Req::Background => {
                if body.get("backgrounded").and_then(Value::as_bool) == Some(true) {
                    self.note(Kind::Sys, "⎿ Moved to the background: Claude carries on, and /tasks shows it.");
                } else {
                    self.note(Kind::Sys, "Nothing could go to the background just then.");
                }
            }
            Req::Remote { on: true } => {
                self.remote.url = body.get("session_url").and_then(Value::as_str).map(String::from);
                if self.remote.state.is_empty() {
                    self.remote.state = "connecting".into();
                }
                let link = self.remote.url.as_deref().map(|u| format!("\n\nThis tab on claude.ai: {u}")).unwrap_or_default();
                let scratch = if self.scratch { "\n\nA scratch chat's copy on claude.ai stays there after the tab deletes its files here." } else { "" };
                self.note(Kind::Sys, format!("⇱ Remote Control is on. This tab is in the Claude app and on claude.ai/code, and Claude here can reach your sessions on other devices (`/remote-control off` stops it).{link}{scratch}"));
            }
            Req::Remote { on: false } => {
                self.remote.state.clear();
                self.remote.url = None;
                self.note(Kind::Sys, "⇱ Remote Control is off for this tab.");
            }
            Req::Side { question } => {
                let a = body.get("response").and_then(Value::as_str).unwrap_or("(no answer)").to_string();
                self.note(Kind::Sys, format!("**btw** {question}\n\n{a}"));
                self.side_history.push((question, a));
            }
            Req::RewindFiles { uuid, dry: true } => {
                let files: Vec<String> = body.get("filesChanged").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
                let can = body.get("canRewind").and_then(Value::as_bool).unwrap_or(false);
                let problem = (!can).then(|| body.get("error").and_then(Value::as_str).unwrap_or("there's no checkpoint of the files from then").to_string());
                let n = |k: &str| body.get(k).and_then(Value::as_u64).unwrap_or(0);
                self.rewind_info = Some(RewindInfo { uuid, files: Some(files), insertions: n("insertions"), deletions: n("deletions"), problem });
            }
            Req::RewindFiles { uuid, dry: false } => {
                if body.get("canRewind").and_then(Value::as_bool) == Some(false) {
                    let why = body.get("error").and_then(Value::as_str).unwrap_or("there's no checkpoint of the files from then");
                    self.note(Kind::Error, format!("The files couldn't go back: {why}"));
                } else {
                    let n = self.rewind_info.as_ref().filter(|i| i.uuid == uuid).and_then(|i| i.files.as_ref()).map(Vec::len);
                    self.note(
                        Kind::Sys,
                        match n {
                            Some(0) => "⎿ No files had changed since then.".to_string(),
                            Some(1) => "⎿ 1 file is back to how it was before that prompt.".to_string(),
                            Some(k) => format!("⎿ {k} files are back to how they were before that prompt."),
                            None => "⎿ The files are back to how they were before that prompt.".to_string(),
                        },
                    );
                }
                if self.retry.as_ref().is_some_and(|r| r.uuid == uuid && r.text.is_some()) {
                    self.send_retry();
                }
            }
            Req::RewindConversation { uuid } => {
                if body.get("rewound").and_then(Value::as_bool) != Some(true) {
                    self.note(Kind::Error, "The conversation couldn't be rewound.");
                    return;
                }
                let mut was = None;
                if let Some(at) = self.blocks.iter().position(|b| b.kind == Kind::User && b.uuid.as_deref() == Some(uuid.as_str())) {
                    was = Some(self.blocks[at].text.clone());
                    self.blocks.truncate(at);
                    self.cur_text = None;
                    self.cur_think = None;
                    self.reindex();
                }
                let text = body.get("prefillText").and_then(Value::as_str).map(String::from);
                if let Some(r) = self.retry.as_mut().filter(|r| r.uuid == uuid) {
                    r.text = text.or(was);
                    if r.code {
                        self.request(Req::RewindFiles { uuid, dry: false });
                    } else {
                        self.send_retry();
                    }
                    return;
                }
                self.prefill = text;
                self.note(Kind::Sys, "⎿ Rewound: Claude no longer sees that prompt or anything after it. It's back in the box to edit.");
            }
            Req::Usage { show } => {
                let rl = &body["rate_limits"];
                let win = |k: &str| -> Option<Window> {
                    let w = rl.get(k)?;
                    let pct = w.get("utilization_precise").and_then(Value::as_f64).or_else(|| w.get("utilization").and_then(Value::as_f64))?;
                    Some(Window { used: pct / 100.0, resets_at: w.get("resets_at").and_then(Value::as_str).and_then(protocol::parse_iso).unwrap_or(0) })
                };
                if let Some(w) = win("five_hour") {
                    self.five_hour = Some(w);
                }
                if let Some(w) = win("seven_day") {
                    self.seven_day = Some(w);
                }
                self.usage_at = Some(Instant::now());
                if show {
                    self.note(Kind::Sys, usage_text(&body, self.five_hour, self.seven_day));
                }
            }
            Req::Context { show, memory } => {
                if let Some(t) = body.get("totalTokens").and_then(Value::as_u64)
                    && (show || self.context_tokens == 0)
                {
                    self.context_tokens = t;
                }
                if let Some(m) = body.get("maxTokens").and_then(Value::as_u64) {
                    self.context_window = Some(m);
                }
                let auto = body.get("isAutoCompactEnabled").and_then(Value::as_bool).unwrap_or(true);
                self.compact_at = body.get("autoCompactThreshold").and_then(Value::as_u64).filter(|_| auto);
                if show {
                    self.note(Kind::Sys, context_text(&body, self.ctx_limit, &self.cwd));
                }
                self.memory_ready |= memory;
                self.context_detail = Some(body);
            }
            Req::Status => {
                let mut m = String::new();
                for sec in body.get("sections").and_then(Value::as_array).cloned().unwrap_or_default() {
                    if !m.is_empty() {
                        m.push('\n');
                    }
                    m.push_str(sec.get("title").and_then(Value::as_str).unwrap_or(""));
                    for row in sec.get("rows").and_then(Value::as_array).cloned().unwrap_or_default() {
                        let label = row.get("label").and_then(Value::as_str).unwrap_or("");
                        let value = match row.get("value") {
                            Some(Value::String(v)) => v.clone(),
                            Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join(", "),
                            Some(v) => v.to_string(),
                            None => String::new(),
                        };
                        m.push_str(&format!("\n  {label:<18} {value}"));
                    }
                }
                if !self.session_id.is_empty() && !m.contains(&self.session_id) {
                    m.push_str(&format!("\n  {:<18} {}", "Session", self.session_id));
                }
                // What the footer's "cache 38m" means.
                if let Some(until) = self.cache_until() {
                    let kept = if self.cache_ttl() >= 3600 { "an hour" } else { "5 minutes" };
                    let left = until - now_secs();
                    let state = if left > 0 {
                        format!("{} min left (it keeps the conversation {kept} after each reply, so the next message uses less of the plan)", (left + 59) / 60)
                    } else {
                        format!("gone (kept {kept} after each reply): the next message reads the whole conversation again")
                    };
                    m.push_str(&format!("\n  {:<18} {state}", "Prompt cache"));
                }
                m.push_str(&format!("\n  {:<18} {} ({})", "Crud-Code account", self.account.name, crate::config::tilde(&self.account.dir())));
                self.note(Kind::Sys, m);
            }
            Req::Settings => self.settings_detail = Some(body),
            Req::Model(value) => {
                if let Some(m) = body.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
                    self.model = m.to_string();
                }
                let _ = value;
                // Another model may have another window.
                self.request(Req::Context { show: false, memory: false });
            }
        }
    }

    /// Every chat's blocks, the main one's first.
    fn all_blocks(&self) -> impl Iterator<Item = &Block> {
        self.blocks.iter().chain(self.agents.list.iter().flat_map(|a| &a.blocks))
    }

    /// A chat's blocks: an agent's (its id), or the main one's (None, or an agent not known).
    pub fn chat(&self, agent: Option<&str>) -> &[Block] {
        self.blocks_at(agent.and_then(|id| self.agents.find(Some(id), None)))
    }

    pub fn chat_mut(&mut self, agent: Option<&str>) -> &mut Vec<Block> {
        self.blocks_at_mut(agent.and_then(|id| self.agents.find(Some(id), None)))
    }

    /// The agent (its place in `agents`) whose own chat a message of the engine's goes to. None:
    /// the main chat, for Claude's own, an agent's not known, and every one with `agent_views` off.
    fn agent_at(&self, agent: Option<&str>, parent: Option<&str>) -> Option<usize> {
        self.agents.find(agent, parent).filter(|_| self.agent_views)
    }

    fn blocks_at(&self, at: Option<usize>) -> &Vec<Block> {
        at.map_or(&self.blocks, |i| &self.agents.list[i].blocks)
    }

    fn blocks_at_mut(&mut self, at: Option<usize>) -> &mut Vec<Block> {
        match at {
            Some(i) => &mut self.agents.list[i].blocks,
            None => &mut self.blocks,
        }
    }

    /// What the tool call `id`, in chat `at`, was given.
    fn call_input(&self, at: Option<usize>, id: &str) -> Option<&Value> {
        self.blocks_at(at).iter().rev().find(|t| t.kind == Kind::Tool && t.tool_use_id.as_deref() == Some(id)).and_then(|t| t.input.as_ref())
    }

    /// The result of tool use `id`, in whichever chat it is.
    fn result_mut(&mut self, id: &str) -> Option<&mut Block> {
        let agents = self.agents.list.iter_mut().flat_map(|a| a.blocks.iter_mut().rev());
        self.blocks.iter_mut().rev().chain(agents).find(|b| b.kind == Kind::Result && b.tool_use_id.as_deref() == Some(id))
    }

    pub fn push(&mut self, b: Block) -> usize {
        self.push_at(None, b)
    }

    fn push_at(&mut self, at: Option<usize>, mut b: Block) -> usize {
        b.at = b.at.or_else(|| Some(jiff::Timestamp::now().as_second()));
        self.version += 1;
        let blocks = self.blocks_at_mut(at);
        blocks.push(b);
        blocks.len() - 1
    }

    pub fn note(&mut self, kind: Kind, text: impl Into<String>) {
        self.push(Block::new(kind, text));
    }

    /// Tell the tab's user `e`: shown here, and (a host's tab) in each window showing it.
    pub fn tell(&mut self, e: Event) {
        if let Some(l) = self.log.as_mut()
            && let Ok(v) = serde_json::to_value(&e)
        {
            l.push(serde_json::json!({"tell": v}));
        }
        self.told(e, false, false);
    }

    /// `e` shown here (`old`: from before this window opened the tab, so nothing pops up for it
    /// and no tab is opened for it; `host`: its host told it).
    pub(crate) fn told(&mut self, e: Event, old: bool, host: bool) {
        match e {
            Event::Note(kind, text) => self.note(kind, text),
            Event::Notice(..) | Event::Opened(_) | Event::Waiting(_) if old => {}
            Event::Notice(title, line) => {
                self.notice = Some((title, line));
                self.attention = true;
            }
            e => self.events.push((e, host)),
        }
        self.version += 1;
    }

    /// (Re)start the engine: kills the old one, optionally resuming (or forking) a stored session.
    /// Started (made in `top`) making worktree `name` at `path`: its engine makes it, so Claude
    /// Code's worktree hooks and .worktreeinclude apply, and the tab works there from then on,
    /// restarts and resumes included.
    pub fn start_making_worktree(&mut self, top: &std::path::Path, name: &str, path: &std::path::Path) {
        let base = crate::worktree::branch(top).unwrap_or_else(|| "HEAD".into());
        self.opts.worktree = Some(name.to_string());
        self.start(None, false);
        self.opts.worktree = None;
        self.cwd = path.to_path_buf();
        self.opts.cwd = path.to_path_buf();
        self.worktree =
            Some(crate::worktree::Worktree { top: top.to_path_buf(), name: name.to_string(), path: path.to_path_buf(), branch: format!("worktree-{name}"), base: base.clone(), created: true });
        self.note(
            Kind::Sys,
            format!(
                "⑂ A worktree of {}: {}, on branch worktree-{name} from {base}. Claude works there, and the folder itself is left alone. Closing the tab removes the worktree if nothing was done in it; otherwise it's kept (/worktree lists them).",
                crate::config::tilde(top),
                crate::config::tilde(path)
            ),
        );
    }

    pub fn start(&mut self, resume: Option<String>, fork: bool) {
        // The conversation it's on from now (the engine only says so when its next turn starts;
        // a copy gets an id of its own then).
        if let Some(id) = &resume {
            self.session_id = if fork { String::new() } else { id.clone() };
        }
        // A host's tab: the host starts it again, and its log says when.
        if let Some(l) = self.engine.as_ref().and_then(Engine::link) {
            l.restart(resume.as_deref(), fork);
            return;
        }
        // Running in another program already: followed, not taken on by a second engine (two
        // writing one conversation tangle it). A copy of it is a conversation of its own.
        if let Some(id) = resume.as_deref().filter(|_| !fork)
            && let Some(e) = crate::running::elsewhere(&self.account, id)
        {
            self.watch(id.to_string(), e);
            return;
        }
        self.end_watch();
        self.engine = None;
        self.engine_gen += 1;
        self.agents.engine_gone(crate::agents::now_ms());
        // What the engine this replaces was asked, it can't answer now.
        self.pending.clear();
        self.end_tagged("the work session's engine restarted before it answered");
        // Project memory's card: at a new conversation's first prompt (one resumed, or its engine
        // started again, has had its bearings).
        if resume.is_none() {
            (self.map_due, self.compacted_at) = (true, self.blocks.len());
        }
        // Crud-Code's own tools: show_files in every tab; ask_work in personal ones, with handoffs on.
        // Its tools always in Claude's list, not behind tool search: asked to show files in any
        // words, Claude knows it can.
        let mut servers = serde_json::json!({HANDOFF_SERVER: {"type": "sdk", "name": HANDOFF_SERVER, "alwaysLoad": true}});
        // Crud-Edit's, where it's installed: behind tool search (its tools are many, and wanted
        // only for documents).
        self.edit_on = !self.tool_off(crate::crudedit::SWITCH) && self.link().is_none() && crate::crudedit::available();
        self.edit_listed = None;
        if self.edit_on {
            servers[crate::crudedit::SERVER] = serde_json::json!({"type": "sdk", "name": crate::crudedit::SERVER});
            crate::crudedit::look();
        }
        self.opts.mcp_config = Some(serde_json::json!({ "mcpServers": servers }).to_string());
        // A handoff waits on a whole work turn: don't let the tool call time out under it.
        if self.handoff_tool && !self.opts.env.iter().any(|(k, _)| k == "MCP_TOOL_TIMEOUT") {
            self.opts.env.push(("MCP_TOOL_TIMEOUT".into(), "21600000".into()));
        }
        if let Some(why) = self.blocked.clone() {
            self.alive = false;
            self.status = "no engine".into();
            self.note(Kind::Error, why);
            self.version += 1;
            return;
        }
        self.opts.sandbox = self.sandbox.as_ref().map(|p| {
            let uid = crate::sandbox::uid();
            let mut a = crate::sandbox::bwrap_args(p, &crate::config::home(), uid);
            if let Some(d) = self.door.as_ref().filter(|_| p.kind == crate::sandbox::Kind::Allow) {
                a.extend(d.args(uid));
            }
            a
        });
        // The session link and Co-Authored-By stay off Claude's commits unless the account turns
        // them on (Settings › Claude Code).
        let user = std::fs::read_to_string(self.account.dir().join("settings.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
        let mut over = crate::engine::attribution_off(&user).and_then(|v| v.as_object().cloned()).unwrap_or_default();
        over.extend(self.usage.clone());
        self.opts.settings = (!over.is_empty()).then(|| Value::Object(over).to_string());
        if let Some(p) = &self.sandbox
            && !self.sandbox_said
        {
            self.sandbox_said = true;
            let d = crate::sandbox::describe(p);
            self.note(Kind::Sys, format!("⛉ {d}"));
        }
        self.opts.suggestions = self.suggestions;
        let resumed = resume.as_deref().filter(|id| !id.is_empty() && !fork);
        self.engine_id = resumed.map_or_else(crate::protocol::new_uuid, String::from);
        self.opts.session_id = resumed.is_none().then(|| self.engine_id.clone());
        self.opts.resume = resume;
        self.opts.fork = fork;
        self.opts.resume_at = self.resume_at.take().filter(|_| self.opts.resume.is_some());
        self.opts.permission_mode = self.permission_mode.clone();
        self.reset_turns();
        if let Some(l) = self.log.as_mut() {
            l.push(serde_json::json!({"restart": true}));
        }
        match Engine::spawn(&self.opts, self.wake.clone()) {
            Ok(e) => {
                self.engine = Some(e);
                self.alive = true;
                self.status = "starting".into();
                let id = self.id("init");
                let hooks = if self.tool_off(crate::codemap::NAME) {
                    serde_json::json!({})
                } else {
                    serde_json::json!({"UserPromptSubmit": [{"hookCallbackIds": [MAP_HOOK]}], "SessionStart": [{"hookCallbackIds": [MAP_HOOK]}]})
                };
                let servers: &[&str] = if self.edit_on { &[HANDOFF_SERVER, crate::crudedit::SERVER] } else { &[HANDOFF_SERVER] };
                self.send(&protocol::initialize_with(&id, servers, hooks, self.agent_views));
                // Usage and context before the first message, not after it.
                self.request(Req::Usage { show: false });
                self.request(Req::Context { show: false, memory: false });
                self.request(Req::Settings);
            }
            Err(e) => {
                self.alive = false;
                self.status = "no engine".into();
                self.note(Kind::Error, format!("couldn't start {}: {e}", self.opts.bin));
            }
        }
        self.version += 1;
    }

    /// Continue (or, `fork`, branch from) stored session `id`, showing its transcript `blocks`.
    /// The session has a new name: the tab shows it, and a kept scratch chat is listed under it.
    pub fn renamed(&mut self, name: &str) {
        self.name = Some(name.to_string());
        if self.scratch && self.kept {
            self.scratch_name = Some(name.to_string());
            crate::scratch::keep(&self.cwd, name);
        }
    }

    pub fn resume(&mut self, id: String, fork: bool, blocks: Vec<Block>) {
        self.name = None;
        self.titled = None;
        self.blocks = blocks;
        self.forget_agents();
        self.writing.clear();
        self.reindex();
        self.context_tokens = 0;
        self.cache_from = None;
        self.cost = 0.0;
        self.duration_ms = 0.0;
        self.session_id = if fork { String::new() } else { id.clone() };
        self.start(Some(id), fork);
    }

    /// Put `front` in place of the first `n` blocks (a transcript read back, or read further: its
    /// end first, then the whole): what was said since stays as it is, after it. Returns how far
    /// those later blocks moved.
    pub fn splice_front(&mut self, n: usize, front: Vec<Block>) -> isize {
        let n = n.min(self.blocks.len());
        let by = front.len() as isize - n as isize;
        let moved = |i: usize| if i >= n { (i as isize + by) as usize } else { i };
        self.blocks.splice(0..n, front);
        self.cur_text = self.cur_text.map(moved);
        self.cur_think = self.cur_think.map(moved);
        for q in &mut self.queue {
            q.2 = moved(q.2);
        }
        self.reindex();
        by
    }

    /// A host tab's panel: in its log for windows on other computers (a live one kept, for them
    /// to ask for its figures).
    fn share(&mut self, key: &str, p: &std::sync::Arc<crate::panel::Panel>) {
        let Some(l) = self.log.as_mut() else { return };
        if let Some(w) = p.to_wire() {
            l.push(serde_json::json!({"panel": key, "wire": w}));
        }
        if matches!(**p, crate::panel::Panel::Processes(_)) {
            self.shared.insert(key.to_string(), p.clone());
        }
    }

    /// Rebuild the tool indexes after the blocks were replaced wholesale.
    /// Tool calls shown while being written that never came whole: gone.
    fn drop_unwritten(&mut self) {
        if self.writing.is_empty() {
            return;
        }
        let w = std::mem::take(&mut self.writing);
        self.blocks.retain(|b| !(b.kind == Kind::Tool && b.input.is_none() && b.tool_use_id.as_ref().is_some_and(|id| w.contains(id))));
        for id in &w {
            self.seen_tools.remove(id);
            self.tool_names.remove(id);
        }
        self.version += 1;
    }

    pub fn reindex(&mut self) {
        self.seen_tools = self.all_blocks().filter_map(|b| b.tool_use_id.clone()).collect();
        self.tool_names = self.all_blocks().filter(|b| b.kind == Kind::Tool).filter_map(|b| Some((b.tool_use_id.clone()?, b.tool.clone()?))).collect();
        let reads: HashMap<String, Value> =
            self.blocks.iter().filter(|b| b.kind == Kind::Tool && keeps_input(b.tool.as_deref())).filter_map(|b| Some((b.tool_use_id.clone()?, b.input.clone()?))).collect();
        for b in &mut self.blocks {
            if b.kind == Kind::Result && b.input.is_none() && keeps_input(b.tool.as_deref()) {
                b.input = b.tool_use_id.as_ref().and_then(|id| reads.get(id)).cloned();
            }
            // A report is drawn from what Claude sent: a resumed one shows again.
            if b.kind == Kind::Result
                && !b.is_error
                && b.panel.is_none()
                && b.tool.as_deref() == Some(crate::report::TOOL)
                && let Some(input) = &b.input
            {
                b.panel = Some(std::sync::Arc::new(crate::panel::Panel::Report(crate::report::Report::new(input))));
            }
            if b.kind == Kind::Result
                && !b.is_error
                && b.panel.is_none()
                && b.tool.as_deref() == Some(crate::tree::TOOL)
                && let Some(input) = &b.input
            {
                b.panel = Some(std::sync::Arc::new(crate::panel::Panel::Tree(crate::tree::Tree::new(input))));
            }
            if b.kind == Kind::Result
                && !b.is_error
                && b.panel.is_none()
                && b.tool.as_deref() == Some(crate::diagram::TOOL)
                && let Some(input) = &b.input
            {
                b.panel = Some(std::sync::Arc::new(crate::panel::Panel::Diagram(crate::diagram::Diagram::new(input, self.wake.clone()))));
            }
            // So is a table given its rows (one from a file would need reading again).
            if b.kind == Kind::Result
                && !b.is_error
                && b.panel.is_none()
                && b.tool.as_deref() == Some(crate::table::TOOL)
                && let Some(input) = &b.input
                && input.get("path").is_none()
                && let Ok(t) = crate::table::Table::new(input, None)
            {
                b.panel = Some(std::sync::Arc::new(crate::panel::Panel::Table(t)));
            }
        }
        self.version += 1;
    }

    /// How long Claude's prompt cache keeps the conversation after a turn, in seconds (Claude
    /// Code's promptCacheTtl, or CLAUDE_CODE_PROMPT_CACHE_TTL, which wins): an hour on a plan, 5
    /// minutes if set so or on extra usage (where an hour isn't kept).
    pub fn cache_ttl(&self) -> i64 {
        let eff = self.settings_detail.as_ref().and_then(|d| d.get("effective"));
        let from_env = |k: &str| eff.and_then(|e| e.get("env")).and_then(|e| e.get(k)).and_then(Value::as_str).map(String::from).or_else(|| std::env::var(k).ok());
        let set = from_env("CLAUDE_CODE_PROMPT_CACHE_TTL").or_else(|| eff.and_then(|e| e.get("promptCacheTtl")).and_then(Value::as_str).map(String::from));
        if self.overage || set.as_deref().map(str::trim) == Some("5m") { 300 } else { 3600 }
    }

    /// When the prompt cache lets the conversation go (epoch seconds): from the last turn's end,
    /// or in a conversation resumed and not added to yet, Claude's last reply.
    pub fn cache_until(&self) -> Option<i64> {
        let from = self.cache_from.or_else(|| self.blocks.iter().rev().find(|b| b.kind == Kind::Assistant).and_then(|b| b.at))?;
        Some(from + self.cache_ttl())
    }

    /// A fresh conversation (/clear): transcript and counters gone, a new engine.
    pub fn clear(&mut self) {
        self.name = None;
        self.titled = None;
        self.blocks.clear();
        self.forget_agents();
        self.writing.clear();
        self.seen_tools.clear();
        self.tool_names.clear();
        self.session_id.clear();
        self.context_tokens = 0;
        self.cache_from = None;
        self.cost = 0.0;
        self.duration_ms = 0.0;
        self.start(None, false);
    }

    /// Branch the current conversation into a new session (transcript kept).
    pub fn branch(&mut self) -> bool {
        if self.session_id.is_empty() {
            return false;
        }
        let id = std::mem::take(&mut self.session_id);
        self.start(Some(id), true);
        true
    }

    /// Restart on the same conversation (after changing the model, effort, …).
    pub fn restart(&mut self) {
        let id = (!self.session_id.is_empty()).then(|| self.session_id.clone());
        self.start(id, false);
    }

    /// Handle everything the engine has sent. True if anything changed.
    pub fn pump(&mut self) -> bool {
        let jobs = self.finish_jobs() | self.pump_watch();
        let Some(e) = self.engine.as_ref() else { return jobs };
        let evs = e.drain();
        if evs.is_empty() {
            return jobs;
        }
        for ev in evs {
            match ev {
                Ev::Line(v) => {
                    if let Some(l) = self.log.as_mut() {
                        l.push(serde_json::json!({"o": v.clone()}));
                    }
                    self.apply(protocol::parse(v));
                }
                Ev::Sent(v) => self.took_sent(&v),
                Ev::Watch(w) => self.hosted_watch(w),
                Ev::Followed(lines) => self.hosted_lines(lines),
                Ev::Link(up) => {
                    self.status = if !up {
                        "reconnecting"
                    } else if self.busy {
                        "responding"
                    } else {
                        "idle"
                    }
                    .into();
                }
                Ev::Restart => {
                    // (What its host asked for the engine before is gone with it: a host taking
                    // over doesn't ask again.)
                    self.events.push((Event::Ask(None), true));
                    self.pending.clear();
                    self.reset_turns();
                    self.agents.engine_gone(crate::agents::now_ms());
                    self.alive = true;
                    self.status = "starting".into();
                }
                Ev::Switched => {
                    self.blocks.clear();
                    self.forget_agents();
                    self.writing.clear();
                    self.seen_tools.clear();
                    self.tool_names.clear();
                    self.context_tokens = 0;
                    self.cache_from = None;
                    self.reload_history = true;
                }
                Ev::Git(dir, changes) => {
                    self.git_wanted = Some((dir, changes));
                    self.version += 1;
                }
                Ev::Panel(key, p) => {
                    // One typed as a command here (show_here), waiting for its host's.
                    let here = self.blocks.iter().filter(|b| b.kind == Kind::Tool && b.tool_use_id.as_deref().is_some_and(|i| i.starts_with("crud-here-"))).find_map(|t| {
                        let (tool, input) = (t.tool.as_deref()?, t.input.as_ref()?);
                        (crate::panel::key(tool, input) == key).then(|| t.tool_use_id.clone()).flatten()
                    });
                    let waiting = here.filter(|id| self.blocks.iter().any(|b| b.kind == Kind::Result && b.tool_use_id.as_deref() == Some(id.as_str()) && b.panel.is_none()));
                    match waiting {
                        Some(id) => self.here_shown(&id, p),
                        None => {
                            self.panels.insert(key, p);
                        }
                    }
                }
                Ev::Files(id, browse, pics) => {
                    if let Some(b) = self.result_mut(&id) {
                        b.pics = pics;
                        b.browse = browse.map(Box::new);
                        self.version += 1;
                    }
                }
                Ev::Tell(e, old) => self.told(e, old, true),
                Ev::Junk => {}
                Ev::Closed => self.engine_closed(),
            }
        }
        self.version += 1;
        true
    }

    /// What project memory may see of this tab's project: its account, folder and sandbox.
    fn map_scope(&self) -> crate::codemap::Scope {
        let policy = self.sandbox.clone();
        let (home, uid) = (crate::config::home(), crate::sandbox::uid());
        crate::codemap::Scope {
            account: self.account.name.clone(),
            config_dir: self.account.dir(),
            cwd: self.cwd.clone(),
            sandbox: self.opts.sandbox.clone(),
            sees: std::sync::Arc::new(move |p: &std::path::Path| policy.as_ref().is_none_or(|x| x.sees(p, &home, uid))),
        }
    }

    /// Paths this conversation named (its prompts and its tools' inputs, the latest first), for
    /// lookup to find the other projects it works in.
    fn places(&self) -> Vec<String> {
        let mut texts: Vec<&str> = Vec::new();
        let agents = self.agents.list.iter().rev().flat_map(|a| a.blocks.iter().rev().take(100));
        for b in self.blocks.iter().rev().take(400).chain(agents) {
            match (&b.kind, &b.input) {
                (Kind::User, _) => texts.push(&b.text),
                (Kind::Tool, Some(Value::Object(o))) => {
                    for (k, v) in o {
                        match v {
                            _ if matches!(k.as_str(), "content" | "old_string" | "new_string") => {}
                            Value::String(s) => texts.push(s),
                            Value::Array(a) => texts.extend(a.iter().filter_map(Value::as_str)),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        crate::codemap::places(texts.into_iter())
    }

    /// What was worked on since the last compaction (or the conversation's start), its agents'
    /// work included.
    fn worked(&self) -> crate::codemap::Worked {
        let own = &self.blocks[self.compacted_at.min(self.blocks.len())..];
        let since = own.first().and_then(|b| b.at);
        let agents = self.agents.list.iter().flat_map(|a| &a.blocks).filter(|b| since.is_some() && b.at >= since);
        let mut calls: Vec<&Block> = own.iter().filter(|b| b.kind == Kind::Tool).collect();
        let mut theirs = agents.filter(|b| b.kind == Kind::Tool).peekable();
        if theirs.peek().is_some() {
            calls.extend(theirs);
            calls.sort_by_key(|b| b.at);
        }
        crate::codemap::worked(calls.into_iter().filter_map(|b| Some((b.tool.as_deref()?, b.input.as_ref()?))))
    }

    /// A hook Crud-Code registered, run: project memory's card at the conversation's first
    /// prompt (or after a /clear), and after a compaction with where what was worked on is now.
    /// Anything else, or with project memory off: nothing added.
    fn hook(&mut self, request_id: &str, callback_id: &str, input: &Value) {
        let event = input["hook_event_name"].as_str().unwrap_or("").to_string();
        let source = input["source"].as_str().unwrap_or("");
        if event == "SessionStart" && matches!(source, "compact" | "clear") {
            self.map_due = true;
            if source == "clear" {
                self.compacted_at = self.blocks.len();
            }
        }
        if callback_id != MAP_HOOK || self.tool_off(crate::codemap::NAME) || !self.map_due {
            self.send(&protocol::hook_reply(request_id, &event, None));
            return;
        }
        self.map_due = false;
        let worked = (source == "compact").then(|| self.worked());
        let (scope, check) = (self.map_scope(), crate::checks::get("", &self.cwd));
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = self.wake.clone();
        // A first map that isn't made in time goes on being made; the card comes with the next
        // prompt instead of keeping this one waiting.
        std::thread::spawn(move || {
            let (made, card) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = made.send(crate::codemap::card(&scope, worked.as_ref(), check.as_deref()));
            });
            let _ = tx.send(card.recv_timeout(crate::codemap::CARD_WAIT).map_err(|_| ()));
            wake();
        });
        self.hook_jobs.push((request_id.to_string(), event, rx));
    }

    /// Whether a display tool's work is still going (a snapshot waits for it).
    pub fn working(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Display tools' work that's done: Claude answered, what it shows kept for its result.
    fn finish_jobs(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        // Project memory's cards: the hooks that asked for them answered.
        let mut cards = Vec::new();
        self.hook_jobs.retain(|(rid, event, rx)| match rx.try_recv() {
            Ok(card) => {
                cards.push((rid.clone(), event.clone(), card));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                cards.push((rid.clone(), event.clone(), Ok(None)));
                false
            }
        });
        for (rid, event, card) in cards {
            // Not ready in time: due at the next prompt.
            self.map_due |= card.is_err();
            self.send(&protocol::hook_reply(&rid, &event, card.ok().flatten().as_deref()));
        }
        // Crud-Edit's answers; its tools changed since the engine listed them: it's told.
        let mut relayed = Vec::new();
        self.edit_jobs.retain(|(rid, rx)| match rx.try_recv() {
            Ok(rpc) => {
                relayed.push((rid.clone(), rpc));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        let edits = !relayed.is_empty();
        for (rid, rpc) in relayed {
            self.answer_engine(&protocol::mcp_reply(&rid, rpc));
        }
        if self.edit_listed.is_some_and(|n| n != crate::crudedit::changed()) {
            self.edit_listed = None;
            self.tools_changed(crate::crudedit::SERVER);
        }
        let mut done = Vec::new();
        self.jobs.retain(|j| match j.rx.try_recv() {
            Ok(d) => {
                done.push((j.request_id.clone(), j.rpc_id.clone(), j.key.clone(), j.here.clone(), d));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                let d = crate::panel::Done { text: "It stopped before it finished.".into(), is_error: true, panel: None };
                done.push((j.request_id.clone(), j.rpc_id.clone(), j.key.clone(), j.here.clone(), d));
                false
            }
        });
        let any = edits || !done.is_empty();
        for (request_id, rpc_id, key, here, d) in done {
            let p = d.panel.map(std::sync::Arc::new);
            if let Some(p) = &p {
                self.share(&key, p);
            }
            match here {
                // Typed as a command: shown in its place (or why not), and that's all. (A host's
                // tab: its host has started it; the panel comes as Ev::Panel.)
                Some(id) => match p {
                    Some(p) => self.here_shown(&id, p),
                    None if d.is_error || !d.text.is_empty() => {
                        if let Some(b) = self.blocks.iter_mut().rev().find(|b| b.kind == Kind::Result && b.tool_use_id.as_deref() == Some(id.as_str()) && b.panel.is_none()) {
                            (b.text, b.is_error) = (d.text, d.is_error);
                        }
                    }
                    None => {}
                },
                None => {
                    if let Some(p) = p {
                        self.panels.insert(key, p);
                    }
                    let rpc = serde_json::json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"content": [{"type": "text", "text": d.text}], "isError": d.is_error}});
                    self.answer_engine(&protocol::mcp_reply(&request_id, rpc));
                }
            }
        }
        any
    }

    /// Work for a display tool's call, off the window's thread; Claude's answer waits for it.
    fn start_job(&mut self, request_id: String, rpc_id: Value, tool: &str, args: &Value, work: Work) {
        // Another computer's tab: its tools run there, not here.
        if self.elsewhere() {
            return;
        }
        self.run_job(ToolJob { request_id, rpc_id, key: crate::panel::key(tool, args), rx: std::sync::mpsc::channel().1, here: None }, work);
    }

    fn run_job(&mut self, mut job: ToolJob, work: Work) {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            wake();
        });
        job.rx = rx;
        self.jobs.push(job);
    }

    /// What a display tool (PANEL_TOOLS) works out for `args`, to run off the window's thread.
    fn panel_work(&self, name: &str, args: &Value) -> Option<Work> {
        use crate::panel::{Done, Panel};
        let (cwd, sandbox, input) = (self.cwd.clone(), self.opts.sandbox.clone(), args.clone());
        Some(match name {
            "show_sanitizer" => Box::new(move || {
                let (text, is_error, log) = crate::sanitizer::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: log.map(|l| Panel::Sanitizer(crate::sanitizer::Shown::new(l))) }
            }),
            "show_problems" => Box::new(move || {
                let (text, is_error, found) = crate::problems::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: found.map(|f| Panel::Problems(crate::problems::Shown::new(f))) }
            }),
            // Sampled twice (CPU is a rate); a sandboxed tab sees only what's in its sandbox.
            "show_processes" => {
                let root = if self.sandbox.is_some() { Some(self.engine_pid().unwrap_or(u32::MAX)) } else { None };
                let (spec, wake) = (crate::procs::Spec::from(args, root), self.wake.clone());
                Box::new(move || match spec.problem.clone() {
                    Some(why) => Done { text: why, is_error: true, panel: None },
                    None => {
                        let live = crate::procs::Live::new(spec, wake);
                        Done { text: live.reply(), is_error: false, panel: Some(Panel::Processes(std::sync::Arc::new(live))) }
                    }
                })
            }
            "show_table" => Box::new(move || {
                let (text, is_error, t) = crate::table::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: t.map(Panel::Table) }
            }),
            // gh: in a work tab, inside its sandbox, as its own login.
            "show_github" => {
                let ctx = crate::github::Ctx { sandbox, gh_dir: self.opts.env.iter().find(|(k, _)| k == "GH_CONFIG_DIR").map(|(_, v)| v.clone()) };
                Box::new(move || {
                    let (text, is_error, shown) = crate::github::run(&input, &ctx);
                    Done { text, is_error, panel: shown.map(Panel::Github) }
                })
            }
            "show_packages" => Box::new(move || {
                let (text, is_error, r) = crate::packages::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: r.map(Panel::Report) }
            }),
            "show_system" => Box::new(move || {
                let (text, is_error, r) = crate::system::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: r.map(Panel::Report) }
            }),
            "show_network" => Box::new(move || {
                let (text, is_error, r) = crate::network::run(&input, sandbox.as_deref());
                Done { text, is_error, panel: r.map(Panel::Report) }
            }),
            "show_bench" => Box::new(move || {
                let (text, is_error, r) = crate::bench::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: r.map(Panel::Report) }
            }),
            "show_json" => Box::new(move || {
                let (text, is_error, r) = crate::jsonview::run(&input, &cwd, sandbox.as_deref());
                Done { text, is_error, panel: r.map(Panel::Report) }
            }),
            "show_profile" => Box::new(move || {
                let (text, is_error, p) = crate::profile::run(&input, sandbox.as_deref());
                Done { text, is_error, panel: p.map(Panel::Profile) }
            }),
            // Only words for Claude; a path it names must be in the tab's sandbox.
            crate::manpage::TOOL => Box::new(move || crate::manpage::run(&input, sandbox.as_deref())),
            crate::codemap::NAME => {
                let (scope, places) = (self.map_scope(), self.places());
                Box::new(move || {
                    let (text, is_error) = crate::codemap::lookup(&input, &scope, &places);
                    Done { text, is_error, panel: None }
                })
            }
            // show_map and `/map`: a project's map as a report (this tab's, or a folder's), or
            // names looked up as Claude would be told.
            crate::codemap::MAP_COMMAND => {
                let (mut scope, places) = (self.map_scope(), self.places());
                // How this conversation found its way about, for the map to say.
                let back: HashMap<&str, &str> = self.blocks.iter().filter(|b| b.kind == Kind::Result).filter_map(|b| Some((b.tool_use_id.as_deref()?, b.text.as_str()))).collect();
                let used = crate::codemap::used(
                    self.blocks
                        .iter()
                        .filter(|b| b.kind == Kind::Tool)
                        .filter_map(|b| Some((b.tool.as_deref()?, b.input.as_ref()?, b.tool_use_id.as_deref().and_then(|id| back.get(id).copied()).unwrap_or("")))),
                );
                Box::new(move || {
                    let names: Vec<&str> = input["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let one = (names.len() == 1).then(|| names[0]).filter(|n| crate::codemap::folder(n, &scope.cwd).is_some());
                    match input["path"].as_str().or(one) {
                        Some(f) => match crate::codemap::folder(f, &scope.cwd).filter(|p| (scope.sees)(p)) {
                            Some(p) => scope.cwd = p,
                            None => return Done { text: format!("{f}: no such folder here."), is_error: true, panel: None },
                        },
                        None if !names.is_empty() => {
                            let (text, is_error) = crate::codemap::lookup(&input, &scope, &places);
                            return Done { text, is_error, panel: None };
                        }
                        None => {}
                    }
                    let spec = crate::codemap::report(&scope, Some(&used));
                    let text = format!("{}: {}", spec["title"].as_str().unwrap_or(""), spec["summary"].as_str().unwrap_or(""));
                    Done { text, is_error: false, panel: Some(Panel::Report(crate::report::Report::new(&spec))) }
                })
            }
            "local_docs" => {
                let policy = self.sandbox.clone();
                Box::new(move || {
                    let (home, uid) = (crate::config::home(), crate::sandbox::uid());
                    let sees = |p: &std::path::Path| policy.as_ref().is_none_or(|x| x.sees(p, &home, uid));
                    let (text, is_error) = crate::docs::run(&input, &cwd, sandbox.as_deref(), &sees);
                    Done { text, is_error, panel: None }
                })
            }
            _ => return None,
        })
    }

    /// A display tool's panel typed as a command, for the user alone: nothing goes to Claude and
    /// nothing of the plan is used. A host's tab asks its host, which works it out where the tab
    /// runs and shares the panel as it shares Claude's.
    pub fn show_here(&mut self, name: &str, args: Value) -> bool {
        if !PANEL_TOOLS.contains(&name) {
            return false;
        }
        let work = match self.asker() {
            Some(a) => asked(a, serde_json::json!({"op": "tool", "name": name, "args": args})),
            None => match self.panel_work(name, &args) {
                Some(w) => w,
                None => return false,
            },
        };
        self.here(name, args, work);
        true
    }

    /// `/check`: `cmd` run where the tab runs (in its sandbox, if any), and what went wrong in it
    /// shown as show_problems shows it. Nothing goes to Claude; if it went wrong, what it found
    /// is put in the input box (check_failed) for the user to send.
    pub fn check_here(&mut self, cmd: &str) {
        let args = serde_json::json!({"check": cmd});
        let work = match self.asker() {
            Some(a) => asked(a, serde_json::json!({"op": "check", "cmd": cmd})),
            None => {
                let (cmd, cwd, sandbox) = (cmd.to_string(), self.cwd.clone(), self.opts.sandbox.clone());
                Box::new(move || {
                    let (log, code) = crate::place::run_check(&cmd, &cwd, sandbox.as_deref(), &crate::config::cache_dir().join("checks"));
                    let mut input = serde_json::json!({"path": log, "title": cmd});
                    if let Some(c) = code {
                        input["exit_code"] = c.into();
                    }
                    // (The log is Crud-Code's, outside any sandbox.)
                    let (text, is_error, found) = crate::problems::run(&input, &cwd, None);
                    crate::panel::Done { text, is_error, panel: found.map(|f| crate::panel::Panel::Problems(crate::problems::Shown::new(f))) }
                })
            }
        };
        self.here("show_problems", args, work);
    }

    /// A tool's call and its result typed here (show_here, check_here), the result in once
    /// `work` is done (a host's tab: once its host shares the panel).
    fn here(&mut self, name: &str, args: Value, work: Work) {
        let id = format!("crud-here-{}", self.blocks.len());
        let tool = format!("mcp__crud__{name}");
        let mut call = Block::new(Kind::Tool, &tool);
        (call.tool, call.input, call.tool_use_id) = (Some(tool.clone()), Some(args.clone()), Some(id.clone()));
        let mut shown = Block::new(Kind::Result, "running…");
        (shown.tool, shown.tool_use_id) = (Some(tool), Some(id.clone()));
        self.push(call);
        self.push(shown);
        let key = crate::panel::key(name, &args);
        self.run_job(ToolJob { request_id: String::new(), rpc_id: Value::Null, key, rx: std::sync::mpsc::channel().1, here: Some(id) }, work);
    }

    /// A panel come for a result typed here: in its place, and a check that went wrong said in
    /// the input box.
    fn here_shown(&mut self, id: &str, p: std::sync::Arc<crate::panel::Panel>) {
        let check = self.blocks.iter().rev().find(|b| b.kind == Kind::Tool && b.tool_use_id.as_deref() == Some(id)).and_then(|b| b.input.as_ref()).is_some_and(|i| i.get("check").is_some());
        if check
            && let crate::panel::Panel::Problems(sh) = &*p
            && sh.found.failed_run()
        {
            self.check_failed = Some(sh.found.for_claude());
        }
        if let Some(b) = self.blocks.iter_mut().rev().find(|b| b.kind == Kind::Result && b.tool_use_id.as_deref() == Some(id)) {
            b.panel = Some(p);
            b.text.clear();
            b.is_error = false;
        }
        self.version += 1;
    }

    /// A tagged turn (and any queued ones) won't finish: tell whoever is waiting.
    fn end_tagged(&mut self, why: &str) {
        for tag in [std::mem::take(&mut self.cur_tag), std::mem::take(&mut self.held_tag)] {
            if tag != 0 {
                self.tagged_done.push((tag, why.to_string(), true));
            }
        }
        for (_, _, _, tag) in &self.queue {
            if *tag != 0 {
                self.tagged_done.push((*tag, why.to_string(), true));
            }
        }
    }

    /// Answer a handoff's call (one its host handed this window: through the host).
    pub fn mcp_result(&mut self, call: &McpCall, text: &str, is_error: bool) {
        if call.relayed {
            let rpc = serde_json::json!({"jsonrpc": "2.0", "id": call.rpc_id, "result": {"content": [{"type": "text", "text": text}], "isError": is_error}});
            self.send(&protocol::mcp_reply(&call.request_id, rpc));
            return;
        }
        self.mcp_answer(&call.request_id, &call.rpc_id, text, is_error);
    }

    /// What wakes the window (or host) this tab is in.
    pub fn waker(&self) -> Waker {
        self.wake.clone()
    }

    pub fn mcp_answer(&mut self, request_id: &str, rpc_id: &Value, text: &str, is_error: bool) {
        let rpc = serde_json::json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"content": [{"type": "text", "text": text}], "isError": is_error}});
        self.answer_engine(&protocol::mcp_reply(request_id, rpc));
    }

    fn mcp(&mut self, request_id: String, server: String, m: Value) {
        let method = m.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let id = m.get("id").cloned();
        let reply = |result: Value| serde_json::json!({"jsonrpc": "2.0", "id": id.clone().unwrap_or(Value::Null), "result": result});
        let rpc = match (method.as_str(), &id) {
            _ if server == crate::crudedit::SERVER && self.edit_on => match self.edit_mcp(&request_id, &m) {
                Some(rpc) => rpc,
                None => return,
            },
            _ if server != HANDOFF_SERVER => {
                serde_json::json!({"jsonrpc": "2.0", "id": id.clone().unwrap_or(Value::Null), "error": {"code": -32601, "message": "unknown server"}})
            }
            ("initialize", _) => {
                let said = [
                    Some(INSTRUCTIONS),
                    (!self.tool_off("show_tree")).then_some(TREE_FIRST),
                    (!self.tool_off("show_diagram")).then_some(DIAGRAM_FIRST),
                    (!self.tool_off("local_docs")).then_some(DOCS_FIRST),
                    (!self.tool_off(crate::codemap::NAME)).then_some(MAP_FIRST),
                ];
                let instructions = said.into_iter().flatten().collect::<Vec<_>>().join(" ");
                reply(serde_json::json!({
                    "protocolVersion": m["params"].get("protocolVersion").cloned().unwrap_or_else(|| "2025-06-18".into()),
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "crud-code", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": instructions
                }))
            }
            ("tools/list", _) => {
                let mut tools = vec![
                    show_files_tool(),
                    show_git_tool(),
                    crate::report::definition(),
                    crate::tree::definition(),
                    crate::diagram::definition(),
                    crate::sanitizer::definition(),
                    crate::procs::definition(),
                    crate::profile::definition(),
                    crate::github::definition(),
                    crate::table::definition(),
                    crate::problems::definition(),
                    crate::bench::definition(),
                ];
                if crate::packages::available() {
                    tools.push(crate::packages::definition());
                }
                tools.extend([
                    crate::system::definition(),
                    crate::network::definition(),
                    crate::jsonview::definition(),
                    crate::docs::definition(),
                    crate::codemap::definition(),
                    crate::codemap::map_definition(),
                ]);
                if self.about_tool {
                    tools.push(about_tool());
                }
                // (Not from a scratch tab: one doesn't make more.)
                if self.scratch_tool && !self.scratch {
                    tools.push(ask_scratch_tool());
                }
                if self.tab_tool {
                    tools.push(ask_tab_tool());
                }
                tools.retain(|t| !self.tool_off(t["name"].as_str().unwrap_or("")));
                if self.handoff_tool {
                    tools.push(ask_work_tool());
                }
                self.tools_listed = true;
                reply(serde_json::json!({ "tools": tools }))
            }
            // Switched off since the engine listed them (it's told, but may not have asked again).
            ("tools/call", Some(_)) if self.tool_off(m["params"]["name"].as_str().unwrap_or("")) => {
                let text = format!("{} is switched off in Crud-Code's settings (Built-in tools), so it isn't available.", m["params"]["name"].as_str().unwrap_or(""));
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": true}))
            }
            // Shown as its result comes in (the previews go with it): what's there, said back.
            ("tools/call", Some(_)) if m["params"]["name"] == "show_files" => {
                let args = &m["params"]["arguments"];
                let paths = crate::thumbs::shown(args);
                let missing: Vec<String> = paths.iter().filter(|p| !p.exists()).map(|p| p.display().to_string()).collect();
                let given = args.get("paths").and_then(Value::as_array).map_or(0, Vec::len);
                let folders = paths.iter().filter(|p| p.is_dir()).count();
                let files = paths.len() - missing.len() - folders;
                let n = |k: usize, one: &str| format!("{k} {one}{}", if k == 1 { "" } else { "s" });
                let mut text = match paths.as_slice() {
                    [one] if one.is_dir() => format!("Shown to the user: the folder {}, which they can browse from there.", one.display()),
                    _ if folders > 0 => format!("Shown to the user: {} and {}.", n(files, "file"), n(folders, "folder")),
                    _ => format!("Shown to the user: {}.", n(files, "file")),
                };
                if paths.len() > missing.len() {
                    text.push_str(" They see it in the conversation: there's no need to list, describe or explain it.");
                }
                if !missing.is_empty() {
                    text.push_str(&format!(" Not found: {}.", missing.join(", ")));
                }
                if given > paths.len() {
                    text.push_str(&format!(" {} skipped (relative paths: give them absolute or ~/…; or past {}).", given - paths.len(), crate::thumbs::MOST_SHOWN));
                }
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": paths.len() == missing.len()}))
            }
            // Drawn from the call itself as its result comes in.
            ("tools/call", Some(_)) if m["params"]["name"] == "show_report" => {
                let args = &m["params"]["arguments"];
                let (text, bad) = crate::report::reply(args);
                if !bad {
                    let (key, p) = (crate::panel::key("show_report", args), std::sync::Arc::new(crate::panel::Panel::Report(crate::report::Report::new(args))));
                    self.share(&key, &p);
                    self.panels.insert(key, p);
                }
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": bad}))
            }
            ("tools/call", Some(_)) if m["params"]["name"] == "show_diagram" => {
                let args = &m["params"]["arguments"];
                let (text, bad) = crate::diagram::reply(args);
                if !bad {
                    let (key, p) = (crate::panel::key("show_diagram", args), std::sync::Arc::new(crate::panel::Panel::Diagram(crate::diagram::Diagram::new(args, self.wake.clone()))));
                    self.share(&key, &p);
                    self.panels.insert(key, p);
                }
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": bad}))
            }
            ("tools/call", Some(_)) if m["params"]["name"] == "show_tree" => {
                let args = &m["params"]["arguments"];
                let (text, bad) = crate::tree::reply(args);
                if !bad {
                    let (key, p) = (crate::panel::key("show_tree", args), std::sync::Arc::new(crate::panel::Panel::Tree(crate::tree::Tree::new(args))));
                    self.share(&key, &p);
                    self.panels.insert(key, p);
                }
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": bad}))
            }
            // Display tools that work something out: off the window's thread, inside the tab's
            // sandbox if any; Claude's answer waits for it.
            ("tools/call", Some(rpc_id)) if m["params"]["name"].as_str().is_some_and(|n| PANEL_TOOLS.contains(&n)) => {
                let args = m["params"]["arguments"].clone();
                let name = m["params"]["name"].as_str().unwrap_or("").to_string();
                if let Some(work) = self.panel_work(&name, &args) {
                    self.start_job(request_id, rpc_id.clone(), &name, &args, work);
                }
                return;
            }
            // The window knows: answered from there.
            ("tools/call", Some(rpc_id)) if m["params"]["name"] == ABOUT_TOOL && self.about_tool => {
                let view = m["params"]["arguments"]["view"].as_str().unwrap_or("features").to_string();
                self.about_calls.push((request_id, rpc_id.clone(), view));
                self.version += 1;
                return;
            }
            // (A host's tab: handed over there; this window only shows it.)
            ("tools/call", Some(rpc_id)) if m["params"]["name"] == SCRATCH_TOOL && self.scratch_tool && !self.scratch && self.hosted.is_none() => {
                let args = &m["params"]["arguments"];
                let task = args["task"].as_str().unwrap_or("").trim().to_string();
                let model = args["model"].as_str().map(str::trim).filter(|m| !m.is_empty()).map(String::from);
                // One line, short enough for a tab.
                let topic = args["topic"]
                    .as_str()
                    .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|t| !t.is_empty())
                    .map(|t| if t.chars().count() > 40 { format!("{}…", t.chars().take(39).collect::<String>().trim_end()) } else { t });
                let bad = if task.is_empty() {
                    Some("`task` is empty".to_string())
                } else {
                    model.as_deref().filter(|m| m.len() > 80 || !m.chars().all(|c| c.is_ascii_alphanumeric() || "-._[]".contains(c))).map(|m| format!("`model` {m:?} isn't a model name"))
                };
                if let Some(why) = bad {
                    reply(serde_json::json!({"content": [{"type": "text", "text": why}], "isError": true}))
                } else {
                    let tab = args["tab"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(String::from);
                    let background = args["background"].as_bool().unwrap_or(false);
                    self.mcp_calls.push(McpCall {
                        request_id,
                        rpc_id: rpc_id.clone(),
                        task,
                        folder: None,
                        scratch: true,
                        model,
                        topic,
                        tab,
                        engine: self.engine_gen,
                        background,
                        ..Default::default()
                    });
                    self.status = "handoff".into();
                    self.version += 1;
                    return;
                }
            }
            // (A host's tab: handed over there, or by the host to a window that has the tab named.)
            ("tools/call", Some(rpc_id)) if m["params"]["name"] == TAB_TOOL && self.tab_tool && self.hosted.is_none() => match tab_call(&m["params"]["arguments"]) {
                Err(why) => reply(serde_json::json!({"content": [{"type": "text", "text": why}], "isError": true})),
                Ok((tab, task, files, background)) => {
                    self.mcp_calls.push(McpCall { request_id, rpc_id: rpc_id.clone(), task, tab: Some(tab), engine: self.engine_gen, background, peer: true, files, ..Default::default() });
                    self.status = "handoff".into();
                    self.version += 1;
                    return;
                }
            },
            // The window opens it (only for the user to see).
            ("tools/call", Some(_)) if m["params"]["name"] == "show_git" => {
                let args = &m["params"]["arguments"];
                let changes = args.get("changes").and_then(Value::as_bool).unwrap_or(false);
                let path = args.get("path").and_then(Value::as_str).and_then(crate::browse::on_disk);
                // A sandboxed engine isn't told what exists outside its sandbox.
                let (text, bad) = match path {
                    None => ("`path` must be an absolute path.".to_string(), true),
                    Some(p) if self.sandbox.is_none() && !p.exists() => (format!("Not found: {}.", p.display()), true),
                    Some(p) => {
                        let dir = if p.is_file() { p.parent().map_or(p.clone(), std::path::Path::to_path_buf) } else { p.clone() };
                        let what = if changes { "the changes not committed yet" } else { "the history" };
                        let text = format!("Shown to the user: {what} of the repository at {}, on Crud-Code's git page. Nothing of it is sent to you.", dir.display());
                        // A host tab's: for the windows showing it.
                        match self.log.as_mut() {
                            Some(l) => l.push(serde_json::json!({"git": dir, "changes": changes})),
                            None => self.git_wanted = Some((dir, changes)),
                        }
                        self.version += 1;
                        (text, false)
                    }
                };
                reply(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": bad}))
            }
            ("tools/call", Some(rpc_id)) => {
                let args = &m["params"]["arguments"];
                let name = m["params"]["name"].as_str().unwrap_or("");
                let task = args.get("task").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let offered = self.handoff_tool && self.hosted.is_none();
                if name != "ask_work" || task.is_empty() || !offered {
                    let why = if name != "ask_work" || !offered { format!("no tool {name}") } else { "`task` is empty".into() };
                    reply(serde_json::json!({"content": [{"type": "text", "text": why}], "isError": true}))
                } else {
                    let folder = args.get("folder").and_then(Value::as_str).map(str::trim).filter(|f| !f.is_empty()).map(String::from);
                    let topic = args.get("topic").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
                    let background = args.get("background").and_then(Value::as_bool).unwrap_or(false);
                    self.mcp_calls.push(McpCall {
                        request_id,
                        rpc_id: rpc_id.clone(),
                        task,
                        folder,
                        scratch: false,
                        model: None,
                        topic,
                        tab: None,
                        engine: self.engine_gen,
                        background,
                        ..Default::default()
                    });
                    self.status = "handoff".into();
                    self.version += 1;
                    return;
                }
            }
            ("notifications/cancelled", None) => {
                if let Some(r) = m["params"].get("requestId") {
                    self.mcp_cancelled.push(r.clone());
                }
                serde_json::json!({"jsonrpc": "2.0", "result": {}})
            }
            (_, None) => serde_json::json!({"jsonrpc": "2.0", "result": {}}),
            (_, Some(_)) => serde_json::json!({"jsonrpc": "2.0", "id": id.clone().unwrap_or(Value::Null), "error": {"code": -32601, "message": format!("no method {method}")}}),
        };
        self.answer_engine(&protocol::mcp_reply(&request_id, rpc));
    }

    /// Crud-Edit's server: its tools as last seen, each call relayed to the app off the window's
    /// thread (None: answered when it's done, or nothing to answer).
    fn edit_mcp(&mut self, request_id: &str, m: &Value) -> Option<Value> {
        let id = m.get("id").cloned()?;
        let reply = |result: Value| serde_json::json!({"jsonrpc": "2.0", "id": id.clone(), "result": result});
        let sandboxed = self.sandbox.is_some();
        let off = self.tool_off(crate::crudedit::SWITCH);
        match m["method"].as_str().unwrap_or("") {
            "initialize" => Some(reply(serde_json::json!({
                "protocolVersion": m["params"].get("protocolVersion").cloned().unwrap_or_else(|| "2025-06-18".into()),
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": crate::crudedit::SERVER, "version": env!("CARGO_PKG_VERSION")},
                "instructions": crate::crudedit::instructions(sandboxed)
            }))),
            "tools/list" => {
                self.edit_listed = Some(crate::crudedit::changed());
                let tools = if off { Vec::new() } else { crate::crudedit::tools(sandboxed) };
                Some(reply(serde_json::json!({ "tools": tools })))
            }
            "tools/call" if off => {
                Some(reply(serde_json::json!({"content": [{"type": "text", "text": "Crud-Edit's tools are switched off in Crud-Code's settings (Built-in tools)."}], "isError": true})))
            }
            "tools/call" => {
                let tool = m["params"]["name"].as_str().unwrap_or("").to_string();
                let args = m["params"]["arguments"].clone();
                let asker = crate::crudedit::Asker {
                    name: format!("Claude ({}, {})", self.account.name, self.plain_title()),
                    sandbox: self.sandbox.clone(),
                    home: crate::config::home(),
                    uid: crate::sandbox::uid(),
                    made: self.edit_made.clone(),
                };
                let (tx, rx) = std::sync::mpsc::channel();
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(serde_json::json!({"jsonrpc": "2.0", "id": id, "result": crate::crudedit::call(&asker, &tool, args)}));
                    wake();
                });
                self.edit_jobs.push((request_id.to_string(), rx));
                None
            }
            "ping" => Some(reply(serde_json::json!({}))),
            method => Some(serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {method}")}})),
        }
    }

    fn engine_closed(&mut self) {
        // A host's tab: its engine stopped there, the tab's still there (a restart asks it to
        // start again), so the link stays.
        let (code, tail) = if self.link().is_some() {
            let Some(e) = self.engine.as_mut() else { return };
            (e.exit_code(), e.stderr_tail())
        } else {
            let Some(mut e) = self.engine.take() else { return };
            // stdout closes just before the exit; give it a moment to be reaped.
            let mut code = e.exit_code();
            for _ in 0..20 {
                if code.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
                code = e.exit_code();
            }
            (code, e.stderr_tail())
        };
        self.end_tagged("the work session's engine stopped before it answered");
        if let Some(l) = self.log.as_mut() {
            l.push(serde_json::json!({"closed": code, "stderr": tail}));
        }
        self.agents.engine_gone(crate::agents::now_ms());
        self.alive = false;
        self.busy = false;
        self.perm = None;
        self.asks.clear();
        self.status = "engine exited".into();
        let why = tail.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
        let code = code.map(|c| format!(" (exit {c})")).unwrap_or_default();
        self.note(Kind::Error, format!("the engine stopped{code}{}{why}", if why.is_empty() { "" } else { ": " }));
    }

    fn apply(&mut self, m: Msg) {
        if let Msg::System { subtype, raw } = &m {
            self.agents.system(subtype, raw);
        }
        match m {
            Msg::InitReply(r) => {
                // Project memory's map, ready before the first prompt asks for it.
                if !self.tool_off(crate::codemap::NAME) && !self.elsewhere() {
                    crate::codemap::warm(self.map_scope());
                }
                if let Some(pm) = &r.permission_mode {
                    self.permission_mode = pm.clone();
                }
                if self.model.is_empty() {
                    let want = self.opts.model.clone().unwrap_or_else(|| "default".into());
                    if let Some(mi) = r.models.iter().find(|mi| mi.value == want) {
                        self.model = mi.resolved.clone();
                    } else if want != "default" {
                        self.model = want;
                    }
                }
                // Remote Control: back on after a restart, or on because the account wants it for
                // every session (unless turned off in this tab).
                if r.remote_available && (self.remote.on || (r.remote_auto && !self.remote.declined)) {
                    self.remote.on = true;
                    self.remote.state = "connecting".into();
                    // (A host's tab: the host turns it on, once; a window shows it.)
                    if self.hosted.is_none() {
                        self.request(Req::Remote { on: true });
                    }
                }
                self.init = Some(r);
                if !self.busy {
                    self.status = "idle".into();
                }
            }
            Msg::ControlError { request_id, error } => {
                // Our background queries failing (an older engine) isn't worth a red line.
                match self.pending.remove(&request_id) {
                    Some(Req::Usage { show: false } | Req::Context { show: false, memory: false } | Req::Settings) => {}
                    Some(Req::Context { memory: true, .. }) => self.note(Kind::Error, format!("The memory files couldn't be listed: {error}")),
                    Some(Req::RewindFiles { uuid, dry: true }) => {
                        self.rewind_info = Some(RewindInfo { uuid, files: Some(Vec::new()), problem: Some(error), ..Default::default() });
                    }
                    Some(Req::RewindFiles { .. }) => {
                        self.note(Kind::Error, format!("The files couldn't go back: {error}"));
                        // The conversation already went back: send the prompt anyway.
                        if self.retry.as_ref().is_some_and(|r| r.text.is_some()) {
                            self.send_retry();
                        }
                    }
                    Some(Req::RewindConversation { .. }) => {
                        self.retry = None;
                        self.note(Kind::Error, format!("The conversation couldn't be rewound: {error}"));
                    }
                    Some(Req::Background) => self.note(Kind::Sys, format!("Nothing could go to the background just then ({error}).")),
                    Some(Req::Side { .. }) => self.note(Kind::Error, format!("The side question failed: {error}")),
                    Some(Req::Remote { on }) => {
                        if on {
                            self.remote.on = false;
                            self.remote.state.clear();
                        }
                        self.note(Kind::Error, format!("Remote Control couldn't be turned {}: {error}", if on { "on" } else { "off" }));
                    }
                    Some(Req::TaskOutput { .. } | Req::StopTask { .. }) => self.note(Kind::Error, format!("The task: {error}")),
                    Some(Req::McpStatus { show: true }) => self.note(Kind::Error, format!("The MCP servers couldn't be listed: {error}")),
                    Some(Req::McpStatus { show: false }) => {}
                    Some(Req::McpToggle { name, .. } | Req::McpReconnect { name }) => {
                        self.note(Kind::Error, format!("{name}: {error}"));
                        self.request(Req::McpStatus { show: false });
                    }
                    Some(Req::McpAuth { name }) => self.note(Kind::Error, format!("Signing in to {name} failed: {error}")),
                    // An engine that can't be told the tools changed: they apply from its next start.
                    None if request_id.starts_with("crud-code-tools-") => {}
                    _ => self.note(Kind::Error, format!("engine: {error}")),
                }
            }
            Msg::ControlReply { request_id, body } => self.reply(&request_id, body),
            Msg::Echo(uuid) => {
                for w in self.agents.list.iter_mut().flat_map(|a| &mut a.waiting) {
                    w.read |= w.uuid == uuid;
                }
                // A waiting message taken in: it joins the conversation here, where Claude read it.
                if let Some(at) = self.waiting.iter().position(|w| w.uuid == uuid) {
                    let w = self.waiting.remove(at);
                    let mut b = Block::new(Kind::User, w.text.clone());
                    if !w.images.is_empty() {
                        b.text.push_str(&image_note(&w.text, w.images.len()));
                    }
                    b.uuid = Some(uuid);
                    self.push(b);
                    // A turn of its own (the last one ended before Claude read it).
                    if !self.busy {
                        self.busy = true;
                        self.in_flight = self.in_flight.max(1);
                        self.turn_started = Some(Instant::now());
                        self.status = "requesting".into();
                    }
                }
            }
            // An agent's report is the end of its own chat already: Claude reads it, and answers.
            Msg::Elsewhere { report_of: Some(id), .. } if self.agent_at(Some(&id), None).is_some() => {}
            Msg::Elsewhere { peer, text, .. } => {
                let (head, title) = match &peer {
                    Some(name) => (format!("⇄ from {name}"), format!("Message from {name}")),
                    None => ("⇱ from the Claude app".to_string(), "Message from the Claude app".to_string()),
                };
                self.push(Block::new(Kind::User, format!("{head}: {text}")));
                self.attention = true;
                self.notice = Some((title, text.lines().next().unwrap_or("").chars().take(140).collect()));
            }
            Msg::Suggestion(t) => {
                let t = t.trim();
                if self.suggestions && !self.busy && !t.is_empty() {
                    self.suggestion = Some(t.to_string());
                    self.version += 1;
                }
            }
            Msg::Bridge(state) => {
                // (After it's turned off, a late "disconnected" doesn't bring the header back.)
                if self.remote.on {
                    self.remote.state = state;
                }
            }
            Msg::Cancelled(id) => {
                if self.perm.as_ref().is_some_and(|p| p.request_id == id) {
                    self.status = self.after_ask();
                    self.note(Kind::Sys, "⎿ Answered elsewhere (Remote Control).");
                }
                self.keep_asks(|_, p| p.request_id != id);
            }
            // The engine's own /rename (and the name of a conversation resumed).
            Msg::Titled(t) => {
                if self.titled.as_deref() != Some(t.as_str()) {
                    if t.is_empty() {
                        self.name = None;
                    } else {
                        self.renamed(&t);
                    }
                    self.titled = Some(t);
                }
            }
            Msg::LocalOutput(t) => {
                // /rename as older Claude Codes answer it: the tab takes the name too.
                if let Some(n) = t.strip_prefix("Session renamed to:").map(str::trim).filter(|n| !n.is_empty()) {
                    self.renamed(n);
                }
                if !t.is_empty() {
                    self.note(Kind::Sys, t);
                }
            }
            Msg::Init { session_id, model, permission_mode, mcp_servers, capabilities } => {
                self.session_id = session_id;
                self.caps = capabilities;
                if !model.is_empty() {
                    self.model = model;
                }
                if let Some(pm) = permission_mode {
                    self.permission_mode = pm;
                }
                self.mcp_servers = mcp_servers;
            }
            Msg::Status(s) => {
                if !s.is_empty() {
                    self.status = s;
                }
            }
            Msg::MessageStart { parent: None } => {
                self.drop_unwritten();
                // A turn we didn't start (a message from the Claude app or another session).
                if !self.busy {
                    self.busy = true;
                    self.turn_started = Some(Instant::now());
                    self.in_flight = self.in_flight.max(1);
                }
                self.cur_text = None;
                self.cur_think = None;
                self.streamed = false;
                self.status = "responding".into();
            }
            Msg::MessageStart { .. } => {}
            Msg::TextDelta { text, parent: None } => {
                self.turn_bytes += text.len();
                self.streamed = true;
                let i = match self.cur_text {
                    Some(i) => i,
                    None => {
                        let i = self.push(Block::new(Kind::Assistant, ""));
                        self.cur_text = Some(i);
                        i
                    }
                };
                self.blocks[i].text.push_str(&text);
            }
            Msg::ThinkingDelta { text, parent: None } => {
                self.turn_bytes += text.len();
                self.streamed = true;
                let i = match self.cur_think {
                    Some(i) => i,
                    None => {
                        let i = self.push(Block::new(Kind::Thinking, ""));
                        self.cur_think = Some(i);
                        i
                    }
                };
                self.blocks[i].text.push_str(&text);
            }
            Msg::TextDelta { .. } | Msg::ThinkingDelta { .. } => {}
            // A tool call is shown as soon as Claude starts writing it: a big one (a file, a
            // diagram) takes a while, and its input coming in is the turn moving on.
            Msg::ToolStart { id, name, parent: None } if !self.seen_tools.contains(&id) => {
                self.tool_names.insert(id.clone(), name.clone());
                let mut b = Block::new(Kind::Tool, name.clone());
                b.tool = Some(name);
                b.tool_use_id = Some(id.clone());
                self.push(b);
                self.writing.push(id);
                self.cur_text = None;
                self.cur_think = None;
            }
            Msg::ToolStart { .. } => {}
            Msg::InputDelta { bytes, parent: None } => self.turn_bytes += bytes,
            Msg::InputDelta { .. } => {}
            Msg::ContextTokens(t) => self.context_tokens = t,
            Msg::Assistant { content, parent, agent } => match self.agent_at(agent.as_deref(), parent.as_deref()) {
                Some(i) => self.agent_said(i, content),
                None => self.assistant(content, parent),
            },
            Msg::ToolResults { results, parent, agent } => {
                let at = self.agent_at(agent.as_deref(), parent.as_deref());
                for r in results {
                    let tool = self.tool_names.get(&r.tool_use_id).cloned();
                    // (Its report, handed over: said already, as its last words.)
                    if at.is_some() && tool.as_deref() == Some(HANDBACK) && !r.is_error {
                        continue;
                    }
                    if tool.as_deref() == Some("SendMessage")
                        && let Some(why) = not_sent(&r)
                        && let Some(to) = self.call_input(at, &r.tool_use_id).and_then(|c| c["to"].as_str())
                        && let Some(i) = self.agent_at(Some(to), None)
                    {
                        self.push_at(Some(i), Block::new(Kind::Error, format!("⎿ It didn't get this: {why}")));
                    }
                    let mut b = Block::new(Kind::Result, r.text);
                    b.pics = r.pics;
                    b.is_error = r.is_error;
                    // A file read or written that the conversation can't show as text: its preview.
                    // Files shown with show_files: to browse.
                    // (Not for a tab running on another computer: these would be this one's files.)
                    if b.pics.is_empty() && !b.is_error && self.hosted != Some(false) && matches!(tool.as_deref(), Some("Read" | "Write" | crate::thumbs::SHOW_TOOL)) {
                        match (tool.as_deref(), self.call_input(at, &r.tool_use_id)) {
                            (Some(crate::thumbs::SHOW_TOOL), Some(input)) => {
                                let (br, pics) = crate::browse::open(input);
                                b.pics = pics;
                                b.browse = Some(Box::new(br));
                            }
                            (Some(t), input) => b.pics = crate::thumbs::pics_for(t, input),
                            _ => {}
                        }
                    }
                    // What a display tool's call worked out, for its result to show.
                    if let (Some(t), Some(input)) = (tool.as_deref(), self.call_input(at, &r.tool_use_id)) {
                        let key = crate::panel::key(t, input);
                        b.panel = self.panels.remove(&key);
                    }
                    // A host tab's: the files it shows, for windows on other computers to show.
                    if let Some(l) = self.log.as_mut()
                        && (b.browse.is_some() || !b.pics.is_empty())
                    {
                        let files: Vec<Value> = b
                            .pics
                            .iter()
                            .filter_map(|p| match &p.src {
                                crate::pics::Src::Thumb(path) => {
                                    let (what, size) = crate::thumbs::card(path);
                                    Some(serde_json::json!([path.to_string_lossy(), what, size]))
                                }
                                _ => None,
                            })
                            .collect();
                        let browse = b.browse.as_ref().map(|br| {
                            serde_json::json!({"dir": br.dir.as_ref().map(|d| d.to_string_lossy()), "whole": br.whole, "folders": br.folders.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})
                        });
                        if !files.is_empty() || browse.is_some() {
                            l.push(serde_json::json!({"files_for": r.tool_use_id, "browse": browse, "files": files}));
                        }
                    }
                    // A Read's or Bash's result keeps the call's input: its path (or command) picks
                    // the highlighting. Answers to Claude's questions find their chips in it.
                    if keeps_input(tool.as_deref()) {
                        b.input = self.call_input(at, &r.tool_use_id).cloned();
                    }
                    b.tool = tool;
                    b.tool_use_id = Some(r.tool_use_id);
                    // (In its own chat it's no other's line.)
                    b.parent = parent.clone().filter(|_| at.is_none());
                    self.push_at(at, b);
                }
            }
            Msg::Mcp { request_id, server, message } => self.mcp(request_id, server, message),
            Msg::Hook { request_id, callback_id, input } => self.hook(&request_id, &callback_id, &input),
            // Crud-Code's own tools are gated by Crud-Code (the handoff prompt), whatever the mode.
            // (show_files, show_git and the like only show the user something: nothing to ask.)
            // (ask_scratch starts a conversation: asked as Claude Code asks, unless allowed.) A host's
            // tab: its host lets ask_work through (it has the handoff prompt).
            Msg::Permission(p) if only_shows(&p.tool) || p.tool == format!("mcp__crud__{ABOUT_TOOL}") || ((self.handoff_tool || self.hosted.is_some()) && p.tool == "mcp__crud__ask_work") => {
                self.answer_engine(&protocol::allow(&p.request_id, &p.input, &[]));
            }
            Msg::Permission(p) => {
                if p.tool == "ExitPlanMode"
                    && let Some(plan) = p.input.get("plan").and_then(Value::as_str)
                {
                    self.push(Block::new(Kind::Assistant, format!("Plan\n\n{plan}")));
                }
                self.asks.push_back(p);
                self.next_ask();
            }
            Msg::Result { cost, duration_ms, is_error, subtype, text, context_window, session_id } => {
                self.drop_unwritten();
                self.cost += cost;
                self.duration_ms += duration_ms;
                // The model's whole window, unless the engine said which one it compacts within.
                if context_window.is_some() && self.compact_at.is_none() {
                    self.context_window = context_window;
                }
                if !session_id.is_empty() {
                    self.session_id = session_id;
                }
                if is_error && !text.is_empty() {
                    self.note(Kind::Error, text.clone());
                } else if is_error && subtype != "success" && subtype != "error_during_execution" {
                    self.note(Kind::Error, format!("turn ended: {subtype}"));
                }
                self.in_flight = self.in_flight.saturating_sub(1);
                if self.in_flight > 0 {
                    // An interrupted turn's result; the message sent after it is still running.
                    return;
                }
                self.agents_untold();
                if !self.waiting.is_empty() {
                    // It ended before Claude read what was typed: the engine runs a turn for that.
                    self.cur_text = None;
                    self.cur_think = None;
                    self.status = "requesting".into();
                    self.keep_asks(Session::outlasts);
                    return;
                }
                self.busy = false;
                self.cur_text = None;
                self.cur_think = None;
                self.status = "idle".into();
                self.keep_asks(Session::outlasts);
                self.cache_from = Some(now_secs());
                self.nudge();
                // A handoff's turn whose agents still work in the background: its answer waits.
                let agents = self.tasks.iter().any(|t| t.kind.ends_with("agent"));
                if self.cur_tag != 0 && agents {
                    self.held_tag = std::mem::take(&mut self.cur_tag);
                } else if self.cur_tag == 0 && self.held_tag != 0 && !agents {
                    self.cur_tag = std::mem::take(&mut self.held_tag);
                }
                if self.cur_tag != 0 {
                    // A handoff's turn: its answer is the turn's final text.
                    let answer = if text.trim().is_empty() {
                        self.blocks.iter().rev().take_while(|b| b.kind != Kind::User).find(|b| b.kind == Kind::Assistant).map(|b| b.text.clone()).unwrap_or_default()
                    } else {
                        text.clone()
                    };
                    let failed = is_error || (subtype != "success" && answer.trim().is_empty());
                    let answer = if failed && answer.trim().is_empty() { format!("the work turn ended without an answer ({subtype})") } else { answer };
                    self.tagged_done.push((self.cur_tag, answer, failed));
                    self.cur_tag = 0;
                }
                let long = self.turn_started.is_some_and(|t| t.elapsed().as_secs() >= 8);
                self.turn_started = None;
                // Stopped by the plan's limit: say when it resets, and carry on then if asked to
                // (what's queued waits for that too).
                if is_error && (self.limited.is_some() || at_limit_words(&text)) && !self.held() {
                    self.limit_reached();
                    if self.continue_at.is_some() {
                        return;
                    }
                }
                // (Held at the plan's limit: what's queued waits for its reset.)
                if self.held() {
                    return;
                }
                if self.send_queued() {
                } else if long {
                    self.attention = true;
                    let last = self.blocks.iter().rev().take_while(|b| b.kind != Kind::User).find(|b| b.kind == Kind::Assistant).map(|b| b.text.clone()).unwrap_or_default();
                    self.notice = Some(if is_error { ("Turn stopped".into(), text.clone()) } else { ("Done".into(), first_line(&last)) });
                }
            }
            Msg::RateLimit { five_hour, seven_day, status, resets_at, overage } => {
                if let Some(o) = overage {
                    self.overage = o;
                }
                if five_hour.is_some() {
                    self.five_hour = five_hour;
                }
                if seven_day.is_some() {
                    self.seven_day = seven_day;
                }
                if five_hour.is_some() || seven_day.is_some() {
                    self.usage_at = Some(Instant::now());
                }
                match status.as_str() {
                    "rejected" => self.limited = Some(resets_at),
                    "" => {}
                    _ => self.limited = None,
                }
                if self.overage && !self.extra_ok && !self.held() {
                    self.hold_at_limit(resets_at);
                }
            }
            Msg::ThinkingTokens(t) => self.think_est = t,
            Msg::System { subtype, raw } => match subtype.as_str() {
                "compact_boundary" => {
                    self.note(Kind::Sys, "↯ context compacted");
                    self.compacted_at = self.blocks.len();
                }
                "background_tasks_changed" => {
                    let s = |t: &Value, k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    self.tasks = raw
                        .get("tasks")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|t| Task { id: s(t, "task_id"), kind: s(t, "task_type"), description: s(t, "description"), started: t.get("start_time").and_then(Value::as_i64).unwrap_or(0) })
                                .collect()
                        })
                        .unwrap_or_default();
                    self.backgrounded.extend(self.tasks.iter().map(|t| t.id.clone()));
                    if self.foreground.as_ref().is_some_and(|f| self.backgrounded.contains(&f.0)) {
                        self.foreground = None;
                    }
                    self.version += 1;
                }
                "task_started" => {
                    let id = raw.get("task_id").and_then(Value::as_str).unwrap_or("").to_string();
                    if raw.get("is_backgrounded").and_then(Value::as_bool) == Some(true) {
                        self.backgrounded.insert(id);
                    } else if let Some(tu) = raw.get("tool_use_id").and_then(Value::as_str) {
                        self.foreground = Some((id, tu.to_string()));
                    }
                }
                "task_notification" => {
                    let id = raw.get("task_id").and_then(Value::as_str).unwrap_or("");
                    if self.foreground.as_ref().is_some_and(|f| f.0 == id) {
                        self.foreground = None;
                    }
                    if self.backgrounded.remove(id) {
                        // (An agent by its name: its summary is its last words, or a note to Claude. And
                        // its time is under `usage`.)
                        let summary = raw.get("summary").and_then(Value::as_str).filter(|x| !x.is_empty());
                        let what = self.agents.get(id).map(|a| a.name()).or(summary).unwrap_or("A background task");
                        let ms = raw.get("duration_ms").or_else(|| raw.pointer("/usage/duration_ms")).and_then(Value::as_f64);
                        let secs = ms.map(|ms| format!(" · {}", human_secs(ms / 1000.0))).unwrap_or_default();
                        let (word, kind) = match raw.get("status").and_then(Value::as_str).unwrap_or("") {
                            "completed" => ("finished", Kind::Sys),
                            "stopped" | "killed" => ("stopped", Kind::Sys),
                            "failed" => ("failed", Kind::Error),
                            other => (other, Kind::Sys),
                        };
                        self.note(kind, format!("⎿ Background: “{what}” {word}{secs}"));
                    }
                }
                // (With no turn running it's a background agent's: the tab is as idle as it was.)
                "hook_started" if self.busy || self.init.is_none() => {
                    let name = raw.get("hook_name").and_then(Value::as_str).unwrap_or("hook");
                    self.status = format!("hook: {name}");
                    self.version += 1;
                }
                "hook_response" => {
                    let name = raw.get("hook_name").and_then(Value::as_str).unwrap_or("hook");
                    let out = raw.get("output").and_then(Value::as_str).unwrap_or("").trim();
                    let code = raw.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
                    let ok = raw.get("outcome").and_then(Value::as_str).is_none_or(|o| o == "success") && code == 0;
                    // Hooks that print nothing and succeed stay out of the way.
                    if !ok {
                        self.note(Kind::Error, format!("{name} hook failed (exit {code}){}", if out.is_empty() { String::new() } else { format!(": {out}") }));
                    } else if !out.is_empty() {
                        self.note(Kind::Sys, format!("⚓ {name} hook: {out}"));
                    }
                }
                "api_retry" => {
                    let n = raw.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                    self.status = if n > 0 { format!("retrying ({n})") } else { "retrying".into() };
                }
                _ => {}
            },
            Msg::Other => {}
        }
    }

    fn assistant(&mut self, content: Vec<Value>, parent: Option<String>) {
        for c in content {
            match c.get("type").and_then(Value::as_str).unwrap_or("") {
                "tool_use" => {
                    let id = c.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    if !id.is_empty() && !self.seen_tools.insert(id.clone()) {
                        continue;
                    }
                    self.agent_told(&c, parent.is_none());
                    // Shown while it was written: now whole.
                    if let Some(k) = self.writing.iter().position(|w| *w == id) {
                        self.writing.remove(k);
                        if let Some(b) = self.blocks.iter_mut().rev().find(|b| b.kind == Kind::Tool && b.tool_use_id.as_deref() == Some(id.as_str())) {
                            b.input = c.get("input").cloned();
                            if b.tool.as_deref() == Some("Edit") {
                                b.line = b.input.as_ref().and_then(crate::markup::edit_start_line);
                            }
                            self.version += 1;
                        }
                        if parent.is_none() {
                            self.status = "tool".into();
                        }
                        continue;
                    }
                    let mut b = self.called(id, &c);
                    b.parent = parent.clone();
                    self.push(b);
                    if parent.is_none() {
                        self.status = "tool".into();
                        // Text after a tool call starts a new block.
                        self.cur_text = None;
                        self.cur_think = None;
                    }
                }
                // Streamed text was already shown; a message that wasn't streamed shows whole.
                "text" if parent.is_none() && !self.streamed => {
                    if let Some(t) = c.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                        self.push(Block::new(Kind::Assistant, t));
                    }
                }
                _ => {}
            }
        }
    }

    /// A tool call's block (`c`: the call, whole), its name kept for its result.
    fn called(&mut self, id: String, c: &Value) -> Block {
        let name = c.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
        self.tool_names.insert(id.clone(), name.clone());
        let mut b = Block::new(Kind::Tool, name.clone());
        b.tool = Some(name);
        b.tool_use_id = Some(id);
        b.input = c.get("input").cloned();
        if b.tool.as_deref() == Some("Edit") {
            b.line = b.input.as_ref().and_then(crate::markup::edit_start_line);
        }
        b
    }

    /// Agent `i`'s message, in its own chat: whole, as the engine streams only Claude's own.
    fn agent_said(&mut self, i: usize, content: Vec<Value>) {
        for c in content {
            let text = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
            let b = match text("type") {
                "text" => Block::new(Kind::Assistant, text("text")),
                "thinking" => Block::new(Kind::Thinking, text("thinking")),
                "tool_use" => {
                    let id = text("id").to_string();
                    if !id.is_empty() && !self.seen_tools.insert(id.clone()) {
                        continue;
                    }
                    self.agent_told(&c, false);
                    let b = self.called(id, &c);
                    // How it ends: its report to whoever started it.
                    match c.pointer("/input/message").and_then(Value::as_str) {
                        Some(report) if b.tool.as_deref() == Some(HANDBACK) => Block::new(Kind::Assistant, report),
                        _ => b,
                    }
                }
                _ => continue,
            };
            if !b.text.is_empty() {
                self.push_at(Some(i), b);
            }
        }
    }

    // ------------------------------------------------------------------------ user actions ---

    /// Tell agent `id` something. Claude Code takes messages to agents from Claude only, so it's
    /// asked to pass it on; until it does, it waits in the agent's chat. False: nobody to tell (no
    /// such agent, or no engine).
    pub fn tell_agent(&mut self, id: &str, text: &str) -> bool {
        let Some(i) = self.agents.find(Some(id), None).filter(|_| self.alive) else { return false };
        let asked = relay_text(&self.agents.list[i], text);
        let uuid = self.submit(&asked, Vec::new());
        self.agents.list[i].waiting.push(Relay { text: text.to_string(), uuid, read: false });
        true
    }

    /// Another conversation: its agents are none of these. (A message for one that Claude hasn't
    /// read comes back to the input box: as it was typed.)
    fn forget_agents(&mut self) {
        for i in 0..self.waiting.len() {
            let text = std::mem::take(&mut self.waiting[i].text);
            self.waiting[i].text = self.untell(text).1;
        }
        self.agents = Default::default();
    }

    /// A message come back to the input box: as it was typed, and the agent it was for, if it was
    /// for one (who isn't told now).
    pub fn untell(&mut self, text: String) -> (Option<String>, String) {
        for a in &mut self.agents.list {
            if let Some(k) = a.waiting.iter().position(|w| relay_text(a, &w.text) == text) {
                return (Some(a.id.clone()), a.waiting.remove(k).text);
            }
        }
        (None, text)
    }

    /// An agent is sent a message (`c`: the call), by Claude or by another agent: it's in its
    /// chat, and what waited there for Claude to pass on no longer does.
    fn agent_told(&mut self, c: &Value, by_claude: bool) {
        let text = |k: &str| c["input"].get(k).and_then(Value::as_str);
        let (Some("SendMessage"), Some(to), Some(message)) = (c["name"].as_str(), text("to"), text("message")) else { return };
        let Some(i) = self.agent_at(Some(to), None) else { return };
        if by_claude {
            let a = &self.agents.list[i];
            let same = a.waiting.iter().position(|w| w.text.trim() == message.trim());
            // (Claude may have put it another way: the oldest it has read, then.)
            if let Some(k) = same.or_else(|| a.waiting.iter().position(|w| w.read)) {
                self.agents.list[i].waiting.remove(k);
            }
        }
        self.push_at(Some(i), Block::new(Kind::User, message));
    }

    /// A turn ended: what Claude read and didn't pass on won't be, and that agent's chat says so.
    fn agents_untold(&mut self) {
        for i in 0..self.agents.list.len() {
            let a = &self.agents.list[i];
            let (due, lost): (Vec<Relay>, Vec<Relay>) = a.waiting.iter().cloned().partition(|w| !w.read);
            self.agents.list[i].waiting = due;
            for w in lost {
                self.push_at(Some(i), Block::new(Kind::Sys, format!("⎿ Claude didn't pass this on: “{}”. The main chat has why.", w.text)));
            }
        }
    }

    /// Send a message, or queue it until the running turn ends. Its uuid: the engine echoes that
    /// once it's read.
    pub fn submit(&mut self, text: &str, images: Vec<Image>) -> String {
        self.submit_tagged(text, images, 0)
    }

    /// `submit`, marking the turn so its end shows up in `tagged_done` (a handoff's task).
    pub fn submit_tagged(&mut self, text: &str, images: Vec<Image>, tag: u64) -> String {
        self.cancel_continue();
        self.suggestion = None;
        let mut b = Block::new(Kind::User, text);
        let uuid = protocol::new_uuid();
        b.uuid = Some(uuid.clone());
        if !images.is_empty() {
            b.text.push_str(&image_note(text, images.len()));
            b.pics = images.iter().filter_map(|im| crate::pics::Pic::base64(&im.data)).collect();
            self.last_images = b.uuid.clone().map(|u| (u, images.clone()));
        }
        // Typed during a turn: sent now, for Claude's next step. (Handoff tasks wait for the
        // turn's end, their answer being a turn's reply; so do commands.)
        if self.busy && tag == 0 && self.alive && !text.trim_start().starts_with('/') {
            let mut msg = protocol::user_message(text, &images, &uuid);
            msg["priority"] = serde_json::json!("next");
            if self.send(&msg) {
                self.waiting.push(Waiting { uuid: uuid.clone(), text: text.to_string(), images });
                self.version += 1;
                return uuid;
            }
        }
        if self.busy || self.held() {
            b.queued = true;
            let i = self.push(b);
            self.queue.push_back((text.to_string(), images, i, tag));
            return uuid;
        }
        self.push(b);
        self.cur_tag = tag;
        self.dispatch(text, &images, &uuid);
        uuid
    }

    fn dispatch(&mut self, text: &str, images: &[Image], uuid: &str) {
        if !self.alive {
            self.note(Kind::Error, "no engine running (Ctrl+Shift+R restarts it)");
            return;
        }
        let msg = protocol::user_message(text, images, uuid);
        self.send(&msg);
        self.in_flight += 1;
        // A command the engine runs itself replies with no stream events, just the message. (Not
        // while an interrupted turn's late partial message is still due: that was streamed.)
        if self.in_flight == 1 {
            self.streamed = false;
        }
        self.busy = true;
        self.turn_started = Some(Instant::now());
        self.turn_bytes = 0;
        self.think_est = 0.0;
        self.status = "requesting".into();
    }

    /// Send now (Ctrl+Enter, Ctrl+X Ctrl+S): stop what Claude is writing, so what's waiting for
    /// its next step (and anything queued) goes right away, as the official CLI's sendNow. Nothing
    /// waiting: nothing to hurry, the turn goes on. True if it stopped the turn.
    pub fn send_now(&mut self) -> bool {
        if !self.busy || (self.waiting.is_empty() && self.queue.is_empty()) {
            return false;
        }
        // A plain interrupt: what's waiting stays with the engine, which runs a turn for it (and
        // the turn's end takes what's queued here).
        let id = self.id("int");
        self.send(&protocol::interrupt(&id));
        self.note(Kind::Sys, "⎿ interrupted: sending now");
        self.cur_text = None;
        self.cur_think = None;
        self.status = "requesting".into();
        self.keep_asks(Session::outlasts);
        self.version += 1;
        true
    }

    /// Stop the running turn; the engine keeps what was done so far. Messages typed during it
    /// and not yet read come back to the input box.
    pub fn interrupt(&mut self) {
        if !self.waiting.is_empty() && self.caps.iter().any(|c| c == "interrupt_cancel_queued_v1") {
            self.request(Req::Interrupt);
        } else {
            let id = self.id("int");
            self.send(&protocol::interrupt(&id));
        }
        if self.busy {
            self.note(Kind::Sys, "⎿ interrupted");
        }
        self.busy = false;
        self.agents_untold();
        self.cur_text = None;
        self.cur_think = None;
        self.status = "interrupted".into();
        self.keep_asks(Session::outlasts);
        self.version += 1;
    }

    pub fn set_mode(&mut self, mode: &str) {
        self.permission_mode = mode.to_string();
        let id = self.id("mode");
        self.send(&protocol::set_permission_mode(&id, mode));
        self.version += 1;
    }

    /// Auto mode is available for the current model.
    pub fn auto_available(&self) -> bool {
        let Some(r) = &self.init else { return false };
        let want = self.opts.model.clone().unwrap_or_else(|| "default".into());
        r.models.iter().find(|m| m.value == want || (!self.model.is_empty() && m.resolved == self.model)).is_some_and(|m| m.supports_auto)
    }

    /// Shift+Tab: default → acceptEdits → plan → auto (where available) → default.
    pub fn cycle_mode(&mut self) {
        let modes: Vec<&str> = MODES.iter().copied().filter(|m| *m != "auto" || self.auto_available()).collect();
        let cur = if self.permission_mode == "manual" { "default" } else { self.permission_mode.as_str() };
        let i = modes.iter().position(|m| *m == cur).map(|i| (i + 1) % modes.len()).unwrap_or(0);
        self.set_mode(modes[i]);
    }

    /// The permission prompt's options: Yes, each suggestion, No.
    pub fn perm_options(&self) -> Vec<String> {
        let Some(p) = &self.perm else { return Vec::new() };
        let mut v = vec![if p.tool == "ExitPlanMode" { "Yes, start working".to_string() } else { "Yes".to_string() }];
        v.extend(p.suggestions.iter().map(|s| s.label.clone()));
        v.push(if p.tool == "ExitPlanMode" { "No, keep planning".into() } else { "No, and tell Claude what to do differently".into() });
        v
    }

    /// Answer the permission prompt with option `opt` (0 Yes, 1..=n a suggestion, n+1 No).
    pub fn answer(&mut self, opt: usize) {
        let Some(p) = self.perm.take() else { return };
        let last = p.suggestions.len() + 1;
        let opt = opt.min(last);
        let msg = if opt == last {
            protocol::deny(&p.request_id, "Denied by user")
        } else if opt == 0 {
            protocol::allow(&p.request_id, &p.input, &[])
        } else {
            let s = &p.suggestions[opt - 1].raw;
            if let Some(m) = s.get("mode").and_then(Value::as_str) {
                self.permission_mode = m.to_string();
            }
            protocol::allow(&p.request_id, &p.input, std::slice::from_ref(s))
        };
        self.send(&msg);
        self.status = if opt == last && self.busy { "denied".into() } else { self.after_ask() };
        self.next_ask();
        self.version += 1;
    }

    /// The agent a question is of, by name (none: Claude's own).
    pub fn who_asks(&self, p: &PermissionRequest) -> Option<&str> {
        self.agents.get(p.agent.as_deref()?).map(crate::agents::Agent::name)
    }

    /// The next question goes up, if none is.
    fn next_ask(&mut self) {
        if self.perm.is_none()
            && let Some(p) = self.asks.pop_front()
        {
            self.status = ask_word(&p).into();
            self.notice = Some(perm_notice(&p, self.who_asks(&p)));
            self.perm = Some(p);
            self.perm_sel = 0;
            self.attention = true;
        }
    }

    /// Only the questions `still` says so of are still asked: the next one goes up if the one
    /// that was isn't.
    fn keep_asks(&mut self, still: impl Fn(&Session, &PermissionRequest) -> bool) {
        let asks = std::mem::take(&mut self.asks);
        self.asks = asks.into_iter().filter(|p| still(self, p)).collect();
        self.perm = self.perm.take().filter(|p| still(self, p));
        match &self.perm {
            Some(p) => self.status = ask_word(p).into(),
            None => self.next_ask(),
        }
    }

    /// Agent `id` is stopped: its questions go with it.
    fn no_asks_of(&mut self, id: &str) {
        self.keep_asks(|_, p| p.agent.as_deref() != Some(id));
    }

    /// Whether a question is still asked when Claude's turn is over: a background agent's is (or
    /// that of an agent it waits for), as the agent goes on.
    fn outlasts(&self, p: &PermissionRequest) -> bool {
        let up = |id: &&str| self.agents.get(id).and_then(|a| a.under.as_deref());
        std::iter::successors(p.agent.as_deref(), up).take(8).any(|id| self.backgrounded.contains(id))
    }

    /// What the footer says once a question is answered: with no turn running it was an agent's,
    /// and the tab is as idle as it was.
    fn after_ask(&self) -> String {
        if self.busy { "responding" } else { "idle" }.into()
    }

    /// /tasks: a background task's output so far (it arrives as a note).
    pub fn task_output(&mut self, id: &str) {
        self.request(Req::TaskOutput { id: id.to_string() });
    }

    /// Take back the last message waiting to be read (↑, to edit it): it comes back to the input
    /// box if the engine hadn't taken it in yet.
    pub fn withdraw_last(&mut self) -> bool {
        let Some(w) = self.waiting.last() else { return false };
        let uuid = w.uuid.clone();
        self.request(Req::Withdraw { uuid });
        true
    }

    /// A turn stopped at the plan's limit: when it resets, and what happens then.
    fn limit_reached(&mut self) {
        let now = now_secs();
        let windows = [self.five_hour, self.seven_day].into_iter().flatten();
        let full = windows.filter(|w| w.used >= 0.995 && w.resets_at > now).map(|w| w.resets_at).max();
        let reset = self.limited.filter(|&t| t > now).or(full);
        match reset {
            Some(t) if self.auto_continue => {
                // A minute's margin: the limit has surely gone by then.
                self.continue_at = Some(t + 60);
                self.status = format!("carries on at {}", local_clock(t + 60));
                self.note(
                    Kind::Sys,
                    format!(
                        "⏸ The plan's limit is reached. This tab carries on at {} (a minute after it resets): auto-continue is on, and that uses plan usage. Esc, or sending something yourself, calls it off.",
                        local_clock(t + 60)
                    ),
                );
            }
            Some(t) => self.note(Kind::Sys, format!("⏸ The plan's limit is reached; it resets at {}. (Settings › Plan usage can have it carry on by itself then.)", local_clock(t))),
            None => self.note(Kind::Sys, "⏸ The plan's limit is reached. /usage says when it resets."),
        }
    }

    /// The first message waiting in the queue, sent. False: none.
    fn send_queued(&mut self) -> bool {
        let Some((text, images, block, tag)) = self.queue.pop_front() else { return false };
        if let Some(b) = self.blocks.get_mut(block) {
            b.queued = false;
        }
        self.cur_tag = tag;
        let uuid = self.blocks.get(block).and_then(|b| b.uuid.clone()).unwrap_or_default();
        self.dispatch(&text, &images, &uuid);
        true
    }

    /// Held at the plan's limit: this account doesn't go on on extra usage, and it hasn't reset.
    pub fn held(&self) -> bool {
        !self.extra_ok && self.held_until.is_some_and(|t| now_secs() < t)
    }

    /// Claude Code says this turn went onto extra usage, which this account doesn't use: the
    /// turn stops, and what's sent waits until the limit resets (`resets_at`, or the full
    /// window's).
    fn hold_at_limit(&mut self, resets_at: i64) {
        let now = now_secs();
        let full = [self.five_hour, self.seven_day].into_iter().flatten().filter(|w| w.used >= 0.995 && w.resets_at > now).map(|w| w.resets_at).max();
        let until = Some(resets_at).filter(|&t| t > now).or(full).unwrap_or(now + 3600);
        if self.busy {
            self.interrupt();
        }
        self.held_until = Some(until);
        self.note(
            Kind::Sys,
            format!(
                "⏸ Stopped at the plan's limit: going on would use extra usage, which is off for {} in Settings › Plan usage. What you send waits until it resets at {}.",
                self.account.name,
                local_clock(until)
            ),
        );
        if self.auto_continue {
            self.continue_at = Some(until + 60);
            self.note(Kind::Sys, format!("It carries on at {} (auto-continue is on).", local_clock(until + 60)));
        }
        self.status = format!("held until {}", local_clock(until));
        self.version += 1;
    }

    /// Auto-continue's moment come: send "continue". True if it went.
    pub fn tick(&mut self) -> bool {
        // Held at the plan's limit, now reset (or extra usage allowed): what waited goes.
        if self.held_until.is_some() && !self.held() {
            self.held_until = None;
            if self.status.starts_with("held") {
                self.status = "idle".into();
            }
            if self.continue_at.is_none() && !self.busy && self.alive && self.send_queued() {
                return true;
            }
        }
        let Some(at) = self.continue_at else { return false };
        if now_secs() < at || self.busy || !self.alive {
            return false;
        }
        self.continue_at = None;
        self.limited = None;
        self.status = "idle".into();
        self.note(Kind::Sys, "▶ The plan's limit has reset: carrying on.");
        self.submit("continue", Vec::new());
        true
    }

    /// Esc, or a message typed: no carrying on by itself this time. True if it was waiting to.
    pub fn cancel_continue(&mut self) -> bool {
        if self.continue_at.take().is_none() {
            return false;
        }
        if !self.busy {
            self.status = "idle".into();
        }
        true
    }

    /// /mcp: the servers as they are now, then the panel.
    pub fn mcp_panel(&mut self) {
        self.request(Req::McpStatus { show: true });
    }
    pub fn mcp_toggle(&mut self, name: &str, on: bool) {
        self.request(Req::McpToggle { name: name.to_string(), on });
    }
    pub fn mcp_reconnect(&mut self, name: &str) {
        self.request(Req::McpReconnect { name: name.to_string() });
    }
    pub fn mcp_auth(&mut self, name: &str) {
        self.request(Req::McpAuth { name: name.to_string() });
    }

    pub fn stop_task(&mut self, id: &str) {
        self.no_asks_of(id);
        self.request(Req::StopTask { id: id.to_string() });
    }

    /// Ctrl+B: move the running command to the background. False when none is running.
    pub fn background(&mut self) -> bool {
        if self.foreground.is_none() {
            return false;
        }
        self.request(Req::Background);
        true
    }

    /// /remote-control on or off.
    pub fn set_remote(&mut self, on: bool) {
        self.remote.on = on;
        self.remote.declined = !on;
        if on {
            self.remote.state = "connecting".into();
        }
        self.request(Req::Remote { on });
    }

    /// /btw: ask a side question, answered from the conversation so far without joining it.
    pub fn side_question(&mut self, q: &str) {
        self.request(Req::Side { question: q.to_string() });
    }

    /// /rewind, first step: ask what putting the files back before prompt `uuid` would change.
    pub fn rewind_preview(&mut self, uuid: &str) {
        self.rewind_info = Some(RewindInfo { uuid: uuid.to_string(), ..Default::default() });
        self.request(Req::RewindFiles { uuid: uuid.to_string(), dry: true });
    }

    /// /rewind: put the files back, take the conversation back, or both, to before prompt `uuid`.
    pub fn rewind(&mut self, uuid: &str, conversation: bool, code: bool) {
        // The conversation first: its reply cuts the transcript, so the files' note lands after.
        if conversation {
            self.request(Req::RewindConversation { uuid: uuid.to_string() });
        }
        if code {
            self.request(Req::RewindFiles { uuid: uuid.to_string(), dry: false });
        }
    }

    /// /retry: Claude's reply to prompt `uuid` (the last one), again. The conversation goes back to
    /// before it (the files too, with `code`), then the prompt goes out again as it was.
    pub fn retry(&mut self, uuid: &str, code: bool) {
        self.retry = Some(Retry { uuid: uuid.to_string(), code, text: None });
        self.request(Req::RewindConversation { uuid: uuid.to_string() });
    }

    fn send_retry(&mut self) {
        let Some(r) = self.retry.take() else { return };
        let images = self.last_images.take().filter(|(u, _)| *u == r.uuid).map(|(_, i)| i).unwrap_or_default();
        // The block's text carries an "[N images]" note the engine's prefill doesn't.
        let mut text = r.text.unwrap_or_default();
        if !images.is_empty() {
            let note = image_note("", images.len());
            if let Some(t) = text.strip_suffix(&note) {
                text = t.trim_end().to_string();
            }
        }
        self.note(Kind::Sys, "⟳ Again, from the same prompt:");
        self.submit(&text, images);
    }

    /// Answer the pending request by running the tool on `input` (Claude's questions, answered).
    pub fn answer_input(&mut self, input: Value) {
        let Some(p) = self.perm.take() else { return };
        self.send(&protocol::allow(&p.request_id, &input, &[]));
        self.status = self.after_ask();
        self.next_ask();
        self.version += 1;
    }

    /// Refuse the pending request, telling Claude why.
    pub fn refuse(&mut self, why: &str) {
        let Some(p) = self.perm.take() else { return };
        self.send(&protocol::deny(&p.request_id, why));
        self.status = self.after_ask();
        self.next_ask();
        self.version += 1;
    }

    /// Change the model for this session (kept across engine restarts, never saved as a default).
    pub fn set_model(&mut self, value: &str) {
        self.opts.model = (value != "default").then(|| value.to_string());
        self.model = self.init.as_ref().and_then(|r| r.models.iter().find(|m| m.value == value)).map(|m| m.resolved.clone()).unwrap_or_else(|| value.to_string());
        self.request(Req::Model(value.to_string()));
        // A host's tab: kept there too, for when its engine starts again.
        if let Some(l) = self.link() {
            l.set(serde_json::json!({"model": self.opts.model}), false);
        }
        self.note(Kind::Sys, format!("✦ model → {value}"));
    }

    pub fn set_effort(&mut self, level: &str) {
        self.opts.effort = Some(level.to_string());
        match self.link() {
            Some(l) => l.set(serde_json::json!({"effort": level}), true),
            None => self.restart(),
        }
        self.note(Kind::Sys, format!("✦ effort → {level}"));
    }

    /// Questions about this tab for the computer it runs on (a host's tab).
    pub fn asker(&self) -> Option<crate::host::Asker> {
        self.link().map(crate::host::Link::asker)
    }

    /// It runs on another computer (a host's there): its files, git, settings and shells are
    /// there. (A host's tab on this computer has them here.)
    pub fn elsewhere(&self) -> bool {
        self.hosted == Some(false)
    }

    /// Questions for the computer it runs on, if that isn't this one.
    pub fn away(&self) -> Option<crate::place::Ask> {
        if self.elsewhere() { self.place().ask() } else { None }
    }

    /// Where its commands do what they do: this computer, or its host's.
    pub fn place(&self) -> crate::place::Place {
        match self.asker() {
            Some(a) => crate::place::Place::There(std::sync::Arc::new(move |v| a.ask(v))),
            None => crate::place::Place::Here(Box::new(crate::place::Here::of(self))),
        }
    }

    /// A short title for the tab: the session's name (`session_names`), else the folder's.
    pub fn title(&self) -> String {
        match &self.remote_name {
            Some(host) => format!("{}@{host}", self.own_title()),
            None => self.own_title(),
        }
    }

    /// Its title without the computer it runs on.
    pub fn own_title(&self) -> String {
        match &self.name {
            Some(n) if self.session_names => n.clone(),
            _ => self.plain_title(),
        }
    }

    /// Its title whatever the session is named: the folder's name (a scratch chat's, whose folder
    /// says nothing, is the name it's kept under or its topic).
    pub fn plain_title(&self) -> String {
        if self.scratch {
            return match (&self.scratch_name, &self.topic) {
                (Some(n), _) => n.clone(),
                (None, Some(t)) => t.clone(),
                (None, None) => "scratch".into(),
            };
        }
        self.cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
    }
}

fn bar20(frac: f64) -> String {
    let fill = (frac.clamp(0.0, 1.0) * 20.0 + 0.5) as usize;
    (0..20).map(|i| if i < fill { '█' } else { '░' }).collect()
}

fn k(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1000.0 {
        format!("{:.1}k", n / 1000.0)
    } else {
        format!("{n:.0}")
    }
}

pub(crate) fn until(at: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let s = (at - now).max(0);
    if s >= 86_400 { format!("{}d {}h", s / 86_400, (s % 86_400) / 3600) } else { format!("{}h {}m", s / 3600, (s % 3600) / 60) }
}

/// /usage, from get_usage.
fn usage_text(body: &Value, five: Option<Window>, week: Option<Window>) -> String {
    let mut m = String::from("Plan usage");
    if let Some(p) = body.get("subscription_type").and_then(Value::as_str) {
        m.push_str(&format!(" · {p}"));
    }
    for (label, w) in [("session (5h)", five), ("week (7d)   ", week)] {
        if let Some(w) = w {
            m.push_str(&format!("\n  {label}  {}  {:>3.0}%   resets in {}", bar20(w.used), w.used * 100.0, until(w.resets_at)));
        }
    }
    // What this session changed (a plan's use is the bars above: no money figure).
    let sess = &body["session"];
    if let (Some(added), Some(removed)) = (sess.get("total_lines_added").and_then(Value::as_u64), sess.get("total_lines_removed").and_then(Value::as_u64)) {
        m.push_str(&format!("\n  this session      +{added} -{removed} lines"));
    }
    m
}

/// A file as a tab shows it: ./… in its folder, else ~/….
pub fn shown_path(path: &std::path::Path, cwd: &std::path::Path) -> String {
    path.strip_prefix(cwd).map(|r| format!("./{}", r.display())).unwrap_or_else(|_| crate::config::tilde(path))
}

/// /context, from get_context_usage: a bar per category, and where it compacts.
fn context_text(body: &Value, limit: Option<u64>, cwd: &std::path::Path) -> String {
    let total = body.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
    let max = body.get("maxTokens").and_then(Value::as_f64).unwrap_or(200_000.0).max(1.0);
    let mut m = format!("Context usage · {} / {} ({:.0}%)", k(total), k(max), total / max * 100.0);
    m.push_str(&format!("\n  {}", bar20(total / max)));
    let auto = body.get("isAutoCompactEnabled").and_then(Value::as_bool).unwrap_or(true);
    match body.get("autoCompactThreshold").and_then(Value::as_f64).filter(|_| auto) {
        Some(at) => {
            let from = match body.get("autocompactSource").and_then(Value::as_str) {
                Some("model-default") => "the model's default",
                Some("settings") => "a setting or this tab's limit",
                Some(other) => other,
                None => "the engine",
            };
            m.push_str(&format!("\n  compacts by itself at {} (a {} window, from {from})", k(at), k(max)));
        }
        None => m.push_str("\n  auto-compact is off: /compact when it fills"),
    }
    if let Some(l) = limit.filter(|&l| l < 100_000) {
        m.push_str(&format!("\n  this tab's limit: {} (Crud-Code says when it's passed)", k(l as f64)));
    }
    for c in body.get("categories").and_then(Value::as_array).cloned().unwrap_or_default() {
        let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
        let t = c.get("tokens").and_then(Value::as_f64).unwrap_or(0.0);
        if t > 0.0 {
            m.push_str(&format!("\n  {name:<26} {:>7}  {:>5.1}%", k(t), t / max * 100.0));
        }
    }
    let mem = body.get("memoryFiles").and_then(Value::as_array).cloned().unwrap_or_default();
    if !mem.is_empty() {
        m.push_str("\n  memory files:");
        for f in mem {
            let path = f.get("path").and_then(Value::as_str).unwrap_or("?");
            let t = f.get("tokens").and_then(Value::as_f64).unwrap_or(0.0);
            m.push_str(&format!("\n    {:>7}  {}", k(t), shown_path(std::path::Path::new(path), cwd)));
        }
    }
    m
}

/// A turn's error that says the plan's limit stopped it (when no rate_limit_event did).
fn at_limit_words(text: &str) -> bool {
    let t = text.to_lowercase();
    ["hit your limit", "hit your usage limit", "usage limit reached"].iter().any(|w| t.contains(w))
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A moment as the clock here shows it: "15:01", or "Sat 15:01" if not today.
pub fn local_clock(t: i64) -> String {
    let tz = jiff::tz::TimeZone::system();
    let Ok(ts) = jiff::Timestamp::from_second(t) else { return String::new() };
    let z = ts.to_zoned(tz.clone());
    let today = jiff::Timestamp::now().to_zoned(tz).date() == z.date();
    z.strftime(if today { "%H:%M" } else { "%a %H:%M" }).to_string()
}

/// The first web address anywhere in `v` (a sign-in page in a reply).
fn find_url(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if s.starts_with("https://") || s.starts_with("http://") => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(find_url),
        Value::Object(o) => o.values().find_map(find_url),
        _ => None,
    }
}

/// "[2 images]" after a message's text.
fn image_note(text: &str, n: usize) -> String {
    format!("{}[{n} image{}]", if text.is_empty() { "" } else { "  " }, if n > 1 { "s" } else { "" })
}

/// A prompt block's text without the "[N images]" note it shows (the images don't come along).
pub fn strip_image_note(text: &str) -> &str {
    let t = text.trim_end();
    if let Some(open) = t.rfind('[')
        && t.ends_with(']')
        && let Some(n) = t[open + 1..t.len() - 1].strip_suffix(" images").or_else(|| t[open + 1..t.len() - 1].strip_suffix(" image"))
        && n.parse::<usize>().is_ok()
    {
        return t[..open].trim_end();
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    fn session() -> Session {
        Session::new(Account { name: "personal".into(), config_dir: None, work: false }, "/tmp".into(), "claude".into(), Arc::new(|| {}))
    }

    fn feed(s: &mut Session, v: Value) {
        s.apply(protocol::parse(v));
    }

    /// A session whose sends are kept in `sink`, with an engine that can withdraw messages.
    fn sinking() -> Session {
        let mut s = session();
        s.sink = Some(Vec::new());
        s.alive = true;
        s.caps = vec!["interrupt_cancel_queued_v1".into()];
        s
    }

    #[test]
    fn a_handoff_waited_on_is_known_and_one_in_the_background_is_asked_for() {
        let mut s = sinking();
        (s.scratch_tool, s.handoff_tool) = (true, true);
        s.mcp(
            "r1".into(),
            HANDOFF_SERVER.into(),
            serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": SCRATCH_TOOL, "arguments": {"task": "count", "topic": "Count", "background": true}}}),
        );
        s.mcp("r2".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "ask_work", "arguments": {"task": "check"}}}));
        assert!(matches!(s.mcp_calls.as_slice(), [a, b] if a.background && !b.background));
        // Waited on while its call has no result (a Bash command running isn't one).
        let tool = |name: &str, id: &str| {
            let mut b = Block::new(Kind::Tool, name);
            (b.tool, b.tool_use_id) = (Some(name.into()), Some(id.into()));
            b
        };
        s.blocks.push(Block::new(Kind::User, "go"));
        s.blocks.push(tool("Bash", "t1"));
        assert!(!s.handing_off());
        s.blocks.push(tool("mcp__crud__ask_work", "t2"));
        assert!(s.handing_off());
        let mut r = Block::new(Kind::Result, "Handed over");
        r.tool_use_id = Some("t2".into());
        s.blocks.push(r);
        assert!(!s.handing_off() && s.tool_running());
    }

    #[test]
    fn a_hosts_tab_hands_nothing_over_in_a_window() {
        // A window showing a host's tab: handoffs run on the host (which answers), never here too.
        let mut s = sinking();
        (s.scratch_tool, s.handoff_tool, s.hosted) = (true, true, Some(true));
        for (name, args) in [(SCRATCH_TOOL, serde_json::json!({"task": "count"})), ("ask_work", serde_json::json!({"task": "check"}))] {
            s.mcp("r1".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": name, "arguments": args}}));
        }
        assert!(s.mcp_calls.is_empty() && s.sink.as_ref().unwrap().is_empty());
        // Its own: handed over, by the engine running now.
        s.hosted = None;
        s.engine_gen = 3;
        s.mcp("r2".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "ask_work", "arguments": {"task": "check"}}}));
        assert!(matches!(s.mcp_calls.as_slice(), [c] if c.task == "check" && c.engine == 3));
    }

    #[test]
    fn a_tool_switched_off_is_left_out_refused_and_told_to_the_engine() {
        let mut s = sinking();
        (s.scratch_tool, s.tab_tool, s.about_tool) = (true, true, true);
        let call = |s: &mut Session, method: &str, params: Value| -> Value {
            s.mcp("r1".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": method, "params": params}));
            s.sink.as_mut().unwrap().pop().unwrap()
        };
        let names = |v: &Value| -> Vec<String> { v["response"]["response"]["mcp_response"]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect() };
        let init = call(&mut s, "initialize", serde_json::json!({}));
        assert_eq!(init["response"]["response"]["mcp_response"]["result"]["capabilities"]["tools"]["listChanged"], true, "the engine listens for changes");
        // Off before the engine asked: left out, nothing to tell.
        s.set_tools_off(&["show_github".into()]);
        assert!(s.sink.as_ref().unwrap().is_empty());
        let all = names(&call(&mut s, "tools/list", Value::Null));
        assert!(!all.contains(&"show_github".to_string()) && all.contains(&"show_table".to_string()), "{all:?}");
        // (show_map is under project memory's switch.)
        let switches: std::collections::BTreeSet<&str> = all.iter().map(|n| if n == crate::codemap::MAP_COMMAND { crate::codemap::NAME } else { n.as_str() }).collect();
        // (Crud-Edit's switch is its own server's.)
        assert_eq!(switches.len(), crate::config::TOOLS.len() - 2, "every built-in is in config::TOOLS: {all:?}");
        assert!(switches.iter().all(|n| crate::config::TOOLS.contains(n)), "{all:?}");
        // Called anyway (an engine that listed it before): refused, and said why.
        let r = call(&mut s, "tools/call", serde_json::json!({"name": "show_github", "arguments": {}}));
        let r = &r["response"]["response"]["mcp_response"]["result"];
        assert_eq!(r["isError"], true);
        assert!(r["content"][0]["text"].as_str().unwrap().contains("switched off"), "{r}");
        // Changed once it has listed them: told, once; the same again isn't.
        s.set_tools_off(&["show_github".into(), "show_problems".into()]);
        s.set_tools_off(&["show_github".into(), "show_problems".into()]);
        let sent = std::mem::take(s.sink.as_mut().unwrap());
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["request"]["subtype"], "mcp_message");
        assert_eq!(sent[0]["request"]["server_name"], HANDOFF_SERVER);
        assert_eq!(sent[0]["request"]["message"]["method"], "notifications/tools/list_changed");
        // An engine that refuses the notice: no red line.
        let n = s.blocks.len();
        feed(&mut s, json!({"type": "control_response", "response": {"subtype": "error", "request_id": sent[0]["request_id"], "error": "unknown subtype"}}));
        assert_eq!(s.blocks.len(), n);
        let all = names(&call(&mut s, "tools/list", Value::Null));
        assert!(!all.contains(&"show_problems".to_string()) && !all.contains(&"show_github".to_string()), "{all:?}");
        // Back on.
        s.set_tools_off(&[]);
        assert_eq!(names(&call(&mut s, "tools/list", Value::Null)).len(), crate::config::TOOLS.len(), "each, and show_map (Crud-Edit's are its own server's)");
    }

    #[test]
    fn crud_edits_tools_are_a_server_of_their_own_relayed_off_the_windows_thread() {
        let mut s = sinking();
        let call = |s: &mut Session, server: &str, method: &str, params: Value| -> Option<Value> {
            s.mcp("r1".into(), server.into(), serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": method, "params": params}));
            s.sink.as_mut().unwrap().pop().map(|v| v["response"]["response"]["mcp_response"].clone())
        };
        // Not offered (not installed, or off when the engine started): no such server.
        let r = call(&mut s, crate::crudedit::SERVER, "tools/list", Value::Null).unwrap();
        assert_eq!(r["error"]["message"], "unknown server");
        s.edit_on = true;
        s.sandbox = Some(crate::sandbox::Policy { kind: crate::sandbox::Kind::Hide, rw: vec![], ro: vec![], hide: vec![], gpg: None, home: None, shared: Default::default() });
        let init = call(&mut s, crate::crudedit::SERVER, "initialize", serde_json::json!({"protocolVersion": "2025-11-25"})).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], crate::crudedit::SERVER);
        assert!(init["result"]["instructions"].as_str().unwrap().contains("sandboxed"));
        assert!(call(&mut s, crate::crudedit::SERVER, "tools/list", Value::Null).unwrap()["result"]["tools"].is_array());
        assert!(s.edit_listed.is_some());
        // A call goes to a thread: answered when it's done, not now.
        assert!(call(&mut s, crate::crudedit::SERVER, "tools/call", serde_json::json!({"name": "view_window", "arguments": {}})).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while s.sink.as_ref().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            s.finish_jobs();
        }
        let r = s.sink.as_mut().unwrap().pop().unwrap();
        assert_eq!(r["response"]["request_id"], "r1");
        assert_eq!(r["response"]["response"]["mcp_response"]["result"]["isError"], true, "{r}");
        // Switched off: none listed, a call refused; the engine told.
        s.set_tools_off(&[crate::crudedit::SWITCH.into()]);
        let told = s.sink.as_mut().unwrap().pop().unwrap();
        assert_eq!(told["request"]["server_name"], crate::crudedit::SERVER);
        assert_eq!(call(&mut s, crate::crudedit::SERVER, "tools/list", Value::Null).unwrap()["result"]["tools"], serde_json::json!([]));
        let r = call(&mut s, crate::crudedit::SERVER, "tools/call", serde_json::json!({"name": "list_documents", "arguments": {}})).unwrap();
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("switched off"));
    }

    #[test]
    fn crud_codes_own_tools_go_to_the_window_and_a_scratch_tab_makes_no_more() {
        let mut s = sinking();
        let call = |s: &mut Session, method: &str, params: Value| -> Option<Value> {
            s.mcp("r1".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": method, "params": params}));
            s.sink.as_mut().unwrap().pop()
        };
        let names = |v: &Value| -> Vec<String> { v["response"]["response"]["mcp_response"]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect() };
        // A host's tab: crud_code only (there's no window to open a scratch tab).
        s.about_tool = true;
        let all = names(&call(&mut s, "tools/list", Value::Null).unwrap());
        assert!(all.iter().any(|n| n == ABOUT_TOOL) && !all.iter().any(|n| n == SCRATCH_TOOL), "{all:?}");
        s.scratch_tool = true;
        let all = names(&call(&mut s, "tools/list", Value::Null).unwrap());
        assert!(all.iter().any(|n| n == ABOUT_TOOL) && all.iter().any(|n| n == SCRATCH_TOOL), "{all:?}");
        // Answered by the window: nothing said yet.
        assert!(call(&mut s, "tools/call", serde_json::json!({"name": ABOUT_TOOL, "arguments": {"view": "status"}})).is_none());
        assert_eq!(s.about_calls.len(), 1);
        assert_eq!(s.about_calls[0].2, "status");
        assert!(call(&mut s, "tools/call", serde_json::json!({"name": SCRATCH_TOOL, "arguments": {"task": " look into it ", "model": "sonnet"}})).is_none());
        let c = s.mcp_calls.pop().unwrap();
        assert!(c.scratch && c.task == "look into it" && c.model.as_deref() == Some("sonnet"), "{c:?}");
        // Refused with why: no task, a model that isn't a name.
        for args in [serde_json::json!({"task": " "}), serde_json::json!({"task": "x", "model": "sonnet --dangerously"})] {
            let r = call(&mut s, "tools/call", serde_json::json!({"name": SCRATCH_TOOL, "arguments": args})).unwrap();
            assert_eq!(r["response"]["response"]["mcp_response"]["result"]["isError"], true, "{r}");
        }
        assert!(s.mcp_calls.is_empty());
        // Crud-Code's own state is read without asking; a scratch tab is asked for as Claude Code
        // asks (it starts a conversation).
        let ask = |s: &mut Session, tool: &str| {
            feed(s, json!({"type": "control_request", "request_id": "p1", "request": {"subtype": "can_use_tool", "tool_name": tool, "input": {}}}));
            s.sink.as_mut().unwrap().pop().is_none()
        };
        assert!(!ask(&mut s, "mcp__crud__crud_code"), "allowed");
        s.handoff_tool = true;
        assert!(ask(&mut s, "mcp__crud__ask_scratch"), "asked");
        // A scratch tab doesn't make more.
        s.scratch = true;
        let all = names(&call(&mut s, "tools/list", Value::Null).unwrap());
        assert!(all.iter().any(|n| n == ABOUT_TOOL) && !all.iter().any(|n| n == SCRATCH_TOOL), "{all:?}");
    }

    #[test]
    fn show_git_asks_the_window_for_the_page_and_sends_claude_none_of_it() {
        let mut s = sinking();
        let call = |s: &mut Session, method: &str, params: Value| -> String {
            s.mcp("r1".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": method, "params": params}));
            s.sink.as_mut().unwrap().pop().unwrap().to_string()
        };
        assert!(call(&mut s, "tools/list", Value::Null).contains("\"show_git\""), "every tab has it");
        // show_files: a folder named in the wrong case is shown as it is, and Claude is told
        // there's nothing to describe.
        let repo_lower = env!("CARGO_MANIFEST_DIR").to_lowercase();
        if repo_lower != env!("CARGO_MANIFEST_DIR") {
            let said = call(&mut s, "tools/call", serde_json::json!({"name": "show_files", "arguments": {"paths": [repo_lower]}}));
            assert!(said.contains(&format!("the folder {}", env!("CARGO_MANIFEST_DIR"))), "{said}");
        }
        let said = call(&mut s, "tools/call", serde_json::json!({"name": "show_files", "arguments": {"paths": [env!("CARGO_MANIFEST_DIR")]}}));
        assert!(said.contains("no need to list, describe or explain"), "{said}");
        let show = |path: &str, changes: bool| serde_json::json!({"name": "show_git", "arguments": {"path": path, "changes": changes}});
        // A file in a repository: its folder, on its changes.
        let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let said = call(&mut s, "tools/call", show(&repo.join("Cargo.toml").to_string_lossy(), true));
        assert_eq!(s.git_wanted.take(), Some((repo.clone(), true)));
        assert!(said.contains("Shown to the user") && said.contains("\"isError\":false"), "{said}");
        // Not a path it can use: said so, nothing opened.
        assert!(call(&mut s, "tools/call", show("src/lib", false)).contains("absolute path"));
        assert!(call(&mut s, "tools/call", show("/nonexistent/repo", false)).contains("Not found"));
        assert_eq!(s.git_wanted, None);
        // Sandboxed (work): not told whether something outside it exists; the page (git run in
        // the sandbox) shows the user what it can.
        s.sandbox = Some(crate::sandbox::Policy { kind: crate::sandbox::Kind::Allow, rw: vec![], ro: vec![], hide: vec![], gpg: None, home: None, shared: Default::default() });
        let said = call(&mut s, "tools/call", show("/nonexistent/repo", false));
        assert!(!said.contains("Not found"), "{said}");
        assert_eq!(s.git_wanted.take(), Some(("/nonexistent/repo".into(), false)));
    }

    #[test]
    fn a_sanitizer_log_is_read_off_the_window_thread_and_its_result_shows_the_problems() {
        let dir = std::env::temp_dir().join(format!("crud-sanjob-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("asan.log");
        std::fs::write(&log, "==1==ERROR: AddressSanitizer: heap-use-after-free on address 0x60 at pc 0x5\nREAD of size 4 at 0x60 thread T0\n    #0 0x5 in f /src/a.c:8\nSUMMARY: AddressSanitizer: heap-use-after-free /src/a.c:8 in f\n").unwrap();
        let mut s = sinking();
        let args = serde_json::json!({"path": log.to_string_lossy()});
        s.mcp("r9".into(), HANDOFF_SERVER.into(), serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "show_sanitizer", "arguments": args}}));
        assert!(s.sink.as_ref().unwrap().is_empty(), "Claude's answer waits for the log to be read");
        let t0 = std::time::Instant::now();
        while s.sink.as_ref().unwrap().is_empty() && t0.elapsed() < std::time::Duration::from_secs(10) {
            s.pump();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let sent = s.sink.as_mut().unwrap().pop().expect("answered").to_string();
        assert!(sent.contains("r9") && sent.contains("1. ASan heap-use-after-free") && sent.contains("at f (/src/a.c:8)"), "{sent}");
        // The call and its result arrive in the conversation: the result shows the problems.
        let mut call = Block::new(Kind::Tool, crate::sanitizer::TOOL);
        (call.tool, call.tool_use_id, call.input) = (Some(crate::sanitizer::TOOL.into()), Some("toolu_9".into()), Some(args));
        s.blocks.push(call);
        s.tool_names.insert("toolu_9".into(), crate::sanitizer::TOOL.into());
        s.apply(Msg::ToolResults {
            results: vec![protocol::ToolResult { tool_use_id: "toolu_9".into(), text: "Shown to the user".into(), is_error: false, pics: Vec::new() }],
            parent: None,
            agent: None,
        });
        // (A guess at the next prompt is kept only when asked for, and not mid-turn.)
        s.apply(Msg::Suggestion("run it again".into()));
        assert_eq!(s.suggestion, None, "not asked for");
        (s.suggestions, s.busy) = (true, true);
        s.apply(Msg::Suggestion("run it again".into()));
        assert_eq!(s.suggestion, None, "not mid-turn");
        s.busy = false;
        s.apply(Msg::Suggestion("  run it again \n".into()));
        assert_eq!(s.suggestion.as_deref(), Some("run it again"));
        s.suggestion = None;
        let shown = s.blocks.last().unwrap();
        assert!(matches!(shown.panel.as_deref(), Some(crate::panel::Panel::Sanitizer(s)) if s.log.issues.len() == 1 && s.log.issues[0].kind == "heap-use-after-free"), "{:?}", shown.panel);
        assert!(s.panels.is_empty(), "taken by its result");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_an_engine_was_asked_is_forgotten_when_another_takes_its_place() {
        // A resumed tab replaces the engine it started with: it never answers what it was asked,
        // and the tab would wait for it for ever (a snapshot of a small transcript did).
        let dir = std::env::temp_dir().join(format!("crud-restart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new(Account { name: "personal".into(), config_dir: Some(dir.clone()), work: false }, dir.clone(), "true".into(), Arc::new(|| {}));
        s.sink = Some(Vec::new());
        s.request(Req::Usage { show: false });
        let asked = s.pending.keys().next().cloned().expect("asked");
        s.start(Some("11111111-2222-3333-4444-555555555555".into()), false);
        assert!(!s.pending.contains_key(&asked), "the old engine's question is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_transcript_put_in_front_moves_what_streams_and_waits() {
        let mut s = session();
        s.blocks = vec![Block::new(Kind::Sys, "note"), Block::new(Kind::Assistant, "stream")];
        s.cur_text = Some(1);
        s.queue.push_back(("later".into(), vec![], 1, 0));
        // The transcript's end, in front of what's here.
        assert_eq!(s.splice_front(0, vec![Block::new(Kind::User, "c"), Block::new(Kind::Assistant, "d")]), 2);
        assert_eq!((s.cur_text, s.queue[0].2), (Some(3), 3));
        // Then the whole in its place.
        let whole = ["a", "b", "c", "d"].map(|t| Block::new(Kind::User, t)).to_vec();
        assert_eq!(s.splice_front(2, whole), 2);
        assert_eq!((s.cur_text, s.queue[0].2), (Some(5), 5));
        assert_eq!(s.blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c", "d", "note", "stream"]);
    }

    #[test]
    fn a_message_typed_during_a_turn_goes_at_once_and_joins_where_it_is_read() {
        let done = json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"});
        let mut s = sinking();
        s.submit("run the tests", vec![]);
        assert!(s.busy);
        let n = s.blocks.len();
        // Typed while Claude works: sent now for its next step, shown as waiting, not a block yet.
        s.submit("and the lints", vec![]);
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["priority"], "next");
        assert_eq!(sent["message"]["content"], "and the lints");
        assert_eq!(s.waiting.len(), 1);
        assert_eq!(s.blocks.len(), n);
        // Claude reads it at its next step: it joins the conversation there.
        let uuid = s.waiting[0].uuid.clone();
        feed(&mut s, json!({"type": "user", "isReplay": true, "uuid": uuid, "message": {"role": "user", "content": "and the lints"}}));
        assert!(s.waiting.is_empty());
        assert_eq!(s.blocks.last().unwrap().text, "and the lints");
        feed(&mut s, done.clone());
        assert!(!s.busy);

        // The turn ends before Claude read it: still busy, for the turn the engine runs for it.
        s.submit("first", vec![]);
        s.submit("second", vec![]);
        feed(&mut s, done.clone());
        assert!(s.busy, "a turn is coming for what's waiting");
        let uuid = s.waiting[0].uuid.clone();
        feed(&mut s, json!({"type": "user", "isReplay": true, "uuid": uuid, "message": {"role": "user", "content": "second"}}));
        assert!(s.busy);
        feed(&mut s, done.clone());
        assert!(!s.busy);

        // A command waits for the turn's end, as before.
        s.submit("third", vec![]);
        s.submit("/compact", vec![]);
        assert!(s.waiting.is_empty());
        assert!(s.blocks.last().unwrap().queued);
    }

    #[test]
    fn a_turn_going_onto_extra_usage_stops_and_what_is_sent_waits_for_the_reset_unless_allowed() {
        let mut s = sinking();
        let reset = now_secs() + 3600;
        let user_sent = |s: &Session| s.sink.as_ref().unwrap().iter().filter(|m| m["type"] == "user").count();
        s.submit("refactor it", Vec::new());
        assert!(s.busy);
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": reset, "isUsingOverage": true}}));
        assert!(!s.busy, "interrupted");
        assert!(s.sink.as_ref().unwrap().iter().any(|m| m["request"]["subtype"] == "interrupt"));
        assert_eq!(s.held_until, Some(reset));
        assert!(s.held() && s.status.starts_with("held until"));
        assert!(s.blocks.iter().any(|b| b.text.starts_with("⏸ Stopped at the plan's limit: going on would use extra usage")));
        // The interrupted turn's end sends nothing queued; a message waits.
        feed(&mut s, json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "", "session_id": "s"}));
        let before = user_sent(&s);
        s.submit("and this", Vec::new());
        assert!(s.blocks.last().unwrap().queued);
        assert!(!s.tick());
        assert_eq!(user_sent(&s), before);
        // The reset comes: it goes.
        s.held_until = Some(now_secs() - 1);
        assert!(s.tick());
        assert_eq!(user_sent(&s), before + 1);
        assert!(s.held_until.is_none() && !s.blocks.last().unwrap().queued);

        // Allowed for this account: it goes on.
        let mut s = sinking();
        s.extra_ok = true;
        s.submit("refactor it", Vec::new());
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": reset, "isUsingOverage": true}}));
        assert!(s.busy && s.overage && s.held_until.is_none());
    }

    #[test]
    fn at_the_plans_limit_it_carries_on_after_the_reset_if_asked_to() {
        let mut s = sinking();
        s.auto_continue = true;
        // (Extra usage allowed here: its own test is below.)
        s.extra_ok = true;
        let reset = now_secs() + 3600;
        let limit = |s: &mut Session, event: bool| {
            s.submit("refactor it", Vec::new());
            if event {
                feed(s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": reset, "rateLimitType": "five_hour"}}));
            }
            feed(s, json!({"type": "result", "subtype": "success", "is_error": true, "result": "You've hit your limit · resets 3pm", "session_id": "s"}));
        };
        limit(&mut s, true);
        assert_eq!(s.continue_at, Some(reset + 60));
        assert!(s.status.starts_with("carries on at "), "{}", s.status);
        assert!(s.blocks.iter().any(|b| b.text.starts_with("⏸ The plan's limit is reached. This tab carries on at")));
        assert!(!s.tick(), "not before the reset");
        // The moment comes: "continue" goes, as a message of its own.
        s.continue_at = Some(now_secs() - 1);
        assert!(s.tick());
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        let c = &sent["message"]["content"];
        assert_eq!((sent["type"].as_str(), c.as_str().or(c[0]["text"].as_str())), (Some("user"), Some("continue")));
        assert!(s.busy && s.continue_at.is_none() && s.status != "idle");
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": reset + 18000}}));
        s.cache_from = None;
        feed(&mut s, json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"}));
        assert_eq!((s.continue_at, s.status.as_str()), (None, "idle"));
        // The turn's end starts the prompt cache's clock; extra usage is said (and unsaid).
        assert!(s.cache_from.is_some_and(|t| (now_secs() - t).abs() <= 2));
        assert!(!s.overage);
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "isUsingOverage": true}}));
        assert!(s.overage);
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}}));
        assert!(s.overage, "kept while not said");
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "isUsingOverage": false}}));
        assert!(!s.overage);

        // Sending something yourself calls it off; so does turning the setting off (cancel).
        limit(&mut s, true);
        assert!(s.continue_at.is_some());
        s.submit("never mind, do this", Vec::new());
        assert!(s.continue_at.is_none());
        feed(&mut s, json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"}));

        // Off: it only says when the limit resets. With no event, the words and a full window do.
        s.auto_continue = false;
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning"}}));
        s.five_hour = Some(Window { used: 1.0, resets_at: reset });
        limit(&mut s, false);
        assert!(s.continue_at.is_none());
        assert!(s.blocks.last().unwrap().text.starts_with("⏸ The plan's limit is reached; it resets at "), "{}", s.blocks.last().unwrap().text);
        // Any other error isn't the limit.
        s.submit("again", Vec::new());
        feed(&mut s, json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "API Error: 500", "session_id": "s"}));
        assert!(!s.blocks.last().unwrap().text.starts_with("⏸"));
    }

    #[test]
    fn the_plans_usage_is_asked_again_once_at_a_time_and_says_when_it_was_heard() {
        let mut s = sinking();
        let asked = |s: &Session| s.sink.as_ref().unwrap().iter().filter(|v| v["request"]["subtype"] == "get_usage").count();
        // Not before the engine has answered its start.
        s.ask_usage();
        assert_eq!(asked(&s), 0);
        s.init = Some(Default::default());
        s.ask_usage();
        s.ask_usage();
        assert_eq!(asked(&s), 1, "once while it's being asked");
        assert!(s.usage_at.is_none());
        let rid = s.sink.as_ref().unwrap().last().unwrap()["request_id"].as_str().unwrap().to_string();
        let body = json!({"rate_limits": {"five_hour": {"utilization": 12.0}, "seven_day": {"utilization": 7.0}}});
        feed(&mut s, json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": body}}));
        assert_eq!((s.five_hour.map(|w| w.used), s.seven_day.map(|w| w.used)), (Some(0.12), Some(0.07)));
        let heard = s.usage_at.expect("heard");
        s.ask_usage();
        assert_eq!(asked(&s), 2, "and again once answered");
        // A turn's rate-limit event says it too.
        feed(&mut s, json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "unifiedWindows": {"five_hour": {"utilization": 0.2, "resetsAt": 1}}}}));
        assert!(s.usage_at.unwrap() > heard);
        assert_eq!(s.five_hour.map(|w| w.used), Some(0.2));
    }

    #[test]
    fn the_mcp_panel_asks_the_engine_and_acts_on_a_server() {
        let mut s = sinking();
        let last = |s: &Session| s.sink.as_ref().unwrap().last().unwrap().clone();
        let reply = |s: &mut Session, body: Value| {
            let rid = last(s)["request_id"].as_str().unwrap().to_string();
            feed(s, json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": body}}));
        };
        let fail = |s: &mut Session, error: &str| {
            let rid = last(s)["request_id"].as_str().unwrap().to_string();
            feed(s, json!({"type": "control_response", "response": {"subtype": "error", "request_id": rid, "error": error}}));
        };
        s.mcp_panel();
        assert_eq!(last(&s)["request"]["subtype"], "mcp_status");
        reply(&mut s, json!({"mcpServers": [{"name": "github", "status": "connected"}, {"name": "linear", "status": "needs-auth"}]}));
        assert!(std::mem::take(&mut s.mcp_ready));
        assert_eq!(s.mcp_servers[1]["name"], "linear");

        s.mcp_toggle("github", false);
        assert_eq!(last(&s)["request"], json!({"subtype": "mcp_toggle", "serverName": "github", "enabled": false}));
        reply(&mut s, Value::Null);
        assert!(s.blocks.last().unwrap().text.contains("github is off"));
        assert_eq!(last(&s)["request"]["subtype"], "mcp_status", "the list is read again");
        reply(&mut s, json!({"mcpServers": [{"name": "github", "status": "disabled"}]}));
        assert!(!s.mcp_ready, "a refresh doesn't open the panel");

        s.mcp_auth("linear");
        assert_eq!(last(&s)["request"], json!({"subtype": "mcp_authenticate", "serverName": "linear"}));
        reply(&mut s, json!({"authUrl": "https://mcp.linear.app/authorize?x=1", "requiresUserAction": true}));
        assert_eq!(s.open_url.take().as_deref(), Some("https://mcp.linear.app/authorize?x=1"));

        s.mcp_reconnect("postgres");
        fail(&mut s, "Connection closed");
        assert!(s.blocks.iter().any(|b| b.kind == Kind::Error && b.text == "postgres: Connection closed"));
    }

    #[test]
    fn status_says_what_the_prompt_cache_keeps() {
        let mut s = sinking();
        let status = |s: &mut Session| {
            s.show_status();
            let rid = s.sink.as_ref().unwrap().last().unwrap()["request_id"].as_str().unwrap().to_string();
            feed(
                s,
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"sections": [{"title": "Status", "rows": [{"label": "Model", "value": "fable"}]}]}}}),
            );
            s.blocks.last().unwrap().text.clone()
        };
        assert!(!status(&mut s).contains("Prompt cache"), "no turn yet");
        s.cache_from = Some(now_secs() - 600);
        let t = status(&mut s);
        assert!(t.contains("Prompt cache       50 min left (it keeps the conversation an hour after each reply"), "{t}");
        s.overage = true;
        assert!(status(&mut s).contains("Prompt cache       gone (kept 5 minutes after each reply): the next message reads the whole conversation again"));
    }

    #[test]
    fn retry_rewinds_then_sends_the_same_prompt() {
        let mut s = sinking();
        s.submit("write the docs", vec![Image { media_type: "image/png".into(), data: "AAAA".into() }]);
        let uuid = s.blocks.last().unwrap().uuid.clone().unwrap();
        feed(&mut s, json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"}));
        let reply = |s: &mut Session, body: Value| {
            let rid = s.sink.as_ref().unwrap().last().unwrap()["request_id"].as_str().unwrap().to_string();
            feed(s, json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": body}}));
        };
        // Keeping the files: the conversation goes back, then the prompt (and its image) again.
        s.retry(&uuid, false);
        assert_eq!(s.sink.as_ref().unwrap().last().unwrap()["request"]["subtype"], "rewind_conversation");
        reply(&mut s, json!({"rewound": true, "prefillText": "write the docs"}));
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["type"], "user");
        assert_eq!(sent["message"]["content"][0]["text"], "write the docs");
        assert_eq!(sent["message"]["content"][1]["type"], "image");
        assert!(s.busy);
        assert_eq!(s.blocks.iter().filter(|b| b.kind == Kind::User).count(), 1, "the old prompt went with the rewind");
        let uuid = s.blocks.last().unwrap().uuid.clone().unwrap();
        feed(&mut s, json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"}));

        // Undoing the files too: they go back before the prompt goes out.
        s.retry(&uuid, true);
        reply(&mut s, json!({"rewound": true, "prefillText": "write the docs"}));
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["request"]["subtype"], "rewind_files");
        assert!(!s.busy, "not before the files are back");
        reply(&mut s, json!({"canRewind": true}));
        assert_eq!(s.sink.as_ref().unwrap().last().unwrap()["type"], "user");
        assert!(s.busy);
        assert_eq!(strip_image_note("look  [2 images]"), "look");
        assert_eq!(strip_image_note("[1 image]"), "");
        assert_eq!(strip_image_note("see [link]"), "see [link]");
    }

    #[test]
    fn send_now_stops_the_writing_and_keeps_what_waits() {
        let mut s = sinking();
        s.submit("long job", vec![]);
        // Nothing waiting: nothing to hurry, the turn goes on.
        assert!(!s.send_now());
        assert!(s.busy);
        s.submit("and this, now", vec![]);
        let uuid = s.waiting[0].uuid.clone();
        assert!(s.send_now());
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["request"]["subtype"], "interrupt");
        assert!(sent["request"].get("cancel_queued").is_none(), "what waits stays with the engine");
        assert_eq!(s.waiting.len(), 1);
        // The stopped turn ends; the engine's turn for what waited follows.
        feed(&mut s, json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "", "session_id": "s"}));
        assert!(s.busy, "a turn is coming for what's waiting");
        feed(&mut s, json!({"type": "user", "isReplay": true, "uuid": uuid, "message": {"role": "user", "content": "and this, now"}}));
        assert!(s.waiting.is_empty() && s.busy);
        assert_eq!(s.blocks.iter().rev().find(|b| b.kind == Kind::User).unwrap().text, "and this, now");
    }

    #[test]
    fn stopping_or_up_takes_back_what_claude_has_not_read() {
        let mut s = sinking();
        s.submit("long job", vec![]);
        s.submit("oops, not that", vec![]);
        let uuid = s.waiting[0].uuid.clone();
        // Esc: interrupt that withdraws it; the engine lists it as cancelled.
        s.interrupt();
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["request"]["subtype"], "interrupt");
        assert_eq!(sent["request"]["cancel_queued"], true);
        let rid = sent["request_id"].as_str().unwrap().to_string();
        feed(&mut s, json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"still_queued": [], "cancelled": [uuid]}}}));
        assert!(s.waiting.is_empty());
        assert_eq!(s.put_back.len(), 1);
        assert_eq!(s.put_back[0].0, "oops, not that");

        // ↑: the last one, if the engine hadn't taken it in.
        s.put_back.clear();
        s.submit("again", vec![]);
        s.submit("edit me", vec![]);
        assert!(s.withdraw_last());
        let sent = s.sink.as_ref().unwrap().last().unwrap().clone();
        assert_eq!(sent["request"]["subtype"], "cancel_async_message");
        let rid = sent["request_id"].as_str().unwrap().to_string();
        feed(&mut s, json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"cancelled": true}}}));
        assert_eq!(s.put_back[0].0, "edit me");
        assert!(s.waiting.is_empty());
        assert!(!s.withdraw_last(), "nothing left waiting");
    }

    #[test]
    fn the_context_nudge_comes_once_per_climb() {
        let mut s = session();
        let done = json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"});
        let nudges = |s: &Session| s.blocks.iter().filter(|b| b.text.starts_with("Context is at")).count();
        s.compact_at = Some(117_000);
        s.context_tokens = 90_000;
        feed(&mut s, done.clone());
        assert_eq!(nudges(&s), 0, "under 85% of where it compacts");
        s.context_tokens = 100_000;
        feed(&mut s, done.clone());
        assert_eq!(nudges(&s), 1);
        assert!(s.blocks.last().unwrap().text.contains("compacts by itself at 117.0k"));
        feed(&mut s, done.clone());
        assert_eq!(nudges(&s), 1, "once per climb");
        // Compacted: down again, so the next climb is told again.
        s.context_tokens = 30_000;
        feed(&mut s, done.clone());
        s.context_tokens = 105_000;
        feed(&mut s, done.clone());
        assert_eq!(nudges(&s), 2);
        // The tab's own limit, under what the engine can do: told once it's passed.
        s.ctx_limit = Some(60_000);
        s.nudged = false;
        s.context_tokens = 55_000;
        feed(&mut s, done.clone());
        assert_eq!(nudges(&s), 2);
        s.context_tokens = 61_000;
        feed(&mut s, done);
        assert_eq!(nudges(&s), 3);
        assert!(s.blocks.last().unwrap().text.contains("past this tab's 60.0k limit"));
    }

    /// A check that went wrong: its panel in place, and what it found in the input box to send;
    /// one that passed puts nothing there.
    #[test]
    fn a_check_that_went_wrong_is_put_in_the_input_box() {
        let dir = std::env::temp_dir().join(format!("crud-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = sinking();
        for (cmd, log, code) in [("cargo build", "error[E0425]: cannot find value `x` in this scope\n --> src/main.rs:3:5\n", 101), ("true", "", 0)] {
            let path = dir.join(format!("{code}.log"));
            std::fs::write(&path, log).unwrap();
            let input = json!({"path": path, "title": cmd, "exit_code": code});
            s.here(
                "show_problems",
                json!({"check": cmd}),
                Box::new(move || {
                    let (text, is_error, found) = crate::problems::run(&input, std::path::Path::new("/"), None);
                    crate::panel::Done { text, is_error, panel: found.map(|f| crate::panel::Panel::Problems(crate::problems::Shown::new(f))) }
                }),
            );
            let until = Instant::now() + Duration::from_secs(10);
            while s.blocks.last().is_none_or(|b| b.panel.is_none()) {
                assert!(Instant::now() < until, "no panel");
                std::thread::sleep(Duration::from_millis(5));
                s.pump();
            }
            let said = s.check_failed.take();
            if code == 0 {
                assert_eq!(said, None);
            } else {
                let said = said.expect("what failed, to send");
                assert!(
                    said.starts_with("cargo build (rustc): 1 error in 1 file. It exited with 101.")
                        && !said.contains("They see")
                        && said.contains("cannot find value `x`")
                        && said.ends_with("Fix these."),
                    "{said}"
                );
            }
        }
        assert!(s.sink.as_ref().unwrap().is_empty(), "nothing went to the engine");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A panel typed as a command: worked out here, shown in its place, and nothing to Claude.
    #[test]
    fn a_panel_typed_as_a_command_is_shown_and_not_sent() {
        let dir = std::env::temp_dir().join(format!("crud-here-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.json"), r#"{"name": "x", "list": [1, 2, 3]}"#).unwrap();
        let mut s = sinking();
        assert!(!s.show_here("show_git", json!({})), "only the tools that work something out");
        assert!(s.show_here("show_json", json!({"path": dir.join("a.json")})));
        let until = Instant::now() + Duration::from_secs(10);
        while s.blocks.last().is_none_or(|b| b.panel.is_none()) {
            assert!(Instant::now() < until, "no panel");
            std::thread::sleep(Duration::from_millis(5));
            s.pump();
        }
        let (call, shown) = (&s.blocks[s.blocks.len() - 2], s.blocks.last().unwrap());
        assert_eq!((call.kind, call.tool.as_deref(), shown.kind, shown.is_error), (Kind::Tool, Some("mcp__crud__show_json"), Kind::Result, false));
        assert!(s.sink.as_ref().unwrap().is_empty(), "nothing went to the engine");
        // One that can't: why, in its place.
        s.show_here("show_json", json!({"path": dir.join("gone.json")}));
        while s.blocks.last().is_some_and(|b| b.text == "running…") {
            assert!(Instant::now() < until, "no answer");
            std::thread::sleep(Duration::from_millis(5));
            s.pump();
        }
        assert!(s.blocks.last().unwrap().is_error && s.blocks.last().unwrap().panel.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remote_control_follows_the_account_and_messages_from_elsewhere_show() {
        let asked_on = |s: &Session| s.sink.iter().flatten().filter(|v| v["request"]["subtype"] == "remote_control" && v["request"]["enabled"] == true).count();
        let mut s = session();
        let init = |auto: bool| json!({"type": "control_response", "response": {"subtype": "success", "request_id": "i", "response": {"commands": [], "claude_code_version": "x", "remote_control_available": true, "remote_control_auto_enable": auto}}});
        // The account wants it for every session: on by itself.
        feed(&mut s, init(true));
        assert!(s.remote.on);
        feed(&mut s, json!({"type": "system", "subtype": "bridge_state", "state": "connected"}));
        assert_eq!(s.remote.state, "connected");
        // Turned off here: a restart (a new handshake) doesn't turn it back on.
        s.set_remote(false);
        s.remote.state.clear();
        feed(&mut s, init(true));
        assert!(!s.remote.on);
        feed(&mut s, json!({"type": "system", "subtype": "bridge_state", "state": "disconnected"}));
        assert!(s.remote.state.is_empty());
        // Turned on by hand: back on after a restart, even when the account doesn't ask for it.
        s.set_remote(true);
        feed(&mut s, init(false));
        assert!(s.remote.on);
        // Kept for the tab's next opening (or its host's successor), and as it was there: on, or
        // turned off even though the account asks for it.
        for (kept, auto, on) in [(Some(true), false, true), (Some(false), true, false), (None, true, true), (None, false, false)] {
            let mut again = sinking();
            again.remote.keep(kept);
            feed(&mut again, init(auto));
            assert_eq!(again.remote.on, on, "{kept:?}, the account's: {auto}");
            assert_eq!(asked_on(&again), usize::from(on));
        }
        // A host's tab in a window: the host turns it on (once); the window only shows it.
        let mut shown = sinking();
        shown.hosted = Some(false);
        shown.remote.keep(Some(true));
        feed(&mut shown, init(true));
        assert!(shown.remote.on);
        assert_eq!(asked_on(&shown), 0);

        // A prompt typed in the Claude app starts a turn here: shown, and the tab is busy.
        feed(&mut s, json!({"type": "user", "isReplay": true, "origin": {"kind": "human"}, "message": {"role": "user", "content": "how far along?"}}));
        assert_eq!(s.blocks.last().unwrap().text, "⇱ from the Claude app: how far along?");
        assert!(!s.busy);
        feed(&mut s, json!({"type": "stream_event", "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": null}));
        assert!(s.busy);
        feed(&mut s, json!({"type": "result", "subtype": "success", "is_error": false, "result": "", "session_id": "s"}));
        assert!(!s.busy);
        // Another session's message; our own prompt echoed back is not shown twice.
        feed(
            &mut s,
            json!({"type": "user", "isReplay": true, "isSynthetic": true, "origin": {"kind": "peer", "name": "laptop", "body": "ping"}, "message": {"role": "user", "content": "Another Claude session sent a message: …"}}),
        );
        assert_eq!(s.blocks.last().unwrap().text, "⇄ from laptop: ping");
        let n = s.blocks.len();
        feed(&mut s, json!({"type": "user", "isReplay": true, "message": {"role": "user", "content": "my own prompt"}}));
        assert_eq!(s.blocks.len(), n);

        // A permission answered in the app goes away here.
        feed(&mut s, json!({"type": "control_request", "request_id": "p1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}, "tool_use_id": "t1"}}));
        assert!(s.perm.is_some());
        feed(&mut s, json!({"type": "control_cancel_request", "request_id": "other"}));
        assert!(s.perm.is_some());
        feed(&mut s, json!({"type": "control_cancel_request", "request_id": "p1"}));
        assert!(s.perm.is_none());
    }

    #[test]
    fn the_engines_rename_names_the_tab() {
        let mut s = session();
        assert_eq!(s.title(), "tmp");
        feed(&mut s, json!({"type": "user", "message": {"role": "user", "content": "<local-command-stdout>Session renamed to: lero-scan</local-command-stdout>"}}));
        assert_eq!(s.name.as_deref(), Some("lero-scan"));
        assert_eq!(s.title(), "lero-scan");
        // A scratch chat's name gives way to it too; a fresh session has none.
        s.scratch = true;
        s.scratch_name = Some("Hello, my name is…".into());
        assert_eq!(s.title(), "lero-scan");
        s.clear();
        assert_eq!(s.title(), "Hello, my name is…");
    }

    /// Claude Code 2.1.346's /rename, as it sends it: the title on its own, then what it says as a
    /// reply of Claude's (not the `<local-command-stdout>` message older ones sent).
    fn retitled(s: &mut Session, title: &str) {
        feed(s, json!({"type": "system", "subtype": "session_title_changed", "title": title, "session_id": "s1"}));
    }

    #[test]
    fn a_title_the_engine_announces_names_the_tab() {
        let mut s = session();
        retitled(&mut s, "Install guide (second try)");
        feed(
            &mut s,
            json!({"type": "assistant", "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "Session renamed to: Install guide (second try)"}]}, "parent_tool_use_id": null,
                "local_command_source": "<local-command-stdout>Session renamed to: Install guide (second try)</local-command-stdout>"}),
        );
        assert_eq!(s.title(), "Install guide (second try)");
        // The title itself adds nothing to the conversation: what's said of it is the reply.
        assert_eq!(s.blocks.iter().map(|b| b.kind).collect::<Vec<_>>(), [Kind::Assistant]);
        retitled(&mut s, "second");
        assert_eq!(s.title(), "second");
    }

    #[test]
    fn a_title_announced_again_leaves_a_later_name_alone() {
        // The engine says its title again each time it starts on the conversation (a new model, an
        // effort): a name given here since (/keep) stays.
        let mut s = session();
        retitled(&mut s, "first");
        s.name = Some("kept as".into());
        retitled(&mut s, "first");
        assert_eq!(s.title(), "kept as");
        retitled(&mut s, "renamed since");
        assert_eq!(s.title(), "renamed since");
        // Another conversation's title counts, even one like the last.
        s.clear();
        assert_eq!(s.title(), "tmp");
        retitled(&mut s, "renamed since");
        assert_eq!(s.title(), "renamed since");
    }

    #[test]
    fn with_session_names_off_a_tab_keeps_its_folders_name() {
        let mut s = session();
        s.session_names = false;
        retitled(&mut s, "Install guide");
        assert_eq!((s.title(), s.plain_title()), ("tmp".to_string(), "tmp".to_string()));
        // The session is still named: turned on, the tab shows it at once.
        s.session_names = true;
        assert_eq!((s.title(), s.plain_title()), ("Install guide".to_string(), "tmp".to_string()));
        // A scratch chat's folder says nothing: its own name or its topic does, as before.
        (s.session_names, s.scratch, s.topic) = (false, true, Some("relational memory".into()));
        assert_eq!(s.title(), "relational memory");
        s.kept = true;
        retitled(&mut s, "memory");
        assert_eq!(s.title(), "memory", "a kept one is listed under the name it's given");
    }

    #[test]
    fn an_empty_title_gives_the_tab_its_folders_name() {
        let mut s = session();
        retitled(&mut s, "named");
        assert_eq!(s.title(), "named");
        retitled(&mut s, "  ");
        assert_eq!((s.name.clone(), s.title()), (None, "tmp".to_string()));
    }

    #[test]
    fn a_turn_streams_into_blocks_and_ends_idle() {
        let mut s = session();
        s.busy = true;
        feed(&mut s, json!({"type":"stream_event","event":{"type":"message_start","message":{}},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}},"parent_tool_use_id":null}));
        // The complete message repeats the streamed text; it must not show twice.
        feed(&mut s, json!({"type":"assistant","message":{"content":[{"type":"text","text":"Hello"}]},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a\nb","is_error":false}]},"parent_tool_use_id":null}));
        feed(&mut s, json!({"type":"result","subtype":"success","is_error":false,"result":"Hello","session_id":"s1","total_cost_usd":0.01,"duration_ms":10}));
        let kinds: Vec<Kind> = s.blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [Kind::Assistant, Kind::Tool, Kind::Result]);
        assert_eq!(s.blocks[0].text, "Hello");
        assert_eq!(s.blocks[2].tool.as_deref(), Some("Bash"));
        assert!(!s.busy);
        assert_eq!(s.session_id, "s1");
    }

    #[test]
    fn a_tool_call_shows_while_it_is_written() {
        let mut s = session();
        s.busy = true;
        let ev = |e: Value| json!({"type":"stream_event","event":e,"parent_tool_use_id":null});
        feed(&mut s, ev(json!({"type":"message_start","message":{}})));
        feed(&mut s, ev(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"mcp__crud__show_diagram","input":{}}})));
        assert_eq!((s.blocks.len(), s.blocks[0].kind, s.blocks[0].input.is_none()), (1, Kind::Tool, true));
        feed(&mut s, ev(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"title\": \"A"}})));
        assert_eq!(s.turn_bytes, 12, "what's written moves the turn on");
        let call = json!({"type":"tool_use","id":"t1","name":"mcp__crud__show_diagram","input":{"title":"A","boxes":["a"]}});
        feed(&mut s, json!({"type":"assistant","message":{"content":[call]},"parent_tool_use_id":null}));
        assert_eq!(s.blocks.len(), 1, "the same block, now whole");
        assert_eq!(s.blocks[0].input.as_ref().map(|i| i["title"].clone()), Some(json!("A")));
        // One never finished (the turn was stopped) goes.
        feed(&mut s, ev(json!({"type":"message_start","message":{}})));
        feed(&mut s, ev(json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t2","name":"Write","input":{}}})));
        assert_eq!(s.blocks.len(), 2);
        feed(&mut s, json!({"type":"result","subtype":"success","is_error":false,"result":"","session_id":"s1","total_cost_usd":0.0,"duration_ms":10}));
        assert_eq!(s.blocks.len(), 1);
        assert_eq!(s.blocks[0].tool_use_id.as_deref(), Some("t1"));
    }

    #[test]
    fn a_tool_runs_until_its_result_comes() {
        // (The working line doesn't redden while Claude waits on a tool.)
        let mut s = session();
        assert!(!s.tool_running());
        s.push(Block::new(Kind::User, "list it twice"));
        let call = |id: &str| json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":null});
        let result = |id: &str| json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"a","is_error":false}]},"parent_tool_use_id":null});
        feed(&mut s, call("t1"));
        assert!(s.tool_running());
        feed(&mut s, call("t2"));
        feed(&mut s, result("t1"));
        assert!(s.tool_running(), "t2 still runs");
        feed(&mut s, result("t2"));
        assert!(!s.tool_running());
        // An earlier turn's call that never got its result (interrupted) doesn't count.
        feed(&mut s, call("t3"));
        s.push(Block::new(Kind::User, "never mind"));
        assert!(!s.tool_running());
    }

    #[test]
    fn background_tasks_are_listed_and_their_end_noted() {
        let mut s = session();
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"f1","tool_use_id":"tu1","description":"sleep","is_backgrounded":false,"task_type":"local_bash"}));
        assert_eq!(s.foreground, Some(("f1".to_string(), "tu1".to_string())));
        feed(&mut s, json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash","description":"Run the tests","start_time":1}]}));
        assert_eq!(s.tasks.len(), 1);
        feed(&mut s, json!({"type":"system","subtype":"task_notification","task_id":"f1","status":"completed","summary":"sleep","duration_ms":10}));
        assert_eq!(s.foreground, None);
        assert!(s.blocks.is_empty(), "a foreground command's result says it");
        feed(&mut s, json!({"type":"system","subtype":"task_notification","task_id":"b1","status":"completed","summary":"Run the tests","duration_ms":12005}));
        feed(&mut s, json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
        assert!(s.tasks.is_empty());
        assert_eq!(s.blocks.last().unwrap().text, "⎿ Background: “Run the tests” finished · 12.0s");
        // Hooks: quiet when they succeed silently; a line when they print or fail.
        let n = s.blocks.len();
        feed(&mut s, json!({"type":"system","subtype":"hook_response","hook_name":"Stop","output":"","exit_code":0,"outcome":"success"}));
        assert_eq!(s.blocks.len(), n);
        feed(&mut s, json!({"type":"system","subtype":"hook_response","hook_name":"PreToolUse:Bash","output":"blocked rm -rf\n","exit_code":2,"outcome":"error"}));
        assert_eq!(s.blocks.last().unwrap().text, "PreToolUse:Bash hook failed (exit 2): blocked rm -rf");
        assert_eq!(human_secs(185.0), "3m 5s");
    }

    /// A process that isn't this one's (its parent gone, it's taken in elsewhere): another
    /// program, as far as a tab can tell.
    fn not_ours() -> u32 {
        let out = std::process::Command::new("sh").args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    }

    fn kill(pid: u32) {
        let _ = std::process::Command::new("kill").arg(pid.to_string()).status();
    }

    fn pumped(s: &mut Session, done: impl Fn(&Session) -> bool) -> bool {
        let end = Instant::now() + std::time::Duration::from_secs(10);
        while Instant::now() < end {
            s.pump();
            if done(s) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// Resumed while another program runs it: followed, never a second engine. What it says
    /// shows as it comes, a message from here doesn't go, and once that program ends the tab
    /// carries on with the conversation.
    #[test]
    fn a_conversation_running_elsewhere_is_followed_then_taken_on() {
        let root = std::env::temp_dir().join(format!("crud-follow-{}", std::process::id()));
        let (claude, cwd) = (root.join("claude"), root.join("proj"));
        for d in [claude.join("sessions"), cwd.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let account = Account { name: "personal".into(), config_dir: Some(claude.clone()), work: false };
        let saved = account.projects_dir(&cwd);
        std::fs::create_dir_all(&saved).unwrap();
        let line = |kind: &str, n: u32, text: &str| match kind {
            "user" => json!({"type": "user", "uuid": format!("u{n}"), "parentUuid": null, "message": {"role": "user", "content": text}}).to_string() + "\n",
            _ => json!({"type": "assistant", "uuid": format!("a{n}"), "parentUuid": format!("u{n}"), "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}).to_string() + "\n",
        };
        let path = saved.join("s1.jsonl");
        std::fs::write(&path, line("user", 1, "first") + &line("assistant", 1, "one")).unwrap();
        let pid = not_ours();
        std::fs::write(claude.join("sessions/9.json"), json!({"pid": pid, "sessionId": "s1", "entrypoint": "cli", "kind": "interactive"}).to_string()).unwrap();
        let mut s = Session::new(account, cwd, "true".into(), Arc::new(|| {}));
        s.start(Some("s1".into()), false);
        assert!(s.watching.is_some() && s.engine.is_none(), "followed, no engine of its own");
        assert_eq!(s.status, format!("running in a terminal (pid {pid})"));
        assert!(pumped(&mut s, |s| s.blocks.iter().any(|b| b.kind == Kind::Assistant && b.text == "one")), "what it said before");
        assert!(s.elsewhere_now(), "a message from here doesn't go");
        // What it says next, as it's written.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, (line("user", 2, "second") + &line("assistant", 2, "two")).as_bytes()).unwrap();
        assert!(pumped(&mut s, |s| s.blocks.iter().any(|b| b.text == "two")), "{:?}", s.blocks.iter().map(|b| &b.text).collect::<Vec<_>>());
        assert_eq!(s.blocks.iter().filter(|b| b.text == "one").count(), 1, "nothing twice");
        // It ends there: this tab takes the conversation on.
        kill(pid);
        assert!(pumped(&mut s, |s| s.watching.is_none()), "it ended");
        assert!(s.blocks.iter().any(|b| b.text.contains("It ended there")));
        assert!(s.engine.is_some() && s.session_id == "s1", "an engine of its own, on it");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A host tab's window: following as its host says, the lines it sends shown as they make
    /// blocks; a message sent just as it was found running elsewhere is said not to have gone.
    #[test]
    fn a_host_tabs_window_follows_what_its_host_sends() {
        let mut s = Session::new(Account { name: "personal".into(), config_dir: None, work: false }, "/tmp".into(), "true".into(), Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::User, "first"));
        s.busy = true;
        s.hosted_watch(Some((7, "in a terminal".into())));
        assert!(s.watching.is_some() && !s.busy && s.status == "running in a terminal (pid 7)");
        assert!(s.blocks.last().is_some_and(|b| b.kind == Kind::Error && b.text.contains("Not sent")));
        let said = json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": {"role": "assistant", "content": [{"type": "text", "text": "two"}]}}).to_string();
        s.hosted_lines(vec![(100, said.into_bytes())]);
        assert_eq!(s.blocks.last().map(|b| b.text.as_str()), Some("two"));
        s.hosted_watch(None);
        assert!(s.watching.is_none() && s.status == "idle");
    }

    #[test]
    fn a_background_agents_end_is_noted_by_its_name() {
        // What Claude Code 2.1.354 sends: its summary is a note to Claude, its time under `usage`.
        let mut s = session();
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"tu1","description":"alpha probe","is_backgrounded":true,"task_type":"local_agent"}));
        let summary = "This agent's report was delivered to you as a message from \"a1\" (its SubagentHandback call). Read it there; it is not repeated here.\n";
        feed(
            &mut s,
            json!({"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"tu1","description":"alpha probe","status":"completed","summary":summary,"usage":{"total_tokens":36689,"tool_uses":5,"duration_ms":49902}}),
        );
        assert_eq!(s.blocks.last().unwrap().text, "⎿ Background: “alpha probe” finished · 49.9s");
        // One that just ends has no description there, and its last words as the summary.
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"a2","tool_use_id":"tu3","description":"beta probe","is_backgrounded":true,"task_type":"local_agent"}));
        feed(&mut s, json!({"type":"system","subtype":"task_notification","task_id":"a2","status":"completed","summary":"Wrote c.txt, as asked.","usage":{"duration_ms":19500}}));
        assert_eq!(s.blocks.last().unwrap().text, "⎿ Background: “beta probe” finished · 19.5s");
        // A command's end says what it always did.
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"tu2","description":"cargo test","is_backgrounded":true,"task_type":"local_bash"}));
        feed(&mut s, json!({"type":"system","subtype":"task_notification","task_id":"b1","status":"failed","summary":"Run the tests (exit 1)","duration_ms":2000}));
        assert_eq!(s.blocks.last().unwrap().text, "⎿ Background: “Run the tests (exit 1)” failed · 2.0s");
    }

    #[test]
    fn a_conversations_agents_stop_with_its_engine_and_go_with_it() {
        use crate::agents::State;
        let start = |s: &mut Session| {
            feed(s, json!({"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"tu1","description":"alpha probe","is_backgrounded":true,"task_type":"local_agent","prompt":"Go."}));
            assert_eq!(s.agents.list.last().map(|a| a.state), Some(State::Running));
        };
        // Its engine started again on the same conversation: they're still to be read.
        let mut s = session();
        s.blocked = Some("no engine in a test".into());
        start(&mut s);
        s.restart();
        assert_eq!(s.agents.list.iter().map(|a| a.state).collect::<Vec<_>>(), [State::Stopped]);
        // Another conversation has its own.
        start(&mut s);
        s.clear();
        assert!(s.agents.list.is_empty());
        start(&mut s);
        s.resume("other".into(), false, Vec::new());
        assert!(s.agents.list.is_empty());
    }

    /// A conversation whose Claude started two background agents: "alpha probe" (a1, by call1) and
    /// "beta probe" (a2, by call2).
    fn with_agents(views: bool) -> Session {
        let mut s = sinking();
        s.agent_views = views;
        for (id, call, what) in [("a1", "call1", "alpha probe"), ("a2", "call2", "beta probe")] {
            let prompt = format!("Do the {what}.");
            let input = json!({"description": what, "prompt": prompt, "run_in_background": true});
            feed(&mut s, json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":call,"name":"Agent","input":input}]}}));
            feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":id,"tool_use_id":call,"description":what,"is_backgrounded":true,"task_type":"local_agent","prompt":prompt}));
            feed(&mut s, json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":call,"content":"Async agent launched successfully."}]}}));
        }
        s
    }

    /// Agent `id` (started by `call`) says or does `c`, as Claude Code 2.1.354 sends it.
    fn agent_does(s: &mut Session, (id, call): (&str, &str), c: Value) {
        feed(s, json!({"type":"assistant","parent_tool_use_id":call,"agent_id":id,"message":{"content":[c]}}));
    }

    fn agent_runs(s: &mut Session, who: (&str, &str), tool_use: &str, tool: &str, input: Value) {
        agent_does(s, who, json!({"type":"tool_use","id":tool_use,"name":tool,"input":input}));
    }

    fn agent_gets(s: &mut Session, (id, call): (&str, &str), tool_use: &str, text: &str) {
        feed(s, json!({"type":"user","parent_tool_use_id":call,"agent_id":id,"message":{"content":[{"type":"tool_result","tool_use_id":tool_use,"content":text}]}}));
    }

    fn shown(b: &[Block]) -> Vec<(Kind, &str)> {
        b.iter().map(|b| (b.kind, b.text.as_str())).collect()
    }

    const ALPHA: (&str, &str) = ("a1", "call1");
    const BETA: (&str, &str) = ("a2", "call2");

    #[test]
    fn an_agents_work_goes_to_its_own_chat() {
        let mut s = with_agents(true);
        let main = s.blocks.len();
        s.status = "idle".into();
        agent_does(&mut s, ALPHA, json!({"type":"thinking","thinking":""}));
        agent_does(&mut s, ALPHA, json!({"type":"thinking","thinking":"One at a time."}));
        agent_does(&mut s, ALPHA, json!({"type":"text","text":"I'll start."}));
        agent_runs(&mut s, ALPHA, "t1", "Bash", json!({"command": "echo a1"}));
        agent_gets(&mut s, ALPHA, "t1", "a1");
        let its = s.chat(Some("a1"));
        assert_eq!(shown(its), [(Kind::User, "Do the alpha probe."), (Kind::Thinking, "One at a time."), (Kind::Assistant, "I'll start."), (Kind::Tool, "Bash"), (Kind::Result, "a1")]);
        // Drawn there as a conversation's own, the result as its command's.
        assert!(its.iter().all(|b| b.parent.is_none() && b.at.is_some()));
        assert_eq!((its[4].tool.as_deref(), &its[4].input), (Some("Bash"), &Some(json!({"command": "echo a1"}))));
        // The main chat has the calls that started them, and is as idle as it was.
        assert_eq!((s.blocks.len(), s.status.as_str()), (main, "idle"));
        assert_eq!(s.blocks.iter().filter(|b| b.kind == Kind::Tool).map(|b| b.text.as_str()).collect::<Vec<_>>(), ["Agent", "Agent"]);
        assert_eq!((s.chat(None).len(), s.chat(Some("nobody")).len()), (main, main));
    }

    #[test]
    fn with_agent_views_off_nothing_moves() {
        let mut s = with_agents(false);
        let main = s.blocks.len();
        agent_does(&mut s, ALPHA, json!({"type":"text","text":"I'll start."}));
        agent_runs(&mut s, ALPHA, "t1", "Bash", json!({"command": "echo a1"}));
        agent_gets(&mut s, ALPHA, "t1", "a1");
        assert_eq!(shown(&s.blocks[main..]), [(Kind::Tool, "Bash"), (Kind::Result, "a1")]);
        assert!(s.blocks[main..].iter().all(|b| b.parent.as_deref() == Some("call1")), "a line of the call's, as before");
    }

    #[test]
    fn an_unknown_agents_work_stays_in_the_main_chat() {
        // (An older Claude Code, or a window whose tab's log no longer has its start.)
        let mut s = with_agents(true);
        let main = s.blocks.len();
        agent_runs(&mut s, ("a9", "call9"), "t1", "Bash", json!({"command": "echo a1"}));
        agent_gets(&mut s, ("a9", "call9"), "t1", "a1");
        assert_eq!(shown(&s.blocks[main..]), [(Kind::Tool, "Bash"), (Kind::Result, "a1")]);
        assert!(s.blocks[main..].iter().all(|b| b.parent.as_deref() == Some("call9")));
    }

    #[test]
    fn two_agents_at_once_keep_to_their_own() {
        let mut s = with_agents(true);
        let main = s.blocks.len();
        agent_runs(&mut s, ALPHA, "t1", "Bash", json!({"command": "echo a1"}));
        agent_runs(&mut s, BETA, "t2", "Bash", json!({"command": "echo b1"}));
        agent_gets(&mut s, BETA, "t2", "b1");
        // One of them starts an agent too: its work isn't either's.
        agent_runs(&mut s, BETA, "call3", "Agent", json!({"description": "gamma probe", "prompt": "Go."}));
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"a3","tool_use_id":"call3","description":"gamma probe","parent_task_id":"a2","task_type":"local_agent","prompt":"Go."}));
        agent_runs(&mut s, ("a3", "call3"), "t3", "Bash", json!({"command": "echo c1"}));
        agent_gets(&mut s, ("a3", "call3"), "t3", "c1");
        agent_gets(&mut s, ALPHA, "t1", "a1");
        let tail = |id: &str| shown(&s.chat(Some(id))[1..]);
        assert_eq!(tail("a1"), [(Kind::Tool, "Bash"), (Kind::Result, "a1")]);
        assert_eq!(tail("a2"), [(Kind::Tool, "Bash"), (Kind::Result, "b1"), (Kind::Tool, "Agent")]);
        assert_eq!(tail("a3"), [(Kind::Tool, "Bash"), (Kind::Result, "c1")]);
        assert_eq!(s.blocks.len(), main);
    }

    #[test]
    fn an_agents_result_finds_its_call_after_the_transcript_is_read_back() {
        let mut s = with_agents(true);
        agent_runs(&mut s, ALPHA, "t1", "Bash", json!({"command": "echo a1"}));
        // (The main chat's blocks replaced: the tools' index is made again.)
        s.splice_front(0, vec![Block::new(Kind::User, "from before")]);
        agent_gets(&mut s, ALPHA, "t1", "a1");
        agent_runs(&mut s, ALPHA, "t1", "Bash", json!({"command": "echo a1"}));
        let its = s.chat(Some("a1"));
        assert_eq!(shown(&its[1..]), [(Kind::Tool, "Bash"), (Kind::Result, "a1")], "a call sent twice is shown once");
        assert_eq!(its[2].tool.as_deref(), Some("Bash"));
    }

    #[test]
    fn what_an_agent_shows_is_in_its_chat() {
        let mut s = with_agents(true);
        let input = json!({"nodes": ["one"]});
        agent_runs(&mut s, ALPHA, "t1", crate::tree::TOOL, input.clone());
        s.panels.insert(crate::panel::key(crate::tree::TOOL, &input), Arc::new(crate::panel::Panel::Tree(crate::tree::Tree::new(&input))));
        agent_gets(&mut s, ALPHA, "t1", "Shown.");
        assert!(s.chat(Some("a1")).last().unwrap().panel.is_some());
        assert!(s.blocks.iter().all(|b| b.panel.is_none()));
        // A host's files for a result: in the chat the result is in.
        agent_gets(&mut s, BETA, "t2", "Shown.");
        assert_eq!(s.result_mut("t2").map(|b| b.text.clone()).as_deref(), Some("Shown."));
        assert!(s.result_mut("t9").is_none());
    }

    #[test]
    fn a_hand_back_is_the_agents_last_word_not_a_message() {
        let report = json!({"type":"user","isReplay":true,"message":{"content":"…"},"origin":{"kind":"peer","from":"a1","handback":true,"name":"alpha probe","body":"All four ran."}});
        let mut s = with_agents(true);
        let main = s.blocks.len();
        agent_runs(&mut s, ALPHA, "t1", "SubagentHandback", json!({"message": "All four ran."}));
        agent_gets(&mut s, ALPHA, "t1", "Delivered.");
        feed(&mut s, report.clone());
        assert_eq!(shown(&s.chat(Some("a1"))[1..]), [(Kind::Assistant, "All four ran.")]);
        assert_eq!((s.blocks.len(), s.notice.is_some(), s.attention), (main, false, false), "Claude reads it, and answers for it");
        // Another session's message is one still, as is the report of an agent that has no chat here.
        for other in [json!({"kind":"peer","from":"s1","name":"docs","body":"hello"}), json!({"kind":"peer","from":"a9","handback":true,"name":"old probe","body":"done"})] {
            let said = format!("⇄ from {}: {}", other["name"].as_str().unwrap(), other["body"].as_str().unwrap());
            feed(&mut s, json!({"type":"user","isReplay":true,"message":{"content":"…"},"origin":other}));
            assert_eq!(s.blocks.last().unwrap().text, said);
        }
        let mut s = with_agents(false);
        feed(&mut s, report);
        assert_eq!(s.blocks.last().unwrap().text, "⇄ from alpha probe: All four ran.", "as before");
    }

    const RELAY: &str = "I'm looking at your agent \"alpha probe\" (a1). Pass this on to it with SendMessage, word for word, and don't do anything else:\n\nalso check the docs";

    /// Claude sends agent `to` a message.
    fn claude_tells(s: &mut Session, id: &str, to: &str, message: &str) {
        feed(s, json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":id,"name":"SendMessage","input":{"to":to,"summary":"…","message":message}}]}}));
    }

    fn turn_ends(s: &mut Session) {
        feed(s, json!({"type":"result","subtype":"success","is_error":false,"result":"Passed on.","session_id":"s"}));
    }

    /// Claude takes in the last message sent: the engine echoes it.
    fn claude_reads(s: &mut Session) {
        let sent = s.sink.iter().flatten().rfind(|v| v["type"] == "user").unwrap();
        let echo = json!({"type":"user","isReplay":true,"uuid":sent["uuid"],"message":sent["message"]});
        feed(s, echo);
    }

    /// What agent `id` hasn't been passed yet.
    fn unpassed<'a>(s: &'a Session, id: &str) -> Vec<&'a str> {
        s.agents.get(id).unwrap().waiting.iter().map(|w| w.text.as_str()).collect()
    }

    #[test]
    fn a_message_to_an_agent_goes_through_claude() {
        let mut s = with_agents(true);
        assert!(s.tell_agent("a1", "also check the docs"));
        let sent = s.sink.as_ref().unwrap().iter().rfind(|v| v["type"] == "user").unwrap();
        assert_eq!(sent["message"]["content"], RELAY);
        assert_eq!(unpassed(&s, "a1"), ["also check the docs"]);
        assert!(s.busy, "a turn of Claude's");
        assert!(!s.tell_agent("a9", "anyone?"));
        // No engine: nothing's sent, and nothing waits.
        s.alive = false;
        assert!(!s.tell_agent("a2", "hello?") && s.agents.get("a2").unwrap().waiting.is_empty());
    }

    #[test]
    fn it_waits_until_claude_passes_it_on() {
        let mut s = with_agents(true);
        feed(&mut s, json!({"type":"system","subtype":"task_updated","task_id":"a1","patch":{"status":"completed","end_time":1_i64}}));
        s.tell_agent("a1", "also check the docs");
        // (The call as it's written, then whole.)
        feed(&mut s, json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_start","content_block":{"type":"tool_use","id":"t1","name":"SendMessage"}}}));
        assert_eq!(s.agents.get("a1").unwrap().waiting.len(), 1);
        claude_tells(&mut s, "t1", "a1", "also check the docs");
        let a = s.agents.get("a1").unwrap();
        assert!(a.waiting.is_empty());
        assert_eq!(shown(&a.blocks[1..]), [(Kind::User, "also check the docs")]);
        // It had ended, and starts again with that: said once.
        feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"t1","description":"alpha probe","task_type":"local_agent","prompt":"also check the docs"}));
        turn_ends(&mut s);
        let a = s.agents.get("a1").unwrap();
        assert_eq!((a.state, a.blocks.len()), (crate::agents::State::Running, 2));
    }

    #[test]
    fn what_claude_tells_an_agent_shows_in_its_chat() {
        let mut s = with_agents(true);
        claude_tells(&mut s, "t1", "a1", "Look in src too.");
        claude_tells(&mut s, "t1", "a1", "Look in src too.");
        claude_tells(&mut s, "t2", "somebody-else", "Hello.");
        // An agent can write to another.
        agent_runs(&mut s, ALPHA, "t3", "SendMessage", json!({"to": "a2", "message": "I have src."}));
        assert_eq!(shown(&s.chat(Some("a1"))[1..]), [(Kind::User, "Look in src too."), (Kind::Tool, "SendMessage")]);
        assert_eq!(shown(&s.chat(Some("a2"))[1..]), [(Kind::User, "I have src.")]);
    }

    #[test]
    fn another_message_to_an_agent_leaves_what_waits() {
        let mut s = with_agents(true);
        s.busy = true;
        s.tell_agent("a1", "also check the docs");
        let waits = |s: &Session| unpassed(s, "a1").len();
        // Claude's own, before it has read that; then another agent's.
        claude_tells(&mut s, "t1", "a1", "Look in src too.");
        assert_eq!(waits(&s), 1);
        claude_reads(&mut s);
        agent_runs(&mut s, BETA, "t2", "SendMessage", json!({"to": "a1", "message": "I have src."}));
        assert_eq!(waits(&s), 1);
        // Claude has read it, and puts it its own way.
        claude_tells(&mut s, "t3", "a1", "Please check the docs as well.");
        assert_eq!(waits(&s), 0);
    }

    #[test]
    fn a_message_claude_doesnt_pass_on_says_so() {
        let mut s = with_agents(true);
        s.tell_agent("a1", "also check the docs");
        claude_reads(&mut s);
        // Typed while Claude works: it's still on its way when that turn ends.
        s.tell_agent("a1", "and the tests");
        turn_ends(&mut s);
        assert_eq!(unpassed(&s, "a1"), ["and the tests"]);
        assert_eq!(shown(&s.chat(Some("a1"))[1..]), [(Kind::Sys, "⎿ Claude didn't pass this on: “also check the docs”. The main chat has why.")]);
        // Read, and its turn stopped.
        claude_reads(&mut s);
        s.interrupt();
        assert!(unpassed(&s, "a1").is_empty());
        assert!(s.chat(Some("a1")).last().unwrap().text.contains("and the tests"));
        // The engine it was sent to is gone, read or not.
        s.tell_agent("a1", "and the README");
        s.reset_turns();
        assert!(unpassed(&s, "a1").is_empty() && s.put_back.is_empty());
        assert!(s.chat(Some("a1")).last().unwrap().text.contains("and the README"));
    }

    #[test]
    fn a_turn_of_the_engines_own_isnt_the_messages() {
        // An agent ended (its engine started again, say): Claude Code runs a turn to tell Claude, and
        // the message typed meanwhile is read in the next one.
        let mut s = with_agents(true);
        s.tell_agent("a1", "are you there?");
        turn_ends(&mut s);
        assert_eq!((unpassed(&s, "a1"), s.chat(Some("a1")).len()), (vec!["are you there?"], 1));
        claude_reads(&mut s);
        claude_tells(&mut s, "t1", "a1", "are you there?");
        turn_ends(&mut s);
        assert_eq!(shown(&s.chat(Some("a1"))[1..]), [(Kind::User, "are you there?")]);
    }

    #[test]
    fn a_message_an_agent_never_got_says_so() {
        // (As Claude Code 2.1.354 answers: no error, though it wasn't sent. Then a call refused.)
        let gone = json!({"success": false, "message": "Agent \"a1\" could not be resumed: No transcript found for agent ID: a1.\nMore."}).to_string();
        for (said, is_error, why) in [(gone.as_str(), false, "Agent \"a1\" could not be resumed: No transcript found for agent ID: a1."), ("Denied by user", true, "Denied by user")] {
            let mut s = with_agents(true);
            claude_tells(&mut s, "t1", "a1", "also check the docs");
            feed(
                &mut s,
                json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":said}],"is_error":is_error}]}}),
            );
            let note = format!("⎿ It didn't get this: {why}");
            assert_eq!(shown(&s.chat(Some("a1"))[1..]), [(Kind::User, "also check the docs"), (Kind::Error, note.as_str())]);
        }
        // One that got there has nothing to add; nor does one to somebody else.
        let mut s = with_agents(true);
        let sent = json!({"success": true, "message": "Message queued for delivery to a1 at its next tool round."}).to_string();
        for (id, to, said) in [("t1", "a1", &sent), ("t2", "somebody-else", &gone)] {
            claude_tells(&mut s, id, to, "also check the docs");
            feed(&mut s, json!({"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":id,"content":said}]}}));
        }
        assert_eq!((s.chat(Some("a1")).len(), s.chat(Some("a2")).len()), (2, 1));
    }

    #[test]
    fn a_message_taken_back_is_as_it_was_typed() {
        let mut s = with_agents(true);
        s.busy = true;
        s.tell_agent("a1", "also check the docs");
        assert_eq!(s.waiting.last().map(|w| w.text.as_str()), Some(RELAY));
        // A restart: what the old engine hadn't read comes back to the box, and waits no more.
        s.blocked = Some("no engine in a test".into());
        s.reset_turns();
        assert_eq!(s.put_back.len(), 1);
        let text = s.put_back.remove(0).0;
        assert_eq!(s.untell(text), (Some("a1".into()), "also check the docs".into()));
        let a = s.agents.get("a1").unwrap();
        assert!(a.waiting.is_empty() && a.blocks.len() == 1);
        assert_eq!(s.untell("anything else".into()), (None, "anything else".into()));
        // Another conversation, whose agents aren't these: still what was typed.
        for leave in [Session::clear as fn(&mut Session), |s| s.resume("s2".into(), false, Vec::new())] {
            let mut s = with_agents(true);
            s.busy = true;
            s.submit("and hurry", Vec::new());
            s.tell_agent("a1", "also check the docs");
            s.blocked = Some("no engine in a test".into());
            leave(&mut s);
            s.reset_turns();
            assert_eq!(s.put_back.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["and hurry", "also check the docs"]);
        }
    }

    #[test]
    fn what_agents_worked_on_is_the_conversations_work() {
        for views in [false, true] {
            let mut s = with_agents(views);
            agent_runs(&mut s, ALPHA, "t1", "Edit", json!({"file_path": "/srv/other/one.rs", "old_string": "a", "new_string": "b"}));
            agent_runs(&mut s, BETA, "t2", "Read", json!({"file_path": "/srv/other/two.rs"}));
            // For lookup to find the other projects it works in, and for Claude after a compaction.
            assert!(["/srv/other/one.rs", "/srv/other/two.rs"].iter().all(|p| s.places().iter().any(|x| x == p)), "agent_views {views}");
            assert_eq!(s.worked().files, ["/srv/other/two.rs", "/srv/other/one.rs"], "agent_views {views}");
        }
    }

    #[test]
    fn work_without_agents_stays_in_the_order_it_was_done() {
        let mut s = sinking();
        // (A call read back from a transcript may have no time.)
        for (id, path, at) in [("t1", "/srv/one.rs", Some(5)), ("t2", "/srv/two.rs", None)] {
            feed(
                &mut s,
                json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":id,"name":"Edit","input":{"file_path":path,"old_string":"a","new_string":"b"}}]}}),
            );
            s.blocks.last_mut().unwrap().at = at;
        }
        assert_eq!(s.worked().files, ["/srv/two.rs", "/srv/one.rs"]);
    }

    /// Claude (or its agent `who`) asks to write a file.
    fn asks(s: &mut Session, request: &str, who: Option<&str>) {
        feed(s, json!({"type":"control_request","request_id":request,"request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"c.txt"},"agent_id":who}}));
    }

    /// The question that's up.
    fn asked(s: &Session) -> &str {
        s.perm.as_ref().map_or("", |p| &p.request_id)
    }

    #[test]
    fn questions_asked_at_once_are_all_asked() {
        let mut s = with_agents(true);
        turn_ends(&mut s);
        for (request, who) in [("p1", "a1"), ("p2", "a2"), ("p3", "a1"), ("p4", "a2")] {
            asks(&mut s, request, Some(who));
        }
        assert_eq!(asked(&s), "p1");
        s.perm_sel = 1;
        s.answer(0);
        assert_eq!((asked(&s), s.perm_sel, s.status.as_str()), ("p2", 0, "permission?"));
        // One answered in the Claude app while it waits its turn; and the one that's up.
        feed(&mut s, json!({"type":"control_cancel_request","request_id":"p3"}));
        assert_eq!(asked(&s), "p2");
        feed(&mut s, json!({"type":"control_cancel_request","request_id":"p2"}));
        assert_eq!((asked(&s), s.status.as_str()), ("p4", "permission?"));
        s.answer(0);
        assert_eq!((asked(&s), s.status.as_str()), ("", "idle"));
        let answers = s.sink.iter().flatten().filter(|v| v["type"] == "control_response").map(|v| v["response"]["request_id"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(answers, ["p1", "p4"]);
    }

    #[test]
    fn denying_an_agent_leaves_an_idle_tab_idle() {
        let mut s = with_agents(true);
        turn_ends(&mut s);
        for (request, busy, status) in [("p1", false, "idle"), ("p2", true, "denied")] {
            asks(&mut s, request, Some("a1"));
            s.busy = busy;
            s.answer(1);
            assert_eq!(s.status, status);
        }
    }

    #[test]
    fn a_question_says_whose_it_is() {
        let mut s = with_agents(true);
        for (who, title) in [(Some("a1"), "alpha probe: Allow Write?"), (None, "Allow Write?"), (Some("a9"), "Allow Write?")] {
            asks(&mut s, "p1", who);
            assert_eq!(s.notice.take(), Some((title.into(), "c.txt".into())));
            s.answer(0);
        }
    }

    #[test]
    fn a_window_opened_late_asks_what_isnt_answered() {
        // (It reads the tab's log: what the engine said, and what windows sent it.)
        let mut s = with_agents(true);
        for (request, who) in [("p1", "a1"), ("p2", "a2"), ("p3", "a1")] {
            asks(&mut s, request, Some(who));
        }
        let answer = |id: &str| protocol::allow(id, &json!({}), &[]);
        s.took_sent(&answer("p2"));
        assert_eq!(asked(&s), "p1");
        s.took_sent(&answer("p1"));
        assert_eq!(asked(&s), "p3");
        // Another window stopped the agent that asks.
        s.took_sent(&protocol::control("r1", json!({"subtype": "stop_task", "task_id": "a1"})));
        assert_eq!(asked(&s), "");
    }

    #[test]
    fn a_background_agents_question_outlasts_claudes_turn() {
        for end in [turn_ends as fn(&mut Session), Session::interrupt] {
            let mut s = with_agents(true);
            s.busy = true;
            // Claude's own, up; an agent's of the turn's (Claude waits for it); a background one's, and
            // that of an agent it waits for.
            feed(&mut s, json!({"type":"system","subtype":"task_started","task_id":"a3","tool_use_id":"call3","description":"look","is_backgrounded":false,"task_type":"local_agent"}));
            feed(
                &mut s,
                json!({"type":"system","subtype":"task_started","task_id":"a4","tool_use_id":"call4","description":"inner","is_backgrounded":false,"parent_task_id":"a1","task_type":"local_agent"}),
            );
            for (request, who) in [("p0", None), ("p1", Some("a3")), ("p2", Some("a1")), ("p3", Some("a4"))] {
                asks(&mut s, request, who);
            }
            end(&mut s);
            assert_eq!((asked(&s), s.status.as_str()), ("p2", "permission?"));
            // It's up already as the next turn ends.
            s.perm_sel = 1;
            end(&mut s);
            assert_eq!((asked(&s), s.perm_sel, s.status.as_str()), ("p2", 1, "permission?"));
            s.answer(0);
            assert_eq!(asked(&s), "p3");
        }
        // A new engine wasn't asked any of it.
        let mut s = with_agents(true);
        asks(&mut s, "p1", Some("a1"));
        asks(&mut s, "p2", Some("a2"));
        s.reset_turns();
        s.next_ask();
        assert_eq!(asked(&s), "");
    }

    #[test]
    fn stopping_an_agent_takes_its_questions_away() {
        let mut s = with_agents(true);
        turn_ends(&mut s);
        for (request, who) in [("p1", "a1"), ("p2", "a2"), ("p3", "a1")] {
            asks(&mut s, request, Some(who));
        }
        s.stop_task("a1");
        assert_eq!(asked(&s), "p2");
        // The engine cancels them itself: that's no answer from elsewhere.
        let n = s.blocks.len();
        feed(&mut s, json!({"type":"control_cancel_request","request_id":"p1"}));
        feed(&mut s, json!({"type":"control_cancel_request","request_id":"p3"}));
        assert_eq!((asked(&s), s.blocks.len()), ("p2", n));
        s.answer(0);
        assert_eq!(asked(&s), "");
    }

    #[test]
    fn answering_an_agent_leaves_an_idle_tab_idle() {
        let mut s = with_agents(true);
        for (busy, after) in [(false, "idle"), (true, "responding")] {
            s.busy = busy;
            asks(&mut s, "p1", Some("a1"));
            assert_eq!(s.status, "permission?");
            s.answer(0);
            assert_eq!(s.status, after);
        }
    }

    #[test]
    fn an_agents_hooks_leave_an_idle_tab_idle() {
        let mut s = session();
        feed(&mut s, json!({"type":"system","subtype":"hook_started","hook_name":"SessionStart:startup"}));
        assert_eq!(s.status, "hook: SessionStart:startup", "as it starts");
        feed(&mut s, json!({"type":"control_response","response":{"subtype":"success","request_id":"i","response":{"commands":[],"claude_code_version":"x"}}}));
        assert_eq!(s.status, "idle");
        // No turn runs: the hook is a background agent's.
        feed(&mut s, json!({"type":"system","subtype":"hook_started","hook_name":"PostToolUse:Bash"}));
        assert_eq!(s.status, "idle");
        s.busy = true;
        feed(&mut s, json!({"type":"system","subtype":"hook_started","hook_name":"PostToolUse:Bash"}));
        assert_eq!(s.status, "hook: PostToolUse:Bash");
    }

    #[test]
    fn project_memorys_card_comes_at_the_first_prompt_and_after_a_compaction() {
        let dir = std::env::temp_dir().join(format!("crud-map-hook-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "//! The app.\nfn main() {}\nfn helper() {}\n").unwrap();
        let mut s = sinking();
        (s.cwd, s.account.config_dir) = (dir.clone(), Some(dir.join("account")));
        let hook = |id: &str, input: Value| json!({"type":"control_request","request_id":id,"request":{"subtype":"hook_callback","callback_id":MAP_HOOK,"input":input}});
        let answer = |s: &mut Session| -> Value {
            let t0 = std::time::Instant::now();
            while !s.hook_jobs.is_empty() {
                assert!(t0.elapsed() < std::time::Duration::from_secs(10), "the card comes");
                s.finish_jobs();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let sent = std::mem::take(s.sink.as_mut().unwrap());
            sent.into_iter().rfind(|m| m["type"] == "control_response").unwrap()["response"].clone()
        };
        let prompt = json!({"hook_event_name":"UserPromptSubmit","prompt":"hi"});
        feed(&mut s, hook("h1", prompt.clone()));
        let a = answer(&mut s);
        assert_eq!(a["request_id"], "h1");
        let card = a["response"]["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
        assert!(card.contains("Most active files:\nsrc/main.rs (3 lines): The app."), "{card}");
        // Not again while the context still has it.
        feed(&mut s, hook("h2", prompt.clone()));
        assert_eq!(answer(&mut s)["response"], json!({}));
        // After a compaction: again, with where what was worked on is now.
        for (tool, input) in [("Read", json!({"file_path": dir.join("src/main.rs")})), ("Grep", json!({"pattern": "fn helper"}))] {
            let mut b = Block::new(Kind::Tool, tool);
            (b.tool, b.input) = (Some(tool.into()), Some(input));
            s.push(b);
        }
        feed(&mut s, hook("h3", json!({"hook_event_name":"SessionStart","source":"compact"})));
        let card = answer(&mut s)["response"]["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
        assert!(card.contains("Before the compaction you worked in (where things are now):\nsrc/main.rs: helper 3-3\n"), "{card}");
        feed(&mut s, json!({"type":"system","subtype":"compact_boundary"}));
        assert_eq!(s.compacted_at, s.blocks.len());
        // Switched off: nothing added.
        s.set_tools_off(&["lookup".into()]);
        feed(&mut s, hook("h4", json!({"hook_event_name":"SessionStart","source":"clear"})));
        assert_eq!(answer(&mut s)["response"], json!({}));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_handoffs_answer_waits_for_its_background_agents() {
        let mut s = session();
        s.alive = true;
        s.submit_tagged("look into it", Vec::new(), 7);
        let tasks = |t: Value| json!({"type":"system","subtype":"background_tasks_changed","tasks":t});
        let result = |r: &str| json!({"type":"result","subtype":"success","is_error":false,"result":r,"session_id":"s1"});
        // A background command doesn't hold it; a sub-agent does.
        feed(&mut s, tasks(json!([{"task_id":"a1","task_type":"local_agent","description":"Survey","start_time":1}, {"task_id":"b1","task_type":"local_bash","description":"serve","start_time":1}])));
        feed(&mut s, result("Still waiting on the survey agent."));
        assert!(s.tagged_done.is_empty(), "not while its agent works");
        feed(&mut s, tasks(json!([{"task_id":"b1","task_type":"local_bash","description":"serve","start_time":1}])));
        feed(&mut s, result("The report."));
        assert_eq!(s.tagged_done, vec![(7, "The report.".to_string(), false)]);
        // A scratch tab is named for its topic, until it's kept under a name.
        (s.scratch, s.topic) = (true, Some("relational memory".into()));
        assert_eq!(s.own_title(), "relational memory");
        s.scratch_name = Some("memory".into());
        assert_eq!(s.own_title(), "memory");
    }

    #[test]
    fn notices_say_what_claude_wants_in_a_line() {
        let mut s = session();
        feed(
            &mut s,
            json!({"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which database?\nMore detail.","options":[]}]}}}),
        );
        assert_eq!(s.notice.take(), Some(("Claude is asking".to_string(), "Which database?".to_string())));
        assert_eq!(first_line("\n\n## Done: tests pass\nmore"), "Done: tests pass");
        assert_eq!(first_line(&"x".repeat(200)).chars().count(), 140);
    }

    #[test]
    fn permission_options_are_yes_suggestions_no() {
        let mut s = session();
        feed(
            &mut s,
            json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"curl x"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}),
        );
        assert_eq!(s.perm_options(), ["Yes", "Yes, and accept all edits this session", "No, and tell Claude what to do differently"]);
        assert!(s.attention);
        assert_eq!(s.notice, Some(("Allow Bash?".to_string(), "$ curl x".to_string())));
        s.answer(1);
        assert!(s.perm.is_none());
        assert_eq!(s.permission_mode, "acceptEdits");
    }

    #[test]
    fn an_interrupted_turns_late_result_does_not_end_the_next_turn() {
        let mut s = session();
        s.alive = true;
        s.submit("count to 200", Vec::new());
        s.interrupt();
        assert!(!s.busy, "input unlocks at once");
        s.submit("second", Vec::new());
        // Captured order from 2.1.345: the aborted turn's result arrives after "second" was sent.
        feed(&mut s, json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","session_id":"s1"}));
        assert!(s.busy, "the second turn is still running");
        feed(&mut s, json!({"type":"result","subtype":"success","is_error":false,"result":"second","session_id":"s1"}));
        assert!(!s.busy);
        assert!(!s.blocks.iter().any(|b| b.kind == Kind::Error));
    }

    /// When the message can't go to the engine at once, it waits for the turn's end.
    #[test]
    fn messages_that_cannot_go_at_once_wait_for_the_turn() {
        let mut s = session();
        s.alive = true;
        s.submit("first", Vec::new());
        s.submit("next", Vec::new());
        assert!(s.blocks[1].queued);
        feed(&mut s, json!({"type":"result","subtype":"success","is_error":false,"session_id":"s1"}));
        assert!(!s.blocks[1].queued);
        assert!(s.busy, "the queued message starts the next turn");
    }
}
