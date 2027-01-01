//! One tab's UI: crud-cli's render(), overlays, keys, mouse and client commands, ported over the
//! session (session.rs), the editor (editor.rs) and the block renderer
//! (markup.rs). Same zones, colours and keys as the C version; the window around it is main.rs's.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use crate::agents::{Agent, State};
use crate::ask;
use crate::config::tilde;
use crate::editor::{Edit, Editor};
use crate::engine::Waker;
use crate::grid::{BOLD, Grid, Panel, char_width, str_width};
use crate::history::{self, StoredSession};
use crate::keys::{Key, Mods};
use crate::markup::{self, Line};
use crate::protocol::Image;
use crate::scroll::{Bar, BarId};
use crate::session::{Block, Kind, Session, mode_label};

// The C palette (crud-cli.c "semantic UI palette").
pub(crate) const COL_BRAND: u32 = 0x7d9bff;
pub(crate) const COL_OV_TITLE: u32 = 0x9ab8ff;
pub(crate) const COL_OV_BORDER: u32 = 0x6f86b8;
pub(crate) const COL_OV_SELBG: u32 = 0x2f5fb0;
pub(crate) const COL_OV_ITEM: u32 = 0xc9d2e6;
pub(crate) const COL_OV_BG: u32 = 0x1d2231;
pub(crate) const COL_SEP: u32 = 0x39435a;
pub(crate) const COL_DIM: u32 = 0x8a93a6;
pub(crate) const COL_OK: u32 = 0x87d787;
pub(crate) const COL_WARN: u32 = 0xe6c25a;
pub(crate) const COL_HINT: u32 = 0x6a6a72;
/// A link under the mouse (markup's link colour).
pub(crate) const COL_LINK: u32 = 0x87afff;
pub(crate) const COL_ERR: u32 = 0xf38ba8;
pub(crate) const SEL_BG: u32 = 0x33455f;
/// The work account's mark (chrome.rs uses the same).
pub(crate) const COL_WORK: u32 = crate::chrome::WORK_COLOUR;
/// The work colour, dimmed (borders).
pub(crate) const COL_WORK_DIM: u32 = 0x8f6a3e;
/// Remote Control, connected.
const COL_REMOTE: u32 = 0x5fd7af;
/// A conversation this big (tokens) is worth keeping in the prompt cache: below it, the footer
/// doesn't count down (Claude Code's own instructions and tools are most of that).
const CACHE_WORTH: u64 = 30_000;

/// The commands Crud-Code runs itself, for the / palette (the engine's own are added from its
/// init reply).
pub(crate) const CLIENT_COMMANDS: &[(&str, &str)] = &[
    ("clear", "Start a new session, keeping project memory"),
    ("resume", "Resume or fork an earlier conversation"),
    ("rename", "Rename the current conversation"),
    ("rewind", "Go back to before an earlier prompt (the conversation, the code, or both), or branch from there in a new tab"),
    ("retry", "Try Claude's last reply again, from the same prompt"),
    ("worktree", "A new tab working in a git worktree of this repository (list · remove <name>)"),
    ("branch", "Fork the conversation into a new session"),
    ("copy", "Copy Claude's last response to the clipboard"),
    ("terminal", "Copy the command that continues this conversation in a terminal"),
    ("export", "Export the conversation to Markdown"),
    ("model", "Switch the model for this session"),
    ("effort", "Adjust how much reasoning to spend"),
    ("plan", "Switch into plan mode"),
    ("vim", "Toggle vim editing mode"),
    ("btw", "Ask a quick side question; the answer doesn't join the conversation"),
    ("keep", "Keep this scratch chat (it's deleted when the tab closes otherwise)"),
    ("files", "Look through a folder here (this tab's, or one named): no Claude, nothing of the plan"),
    ("open", "Look at a file here (its name is enough; name:line for a line): no Claude, nothing of the plan"),
    ("check", "Run this folder's checks (a build, tests, a script) and see what failed: /check <command> sets it"),
    ("ps", "Processes running (or those named), live: no Claude, nothing of the plan"),
    ("system", "This computer: overview, disk [folder], journal [since], services [units]: no Claude, nothing of the plan"),
    ("net", "The network: overview, ports, connections, or a domain's records: no Claude, nothing of the plan"),
    ("pkg", "Packages: overview, the ones named, or search <words>: no Claude, nothing of the plan"),
    ("man", "A man page here (printf, 3 printf, systemd.unit), to scroll: no Claude, nothing of the plan"),
    ("map", "Project memory's map of this project (or a folder's) and what Claude is given, or names looked up as Claude would: no Claude, nothing of the plan"),
    ("add-dir", "Let Claude work in another folder too, for this tab"),
    ("remote-control", "Use this tab from the Claude app or claude.ai, and let Claude reach your other devices (on/off)"),
    ("crud-control", "Run this tab on this computer's host, for your other computers to open (off: back here)"),
    ("tasks", "Background tasks: see their output or stop them"),
    ("context", "Show current context usage"),
    ("usage", "Show plan usage and limits"),
    ("cost", "This session's duration, context and turns (a plan's use: /usage)"),
    ("status", "Show account and session status"),
    ("login", "How to log this account in"),
    ("logout", "Log this tab's account out of Claude Code (asks first)"),
    ("mcp", "MCP servers: reconnect, sign in, turn on/off; /mcp add|remove … runs claude mcp"),
    ("agents", "Show available agents"),
    ("memory", "The memory files Claude reads here and what each costs; Enter opens one to edit"),
    ("hooks", "Edit this account's hooks (settings.json, checked by Claude Code as you type)"),
    ("permissions", "Edit this account's permission rules (settings.json, checked as you type)"),
    ("statusline", "Have Claude set up a status line under the input box (say what to show)"),
    ("theme", "Change the look (Settings › Appearance)"),
    ("keybindings", "Show Crud-Code's keys"),
    ("release-notes", "What's new in the Claude Code version this tab runs"),
    ("diff", "See the changes not committed yet, file by file; or a folder's: /diff <folder> (no Claude)"),
    ("git", "Look through this repository's history, or a folder's: /git <folder> (no Claude)"),
    ("send", "Send a message to another tab, any account; its reply comes back here (@work, @personal, @2…)"),
    ("crud", "Run a saved macro: /crud <name> [args] (Settings › Macros); /crud alone lists them"),
    ("config", "Open settings (accounts, models, permissions, handoffs…)"),
    ("help", "Show keys and commands"),
    ("quit", "End this session"),
];

/// Interactive screens of the official CLI that a headless engine can't host.
const NOT_HOSTED: &[&str] = &["/install-github-app", "/terminal-setup", "/remote-env", "/feedback", "/doctor", "/privacy-settings"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChoiceKind {
    Model,
    Effort,
    Rewind,
    /// Rewind's second step: the conversation, the code, or both; or a branch in a new tab.
    RewindHow,
    /// /retry: undo the files the reply changed too, or not.
    RetryHow,
    /// /tasks: Enter shows a command's output or goes to an agent's chat, Del stops it.
    Tasks,
    /// /memory: the memory files Claude reads; Enter opens one.
    Memory,
    /// /logout: log this account out, or not.
    Logout,
    /// /mcp: Enter reconnects (or signs in), Space turns a server on or off.
    Mcp,
}

enum Overlay {
    Quit { sel: usize },
    Resume { list: Vec<StoredSession>, sel: usize },
    Choice { kind: ChoiceKind, title: String, items: Vec<(String, String)>, sel: usize },
}

struct Menu {
    /// '/' commands or '@' files.
    kind: char,
    items: Vec<(String, String)>,
    sel: usize,
    /// Byte index where the completed token starts.
    tok_start: usize,
}

#[derive(Default)]
struct Selection {
    on: bool,
    drag: bool,
    /// (view line, display column), anchor and cursor.
    a: (usize, i32),
    c: (usize, i32),
}

impl Selection {
    fn ordered(&self) -> ((usize, i32), (usize, i32)) {
        if self.a <= self.c { (self.a, self.c) } else { (self.c, self.a) }
    }
}

type CacheKey = (usize, bool, bool, i32, markup::Show, bool, usize, u64);

/// What a click on a row of a tool call does.
enum Toggle {
    /// These blocks' "… +N lines" shown, or put away again.
    Rest(Vec<usize>, bool),
    /// Command `id` (its blocks) folded, or opened: as ever, or with all it said (`whole`).
    Fold { id: String, blocks: Vec<usize>, fold: bool, whole: bool },
}

/// A match in a block: its line, first column and end column.
type Hit = (usize, i32, i32);

/// Ctrl+F: find in the conversation (what's shown: Ctrl+O shows more).
#[derive(Default)]
struct Find {
    query: String,
    /// Every match, top to bottom: (view row, first column, end column).
    hits: Vec<(usize, i32, i32)>,
    /// Each match's block and line in it (the view moves as blocks above are laid out).
    at: Vec<(usize, usize)>,
    /// Each block's matches as last looked for, (line, first column, end column), with the
    /// layout they were found in: looked for again only when that changes.
    by_block: Vec<Option<(CacheKey, Vec<Hit>)>>,
    cur: Option<usize>,
    /// The query `hits` were found for.
    found_for: Option<String>,
    /// Bring the current match into view on the next draw.
    jump: bool,
    /// Matches to move by (− earlier, + later) once they're found: keys can come before a frame.
    step: i64,
}

const FIND_BG: u32 = 0x4a4024;
const FIND_CUR_BG: u32 = 0xe6c25a;
const FIND_CUR_FG: u32 = crate::theme::ON_FILL;

/// A character as find compares it (one for one, so columns line up).
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Line `k`'s matches of `q` (folded): (k, first column, end column).
fn line_hits(text: &str, q: &[char], k: usize, out: &mut Vec<Hit>) {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < q.len() {
        return;
    }
    let mut col = Vec::with_capacity(chars.len() + 1);
    let mut x = 0;
    for c in &chars {
        col.push(x);
        x += char_width(*c);
    }
    col.push(x);
    let mut i = 0;
    while i + q.len() <= chars.len() {
        if chars[i..i + q.len()].iter().zip(q).all(|(a, b)| fold(*a) == *b) {
            out.push((k, col[i], col[i + q.len()]));
            i += q.len();
        } else {
            i += 1;
        }
    }
}

struct Cached {
    key: CacheKey,
    lines: Vec<Line>,
    /// Claude's words still coming in, laid out a piece at a time: how far that's settled (none:
    /// laid out whole).
    grown: Option<markup::Grown>,
    /// What the view needs of the block, kept here: going to every block for it each frame is
    /// most of a long conversation's frame. Its kind, whether it's a subagent's, and its tool
    /// call's id hashed (none: 0).
    kind: Kind,
    nested: bool,
    tool: u64,
}

impl Cached {
    fn new(b: &Block, key: CacheKey, lines: Vec<Line>, grown: Option<markup::Grown>) -> Cached {
        let tool = b.tool_use_id.as_deref().map_or(0, |id| id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ c as u64).wrapping_mul(0x100_0000_01b3)) | 1);
        Cached { key, lines, grown, kind: b.kind, nested: b.parent.is_some(), tool }
    }
}

/// A transcript line to keep at a body row through the next layout.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    block: usize,
    line: usize,
    row: i32,
    /// The block's line count and the width when the anchor was taken: after a resize the same
    /// text is at a proportional line.
    lines: usize,
    width: i32,
}

#[derive(Clone, Copy, PartialEq)]
enum ViewRef {
    Line(usize, usize),
    /// A message waiting to be read (`Session::waiting`), its line.
    Waiting(usize, usize),
    Sep,
}

/// Last frame's geometry, for the mouse.
#[derive(Default)]
struct Geo {
    hdr: i32,
    body: i32,
    first: usize,
    in_top: i32,
    in_bot: i32,
    /// First input row shown (the input scrolls when it's taller than its box).
    in_v0: i32,
    lm: i32,
    cw: i32,
    /// Screen row → overlay item.
    click: Vec<Option<usize>>,
    /// How much higher than its rows the conversation is drawn (0 to 1 of a row, while it's
    /// between two): `body` and `first` count its sheet's rows then, one more than are shown.
    shift: f32,
    /// How far up it can go, in rows.
    most: usize,
    /// The scrollbar, in cells.
    bar: Option<Bar>,
    /// Code blocks' copy buttons: (row, first column, end column, the code).
    copy_btns: Vec<(i32, i32, i32, std::sync::Arc<str>)>,
    /// Shell blocks' terminal buttons, the same way.
    run_btns: Vec<(i32, i32, i32, std::sync::Arc<str>)>,
    /// Blocks' pictures on screen, for the window to draw over their rows.
    bands: Vec<crate::pics::Band>,
    /// The rows under the prompt, to switch chats: each one's chat.
    chats: Vec<(i32, Chat)>,
}

/// What a pane asks of the window.
#[derive(Default)]
pub struct Fx {
    /// /crud-control: this tab onto this computer's host (true), or back (false).
    pub crud_control: Option<bool>,
    pub copy: Option<String>,
    /// A shell block's code, for the tab's terminal (put at its prompt, not run).
    pub to_terminal: Option<String>,
    /// A finished selection, for the primary selection (middle-click paste elsewhere).
    pub primary: Option<String>,
    /// Ctrl+V: paste an image if the clipboard has one, else text.
    pub paste: bool,
    /// Ctrl+Shift+V: paste text.
    pub paste_text: bool,
    /// Close this tab (the quit confirmation, Ctrl+D on an empty prompt).
    pub close: bool,
    /// F1's sheet of every key (/keybindings).
    pub keys: bool,
    /// Open the settings page (/config, /settings).
    pub settings: bool,
    /// A handoff prompt was answered: (handoff id, option, and switch to the work tab).
    pub handoff: Option<(u64, usize, bool)>,
    /// Ctrl+B while Claude waits on a handoff: it stops waiting (the answer comes as a message).
    pub handoff_bg: bool,
    /// `/crud …`: a macro to run (its name and arguments, as typed), or `stop`.
    pub crud: Option<String>,
    /// `/send [@only] <message>`: hand it to another tab (an empty message: just say where).
    pub send: Option<(Option<String>, String)>,
    /// A link clicked in the conversation: open it with the desktop's handler.
    pub open_link: Option<String>,
    /// The git page (/git), for this folder (None: the tab's); its changes not committed first
    /// (/diff).
    pub git: Option<(Option<std::path::PathBuf>, bool)>,
    /// A file to look at (a path clicked in the conversation, /open), at this line: text in
    /// Crud-Code's viewer, a picture whole, anything else in its usual app.
    pub view: Option<(std::path::PathBuf, Option<u32>)>,
    /// `/add-dir <path>` (checked against the sandbox's rules by main, which knows them).
    pub add_dir: Option<String>,
    /// Open this file in the file editor (Enter on /memory's list).
    pub edit: Option<std::path::PathBuf>,
    /// …at this setting's line (/hooks, /permissions).
    pub edit_at: Option<&'static str>,
    /// Open the settings page on this section (/theme: "appearance").
    pub settings_at: Option<&'static str>,
    /// A new tab branched from before this prompt: (its message id, its text).
    pub branch: Option<(String, String)>,
    /// /worktree <name>: a new tab in that worktree of this repository ("": a fresh name).
    pub worktree: Option<String>,
    /// /worktree remove <name> [--force].
    pub worktree_remove: Option<(String, bool)>,
    /// Another computer's tab's /hooks or /permissions: its account's settings.json there, in
    /// the editor at that key.
    pub edit_there: Option<&'static str>,
}

/// Mouse events in cell coordinates.
pub enum Mouse {
    Press {
        clicks: u8,
    },
    /// Moved with no button held.
    Hover,
    Drag,
    Release,
    Wheel(i32),
}

/// Work done off the UI thread.
enum Job {
    /// The stored sessions, for the picker (`pick`: resume this one right away).
    /// `fork`: continue a copy of the picked session (its own engine keeps the original).
    Listed { list: Vec<StoredSession>, pick: Option<String>, cont: bool, fork: bool },
    /// Earlier prompts typed here, for ↑ and Ctrl+R.
    Prompts(Vec<String>),
    /// A stored transcript, read for the view while the engine resumes it.
    /// A transcript read back (`more`: only its end; the whole of it follows).
    Loaded { blocks: Vec<Block>, what: String, fork: bool, more: bool, ask: u64 },
    /// The prompt, back from the user's editor (Ctrl+G); None: it stopped waiting.
    Edited(Result<Option<String>, String>),
    /// `claude auth logout` finished: did it work, and what it said.
    LoggedOut(bool, String),
    /// `claude mcp …` finished: the subcommand, did it change the servers, did it work, and what
    /// it said.
    Mcp(String, bool, bool, String),
    /// This tab's worktree, as it stands (for the header).
    Worktree(String),
    /// /worktree's list of this repository's worktrees.
    Worktrees(String),
    /// Something to say in the tab (an answer from the computer a host's tab runs on).
    Said(Kind, String),
    /// /rename done where the tab runs.
    Renamed(String),
    /// @ completions from the computer the tab runs on: for the token at `at` (if it's still
    /// what's typed there).
    Mentions { at: usize, tok: String, items: Vec<(String, String)> },
}

/// Which way a handoff prompt is asking about.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum AskKind {
    /// A task leaving this (personal) tab for work.
    Out,
    /// Work's answer coming back into this tab.
    Back,
    /// The tab's sandbox asking for a link or windows (door.rs).
    Door,
}

/// A handoff waiting on the user in this tab (set and answered by main.rs, or its host's).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HandoffAsk {
    pub id: u64,
    pub kind: AskKind,
    pub question: String,
    /// The task, or work's answer: shown in full above the options.
    pub body: String,
    pub options: Vec<String>,
    pub sel: usize,
    /// Each option's account kind, for its colour: work, personal, or neither ("don't send it").
    pub tints: Vec<Option<bool>>,
}

/// A question's colours (AskUserQuestion), as PromptView's.
const ASK_COLOURS: (u32, u32, u32, u32, u32, u32) = (0x171d2b, 0x4a5d8c, 0x9fb4ff, 0x6d86c4, crate::theme::ON_FILL, 0xd4dcef);
/// A permission prompt's colours, as PromptView's.
const PERM_COLOURS: (u32, u32, u32, u32, u32, u32) = (0x23221a, 0x6b5a26, 0xf2d765, 0xa3883e, crate::theme::ON_FILL, 0xe7dcb0);

/// A handoff prompt's colours for an account kind (work, personal, neither), as PromptView's.
fn tint_colours(t: Option<bool>) -> (u32, u32, u32, u32, u32, u32) {
    match t {
        Some(true) => (0x231c15, COL_WORK_DIM, COL_WORK, 0xb7834a, crate::theme::ON_FILL, 0xeedcc4),
        Some(false) => (0x171d2b, 0x4a5d8c, COL_BRAND, 0x6d86c4, crate::theme::ON_FILL, 0xd4dcef),
        None => (0x1c1e23, 0x555a64, 0xc9cdd5, 0x7b818d, crate::theme::ON_FILL, 0xd6d9df),
    }
}

/// "Send" mode (`/send` with no message): the next message goes to another tab.
#[derive(Clone, Debug, Default)]
pub struct SendMode {
    /// `/send @only`: an account's name or kind, or a tab's number.
    pub only: Option<String>,
    /// Where it goes ("work · CMMC (tab 2)"); empty until main says.
    pub dest: String,
    /// It goes to a work account (the input takes work's colour).
    pub work: bool,
}

/// The prompt over the input: a handoff, Claude's questions, or the engine's permission request.
#[derive(Default)]
struct PromptView {
    key: String,
    question: String,
    options: Vec<String>,
    sel: usize,
    /// (panel fill, border, question, selected pill, selected text, other options)
    colours: (u32, u32, u32, u32, u32, u32),
    /// Lets its preview take most of the screen (a plan, a returned answer).
    tall: bool,
    /// Dim text after each option (what it means).
    notes: Vec<String>,
    /// Pages along the question row (several questions), answered or not, and the one shown.
    tabs: Vec<(String, bool)>,
    tab: usize,
    /// The option being typed into (a caret after it).
    typing: Option<usize>,
    /// The option under the mouse (lit in its own colour; Enter still answers `sel`).
    hover: Option<usize>,
    /// Each option's colours, when they differ (a handoff's targets on different accounts).
    tints: Vec<Option<bool>>,
}

static NEXT_TAB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The mouse pointer's shape over a cell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pointer {
    Arrow,
    Text,
    Hand,
    /// ↔: an edge to drag (the sidebar's).
    ResizeH,
}

struct BashDone {
    cmd: String,
    out: String,
    ok: bool,
}

/// What the view of one chat is made of: where it is, what's open in it, and its layout. The chat
/// shown has these in the pane's own fields; the others' are kept until they're shown again.
#[derive(Default)]
struct ChatView {
    scroll: usize,
    expand: bool,
    expanded: std::collections::HashSet<usize>,
    folds: std::collections::HashMap<String, bool>,
    anchor: Option<Anchor>,
    hold: u8,
    starts: Vec<usize>,
    stale: bool,
    laid_w: i32,
    cache: Vec<Option<Cached>>,
    view: Vec<ViewRef>,
}

/// A chat of a tab: an agent's (its id), or the main one.
type Chat = Option<String>;

/// A key that comes this soon after it answered a question is the same press, held or doubled (a
/// held key starts to repeat after 600 ms or so): it doesn't answer the next in line too.
const SAME_PRESS: Duration = Duration::from_millis(700);

pub struct Pane {
    /// Stable for the tab's life (handoffs refer to tabs by it).
    pub id: u64,
    /// The keyboard is elsewhere (the sidebar): the prompt's caret shows it.
    pub keys_elsewhere: bool,
    pub s: Session,
    /// A handoff waiting on the user here.
    pub handoff: Option<HandoffAsk>,
    /// The one shown is its host's (a host tab's handoff): answered there.
    pub host_ask: bool,
    /// Its host's question now (shown once nothing else is asked here).
    pub host_q: Option<HandoffAsk>,
    /// The host's question answered here, while the answer's on its way (not shown again).
    pub host_sent: Option<u64>,
    /// Claude's questions (a pending AskUserQuestion), answered in the prompt panel.
    ask: Option<ask::Ask>,
    /// /rewind's target: the prompt's message id and its text.
    rewind_to: Option<(String, String)>,
    /// A worktree tab's header line (how it stands), asked for once, and again after each turn.
    wt_line: Option<String>,
    wt_asked: bool,
    wt_was_busy: bool,
    /// A branch asked for in a choice, for the window to open.
    branch_req: Option<(String, String)>,
    /// "Send" mode (`/send` alone): the next message goes to another tab.
    pub sending: Option<SendMode>,
    /// Files dropped on another computer's tab, on their way there: where each went (or why not).
    sharing: Option<std::sync::mpsc::Receiver<Result<Vec<crate::share::Put>, String>>>,
    /// What `/send @…` can name, for its menu: (`@name`, what it is). Main keeps it current.
    pub peers: Vec<(String, String)>,
    /// The macros `/crud` runs, for its menu and list: (name, its steps in short). Main keeps it
    /// current.
    pub macros: Vec<(String, String)>,
    pub ed: Editor,
    /// The agent whose chat is shown (its id); None: the main one.
    showing: Chat,
    /// The other chats looked at, as they were left.
    views: std::collections::HashMap<Chat, ChatView>,
    /// The keyboard is on the rows under the prompt: the chat it's at.
    rows_sel: Option<Chat>,
    /// The rows as last drawn: each chat, and its seconds.
    chats_were: Vec<(Chat, i64)>,
    scroll: usize,
    expand: bool,
    /// The settings of the same names: an arrow for a command's dot, and commands folded.
    pub command_arrows: bool,
    pub fold_commands: bool,
    /// Commands folded or opened one at a time, by their call's id: not as the setting has them.
    folds: std::collections::HashMap<String, bool>,
    /// Blocks expanded one at a time (a click on their "… +N lines").
    expanded: std::collections::HashSet<usize>,
    /// Keep this line where it is on the next draw (expanding or resizing moves everything).
    anchor: Option<Anchor>,
    /// Layouts the anchor holds through (a panel clicked grows or shrinks once it's drawn).
    hold: u8,
    /// Each block's first line in `view` (usize::MAX: not shown).
    starts: Vec<usize>,
    /// Some blocks still have a layout for another width (or none): later frames catch up.
    stale: bool,
    /// The width of the last layout.
    laid_w: i32,
    cache: Vec<Option<Cached>>,
    view: Vec<ViewRef>,
    /// The waiting messages, laid out (drawn after the conversation, dim).
    waiting_lines: Vec<Vec<Line>>,
    menu: Option<Menu>,
    overlay: Option<Overlay>,
    sel: Selection,
    images: Vec<Image>,
    pub(crate) bash_ctx: String,
    bash_jobs: Vec<Receiver<BashDone>>,
    jobs: Vec<Receiver<Job>>,
    toast: Option<(String, Instant)>,
    /// Drawn again each moment until then (a panel's button saying "Copied" a while).
    pub redraw_until: Option<Instant>,
    /// The prompt cache's time left as last drawn (drawn again when the minute changes).
    cache_was: Option<(String, u32)>,
    /// The header's times until the plan's windows reset, as last drawn.
    resets_was: [String; 2],
    /// A slow job's progress ("reading sessions…"), shown on the spinner row.
    status_line: Option<String>,
    /// The working line, while it shows.
    working: Option<Working>,
    /// Claude's words as they stream in, to fade in the newest.
    arrivals: Option<Arrivals>,
    /// The working line moved in the last frame drawn (the window draws more often for it).
    pub shimmering: bool,
    /// The status word at the footer's end, and when it became that (a ripple goes through it).
    status_seen: Option<(String, Instant)>,
    /// The account's own status line (settings.json `statusLine`), under the input box.
    sl: crate::statusline::StatusLine,
    /// `--name`: the session's name, given once it has an id.
    pub pending_name: Option<String>,
    /// A start's first message (words after the folder), sent once the engine has answered.
    pub first_prompt: Option<String>,
    /// Snapshot test hook (CRUD_SELECT=<n>): select the conversation's last n rows when drawn.
    pub select_tail: Option<usize>,
    /// The grid's size when last drawn: COLUMNS and LINES for the status line command (None
    /// until the first draw: nothing runs before it's known).
    sl_size: Option<(i32, i32)>,
    /// A turn was running at the last pump: when it ends, the settings are read again (Claude
    /// may have changed them, e.g. /statusline).
    sl_busy: bool,
    /// The prompt is open in the user's editor (Ctrl+G): set it to stop waiting.
    editing: Option<Arc<std::sync::atomic::AtomicBool>>,
    find: Option<Find>,
    /// The link under the mouse: (view row, first column, end column), underlined.
    hover_link: Option<(usize, i32, i32)>,
    /// The code block button under the mouse: its row and first column.
    hover_copy: Option<(i32, i32)>,
    /// A selection being dragged past the conversation's top (-1) or bottom (1) edge: it keeps
    /// scrolling while held there (the column, and when it last moved).
    drag_edge: (i32, i32, Instant),
    /// The handoff prompt's option under the mouse.
    prompt_hover: Option<usize>,
    /// Opening a copy of a session that's running elsewhere (from the Sessions page).
    copying: bool,
    /// A long transcript's end is shown, its first this many blocks; the whole is being read.
    front: Option<usize>,
    /// Counts transcripts asked for: what an earlier one still says is too late.
    load_gen: u64,
    last_esc: Option<Instant>,
    /// Ctrl+S's stash: a prompt put aside (and its pictures).
    stash: Option<(String, Vec<Image>)>,
    /// Ctrl+X pressed: the next key finishes the chord (S sends now, E your editor, K stops
    /// background agents), within a few seconds.
    chord: Option<Instant>,
    /// Ctrl+X Ctrl+K pressed once: again soon stops the background agents.
    kill_at: Option<Instant>,
    /// When a key answered a question and the next in line went up (SAME_PRESS).
    next_up: Option<Instant>,
    /// What a pending permission would do (the diff, the file, the command), keyed by request
    /// and width.
    perm_preview: Option<(String, i32, Vec<Line>)>,
    geo: Geo,
    /// Between two rows, how far past the lower one (0 to 1): only while it's moving.
    frac: f32,
    /// The conversation while it's between two rows (see `draw`).
    sheet: Option<Grid>,
    /// How its scrollbar is drawn (the window says: under the pointer, held).
    pub bar_lit: crate::scroll::Lit,
    wake: Waker,
}

/// "12s", "4m 05s": a time that ticks.
fn clock(secs: u64) -> String {
    if secs >= 60 { format!("{}m {:02}s", secs / 60, secs % 60) } else { format!("{secs}s") }
}

pub(crate) fn fmt_k(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1000.0 {
        format!("{:.1}k", n / 1000.0)
    } else {
        format!("{n:.0}")
    }
}

fn now_epoch() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "4d" / "4h" / "35m" until a reset, "" when past.
fn fmt_reset(at: i64) -> String {
    let rem = at - now_epoch();
    if at == 0 || rem <= 0 {
        String::new()
    } else if rem >= 86_400 {
        format!("{}d", rem / 86_400)
    } else if rem > 3600 {
        format!("{}h", (rem + 3599) / 3600)
    } else {
        format!("{}m", (rem + 59) / 60)
    }
}

pub(crate) fn ucol(pct: f64) -> u32 {
    if pct > 85.0 {
        COL_ERR
    } else if pct > 60.0 {
        COL_WARN
    } else {
        COL_OK
    }
}

/// The working line's words (Crud-Code's own: Claude Code doesn't send its words to a front-end).
#[rustfmt::skip]
const WORDS: [&str; 72] = [
    "Baking", "Churning", "Cooking", "Brewing", "Crafting", "Conjuring", "Pondering", "Noodling", "Whirring", "Computing", "Tinkering", "Simmering",
    "Percolating", "Marinating", "Mulling", "Musing", "Sifting", "Untangling", "Weaving", "Whittling", "Sketching", "Scheming", "Plotting", "Puzzling",
    "Juggling", "Kneading", "Fermenting", "Distilling", "Steeping", "Stewing", "Whisking", "Folding", "Glazing", "Polishing", "Chiselling", "Forging",
    "Tempering", "Soldering", "Rewiring", "Calibrating", "Tuning", "Humming", "Ruminating", "Cogitating", "Daydreaming", "Doodling", "Riffing", "Jamming",
    "Composing", "Orchestrating", "Rummaging", "Foraging", "Excavating", "Spelunking", "Charting", "Triangulating", "Wrangling", "Shepherding", "Assembling",
    "Scaffolding", "Unravelling", "Deciphering", "Divining", "Brainstorming", "Hatching", "Incubating", "Sprouting", "Pruning", "Grafting", "Bubbling",
    "Fizzing", "Smouldering",
];

/// How long a word stays on the working line in a long turn before the next takes its place.
const WORD_SECS: f64 = 18.0;

/// The working line's word `n`: ours, with the account's own added or instead of them (Claude
/// Code's `spinnerVerbs` setting: {"mode": "append" or "replace", "verbs": [...]}).
fn spin_word(n: usize, own: Option<&Value>) -> &str {
    const W: [&str; WORDS.len()] = WORDS;
    let mine: Vec<&str> = own.and_then(|v| v.get("verbs")).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|w| !w.is_empty()).collect()).unwrap_or_default();
    if own.and_then(|v| v.get("mode")).and_then(Value::as_str) == Some("replace") && !mine.is_empty() {
        return mine[n % mine.len()];
    }
    let i = n % (W.len() + mine.len());
    if i < W.len() { W[i] } else { mine[i - W.len()] }
}

/// The working line's colours, two for each word in turn: the words', and the light's passing
/// through them (and along the line above). Pinks, purples, blues, greens, a sand; no red: that's
/// for quiet. Nine: sharing no factor with the turns' step (11), each turn starts somewhere new.
#[rustfmt::skip]
const TONES: [(u32, u32); 9] = {
    use crate::desk::hue::*;
    [
        (PINK, VIOLET),
        (VIOLET, 0x7cc0ec),   // sky, a little lighter
        (BLUE, 0x78d4b0),     // mint, a little greener
        (TEAL, 0x9ea4f4),     // periwinkle
        (GREEN, 0xdcbc72),    // sand, a little lighter
        (SAND, PINK),
        (SKY, 0xcfa4ee),      // lilac
        (ORCHID, TEAL),
        (MINT, BLUE),
    ]
};
/// How long a new word's colour and lights take to come in; the colour in steps (the theme
/// remembers every colour it maps: a blend mustn't make new ones each frame).
const CHANGE_SECS: f64 = 1.5;
const HUE_STEPS: f32 = 10.0;
/// Where the working line drifts when Claude has been quiet a while.
const STALL_RED: u32 = 0xe0574f;

/// The working line from one frame to the next.
struct Working {
    /// Its animations' clock: when the turn started (else when the line appeared).
    since: Instant,
    /// The turn it's for (another one starts the count again).
    turn: Option<Instant>,
    /// What the turn had when it last moved on, and when: quiet too long, the line reddens.
    progress: (usize, usize, u64),
    moved: Instant,
    /// The token count as shown, running up to the real one rather than jumping; and when.
    toks: f64,
    drawn: Instant,
}

/// The working line's state (`working`) brought up to `now`: a new turn starts it again; progress,
/// or a wait on a tool (or on nothing of Claude's), isn't Claude being quiet.
fn working_now<'a>(working: &'a mut Option<Working>, s: &Session, now: Instant) -> &'a mut Working {
    let (turn, progress) = (s.turn_started, (s.turn_bytes, s.blocks.len(), s.think_est.to_bits()));
    let wk = working.get_or_insert(Working { since: turn.unwrap_or(now), turn, progress, moved: now, toks: 0.0, drawn: now });
    if wk.turn != turn {
        *wk = Working { since: turn.unwrap_or(wk.since), turn, progress, moved: now, toks: 0.0, drawn: now };
    }
    if wk.progress != progress || !s.busy || s.tool_running() {
        (wk.progress, wk.moved) = (progress, now);
    }
    wk
}

impl Working {
    /// Nothing for 3 s: drifting to red over the next 5 (0 to 1).
    fn stall(&self, now: Instant) -> f32 {
        ((now.saturating_duration_since(self.moved).as_secs_f32() - 3.0) / 5.0).clamp(0.0, 1.0)
    }
}

/// Turn `turn`'s word `t` seconds in: its number, whether it's the turn's first, and how long it's
/// been up. Where a turn starts depends on the turn; a long one moves on to the next every
/// WORD_SECS (11 steps: they spread over the list, as no factor of its length).
fn turn_word(turn: usize, t: f64, calm: bool) -> (usize, bool, f64) {
    let step = if calm { 0 } else { (t / WORD_SECS) as usize };
    (turn * 11 + step, step == 0, t - step as f64 * WORD_SECS)
}

/// The light through the working line's words: half its width, in columns.
const SWEEP_HALF: f32 = 3.5;

/// The footer's status word: how long the ripple through it takes when it changes, and how often
/// (seconds) a glint goes through it while Claude works.
const STATUS_RIPPLE: Duration = Duration::from_millis(550);
const STATUS_GLINT: f64 = 3.2;

/// Where the light's middle is in words `n` columns wide, `t` seconds into the turn (columns from
/// the first): it sweeps left to right from off one end to off the other, rests, goes again.
fn sweep(n: usize, t: f64) -> f32 {
    sweep_at(n as f32, SWEEP_HALF, 15.0, 0.9, t)
}

/// The same for any light: `half` wide each side, `speed` columns a second, `rest` seconds between.
fn sweep_at(n: f32, half: f32, speed: f64, rest: f64, t: f64) -> f32 {
    let pass = (n as f64 + 2.0 * half as f64) / speed;
    ((t % (pass + rest)) * speed - half as f64) as f32
}

/// The light on the working line's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Letters {
    /// A band of light sweeping through.
    Sweep,
    /// The same, the letters rising as it passes.
    Lift,
    /// Swells rolling through, the letters riding them a little.
    Waves,
    /// All of it glowing up and down, slowly.
    Breathe,
}

/// The working line's spinners, drawn as shapes (with less movement asked for, a still ✻).
const SPIN_LOOKS: [crate::grid::Spin; 7] = {
    use crate::grid::Spin::*;
    [Infinity, Pulse, Petals, Orbit, Morph, Atom, Prism]
};
const LETTERS: [Letters; 4] = [Letters::Sweep, Letters::Lift, Letters::Waves, Letters::Breathe];

/// The light along the line above the working line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LineLight {
    /// A beam left to right.
    Beam,
    /// Right to left.
    Back,
    /// There and back again.
    Bounce,
    /// Two from the middle, out to the ends.
    Split,
    /// Two from the ends, meeting in the middle.
    Meet,
    /// Soft spots coming and going along it.
    Twinkle,
    /// All of it glowing up and down, slowly.
    Glow,
}

const LINE_LIGHTS: [LineLight; 7] = [LineLight::Beam, LineLight::Back, LineLight::Bounce, LineLight::Split, LineLight::Meet, LineLight::Twinkle, LineLight::Glow];

/// The working line's look for word `n`, changing with its word: the spinners in turn, the
/// letters' light and the line's on counts of their own (seven, four and seven; the line's a step
/// further on each time round the spinners, so every combination comes).
fn look(n: usize) -> (crate::grid::Spin, Letters, LineLight) {
    let lines = LINE_LIGHTS.len();
    (SPIN_LOOKS[n % SPIN_LOOKS.len()], LETTERS[n % LETTERS.len()], LINE_LIGHTS[(n % lines + n / SPIN_LOOKS.len() % lines) % lines])
}

/// The light on a line `w` columns long, `t` seconds in.
fn line_light(kind: LineLight, w: f32, t: f64) -> crate::grid::Light {
    use crate::grid::Light;
    let half = (w * 0.14).max(8.0);
    let speed = w as f64 / 2.4;
    let band = |at: f32| Light::Band { at, half };
    // From the middle (or the ends) a beam's way along half the line: 0 … half the line and its
    // width, then a rest.
    let reach = || sweep_at(w / 2.0, half, speed / 2.0, 1.6, t) + half;
    match kind {
        LineLight::Beam => band(sweep_at(w, half, speed, 1.6, t)),
        LineLight::Back => band(w - sweep_at(w, half, speed, 1.6, t)),
        LineLight::Bounce => {
            let run = (w + 2.0 * half) as f64;
            let d = (t * speed) % (2.0 * run);
            band((if d > run { 2.0 * run - d } else { d }) as f32 - half)
        }
        LineLight::Split => {
            // Coming up in the middle as they part, not there all at once.
            let d = reach();
            let s = (d / half).clamp(0.0, 1.0);
            Light::Bands { bands: [(w / 2.0 - d, s), (w / 2.0 + d, s), (0.0, 0.0)], half }
        }
        LineLight::Meet => {
            // Fading into each other as they meet, rather than going on through and vanishing.
            let d = reach();
            let s = ((w / 2.0 + half - d) / half).clamp(0.0, 1.0);
            Light::Bands { bands: [(d - half, s), (w + half - d, s), (0.0, 0.0)], half }
        }
        LineLight::Twinkle => {
            // Three spots, each fading in and out at a place of its own, then somewhere else.
            const PERIOD: f64 = 2.2;
            let spot = |k: usize| {
                let p = t / PERIOD + k as f64 * 0.37;
                let mut h = (p.floor() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (k as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                h ^= h >> 31;
                let at = (h % 10_000) as f32 / 10_000.0 * w;
                (at, ((p.fract() * std::f64::consts::PI).sin().powi(2)) as f32)
            };
            Light::Bands { bands: [spot(0), spot(1), spot(2)], half: (w * 0.05).max(4.0) }
        }
        LineLight::Glow => Light::Even((0.15 + 0.4 * (0.5 - 0.5 * (t * std::f64::consts::TAU / 3.2).cos())) as f32),
    }
}

/// Where the light is on words `n` columns wide from column `x0`, and how far lit letters rise
/// (cell heights), `t` seconds in.
fn letters_light(l: Letters, x0: f32, n: usize, t: f64) -> (crate::grid::Light, f32) {
    use crate::grid::Light;
    match l {
        Letters::Sweep => (Light::Band { at: x0 + sweep(n, t), half: SWEEP_HALF }, 0.0),
        Letters::Lift => (Light::Band { at: x0 + sweep(n, t), half: SWEEP_HALF }, 0.11),
        Letters::Waves => (Light::Waves { at: x0 + (t * 7.0 % 1e6) as f32, every: 8.0 }, 0.07),
        Letters::Breathe => (Light::Even((0.5 - 0.5 * (t * std::f64::consts::TAU / 2.6).cos()) as f32), 0.0),
    }
}

/// Columns the working line's figures take at most (" 59m 59s · ↓ 999.9k tokens").
const STATS_ROOM: usize = 26;

/// How long words take to fade in as they stream.
const FADE_IN: Duration = Duration::from_millis(240);

/// Words streaming into a block: how many characters (not counting blanks) it had, when; for the
/// newest to fade in.
struct Arrivals {
    block: usize,
    bytes: usize,
    chars: usize,
    seen: Vec<(usize, Instant)>,
}

impl Arrivals {
    /// How faded the `k`-th last character (not counting blanks) is: 0 solid … 1 just came.
    fn fade(&self, k: usize, now: Instant) -> f32 {
        let Some(c) = self.chars.checked_sub(1 + k) else { return 0.0 };
        let Some(&(_, at)) = self.seen.iter().find(|(n, _)| *n > c) else { return 0.0 };
        (1.0 - now.saturating_duration_since(at).as_secs_f32() / FADE_IN.as_secs_f32()).clamp(0.0, 1.0)
    }
}

/// Characters in `s`, not counting blanks (as many as the cells they draw, near enough).
fn solid(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// The working line's colours: dim (its words outside the light), the pink (the glyph, the
/// light's edges), near white (the light's middle); drifting to red with `stall` (0 to 1) in a few
/// steps, so only a few colours are ever made (the theme remembers each one it maps).
/// Word `n`'s two colours, `since` seconds after it came: easing in from the word before's (but
/// not at a turn's first word: nothing came before).
fn word_tones(n: usize, first: bool, since: f64) -> (u32, u32) {
    let to = TONES[n % TONES.len()];
    if first {
        return to;
    }
    let from = TONES[(n + TONES.len() - 1) % TONES.len()];
    let k = (since / CHANGE_SECS).clamp(0.0, 1.0) as f32;
    let k = k * k * (3.0 - 2.0 * k);
    let k = (k * HUE_STEPS).round() / HUE_STEPS;
    (crate::desk::mix(from.0, to.0, k), crate::desk::mix(from.1, to.1, k))
}

/// The working line's colours: the words unlit, the glyph (and the words half lit), the words in
/// the light (in its own colour); all drifting to red as Claude is quiet a while.
fn ramp((hue, light): (u32, u32), stall: f32) -> [u32; 3] {
    let stall = (stall.clamp(0.0, 1.0) * 6.0).round() / 6.0;
    let (hue, light) = (crate::desk::mix(hue, STALL_RED, stall), crate::desk::mix(light, STALL_RED, stall));
    [crate::desk::mix(hue, COL_HINT, 0.55), hue, crate::desk::mix(light, 0xffffff, 0.35)]
}

/// Palette word-wrap (C pal_wrap): the bytes of `s` that fit in `width` columns, breaking at the
/// last space; returns (shown, consumed).
pub(crate) fn pal_wrap(s: &str, width: i32) -> (usize, usize) {
    if str_width(s) <= width {
        return (s.len(), s.len());
    }
    let (mut w, mut cut, mut brk) = (0, 0, None);
    for (i, ch) in s.char_indices() {
        let cw = char_width(ch).max(0);
        if w + cw > width {
            break;
        }
        if ch == ' ' {
            brk = Some(i);
        }
        w += cw;
        cut = i + ch.len_utf8();
    }
    match brk {
        Some(b) if b > 0 => (b, b + 1),
        _ => (cut.max(1).min(s.len()), cut.max(1).min(s.len())),
    }
}

/// Where each char of the input sits: (byte index, row, column) for each char, then the end.
/// Rows break between words: a word that doesn't fit on what's left of a row starts the next one
/// (one longer than a whole row is split where it reaches the edge).
fn input_cells(text: &str, lm: i32, cw: i32) -> Vec<(usize, i32, i32)> {
    let mut out = Vec::with_capacity(text.len() + 1);
    let (mut row, mut col) = (0, 0);
    let base = |row: i32| if row == 0 { lm + 2 } else { lm };
    let mut prev = '\n';
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            out.push((i, row, base(row) + col));
            row += 1;
            col = 0;
            prev = ch;
            continue;
        }
        let w = char_width(ch).max(1);
        // A space just past a full row hangs there (not drawn), so the next row starts with a word.
        if ch == ' ' && base(row) + col == cw {
            out.push((i, row, base(row) + col));
            col += w;
            prev = ch;
            continue;
        }
        let word = if ch != ' ' && prev == ' ' && col > 0 { str_width(text[i..].split([' ', '\n']).next().unwrap_or("")) } else { 0 };
        if (word > 0 && base(row) + col + word > cw && lm + word <= cw) || (base(row) + col + w > cw && col > 0) {
            row += 1;
            col = 0;
        }
        out.push((i, row, base(row) + col));
        col += w;
        prev = ch;
    }
    if base(row) + col >= cw {
        row += 1;
        col = 0;
    }
    out.push((text.len(), row, base(row) + col));
    out
}

pub fn base64_of(data: &[u8]) -> String {
    base64(data)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    if s < 3600 {
        format!("{}m ago", s / 60)
    } else if s < 86_400 {
        format!("{}h ago", s / 3600)
    } else {
        format!("{}d ago", s / 86_400)
    }
}

/// What a permission request is for, in one line.
fn perm_what(name: &str, input: &Value) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    let one = |s: &str| s.lines().next().unwrap_or("").to_string();
    match name {
        "Bash" => format!("$ {}", one(get("command"))),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => get("file_path").to_string(),
        "Grep" | "Glob" => get("pattern").to_string(),
        "WebFetch" => get("url").to_string(),
        "WebSearch" => get("query").to_string(),
        "Task" | "Agent" => get("description").to_string(),
        _ => one(&input.to_string()),
    }
}

/// A toast's words.
const TOAST: u32 = 0xaebdf5;

pub(crate) fn hline(g: &mut Grid, row: i32, fg: u32) {
    let w = g.dim().1;
    g.set_bg_default();
    g.set_fg(fg);
    for x in 0..w {
        g.put_str_yx(row, x, "─");
    }
}

pub(crate) fn fill(g: &mut Grid, row: i32, x0: i32, x1: i32, bg: u32) {
    g.set_bg(bg);
    for x in x0..x1 {
        g.put_char_yx(row, x, ' ');
    }
}

/// `at` (unix seconds) as a message time: in `fmt` (strftime), in `tz`; on one line, short. Empty
/// when the format can't be used.
fn stamp(at: i64, fmt: &str, tz: &jiff::tz::TimeZone) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(at) else { return String::new() };
    let t = jiff::fmt::strtime::format(fmt, &ts.to_zoned(tz.clone())).unwrap_or_default();
    t.lines().next().unwrap_or("").chars().take(24).collect()
}

/// Blank cells with no background of their own (a panel shows through).
pub(crate) fn clear(g: &mut Grid, row: i32, x0: i32, x1: i32) {
    g.set_bg_default();
    for x in x0..x1 {
        g.put_char_yx(row, x, ' ');
    }
}

/// A raised panel over rows [y0, y1): its edges sit where a box-drawing frame's lines would.
pub(crate) fn frame(y0: i32, x0: i32, y1: i32, x1: i32, fill: u32, border: u32) -> Panel {
    Panel { y0: y0 as f32 - 0.2, x0: x0 as f32 + 0.5, y1: y1 as f32 + 0.1, x1: x1 as f32 - 0.5, fill, border: Some(border), shadow: true, radius: 0.6 }
}

/// A flat bordered box whose edges run through the middle of rows `top` and `bot` (where
/// box-drawing lines would be), and along the outer edges of columns x0 and x1 - 1, so it lines
/// up with the conversation's left and right edges.
pub(crate) fn outline(top: i32, x0: i32, bot: i32, x1: i32, fill: u32, border: u32) -> Panel {
    Panel { y0: top as f32 + 0.5, x0: x0 as f32, y1: bot as f32 + 0.5, x1: x1 as f32, fill, border: Some(border), shadow: false, radius: 0.55 }
}

/// A selection pill over rows [y0, y1).
pub(crate) fn pill(y0: i32, x0: i32, y1: i32, x1: i32, fill: u32) -> Panel {
    Panel { y0: y0 as f32 + 0.06, x0: x0 as f32, y1: y1 as f32 - 0.06, x1: x1 as f32, fill, border: None, shadow: false, radius: 0.32 }
}

/// A slim rounded meter on row `y` from column x0, `w` cells long.
pub(crate) fn meter(g: &mut Grid, y: i32, x0: i32, w: i32, frac: f64, col: u32) {
    let (t, b) = (y as f32 + 0.3, y as f32 + 0.7);
    g.panel(Panel { y0: t, x0: x0 as f32, y1: b, x1: (x0 + w) as f32, fill: 0x2b3138, border: None, shadow: false, radius: 0.2 });
    let f = frac.clamp(0.0, 1.0) as f32;
    if f > 0.0 {
        let x1 = x0 as f32 + (w as f32 * f).max(0.4);
        g.panel(Panel { y0: t, x0: x0 as f32, y1: b, x1, fill: col, border: None, shadow: false, radius: 0.2 });
    }
}

/// A bottom-anchored overlay: a raised panel with a title and a hint (C overlay_frame, drawn as
/// a real shape instead of box characters).
pub(crate) fn overlay_frame(g: &mut Grid, my: i32, mx: i32, mbot: i32, mw: i32, title: &str, hint: &str) {
    for r in my..=mbot {
        clear(g, r, mx, mx + mw);
    }
    g.panel(frame(my, mx, mbot + 1, mx + mw, COL_OV_BG, 0x3a4a6e));
    if !title.is_empty() {
        g.set_fg(COL_OV_TITLE);
        g.set_styles(BOLD);
        g.put_str_yx(my, mx + 2, title.trim());
        g.set_styles(0);
    }
    if !hint.is_empty() {
        g.set_fg(COL_DIM);
        let hint = hint.trim();
        g.put_str_yx(mbot, mx + mw - 2 - str_width(hint), hint);
    }
}

pub(crate) fn overlay_rowbg(g: &mut Grid, row: i32, mx: i32, mw: i32, sel: bool) {
    if sel {
        g.panel(pill(row, mx + 1, row + 1, mx + mw - 1, COL_OV_SELBG));
    }
    g.set_bg_default();
}

impl Pane {
    pub fn new(s: Session, wake: Waker) -> Pane {
        let place = s.place();
        let mut p = Pane::bare(s, wake);
        p.spawn_job(move || Job::Prompts(place.prompts()));
        p
    }

    pub(crate) fn bare(s: Session, wake: Waker) -> Pane {
        Pane {
            keys_elsewhere: false,
            id: NEXT_TAB.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            handoff: None,
            host_ask: false,
            host_q: None,
            host_sent: None,
            ask: None,
            rewind_to: None,
            wt_line: None,
            wt_asked: false,
            wt_was_busy: false,
            branch_req: None,
            sending: None,
            sharing: None,
            peers: Vec::new(),
            macros: Vec::new(),
            s,
            ed: Editor::new(),
            showing: None,
            views: Default::default(),
            rows_sel: None,
            chats_were: Vec::new(),
            scroll: 0,
            expand: false,
            command_arrows: false,
            fold_commands: false,
            folds: std::collections::HashMap::new(),
            expanded: std::collections::HashSet::new(),
            anchor: None,
            hold: 0,
            starts: Vec::new(),
            stale: false,
            laid_w: 0,
            cache: Vec::new(),
            view: Vec::new(),
            waiting_lines: Vec::new(),
            menu: None,
            overlay: None,
            sel: Selection::default(),
            images: Vec::new(),
            bash_ctx: String::new(),
            bash_jobs: Vec::new(),
            jobs: Vec::new(),
            toast: None,
            redraw_until: None,
            cache_was: None,
            resets_was: Default::default(),
            status_line: None,
            working: None,
            arrivals: None,
            shimmering: false,
            status_seen: None,
            sl: Default::default(),
            sl_size: None,
            select_tail: None,
            pending_name: None,
            first_prompt: None,
            sl_busy: false,
            editing: None,
            find: None,
            hover_link: None,
            hover_copy: None,
            drag_edge: (0, 0, Instant::now()),
            prompt_hover: None,
            copying: false,
            front: None,
            load_gen: 0,
            last_esc: None,
            stash: None,
            chord: None,
            kill_at: None,
            next_up: None,
            perm_preview: None,
            geo: Geo::default(),
            frac: 0.0,
            sheet: None,
            bar_lit: Default::default(),
            wake,
        }
    }

    /// Show an agent's chat (by its id), or the main one: None, or an agent that has none here.
    /// Each stays where it was.
    pub fn show(&mut self, agent: Option<&str>) {
        let to = agent.filter(|id| self.s.agent_views && self.s.agents.get(id).is_some()).map(String::from);
        if to == self.showing {
            return;
        }
        self.swap_view(to);
        // What pointed into the one that was shown.
        self.sel = Selection::default();
        self.find = None;
        self.arrivals = None;
        (self.hover_link, self.hover_copy) = (None, None);
        self.frac = 0.0;
    }

    /// The view of chat `to` in the pane's fields, and the one there now put by.
    fn swap_view(&mut self, to: Option<String>) {
        let mut v = self.views.remove(&to).unwrap_or_default();
        std::mem::swap(&mut self.scroll, &mut v.scroll);
        std::mem::swap(&mut self.expand, &mut v.expand);
        std::mem::swap(&mut self.expanded, &mut v.expanded);
        std::mem::swap(&mut self.folds, &mut v.folds);
        std::mem::swap(&mut self.anchor, &mut v.anchor);
        std::mem::swap(&mut self.hold, &mut v.hold);
        std::mem::swap(&mut self.starts, &mut v.starts);
        std::mem::swap(&mut self.stale, &mut v.stale);
        std::mem::swap(&mut self.laid_w, &mut v.laid_w);
        std::mem::swap(&mut self.cache, &mut v.cache);
        std::mem::swap(&mut self.view, &mut v.view);
        self.views.insert(std::mem::replace(&mut self.showing, to), v);
    }

    /// Whether Esc now goes back to the main chat: an agent's is shown, and there's nothing else
    /// for Esc to close, clear or answer first.
    fn esc_goes_back(&self) -> bool {
        self.showing.is_some()
            && self.ed.is_empty()
            && self.images.is_empty()
            && matches!(self.ed.vim_mode(), None | Some("NORMAL"))
            && self.ed.rsearch().is_none()
            && self.s.perm.is_none()
            && self.handoff.is_none()
            && self.overlay.is_none()
            && self.menu.is_none()
            && self.find.is_none()
            && self.rows_sel.is_none()
            && self.sending.is_none()
    }

    /// The agent whose chat is shown, if one is.
    pub fn showing(&self) -> Option<&crate::agents::Agent> {
        self.s.agents.get(self.showing.as_deref()?)
    }

    /// The chat shown: what the numbers of drawn blocks count in.
    pub fn blocks(&self) -> &[Block] {
        self.s.chat(self.showing.as_deref())
    }

    /// The chats to switch between, how far in each is: the main one, then its agents' (none
    /// there, or `agent_views` off: nothing to switch).
    fn chats(&self, now_ms: i64) -> Vec<(Chat, usize)> {
        let agents = if self.s.agent_views { self.s.agents.rows(self.showing.as_deref(), now_ms) } else { Vec::new() };
        let main = (!agents.is_empty()).then_some((None, 0));
        main.into_iter().chain(agents.into_iter().map(|(a, depth)| (Some(a.id.clone()), depth))).collect()
    }

    /// Whether the agents' times, or which are in the rows, have changed since this was last
    /// asked: checked while idle, so they go on with nothing else happening.
    pub fn agents_tick(&mut self) -> bool {
        let now = crate::agents::now_ms();
        let secs = |c: &Chat| c.as_deref().and_then(|id| self.s.agents.get(id)).map_or(0, |a| a.millis(now) / 1000);
        let is: Vec<(Chat, i64)> = self
            .chats(now)
            .into_iter()
            .map(|(c, _)| {
                let s = secs(&c);
                (c, s)
            })
            .collect();
        let moved = is != self.chats_were;
        self.chats_were = is;
        moved
    }

    pub fn blocks_mut(&mut self) -> &mut Vec<Block> {
        self.s.chat_mut(self.showing.as_deref())
    }

    /// Lay every block out again (the theme changed how they look).
    pub fn relayout(&mut self) {
        self.cache.clear();
        for v in self.views.values_mut() {
            v.cache.clear();
        }
    }

    /// `/send`: the message goes to another tab (main and the handoffs ask where).
    fn send_to(&mut self, only: Option<String>, dest: &str, text: &str, fx: &mut Fx) {
        let to = if !dest.is_empty() { dest.to_string() } else { only.as_deref().map_or("another tab".into(), |o| if o.parse::<usize>().is_ok() { format!("tab {o}") } else { o.to_string() }) };
        self.s.push(Block::new(Kind::User, format!("⇄ to {to}: {text}")));
        fx.send = Some((only, text.to_string()));
    }

    /// Text for Claude to get with the next message (like a `!cmd`'s output).
    pub fn queue_context(&mut self, text: &str) {
        if self.bash_ctx.len() < 262_144 {
            self.bash_ctx.push_str(text);
        }
    }

    pub fn note(&mut self, kind: Kind, text: impl Into<String>) {
        let text = text.into();
        // It's in the main chat: an agent's, if that's shown, stays where it is, and what it says
        // passes by.
        if self.showing.is_some() {
            self.toast_for(text.lines().next().unwrap_or_default(), Duration::from_secs(4));
        }
        self.s.note(kind, text);
        *self.views.get_mut(&None).map_or(&mut self.scroll, |main| &mut main.scroll) = 0;
    }

    pub fn toast(&mut self, t: impl Into<String>) {
        self.toast_for(t, Duration::from_millis(1500));
    }

    /// A toast that stays `long`.
    pub fn toast_for(&mut self, t: impl Into<String>, long: Duration) {
        self.toast = Some((t.into(), Instant::now() + long));
    }

    /// Take in what the engine and any `!` commands produced. True if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = self.s.pump();
        // The agent shown went (with its conversation, or the setting): the main chat.
        if self.showing.is_some() && (!self.s.agent_views || self.showing().is_none()) {
            self.show(None);
            changed = true;
        }
        self.views.retain(|id, _| id.as_deref().is_none_or(|id| self.s.agents.get(id).is_some()));
        // Auto-continue, once the plan's limit has reset.
        changed |= self.s.tick();
        // A worktree tab's header: how it stands, at the start and after each turn.
        if self.s.worktree.is_some() && (self.wt_line.is_none() && !self.wt_asked || self.wt_was_busy && !self.s.busy) {
            self.wt_asked = true;
            self.refresh_worktree();
        }
        self.wt_was_busy = self.s.busy;
        // A file dropped here from this computer, now on the tab's: its path there in the box.
        if let Some(r) = self.sharing.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.sharing = None;
            match r {
                Ok(put) => {
                    let space = self.ed.text()[..self.ed.cursor()].chars().next_back().is_some_and(|c| !c.is_whitespace());
                    if space {
                        self.ed.paste(" ");
                    }
                    for p in put {
                        self.ed.paste(&format!("{} ", p.path));
                    }
                }
                Err(e) => self.note(Kind::Error, format!("Not copied to {}: {e}", self.s.remote_name.clone().unwrap_or_default())),
            }
            changed = true;
        }
        // Withdrawn messages (Esc, ↑, a restart) come back to the input box.
        let back = std::mem::take(&mut self.s.put_back);
        if !back.is_empty() {
            let back: Vec<_> = back.into_iter().map(|(text, images)| (self.s.untell(text), images)).collect();
            // An empty box: with the chat it was typed in (the main one, if they weren't all of one).
            if self.ed.is_empty() {
                let chat = back[0].0.0.as_deref();
                self.show(chat.filter(|_| back.iter().all(|b| b.0.0.as_deref() == chat)));
            }
            for ((_, text), images) in back {
                if !self.ed.is_empty() {
                    self.ed.paste("\n");
                }
                let after = self.images.len();
                self.ed.paste(&map_chips(&text, |n| Some(n + after)));
                self.images.extend(images);
            }
            self.toast("Not sent: it's back in the input box".to_string());
            changed = true;
        }
        // A /check that went wrong: what it found, ready to send (an empty box only).
        if let Some(t) = self.s.check_failed.take()
            && self.ed.is_empty()
        {
            self.ed.paste(&t);
            changed = true;
        }
        let mut done = Vec::new();
        self.bash_jobs.retain(|rx| match rx.try_recv() {
            Ok(d) => {
                done.push(d);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        for d in done {
            self.bash_finished(d);
            changed = true;
        }
        let mut finished = Vec::new();
        // A job may say several things (a transcript's end, then the whole); it's done once gone.
        self.jobs.retain(|rx| {
            loop {
                match rx.try_recv() {
                    Ok(j) => finished.push(j),
                    Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                    Err(_) => return false,
                }
            }
        });
        for j in finished {
            self.job_done(j);
            changed = true;
        }
        // /memory's answer: the files the engine loaded, as a list.
        if std::mem::take(&mut self.s.memory_ready) {
            self.open_memory_list();
            changed = true;
        }
        if std::mem::take(&mut self.s.mcp_ready) {
            self.open_mcp_list();
            changed = true;
        }
        if self.pump_status_line() {
            changed = true;
        }
        // --name: as /rename does, once the session has an id.
        if !self.s.session_id.is_empty()
            && let Some(n) = self.pending_name.take()
        {
            match history::set_name(&self.s.account, &self.s.cwd, &self.s.session_id.clone(), &n) {
                Ok(()) => self.s.renamed(&n),
                Err(e) => self.note(Kind::Error, format!("couldn't name the session “{n}”: {e}")),
            }
            changed = true;
        }
        // A rewound conversation: its blocks went, and the prompt is back to edit.
        if let Some(t) = self.s.prefill.take() {
            self.show(None);
            self.cache.clear();
            self.expanded.clear();
            self.sel = Selection::default();
            self.scroll = 0;
            self.ed.set(&t);
            self.menu = None;
            changed = true;
        }
        changed
    }

    /// The status line: its command from the engine's settings, run again when what it's given
    /// changes (a message, the model, the mode, the context, the plan windows, the size).
    fn pump_status_line(&mut self) -> bool {
        use std::hash::{Hash, Hasher};
        if std::mem::replace(&mut self.sl_busy, self.s.busy) && !self.s.busy && self.s.alive {
            self.s.refresh_settings();
        }
        let spec = self.s.settings_detail.as_ref().and_then(|d| d.get("effective")).and_then(crate::statusline::Spec::from_settings);
        // An engine that can't start (no bwrap for a sandboxed account) runs nothing either.
        self.sl.set_spec(spec.filter(|_| self.s.blocked.is_none()));
        if self.sl.spec.is_none() {
            return false;
        }
        let Some((cols, lines)) = self.sl_size else { return false };
        let s = &self.s;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&s.session_id, &s.model, &s.permission_mode, &s.name, &s.opts.effort, s.context_tokens, s.compact_at, s.cost.to_bits(), self.sl_size).hash(&mut h);
        s.blocks.iter().filter(|b| b.kind == Kind::Assistant).count().hash(&mut h);
        for w in [s.five_hour, s.seven_day].into_iter().flatten() {
            (w.used.to_bits(), w.resets_at).hash(&mut h);
        }
        s.init.is_some().hash(&mut h);
        self.sl.touch(h.finish());
        let s = &self.s;
        self.sl.pump(self.wake.clone(), |spec| crate::statusline::Run {
            command: spec.command.clone(),
            cwd: s.cwd.clone(),
            config_dir: s.opts.config_dir.clone(),
            sandbox: s.opts.sandbox.clone(),
            input: crate::statusline::input(s).to_string(),
            cols,
            lines,
            away: s.place().ask(),
        })
    }

    /// The grid's size in cells (COLUMNS and LINES for the status line), told by the window
    /// before the tab is drawn too.
    pub fn set_grid_size(&mut self, cols: i32, rows: i32) {
        if self.sl_size != Some((cols, rows)) {
            self.sl_size = Some((cols, rows));
            if self.sl.spec.is_some() {
                (self.wake)();
            }
        }
    }

    /// The status line is about to run, or running (snapshots wait for it). A tab whose
    /// settings haven't come yet may still get one.
    /// Work on its threads not finished (a transcript being listed or read).
    pub fn jobs_running(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn status_line_pending(&self) -> bool {
        self.sl.animating() || (self.s.init.is_some() && self.s.settings_detail.is_none())
    }

    fn spawn_job(&mut self, f: impl FnOnce() -> Job + Send + 'static) {
        self.spawn_stream(move |say| say(f()));
    }

    /// A job that says more than one thing as it goes (`say` hands each over).
    fn spawn_stream(&mut self, f: impl FnOnce(&dyn Fn(Job)) + Send + 'static) {
        let (tx, rx) = channel();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            f(&|j| {
                let _ = tx.send(j);
                wake();
            });
        });
        self.jobs.push(rx);
    }

    fn job_done(&mut self, j: Job) {
        match j {
            Job::LoggedOut(ok, out) => {
                if ok {
                    self.note(
                        Kind::Sys,
                        format!("✦ {} is logged out. Restarting this tab's engine; other tabs on this account need Ctrl+Shift+R. /login says how to log in again.", self.s.account.name),
                    );
                    self.s.restart();
                } else {
                    self.note(Kind::Error, format!("claude auth logout didn't work: {}", out.trim()));
                }
            }
            Job::Mcp(sub, changes, ok, out) => {
                let out = out.trim();
                if !ok {
                    self.note(Kind::Error, format!("claude mcp {sub} didn't work:\n{out}"));
                } else if changes && !self.s.busy {
                    self.note(Kind::Sys, format!("{out}\n\n⎿ Restarting this tab's engine so it uses the change (the conversation carries on)."));
                    self.s.restart();
                } else if changes {
                    self.note(Kind::Sys, format!("{out}\n\n⎿ Ctrl+Shift+R once Claude is done, so this tab uses the change."));
                } else {
                    self.note(Kind::Sys, if out.is_empty() { format!("claude mcp {sub}: done.") } else { out.to_string() });
                }
            }
            Job::Worktree(line) => self.wt_line = Some(line),
            Job::Worktrees(text) => self.note(Kind::Sys, text),
            Job::Said(kind, text) => self.note(kind, text),
            Job::Renamed(name) => {
                self.s.renamed(&name);
                self.note(Kind::Sys, format!("✦ renamed this session to “{name}”"));
            }
            Job::Mentions { at, tok, items } => {
                let (text, cur) = (self.ed.text(), self.ed.cursor());
                if self.menu.is_none() && !items.is_empty() && cur >= at && text.get(at..cur) == Some(tok.as_str()) {
                    self.menu = Some(Menu { kind: '@', items, sel: 0, tok_start: at });
                }
            }
            Job::Prompts(p) => {
                // Anything typed since the tab opened stays newest.
                let mut all = p;
                all.extend(self.ed.history().iter().cloned());
                self.ed.load_history(all);
            }
            Job::Listed { list, pick, cont, fork } => {
                self.status_line = None;
                // A copy of a session running elsewhere: that session, exactly.
                if fork && let Some(id) = &pick {
                    match list.iter().position(|s| s.id == *id) {
                        Some(i) => {
                            self.overlay = Some(Overlay::Resume { list, sel: i });
                            self.resume_pick(i, true);
                        }
                        None => {
                            self.copying = false;
                            self.note(Kind::Sys, "That session hasn't saved a conversation yet, so there's nothing to copy: this tab starts fresh in its folder.");
                        }
                    }
                    return;
                }
                if list.is_empty() {
                    self.note(Kind::Sys, "no saved sessions for this project on this account");
                    return;
                }
                let hit = if cont {
                    Some(0)
                } else {
                    pick.as_deref().and_then(|arg| {
                        let a = arg.to_lowercase();
                        list.iter()
                            .position(|s| s.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(arg)) || s.label.eq_ignore_ascii_case(arg))
                            .or_else(|| list.iter().position(|s| s.id.starts_with(arg)))
                            .or_else(|| list.iter().position(|s| s.label.to_lowercase().contains(&a)))
                    })
                };
                match (pick, hit) {
                    (Some(arg), None) if !cont => self.note(Kind::Sys, format!("no session named or starting with '{arg}'")),
                    (_, Some(i)) => {
                        self.overlay = Some(Overlay::Resume { list, sel: i });
                        self.resume_pick(i, fork);
                    }
                    _ => self.overlay = Some(Overlay::Resume { list, sel: 0 }),
                }
            }
            Job::Edited(r) => {
                self.status_line = None;
                self.editing = None;
                match r {
                    // Editors end the file with a newline; the prompt doesn't want it.
                    Ok(Some(t)) => {
                        self.ed.set(t.trim_end_matches(['\n', '\r']));
                        self.menu_update();
                    }
                    Ok(None) => self.note(Kind::Sys, "Stopped waiting for the editor; the prompt is as it was."),
                    Err(e) => self.note(Kind::Error, e),
                }
            }
            Job::Loaded { blocks, what, fork, more, ask } => {
                if ask != self.load_gen {
                    return;
                }
                let first = self.front.is_none();
                self.took_transcript(blocks, more);
                self.status_line = more.then(|| "Reading the earlier conversation".into());
                if !more {
                    // What reading it took (most of a long one's size) is free now.
                    crate::platform::give_back_memory();
                }
                if !first {
                    return;
                }
                let msg = if std::mem::take(&mut self.copying) {
                    format!("✦ a copy of “{what}”, to carry on here. The original keeps running where it is.")
                } else if fork {
                    format!("✦ forked “{what}” into a new session")
                } else {
                    format!("✦ resumed “{what}”")
                };
                self.note(Kind::Sys, msg);
            }
        }
    }

    /// A transcript read back goes above anything said since (notes, a first reply); the whole of
    /// it takes the place of its end, shown first. What was on screen stays where it was: blocks
    /// the end and the whole share keep their layout, and everything that pointed at a block (what
    /// is open, where the view is anchored) moves with it.
    fn took_transcript(&mut self, blocks: Vec<Block>, more: bool) {
        // (All of it is the main chat's: on its view, if an agent's is shown.)
        if let Some(agent) = self.showing.clone() {
            self.swap_view(None);
            self.took_transcript(blocks, more);
            self.swap_view(Some(agent));
            return;
        }
        let n = self.front.take().unwrap_or(0).min(self.s.blocks.len());
        let same = |a: &Block, b: &Block| a.kind == b.kind && a.text == b.text && a.tool_use_id == b.tool_use_id;
        let k = self.s.blocks[..n].iter().rev().zip(blocks.iter().rev()).take_while(|(a, b)| same(a, b)).count();
        let total = self.s.blocks.len();
        let by = self.s.splice_front(n, blocks);
        let front_len = (n as isize + by) as usize;
        // Block i (as it was) is now at i + by, if it's kept; the end's blocks the whole doesn't
        // share are gone.
        let moved = |i: usize| (i >= n - k).then(|| (i as isize + by) as usize);
        let mut old = std::mem::take(&mut self.cache);
        old.resize_with(total, || None);
        let mut cache: Vec<Option<Cached>> = Vec::with_capacity(self.s.blocks.len());
        cache.resize_with(front_len - k, || None);
        cache.extend(old.drain(n - k..));
        self.cache = cache;
        self.expanded = self.expanded.iter().filter_map(|&i| moved(i)).collect();
        self.anchor = self.anchor.and_then(|a| Some(Anchor { block: moved(a.block)?, ..a }));
        self.sel = Selection::default();
        if let Some(f) = &mut self.find {
            f.found_for = None;
        }
        if more {
            self.front = Some(front_len);
        }
    }

    /// What the sidebar shows of this tab.
    /// What this tab's dot shows (`front`: it's the tab in front).
    pub fn activity(&self, front: bool) -> crate::chrome::Activity {
        use crate::chrome::Activity;
        let asks = self.s.perm.is_some() || self.handoff.is_some();
        match () {
            _ if asks && !front && !self.calm() => Activity::Needs,
            _ if asks || (self.s.attention && !self.s.busy) => Activity::Done,
            _ if self.s.busy && !self.calm() => Activity::Working,
            _ => Activity::Still,
        }
    }

    /// While Claude works: the colour of the working line's word now (its glyph's), changing with
    /// it and reddening as it does when Claude is quiet. The tab's dot takes it.
    pub fn working_hue(&mut self, now: Instant) -> Option<u32> {
        if !self.s.busy {
            return None;
        }
        let (calm, turn_no) = (self.calm(), self.turn_number());
        let wk = working_now(&mut self.working, &self.s, now);
        let (t, stall) = (now.saturating_duration_since(wk.since).as_secs_f64(), wk.stall(now));
        let (n, first, since_word) = turn_word(turn_no, t, calm);
        Some(ramp(word_tones(n, first, since_word), stall)[1])
    }

    pub fn sidebar_info(&self, front: bool) -> crate::sidebar::TabInfo {
        crate::sidebar::TabInfo {
            activity: self.activity(front),
            title: self.s.title(),
            account: self.s.account.name.clone(),
            work: self.s.account.is_work(),
            scratch: self.s.scratch && !self.s.kept,
            cwd: self.s.cwd.clone(),
            session: self.s.session_id.clone(),
            hue: None,
            terminal: false,
            remote: None,
        }
    }

    /// Claude Code's own setting for less movement (any of its settings files): the working line
    /// stays still, words don't fade in, the tab's dot doesn't breathe.
    pub fn calm(&self) -> bool {
        self.s.settings_detail.as_ref().and_then(|d| d.pointer("/effective/prefersReducedMotion")).and_then(Value::as_bool) == Some(true)
    }

    /// Note how much of the block Claude is writing has come, and when (for the fade-in).
    fn note_arrivals(&mut self, now: Instant) {
        let i = self.s.blocks.len().wrapping_sub(1);
        let streaming = self.s.busy && self.showing.is_none() && !self.calm() && self.s.blocks.get(i).is_some_and(|b| matches!(b.kind, Kind::Assistant | Kind::Thinking));
        if !streaming {
            self.arrivals = None;
            return;
        }
        let text = &self.s.blocks[i].text;
        match &mut self.arrivals {
            Some(a) if a.block == i && text.len() >= a.bytes && text.is_char_boundary(a.bytes) => {
                if text.len() > a.bytes {
                    a.chars += solid(&text[a.bytes..]);
                    a.bytes = text.len();
                    a.seen.push((a.chars, now));
                }
                // Only what's still fading matters, and where the rest had got to.
                while a.seen.len() > 1 && now.saturating_duration_since(a.seen[1].1) >= FADE_IN {
                    a.seen.remove(0);
                }
            }
            // First seen (or not as it was): what's there came before.
            _ => {
                let chars = solid(text);
                self.arrivals = Some(Arrivals { block: i, bytes: text.len(), chars, seen: vec![(chars, now.checked_sub(FADE_IN).unwrap_or(now))] });
            }
        }
    }

    /// Something animates (a spinner, a toast about to expire).
    pub fn animating(&self) -> bool {
        self.s.busy
            || self.sl.animating()
            || !self.bash_jobs.is_empty()
            || !self.jobs.is_empty()
            || self.toast.as_ref().is_some_and(|(_, t)| Instant::now() < *t)
            || self.redraw_until.is_some_and(|t| Instant::now() < t + Duration::from_millis(150))
            || self.status_seen.as_ref().is_some_and(|(_, at)| at.elapsed() < STATUS_RIPPLE)
            || (self.sel.drag && self.drag_edge.0 != 0)
    }

    // ------------------------------------------------------------------------------ drawing ---

    /// The id of the command (one Claude runs) that block `b` is the call or the result of.
    fn command_of(b: &Block) -> Option<&str> {
        let is = b.tool.as_deref() == Some("Bash") && matches!(b.kind, Kind::Tool | Kind::Result);
        b.tool_use_id.as_deref().filter(|_| is)
    }

    /// Whether command `b` has an arrow. (An agent's in the main chat hangs from its agent's line:
    /// it has none, and only `fold_commands` folds it.)
    fn arrow(&self, b: &Block) -> bool {
        self.command_arrows && b.parent.is_none() && Self::command_of(b).is_some()
    }

    /// Whether block `b` is a command's that's folded: as it was left, else as the setting has it
    /// (Ctrl+O shows all).
    fn folded(&self, b: &Block) -> bool {
        let Some(id) = Self::command_of(b).filter(|_| self.fold_commands || self.arrow(b)) else { return false };
        self.folds.get(id).copied().unwrap_or(self.fold_commands && !self.expand)
    }

    fn block_key(&self, i: usize, w: i32) -> CacheKey {
        let b = &self.blocks()[i];
        let show = markup::Show { expand: self.expand || self.expanded.contains(&i), work: self.s.account.is_work(), fold: self.folded(b), arrow: self.arrow(b) };
        // (Files shown to browse: how many, which a folder gone to changes.)
        let shown = b.browse.as_ref().map_or(0, |x| x.len(b.pics.len()) + 1);
        // (A panel as tall as what it shows: when it found it needs other rows; and one that
        // came after its result, as one typed as a command does.)
        let fit = b.panel.as_deref().map_or(0, |p| p.changes() + 1);
        (b.text.len(), b.queued, b.is_error, w, show, b.input.is_some(), shown, fit)
    }

    /// Whether block `i` is Claude's words coming in now (the turn's last block, a reply or its
    /// thinking): it only grows until the next block starts or the turn ends. (An agent's come
    /// whole.)
    fn growing(&self, i: usize) -> bool {
        self.s.busy && self.showing.is_none() && i + 1 == self.s.blocks.len() && matches!(self.s.blocks[i].kind, Kind::Assistant | Kind::Thinking)
    }

    fn fresh(&self, i: usize, w: i32) -> bool {
        let key = self.block_key(i, w);
        // (Laid out a piece at a time, as it came: once it's done, laid out whole.)
        self.cache[i].as_ref().is_some_and(|c| c.key == key && (c.grown.is_some() == self.growing(i)))
    }

    /// Lay out block `i` if it isn't for these settings; its line count.
    fn ensure(&mut self, i: usize, w: i32) -> usize {
        let key = self.block_key(i, w);
        if !self.fresh(i, w) {
            if self.growing(i) {
                // Coming in: what's settled is kept; only the rest is laid out again. (Another
                // width, or laid out whole before: from the start.)
                let same = |c: &Cached| (c.key.1, c.key.2, c.key.3, c.key.4) == (key.1, key.2, key.3, key.4) && c.grown.is_some();
                let mut c = self.cache[i].take().filter(same).unwrap_or_else(|| Cached::new(&self.s.blocks[i], key, Vec::new(), None));
                markup::grow_lines(&self.s.blocks[i], w, &mut c.lines, &mut c.grown);
                c.key = key;
                c.grown.get_or_insert_default();
                self.cache[i] = Some(c);
            } else {
                let b = &self.blocks()[i];
                let laid = Cached::new(b, key, markup::block_lines_on(b, w, key.4), None);
                self.cache[i] = Some(laid);
            }
        }
        self.cache[i].as_ref().map_or(0, |c| c.lines.len())
    }

    /// Lay out the transcript at width `w` and build the view. Only what will be on screen is laid
    /// out at once: further away, a block keeps its layout for another width (or has none yet)
    /// until the few milliseconds each frame spends catching up. So a resize, or opening a long
    /// transcript, costs what a screenful does — as a terminal's reflow does.
    fn layout_blocks(&mut self, w: i32, body: usize, budget: std::time::Duration) {
        let n = self.blocks().len();
        if n < self.cache.len() {
            // A new transcript (resume, /clear): block numbers mean other blocks now.
            self.cache.clear();
            self.expanded.clear();
        }
        self.cache.resize_with(n, || None);
        let margin = 20;
        match self.anchor {
            Some(a) if a.block < n => {
                let (mut acc, mut i) = (0, a.block);
                while i < n && acc < body + margin {
                    acc += self.ensure(i, w);
                    i += 1;
                }
                let (mut acc, mut i) = (0, a.block);
                while i > 0 && acc < a.row.max(0) as usize + margin {
                    i -= 1;
                    acc += self.ensure(i, w);
                }
            }
            _ => {
                let (mut acc, mut i) = (0, n);
                while i > 0 && acc < body + self.scroll + margin {
                    i -= 1;
                    acc += self.ensure(i, w);
                }
            }
        }
        // Catch up, nearest the end first. (Not while the width changes, as it does every frame
        // of a resize: the next would lay it all out again. The frame after the last does.)
        let budget = if w == self.laid_w { budget } else { Duration::ZERO };
        let deadline = Instant::now() + budget;
        self.stale = false;
        for i in (0..n).rev() {
            if self.fresh(i, w) {
                continue;
            }
            if Instant::now() >= deadline {
                self.stale = true;
                break;
            }
            self.ensure(i, w);
        }
        self.laid_w = w;

        // A selection's ends are view lines; they stay on the lines they were on as the view is
        // rebuilt (the catch-up lays out blocks above, or at a new width, adding lines above).
        let kept = self.sel.on.then(|| (self.view_place(self.sel.a.0), self.view_place(self.sel.c.0)));
        self.view.clear();
        self.starts.clear();
        self.starts.resize(n, usize::MAX);
        let mut prev_visible = false;
        let mut prev_tool = 0;
        for (i, c) in self.cache.iter().enumerate() {
            let Some(c) = c.as_ref().filter(|c| !c.lines.is_empty()) else { continue };
            // A blank line between blocks; a subagent's calls stay grouped under its Task.
            let hugs = c.kind == Kind::Result && prev_tool != 0 && prev_tool == c.tool;
            if prev_visible && !c.nested && !hugs {
                self.view.push(ViewRef::Sep);
            }
            self.starts[i] = self.view.len();
            self.view.extend((0..c.lines.len()).map(|k| ViewRef::Line(i, k)));
            prev_visible = true;
            prev_tool = if c.kind == Kind::Tool { c.tool } else { 0 };
        }
        // What was typed during the turn and isn't read yet: last, until Claude takes it in.
        // (An agent's: until Claude passes it on.)
        let waiting: Vec<(&str, usize)> = match self.showing() {
            Some(a) => a.waiting.iter().map(|w| (w.text.as_str(), 0)).collect(),
            None => self.s.waiting.iter().map(|m| (m.text.as_str(), m.images.len())).collect(),
        };
        self.waiting_lines = waiting
            .iter()
            .map(|&(text, images)| {
                let mut b = Block::new(Kind::User, text);
                if images > 0 {
                    b.text.push_str(&format!("  [{images} image{}]", if images > 1 { "s" } else { "" }));
                }
                b.queued = true;
                markup::block_lines(&b, w, false)
            })
            .collect();
        for (m, lines) in self.waiting_lines.iter().enumerate() {
            if prev_visible {
                self.view.push(ViewRef::Sep);
            }
            self.view.extend((0..lines.len()).map(|k| ViewRef::Waiting(m, k)));
            prev_visible = true;
        }
        if let Some((a, c)) = kept {
            self.sel.a.0 = self.view_index(a, self.sel.a.0);
            self.sel.c.0 = self.view_index(c, self.sel.c.0);
        }
    }

    /// The footer's word on the prompt cache, once a turn has ended in a conversation big enough
    /// for it to matter: how long the next message still reads it cheaply ("cache 38m", amber
    /// near the end), or that it's gone (the next one reads the whole conversation again).
    fn cache_left(&self, now: i64) -> Option<(String, u32)> {
        let s = &self.s;
        if !s.alive || s.busy || s.context_tokens < CACHE_WORTH {
            return None;
        }
        let ttl = s.cache_ttl();
        let left = s.cache_until()? - now;
        Some(if left <= 0 { ("cache gone".into(), COL_HINT) } else { (format!("cache {}m", (left + 59) / 60), if left <= (ttl / 5).min(600) { COL_WARN } else { COL_DIM }) })
    }

    /// Whether the footer's cache time, or the header's time until a reset, has changed since
    /// it was drawn (the minute, or it ran out): checked while idle, so they count down with
    /// nothing else happening.
    pub fn cache_tick(&mut self) -> bool {
        let now = self.cache_left(crate::session::now_secs());
        let resets = [self.s.five_hour, self.s.seven_day].map(|w| w.map(|w| fmt_reset(w.resets_at)).unwrap_or_default());
        let moved = now != self.cache_was || resets != self.resets_was;
        (self.cache_was, self.resets_was) = (now, resets);
        moved
    }

    /// Claude Code's showMessageTimestamps, when on: the times' format (from timeFormat) and
    /// whether they're in UTC.
    fn stamp_format(&self) -> Option<(String, bool)> {
        let eff = self.s.settings_detail.as_ref()?.get("effective")?;
        if eff.get("showMessageTimestamps").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        Some(match eff.get("timeFormat").and_then(Value::as_str).unwrap_or("auto") {
            "12-hour" => ("%I:%M %p".into(), false),
            "24-hour-utc" => ("%H:%M".into(), true),
            f if f.contains('%') => (f.into(), false),
            _ => ("%H:%M".into(), false),
        })
    }

    /// What view line `at` shows, to find it again once the view is rebuilt: the first line from
    /// it that isn't a gap between blocks, and how far before that it is.
    fn view_place(&self, at: usize) -> Option<(ViewRef, usize)> {
        self.view.get(at..)?.iter().position(|r| *r != ViewRef::Sep).map(|d| (self.view[at + d], d))
    }

    /// Where a line found by `view_place` is in the view now (`was`: where it was, if it's gone).
    fn view_index(&self, place: Option<(ViewRef, usize)>, was: usize) -> usize {
        let last = self.view.len().saturating_sub(1);
        let Some((r, d)) = place else { return was.min(last) };
        let at = match r {
            // Its block laid out again may have fewer lines now: its last, then.
            ViewRef::Line(i, k) => match self.starts.get(i) {
                Some(&s) if s != usize::MAX => s + k.min(self.cache[i].as_ref().map_or(1, |c| c.lines.len()).saturating_sub(1)),
                _ => return was.min(last),
            },
            ViewRef::Waiting(..) => match self.view.iter().rposition(|v| *v == r) {
                Some(i) => i,
                None => return was.min(last),
            },
            ViewRef::Sep => return was.min(last),
        };
        at.saturating_sub(d).min(last)
    }

    /// Find's matches in the laid-out view, and the scroll that shows the current one. A block is
    /// looked through again only when its layout or the query changed (typed on: only those
    /// that matched before).
    fn find_hits(&mut self, body: usize) {
        let Some(f) = self.find.as_mut() else { return };
        let q: Vec<char> = f.query.chars().map(fold).collect();
        let was = f.cur.and_then(|c| Some((*f.at.get(c)?, f.hits.get(c)?.1)));
        let n = self.s.chat(self.showing.as_deref()).len();
        if f.found_for.as_deref() != Some(f.query.as_str()) || f.by_block.len() > n {
            let on = f.by_block.len() <= n && f.found_for.as_deref().is_some_and(|o| !o.is_empty() && f.query.starts_with(o));
            if on {
                for e in &mut f.by_block {
                    if e.as_ref().is_some_and(|(_, h)| !h.is_empty()) {
                        *e = None;
                    }
                }
            } else {
                f.by_block.clear();
            }
        }
        f.by_block.resize_with(n, || None);
        f.hits.clear();
        f.at.clear();
        if !q.is_empty() {
            for b in 0..n {
                let start = self.starts.get(b).copied().unwrap_or(usize::MAX);
                let Some(c) = self.cache.get(b).and_then(|c| c.as_ref()).filter(|_| start != usize::MAX) else { continue };
                if f.by_block[b].as_ref().is_none_or(|(key, _)| *key != c.key) {
                    let mut hs = Vec::new();
                    for (k, line) in c.lines.iter().enumerate() {
                        line_hits(&line.text(), &q, k, &mut hs);
                    }
                    f.by_block[b] = Some((c.key, hs));
                }
                for &(k, c0, c1) in f.by_block[b].as_ref().map_or(&[][..], |e| &e.1[..]) {
                    f.hits.push((start + k, c0, c1));
                    f.at.push((b, k));
                }
            }
        }
        let total = self.view.len();
        let first = total.saturating_sub(body + self.scroll);
        let nearest = f.hits.iter().rposition(|h| h.0 < first + body).or((!f.hits.is_empty()).then_some(0));
        if f.found_for.as_deref() != Some(f.query.as_str()) {
            // A new query: the nearest match at or above the bottom of the screen.
            f.found_for = Some(f.query.clone());
            f.cur = nearest;
            f.jump = true;
        } else if f.cur.is_none() && nearest.is_some() {
            // None till now: found further up as that's laid out.
            f.cur = nearest;
            f.jump = true;
        } else {
            // The same query over a changed view (output arriving, a resize, blocks above laid
            // out): the same match.
            f.cur = was.and_then(|(at, c0)| (0..f.hits.len()).find(|&i| f.at[i] == at && f.hits[i].1 == c0)).or_else(|| f.cur.filter(|c| *c < f.hits.len()));
        }
        let n = f.hits.len() as i64;
        if f.step != 0 && n > 0 {
            f.cur = Some(f.cur.map_or(if f.step < 0 { n - 1 } else { 0 }, |c| (c as i64 + f.step).rem_euclid(n)) as usize);
            f.jump = true;
        }
        f.step = 0;
        if std::mem::take(&mut f.jump)
            && let Some(&(vi, _, _)) = f.cur.and_then(|c| f.hits.get(c))
            && (vi < first || vi >= first + body)
        {
            let top = vi.saturating_sub(body / 2);
            self.scroll = total.saturating_sub(body + top).min(total.saturating_sub(body));
        }
    }

    /// Blocks' pictures as last drawn (grid rows and columns).
    pub fn bands(&self) -> &[crate::pics::Band] {
        &self.geo.bands
    }

    /// Every picture the conversation shows, in order: what it is, its block and place there.
    pub fn pictures(&self) -> Vec<(crate::pics::Pic, String, usize, usize)> {
        let mut out = Vec::new();
        for (bi, b) in self.blocks().iter().enumerate() {
            let what = match b.kind {
                Kind::User if !b.queued => "Attached to your message".to_string(),
                Kind::Result if !crate::markup::result_hidden(b) => match (b.tool.as_deref(), b.input.as_ref().and_then(|i| i.get("file_path")).and_then(Value::as_str)) {
                    (Some("Read"), Some(path)) => {
                        let p = Path::new(path);
                        format!("Read {}", p.strip_prefix(&self.s.cwd).unwrap_or(p).display())
                    }
                    // An MCP server's tool: "mcp__server__tool".
                    (Some(t), _) => match t.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
                        Some((server, tool)) => format!("From {server}: {tool}"),
                        None => format!("From {t}"),
                    },
                    _ => "A tool's picture".to_string(),
                },
                _ => continue,
            };
            for (n, p) in b.pics.iter().enumerate() {
                match &p.src {
                    // A file's preview: the picture whole, if it's one Crud-Code shows (others
                    // open in their apps).
                    crate::pics::Src::Thumb(path) => {
                        if let Some(whole) = crate::thumbs::whole(p) {
                            out.push((whole, crate::config::tilde(path), bi, n));
                        }
                    }
                    crate::pics::Src::Away(a) => {
                        if let Some(whole) = crate::thumbs::whole(p) {
                            out.push((whole, a.path.display().to_string(), bi, n));
                        }
                    }
                    _ => out.push((p.clone(), what.clone(), bi, n)),
                }
            }
        }
        out
    }

    fn view_line(&self, v: ViewRef) -> Option<&Line> {
        match v {
            ViewRef::Line(b, k) => self.cache.get(b)?.as_ref()?.lines.get(k),
            ViewRef::Waiting(m, k) => self.waiting_lines.get(m)?.get(k),
            ViewRef::Sep => None,
        }
    }

    fn turn_number(&self) -> usize {
        self.s.blocks.iter().filter(|b| b.kind == Kind::User).count()
    }

    pub fn draw(&mut self, g: &mut Grid, now: Instant) {
        self.sync_ask();
        g.erase();
        let (h, w) = g.dim();
        self.geo.click = vec![None; h.max(0) as usize];
        if h < 3 || w < 8 {
            return;
        }
        let bx = if h >= 14 { 1 } else { 0 };
        let lm = if bx == 1 { 2 } else { 0 };
        let content_w = if bx == 1 { w - 1 } else { w };

        // The input's height, from the same layout that draws it.
        let rsearch = self.ed.rsearch().map(|(q, m)| (q.to_string(), m.map(String::from)));
        let cells = if rsearch.is_some() || self.find.is_some() { vec![(0, 0, lm + 2)] } else { input_cells(self.ed.text(), lm, content_w) };
        let in_total = cells.last().map_or(0, |c| c.1) + 1;
        let mut in_rows = in_total.min(6);

        // Zones, top to bottom: header | sep | transcript | status | perm/spinner | input | footer.
        let footer = h >= 9;
        // The full header: three rows, then its line (through the middle of the fourth, as far
        // below them as the window's edge is above).
        let top_rsv = if h >= 13 {
            4
        } else if h >= 8 {
            2
        } else {
            0
        };
        let r_footer = if footer { h - 1 } else { -1 };
        // The account's status line, under the input box: not while a question waits (as in the
        // CLI), and never more than a few rows.
        self.set_grid_size(w, h);
        let asking = self.s.perm.is_some() || self.ask.is_some() || self.handoff.is_some();
        let sl_n = if footer && h >= 16 && !asking { self.sl.rows.len().min(crate::statusline::MAX_ROWS).min((h / 6) as usize) as i32 } else { 0 };
        // Between the two, the chats to switch between, when Claude has agents.
        let now_ms = crate::agents::now_ms();
        let chats = self.chats(now_ms);
        let ag_n = if footer && h >= 16 && !asking { (chats.len() as i32).min(5).min(h / 5) } else { 0 };
        if ag_n == 0 || !self.ed.is_empty() || self.rows_sel.as_ref().is_some_and(|c| !chats.iter().any(|(x, _)| x == c)) {
            self.rows_sel = None;
        }
        let ib_bot = (if footer { r_footer - sl_n - ag_n } else { h - 1 }) - 1 - bx;
        let maxin = (ib_bot - top_rsv - 1).max(1);
        in_rows = in_rows.min(maxin);
        let i_bot = ib_bot;
        let i_top = (i_bot - in_rows + 1).max(top_rsv + 1);
        let (box_top, box_bot) = (i_top - bx, i_bot + bx);
        let prompt = self.prompt_view();
        let perm_opts: Vec<String> = prompt.as_ref().map(|p| p.options.clone()).unwrap_or_default();
        let perm = prompt.is_some();
        // The working line: in a band of two rows when there's room (its spinner drawn bigger, clear
        // of the text above and the input box), else one.
        let working = (self.s.busy || !self.bash_jobs.is_empty() || self.status_line.is_some()) && !perm;
        let spin = match () {
            _ if !working || box_top <= top_rsv => 0,
            _ if h >= 24 && box_top - 2 > top_rsv + 4 => 2,
            _ => 1,
        };
        let spin_top = box_top - spin;
        let perm_bot = spin_top - 1;
        let (mut perm_rows, mut perm_top) = (0, 0);
        let mut prev_n = 0;
        if perm && perm_bot > top_rsv {
            // The preview gets what's left after the options, up to most of the screen for a plan.
            let avail = perm_bot - top_rsv;
            let n = self.perm_preview_lines(w - 6) as i32;
            let cap = if prompt.as_ref().is_some_and(|p| p.tall) { avail * 3 / 4 } else { avail / 2 };
            prev_n = n.min(cap - perm_opts.len() as i32 - 3).max(0);
            // The question, the preview, the options, and a row of breathing room.
            perm_rows = perm_opts.len() as i32 + 2 + if prev_n > 0 { prev_n + 1 } else { 0 };
            if perm_bot - perm_rows + 1 < top_rsv + 1 {
                perm_rows = perm_bot - top_rsv;
            }
            perm_rows = perm_rows.max(2);
            perm_top = perm_bot - perm_rows + 1;
        }
        let above = if perm_rows > 0 { perm_top } else { spin_top };
        let hdr = top_rsv;
        let sep_row = if top_rsv >= 2 { top_rsv - 1 } else { -1 };
        let r_status = above - 1;
        let body = ((if r_status >= 0 { r_status } else { above }) - hdr).max(0);
        let (bord, modecol) = match self.s.permission_mode.as_str() {
            // Sending: the other account's colour, as on its tab.
            _ if self.sending.as_ref().is_some_and(|m| m.work) => (COL_WORK_DIM, COL_WORK),
            _ if self.sending.is_some() => (0x4a5d8c, COL_BRAND),
            "acceptEdits" => (0x4f8458, COL_OK),
            "plan" => (0x5d77a8, 0x82aafe),
            "bypassPermissions" => (0x8a4a5a, COL_ERR),
            "auto" => (0x6f5a9e, 0xc3a6ff),
            _ => (0x59657e, 0xb0bcd8),
        };

        // ---- transcript ----
        self.note_arrivals(now);
        // Scrolled up, the top line stays put whatever changes above or below it (output arriving,
        // a resize, blocks catching up); at the bottom, the bottom does.
        if self.anchor.is_none() && self.scroll > 0 {
            let first = self.view.len().saturating_sub(body as usize + self.scroll);
            self.anchor = self.anchor_at_view(first, 0);
        }
        let finding = self.find.as_ref().is_some_and(|f| !f.query.is_empty());
        // Message times (showMessageTimestamps): in a margin of their own at the right.
        let stamps = self.stamp_format().filter(|_| w >= 50).map(|(f, utc)| (f, if utc { jiff::tz::TimeZone::UTC } else { jiff::tz::TimeZone::system() }));
        let stamp_w = stamps.as_ref().map_or(0, |(f, tz)| str_width(&stamp(jiff::Timestamp::now().as_second(), f, tz)) + 2);
        // (Finding searches everything: it's caught up with faster, still a piece a frame.)
        self.layout_blocks(w - stamp_w, body as usize, std::time::Duration::from_millis(if finding { 12 } else { 4 }));
        let total = self.view.len();
        let max_scroll = total.saturating_sub(body as usize);
        let held = if self.hold > 0 {
            self.hold -= 1;
            self.anchor
        } else {
            self.anchor.take()
        };
        if let Some(a) = held
            && let Some(&start) = self.starts.get(a.block).filter(|s| **s != usize::MAX)
        {
            let n = self.cache[a.block].as_ref().map_or(1, |c| c.lines.len()).max(1);
            let line = if a.width != w && a.lines > 0 { a.line * n / a.lines } else { a.line };
            let idx = start + line.min(n - 1);
            let first = (idx as i64 - a.row as i64).max(0) as usize;
            self.scroll = total.saturating_sub(body as usize + first);
        }
        self.scroll = self.scroll.min(max_scroll);
        self.find_hits(body as usize);
        if self.stale {
            // More to lay out: another frame soon.
            (self.wake)();
        }
        // A selection held past an edge keeps going.
        let (edge, _, last) = self.drag_edge;
        if self.sel.drag && edge != 0 && last.elapsed() >= Duration::from_millis(30) {
            self.scroll = if edge < 0 { (self.scroll + 1).min(max_scroll) } else { self.scroll.saturating_sub(1) };
            self.drag_edge.2 = Instant::now();
        }
        let first = total.saturating_sub(body as usize + self.scroll);
        if self.sel.drag && edge != 0 && total > 0 {
            let li = if edge < 0 { first } else { (first + body.max(1) as usize - 1).min(total - 1) };
            self.sel.c = (li, if edge < 0 { 0 } else { i32::MAX / 2 });
        }
        // Between two rows (a touchpad's scrolling): the conversation goes on a sheet of its own,
        // with the row above it too, drawn `shift` of a row higher and cut off at its edges.
        if self.scroll >= max_scroll || self.overlay.is_some() || self.menu.is_some() {
            self.frac = 0.0;
        }
        let shift = if self.frac > 0.0 { 1.0 - self.frac } else { 0.0 };
        let (first, rows) = if shift > 0.0 { (first - 1, body + 1) } else { (first, body) };
        self.geo.hdr = hdr;
        self.geo.body = rows;
        self.geo.first = first;
        self.geo.most = max_scroll;
        self.geo.shift = shift;
        if let Some(n) = self.select_tail.take()
            && total > 0
        {
            self.sel = Selection { on: true, drag: false, a: (total.saturating_sub(n), 0), c: (total - 1, i32::MAX / 2) };
        }
        let selr = self.sel.on.then(|| self.sel.ordered());
        // The rows of the block Claude is writing (each to where its text ends), and whether its
        // end is in view: its newest words fade in.
        let streaming = self.arrivals.as_ref().map(|a| a.block);
        let (mut stream_rows, mut stream_end) = (Vec::new(), false);
        let mut btns: Vec<(i32, i32, i32, std::sync::Arc<str>)> = Vec::new();
        let mut runs: Vec<(i32, i32, i32, std::sync::Arc<str>)> = Vec::new();
        let mut bands: Vec<crate::pics::Band> = Vec::new();
        let mut sheet = self.sheet.take().filter(|_| shift > 0.0);
        if shift > 0.0 {
            let sheet = sheet.get_or_insert_with(|| Grid::new(1, 1));
            sheet.resize(h + 1, w);
            sheet.erase();
        }
        let tg = sheet.as_mut().unwrap_or(&mut *g);
        // Each code block in view as one box, edged faintly in the accent, so what a copy takes
        // is plain: under everything else (its rows' cells are left clear of its colour).
        let mut boxes: Vec<(std::sync::Arc<str>, i32, i32, i32)> = Vec::new();
        for r in 0..rows {
            let li = first + r as usize;
            if li >= total {
                break;
            }
            let Some(line) = self.view_line(self.view[li]) else { continue };
            let Some(code) = &line.code else { continue };
            let mut x = 0;
            let Some(x0) = line.spans.iter().find_map(|sp| {
                let at = x;
                x += str_width(&sp.text);
                (sp.bg == Some(markup::COL_CODEBG)).then_some(at)
            }) else {
                continue;
            };
            let y = hdr + r;
            match boxes.last_mut() {
                Some(b) if std::sync::Arc::ptr_eq(&b.0, code) && b.2 == y => {
                    b.2 = y + 1;
                    b.3 = b.3.min(x0);
                }
                _ => boxes.push((code.clone(), y, y + 1, x0)),
            }
        }
        for (_, y0, y1, x0) in &boxes {
            let edge = crate::desk::mix(markup::COL_CODEBG, COL_BRAND, 0.35);
            tg.panel(Panel { y0: *y0 as f32, x0: *x0 as f32, y1: *y1 as f32, x1: w as f32, fill: markup::COL_CODEBG, border: Some(edge), shadow: false, radius: 0.12 });
        }
        for r in 0..rows {
            let li = first + r as usize;
            if li >= total {
                break;
            }
            let y = hdr + r;
            let Some(line) = self.view_line(self.view[li]) else { continue };
            if let (Some(pr), ViewRef::Line(bi, _)) = (line.pic, self.view[li])
                && bands.last().is_none_or(|b| b.block != bi || b.first != pr.first as usize)
            {
                // Short of the scrollbar.
                let count = if pr.count == u16::MAX { usize::MAX } else { pr.count as usize };
                bands.push(crate::pics::Band {
                    block: bi,
                    first: pr.first as usize,
                    count,
                    row: y - pr.row as i32,
                    rows: pr.rows as i32,
                    col: pr.col,
                    cols: (w - 2 - pr.col).max(0),
                    browse: pr.browse,
                    panel: pr.panel,
                    open: Vec::new(),
                });
            }
            if let Some(bg) = line.row_bg {
                fill(tg, y, 0, w, bg);
            }
            let mut x = 0;
            for sp in &line.spans {
                tg.set_fg(sp.fg);
                tg.set_styles(sp.styles);
                match sp.bg.or(line.row_bg) {
                    // (A code block's colour is its box's, drawn under it.)
                    Some(b) if b == markup::COL_CODEBG && line.code.is_some() => tg.set_bg_default(),
                    Some(b) => tg.set_bg(b),
                    None => tg.set_bg_default(),
                }
                x += tg.put_cols_yx(y, x, w - x, &sp.text);
            }
            if let (Some((f, tz)), ViewRef::Line(bi, 0)) = (&stamps, self.view[li])
                && line.code.is_none()
                && let Some(b) = self.blocks().get(bi)
                && matches!(b.kind, Kind::User | Kind::Assistant)
                && let Some(at) = b.at
            {
                let t = stamp(at, f, tz);
                tg.set_fg(COL_HINT);
                tg.set_styles(0);
                match line.row_bg {
                    Some(bg) => tg.set_bg(bg),
                    None => tg.set_bg_default(),
                }
                let tw = str_width(&t).min(stamp_w - 1);
                tg.put_cols_yx(y, w - 1 - tw, tw, &t);
            }
            if let ViewRef::Line(bi, ln) = self.view[li]
                && Some(bi) == streaming
            {
                stream_rows.push((y, x));
                stream_end |= ln + 1 == self.cache[bi].as_ref().map_or(0, |c| c.lines.len());
            }
            tg.set_styles(0);
            tg.set_bg_default();
            // A code block's copy button (and a shell block's terminal button, left of it): at the
            // right of its first row in view with room for them.
            if let Some(code) = &line.code
                && !btns.iter().any(|b| std::sync::Arc::ptr_eq(&b.3, code))
            {
                const LABEL: &str = " copy ";
                const RUN: &str = " >_ ";
                let x0 = w - LABEL.len() as i32 - 2;
                let xr = x0 - markup::RUN_BUTTON_W;
                let text_w = str_width(line.text().trim_end());
                // A pill in the accent, brighter under the pointer. (Panels go under the cells'
                // backgrounds: its cells are left clear, the block's colour put back behind it
                // first.)
                let under = line.spans.last().and_then(|s| s.bg);
                let ground = under.unwrap_or(COL_OV_BG);
                let pill = |tg: &mut Grid, x: i32, label: &str| {
                    let hot = self.hover_copy == Some((y, x));
                    let (x0f, x1f, yf) = (x as f32, (x + label.len() as i32) as f32, y as f32);
                    // (A code block's box is under it already.)
                    if let Some(b) = under.filter(|b| *b != markup::COL_CODEBG) {
                        tg.panel(Panel { y0: yf, x0: x0f, y1: yf + 1.0, x1: x1f, fill: b, border: None, shadow: false, radius: 0.0 });
                    }
                    let (fill, ink) = if hot { (crate::desk::mix(ground, COL_BRAND, 0.75), 0xffffff) } else { (crate::desk::mix(ground, COL_BRAND, 0.48), 0xeef2ff) };
                    // Clear of the box's edge above it.
                    tg.panel(Panel { y0: yf + 0.1, x0: x0f, y1: yf + 0.92, x1: x1f, fill, border: None, shadow: false, radius: 0.5 });
                    tg.set_bg_default();
                    tg.set_fg(ink);
                    tg.put_cols_yx(y, x, label.len() as i32, label);
                };
                if text_w + markup::COPY_BUTTON_W - LABEL.len() as i32 - 2 <= x0 {
                    pill(tg, x0, LABEL);
                    btns.push((y, x0, x0 + LABEL.len() as i32, code.clone()));
                    if line.run && text_w + markup::COPY_BUTTON_W - LABEL.len() as i32 - 2 <= xr {
                        pill(tg, xr, RUN);
                        runs.push((y, xr, xr + RUN.len() as i32, code.clone()));
                    }
                }
            }
            if let Some(((sl, sc), (el, ec))) = selr
                && li >= sl
                && li <= el
            {
                // Only what a copy takes: not the lead, the indent or a blank row.
                let (c0, c1) = markup::copy_cols(line);
                let s0 = (if li == sl { sc } else { 0 }).max(c0);
                let s1 = (if li == el { ec } else { c1 }).min(c1);
                if s1 > s0 {
                    tg.paint_bg(y, s0, s1, SEL_BG);
                }
            }
            if let Some((hl, a, b)) = self.hover_link
                && hl == li
            {
                tg.paint_styles(y, a, b.min(line.width()), crate::grid::UNDERLINE);
                tg.paint_fg(y, a, b.min(line.width()), COL_LINK);
            }
            if let Some(f) = &self.find {
                let from = f.hits.partition_point(|h| h.0 < li);
                for (j, &(_, c0, c1)) in f.hits.iter().enumerate().skip(from).take_while(|(_, h)| h.0 == li) {
                    if f.cur == Some(j) {
                        tg.paint_bg(y, c0, c1, FIND_CUR_BG);
                        tg.paint_fg(y, c0, c1, FIND_CUR_FG);
                    } else {
                        tg.paint_bg(y, c0, c1, FIND_BG);
                    }
                }
            }
        }
        self.geo.copy_btns = btns;
        self.geo.run_btns = runs;
        // Claude's newest words fading in: counted back from the end of its text.
        if let Some(a) = &self.arrivals
            && stream_end
        {
            let mut k = 0;
            'rows: for &(y, end) in stream_rows.iter().rev() {
                for x in (0..end.min(w)).rev() {
                    let c = tg.cell(y, x);
                    if c.wide == 1 || c.ch.is_whitespace() {
                        continue;
                    }
                    let f = a.fade(k, now);
                    if f <= 0.0 {
                        break 'rows;
                    }
                    tg.fade(y, x, (f * 255.0).round() as u8);
                    k += 1;
                }
            }
        }
        self.sheet = sheet;
        // A slim scrollbar when there's more than fits; wider under the pointer and while it's held.
        self.geo.bar = None;
        if total > body as usize && body >= 3 {
            let from = (total - body as usize - self.scroll) as f32 - self.frac;
            let bar = Bar::column(BarId::Chat, w - 1, (hdr, hdr + body), total as f32, body as f32, from);
            g.panel(bar.panel(self.bar_lit));
            self.geo.bar = Some(bar);
        }
        if self.scroll > 0 && body > 0 {
            let note = format!("↓ {} more", self.scroll);
            let (y, x) = (hdr + body - 1, w - str_width(&note) - 3);
            clear(g, y, x - 1, x + str_width(&note) + 1);
            g.panel(Panel { shadow: true, ..pill(y, x - 1, y + 1, x + str_width(&note) + 1, COL_BRAND) });
            g.set_fg(crate::theme::ON_FILL);
            g.put_str_yx(y, x, &note);
        }

        // ---- header ----
        self.draw_header(g, hdr, sep_row, w);

        // ---- body / input divider ----
        if r_status >= 0 {
            hline(g, r_status, COL_SEP);
            // An agent's chat: whose, how it stands, and the way back.
            if let Some(a) = self.showing() {
                let state = a.state.word();
                let took = clock(a.millis(now_ms) as u64 / 1000);
                let mut x = 2;
                let back = if self.esc_goes_back() { " · esc: back " } else { " " };
                for (t, col, bold) in [(format!(" {}", a.name()), COL_BRAND, true), (format!(" · {state} · {took}"), COL_DIM, false), (back.into(), COL_HINT, false)] {
                    g.set_fg(col);
                    g.set_styles(if bold { BOLD } else { 0 });
                    x += g.put_cols_yx(r_status, x, w - 4 - x, &t);
                }
                g.set_styles(0);
            }
        }

        // ---- permission box ----
        if perm_rows > 0
            && let Some(pv) = &prompt
        {
            let (pfill, pborder, qfg, selbg, selfg, ofg) = pv.colours;
            for rr in perm_top..=perm_bot {
                clear(g, rr, 0, w);
            }
            g.panel(frame(perm_top, 0, perm_bot + 1, w, pfill, pborder));
            g.set_fg(qfg);
            let q = pv.question.clone();
            g.set_styles(BOLD);
            let mut qx = 2 + g.put_cols_yx(perm_top, 2, w - 4, &q);
            g.set_styles(0);
            // Several questions: a chip for each, then the review.
            for (i, (label, done)) in pv.tabs.iter().enumerate() {
                let text = if *done { format!(" ✓ {label} ") } else { format!(" {label} ") };
                let tw = str_width(&text);
                if qx + tw > w - 2 {
                    break;
                }
                if i == pv.tab {
                    g.panel(pill(perm_top, qx, perm_top + 1, qx + tw, selbg));
                    g.set_fg(selfg);
                } else {
                    g.set_fg(if *done { COL_OK } else { ofg });
                }
                g.put_cols_yx(perm_top, qx, tw, &text);
                g.set_bg_default();
                qx += tw + 1;
            }
            if prev_n > 0
                && let Some((_, _, lines)) = &self.perm_preview
            {
                let more = lines.len() as i32 - prev_n;
                for (i, line) in lines.iter().take(prev_n as usize).enumerate() {
                    let y = perm_top + 1 + i as i32;
                    if i as i32 == prev_n - 1 && more > 0 {
                        g.set_fg(COL_DIM);
                        g.set_bg_default();
                        g.put_cols_yx(y, 4, w - 8, &format!("… +{} lines (ctrl+o in the transcript shows all)", more + 1));
                        continue;
                    }
                    if let Some(bg) = line.row_bg {
                        g.panel(Panel { y0: y as f32, x0: 3.0, y1: y as f32 + 1.0, x1: (w - 3) as f32, fill: bg, border: None, shadow: false, radius: 0.0 });
                    }
                    let mut x = 4;
                    for sp in &line.spans {
                        g.set_fg(sp.fg);
                        g.set_styles(sp.styles);
                        match sp.bg {
                            Some(b) => g.set_bg(b),
                            None => g.set_bg_default(),
                        }
                        x += g.put_cols_yx(y, x, w - 4 - x, &sp.text);
                    }
                    g.set_styles(0);
                    g.set_bg_default();
                }
            }
            let opt0 = perm_top + 1 + if prev_n > 0 { prev_n + 1 } else { 0 };
            for (o, label) in perm_opts.iter().enumerate() {
                let row = opt0 + o as i32;
                if row > perm_bot {
                    break;
                }
                self.geo.click[row as usize] = Some(o);
                g.set_bg_default();
                // Options on different accounts are each in their own colour.
                let own = pv.tints.get(o).map(|t| tint_colours(*t));
                let (selbg, selfg) = own.map_or((selbg, selfg), |c| (c.3, c.4));
                if o == pv.sel {
                    g.panel(pill(row, 1, row + 1, w - 1, selbg));
                    g.set_fg(selfg);
                } else if pv.hover == Some(o) {
                    g.set_fg(own.map_or(qfg, |c| c.2));
                } else {
                    g.set_fg(ofg);
                }
                let caret = if pv.typing == Some(o) { "▏" } else { "" };
                let used = g.put_cols_yx(row, 2, w - 4, &format!(" {}. {label}{caret}", o + 1));
                if let Some(note) = pv.notes.get(o).filter(|n| !n.is_empty()) {
                    let x = 2 + used + 2;
                    if x < w - 4 {
                        g.set_fg(if o == pv.sel { selfg } else { COL_DIM });
                        g.put_cols_yx(row, x, w - 2 - x, note);
                    }
                }
            }
            g.set_bg_default();
        }

        // ---- input box ----
        if bx == 1 {
            g.panel(outline(box_top, 0, box_bot, w, crate::theme::INPUT_FILL, bord));
            if let Some(m) = &self.sending {
                let label = if m.dest.is_empty() { " ⇄ send ".to_string() } else { format!(" ⇄ to {} ", m.dest) };
                g.set_bg(crate::theme::INPUT_FILL);
                g.set_fg(if m.work { COL_WORK } else { COL_BRAND });
                g.put_cols_yx(box_top, 3, w - 6, &label);
                g.set_bg_default();
            }
        }
        self.geo.in_top = i_top;
        self.geo.in_bot = i_bot;
        self.geo.lm = lm;
        self.geo.cw = content_w;
        let mut cursor: Option<(i32, i32, char)> = None;
        if let Some(f) = &self.find {
            g.set_fg(COL_WARN);
            g.put_str_yx(i_top, lm, "⌕ ");
            let qx = lm + 2;
            g.set_fg(0xffffff);
            let after = qx + g.put_cols_yx(i_top, qx, content_w - qx, &f.query);
            let (count, col) = match (f.query.is_empty(), f.cur) {
                (true, _) => ("find in the conversation".to_string(), COL_HINT),
                // (… : still laying out what's further up.)
                (false, Some(c)) => (format!("{} of {}{}", c + 1, f.hits.len(), if self.stale { "…" } else { "" }), 0x9a9aa2),
                (false, None) if self.stale => ("…".to_string(), 0x9a9aa2),
                (false, None) => ("no matches (ctrl+o shows hidden output too)".to_string(), COL_ERR),
            };
            let cx = (after + 3).max(content_w - str_width(&count) - 1);
            if cx > after + 1 {
                g.set_fg(col);
                g.put_cols_yx(i_top, cx, content_w - cx, &count);
            }
            cursor = Some((i_top, after.min(content_w - 1), ' '));
        } else if let Some((query, hit)) = &rsearch {
            let p1 = "(reverse-i-search)`";
            g.set_fg(0x9a9aa2);
            g.put_cols_yx(i_top, lm, content_w - lm, p1);
            let qx = lm + str_width(p1);
            g.set_fg(0xffffff);
            g.put_cols_yx(i_top, qx, content_w - qx, query);
            let after = qx + str_width(query);
            g.set_fg(0x9a9aa2);
            g.put_cols_yx(i_top, after, content_w - after, "': ");
            let mx = after + 3;
            match hit {
                Some(m) if !query.is_empty() && m.contains(query.as_str()) => {
                    let pre = m.find(query.as_str()).unwrap_or(0);
                    let one = |s: &str| s.replace('\n', "⏎");
                    g.set_fg(0xe6e6e6);
                    let mut x = mx + g.put_cols_yx(i_top, mx, content_w - mx, &one(&m[..pre]));
                    g.set_fg(crate::theme::ON_FILL);
                    g.set_bg(COL_WARN);
                    x += g.put_cols_yx(i_top, x, content_w - x, &one(query));
                    g.set_bg_default();
                    g.set_fg(0xe6e6e6);
                    g.put_cols_yx(i_top, x, content_w - x, &one(&m[pre + query.len()..]));
                }
                Some(m) => {
                    g.set_fg(0xe6e6e6);
                    g.put_cols_yx(i_top, mx, content_w - mx, &m.replace('\n', "⏎"));
                }
                None => {
                    g.set_fg(COL_ERR);
                    g.put_cols_yx(i_top, mx, content_w - mx, "(no match)");
                }
            }
            cursor = Some((i_top, after.min(content_w - 1), ' '));
        } else {
            let vnorm = matches!(self.ed.vim_mode(), Some(m) if m != "INSERT");
            g.set_fg(if vnorm { COL_WARN } else { COL_BRAND });
            g.put_str_yx(i_top, lm, if vnorm { "▌ " } else { "> " });
            let text = self.ed.text();
            let cur = self.ed.cursor();
            let cur_row = cells.iter().find(|c| c.0 == cur).map_or(0, |c| c.1);
            let v0 = (cur_row - in_rows + 1).max(0);
            self.geo.in_v0 = v0;
            let vis = self.ed.visual_range();
            g.set_fg(0xffffff);
            for &(b, row, x) in &cells {
                let y = i_top + row - v0;
                let ch = text[b..].chars().next();
                if b == cur {
                    let under = ch.filter(|c| *c != '\n' && *c != '\t').unwrap_or(' ');
                    cursor = Some((y, x, under));
                }
                let Some(ch) = ch else { break };
                if ch == '\n' || y < i_top || y > i_bot || x >= content_w {
                    continue;
                }
                match vis {
                    Some((a, z)) if b >= a && b < z => g.set_bg(SEL_BG),
                    _ => g.set_bg_default(),
                }
                g.put_char_yx(y, x, if ch == '\t' { ' ' } else { ch });
            }
            g.set_bg_default();
            if text.is_empty() && self.images.is_empty() {
                g.set_fg(COL_HINT);
                let room = content_w - lm - 3;
                match self.s.suggestion.as_deref().filter(|_| !self.s.busy && !perm && self.showing.is_none()) {
                    // Claude's guess at what's next: Tab takes it.
                    Some(guess) => {
                        const TAKE: &str = "  tab";
                        let guess = guess.lines().next().unwrap_or("");
                        let x = lm + 3 + g.put_cols_yx(i_top, lm + 3, room - str_width(TAKE), guess);
                        g.set_styles(crate::grid::BOLD);
                        g.put_cols_yx(i_top, x, room - (x - lm - 3), TAKE);
                        g.set_styles(0);
                    }
                    None => {
                        let to;
                        let hint = if self.stash.is_some() {
                            "ctrl+s brings back what you stashed"
                        } else if let Some(a) = self.showing().filter(|_| !perm) {
                            to = format!("message {}: Claude passes it on", a.name());
                            &to
                        } else if self.s.busy && !perm {
                            "type to tell Claude now: it reads it at its next step"
                        } else {
                            ""
                        };
                        g.put_cols_yx(i_top, lm + 3, room, hint);
                    }
                }
            }
            if perm {
                cursor = None;
            }
        }

        // ---- working spinner ----
        self.shimmering = false;
        if !(self.s.busy || !self.bash_jobs.is_empty() || self.status_line.is_some()) {
            self.working = None;
        } else if spin == 0
            && let Some(wk) = &mut self.working
        {
            // Hidden by a question: the wait for the answer isn't Claude being quiet.
            wk.moved = now;
        }
        // The columns free at the working line's end (for a toast).
        let mut working_room = 0;
        if spin > 0 {
            // In two rows: drawn in the middle of them, between the line above and the input box.
            // In one: a little lower than its row, into the spare half row over the input box,
            // further from the text above it (its spinner and lifted letters reach higher).
            g.nudge(spin_top, if spin == 2 { 0.5 } else { 0.22 });
            let calm = self.calm();
            let turn = self.s.turn_started;
            let (turn_no, busy) = (self.turn_number(), self.s.busy);
            let wk = working_now(&mut self.working, &self.s, now);
            let el = now.saturating_duration_since(turn.unwrap_or(wk.since));
            let t = now.saturating_duration_since(wk.since).as_secs_f64();
            let tm = clock(el.as_secs());
            let stall = wk.stall(now);
            let toks = (self.s.turn_bytes as f64 / 3.6).max(self.s.think_est);
            let dt = now.saturating_duration_since(std::mem::replace(&mut wk.drawn, now)).as_secs_f64();
            wk.toks = if calm || toks < wk.toks { toks } else { toks - (toks - wk.toks) * (-dt / 0.3).exp() };
            if toks - wk.toks < 0.5 {
                wk.toks = toks;
            }
            let shown = wk.toks;
            let own = self.s.settings_detail.as_ref().and_then(|d| d.pointer("/effective/spinnerVerbs"));
            let (n, first, since_word) = turn_word(turn_no, t, calm);
            let (word, seed, first) = if busy {
                (spin_word(n, own), n, first)
            } else {
                let w = self.status_line.as_deref().unwrap_or("Running");
                (w, w.bytes().map(usize::from).sum(), true)
            };
            // Each turn its own look, changing with its word, and its colour, fading into the next.
            let (spinner, letters, line) = look(seed);
            let ramp = ramp(word_tones(seed, first, since_word), stall);
            g.set_bg_default();
            g.set_styles(0);
            g.set_fg(ramp[1]);
            if calm {
                g.put_char_yx(spin_top, 0, '✻');
            } else {
                g.put_char_yx(spin_top, 0, ' ');
                // A new word's spinner morphs out of the last one's; the turn's first grows in.
                let kind = spinner;
                let prev = (busy && !first).then(|| look(seed.saturating_sub(1)).0).filter(|&p| p != kind);
                let mix = (since_word / 0.45).min(1.0) as f32;
                let grow = (since_word / 0.35).min(1.0) as f32;
                let full = if spin == 2 { 0.62 } else { 0.44 };
                let size = if prev.is_some() { full } else { full * (1.0 - (1.0 - grow).powi(3)) };
                g.spinner(crate::grid::Spinner { y: spin_top, x: 0, kind, t: t as f32, colour: ramp[1], size, prev, mix });
            }
            // The word, how long and how much: one phrase, lit together; the keys after, aside.
            let words = format!("{word}…");
            let toks = if shown > 0.0 { format!(" · ↓ {} tokens", fmt_k(shown)) } else { String::new() };
            let stats = format!(" {tm}{toks}");
            g.put_cols_yx(spin_top, 1, 1, " ");
            g.set_fg(if calm { ramp[1] } else { ramp[0] });
            let n = g.put_cols_yx(spin_top, -1, w - 2, &words);
            let lit = n + g.put_cols_yx(spin_top, -1, w - 2 - n, &stats);
            let mut left = w - 2 - lit;
            if !calm {
                // A new word's letters come in one after another (the figures stay).
                for i in 0..n {
                    let f = 1.0 - ((since_word - i as f64 * 0.035) / 0.2).clamp(0.0, 1.0);
                    if f > 0.0 {
                        g.fade(spin_top, 2 + i, (f * 255.0).round() as u8);
                    }
                }
                // A new word's lights take over from the last one's as it comes in, without a cut.
                let k = if first { 1.0 } else { (since_word / CHANGE_SECS).clamp(0.0, 1.0) as f32 };
                let k = k * k * (3.0 - 2.0 * k);
                let before = (k < 1.0).then(|| (look(seed - 1), str_width(spin_word(seed - 1, own)) as usize + 1));
                // Timed on room for the figures rather than their width, so the light doesn't jump
                // as they tick over.
                let (light, lift) = letters_light(letters, 2.0, n as usize + STATS_ROOM, t);
                let (was, lift) = match before {
                    Some(((_, l, _), n)) => {
                        let (was, from) = letters_light(l, 2.0, n + STATS_ROOM, t);
                        (Some((was, k)), from + (lift - from) * k)
                    }
                    None => (None, lift),
                };
                g.sheen(crate::grid::Sheen { y: spin_top, x0: 2, x1: 2 + lit, light, was, lift, ramp });
                // A faint light along the line above, slower and wider than the words'.
                if r_status >= 0 {
                    let glow = [COL_SEP, crate::desk::mix(COL_SEP, ramp[1], 0.4), crate::desk::mix(COL_SEP, ramp[2], 0.7)];
                    let was = before.map(|((_, _, l), _)| (line_light(l, w as f32, t), k));
                    g.sheen(crate::grid::Sheen { y: r_status, x0: 0, x1: w, light: line_light(line, w as f32, t), was, lift: 0.0, ramp: glow });
                }
                self.shimmering = true;
            }
            let edit = if self.s.waiting.is_empty() { "" } else { " · ↑ to edit what you sent" };
            let (front, back) = ("  (", format!(" to interrupt{edit})"));
            // (From an agent's chat, Esc goes back to the main one.)
            let keys = if self.showing.is_none() { &[(front, false), ("esc", true), (back.as_str(), false)][..] } else { &[] };
            for &(s, bold) in keys {
                g.set_styles(if bold { BOLD } else { 0 });
                g.set_fg(if bold { 0xc4c4cc } else { 0x9a9aa2 });
                left -= g.put_cols_yx(spin_top, -1, left, s);
            }
            g.set_styles(0);
            working_room = left;
        }

        // ---- a toast: at the working line's end when it fits there, else at the end of the line
        // above the input, set into it; plain words, going in their last moments ----
        if let Some((t, until)) = &self.toast
            && now < *until
        {
            let tw = str_width(t);
            let beside = spin > 0 && tw + 3 <= working_room;
            let (y, tw) = if beside { (spin_top, tw) } else { (r_status, tw.min(w - 8)) };
            if y > hdr || (beside && y >= 0) {
                // Flush right beside the working line; in the line, with a little of it after.
                let x = if beside { w - tw } else { w - tw - 3 };
                g.set_bg_default();
                g.set_styles(0);
                if !beside {
                    clear(g, y, x - 1, x + tw + 1);
                }
                g.set_fg(TOAST);
                g.put_cols_yx(y, x, tw, t);
                let left = until.saturating_duration_since(now).as_secs_f32();
                if left < 0.3 {
                    for i in 0..tw {
                        g.fade(y, x + i, ((1.0 - left / 0.3) * 255.0).round() as u8);
                    }
                }
            }
        }

        // ---- the chats to switch between ----
        self.geo.chats.clear();
        if ag_n > 0 {
            self.draw_chats(g, &chats, (r_footer - sl_n - ag_n, ag_n as usize), w, now_ms);
        }

        // ---- status line ----
        if sl_n > 0 {
            let pad = self.sl.spec.as_ref().map_or(0, |s| s.padding);
            let x0 = lm + pad;
            for (i, row) in self.sl.rows.iter().take(sl_n as usize).enumerate() {
                let y = r_footer - sl_n + i as i32;
                let mut x = x0;
                for &(ch, st) in row {
                    let cw = crate::grid::char_width(ch).max(0);
                    if x + cw > content_w {
                        break;
                    }
                    let fg = st.fg.unwrap_or(0xc8c8c8);
                    g.set_fg(if st.dim { crate::desk::mix(fg, 0x101214, 0.45) } else { fg });
                    match st.bg {
                        Some(b) => g.set_bg(b),
                        None => g.set_bg_default(),
                    }
                    g.set_styles(st.styles);
                    x += g.put_char_yx(y, x, ch).max(cw);
                }
                g.set_styles(0);
                g.set_bg_default();
            }
        }

        // ---- footer ----
        // (What's drawn from here on goes over the working line: its spinner and light don't
        // show through a toast, the / menu or a note.)
        let under = g.panels().len();
        if r_footer >= 0
            && let Some((status, x, col)) = self.draw_footer(g, r_footer, w, modecol)
        {
            self.status_light(g, r_footer, &status, x, col, now);
        }

        // ---- overlays ----
        if self.menu.is_some() {
            self.draw_menu(g, box_top, hdr, w);
        }
        if self.overlay.is_some() {
            self.draw_overlay(g, box_top, hdr, w);
            cursor = None;
        }
        g.cover(under);
        // Pictures go on their rows where nothing has been drawn over them since (a menu, a
        // question, a note), in what the transcript shows.
        for b in &mut bands {
            let (x0, x1) = (b.col, b.col + b.cols);
            let bare = |y: i32| (x0..x1).all(|x| g.cell(y, x).ch == ' ') && !g.panels().iter().any(|p| p.y0 < (y + 1) as f32 && p.y1 > y as f32 && p.x0 < x1 as f32 && p.x1 > x0 as f32);
            // Between two rows it's drawn `shift` higher: the rows it's on there, then back.
            let (top, end) = ((b.row as f32 - shift).floor() as i32, (b.row + b.rows).min(hdr + rows));
            let mut run: Option<(f32, f32)> = None;
            for y in top.max(hdr)..end.min(hdr + body) {
                let (y0, y1) = (y as f32 + shift, (y + 1) as f32 + shift);
                match (bare(y), &mut run) {
                    (true, Some(r)) => r.1 = y1,
                    (true, None) => run = Some((y0, y1)),
                    (false, r) => b.open.extend(r.take()),
                }
            }
            b.open.extend(run);
        }
        bands.retain(|b| !b.open.is_empty() && b.cols > 0);
        self.geo.bands = bands;
        if let Some((y, x, ch)) = cursor
            && y >= 0
            && y < h
            && x >= 0
            && x < w
        {
            g.set_styles(0);
            // Dim while the keyboard is elsewhere.
            if self.keys_elsewhere || self.rows_sel.is_some() {
                g.set_fg(0xc7d0e0);
                g.set_bg(0x3a4050);
            } else {
                g.set_fg(crate::theme::ON_FILL);
                g.set_bg(0xc7d0e0);
            }
            g.put_char_yx(y, x, ch);
            g.set_bg_default();
        }
    }

    /// The rows under the prompt (`n` of them, from row `top`): the main chat and its agents, what
    /// each is doing and for how long.
    fn draw_chats(&mut self, g: &mut Grid, chats: &[(Chat, usize)], (top, n): (i32, usize), w: i32, now_ms: i64) {
        // The one the keyboard's at is in view, else the one shown.
        let keep = self.rows_sel.as_ref().unwrap_or(&self.showing);
        let from = chats.iter().position(|(c, _)| c == keep).map_or(0, |i| (i + 1).saturating_sub(n));
        for (k, (chat, depth)) in chats.iter().skip(from).take(n).enumerate() {
            let y = top + k as i32;
            self.geo.chats.push((y, chat.clone()));
            let a = chat.as_deref().and_then(|id| self.s.agents.get(id));
            let (shown, sel) = (*chat == self.showing, self.rows_sel.as_ref() == Some(chat));
            if sel {
                g.panel(pill(y, 1, y + 1, w - 1, COL_OV_SELBG));
            }
            let mut end = a.map_or(String::new(), |a| {
                let took = clock(a.millis(now_ms) as u64 / 1000);
                if a.state == State::Running { took } else { format!("{} · {took}", a.state.word()) }
            });
            if k + 1 == n && chats.len() > n {
                let gap = if end.is_empty() { "" } else { "   " };
                end = format!("{end}{gap}+{} more", chats.len() - n);
            }
            let end_x = w - 2 - str_width(&end);
            g.set_bg_default();
            g.set_fg(match a.map(|a| a.state) {
                _ if sel => 0xffffff,
                Some(State::Failed) => COL_ERR,
                Some(State::Done) => COL_OK,
                Some(State::Stopped) => COL_DIM,
                _ => COL_BRAND,
            });
            let mut x = 2 + 2 * *depth as i32;
            x += g.put_cols_yx(y, x, end_x - x, if shown { "● " } else { "○ " });
            g.set_fg(if sel || shown { 0xffffff } else { COL_OV_ITEM });
            x += g.put_cols_yx(y, x, end_x - 2 - x, a.map_or("main", |a| a.name())) + 2;
            let dim = if sel { 0xdce6f7 } else { COL_DIM };
            g.set_fg(dim);
            if let Some(a) = a.filter(|_| x < end_x - 2) {
                g.put_cols_yx(y, x, end_x - 2 - x, &a.doing);
            }
            g.put_cols_yx(y, end_x, w - 2 - end_x, &end);
        }
    }

    /// Lay out the pending permission's preview (once per request and width); its line count.
    /// Claude's questions: a state for the pending AskUserQuestion request (dropped with it).
    fn sync_ask(&mut self) {
        match &self.s.perm {
            Some(p) if p.tool == "AskUserQuestion" => {
                if self.ask.as_ref().is_none_or(|a| a.key != p.request_id) {
                    self.ask = ask::Ask::parse(&p.request_id, &p.input);
                }
            }
            _ => self.ask = None,
        }
    }

    /// What a key did to the questions: send the answers, or tell Claude they were closed.
    fn ask_step(&mut self, st: ask::Step) {
        match st {
            ask::Step::Stay => {}
            ask::Step::Submit => {
                if let (Some(a), Some(p)) = (self.ask.take(), &self.s.perm) {
                    let input = a.answered_input(&p.input);
                    self.s.answer_input(input);
                }
                self.next_up = self.s.perm.is_some().then(Instant::now);
            }
            ask::Step::Dismiss => {
                self.ask = None;
                self.s.refuse(ask::DISMISSED);
                self.next_up = self.s.perm.is_some().then(Instant::now);
            }
        }
    }

    /// The prompt to show over the input: a handoff first, else the engine's permission request.
    fn prompt_view(&self) -> Option<PromptView> {
        if let Some(h) = &self.handoff {
            // The colour of the account it'd go to (or come from): the option under the mouse, else
            // the one that's lit.
            let hover = self.prompt_hover.filter(|i| *i < h.options.len());
            let lit = hover.unwrap_or(h.sel);
            return Some(PromptView {
                key: format!("handoff-{}-{:?}", h.id, h.kind),
                question: h.question.clone(),
                options: h.options.clone(),
                sel: h.sel,
                colours: tint_colours(h.tints.get(lit).copied().flatten()),
                tall: true,
                hover,
                tints: h.tints.clone(),
                ..Default::default()
            });
        }
        if let Some(a) = &self.ask {
            let (options, notes): (Vec<String>, Vec<String>) = a.rows().into_iter().map(|r| a.label(r)).unzip();
            let question = if a.review() {
                "▌ Check your answers".to_string()
            } else if a.qs.len() > 1 {
                "▌ ".to_string()
            } else {
                format!("▌ {}", a.qs[0].question)
            };
            let sel = a.sel[a.cur];
            return Some(PromptView {
                key: format!("{}-{}-{sel}", a.key, a.cur),
                question,
                options,
                sel,
                colours: ASK_COLOURS,
                notes,
                tabs: if a.qs.len() > 1 { a.tabs() } else { Vec::new() },
                tab: a.cur,
                typing: a.typing().then_some(sel),
                // An option's preview (a config, a mockup) is worth the room.
                tall: true,
                ..Default::default()
            });
        }
        let p = self.s.perm.as_ref()?;
        let question = if p.tool == "ExitPlanMode" {
            "▌ Ready to code? Review the plan above.".to_string()
        } else {
            let what = if p.description.is_empty() { perm_what(&p.tool, &p.input) } else { p.description.clone() };
            // (An agent asks: which one.)
            let who = self.s.who_asks(p).map(|w| format!("{w}: ")).unwrap_or_default();
            format!("▌ {who}Allow {}?  {what}", p.tool)
        };
        Some(PromptView { key: p.request_id.clone(), question, options: self.s.perm_options(), sel: self.s.perm_sel, colours: PERM_COLOURS, tall: p.tool == "ExitPlanMode", ..Default::default() })
    }

    /// Lay out the prompt's preview (once per prompt and width); its line count.
    fn perm_preview_lines(&mut self, w: i32) -> usize {
        let Some(pv) = self.prompt_view() else {
            self.perm_preview = None;
            return 0;
        };
        if let Some((id, pw, lines)) = &self.perm_preview
            && *id == pv.key
            && *pw == w
        {
            return lines.len();
        }
        let mut lines = Vec::new();
        if let Some(h) = &self.handoff {
            // A sandbox's link (thousands of characters for a sign-in) on one line: the question
            // names its host.
            let body = match h.kind {
                AskKind::Door if h.body.starts_with("http") && str_width(&h.body) > w - 4 => format!("{}…", h.body.chars().take((w - 5).max(1) as usize).collect::<String>()),
                _ => h.body.clone(),
            };
            lines = markup::block_lines(&Block::new(Kind::Sys, body), w, true);
        } else if let Some(a) = &self.ask {
            let mut md = String::new();
            if a.review() {
                for (i, q) in a.qs.iter().enumerate() {
                    md.push_str(&format!("- **{}**: {}\n", q.header, a.answer_of(i).unwrap_or_else(|| "no answer".into())));
                }
            } else {
                let q = &a.qs[a.cur];
                if a.qs.len() > 1 || str_width(&q.question) + 2 > w {
                    md.push_str(&format!("**{}**{}\n", q.question, if q.multi { "  (pick any)" } else { "" }));
                }
                if !a.preview().is_empty() {
                    if !md.is_empty() {
                        md.push('\n');
                    }
                    md.push_str(a.preview());
                }
            }
            if !md.trim().is_empty() {
                lines = markup::block_lines(&Block::new(Kind::Sys, md), w, true);
                while lines.last().is_some_and(|l| l.width() == 0) {
                    lines.pop();
                }
            }
        } else if let Some(p) = &self.s.perm {
            let shows = matches!(p.tool.as_str(), "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "ExitPlanMode")
                || (p.tool == "Bash" && p.input.get("command").and_then(Value::as_str).is_some_and(|c| c.contains('\n') || c.len() > 80));
            if shows {
                let mut b = Block::new(Kind::Tool, p.tool.clone());
                b.tool = Some(p.tool.clone());
                b.input = Some(p.input.clone());
                if p.tool == "Edit" {
                    b.line = markup::edit_start_line(&p.input);
                }
                lines = markup::block_lines(&b, w, true);
                // The block's own header repeats the question.
                if lines.len() > 1 {
                    lines.remove(0);
                }
            }
        }
        let n = lines.len();
        self.perm_preview = Some((pv.key, w, lines));
        n
    }

    fn model_name(&self) -> String {
        let s = &self.s;
        let models = s.init.as_ref().map(|r| r.models.as_slice()).unwrap_or(&[]);
        models.iter().filter(|m| m.value != "default").find(|m| m.resolved == s.model).map(|m| m.display.clone()).unwrap_or_else(|| if s.model.is_empty() { "?".into() } else { s.model.clone() })
    }

    /// The context the meter measures against: the engine's window, or this tab's limit under it.
    fn context_max(&self) -> f64 {
        let window = self.s.context_window.map(|w| w as f64).unwrap_or(if self.s.model.contains("1m") { 1_000_000.0 } else { 200_000.0 });
        match self.s.ctx_limit {
            Some(l) if (l as f64) < window => l as f64,
            _ => window,
        }
    }

    /// How full the context is, for its colour: red from where you're told to /compact.
    fn context_pct(&self) -> f64 {
        let t = self.s.context_tokens as f64;
        match self.s.nudge_point() {
            Some((p, true)) => t / p.max(1) as f64 * 85.0,
            Some((p, false)) => t / p.max(1) as f64 * 100.0,
            None => t / self.context_max() * 100.0,
        }
    }

    fn draw_header(&self, g: &mut Grid, hdr: i32, sep_row: i32, w: i32) {
        let s = &self.s;
        let work = s.account.is_work();
        let version = s.init.as_ref().map(|r| r.version.as_str()).filter(|v| !v.is_empty()).unwrap_or("?");
        let plan = s.init.as_ref().map(|r| r.account.plan.as_str()).unwrap_or("");
        let org = s.init.as_ref().map(|r| r.account.organization.as_str()).unwrap_or("");
        let ctx_max = self.context_max();
        let ctx = s.context_tokens as f64;
        let ctx_s = format!("{}/{}", fmt_k(ctx), fmt_k(ctx_max));
        if hdr >= 4 {
            let hy = 0;
            g.set_bg_default();
            g.set_fg(if work { COL_WORK } else { COL_BRAND });
            for (r, l) in crate::robot::header_rows().iter().enumerate() {
                g.put_str_yx(hy + r as i32, 0, l);
            }
            let tx = crate::robot::COLS as i32 + 1;
            // The usage panel takes what's left after ~24 columns of text, up to 32; it shrinks
            // its bars first, then drops them, then goes (the compact header has the numbers).
            let panel = (w - tx - 24).min(32);
            let panel = if panel >= 16 { panel } else { 0 };
            let px = w - panel;
            let text_w = if panel > 0 { px - tx - 2 } else { w - tx };
            let ell = |t: &str| if str_width(t) > text_w { format!("{}…", crate::grid::clip_cols(t, (text_w - 1).max(0))) } else { t.to_string() };
            g.set_fg(0xffffff);
            g.set_styles(BOLD);
            let title = format!("Crud-Code {}", env!("CARGO_PKG_VERSION"));
            let used = g.put_cols_yx(hy, tx, text_w, &ell(&title));
            g.set_styles(0);
            if used < text_w {
                g.set_fg(0x8c8c8c);
                g.put_cols_yx(hy, tx + used, text_w - used, &ell(&format!(" · Claude Code {version}")));
            }
            let mut who = format!("{} · {}", self.model_name(), s.account.name);
            if !plan.is_empty() {
                who.push_str(&format!(" ({plan})"));
            }
            if ["Team", "Enterprise"].iter().any(|k| plan.contains(k)) && !org.is_empty() {
                who.push_str(&format!(" · {org}"));
            }
            if let Some(e) = &s.opts.effort {
                who.push_str(&format!(" · effort {e}"));
            }
            g.set_fg(0xbcbcbc);
            g.put_cols_yx(hy + 1, tx, text_w, &ell(&who));
            g.set_fg(0x8c8c8c);
            // Remote Control's state goes after the folder (or the scratch note), when it's on.
            let rc = s.remote.on.then(|| match s.remote.state.as_str() {
                "connected" => ("  ⇱ Remote Control".to_string(), COL_REMOTE),
                "" | "ready" | "connecting" => ("  ⇱ Remote Control · connecting".to_string(), COL_WARN),
                "failed" => ("  ⇱ Remote Control · failed".to_string(), COL_ERR),
                other => (format!("  ⇱ Remote Control · {other}"), COL_WARN),
            });
            let room = text_w - rc.as_ref().map_or(0, |r| str_width(&r.0));
            let used = if s.scratch && !s.kept {
                g.set_fg(crate::chrome::SCRATCH_COLOUR);
                g.put_cols_yx(hy + 2, tx, room, &ell("✎ scratch · deleted when closed · /keep saves it"))
            } else if s.scratch {
                g.put_cols_yx(hy + 2, tx, room, &ell("✎ scratch chat · kept"))
            } else if let Some(w) = &s.worktree {
                // A worktree: the repository's folder, then which worktree and how it stands.
                let top = tilde(&w.top);
                let n = g.put_cols_yx(hy + 2, tx, room, &ell(&top));
                g.set_fg(0x5fd7d7);
                let line = self.wt_line.clone().unwrap_or_else(|| format!("⑂ {}", w.name));
                n + if room > n + 2 { g.put_cols_yx(hy + 2, tx + n + 2, room - n - 2, &ell(&line)) + 2 } else { 0 }
            } else {
                g.put_cols_yx(hy + 2, tx, room, &ell(&tilde(&s.cwd)))
            };
            if let Some((label, col)) = rc {
                g.set_fg(col);
                g.put_cols_yx(hy + 2, tx + used, text_w - used, &label);
            }
            if panel > 0 {
                // label (4) · bar · value column (12, right-aligned).
                let bar = panel - 4 - 13;
                // `pct` picks the colour (for ctx: how near it is to compacting, not the bar's fill).
                let row = |g: &mut Grid, y: i32, label: &str, frac: f64, pct: f64, val: &str, reset: &str| {
                    g.set_bg_default();
                    g.set_fg(0xb2b8c2);
                    g.put_str_yx(y, px, label);
                    if bar >= 4 {
                        meter(g, y, px + 4, bar, frac, ucol(pct));
                    }
                    let rl = if reset.is_empty() { 0 } else { str_width(reset) + 3 };
                    let vx = px + panel - str_width(val) - rl;
                    g.set_fg(if bar >= 4 { 0xdadada } else { ucol(pct) });
                    g.put_str_yx(y, vx, val);
                    if rl > 0 {
                        g.set_fg(0x7a828c);
                        g.put_str_yx(y, vx + str_width(val), " · ");
                        g.set_fg(COL_WORK);
                        g.put_str_yx(y, vx + str_width(val) + 3, reset);
                    }
                };
                // On extra usage (past a full window): said where its reset would be.
                let week_full = s.seven_day.is_some_and(|w| w.used >= 0.995);
                let reset = |x: crate::protocol::Window, this_full: bool| if s.overage && this_full { "extra".to_string() } else { fmt_reset(x.resets_at) };
                if let Some(x) = s.five_hour {
                    row(g, hy, "5h", x.used, x.used * 100.0, &format!("{:.0}%", x.used * 100.0), &reset(x, !week_full));
                }
                if let Some(x) = s.seven_day {
                    row(g, hy + 1, "wk", x.used, x.used * 100.0, &format!("{:.0}%", x.used * 100.0), &reset(x, week_full));
                }
                row(g, hy + 2, "ctx", ctx / ctx_max, self.context_pct(), &ctx_s, "");
            }
        } else if hdr >= 2 {
            g.set_bg_default();
            g.set_fg(if work { COL_WORK } else { COL_BRAND });
            g.set_styles(BOLD);
            let hc = format!("Crud-Code {}", env!("CARGO_PKG_VERSION"));
            g.put_cols_yx(0, 0, w, &hc);
            g.set_styles(0);
            let mx = str_width(&hc) + 1;
            let hm = format!("· {} · {}{} · Claude Code {version}", self.model_name(), s.account.name, if plan.is_empty() { String::new() } else { format!(" · {plan}") });
            g.set_fg(0xbcbcbc);
            if mx < w - 1 {
                g.put_cols_yx(0, mx, w - mx, &hm);
            }
            let mut us = String::new();
            if let Some(x) = s.five_hour {
                us.push_str(&format!("5h {:.0}%  ", x.used * 100.0));
            }
            if let Some(x) = s.seven_day {
                us.push_str(&format!("wk {:.0}%  ", x.used * 100.0));
            }
            us.push_str(&format!("ctx {ctx_s}"));
            let ux = w - str_width(&us);
            if ux > mx + str_width(&hm) + 2 {
                g.set_fg(0x8c9bb5);
                g.put_str_yx(0, ux, &us);
            }
        }
        if sep_row >= 0 {
            hline(g, sep_row, COL_SEP);
        }
    }

    /// The footer; where its status word went, if it did: (the word, its column, its colour).
    fn draw_footer(&self, g: &mut Grid, row: i32, w: i32, modecol: u32) -> Option<(String, i32, u32)> {
        let s = &self.s;
        g.set_bg_default();
        let norm: [(&str, u32); 15] = [
            ("▸▸ ", modecol),
            (mode_label(&s.permission_mode), modecol),
            ("  (shift+tab to cycle)", COL_HINT),
            ("    ", 0),
            ("enter", COL_OK),
            (" send", COL_HINT),
            ("   ", 0),
            ("esc", COL_WORK),
            (" stop", COL_HINT),
            ("   ", 0),
            ("^c", COL_ERR),
            (" quit", COL_HINT),
            ("   ", 0),
            ("f1", COL_BRAND),
            (" keys", COL_HINT),
        ];
        let permseg: [(&str, u32); 11] = [
            ("▸▸ ", COL_WARN),
            ("permission required", COL_WARN),
            ("    ", 0),
            ("↑↓", COL_BRAND),
            (" move", COL_HINT),
            ("   ", 0),
            ("enter", COL_OK),
            (" select", COL_HINT),
            ("   ", 0),
            ("esc", COL_WORK),
            (" deny", COL_HINT),
        ];
        let sendcol = if self.sending.as_ref().is_some_and(|m| m.work) { COL_WORK } else { COL_BRAND };
        let workseg: [(&str, u32); 8] = [("⇄ ", sendcol), ("type your message", sendcol), ("    ", 0), ("enter", COL_OK), (" send it", COL_HINT), ("   ", 0), ("esc", COL_WORK), (" cancel", COL_HINT)];
        let askseg: [(&str, u32); 14] = [
            ("? ", 0x9fb4ff),
            ("Claude is asking", 0x9fb4ff),
            ("    ", 0),
            ("↑↓", COL_BRAND),
            (" choose", COL_HINT),
            ("   ", 0),
            ("enter", COL_OK),
            (" pick", COL_HINT),
            ("   ", 0),
            ("←→", COL_BRAND),
            (" questions", COL_HINT),
            ("   ", 0),
            ("esc", COL_WORK),
            (" don't answer", COL_HINT),
        ];
        let findseg: [(&str, u32); 11] = [
            ("⌕ ", COL_WARN),
            ("find", COL_WARN),
            ("    ", 0),
            ("↑ enter", COL_BRAND),
            (" earlier", COL_HINT),
            ("   ", 0),
            ("↓", COL_BRAND),
            (" later", COL_HINT),
            ("   ", 0),
            ("esc", COL_WORK),
            (" close", COL_HINT),
        ];
        // One question: no pages to move between.
        let askone: [(&str, u32); 11] = [askseg[0], askseg[1], askseg[2], askseg[3], askseg[4], askseg[5], askseg[6], askseg[7], askseg[11], askseg[12], askseg[13]];
        let several = self.ask.as_ref().is_some_and(|a| a.qs.len() > 1);
        let segs: &[(&str, u32)] = if self.find.is_some() && self.ask.is_none() && s.perm.is_none() {
            &findseg
        } else if self.ask.is_some() && several {
            &askseg
        } else if self.ask.is_some() {
            &askone
        } else if s.perm.is_some() {
            &permseg
        } else if self.sending.is_some() {
            &workseg
        } else {
            &norm
        };
        let mut fx = 0;
        for (t, c) in segs {
            let len = str_width(t);
            if fx + len <= w {
                g.set_fg(*c);
                g.put_str_yx(row, fx, t);
            }
            fx += len;
        }
        const STATEW: i32 = 14;
        // Idle with tasks still running in the background: say so (/tasks lists them).
        let bg = format!("⧗ {} in background", s.tasks.len());
        // Held at the plan's limit (no extra usage), until it resets.
        let held = s.held_until.filter(|_| s.held() && !s.busy).map(|t| format!("held until {}", crate::session::local_clock(t)));
        let status = if s.watching.is_some() {
            s.status.as_str()
        } else if !s.alive {
            "no engine"
        } else if let Some(h) = &held {
            h.as_str()
        } else if s.status == "idle" && !s.tasks.is_empty() {
            bg.as_str()
        } else {
            s.status.as_str()
        };
        let scol = if s.busy {
            COL_WARN
        } else if status == bg {
            0x5fd7d7
        } else if status == "idle" {
            COL_OK
        } else if !s.alive && s.watching.is_none() {
            COL_ERR
        } else {
            0x5fd7d7
        };
        let stx = w - str_width(status);
        // Room for the status, however long it is ("carries on at Sat 15:01"). (The session's id
        // is in /status.)
        let mut room_x = w - STATEW.max(str_width(status)) - 2;
        let mut shown = None;
        // (No money figure: a plan's use shows in the header's bars and /usage.)
        if stx > fx + 1 {
            g.set_fg(scol);
            g.put_str_yx(row, stx, status);
            shown = Some((status.to_string(), stx, scol));
            // The prompt cache's time left, beside it: "cache 38m · idle".
            if let Some((t, col)) = self.cache_left(crate::session::now_secs()) {
                let x = stx - 3 - str_width(&t);
                if x > fx + 1 {
                    g.set_fg(col);
                    g.put_str_yx(row, x, &t);
                    g.set_fg(COL_HINT);
                    g.put_str_yx(row, stx - 2, "·");
                    room_x = room_x.min(x - 2);
                }
            }
        }
        if let Some(m @ ("VISUAL" | "VISUAL LINE")) = self.ed.vim_mode() {
            g.set_bg_default();
            g.set_fg(0xc792ea);
            g.put_str_yx(row, 0, &format!("-- {m} --"));
        }
        let pics = (1..=self.images.len()).filter(|n| self.ed.text().contains(&format!("[Image #{n}]"))).count();
        if pics > 0 {
            let note = format!("[{pics} image{}]", if pics > 1 { "s" } else { "" });
            let x = room_x - str_width(&note) - 2;
            if x > fx {
                g.set_fg(COL_BRAND);
                g.put_str_yx(row, x, &note);
            }
        }
        shown
    }

    /// The status word's light: a ripple through it, its letters rising, when it changes; while
    /// Claude works, a glint through it now and then.
    fn status_light(&mut self, g: &mut Grid, y: i32, status: &str, x: i32, col: u32, now: Instant) {
        let at = match &self.status_seen {
            Some((s, at)) if s == status => *at,
            // (The first one seen is just there.)
            None => now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
            Some(_) => now,
        };
        self.status_seen = Some((status.to_string(), at));
        let since = now.saturating_duration_since(at).as_secs_f64();
        let n = str_width(status) as f32;
        let half = 2.5;
        let across = |f: f64| x as f32 - half + (n + 2.0 * half) * f as f32;
        let ramp = [col, col, crate::desk::mix(col, 0xffffff, 0.6)];
        let ripple = STATUS_RIPPLE.as_secs_f64();
        let (light, lift) = if since < ripple {
            let f = since / ripple;
            (crate::grid::Light::Band { at: across(1.0 - (1.0 - f).powi(3)), half }, 0.14)
        } else if self.s.busy && (since - ripple) % STATUS_GLINT < 0.8 {
            (crate::grid::Light::Band { at: across((since - ripple) % STATUS_GLINT / 0.8), half }, 0.0)
        } else {
            return;
        };
        g.sheen(crate::grid::Sheen { y, x0: x, x1: x + n as i32, light, was: None, lift, ramp });
        // Smoothly: drawn as often as the working line's light.
        self.shimmering = true;
    }

    fn draw_menu(&mut self, g: &mut Grid, box_top: i32, hdr: i32, w: i32) {
        let Some(m) = &self.menu else { return };
        if m.items.is_empty() {
            return;
        }
        let (px, pw) = (0, w);
        let namex = px + 2;
        let longest = m.items.iter().map(|(n, _)| str_width(n)).max().unwrap_or(0);
        let dc = px + (longest + 4).clamp(24, (pw * 2 / 5).max(24));
        let typed = {
            let t = self.ed.text();
            t.get(m.tok_start..self.ed.cursor()).unwrap_or("").to_lowercase()
        };
        let desc_w = ((px + pw - 2) - dc).max(12);
        const MAXDL: usize = 3;
        let heights: Vec<i32> = m
            .items
            .iter()
            .map(|(_, d)| {
                let (mut off, mut lines) = (0, 0);
                while off < d.len() && lines < MAXDL {
                    let (_, c) = pal_wrap(&d[off..], desc_w);
                    off += c;
                    lines += 1;
                }
                lines.max(1) as i32
            })
            .collect();
        let pbot = box_top - 1;
        let max_inner = (pbot - hdr - 1).max(1);
        let total: i32 = heights.iter().sum();
        let inner = total.min(max_inner);
        let ptop = (pbot - inner - 1).max(hdr);
        let mut mb = 0;
        loop {
            let (mut used, mut last) = (0, mb as i64 - 1);
            for (i, hh) in heights.iter().enumerate().skip(mb) {
                if used + hh > inner {
                    break;
                }
                used += hh;
                last = i as i64;
            }
            if m.sel as i64 <= last || mb + 1 >= m.items.len() {
                break;
            }
            mb += 1;
        }
        let title = format!(
            " {} · {} ",
            match m.kind {
                '@' => "files",
                '>' => "send to",
                'm' => "macros",
                _ => "commands",
            },
            m.items.len()
        );
        overlay_frame(g, ptop, px, pbot, pw, &title, "");
        // Its sides on the input box's: the outer edges of the first and last columns.
        if let Some(f) = g.last_panel() {
            (f.x0, f.x1) = (px as f32, (px + pw) as f32);
        }
        let mut row = ptop + 1;
        for idx in mb..m.items.len() {
            if row > pbot - 1 {
                break;
            }
            let sel = idx == m.sel;
            let mut eh = heights[idx];
            if row + eh - 1 > pbot - 1 {
                eh = pbot - row;
            }
            if eh < 1 {
                break;
            }
            if sel {
                g.panel(pill(row, px + 1, row + eh, px + pw - 1, COL_OV_SELBG));
            }
            for rr in 0..eh {
                if let Some(c) = self.geo.click.get_mut((row + rr) as usize) {
                    *c = Some(idx);
                }
            }
            g.set_bg_default();
            g.set_fg(if sel { 0xffffff } else { COL_OV_ITEM });
            let (name, d) = &m.items[idx];
            let nw = dc - namex - 2;
            let shown = if str_width(name) > nw { format!("{}…", crate::grid::clip_cols(name, nw - 1)) } else { name.clone() };
            g.put_cols_yx(row, namex, nw, &shown);
            // The typed part, picked out.
            let q = typed.trim_start_matches(['/', '@']);
            if !q.is_empty()
                && let Some(at) = shown.to_lowercase().find(q)
                && shown.is_char_boundary(at)
                && shown.is_char_boundary(at + q.len())
            {
                g.set_fg(if sel { 0xffe08a } else { COL_WARN });
                g.put_cols_yx(row, namex + str_width(&shown[..at]), nw, &shown[at..at + q.len()]);
            }
            g.set_fg(if sel { 0xdce6f7 } else { COL_DIM });
            let mut off = 0;
            for ln in 0..eh {
                if off >= d.len() {
                    break;
                }
                let (shown, c) = pal_wrap(&d[off..], desc_w);
                let truncd = ln == eh - 1 && off + c < d.len();
                let seg = &d[off..off + shown];
                let n = g.put_cols_yx(row + ln, dc, if truncd { desc_w - 1 } else { desc_w }, seg);
                if truncd {
                    g.put_str_yx(row + ln, dc + n, "…");
                }
                off += c;
            }
            row += eh;
        }
        if total > inner {
            let si = format!(" {}/{} ", m.sel + 1, m.items.len());
            g.set_fg(COL_DIM);
            g.set_bg_default();
            g.put_str_yx(pbot, px + pw - 2 - str_width(si.trim()), si.trim());
        }
        g.set_bg_default();
    }

    fn draw_overlay(&mut self, g: &mut Grid, box_top: i32, hdr: i32, w: i32) {
        // Rewind's choices fill in what the files would do when the engine answers.
        let kind = match &self.overlay {
            Some(Overlay::Choice { kind: k @ (ChoiceKind::RewindHow | ChoiceKind::RetryHow), .. }) => Some(*k),
            _ => None,
        };
        if let Some(k) = kind {
            let fresh = if k == ChoiceKind::RetryHow { self.retry_items() } else { self.rewind_items() };
            if let Some(Overlay::Choice { items, .. }) = &mut self.overlay {
                *items = fresh;
            }
        }
        let Some(ov) = &self.overlay else { return };
        match ov {
            Overlay::Quit { sel } => {
                let mw = 38.min(w - 4);
                let mh = 4;
                let mx = ((w - mw) / 2).max(0);
                let mut mbot = box_top - 1;
                let mut my = mbot - mh - 1;
                if my < hdr + 1 {
                    my = hdr + 1;
                    mbot = my + mh + 1;
                }
                overlay_frame(g, my, mx, mbot, mw, " quit? ", " enter · esc cancel ");
                g.set_fg(0xd6d6d6);
                g.set_bg_default();
                g.put_cols_yx(my + 1, mx + 3, mw - 5, "End this session?");
                for (o, label) in ["Yes, end it", "No, keep working"].iter().enumerate() {
                    let row = my + 3 + o as i32;
                    let s = o == *sel;
                    overlay_rowbg(g, row, mx, mw, s);
                    g.set_fg(if s { 0xffffff } else { COL_OV_ITEM });
                    g.put_cols_yx(row, mx + 2, mw - 4, &format!("  {}. {label}", o + 1));
                    if let Some(c) = self.geo.click.get_mut(row as usize) {
                        *c = Some(o);
                    }
                }
                g.set_bg_default();
            }
            Overlay::Resume { list, sel } => {
                let (mx, mw) = (0, w);
                let mbot = box_top - 1;
                let max_rows = (mbot - hdr - 1).max(1);
                let rows = (list.len() as i32).min(max_rows);
                let my = (mbot - rows - 1).max(hdr);
                let sb = (*sel as i32 - rows + 1).clamp(0, (list.len() as i32 - rows).max(0)) as usize;
                overlay_frame(g, my, mx, mbot, mw, &format!(" resume · {} ", list.len()), " enter resume · f fork · esc cancel ");
                for m in 0..rows as usize {
                    let idx = sb + m;
                    let Some(st) = list.get(idx) else { break };
                    let row = my + 1 + m as i32;
                    let s = idx == *sel;
                    if let Some(c) = self.geo.click.get_mut(row as usize) {
                        *c = Some(idx);
                    }
                    overlay_rowbg(g, row, mx, mw, s);
                    // How long it is, and when it was last used (as the official picker shows).
                    let rel = format!("{} message{} · {}", st.messages, if st.messages == 1 { "" } else { "s" }, ago(st.modified));
                    let relw = str_width(&rel);
                    g.set_fg(if s { 0xbcd0ff } else { COL_OV_BORDER });
                    g.put_cols_yx(row, mx + 2, 8, &st.id);
                    let (lx, lw) = (mx + 12, mw - 12 - relw - 3);
                    g.set_fg(if st.name.is_some() {
                        if s { 0xbcd0ff } else { COL_BRAND }
                    } else if s {
                        0xffffff
                    } else {
                        COL_OV_ITEM
                    });
                    if lw > 0 {
                        g.put_cols_yx(row, lx, lw, &st.label);
                    }
                    g.set_fg(if s { 0xbcd0ff } else { COL_DIM });
                    g.put_str_yx(row, mx + mw - 1 - relw - 1, &rel);
                }
                g.set_bg_default();
            }
            Overlay::Choice { title, items, sel, .. } => {
                let (mx, mw) = (0, w);
                let mbot = box_top - 1;
                let max_rows = (mbot - hdr - 1).max(1);
                let rows = (items.len() as i32).min(max_rows);
                let my = (mbot - rows - 1).max(hdr);
                let sb = (*sel as i32 - rows + 1).clamp(0, (items.len() as i32 - rows).max(0)) as usize;
                overlay_frame(g, my, mx, mbot, mw, &format!(" {title} · {} ", items.len()), " enter select · esc cancel ");
                for m in 0..rows as usize {
                    let idx = sb + m;
                    let Some((label, _)) = items.get(idx) else { break };
                    let row = my + 1 + m as i32;
                    let s = idx == *sel;
                    if let Some(c) = self.geo.click.get_mut(row as usize) {
                        *c = Some(idx);
                    }
                    overlay_rowbg(g, row, mx, mw, s);
                    g.set_fg(if s { 0xffffff } else { COL_OV_ITEM });
                    g.put_cols_yx(row, mx + 2, mw - 4, &format!("  {}. {}", idx + 1, label.replace('\n', " ⏎ ")));
                }
                g.set_bg_default();
            }
        }
    }

    // ------------------------------------------------------------------------------- input ---

    /// The autocomplete menu for the token before the cursor (C menu_update).
    fn menu_update(&mut self) {
        self.menu = None;
        let text = self.ed.text();
        let cur = self.ed.cursor();
        let ts = text[..cur].rfind([' ', '\n']).map_or(0, |i| i + 1);
        let tok = &text[ts..cur];
        // (`/crud `: its macros, before a letter's typed.)
        let crud = ts > 0 && text[..ts].trim_end() == "/crud" && !tok.starts_with(['@', '/']);
        if (tok.is_empty() && !crud) || tok.len() > 1023 {
            return;
        }
        let items: Vec<(String, String)>;
        let kind;
        if crud {
            kind = 'm';
            let pre = tok.to_lowercase();
            items = self.macros.iter().filter(|(n, _)| n.to_lowercase().starts_with(&pre)).cloned().collect();
        } else if tok.starts_with('/') && ts == 0 {
            kind = '/';
            let pre = tok[1..].to_lowercase();
            let all = self.commands();
            // Name prefix, then a word in the name (skill namespaces too), then anywhere, then the description.
            let rank = |name: &str, desc: &str| -> Option<u8> {
                let n = name.to_lowercase();
                if n.starts_with(&pre) {
                    Some(0)
                } else if n.split([':', '-', '_']).any(|part| part.starts_with(&pre)) {
                    Some(1)
                } else if n.contains(&pre) {
                    Some(2)
                } else if pre.len() >= 3 && desc.to_lowercase().contains(&pre) {
                    Some(3)
                } else {
                    None
                }
            };
            let mut ranked: Vec<(u8, usize, String, String)> = all.iter().enumerate().filter_map(|(i, (n, d))| rank(n, d).map(|r| (r, i, format!("/{n}"), d.clone()))).collect();
            ranked.sort_by_key(|(r, i, _, _)| (*r, *i));
            items = ranked.into_iter().map(|(_, _, n, d)| (n, d)).collect();
        } else if let Some(who) = tok.strip_prefix('@').filter(|_| text[..ts].trim_end() == "/send") {
            // `/send @…`: the accounts and the other tabs, not files.
            kind = '>';
            let who = who.to_lowercase();
            items = self.peers.iter().filter(|(n, _)| n[1..].to_lowercase().starts_with(&who)).cloned().collect();
        } else if let Some(path) = tok.strip_prefix('@') {
            kind = '@';
            let (dir, base) = match path.rfind('/') {
                Some(i) => (&path[..i], &path[i + 1..]),
                None => ("", path),
            };
            // (~ is the home where the tab's files are.)
            let abs = if dir.starts_with('/') || dir.starts_with("~/") || dir == "~" { PathBuf::from(dir) } else { self.s.cwd.join(dir) };
            let place = self.s.place();
            if let crate::place::Place::Here(_) = place {
                items = mention_items(place.entries(&abs), dir, path, base);
            } else {
                // A host's tab: its files, when they come.
                let (dir, path, base, tok) = (dir.to_string(), path.to_string(), base.to_string(), tok.to_string());
                self.spawn_job(move || Job::Mentions { at: ts, tok, items: mention_items(place.entries(&abs), &dir, &path, &base) });
                return;
            }
        } else {
            return;
        }
        if !items.is_empty() {
            self.menu = Some(Menu { kind, items, sel: 0, tok_start: ts });
        }
    }

    /// Every command for the palette: Crud-Code's, then the engine's.
    fn commands(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = CLIENT_COMMANDS.iter().map(|(n, d)| (n.to_string(), d.to_string())).collect();
        if let Some(r) = &self.s.init {
            for (n, d) in &r.commands {
                if !v.iter().any(|(m, _)| m == n) {
                    v.push((n.clone(), d.clone()));
                }
            }
        }
        v
    }

    fn menu_accept(&mut self) {
        let Some(m) = self.menu.take() else { return };
        let Some((comp, _)) = m.items.get(m.sel) else { return };
        let cur = self.ed.cursor();
        self.ed.replace_range(m.tok_start, cur, comp);
        if (m.kind == '@' && !comp.ends_with('/')) || m.kind == '>' {
            self.ed.paste(" ");
        }
        if m.kind == '@' && comp.ends_with('/') {
            self.menu_update();
        }
    }

    /// Typed text (from the input method).
    pub fn text(&mut self, t: &str) -> Fx {
        let mut fx = Fx::default();
        let digit = (t.len() == 1).then(|| t.as_bytes()[0]).filter(u8::is_ascii_digit).map(|d| (d - b'0') as usize);
        if let Some(ov) = &mut self.overlay {
            match ov {
                Overlay::Quit { .. } => match t {
                    "1" | "y" | "Y" => return Fx { close: true, ..fx },
                    "2" | "n" | "N" => self.overlay = None,
                    _ => {}
                },
                Overlay::Resume { sel, .. } => {
                    if t == "f" || t == "F" {
                        let s = *sel;
                        self.resume_pick(s, true);
                    }
                }
                Overlay::Choice { kind: ChoiceKind::Mcp, .. } if t == " " => self.mcp_toggle_sel(),
                Overlay::Choice { items, sel, .. } => {
                    if let Some(d) = digit.filter(|d| (1..=items.len()).contains(d)) {
                        *sel = d - 1;
                        self.choice_into(&mut fx);
                    }
                }
            }
            return fx;
        }
        if let Some(h) = &mut self.handoff {
            if let Some(d) = digit.filter(|d| (1..=h.options.len()).contains(d)) {
                h.sel = d - 1;
            }
            return fx;
        }
        self.sync_ask();
        if let Some(a) = &mut self.ask {
            let st = a.text(t);
            self.ask_step(st);
            return fx;
        }
        if self.s.perm.is_some() {
            // A number highlights an option; only Enter answers, so stray typing can't grant.
            if let Some(d) = digit.filter(|d| (1..=self.s.perm_options().len()).contains(d)) {
                self.s.perm_sel = d - 1;
            }
            return fx;
        }
        if let Some(f) = &mut self.find {
            f.query.push_str(t);
            return fx;
        }
        self.sel.on = false;
        self.rows_sel = None;
        let r = self.ed.insert(t);
        if r != Edit::Unhandled {
            self.menu_update();
        }
        fx
    }

    /// Pasted text.
    pub fn paste_text(&mut self, t: &str) {
        if self.handoff.is_none()
            && let Some(a) = self.ask.as_mut().filter(|a| a.typing())
        {
            a.text(t);
            return;
        }
        if self.overlay.is_some() || self.s.perm.is_some() || self.handoff.is_some() {
            return;
        }
        if let Some(f) = &mut self.find {
            f.query.push_str(t.lines().next().unwrap_or(""));
            return;
        }
        let t = t.replace("\r\n", "\n");
        self.ed.paste(&t);
        self.menu_update();
    }

    /// A pasted PNG: attached to the next message, with an [Image #N] chip in the text.
    pub fn paste_image(&mut self, media_type: &str, data: &[u8]) {
        self.attach_image(media_type, data);
    }

    fn attach_image(&mut self, media_type: &str, data: &[u8]) -> bool {
        if self.images.len() >= 8 {
            let (text, kept) = kept_images(self.ed.text(), std::mem::take(&mut self.images));
            if kept.len() < 8 {
                self.ed.set(&text);
            }
            self.images = kept;
        }
        if self.images.len() >= 8 || self.s.perm.is_some() {
            return false;
        }
        // Too big for Claude (a big screen's screenshot): sent as it would see it anyway.
        let smaller;
        let (media_type, data) = if data.len() as u64 > MAX_IMAGE_BYTES {
            match shrink_image(data) {
                Some(png) => {
                    smaller = png;
                    ("image/png", smaller.as_slice())
                }
                None => {
                    self.note(Kind::Error, "That image is too big to send (Claude takes up to 5 MB), and it couldn't be made smaller.");
                    return false;
                }
            }
        } else {
            (media_type, data)
        };
        self.images.push(Image { media_type: media_type.into(), data: base64(data) });
        let chip = format!("[Image #{}]", self.images.len());
        self.ed.paste(&chip);
        true
    }

    /// A file or folder dropped on the tab (from a file manager). An image is attached as a pasted
    /// one is; anything else goes in as an @ mention (in quotes when it has spaces), relative to
    /// the tab's folder when inside it. A tab whose sandbox can't see it says so instead.
    pub fn drop_path(&mut self, path: &Path) {
        if self.overlay.is_some() || self.s.perm.is_some() || self.handoff.is_some() || self.find.is_some() {
            return;
        }
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let space = |ed: &Editor| ed.text()[..ed.cursor()].chars().next_back().is_some_and(|c| !c.is_whitespace());
        if let Some(mt) = image_type(&path)
            && std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_IMAGE_BYTES)
            && let Ok(data) = std::fs::read(&path)
        {
            if space(&self.ed) {
                self.ed.paste(" ");
            }
            if self.attach_image(mt, &data) {
                self.ed.paste(" ");
            }
            return;
        }
        // Another computer's tab (a picture goes with the message): copied there, into its
        // folder's inbox, and its path there goes in.
        if self.s.elsewhere() {
            let (Some(l), false) = (self.s.link(), path.is_dir()) else {
                self.note(Kind::Sys, format!("{} is a folder on this computer; this tab runs on {}: send it as an archive.", tilde(&path), self.s.remote_name.clone().unwrap_or_default()));
                return;
            };
            let (to, wake, file) = (crate::share::Dest::Away(l.remote.clone(), l.tab), self.s.waker(), path.to_string_lossy().into_owned());
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(crate::share::carry(&crate::share::Source::Here(None), &to, &[file]));
                wake();
            });
            self.sharing = Some(rx);
            self.toast(format!("Copying {} to {}…", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), self.s.remote_name.clone().unwrap_or_default()));
            return;
        }
        if let Some(p) = &self.s.sandbox
            && !p.sees(&path, &crate::config::home(), crate::sandbox::uid())
        {
            let dir = if path.is_dir() { path.as_path() } else { path.parent().unwrap_or(&path) };
            self.note(Kind::Sys, format!("This tab can't see {}: its sandbox keeps it to its own folders. /add-dir {} lets it in.", tilde(&path), tilde(dir)));
            return;
        }
        let mention = mention_for(&path, &self.s.cwd);
        if space(&self.ed) {
            self.ed.paste(" ");
        }
        self.ed.paste(&format!("{mention} "));
        self.menu = None;
    }

    pub fn key(&mut self, k: Key, m: Mods) -> Fx {
        let mut fx = Fx::default();
        let quitkey = m.ctrl && !m.shift && matches!(k, Key::Char('c') | Key::Char('d'));
        // Modal overlays take every key.
        if let Some(ov) = &mut self.overlay {
            match ov {
                Overlay::Quit { sel } => {
                    if quitkey {
                        fx.close = true;
                    }
                    match k {
                        Key::Up | Key::Down | Key::Left | Key::Right | Key::Tab => *sel ^= 1,
                        Key::Enter if *sel == 0 => fx.close = true,
                        Key::Char('1' | 'y' | 'Y') if !m.ctrl && !m.alt => fx.close = true,
                        Key::Enter | Key::Esc => self.overlay = None,
                        Key::Char('2' | 'n' | 'N') if !m.ctrl && !m.alt => self.overlay = None,
                        _ => {}
                    }
                }
                Overlay::Resume { list, sel } => {
                    let n = list.len().max(1);
                    match k {
                        Key::Up => *sel = (*sel + n - 1) % n,
                        Key::Down | Key::Tab => *sel = (*sel + 1) % n,
                        Key::PgUp => *sel = sel.saturating_sub(5),
                        Key::PgDown => *sel = (*sel + 5).min(n - 1),
                        Key::Enter => {
                            let s = *sel;
                            self.resume_pick(s, false);
                        }
                        // A copy of it: its own session, the original left as it was.
                        Key::Char('f' | 'F') if !m.ctrl && !m.alt => {
                            let s = *sel;
                            self.resume_pick(s, true);
                        }
                        Key::Esc => self.overlay = None,
                        _ if quitkey => self.overlay = None,
                        _ => {}
                    }
                }
                Overlay::Choice { kind: ChoiceKind::Mcp, .. } if k == Key::Del => self.mcp_toggle_sel(),
                Overlay::Choice { kind: ChoiceKind::Tasks, items, sel, .. } if k == Key::Del => {
                    // (One that ended has nothing to stop.)
                    let over = |id: &str| self.s.agents.get(id).is_some_and(|a| a.state != State::Running);
                    if let Some((label, id)) = items.get(*sel).filter(|(_, id)| !over(id)).cloned() {
                        self.s.stop_task(&id);
                        self.overlay = None;
                        self.note(Kind::Sys, format!("⎿ Stopping “{}”…", label.split(" · ").next().unwrap_or("")));
                    }
                }
                Overlay::Choice { kind, items, sel, .. } => {
                    let n = items.len().max(1);
                    match k {
                        Key::Up => *sel = (*sel + n - 1) % n,
                        Key::Down | Key::Tab => *sel = (*sel + 1) % n,
                        Key::PgUp => *sel = sel.saturating_sub(5),
                        Key::PgDown => *sel = (*sel + 5).min(n - 1),
                        Key::Enter => self.choice_into(&mut fx),
                        // 1-9 pick that one at once (logging out only selects: Enter does it).
                        Key::Char(d @ '1'..='9') if !m.ctrl && !m.alt && (d as usize - '1' as usize) < items.len() => {
                            *sel = d as usize - '1' as usize;
                            if *kind != ChoiceKind::Logout {
                                self.choice_into(&mut fx);
                            }
                        }
                        Key::Esc => self.overlay = None,
                        _ if quitkey => self.overlay = None,
                        _ => {}
                    }
                }
            }
            return fx;
        }
        // Ctrl+C, staged: copy a selection · stop the turn · clear the draft · confirm quitting.
        // Ctrl+Shift+C (the CLI's copy key) only copies.
        if m.ctrl && k == Key::Char('c') {
            if self.sel.on {
                fx.copy = self.selection_text();
                self.sel = Selection::default();
            } else if m.shift {
            } else if self.s.busy {
                self.s.interrupt();
            } else if !self.ed.is_empty() || !self.images.is_empty() {
                self.ed.clear();
                self.images.clear();
                self.menu = None;
            } else {
                self.overlay = Some(Overlay::Quit { sel: 0 });
            }
            return fx;
        }
        if m.ctrl && k == Key::Char('d') {
            if self.ed.is_empty() && self.images.is_empty() {
                fx.close = true;
            }
            return fx;
        }
        // A handoff prompt: like the permission prompt, only Enter answers.
        if let Some(h) = &mut self.handoff {
            let n = h.options.len().max(1);
            match k {
                Key::Up => h.sel = (h.sel + n - 1) % n,
                Key::Down | Key::Tab => h.sel = (h.sel + 1) % n,
                Key::Enter => fx.handoff = Some((h.id, h.sel, m.shift)),
                Key::Esc => fx.handoff = Some((h.id, n - 1, false)),
                _ => {}
            }
            return fx;
        }
        if matches!(k, Key::Enter | Key::Esc) && self.s.perm.is_some() && self.next_up.is_some_and(|t| t.elapsed() < SAME_PRESS) {
            self.next_up = Some(Instant::now());
            return fx;
        }
        // Claude's questions.
        self.sync_ask();
        if let Some(a) = &mut self.ask {
            use ask::In;
            let st = match k {
                Key::Up => a.key(In::Up),
                Key::Down => a.key(In::Down),
                Key::Left => a.key(In::Left),
                Key::Right => a.key(In::Right),
                Key::Tab if m.shift => a.key(In::Left),
                Key::Tab => a.key(In::Right),
                Key::Enter => a.key(In::Enter),
                Key::Esc => a.key(In::Esc),
                Key::Backspace => a.key(In::Backspace),
                _ => ask::Step::Stay,
            };
            self.ask_step(st);
            return fx;
        }
        // The permission prompt: only Enter answers.
        if self.s.perm.is_some() {
            let n = self.s.perm_options().len();
            match k {
                Key::Up => self.s.perm_sel = (self.s.perm_sel + n - 1) % n,
                Key::Down | Key::Tab => self.s.perm_sel = (self.s.perm_sel + 1) % n,
                Key::Enter | Key::Esc => {
                    self.s.answer(if k == Key::Esc { n - 1 } else { self.s.perm_sel });
                    self.next_up = self.s.perm.is_some().then(Instant::now);
                }
                _ => {}
            }
            return fx;
        }
        // Ctrl+F: find in the conversation (again: close it).
        if m.ctrl && !m.shift && k == Key::Char('f') {
            if self.find.take().is_none() {
                self.find = Some(Find::default());
                self.menu = None;
            }
            return fx;
        }
        if let Some(f) = &mut self.find {
            match k {
                Key::Esc => self.find = None,
                Key::Up | Key::Enter if !m.shift => f.step -= 1,
                Key::Down | Key::Enter => f.step += 1,
                Key::Backspace => {
                    f.query.pop();
                }
                Key::PgUp => self.scroll += 5,
                Key::PgDown => self.scroll = self.scroll.saturating_sub(5),
                _ => {}
            }
            return fx;
        }
        // Ctrl+B while a command runs, or Claude waits on a handoff: into the background (else
        // the editor's cursor-left).
        if m.ctrl && !m.shift && k == Key::Char('b') {
            if self.s.background() {
                return fx;
            }
            if self.s.busy && self.s.handing_off() {
                fx.handoff_bg = true;
                return fx;
            }
        }
        // Ctrl+R search owns the keys it knows.
        if self.ed.rsearch().is_some() {
            let r = self.ed.key(k, m);
            if r == Edit::Submit {
                self.submit(&mut fx);
            }
            if r != Edit::Unhandled {
                return fx;
            }
        }
        if k == Key::Tab && m.shift {
            self.s.cycle_mode();
            return fx;
        }
        if let Some(menu) = &mut self.menu {
            let n = menu.items.len();
            match k {
                Key::Tab | Key::Down => {
                    menu.sel = (menu.sel + 1) % n;
                    return fx;
                }
                Key::Up => {
                    menu.sel = (menu.sel + n - 1) % n;
                    return fx;
                }
                Key::PgDown => {
                    menu.sel = (menu.sel + 10).min(n - 1);
                    return fx;
                }
                Key::PgUp => {
                    menu.sel = menu.sel.saturating_sub(10);
                    return fx;
                }
                Key::Enter if !m.shift && !m.alt => {
                    // Fully typed: run it; partly: complete it.
                    let typed = &self.ed.text()[menu.tok_start..self.ed.cursor()];
                    if typed == menu.items[menu.sel].0 {
                        self.menu = None;
                        self.submit(&mut fx);
                    } else {
                        self.menu_accept();
                    }
                    return fx;
                }
                Key::Esc => {
                    self.menu = None;
                    return fx;
                }
                _ => {}
            }
        }
        // Ctrl+X, then Ctrl+ a key, as the official CLI: S sends now, E your editor, K stops the
        // background agents. Anything else ends the chord and does what it does. (Ctrl+ only: a
        // plain letter is typed as well.)
        if let Some(at) = self.chord.take()
            && at.elapsed() < Duration::from_secs(3)
            && m.ctrl
            && !m.alt
        {
            match k {
                Key::Char('s') => {
                    self.send_now(&mut fx);
                    return fx;
                }
                Key::Char('e') => {
                    self.external_editor();
                    return fx;
                }
                Key::Char('k') => {
                    self.stop_agents();
                    return fx;
                }
                _ => {}
            }
        }
        if m.ctrl && !m.shift && !m.alt && k == Key::Char('x') {
            self.chord = Some(Instant::now());
            self.toast("Ctrl+X, then: Ctrl+S send now · Ctrl+E your editor · Ctrl+K stop background agents");
            return fx;
        }
        if m.alt && !m.ctrl {
            match k {
                // Alt+P: the model picker; Alt+O: fast mode (the engine's /fast, where it has one).
                Key::Char('p') => {
                    self.command("/model", &mut fx);
                    return fx;
                }
                Key::Char('o') => {
                    if self.engine_has("/fast") {
                        self.s.submit("/fast", Vec::new());
                    } else {
                        self.toast("Fast mode isn't offered here (the engine has no /fast)");
                    }
                    return fx;
                }
                _ => {}
            }
        }
        if m.ctrl {
            match k {
                Key::Char('l') => return fx,
                // Ctrl+G: write the prompt in your own editor; it comes back when you close it.
                Key::Char('g') if !m.shift => {
                    self.external_editor();
                    return fx;
                }
                // Ctrl+S: the prompt put aside, or brought back.
                Key::Char('s') if !m.shift => {
                    self.stash_swap();
                    return fx;
                }
                // Ctrl+Enter: send now, rather than at Claude's next step.
                Key::Enter => {
                    self.send_now(&mut fx);
                    return fx;
                }
                // The top of the conversation, or back to the latest.
                Key::Home => {
                    self.scroll = usize::MAX / 2;
                    self.sel = Selection::default();
                    return fx;
                }
                Key::End => {
                    self.scroll = 0;
                    return fx;
                }
                Key::Char('o') => {
                    self.expand = !self.expand;
                    self.expanded.clear();
                    self.folds.clear();
                    if self.scroll > 0 {
                        self.anchor_row(self.geo.hdr);
                    }
                    self.sel = Selection::default();
                    return fx;
                }
                Key::Char('v') => {
                    if m.shift {
                        fx.paste_text = true;
                    } else {
                        fx.paste = true;
                    }
                    return fx;
                }
                _ => {}
            }
        }
        match k {
            Key::PgUp => {
                self.scroll += 5;
                return fx;
            }
            Key::PgDown => {
                self.scroll = self.scroll.saturating_sub(5);
                return fx;
            }
            Key::Tab => {
                // Nothing to complete in an empty box: Claude's guess at what's next, if any.
                if self.menu.is_none()
                    && self.ed.is_empty()
                    && self.images.is_empty()
                    && !self.s.busy
                    && self.showing.is_none()
                    && let Some(guess) = self.s.suggestion.take()
                {
                    self.ed.paste(&guess);
                    self.menu_update();
                    return fx;
                }
                self.menu_accept();
                return fx;
            }
            _ => {}
        }
        // On the rows under the prompt: ↑ ↓ along them, Enter shows one, Del stops its agent.
        // Anything else is the prompt's.
        if let Some(at) = self.rows_sel.take()
            && m == Mods::default()
            && let chats = self.chats(crate::agents::now_ms())
            && let Some(i) = chats.iter().position(|(c, _)| *c == at)
        {
            match k {
                Key::Up => self.rows_sel = i.checked_sub(1).map(|i| chats[i].0.clone()),
                Key::Down => self.rows_sel = Some(chats[(i + 1).min(chats.len() - 1)].0.clone()),
                Key::Enter => self.show(at.as_deref()),
                Key::Esc => {}
                Key::Del => {
                    if let Some(a) = at.as_deref().and_then(|id| self.s.agents.get(id)).filter(|a| a.state == State::Running) {
                        let (id, said) = (a.id.clone(), format!("Stopping “{}”…", a.name()));
                        self.s.stop_task(&id);
                        self.toast(said);
                    }
                    self.rows_sel = Some(at);
                }
                _ => {}
            }
            if matches!(k, Key::Up | Key::Down | Key::Enter | Key::Esc | Key::Del) {
                return fx;
            }
        }
        // ↓ on an empty prompt (and not on the way back through earlier messages): to them.
        if k == Key::Down
            && m == Mods::default()
            && self.ed.is_empty()
            && self.images.is_empty()
            && !self.ed.browsing()
            && self.ed.rsearch().is_none()
            && let Some((_, first)) = self.geo.chats.first()
        {
            self.rows_sel = Some(first.clone());
            return fx;
        }
        // ↑ on an empty input while something typed during the turn is unread: take it back.
        if k == Key::Up && m == Mods::default() && self.ed.is_empty() && self.images.is_empty() && self.s.withdraw_last() {
            return fx;
        }
        // (Before the box, whose vim keys keep Esc.)
        if k == Key::Esc && self.esc_goes_back() {
            self.show(None);
            return fx;
        }
        match self.ed.key(k, m) {
            Edit::Submit => self.submit(&mut fx),
            Edit::Changed | Edit::Moved => {
                self.sel.on = false;
                self.menu_update();
            }
            Edit::Unhandled => {
                if k == Key::Esc {
                    // (In an agent's chat it stops nothing.)
                    let main = self.showing.is_none();
                    if main && self.s.busy {
                        self.s.interrupt();
                    } else if main && self.s.cancel_continue() {
                        self.note(Kind::Sys, "⏸ Not carrying on by itself this time: send something when you're ready.");
                    } else if !self.ed.is_empty() || !self.images.is_empty() {
                        // Cleared into the history: ↑ brings it back.
                        self.ed.take_submit();
                        self.images.clear();
                        self.menu = None;
                    } else if self.sending.take().is_some() {
                        self.note(Kind::Sys, "⇄ not sending");
                    } else if self.last_esc.is_some_and(|t| t.elapsed() < Duration::from_millis(600)) {
                        // Esc Esc on an empty prompt: rewind, as the official CLI.
                        self.last_esc = None;
                        self.command("/rewind", &mut fx);
                    } else {
                        self.last_esc = Some(Instant::now());
                    }
                }
            }
        }
        fx
    }

    pub fn mouse(&mut self, ev: Mouse, row: i32, col: i32) -> Fx {
        let fx = Fx::default();
        match ev {
            Mouse::Wheel(lines) => {
                let step = |sel: &mut usize, n: usize| {
                    *sel = if lines > 0 { sel.saturating_sub((lines * 3) as usize) } else { (*sel + (-lines * 3) as usize).min(n.saturating_sub(1)) };
                };
                match &mut self.overlay {
                    Some(Overlay::Resume { list, sel }) => step(sel, list.len()),
                    Some(Overlay::Choice { items, sel, .. }) => step(sel, items.len()),
                    Some(Overlay::Quit { .. }) => {}
                    None => match &mut self.menu {
                        Some(m) => step(&mut m.sel, m.items.len()),
                        None => {
                            let d = lines * 3;
                            self.scroll = (self.scroll as i64 + d as i64).max(0) as usize;
                        }
                    },
                }
            }
            Mouse::Press { clicks } => {
                // A row of an overlay, the menu or the permission prompt: select it (double-click: do it).
                if let Some(Some(idx)) = self.geo.click.get(row.max(0) as usize).copied() {
                    if self.overlay.is_none()
                        && self.menu.is_none()
                        && self.handoff.is_none()
                        && let Some(a) = &mut self.ask
                    {
                        // One click picks: an answer here is a choice, not a grant.
                        let st = a.click(idx);
                        self.ask_step(st);
                        return fx;
                    }
                    match &mut self.overlay {
                        Some(Overlay::Quit { sel }) => *sel = idx,
                        Some(Overlay::Resume { sel, .. }) => *sel = idx,
                        Some(Overlay::Choice { sel, .. }) => *sel = idx,
                        None => {
                            if let Some(m) = &mut self.menu {
                                m.sel = idx;
                            } else if let Some(h) = &mut self.handoff {
                                h.sel = idx;
                            } else if self.s.perm.is_some() {
                                self.s.perm_sel = idx;
                            }
                        }
                    }
                    if clicks >= 2 {
                        return self.key(Key::Enter, Mods::default());
                    }
                    self.sel.on = false;
                    return fx;
                }
                if self.overlay.is_some() || self.s.perm.is_some() || self.handoff.is_some() {
                    self.sel.on = false;
                    return fx;
                }
                if let Some(chat) = self.chat_at(row).cloned() {
                    self.rows_sel = None;
                    self.show(chat.as_deref());
                    return fx;
                }
                if self.ed.rsearch().is_none() && row >= self.geo.in_top && row <= self.geo.in_bot {
                    self.input_click(row, col);
                    self.sel.on = false;
                    return fx;
                }
                if let Some(code) = self.run_btn_at(row, col) {
                    self.sel.on = false;
                    return Fx { to_terminal: Some(code.to_string()), ..fx };
                }
                if let Some(code) = self.copy_btn_at(row, col) {
                    let n = code.lines().count();
                    self.toast(format!("✓ copied the code ({n} line{})", if n == 1 { "" } else { "s" }));
                    self.sel.on = false;
                    return Fx { copy: Some(code.to_string()), ..fx };
                }
                let (li, c, inbody) = self.sel_hit(row, col);
                if clicks >= 2 {
                    self.sel_word(li, c, inbody);
                    return Fx { primary: self.selection_text(), ..fx };
                }
                if !inbody {
                    self.sel = Selection::default();
                    return fx;
                }
                self.sel = Selection { on: true, drag: true, a: (li, c), c: (li, c) };
            }
            Mouse::Hover => {
                self.hover_link = self.link_at(row, col).map(|(li, a, b, _)| (li, a, b));
                self.hover_copy =
                    self.geo.copy_btns.iter().chain(&self.geo.run_btns).find(|b| b.0 == row && col >= b.1 && col < b.2).filter(|_| self.overlay.is_none() && self.menu.is_none()).map(|b| (row, b.1));
                // Over a handoff's options: the box takes that option's account colour.
                self.prompt_hover = match (&self.handoff, &self.overlay, &self.menu) {
                    (Some(_), None, None) => self.geo.click.get(row.max(0) as usize).copied().flatten(),
                    _ => None,
                };
                // Lists follow the mouse (not the permission prompt: Enter answers what's lit).
                if let Some(Some(idx)) = self.geo.click.get(row.max(0) as usize).copied() {
                    match &mut self.overlay {
                        Some(Overlay::Quit { sel }) | Some(Overlay::Resume { sel, .. }) | Some(Overlay::Choice { sel, .. }) => *sel = idx,
                        None => {
                            if let Some(m) = &mut self.menu {
                                m.sel = idx;
                            }
                        }
                    }
                }
            }
            Mouse::Drag => {
                self.hover_link = None;
                if self.sel.drag {
                    // Past the transcript's edges, it scrolls (and keeps scrolling while held).
                    let edge = if row < self.geo.hdr {
                        -1
                    } else if row >= self.geo.hdr + self.geo.body {
                        1
                    } else {
                        0
                    };
                    if edge != 0 && self.drag_edge.0 == 0 {
                        self.drag_edge.2 = Instant::now() - Duration::from_secs(1);
                    }
                    self.drag_edge = (edge, col, self.drag_edge.2);
                    let (li, c, _) = self.sel_hit(row, col);
                    self.sel.c = (li, c);
                }
            }
            Mouse::Release => {
                self.drag_edge.0 = 0;
                if self.sel.drag {
                    self.sel.drag = false;
                    if self.sel.a == self.sel.c {
                        self.sel.on = false;
                        // A click on a link opens it (a drag from one still selects).
                        match self.link_at(row, col) {
                            // (Another computer's tab: its file there, read from there.)
                            Some((_, _, _, crate::links::Target::File(p, n))) if p.is_file() || self.s.elsewhere() => return Fx { view: Some((p, n)), ..fx },
                            Some((_, _, _, t)) => return Fx { open_link: Some(t.open_arg()), ..fx },
                            None => {}
                        }
                        self.toggle_at(row, col);
                    } else {
                        return Fx { primary: self.selection_text(), ..fx };
                    }
                }
            }
        }
        fx
    }

    /// The code a copy button at this cell copies (none under an overlay or menu).
    fn copy_btn_at(&self, row: i32, col: i32) -> Option<std::sync::Arc<str>> {
        if self.overlay.is_some() || self.menu.is_some() {
            return None;
        }
        self.geo.copy_btns.iter().find(|b| b.0 == row && col >= b.1 && col < b.2).map(|b| b.3.clone())
    }

    /// A shell block's terminal button at a cell: the block's code.
    fn run_btn_at(&self, row: i32, col: i32) -> Option<std::sync::Arc<str>> {
        if self.overlay.is_some() || self.menu.is_some() {
            return None;
        }
        self.geo.run_btns.iter().find(|b| b.0 == row && col >= b.1 && col < b.2).map(|b| b.3.clone())
    }

    /// The link at a cell of the conversation: (view row, first column, end column, target). A
    /// web address that runs to the end of a full row carries on at the start of the next.
    fn link_at(&self, row: i32, col: i32) -> Option<(usize, i32, i32, crate::links::Target)> {
        use crate::links::{Kind as L, Target, resolve, spans};
        if self.overlay.is_some() || self.menu.is_some() || row < self.geo.hdr || row >= self.geo.hdr + self.geo.body {
            return None;
        }
        let li = self.geo.first + (row - self.geo.hdr) as usize;
        let line = self.view.get(li).and_then(|v| self.view_line(*v))?;
        let mut text = line.text();
        if col >= line.width() {
            return None;
        }
        // (A folded command's row goes on nowhere, and an address it cuts isn't one.)
        let folded = matches!(self.view.get(li), Some(ViewRef::Line(b, _)) if self.blocks().get(*b).is_some_and(|b| self.folded(b)));
        if !folded
            && line.width() >= self.laid_w - 2
            && let Some(next) = self.view.get(li + 1).and_then(|v| self.view_line(*v))
        {
            text.push_str(next.text().trim_start());
        }
        let sp = spans(&text).into_iter().find(|s| col >= s.c0 && col < s.c1)?;
        if folded && text.ends_with('…') && text.chars().rev().take((line.width() - sp.c1).max(0) as usize).all(|c| matches!(c, '…' | '.' | ':')) {
            return None;
        }
        let target = match sp.kind {
            L::Url(u) => Target::Url(u),
            L::Path(p, n) if self.s.elsewhere() => Target::File(self.there(p.strip_prefix("./").unwrap_or(&p)), n),
            L::Path(p, n) => Target::File(resolve(&p, &self.s.cwd, &crate::config::home())?, n),
        };
        Some((li, sp.c0, sp.c1, target))
    }

    /// The call `id` and its result, where they are.
    fn call_blocks(&self, id: &str) -> Vec<usize> {
        let of = |b: &Block| matches!(b.kind, Kind::Tool | Kind::Result) && b.tool_use_id.as_deref() == Some(id);
        self.blocks().iter().enumerate().filter(|(_, b)| of(b)).map(|(i, _)| i).collect()
    }

    /// What clicking body row `row`, at `col`, would expand, collapse or fold.
    fn toggle_target(&self, row: i32, col: i32) -> Option<Toggle> {
        let (li, _, inbody) = self.sel_hit(row, 0);
        if !inbody {
            return None;
        }
        let ViewRef::Line(b, k) = *self.view.get(li)? else { return None };
        let line = self.view_line(ViewRef::Line(b, k))?;
        let blk = self.blocks().get(b)?;
        if let Some(id) = Self::command_of(blk) {
            let (folded, call) = (self.folded(blk), blk.kind == Kind::Tool && k == 0);
            // Folded: its call opens it, the rest opens it in full. Open: its mark folds it (not
            // its words: a double click picks those).
            let mark = call && col < if blk.parent.is_some() { 4 } else { 2 };
            if folded || mark && (self.arrow(blk) || self.fold_commands) {
                return Some(Toggle::Fold { id: id.to_string(), blocks: self.call_blocks(id), fold: !folded, whole: !call });
            }
        }
        let open = self.expand || self.expanded.contains(&b);
        if !open && line.text().trim_start().starts_with("… +") && line.text().contains("to expand") {
            return Some(Toggle::Rest(vec![b], true));
        }
        // A tool's header (● Name …): collapses it and its result again.
        if k == 0 && blk.kind == Kind::Tool && !self.expand {
            let v = blk.tool_use_id.as_deref().map_or_else(|| vec![b], |id| self.call_blocks(id));
            if v.iter().any(|i| self.expanded.contains(i)) {
                return Some(Toggle::Rest(v, false));
            }
        }
        None
    }

    fn toggle_at(&mut self, row: i32, col: i32) {
        let Some(t) = self.toggle_target(row, col) else { return };
        let (blocks, open, row) = match t {
            Toggle::Rest(blocks, open) => (blocks, open, row),
            Toggle::Fold { id, blocks, fold, whole } => {
                self.folds.insert(id, fold);
                // Its first row stays put, if it's in view: the rest opens under it.
                // (One not laid out yet is at usize::MAX.)
                let first = blocks.first().and_then(|b| self.starts.get(*b)).and_then(|li| li.checked_sub(self.geo.first)).filter(|y| *y < self.geo.body as usize);
                (blocks, whole, first.map_or(row, |y| self.geo.hdr + y as i32))
            }
        };
        self.anchor_row(row);
        for b in blocks {
            if open {
                self.expanded.insert(b);
            } else {
                self.expanded.remove(&b);
            }
        }
    }

    /// Keep what's at row `row` there through the next few layouts: a panel clicked there finds
    /// its new height when it's next drawn, and is laid out again after that.
    pub fn hold_row(&mut self, row: i32) {
        self.anchor_row(row);
        self.hold = 3;
    }

    /// Remember what's at body row `row` so the next draw keeps it there.
    fn anchor_row(&mut self, row: i32) {
        let (li, _, inbody) = self.sel_hit(row, 0);
        if inbody {
            self.anchor = self.anchor_at_view(li, row - self.geo.hdr);
        }
    }

    /// An anchor for view line `li` (or the line after it, on a separator) at body row `row`.
    fn anchor_at_view(&self, li: usize, row: i32) -> Option<Anchor> {
        let (i, b, k) = self.view.iter().enumerate().skip(li).take(4).find_map(|(i, v)| if let ViewRef::Line(b, k) = v { Some((i, *b, *k)) } else { None })?;
        let lines = self.cache.get(b)?.as_ref()?.lines.len();
        Some(Anchor { block: b, line: k, row: row + (i - li) as i32, lines, width: self.laid_w })
    }

    /// The pointer for a cell: a hand over things that click, an I-beam over text.
    pub fn pointer(&self, row: i32, col: i32) -> Pointer {
        if self.geo.click.get(row.max(0) as usize).is_some_and(|c| c.is_some()) || self.overlay.is_none() && self.chat_at(row).is_some() {
            return Pointer::Hand;
        }
        if self.copy_btn_at(row, col).is_some() || self.run_btn_at(row, col).is_some() {
            return Pointer::Hand;
        }
        if self.link_at(row, col).is_some() {
            return Pointer::Hand;
        }
        if self.overlay.is_none() && self.menu.is_none() && self.toggle_target(row, col).is_some() {
            return Pointer::Hand;
        }
        if self.overlay.is_some() || self.menu.is_some() {
            return Pointer::Arrow;
        }
        let in_body = row >= self.geo.hdr && row < self.geo.hdr + self.geo.body;
        let in_input = row >= self.geo.in_top && row <= self.geo.in_bot;
        if in_body || in_input { Pointer::Text } else { Pointer::Arrow }
    }

    /// The chat whose row (under the prompt) is at `row`.
    fn chat_at(&self, row: i32) -> Option<&Chat> {
        self.geo.chats.iter().find(|(y, _)| *y == row).map(|(_, c)| c)
    }

    /// A screen cell → (view line, column, inside the transcript).
    fn sel_hit(&self, row: i32, col: i32) -> (usize, i32, bool) {
        let r = row - self.geo.hdr;
        let inbody = r >= 0 && r < self.geo.body && !self.view.is_empty();
        let r = r.clamp(0, (self.geo.body - 1).max(0));
        let idx = (self.geo.first + r as usize).min(self.view.len().saturating_sub(1));
        (idx, col.max(0), inbody)
    }

    /// Its scrollbar as last drawn, in cells.
    pub fn bar(&self) -> Option<Bar> {
        self.geo.bar
    }

    /// The scrollbar dragged: `first` rows of the conversation above what's shown.
    pub fn scroll_to(&mut self, first: f32) {
        self.scroll = self.geo.most.saturating_sub(first.round().max(0.0) as usize);
        (self.frac, self.anchor, self.hold) = (0.0, None, 0);
    }

    /// The wheel scrolls the conversation (not a list over it).
    pub fn scrolls(&self) -> bool {
        self.overlay.is_none() && self.menu.is_none()
    }

    /// The conversation moved by `rows` (up positive; parts of a row too): false once it's at its
    /// end that way.
    pub fn scroll_by(&mut self, rows: f32) -> bool {
        let went;
        (self.scroll, self.frac, went) = crate::scroll::along(self.scroll, self.frac, rows, self.geo.most);
        (self.anchor, self.hold, self.hover_copy) = (None, 0, None);
        // (Its beginning may still be being laid out: more of it to come.)
        went || (self.stale && rows > 0.0)
    }

    /// How far past a whole row it is (0 to 1).
    pub fn between(&self) -> f32 {
        self.frac
    }

    /// Onto the nearest whole row.
    pub fn settle(&mut self) {
        self.scroll += usize::from(self.frac >= 0.5);
        self.frac = 0.0;
    }

    /// Between two rows: the conversation's own grid, how much higher it's drawn (in rows), and
    /// the window rows it's cut off at.
    pub fn sheet(&self) -> Option<(&Grid, f32, (i32, i32))> {
        let g = &self.geo;
        self.sheet.as_ref().map(|s| (s, g.shift, (g.hdr, g.hdr + g.body - 1)))
    }

    fn sel_word(&mut self, li: usize, col: i32, inbody: bool) {
        self.sel.on = false;
        if !inbody {
            return;
        }
        let Some(line) = self.view.get(li).and_then(|v| self.view_line(*v)) else { return };
        let mut cells: Vec<(i32, bool)> = Vec::new();
        let mut x = 0;
        for ch in line.text().chars() {
            let w = char_width(ch).max(1);
            cells.push((x, ch.is_alphanumeric() || ch == '_'));
            x += w;
        }
        let Some(i) = cells.iter().rposition(|(cx, _)| *cx <= col) else { return };
        if !cells[i].1 {
            return;
        }
        let (mut a, mut b) = (i, i);
        while a > 0 && cells[a - 1].1 {
            a -= 1;
        }
        while b + 1 < cells.len() && cells[b + 1].1 {
            b += 1;
        }
        let end = cells.get(b + 1).map_or(x, |c| c.0);
        self.sel = Selection { on: true, drag: false, a: (li, cells[a].0), c: (li, end) };
    }

    fn selection_text(&self) -> Option<String> {
        if !self.sel.on {
            return None;
        }
        let ((sl, sc), (el, ec)) = self.sel.ordered();
        let last = el.min(self.view.len().saturating_sub(1));
        if sl > last {
            return None;
        }
        let rows: Vec<Option<&markup::Line>> = (sl..=last).map(|li| self.view.get(li).and_then(|v| self.view_line(*v))).collect();
        let out = markup::copy_text(&rows, sc, if last == el { ec } else { i32::MAX });
        (!out.is_empty()).then_some(out)
    }

    fn input_click(&mut self, row: i32, col: i32) {
        let cells = input_cells(self.ed.text(), self.geo.lm, self.geo.cw);
        let want = row - self.geo.in_top + self.geo.in_v0;
        let mut best = self.ed.text().len();
        for &(b, r, x) in &cells {
            if (r == want && x >= col) || r > want {
                best = b;
                break;
            }
        }
        self.ed.set_cursor(best);
        self.menu = None;
    }

    // ----------------------------------------------------------------------------- submit ---

    /// Ctrl+G (Ctrl+X Ctrl+E): write the prompt in your own editor; it comes back when you close
    /// it. Again while it's out: stop waiting.
    fn external_editor(&mut self) {
        match &self.editing {
            Some(stop) => stop.store(true, std::sync::atomic::Ordering::Relaxed),
            None => {
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.editing = Some(stop.clone());
                self.status_line = Some("Editing the prompt in your editor (save and close it to come back; Ctrl+G stops waiting)".into());
                let text = self.ed.text().to_string();
                self.spawn_job(move || Job::Edited(crate::platform::edit_text(&text, &stop)));
            }
        }
    }

    /// Ctrl+S: what's typed put aside and the prompt cleared; on an empty prompt, what was put
    /// aside comes back. With both, they swap: nothing's lost.
    fn stash_swap(&mut self) {
        let here = (self.ed.text().to_string(), std::mem::take(&mut self.images));
        let empty = here.0.is_empty() && here.1.is_empty();
        let back = self.stash.take();
        if !empty {
            self.stash = Some(here);
            self.ed.clear();
            if back.is_none() {
                self.toast("Stashed: Ctrl+S on an empty prompt brings it back");
            }
        }
        if let Some((t, pics)) = back {
            self.ed.set(&t);
            self.images = pics;
            if !empty {
                self.toast("Stashed, and what was stashed before is back");
            }
        }
        self.menu = None;
    }

    /// Ctrl+Enter (Ctrl+X Ctrl+S): while Claude works, what's typed goes with what's waiting,
    /// right away (what Claude is writing stops); otherwise an ordinary send.
    fn send_now(&mut self, fx: &mut Fx) {
        if !self.s.busy {
            self.submit(fx);
            return;
        }
        if !self.ed.is_empty() || !self.images.is_empty() {
            self.submit(fx);
        }
        if !self.s.send_now() {
            self.toast("Nothing waiting to send now (Enter sends it for Claude's next step)");
        }
    }

    /// Ctrl+X Ctrl+K: the background agents stopped, on a second press within 3 seconds.
    fn stop_agents(&mut self) {
        let agents: Vec<String> = self.s.tasks.iter().filter(|t| t.kind.contains("agent")).map(|t| t.id.clone()).collect();
        let n = agents.len();
        let s = if n == 1 { "" } else { "s" };
        if n == 0 {
            self.kill_at = None;
            self.toast("No background agents running");
        } else if self.kill_at.take().is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            for id in &agents {
                self.s.stop_task(id);
            }
            self.note(Kind::Sys, format!("⎿ Stopping {n} background agent{s}…"));
        } else {
            self.kill_at = Some(Instant::now());
            self.toast(format!("Ctrl+X Ctrl+K again to stop {n} background agent{s}"));
        }
    }

    fn submit(&mut self, fx: &mut Fx) {
        let mut text = self.ed.take_submit();
        if text.starts_with('/') {
            let t = text.trim_end().len();
            text.truncate(t);
        }
        self.menu = None;
        self.scroll = 0;
        let first = text.split_whitespace().next().unwrap_or("");
        if text.trim().is_empty() && self.images.is_empty() {
            return;
        }
        if matches!(first, "/quit" | "/exit" | "quit" | "exit") {
            self.overlay = Some(Overlay::Quit { sel: 0 });
            return;
        }
        if let Some(a) = self.showing().filter(|_| self.sending.is_none() && !text.starts_with(['/', '!', '#'])) {
            let id = a.id.clone();
            if !self.images.is_empty() {
                self.toast("Pictures can't go to an agent");
                self.ed.set(&text);
            } else if !self.s.tell_agent(&id, &text) {
                self.note(Kind::Error, "no engine running (Ctrl+Shift+R restarts it)");
                self.show(None);
            }
            return;
        }
        // The rest is the conversation's, as is what comes of it. (/copy and /tasks aren't.)
        if !matches!(first, "/copy" | "/tasks" | "/bashes") {
            self.show(None);
        }
        if !text.starts_with('/')
            && !text.trim().is_empty()
            && let Some(m) = self.sending.take()
        {
            self.send_to(m.only, &m.dest, text.trim(), fx);
            return;
        }
        if let Some(cmd) = text.strip_prefix('!').filter(|c| !c.trim().is_empty()) {
            // One that asks for a password or takes the screen goes to the tab's terminal, at its
            // prompt; the rest run here, their output going with your next message.
            if crate::terminal::needs_terminal(cmd) {
                fx.to_terminal = Some(cmd.trim().to_string());
            } else {
                self.run_bang(cmd.trim().to_string());
            }
            return;
        }
        if let Some(note) = text.strip_prefix('#').filter(|c| !c.trim().is_empty()) {
            self.add_memory(note.trim());
            return;
        }
        if text.starts_with('/') && self.command(&text, fx) {
            return;
        }
        // Its conversation running in another program: nothing goes to it from here (the text
        // stays in the box). /fork makes this tab a copy to talk to.
        if self.s.elsewhere_now() {
            self.ed.set(&text);
            let w = self.s.watching.as_ref().map(|w| format!("{} (pid {})", w.what, w.pid)).unwrap_or_default();
            self.toast_for(format!("It's running {w}: shown here as it goes. /fork makes this tab a copy to talk to."), Duration::from_secs(6));
            return;
        }
        // Only the images still in the text (one whose placeholder was deleted isn't sent).
        let (text, images) = kept_images(&text, std::mem::take(&mut self.images));
        // Pending `!` output rides along with the message.
        let send = if self.bash_ctx.is_empty() { text.clone() } else { format!("{}{text}", std::mem::take(&mut self.bash_ctx)) };
        self.s.submit(&send, images);
        if send != text
            && let Some(b) = self.s.blocks.iter_mut().rev().find(|b| b.kind == Kind::User)
        {
            // Show what was typed; the model also got the command output.
            let extra = b.text.len().saturating_sub(send.len());
            let tail = b.text[b.text.len() - extra..].to_string();
            b.text = format!("{text}{tail}");
        }
    }

    /// A line as if typed here and Enter pressed (a macro's step), what you'd typed kept.
    pub fn run_line(&mut self, line: &str) -> Fx {
        let mut fx = Fx::default();
        // (It's for Claude, whichever agent's chat is shown.)
        self.show(None);
        let (kept, at) = (self.ed.text().to_string(), self.ed.cursor());
        let images = std::mem::take(&mut self.images);
        self.ed.set(line);
        self.submit(&mut fx);
        self.ed.set(&kept);
        self.ed.set_cursor(at.min(kept.len()));
        self.images = images;
        fx
    }

    /// `/files [what]`: files to look through, as show_files shows them. A folder or file found
    /// here (this tab's folder with nothing named) is shown at once, without asking Claude;
    /// anything else ("the invoices from March") is Claude's to find and show.
    /// /open: a file here to look at, found by name in this tab's folder (and those under it) or
    /// your home folder; `name:line` for a line in it.
    fn open_file(&mut self, arg: &str, fx: &mut Fx) {
        let arg = arg.trim().trim_matches(|c| c == '"' || c == '\'');
        if arg.is_empty() {
            self.note(Kind::Sys, "/open <file>: a file to look at (its name is enough; name:42 for line 42).");
            return;
        }
        let (name, line) = match arg.rsplit_once(':') {
            Some((p, n)) if !p.is_empty() && n.parse::<u32>().is_ok() => (p, n.parse().ok()),
            _ => (arg, None),
        };
        // Another computer's tab: its file there (the window reads it from there).
        if self.s.elsewhere() {
            fx.view = Some((self.there(name), line));
            return;
        }
        let found = match crate::browse::find(name, &self.s.cwd) {
            Some(p) if p.is_file() => Ok(p),
            Some(p) if p.is_dir() => {
                self.note(Kind::Sys, format!("{} is a folder: /files {name} looks through it.", tilde(&p)));
                return;
            }
            _ => crate::browse::find_below(name, &self.s.cwd),
        };
        match found {
            Ok(p) => fx.view = Some((p, line)),
            Err(v) if v.is_empty() => self.note(Kind::Sys, format!("No file called {name} in {} (or the folders under it) or your home folder.", tilde(&self.s.cwd))),
            Err(v) => {
                let list: Vec<String> = v.iter().take(6).map(|p| tilde(p)).collect();
                let more = if v.len() > 6 { format!(", and {} more", v.len() - 6) } else { String::new() };
                self.note(Kind::Sys, format!("More than one {name}: {}{more}. /open with more of its path picks one.", list.join(", ")));
            }
        }
    }

    /// A path typed in another computer's tab, as it is there: absolute and ~ as they are (~ is
    /// its home, made out there), anything else in the tab's folder; nothing: the folder.
    fn there(&self, arg: &str) -> PathBuf {
        let arg = arg.trim();
        if arg.is_empty() {
            self.s.cwd.clone()
        } else if arg.starts_with('/') || arg == "~" || arg.starts_with("~/") {
            PathBuf::from(arg)
        } else {
            self.s.cwd.join(arg)
        }
    }

    /// `/git [folder]`, `/diff [folder]`: the git page for the tab's folder, or one named (a path,
    /// or a name in this tab's folder or home, as /files finds them).
    fn git_page(&mut self, arg: &str, changes: bool, fx: &mut Fx) {
        let arg = arg.trim().trim_matches(|c| c == '"' || c == '\'');
        if arg.is_empty() {
            fx.git = Some((None, changes));
            return;
        }
        // Another computer's tab: that folder there.
        if self.s.elsewhere() {
            fx.git = Some((Some(self.there(arg)), changes));
            return;
        }
        match crate::browse::find(arg, &self.s.cwd) {
            Some(p) if p.is_dir() => fx.git = Some((Some(p), changes)),
            Some(p) => fx.git = Some((p.parent().map(Path::to_path_buf), changes)),
            None => self.note(Kind::Sys, format!("No folder called {arg} here or in your home folder. /git with its path (~/… or /…) opens it.")),
        }
    }

    pub fn show_files(&mut self, arg: &str) {
        let arg = arg.trim().trim_matches(|c| c == '"' || c == '\'');
        // Another computer's tab: its folder there, listed there.
        if let Some(ask) = self.s.away() {
            let path = self.there(arg);
            let away = crate::pics::Away::new(ask, self.wake.clone());
            let input = json!({ "paths": [path.to_string_lossy()] });
            let id = format!("crud-files-{}", self.s.blocks.len());
            let mut tool = Block::new(Kind::Tool, crate::thumbs::SHOW_TOOL);
            tool.tool = Some(crate::thumbs::SHOW_TOOL.into());
            tool.input = Some(input);
            tool.tool_use_id = Some(id.clone());
            let mut shown = Block::new(Kind::Result, "");
            shown.tool = Some(crate::thumbs::SHOW_TOOL.into());
            shown.tool_use_id = Some(id);
            shown.browse = Some(Box::new(crate::browse::Browse { dir: Some(Arc::from(path.as_path())), whole: true, away: Some(away), ..Default::default() }));
            crate::browse::go(&mut shown, &path);
            self.s.blocks.push(tool);
            self.s.blocks.push(shown);
            self.s.version += 1;
            self.scroll = 0;
            return;
        }
        let Some(path) = crate::browse::find(arg, &self.s.cwd) else {
            self.s.submit(&format!("Find {arg} and show it to me with the show_files tool. No need to describe what's there."), Vec::new());
            return;
        };
        let input = json!({ "paths": [path.to_string_lossy()] });
        let id = format!("crud-files-{}", self.s.blocks.len());
        let mut tool = Block::new(Kind::Tool, crate::thumbs::SHOW_TOOL);
        tool.tool = Some(crate::thumbs::SHOW_TOOL.into());
        tool.input = Some(input.clone());
        tool.tool_use_id = Some(id.clone());
        let mut shown = Block::new(Kind::Result, "");
        shown.tool = Some(crate::thumbs::SHOW_TOOL.into());
        shown.tool_use_id = Some(id);
        let (br, pics) = crate::browse::open(&input);
        (shown.pics, shown.browse) = (pics, Some(Box::new(br)));
        self.s.blocks.push(tool);
        self.s.blocks.push(shown);
        self.s.version += 1;
        self.scroll = 0;
    }

    fn run_bang(&mut self, cmd: String) {
        let mut tool = Block::new(Kind::Tool, "Bash");
        tool.tool = Some("Bash".into());
        tool.input = Some(json!({ "command": cmd }));
        self.s.blocks.push(tool);
        self.s.version += 1;
        self.scroll = 0;
        let (tx, rx) = channel();
        // On the tab's computer, in its folder and sandbox, like everything else the tab runs.
        let place = self.s.place();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let (ok, out) = place.bang(&cmd);
            let _ = tx.send(BashDone { cmd, out, ok });
            wake();
        });
        self.bash_jobs.push(rx);
    }

    fn bash_finished(&mut self, d: BashDone) {
        let mut out = d.out;
        if out.len() > 8000 {
            let mut cut = 7960;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n… (truncated)");
        }
        let shown = if out.trim().is_empty() { "(no output)".to_string() } else { out.trim_end().to_string() };
        let mut r = Block::new(Kind::Result, shown.clone());
        r.is_error = !d.ok;
        r.tool = Some("Bash".into());
        self.s.blocks.push(r);
        if self.bash_ctx.len() < 65_536 {
            self.bash_ctx.push_str(&format!("Output of running `{}`:\n{shown}\n\n", d.cmd));
        }
        self.note(Kind::Sys, "↳ included with your next message to Claude");
    }

    /// `#note`: a bullet appended to ./CLAUDE.md (the tab's folder, on its computer).
    fn add_memory(&mut self, note: &str) {
        let (place, note) = (self.s.place(), note.to_string());
        self.spawn_job(move || match place.memory(&note) {
            Ok(()) => Job::Said(Kind::Sys, format!("✎ added to ./CLAUDE.md: {note}")),
            Err(e) => Job::Said(Kind::Error, format!("✎ {e}")),
        });
    }

    // --------------------------------------------------------------------------- commands ---

    /// Crud-Code's own commands; false sends the line to the engine.
    fn command(&mut self, line: &str, fx: &mut Fx) -> bool {
        let line = line.trim();
        let (cmd, arg) = match line.split_once(char::is_whitespace) {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };
        match cmd {
            "/clear" => {
                // A transcript still being read isn't wanted any more.
                self.load_gen += 1;
                self.front = None;
                self.status_line = None;
                self.cache.clear();
                self.bash_ctx.clear();
                self.images.clear();
                self.sel = Selection::default();
                self.s.clear();
                self.note(Kind::Sys, "✦ started a fresh session");
            }
            "/resume" | "/sessions" | "/continue" => {
                let pick = (!arg.is_empty()).then(|| arg.to_string());
                let cont = cmd == "/continue";
                self.status_line = Some("Reading sessions".into());
                // A whole session id (a search's find, -r <id>): just that one, not the folder.
                let one = pick.clone().filter(|a| history::is_session_id(a));
                let place = self.s.place();
                self.spawn_job(move || match place.sessions(one.as_deref()) {
                    Ok(list) => Job::Listed { list, pick, cont, fork: false },
                    Err(e) => Job::Said(Kind::Error, format!("Its sessions couldn't be listed: {e}")),
                });
            }
            // The engine's, before the first message too, and while it starts (it reads it once it's up).
            "/rename" if self.engine_has("/rename") || (self.s.alive && self.s.init.is_none()) => {
                // (It's the later of the two, if --name's is still to be given.)
                self.pending_name = None;
                return false;
            }
            "/rename" => {
                if self.s.session_id.is_empty() {
                    self.note(Kind::Sys, "no active session yet — send a message first, then /rename <name>");
                } else if arg.is_empty() {
                    self.note(Kind::Sys, "usage: /rename <name>");
                } else {
                    let (place, name) = (self.s.place(), arg.trim().to_string());
                    self.spawn_job(move || match place.rename(&name) {
                        Ok(()) => Job::Renamed(name),
                        Err(e) => Job::Said(Kind::Error, e),
                    });
                }
            }
            "/copy" => match self.blocks().iter().rev().find(|b| b.kind == Kind::Assistant) {
                Some(b) if !b.text.is_empty() => {
                    let n = b.text.chars().count();
                    fx.copy = Some(b.text.clone());
                    self.toast(format!("✓ copied last response ({n} chars)"));
                }
                _ => self.note(Kind::Sys, "no response to copy yet"),
            },
            "/terminal" => match terminal_command(&self.s) {
                None => self.note(Kind::Sys, "There's no conversation to continue yet: send a message first."),
                Some(cmd) => {
                    let mut m = format!(
                        "Copied. Paste it in a terminal to continue this conversation there:\n  {cmd}\nClose this tab first, so the two don't both write to the conversation. (Claude Code's own `claude --resume` list leaves out conversations that apps like this one started, but resuming one by its id works.)"
                    );
                    if self.s.scratch && !self.s.kept {
                        m.push_str("\nThis is a scratch chat: /keep it first, or closing the tab deletes it.");
                    }
                    fx.copy = Some(cmd);
                    self.note(Kind::Sys, m);
                }
            },
            "/branch" | "/fork" => {
                let id = self.s.session_id.clone();
                if self.s.branch() {
                    self.note(Kind::Sys, format!("✦ branched from {} — continuing in a new session", &id[..id.len().min(8)]));
                } else {
                    self.note(Kind::Sys, "no active session to branch from yet");
                }
            }
            "/model" => {
                let models: Vec<(String, String)> = self.s.init.as_ref().map(|r| r.models.iter().map(|m| (m.value.clone(), m.display.clone())).collect()).unwrap_or_default();
                if !arg.is_empty() {
                    if models.iter().any(|(v, _)| v == arg) || arg.starts_with("claude-") {
                        self.s.set_model(arg);
                    } else {
                        let names: Vec<&str> = models.iter().map(|(v, _)| v.as_str()).collect();
                        self.note(Kind::Sys, format!("unknown model '{arg}' (try: {})", names.join(" ")));
                    }
                } else if models.is_empty() {
                    self.note(Kind::Sys, "the engine hasn't listed its models yet");
                } else {
                    let current = self.s.opts.model.clone().unwrap_or_else(|| "default".into());
                    let sel = models.iter().position(|(v, _)| *v == current).unwrap_or(0);
                    let descs: Vec<String> = self.s.init.as_ref().map(|r| r.models.iter().map(|m| m.description.clone()).collect()).unwrap_or_default();
                    let items = models.iter().zip(descs).map(|((v, d), desc)| (format!("{d:<24} {desc}"), v.clone())).collect();
                    self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Model, title: "model".into(), items, sel });
                }
            }
            "/effort" => {
                let levels = self.effort_levels();
                if !arg.is_empty() {
                    if levels.iter().any(|l| l == arg) {
                        self.s.set_effort(arg);
                    } else {
                        self.note(Kind::Sys, format!("unknown effort '{arg}' ({})", levels.join(" ")));
                    }
                } else if levels.is_empty() {
                    self.note(Kind::Sys, "this model has no effort levels");
                } else {
                    let sel = self.s.opts.effort.as_ref().and_then(|e| levels.iter().position(|l| l == e)).unwrap_or(0);
                    let items = levels.iter().map(|l| (l.clone(), l.clone())).collect();
                    self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Effort, title: "effort".into(), items, sel });
                }
            }
            "/worktree" | "/worktrees" => {
                let words: Vec<&str> = arg.split_whitespace().collect();
                match words.as_slice() {
                    [] if cmd == "/worktrees" => self.list_worktrees(),
                    ["list"] | ["ls"] => self.list_worktrees(),
                    ["remove" | "rm", name] => fx.worktree_remove = Some((name.to_string(), false)),
                    ["remove" | "rm", name, "--force"] | ["remove" | "rm", "--force", name] => fx.worktree_remove = Some((name.to_string(), true)),
                    [] => fx.worktree = Some(String::new()),
                    [name] => fx.worktree = Some(name.to_string()),
                    _ => self.note(Kind::Sys, "/worktree [name] opens a tab in a worktree · /worktree list · /worktree remove <name> [--force]"),
                }
            }
            "/retry" => {
                let last = self.s.blocks.iter().rev().find(|b| b.kind == Kind::User && !b.queued);
                match last.map(|b| (b.uuid.clone(), b.text.clone())) {
                    None => self.note(Kind::Sys, "There's no reply to try again yet."),
                    Some((None, _)) => self.note(Kind::Sys, "The last prompt can't be tried again here (it came from elsewhere, or from before that was possible)."),
                    Some(_) if self.s.busy => self.note(Kind::Sys, "Stop the turn first (Esc), then /retry."),
                    Some((Some(uuid), text)) => {
                        self.s.rewind_preview(&uuid);
                        self.rewind_to = Some((uuid, text));
                        self.overlay = Some(Overlay::Choice { kind: ChoiceKind::RetryHow, title: "try Claude's last reply again".into(), items: self.retry_items(), sel: 0 });
                    }
                }
            }
            "/rewind" => {
                // Each earlier prompt; its value is its message id ("text:…" when it has none).
                let h: Vec<(String, String)> =
                    self.s.blocks.iter().filter(|b| b.kind == Kind::User && !b.queued).map(|b| (b.text.clone(), b.uuid.clone().unwrap_or_else(|| format!("text:{}", b.text)))).collect();
                if h.is_empty() {
                    self.note(Kind::Sys, "nothing to rewind to yet");
                } else {
                    let items = h.into_iter().rev().take(50).collect();
                    self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Rewind, title: "rewind to before which prompt?".into(), items, sel: 0 });
                }
            }
            "/mcp" if !arg.is_empty() => self.mcp_cli(arg),
            "/mcp" if self.s.alive => self.s.mcp_panel(),
            "/mcp" => {
                let mut m = String::from("MCP servers");
                let servers = self.s.mcp_servers.as_array().cloned().unwrap_or_default();
                for sv in &servers {
                    let name = sv.get("name").and_then(Value::as_str).unwrap_or("?");
                    let st = sv.get("status").and_then(Value::as_str).unwrap_or("");
                    m.push_str(&format!("\n  • {name}{}{st}", if st.is_empty() { "" } else { " — " }));
                }
                if servers.is_empty() {
                    m.push_str(&format!("\n  (none configured — add via {}/settings.json or .mcp.json; the list fills in after the first message)", tilde(&self.s.account.dir())));
                }
                self.note(Kind::Sys, m);
            }
            "/agents" => {
                let mut m = String::from("Agents");
                let agents = self.s.init.as_ref().map(|r| r.agents.clone()).unwrap_or_default();
                for (n, d) in &agents {
                    m.push_str(&format!("\n  • {n}{}{}", if d.is_empty() { "" } else { " — " }, d.lines().next().unwrap_or("")));
                }
                if agents.is_empty() {
                    m.push_str("\n  (no custom agents — subagents still run via the Task tool)");
                }
                self.note(Kind::Sys, m);
            }
            "/status" => self.s.show_status(),
            "/logout" => {
                let name = self.s.account.name.clone();
                let items = vec![(format!("Log out {name}"), "yes".to_string()), ("Cancel".to_string(), "no".to_string())];
                let title = format!("log {name} out of Claude Code? Every tab on it stops working until you log in again");
                self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Logout, title, items, sel: 1 });
            }
            "/login" => {
                let a = &self.s.account;
                let away = self.s.remote_name.clone().filter(|_| self.s.elsewhere());
                let mut m = match &away {
                    Some(on) => format!("Account: {} on {on}", a.name),
                    None => format!("Account: {}  ({})", a.name, tilde(&a.dir())),
                };
                match self.s.init.as_ref().map(|r| &r.account) {
                    Some(acc) if !acc.plan.is_empty() || !acc.email.is_empty() => {
                        m.push_str(&format!("\n  logged in as {}", if acc.email.is_empty() { "?" } else { &acc.email }));
                        if !acc.plan.is_empty() {
                            m.push_str(&format!(" · {}", acc.plan));
                        }
                        if !acc.organization.is_empty() {
                            m.push_str(&format!(" · {}", acc.organization));
                        }
                    }
                    _ => m.push_str("\n  not logged in (or the engine hasn't said yet)"),
                }
                let dir = a.config_dir.as_ref().filter(|_| away.is_none()).map(|d| format!("CLAUDE_CONFIG_DIR={} ", tilde(d))).unwrap_or_default();
                let term = if away.is_some() { "this tab's terminal" } else { "a terminal" };
                m.push_str(&format!("\n  to log in: run `{dir}claude auth login` in {term}, then Ctrl+Shift+R here"));
                self.note(Kind::Sys, m);
            }
            "/vim" => {
                let on = !self.ed.vim;
                self.ed.set_vim(on);
                self.note(Kind::Sys, if self.ed.vim { "✦ vim mode ON — esc → normal, i/a/o → insert" } else { "✦ vim mode OFF" });
            }
            "/usage" | "/stats" => self.s.show_usage(),
            "/context" if arg.is_empty() => self.s.show_context(),
            "/context" => match parse_tokens(arg) {
                Ok(limit) => {
                    self.s.set_context_limit(limit);
                    let text = match limit {
                        None => "✦ context limit → the account's own (the engine compacts where it always does)".to_string(),
                        Some(n) if n >= 100_000 => format!("✦ context limit → {}: the engine compacts the conversation before it gets there", fmt_k(n as f64)),
                        Some(n) => format!("✦ context limit → {}: the engine can't compact under 100k by itself, so you'll be told when it's passed, to /compact", fmt_k(n as f64)),
                    };
                    self.note(Kind::Sys, text);
                }
                Err(e) => self.note(Kind::Sys, e),
            },
            "/add-dir" => {
                if arg.is_empty() {
                    if self.s.opts.add_dirs.is_empty() {
                        self.note(Kind::Sys, "Claude works in this tab's folder only. /add-dir <folder> adds another.");
                    } else {
                        let list: Vec<String> = self.s.opts.add_dirs.iter().map(|d| tilde(std::path::Path::new(d))).collect();
                        self.note(Kind::Sys, format!("Besides this tab's folder, Claude works in: {}", list.join(", ")));
                    }
                } else {
                    fx.add_dir = Some(arg.to_string());
                }
            }
            "/files" => self.show_files(arg),
            "/open" => self.open_file(arg, fx),
            "/crud" => {
                if !arg.is_empty() {
                    fx.crud = Some(arg.to_string());
                } else if self.macros.is_empty() {
                    self.note(Kind::Sys, "No macros yet: Settings › Macros makes them.");
                } else {
                    let list: Vec<String> = self.macros.iter().map(|(n, d)| format!("  {n}: {d}")).collect();
                    self.note(Kind::Sys, format!("/crud <name> [args] runs one:\n{}", list.join("\n")));
                }
            }
            "/check" => {
                // Kept for the folder, on the computer the tab runs on.
                let computer = self.s.remote_name.clone().filter(|_| self.s.elsewhere()).unwrap_or_default();
                let cmd = if arg.is_empty() {
                    crate::checks::get(&computer, &self.s.cwd)
                } else {
                    crate::checks::set(&computer, &self.s.cwd, arg);
                    Some(arg.to_string())
                };
                match cmd {
                    Some(c) => {
                        self.s.check_here(&c);
                        self.scroll = 0;
                    }
                    None => self.note(Kind::Sys, "/check <command> runs this folder's checks (cargo test, make check, npm test, a script…), and /check runs it again."),
                }
            }
            // As wide as the conversation (its grid's, before anything's laid out), less the panel's edges.
            "/man" => match crate::manpage::asked(arg, self.sl_size.map_or(0, |s| s.0).max(self.laid_w) - 10) {
                Some(args) => {
                    self.s.show_here(crate::manpage::TOOL, args);
                    self.scroll = 0;
                }
                None => self.note(Kind::Sys, "/man <page> shows a man page here: printf, 3 printf, systemd.unit."),
            },
            "/map" => {
                let names: Vec<&str> = arg.split_whitespace().collect();
                self.s.show_here(crate::codemap::MAP_COMMAND, json!({"names": names}));
                self.scroll = 0;
            }
            "/ps" | "/system" | "/net" | "/pkg" => {
                if let Some((name, args)) = panel_command(cmd, arg) {
                    self.s.show_here(name, args);
                    self.scroll = 0;
                }
            }
            "/keep" => {
                if !self.s.scratch {
                    self.note(Kind::Sys, "This conversation is already kept, like every one that isn't a scratch chat.");
                } else {
                    // Its name: as given, else the session's own (/rename), else what it had when
                    // kept before, else a short one: scratch-N.
                    let name: String = if !arg.is_empty() {
                        arg.to_string()
                    } else if let Some(n) = self.s.name.clone().filter(|n| !n.trim().is_empty()) {
                        n
                    } else if let Some(n) = self.s.scratch_name.clone().filter(|_| self.s.kept) {
                        n
                    } else if let Some(t) = self.s.topic.clone() {
                        t
                    } else {
                        crate::scratch::next_name()
                    };
                    let name = if name.chars().count() > 60 { format!("{}…", name.chars().take(59).collect::<String>()) } else { name };
                    let was = self.s.kept;
                    self.s.kept = true;
                    self.s.scratch_name = Some(name.clone());
                    if !arg.is_empty() {
                        self.s.name = Some(name.clone());
                    }
                    match self.s.link() {
                        // A host's tab: kept where it runs.
                        Some(l) => l.keep(&name, !arg.is_empty()),
                        None => {
                            crate::scratch::keep(&self.s.cwd, &name);
                            if !self.s.session_id.is_empty() {
                                let _ = history::set_name(&self.s.account, &self.s.cwd, &self.s.session_id.clone(), &name);
                            }
                        }
                    }
                    self.note(Kind::Sys, if was { format!("✓ Renamed it “{name}”.") } else { format!("✓ Kept as “{name}”. It's in the launcher's list to come back to.") });
                }
            }
            "/remote-control" | "/rc" => {
                let available = self.s.init.as_ref().map(|r| r.remote_available);
                let r = &self.s.remote;
                match (arg, r.on) {
                    ("off", false) => self.note(Kind::Sys, "Remote Control is already off for this tab."),
                    ("off", true) => self.s.set_remote(false),
                    ("" | "on", true) => {
                        let state = if r.state == "connected" { "connected".to_string() } else if r.state.is_empty() { "connecting".to_string() } else { r.state.clone() };
                        let link = r.url.as_deref().map(|u| format!("\n\nThis tab on claude.ai: {u}")).unwrap_or_default();
                        self.note(Kind::Sys, format!("⇱ Remote Control is on ({state}). `/remote-control off` stops it.{link}"));
                    }
                    ("" | "on", false) if available == Some(false) => self.note(
                        Kind::Error,
                        "Remote Control isn't available on this account. It needs a claude.ai sign-in (not an API key), and on a Team or Enterprise plan an Owner has to allow it.",
                    ),
                    ("" | "on", false) => self.s.set_remote(true),
                    _ => self.note(Kind::Sys, "/remote-control turns Remote Control on (or off: /remote-control off). With it on, this tab is in the Claude app and on claude.ai/code, and Claude here can message your sessions on other devices."),
                }
            }
            "/crud-control" => match arg {
                "" | "on" => fx.crud_control = Some(true),
                "off" => fx.crud_control = Some(false),
                _ => self.note(Kind::Sys, "/crud-control runs this tab on this computer's host (/crud-control off: back here)."),
            },
            "/btw" => {
                if arg.is_empty() {
                    self.note(Kind::Sys, "/btw <question>: a quick question about the conversation so far. Claude answers here, and neither the question nor the answer joins the conversation.");
                } else {
                    self.s.side_question(arg);
                }
            }
            "/tasks" | "/bashes" => {
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
                // Agents' chats to go to, too: of those Claude waits for, and of those that ended
                // (the latest first).
                let views = self.s.agent_views;
                let mut agents: Vec<&Agent> = self.s.agents.list.iter().filter(|a| views && !self.s.tasks.iter().any(|t| t.id == a.id)).collect();
                agents.sort_by_key(|a| std::cmp::Reverse(a.ended.unwrap_or(i64::MAX)));
                if self.s.tasks.is_empty() && agents.is_empty() {
                    self.note(Kind::Sys, "Nothing is running in the background.");
                } else {
                    let mut items: Vec<(String, String)> = self
                        .s
                        .tasks
                        .iter()
                        .map(|t| {
                            let kind = match t.kind.as_str() {
                                "local_bash" => "shell",
                                "local_agent" => "agent",
                                k => k,
                            };
                            let age = if t.started > 0 { format!(" · {}", crate::session::human_secs((now - t.started) as f64 / 1000.0)) } else { String::new() };
                            (format!("{} · {kind}{age}", t.description), t.id.clone())
                        })
                        .collect();
                    items.extend(agents.iter().map(|a| {
                        let state = if a.state == State::Running { String::new() } else { format!(" · {}", a.state.word()) };
                        (format!("{} · agent{state} · {}", a.name(), crate::session::human_secs(a.millis(now) as f64 / 1000.0)), a.id.clone())
                    }));
                    let title = if views { "tasks · enter: an agent's chat, or a command's output so far · del: stop" } else { "background tasks · enter: output so far · del: stop" };
                    self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Tasks, title: title.into(), items, sel: 0 });
                }
            }
            "/cost" => {
                let s = (self.s.duration_ms / 1000.0) as u64;
                let turns = self.turn_number();
                self.note(
                    Kind::Sys,
                    format!(
                        "This session\n  duration: {}m {:02}s (wall)\n  context:  {} tokens\n  turns:    {turns}\nOn a plan, messages have no price of their own: /usage shows how much of the plan is used.",
                        s / 60,
                        s % 60,
                        fmt_k(self.s.context_tokens as f64)
                    ),
                );
            }
            // The git page: the history, or first the changes not committed.
            "/diff" => self.git_page(arg, true, fx),
            "/git" => self.git_page(arg, false, fx),
            "/export" => {
                let name = history::export_file_name();
                let md = history::export_markdown_with(&self.s.blocks, &self.s.model, &self.s.session_id);
                let place = self.s.place();
                self.spawn_job(move || match place.export(&name, &md) {
                    Ok(()) => Job::Said(Kind::Sys, format!("✦ exported to ./{name}")),
                    Err(e) => Job::Said(Kind::Error, e),
                });
            }
            "/plan" => {
                self.s.set_mode("plan");
                self.note(Kind::Sys, "✦ plan mode on — Claude proposes a plan before editing (shift+tab cycles modes)");
            }
            "/memory" => self.s.show_memory(),
            "/help" => self.note(Kind::Sys, HELP),
            "/keybindings" => {
                fx.keys = true;
                self.note(Kind::Sys, "These are Crud-Code's own keys (F1 or Ctrl+/ shows them anywhere). Claude Code's keybindings.json is for the claude terminal app; Crud-Code doesn't read it.");
            }
            "/theme" => fx.settings_at = Some("appearance"),
            "/hooks" | "/permissions" if self.s.elsewhere() => {
                // Its account's settings.json there, open in the editor here, saved there.
                fx.edit_there = Some(if cmd == "/hooks" { "hooks" } else { "permissions" });
                let what = if cmd == "/hooks" { "Hooks" } else { "Permission rules" };
                let on = self.s.remote_name.clone().unwrap_or_default();
                self.note(Kind::Sys, format!("{what} for every project on {} on {on} are in its settings.json there, open in the editor (it checks them with Claude Code as you type). A project's own are in its .claude/settings.json and .claude/settings.local.json.", self.s.account.name));
            }
            "/hooks" | "/permissions" => {
                fx.edit = Some(self.s.account.dir().join("settings.json"));
                fx.edit_at = Some(if cmd == "/hooks" { "hooks" } else { "permissions" });
                let what = if cmd == "/hooks" { "Hooks" } else { "Permission rules" };
                self.note(Kind::Sys, format!("{what} for every project on {} are in its settings.json, open in the editor (it checks them with Claude Code as you type). A project's own are in its .claude/settings.json and .claude/settings.local.json.", self.s.account.name));
            }
            "/release-notes" => self.release_notes(),
            "/statusline" => {
                // The CLI's own /statusline: its statusline-setup agent writes the script and the
                // setting (that agent is there under -p too, probed). The line shows under the
                // input box once the turn ends and the settings are read again.
                let ask = if arg.is_empty() { "Configure my statusLine from my shell PS1 configuration" } else { arg };
                let prompt = format!("Create an Agent with subagent_type \"statusline-setup\" and the prompt \"{}\"", ask.replace('"', "\\\""));
                self.s.submit(&prompt, Vec::new());
                if let Some(b) = self.s.blocks.iter_mut().rev().find(|b| b.kind == Kind::User) {
                    b.text = line.to_string();
                }
            }
            "/send" => {
                // `/send @who message`: @who narrows where (an account, work/personal, a tab number).
                let (only, msg) = match arg.strip_prefix('@') {
                    Some(rest) => {
                        let (who, msg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                        (Some(who.to_string()).filter(|w| !w.is_empty()), msg.trim())
                    }
                    None => (None, arg),
                };
                if msg.is_empty() {
                    // Send mode; main checks there's somewhere to send and says where.
                    self.sending = Some(SendMode { only: only.clone(), dest: String::new(), work: only.as_deref() == Some("work") });
                    fx.send = Some((only, String::new()));
                } else {
                    self.send_to(only, "", msg, fx);
                }
            }
            // /config key=value is the engine's; bare /config (and /settings) is the page.
            "/config" | "/settings" if arg.is_empty() => fx.settings = true,
            c if NOT_HOSTED.contains(&c) && !self.engine_has(c) => {
                self.note(Kind::Sys, format!("{c} is an interactive screen of the official CLI — run `claude` in a terminal for it, or edit {}/settings.json", tilde(&self.s.account.dir())));
            }
            c if self.s.init.is_some() && !self.engine_has(c) => {
                self.note(Kind::Sys, format!("unknown command {c} (type / to see them all)"));
            }
            _ => return false,
        }
        true
    }

    /// /memory's list, from the engine's own count: what loads, from where, and its cost.
    /// Ask git how this tab's worktree stands (for the header).
    fn refresh_worktree(&mut self) {
        let Some(w) = self.s.worktree.clone() else { return };
        self.spawn_job(move || {
            // A new tab's engine is still making it: give it a few seconds.
            for _ in 0..40 {
                if w.path.join(".git").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Job::Worktree(crate::worktree::describe(&w, crate::worktree::state(&w)))
        });
    }

    /// /worktree: this repository's worktrees (Claude Code's), and how each stands.
    fn list_worktrees(&mut self) {
        let place = self.s.place();
        self.spawn_job(move || match place.worktrees() {
            Ok(m) => Job::Worktrees(m),
            Err(e) => Job::Said(Kind::Error, e),
        });
    }

    /// An MCP server's status, as the engine last said ("connected", "failed", "disabled", …).
    fn mcp_status(&self, name: &str) -> String {
        let list = self.s.mcp_servers.as_array().cloned().unwrap_or_default();
        list.iter().find(|s| s.get("name").and_then(Value::as_str) == Some(name)).and_then(|s| s.get("status")).and_then(Value::as_str).unwrap_or("").to_string()
    }

    /// Space (or Del) in /mcp: the highlighted server off, or on again.
    fn mcp_toggle_sel(&mut self) {
        let Some(Overlay::Choice { items, sel, .. }) = &self.overlay else { return };
        let Some((_, name)) = items.get(*sel).cloned() else { return };
        self.overlay = None;
        let off = self.mcp_status(&name) == "disabled";
        self.s.mcp_toggle(&name, off);
    }

    fn open_mcp_list(&mut self) {
        let list = self.s.mcp_servers.as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            self.note(Kind::Sys, "No MCP servers here. Add one with /mcp add <name> <command or URL> (Claude Code's `claude mcp add`; /mcp add --help shows how), or in this folder's .mcp.json.");
            return;
        }
        let items: Vec<(String, String)> = list
            .iter()
            .filter_map(|s| {
                let name = s.get("name").and_then(Value::as_str)?;
                let status = s.get("status").and_then(Value::as_str).unwrap_or("");
                let state = match status {
                    "connected" => "connected".to_string(),
                    "disabled" => "off".to_string(),
                    "pending" => "connecting…".to_string(),
                    "needs-auth" => "needs signing in".to_string(),
                    "failed" => format!("failed: {}", s.get("error").and_then(Value::as_str).unwrap_or("")),
                    other => other.to_string(),
                };
                let (state, error) = match state.split_once(": ") {
                    Some((st, e)) if !e.is_empty() => (st.to_string(), format!(" · {e}")),
                    _ => (state.trim_end_matches(": ").to_string(), String::new()),
                };
                let tools = s.get("tools").and_then(Value::as_array).map(|t| format!(" · {} tool{}", t.len(), if t.len() == 1 { "" } else { "s" })).unwrap_or_default();
                let scope = match s.get("scope").and_then(Value::as_str).unwrap_or("") {
                    _ if name == crate::session::HANDOFF_SERVER => " · Crud-Code's own (showing files, handoffs to work)",
                    "project" => " · this folder's .mcp.json",
                    "local" => " · yours, this folder",
                    "user" => " · every folder",
                    "claudeai" => " · claude.ai connector",
                    "dynamic" => " · this tab",
                    _ => "",
                };
                Some((format!("{name:<20} {state}{tools}{scope}{error}"), name.to_string()))
            })
            .collect();
        let title = "MCP servers · enter: reconnect (or sign in, or turn on) · space: turn on/off".to_string();
        self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Mcp, title, items, sel: 0 });
    }

    /// `/mcp <subcommand> …`: Claude Code's own `claude mcp`, run as this tab's engine runs (its
    /// account, folder and sandbox).
    fn mcp_cli(&mut self, arg: &str) {
        let args = match split_args(arg) {
            Ok(a) => a,
            Err(e) => return self.note(Kind::Error, e),
        };
        let sub = args.first().cloned().unwrap_or_default();
        let changes = matches!(sub.as_str(), "add" | "add-json" | "remove" | "reset-project-choices") && !args.iter().any(|a| a == "--help" || a == "-h");
        if !matches!(sub.as_str(), "add" | "add-json" | "remove" | "get" | "list" | "reset-project-choices" | "logout") {
            return self.note(
                Kind::Sys,
                "/mcp add|add-json|remove|get|list|logout|reset-project-choices … runs Claude Code's `claude mcp`; /mcp alone shows the servers. (To sign in to a server, pick it in /mcp.)",
            );
        }
        self.note(Kind::Sys, format!("⎿ claude mcp {arg}"));
        let place = self.s.place();
        self.spawn_job(move || {
            let (ok, out) = place.mcp(&args);
            Job::Mcp(sub, changes, ok, out)
        });
    }

    fn open_memory_list(&mut self) {
        let files = self.s.context_detail.as_ref().and_then(|b| b.get("memoryFiles")).and_then(Value::as_array).cloned().unwrap_or_default();
        if files.is_empty() {
            self.note(Kind::Sys, "No memory files load in this tab. ./CLAUDE.md gives Claude this project's instructions (/init writes one); #note adds a line to it.");
            return;
        }
        let mut total = 0.0;
        let items: Vec<(String, String)> = files
            .iter()
            .filter_map(|f| {
                let path = f.get("path").and_then(Value::as_str)?;
                let tokens = f.get("tokens").and_then(Value::as_f64).unwrap_or(0.0);
                total += tokens;
                let kind = match f.get("type").and_then(Value::as_str).unwrap_or("") {
                    "User" => "every project".to_string(),
                    "Project" => "project".to_string(),
                    "Local" => "yours, here".to_string(),
                    "AutoMem" => "auto memory".to_string(),
                    "Managed" => "your admin's".to_string(),
                    other => other.to_lowercase(),
                };
                let shown = crate::session::shown_path(Path::new(path), &self.s.cwd);
                Some((format!("{kind:<14}{:>7}  {shown}", fmt_k(tokens)), path.to_string()))
            })
            .collect();
        let title = format!("memory Claude reads with every message · {} tokens", fmt_k(total));
        self.overlay = Some(Overlay::Choice { kind: ChoiceKind::Memory, title, items, sel: 0 });
    }

    fn engine_has(&self, cmd: &str) -> bool {
        let name = cmd.trim_start_matches('/');
        self.s.init.as_ref().is_some_and(|r| r.commands.iter().any(|(n, _)| n == name))
    }

    fn effort_levels(&self) -> Vec<String> {
        let Some(r) = &self.s.init else { return Vec::new() };
        let want = self.s.opts.model.clone().unwrap_or_else(|| "default".into());
        r.models.iter().find(|m| m.value == want).or_else(|| r.models.iter().find(|m| m.resolved == self.s.model)).map(|m| m.efforts.clone()).unwrap_or_default()
    }

    /// The choice made, and what it asks of the window (a file to open, a branch to start).
    fn choice_into(&mut self, fx: &mut Fx) {
        fx.edit = self.choice_apply();
        fx.branch = self.branch_req.take();
    }

    /// The choice made; a file to open in the editor, if that's what it was.
    fn choice_apply(&mut self) -> Option<std::path::PathBuf> {
        let Some(Overlay::Choice { kind, items, sel, .. }) = self.overlay.take() else { return None };
        let (_, value) = items.get(sel).cloned()?;
        match kind {
            ChoiceKind::Model => self.s.set_model(&value),
            ChoiceKind::Effort => self.s.set_effort(&value),
            ChoiceKind::Rewind => {
                let label = items.get(sel).map(|(l, _)| l.clone()).unwrap_or_default();
                if let Some(text) = value.strip_prefix("text:") {
                    // From before message ids were kept: only its text comes back.
                    self.ed.set(text);
                    self.menu = None;
                    self.note(Kind::Sys, "That prompt is from before rewinding was possible here: its text is back in the box, but Claude still sees the conversation.");
                } else if self.s.busy {
                    self.note(Kind::Sys, "Stop the turn first (Esc), then rewind.");
                } else {
                    self.s.rewind_preview(&value);
                    self.rewind_to = Some((value, label.clone()));
                    let one: String = label.lines().next().unwrap_or("").chars().take(60).collect();
                    self.overlay = Some(Overlay::Choice { kind: ChoiceKind::RewindHow, title: format!("rewind to before “{one}”"), items: self.rewind_items(), sel: 0 });
                }
            }
            ChoiceKind::Tasks if self.s.agent_views && self.s.agents.get(&value).is_some() => {
                self.show(Some(&value));
                return None;
            }
            // (Claude Code gives a command's output, not an agent's.)
            ChoiceKind::Tasks if self.s.tasks.iter().any(|t| t.id == value && t.kind.ends_with("agent")) => {
                self.note(Kind::Sys, "What an agent does can have a chat of its own, to open from here: turn on “Agents in chats of their own” in Settings › Behaviour.");
            }
            // It comes as a note, in the main chat.
            ChoiceKind::Tasks => {
                self.show(None);
                self.s.task_output(&value);
            }
            ChoiceKind::Mcp => match self.mcp_status(&value).as_str() {
                "needs-auth" => self.s.mcp_auth(&value),
                "disabled" => self.s.mcp_toggle(&value, true),
                _ => self.s.mcp_reconnect(&value),
            },
            ChoiceKind::Memory => return Some(std::path::PathBuf::from(value)),
            ChoiceKind::Logout if value == "yes" => self.logout(),
            ChoiceKind::Logout => {}
            ChoiceKind::RewindHow => {
                if let Some((uuid, label)) = self.rewind_to.take() {
                    match value.as_str() {
                        "both" => self.s.rewind(&uuid, true, true),
                        "conv" => self.s.rewind(&uuid, true, false),
                        "code" => self.s.rewind(&uuid, false, true),
                        "branch" => self.branch_req = Some((uuid, label)),
                        _ => {}
                    }
                }
            }
            ChoiceKind::RetryHow => {
                if let Some((uuid, _)) = self.rewind_to.take() {
                    match value.as_str() {
                        "both" => self.s.retry(&uuid, true),
                        "conv" => self.s.retry(&uuid, false),
                        _ => {}
                    }
                }
            }
        }
        self.scroll = 0;
        None
    }

    /// /logout, confirmed: the official `claude auth logout`, on this account's config folder.
    fn logout(&mut self) {
        let place = self.s.place();
        self.spawn_job(move || {
            let (ok, out) = place.logout();
            Job::LoggedOut(ok, out)
        });
    }

    /// /release-notes: Claude Code's own notes, from the copy it keeps (cache/changelog.md): the
    /// version this tab runs, and which newer ones are out.
    fn release_notes(&mut self) {
        let (place, account) = (self.s.place(), self.s.account.name.clone());
        let running = self.s.init.as_ref().map(|r| r.version.clone()).unwrap_or_default();
        self.spawn_job(move || match place.release_notes() {
            Some(text) => Job::Said(Kind::Sys, release_notes_for(&text, &running)),
            None => Job::Said(
                Kind::Sys,
                format!("Claude Code hasn't saved its release notes for {account} yet (they appear once it updates). They're also at https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md"),
            ),
        });
    }

    /// Rewind's choices, with what putting the files back would do once the engine has said.
    fn rewind_items(&self) -> Vec<(String, String)> {
        let info = self.s.rewind_info.as_ref().filter(|i| self.rewind_to.as_ref().is_some_and(|(u, _)| *u == i.uuid));
        let files = match info {
            Some(i) if i.problem.is_some() => format!(" · the files can't go back: {}", i.problem.as_deref().unwrap_or("")),
            Some(i) => match &i.files {
                None => " · checking the files…".to_string(),
                Some(f) if f.is_empty() => " · no files changed since".to_string(),
                Some(f) => format!(" · {} file{} (+{} −{})", f.len(), if f.len() == 1 { "" } else { "s" }, i.insertions, i.deletions),
            },
            None => " · checking the files…".to_string(),
        };
        vec![
            (format!("The conversation and the code{files}"), "both".into()),
            ("The conversation only (the files stay as they are)".into(), "conv".into()),
            (format!("The code only{files}"), "code".into()),
            ("A new tab from before it (this one stays as it is; the files aren't touched)".into(), "branch".into()),
            ("Never mind".into(), String::new()),
        ]
    }

    /// /retry's choices: with what the reply changed in the files, once the engine says.
    fn retry_items(&self) -> Vec<(String, String)> {
        let info = self.s.rewind_info.as_ref().filter(|i| self.rewind_to.as_ref().is_some_and(|(u, _)| *u == i.uuid));
        match info.map(|i| (&i.files, &i.problem, i.insertions, i.deletions)) {
            Some((Some(f), None, _, _)) if f.is_empty() => vec![("Try again (it didn't change any files)".into(), "conv".into()), ("Never mind".into(), String::new())],
            Some((Some(f), None, ins, del)) => vec![
                (format!("Undo what it changed in the files first · {} file{} (+{ins} −{del})", f.len(), if f.len() == 1 { "" } else { "s" }), "both".into()),
                ("Keep the files as they are".into(), "conv".into()),
                ("Never mind".into(), String::new()),
            ],
            Some((_, Some(p), _, _)) => vec![(format!("Try again (the files can't go back: {p})"), "conv".into()), ("Never mind".into(), String::new())],
            _ => vec![
                ("Undo what it changed in the files first · checking the files…".into(), "both".into()),
                ("Keep the files as they are".into(), "conv".into()),
                ("Never mind".into(), String::new()),
            ],
        }
    }

    fn resume_pick(&mut self, idx: usize, fork: bool) {
        let Some(Overlay::Resume { list, .. }) = self.overlay.take() else { return };
        let Some(st) = list.get(idx).cloned() else { return };
        self.cache.clear();
        self.sel = Selection::default();
        // The engine resumes now; the view fills in when the transcript has been read.
        self.s.resume(st.id.clone(), fork, Vec::new());
        // Its saved name (a kept scratch chat's launcher entry follows it too).
        if !fork && let Some(n) = &st.name {
            self.s.renamed(n);
        }
        let what = st.name.clone().unwrap_or_else(|| st.label.clone());
        self.status_line = Some("Reading the transcript".into());
        self.front = None;
        self.load_gen += 1;
        let ask = self.load_gen;
        // The transcript as a file here: its own, or a host's tab's (read there) in a file of its
        // own while it's shown (pictures in it are read from there).
        let place = self.s.place();
        let name: String =
            format!("resume-{}-{}-{}.jsonl", std::process::id(), self.s.link().map_or(0, |l| l.tab), st.id).chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')).collect();
        let into = crate::config::cache_dir().join("remote").join(name);
        // A long one: its end first, to read and carry on from while the rest comes.
        self.spawn_stream(move |say| {
            let path = match place.transcript(&st, &into) {
                Ok(p) => p,
                Err(_) => return say(Job::Loaded { blocks: Vec::new(), what, fork, more: false, ask }),
            };
            if let Some(end) = history::load_tail(&path, history::TAIL) {
                say(Job::Loaded { blocks: end, what: what.clone(), fork, more: true, ask });
            }
            say(Job::Loaded { blocks: history::load(&path), what, fork, more: false, ask });
        });
    }

    /// Resume a stored session at startup (`-r <name|id>`, `-c`).
    /// Start on a copy of session `id` in this folder: the conversation so far, carried on here
    /// as a new session (the original, still running elsewhere, is left alone).
    pub fn copy_at_start(&mut self, id: &str) {
        let (account, cwd, id) = (self.s.account.clone(), self.s.cwd.clone(), id.to_string());
        self.copying = true;
        self.status_line = Some("Reading the transcript".into());
        self.spawn_job(move || Job::Listed { list: history::session(&account, &cwd, &id).into_iter().collect(), pick: Some(id), cont: false, fork: true });
    }

    pub fn resume_at_start(&mut self, arg: Option<&str>) {
        let mut fx = Fx::default();
        match arg {
            Some(a) => self.command(&format!("/resume {a}"), &mut fx),
            None => self.command("/continue", &mut fx),
        };
    }
}

/// `claude auth logout` for the account in `dir` (None: the default): did it work, and what it
/// said.
pub fn logout_run(bin: &str, dir: Option<&Path>) -> (bool, String) {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["auth", "logout"]).stdin(std::process::Stdio::null());
    for k in crate::engine::SCRUBBED_ENV {
        cmd.env_remove(k);
    }
    match dir {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    match cmd.output() {
        Ok(o) => (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
        Err(e) => (false, e.to_string()),
    }
}

/// A context size as typed for /context: "150k", "1m", "200000", or "200" (the engine's shorthand
/// for 200k); "auto" for the account's own. Err: what was wrong, to show.
fn parse_tokens(arg: &str) -> Result<Option<u64>, String> {
    let a = arg.trim().to_ascii_lowercase().replace(['_', ','], "");
    if matches!(a.as_str(), "auto" | "off" | "default" | "none") {
        return Ok(None);
    }
    let (num, mul) = match a.strip_suffix('k').map(|n| (n, 1_000.0)).or_else(|| a.strip_suffix('m').map(|n| (n, 1_000_000.0))) {
        Some(x) => x,
        None => (a.as_str(), 1.0),
    };
    let bad = || format!("/context {arg}: give a size like 150k or 1m, or auto");
    let n: f64 = num.trim().parse().map_err(|_| bad())?;
    let n = if mul == 1.0 && n < 1000.0 { n * 1000.0 } else { n * mul };
    if !n.is_finite() || n < 20_000.0 {
        return Err(format!("/context {arg}: that's under 20k; the system prompt and tools alone take about 12k"));
    }
    Ok(Some(n.round() as u64))
}

pub(crate) const HELP: &str = "Crud-Code — keys & modes   (f1 or ctrl+/ shows every key, on any page)
  enter        send (while Claude works too: it reads it at its next step; ↑ takes it back)
  shift+enter / \\+enter   newline
  esc          stop the turn / clear the draft   ·   esc esc   rewind
  shift+tab    cycle permission mode (default · accept-edits · plan)
  ctrl+o       expand / collapse tool output
  ctrl+v       paste an image (or text)   ·   ctrl+shift+v   paste text
  ctrl+c       copy selection / stop the turn / clear the draft / quit
  ctrl+r       search history   ·   ↑/↓   history   ·   pgup/pgdn   scroll
  ctrl+g       write the prompt in your editor ($VISUAL or $EDITOR)
  ctrl+f       find in the conversation
  ctrl+t       new tab here   ·   ctrl+shift+t   same folder, other account
  ctrl+shift+n scratch chat: not kept unless you /keep it
  ctrl+tab     next tab   ·   alt+1…9   tab n   ·   ctrl+shift+w   close tab   ·   ctrl+q   quit
  ctrl+shift+pgup/pgdn  move this tab left/right (or drag tabs along the bar)
  ctrl+shift+r restart this tab's engine
  ctrl+b       while a command runs: move it to the background (/tasks lists them);
               while Claude waits on a handoff: go on, its answer comes as a message
  /            commands   ·   @   files   ·   !cmd   run a shell command   ·   #note   add to ./CLAUDE.md
  /resume [name]  reopen a session   ·   /rename name   ·   /branch   ·   /clear
  /retry          Claude's last reply again   ·   /rewind (esc esc)   back to an earlier prompt, or a new tab from there
  /worktree [name]  a new tab in a git worktree, so this folder is left alone   ·   /worktree list   ·   /worktree remove <name>
  /terminal       copy the command that continues this conversation in a terminal (claude --resume)
  /send [@who]    send a message to another tab, any account (@work, @personal, @2); the reply
                  comes back here; you're asked before it goes and before Claude gets the reply
  /remote-control [off]  use this tab from the Claude app or claude.ai; Claude here reaches your other devices
  /btw question   ask on the side: the answer doesn't join the conversation
  /tasks          what runs in the background, and Claude's agents: enter shows a command's output or an
                  agent's chat, del stops it (Settings › Behaviour gives agents chats of their own;
                  ↓ on an empty prompt goes to them, esc in one comes back)
  /memory         the memory files Claude reads, and what each costs   ·   /context  what fills the context
  /mcp            MCP servers: enter reconnects or signs in, space turns one on/off · /mcp add …  claude mcp
  /context 150k   this tab's limit: the engine compacts before it (100k or more); under 100k you're
                  told when it's passed, to /compact   ·   /context auto  back to the account's
  /statusline [what to show]  Claude sets up a status line (shown under the input box)
  /hooks · /permissions  edit them, checked as you type   ·   /theme · /keybindings · /release-notes
  /model · /effort · /plan · /vim · /usage · /cost · /status · /export · /diff
  /ps [names] · /system [disk|journal|services] · /net [ports|connections|domain] · /pkg [names|search words] · /man <page> · /map [folder|names]
                  shown here, no Claude: on the computer the tab runs on
  /check [command]  this folder's checks run where the tab runs; what failed is put in the input box to send
  start: crud-code [dir] [--account work] [-c | -r <name|id>]";

/// `/ps`, `/system`, `/net` and `/pkg`: the display tool, and what it's asked (as Claude would
/// ask it).
fn panel_command(cmd: &str, arg: &str) -> Option<(&'static str, Value)> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let rest = |from: usize| words.get(from..).unwrap_or_default().join(" ");
    let list = |from: usize| json!(words.get(from..).unwrap_or_default());
    Some(match (cmd, words.first().copied()) {
        ("/ps", None) => ("show_processes", json!({})),
        ("/ps", Some(_)) => ("show_processes", json!({"names": list(0)})),
        ("/system", None | Some("overview")) => ("show_system", json!({})),
        ("/system", Some("disk")) if words.len() > 1 => ("show_system", json!({"view": "disk", "path": rest(1)})),
        ("/system", Some("disk")) => ("show_system", json!({"view": "disk"})),
        ("/system", Some("journal")) if words.len() > 1 => ("show_system", json!({"view": "journal", "since": rest(1)})),
        ("/system", Some("journal")) => ("show_system", json!({"view": "journal"})),
        ("/system", Some("services")) if words.len() > 1 => ("show_system", json!({"view": "services", "units": list(1)})),
        ("/system", Some("services")) => ("show_system", json!({"view": "services"})),
        // (A folder alone: what could go from it.)
        ("/system", Some(_)) => ("show_system", json!({"view": "disk", "path": rest(0)})),
        ("/net", None | Some("overview")) => ("show_network", json!({})),
        ("/net", Some(v @ ("ports" | "connections"))) => ("show_network", json!({"view": v})),
        ("/net", Some(d)) => ("show_network", json!({"view": "domain", "domain": d})),
        ("/pkg", None) => ("show_packages", json!({})),
        ("/pkg", Some("search")) if words.len() > 1 => ("show_packages", json!({"view": "search", "query": rest(1)})),
        ("/pkg", Some(_)) => ("show_packages", json!({"names": list(0)})),
        _ => return None,
    })
}

/// Images up to this size are attached when dropped (base64 stays under the API's 5 MB);
/// bigger ones go in as @ mentions, which Claude Code reads and scales itself.
const MAX_IMAGE_BYTES: u64 = 3_750_000;

/// `text` with each `[Image #n]` placeholder renumbered by `f` (None: left as it is).
fn map_chips(text: &str, f: impl Fn(usize) -> Option<usize>) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find("[Image #") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 8..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let to = after[digits..].starts_with(']').then(|| after[..digits].parse().ok()).flatten().and_then(&f);
        match to {
            Some(m) => {
                out.push_str(&format!("[Image #{m}]"));
                rest = &after[digits + 1..];
            }
            None => {
                out.push_str("[Image #");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The images whose placeholders are still in `text` (one deleted from the prompt goes with
/// it), and the text with them numbered 1, 2… in their order.
fn kept_images(text: &str, images: Vec<Image>) -> (String, Vec<Image>) {
    let shown: Vec<usize> = (1..=images.len()).filter(|n| text.contains(&format!("[Image #{n}]"))).collect();
    let text = map_chips(text, |n| shown.iter().position(|&s| s == n).map(|i| i + 1));
    let images = images.into_iter().enumerate().filter(|(i, _)| shown.contains(&(i + 1))).map(|(_, im)| im).collect();
    (text, images)
}

/// An image too big for Claude, as a PNG it takes: at most 1568 px a side (what Claude scales a
/// bigger one to), smaller again while that's still too big.
fn shrink_image(data: &[u8]) -> Option<Vec<u8>> {
    for side in [1568u32, 1024, 768] {
        let d = crate::pics::decode(data, (side, side)).ok()?;
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, d.w, d.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().ok()?.write_image_data(&d.px).ok()?;
        if png.len() as u64 <= MAX_IMAGE_BYTES {
            return Some(png);
        }
    }
    None
}

/// The media type of an image Claude takes, by its file name.
fn image_type(p: &Path) -> Option<&'static str> {
    match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// An @ mention of `path`: relative to `cwd` when inside it, in quotes when it needs them (Claude
/// Code reads `@"a b/c"` as one path).
fn mention_for(path: &Path, cwd: &Path) -> String {
    let rel = path.strip_prefix(cwd).ok().filter(|r| !r.as_os_str().is_empty()).unwrap_or(path);
    let t = rel.to_string_lossy();
    if t.contains(|c: char| c.is_whitespace() || c == '"') { format!("@\"{t}\"") } else { format!("@{t}") }
}

/// Words as a shell would split them: quotes ('…' and "…") and backslashes kept together.
fn split_args(s: &str) -> Result<Vec<String>, String> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None::<char>, false);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if quote.is_some() {
        return Err("A quote isn't closed.".into());
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

/// The shell command that continues `s`'s conversation in the terminal app: its folder, its
/// account's config dir (when not Claude Code's default), and `--resume <id>`.
/// @ completions for `path` (typed after the @: folder `dir`, name so far `base`) from its
/// folder's `names` (each with whether it's a folder).
fn mention_items(mut names: Vec<(String, bool)>, dir: &str, path: &str, base: &str) -> Vec<(String, String)> {
    names.retain(|(n, _)| (!n.starts_with('.') || base.starts_with('.')) && n.starts_with(base));
    names.sort();
    names
        .into_iter()
        .take(256)
        .map(|(n, is_dir)| {
            let full = if dir.is_empty() && !path.starts_with('/') { n } else { format!("{dir}/{n}") };
            (format!("@{full}{}", if is_dir { "/" } else { "" }), String::new())
        })
        .collect()
}

fn terminal_command(s: &Session) -> Option<String> {
    if s.session_id.is_empty() {
        return None;
    }
    let q = |p: &Path| crate::platform::sh_quote(&p.to_string_lossy());
    // (Another computer's tab: its terminal there has its account's config directory.)
    let env = s.account.config_dir.as_deref().filter(|_| s.hosted != Some(false)).map(|d| format!("CLAUDE_CONFIG_DIR={} ", q(d))).unwrap_or_default();
    Some(format!("cd {} && {env}claude --resume {}", q(&s.cwd), s.session_id))
}

/// The notes for `running` (else the newest), and the versions out since.
fn release_notes_for(text: &str, running: &str) -> String {
    let mut sections: Vec<(&str, String)> = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("## ") {
            sections.push((v.trim(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    let Some(at) = sections.iter().position(|(v, _)| *v == running).or((!sections.is_empty()).then_some(0)) else {
        return "Claude Code's release notes are empty.".into();
    };
    let (v, body) = &sections[at];
    let mut m = format!("What's new in Claude Code {v}{}:\n{}", if *v == running { " (this tab's)" } else { "" }, body.trim_end());
    let newer: Vec<&str> = sections[..at].iter().map(|(v, _)| *v).collect();
    if !newer.is_empty() {
        m.push_str(&format!("\n\nOut since: {}. Claude Code updates itself; restart a tab after it has.", newer.join(", ")));
    }
    m
}

#[cfg(test)]
mod tests {

    /// A PNG of noise (it doesn't compress): `w`×`h`.
    fn noise_png(w: u32, h: u32) -> Vec<u8> {
        let mut x = 0x2545_f491_u32;
        let px: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(&px).unwrap();
        png
    }

    #[test]
    fn an_image_deleted_from_the_prompt_isnt_sent() {
        let im = |d: &str| Image { media_type: "image/png".into(), data: d.into() };
        let data = |v: &[Image]| v.iter().map(|i| i.data.clone()).collect::<Vec<_>>();
        // The first dropped, then deleted, and another put in: only that one, as #1.
        let (text, kept) = kept_images("look at [Image #2] please", vec![im("a"), im("b")]);
        assert_eq!((text.as_str(), data(&kept)), ("look at [Image #1] please", vec!["b".to_string()]));
        // Three, the middle one deleted; one typed by hand past them is left alone.
        let (text, kept) = kept_images("[Image #1] and [Image #3], not [Image #9] or [Image #x]", vec![im("a"), im("b"), im("c")]);
        assert_eq!((text.as_str(), data(&kept)), ("[Image #1] and [Image #2], not [Image #9] or [Image #x]", vec!["a".to_string(), "c".to_string()]));
        // None left: none sent.
        assert!(kept_images("just text", vec![im("a")]).1.is_empty());
        // Put back after two others: numbered after them.
        assert_eq!(map_chips("[Image #1] [Image #2]", |n| Some(n + 2)), "[Image #3] [Image #4]");
    }

    #[test]
    fn an_image_too_big_for_claude_is_sent_smaller() {
        // A big screen's screenshot: 1568 px across, as Claude would see it.
        let big = noise_png(2000, 600);
        assert!(big.len() as u64 > MAX_IMAGE_BYTES);
        let small = shrink_image(&big).unwrap();
        let d = crate::pics::decode(&small, (9999, 9999)).unwrap();
        assert_eq!((d.w, d.h, small.len() as u64 <= MAX_IMAGE_BYTES), (1568, 470, true));
        // Still too big at that: smaller again.
        let small = shrink_image(&noise_png(1500, 1500)).unwrap();
        let d = crate::pics::decode(&small, (9999, 9999)).unwrap();
        assert_eq!((d.w, d.h), (768, 768));
        assert!(shrink_image(b"not a picture").is_none());
    }
    use super::*;

    #[test]
    fn a_reset_says_minutes_in_its_last_hour() {
        let at = |s: i64| fmt_reset(now_epoch() + s);
        assert_eq!((at(3 * 86_400 + 60), at(4 * 3600 - 30), at(3600 + 120)), ("3d".to_string(), "4h".to_string(), "2h".to_string()));
        assert_eq!((at(35 * 60 - 10), at(20), at(-5), fmt_reset(0)), ("35m".to_string(), "1m".to_string(), String::new(), String::new()));
    }

    #[test]
    fn the_light_sweeps_left_to_right_then_rests() {
        let n = 12;
        // It starts off the left end, so nothing is lit.
        assert!(sweep(n, 0.0) <= -SWEEP_HALF);
        // It moves right as time goes on, over every column.
        let (a, b, c) = (sweep(n, 0.3), sweep(n, 0.6), sweep(n, 0.9));
        assert!(a < b && b < c && (0.0..n as f32).contains(&b), "{a} {b} {c}");
        // Past the right end: the rest, then the next pass from the left.
        let pass = (n as f64 + 2.0 * SWEEP_HALF as f64) / 15.0;
        assert!(sweep(n, pass + 0.5) >= n as f32 + SWEEP_HALF);
        assert!((sweep(n, 0.6) - sweep(n, pass + 0.9 + 0.6)).abs() < 1e-3);
        // A soft band: brightest in the middle, nothing past its edges.
        let s = crate::grid::Sheen { y: 0, x0: 0, x1: n as i32, light: crate::grid::Light::Band { at: 5.0, half: SWEEP_HALF }, was: None, lift: 0.0, ramp: ramp(TONES[0], 0.0) };
        assert_eq!(s.lit(5.0), 1.0);
        assert!(s.lit(6.0) < 1.0 && s.lit(6.0) > s.lit(7.0) && s.lit(7.0) > 0.0);
        assert_eq!(s.lit(5.0 + SWEEP_HALF), 0.0);
        assert_eq!(s.lit(4.0), s.lit(6.0));
    }

    #[test]
    fn the_lines_light_moves_its_own_way() {
        let w = 100.0;
        let sheen = |kind, t| crate::grid::Sheen { y: 0, x0: 0, x1: 100, light: line_light(kind, w, t), was: None, lift: 0.0, ramp: ramp(TONES[0], 0.0) };
        let peak = |kind, t| (0..100).map(|x| (x, sheen(kind, t).lit(x as f32))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        for kind in LINE_LIGHTS {
            for i in 0..300 {
                let s = sheen(kind, i as f64 * 0.05);
                assert!((0..100).all(|x| (0.0..=1.0).contains(&s.lit(x as f32))), "{kind:?}");
            }
        }
        // Left to right, right to left; there and back.
        assert!(peak(LineLight::Beam, 0.5).0 < peak(LineLight::Beam, 1.0).0);
        assert!(peak(LineLight::Back, 0.5).0 > peak(LineLight::Back, 1.0).0);
        let run = (w + 2.0 * 14.0) as f64 / (w as f64 / 2.4);
        assert!(peak(LineLight::Bounce, 0.4 * run).0 < peak(LineLight::Bounce, 0.6 * run).0);
        assert!(peak(LineLight::Bounce, 1.4 * run).0 > peak(LineLight::Bounce, 1.6 * run).0);
        // Two beams, the same either side of the middle: out from it, or in from the ends.
        for kind in [LineLight::Split, LineLight::Meet] {
            let s = sheen(kind, 0.8);
            assert!((0..50).all(|x| (s.lit(x as f32) - s.lit(100.0 - x as f32)).abs() < 1e-4), "{kind:?}");
        }
        assert!(sheen(LineLight::Split, 0.1).lit(50.0) > sheen(LineLight::Split, 0.1).lit(5.0));
        // (They come in from past the ends.)
        assert!(sheen(LineLight::Meet, 0.6).lit(5.0) > sheen(LineLight::Meet, 0.6).lit(50.0));
        // Twinkling: somewhere new each time round.
        assert_ne!(peak(LineLight::Twinkle, 1.1).0, peak(LineLight::Twinkle, 3.3).0);
    }

    #[test]
    fn every_light_stays_in_its_range() {
        use crate::grid::Light;
        for l in LETTERS {
            for i in 0..200 {
                let t = i as f64 * 0.037;
                let (light, lift) = letters_light(l, 2.0, 12, t);
                let s = crate::grid::Sheen { y: 0, x0: 2, x1: 14, light, was: None, lift, ramp: ramp(TONES[0], 0.0) };
                for x in 0..40 {
                    let v = s.lit(x as f32 * 0.5);
                    assert!((0.0..=1.0).contains(&v), "{l:?} at {t}: {v}");
                }
                // Letters rise a few pixels at most.
                assert!((0.0..=0.15).contains(&lift));
            }
        }
        // Swells repeat along the row; an even light is the same everywhere.
        let waves = crate::grid::Sheen { y: 0, x0: 0, x1: 30, light: Light::Waves { at: 3.0, every: 8.0 }, was: None, lift: 0.0, ramp: ramp(TONES[0], 0.0) };
        assert!((waves.lit(3.0) - 1.0).abs() < 1e-6 && (waves.lit(11.0) - 1.0).abs() < 1e-4 && waves.lit(7.0) < 1e-4);
        let even = crate::grid::Sheen { light: Light::Even(0.3), ..waves };
        assert_eq!((even.lit(0.0), even.lit(17.5)), (0.3, 0.3));
    }

    #[test]
    fn each_turn_has_its_own_look() {
        // Over a couple of dozen turns: every spinner and every light, and no turn like the last.
        let looks: Vec<_> = (0..24).map(look).collect();
        for sp in SPIN_LOOKS {
            assert!(looks.iter().any(|l| l.0 == sp), "{sp:?}");
        }
        for le in LETTERS {
            assert!(looks.iter().any(|l| l.1 == le), "{le:?}");
        }
        for li in LINE_LIGHTS {
            assert!(looks.iter().any(|l| l.2 == li), "{li:?}");
        }
        assert!(looks.windows(2).all(|w| w[0].0 != w[1].0 && w[0].1 != w[1].1 && w[0].2 != w[1].2), "each part changes");
        let n = SPIN_LOOKS.len() * LETTERS.len() * LINE_LIGHTS.len();
        assert_eq!((0..n).map(look).collect::<std::collections::HashSet<_>>().len(), n, "every combination comes");
    }

    #[test]
    fn claudes_newest_words_fade_in() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::User, "go"));
        s.blocks.push(Block::new(Kind::Assistant, "Hello there"));
        let t0 = Instant::now();
        (s.busy, s.turn_started) = (true, Some(t0));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        let fades = |g: &Grid, word: &str| {
            let y = (0..30).find(|&y| (0..100).map(|x| g.cell(y, x).ch).collect::<String>().contains(word)).expect(word);
            let row: String = (0..100).map(|x| g.cell(y, x).ch).collect();
            let x0 = row[..row.find(word).unwrap()].chars().count() as i32;
            (x0..x0 + word.chars().count() as i32).map(|x| g.cell(y, x).fade).collect::<Vec<u8>>()
        };
        // What was there when it was first seen came before: solid.
        p.draw(&mut g, t0);
        assert!(fades(&g, "Hello").iter().all(|&f| f == 0));
        // New words: faded, the newest most; the old ones solid.
        p.s.blocks[1].text.push_str(" and more words");
        p.draw(&mut g, t0 + Duration::from_millis(20));
        let new = fades(&g, "words");
        assert!(new.iter().all(|&f| f > 150), "{new:?}");
        assert!(fades(&g, "Hello").iter().all(|&f| f == 0));
        p.s.blocks[1].text.push_str(" yes");
        p.draw(&mut g, t0 + Duration::from_millis(140));
        let (older, newest) = (fades(&g, "words"), fades(&g, "yes"));
        assert!(older.iter().all(|&f| f > 0) && older[0] < newest[0], "{older:?} {newest:?}");
        // A moment later all of it is solid.
        p.draw(&mut g, t0 + Duration::from_millis(600));
        assert!(fades(&g, "words").iter().chain(&fades(&g, "yes")).all(|&f| f == 0));
        // The turn over: nothing fades.
        p.s.busy = false;
        p.s.blocks[1].text.push_str(" end");
        p.draw(&mut g, t0 + Duration::from_millis(620));
        assert!(fades(&g, "end").iter().all(|&f| f == 0));
    }

    #[test]
    fn claude_codes_keys_stash_send_now_copy_and_jump() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
        let type_in = |p: &mut Pane, t: &str| _ = p.text(t);
        // Ctrl+S: put aside and cleared; on an empty prompt, back. With both, they swap.
        type_in(&mut p, "first draft");
        p.key(Key::Char('s'), ctrl);
        assert_eq!((p.ed.text(), p.stash.as_ref().map(|s| s.0.as_str())), ("", Some("first draft")));
        type_in(&mut p, "second");
        p.key(Key::Char('s'), ctrl);
        assert_eq!((p.ed.text(), p.stash.as_ref().map(|s| s.0.as_str())), ("first draft", Some("second")));
        p.ed.clear();
        p.key(Key::Char('s'), ctrl);
        assert_eq!((p.ed.text(), p.stash.is_none()), ("second", true));
        // Esc clears it into the history (↑ brings it back).
        p.key(Key::Esc, Mods::default());
        assert_eq!((p.ed.text(), p.ed.history().last().map(String::as_str)), ("", Some("second")));
        // Ctrl+Shift+C copies only: with nothing selected it neither stops, clears nor quits.
        type_in(&mut p, "keep me");
        p.key(Key::Char('c'), ctrl_shift);
        assert!(p.overlay.is_none() && p.ed.text() == "keep me");
        // Ctrl+Home, Ctrl+End: the top, and back to the latest.
        p.key(Key::Home, ctrl);
        assert!(p.scroll > 1000);
        p.key(Key::End, ctrl);
        assert_eq!(p.scroll, 0);
        // While Claude works: Ctrl+X Ctrl+S sends what's typed now (the turn stopped for it).
        p.s.busy = true;
        p.key(Key::Char('x'), ctrl);
        p.key(Key::Char('s'), ctrl);
        assert!(p.ed.text().is_empty(), "sent");
        assert!(p.s.blocks.iter().any(|b| b.text.contains("interrupted: sending now")));
        // Ctrl+X then anything else: the chord's over and the key does what it does.
        p.key(Key::Char('x'), ctrl);
        p.key(Key::Char('a'), ctrl);
        assert!(p.chord.is_none() && p.ed.text().is_empty(), "Ctrl+A did what it does: nothing to move over");
        p.key(Key::Char('s'), ctrl);
        assert!(p.stash.is_none(), "an empty prompt and no stash: nothing");
        // Ctrl+X Ctrl+K: twice to stop the background agents (not the shell commands).
        p.s.tasks = vec![
            crate::session::Task { id: "a1".into(), kind: "local_agent".into(), description: "agent".into(), started: 0 },
            crate::session::Task { id: "b1".into(), kind: "local_bash".into(), description: "cmd".into(), started: 0 },
        ];
        p.key(Key::Char('x'), ctrl);
        p.key(Key::Char('k'), ctrl);
        assert!(!p.s.blocks.iter().any(|b| b.text.contains("Stopping")));
        p.key(Key::Char('x'), ctrl);
        p.key(Key::Char('k'), ctrl);
        assert!(p.s.blocks.iter().any(|b| b.text.contains("Stopping 1 background agent…")));
    }

    #[test]
    fn a_tabs_dot_shows_what_it_is_doing() {
        use crate::chrome::Activity;
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        assert_eq!(p.activity(false), Activity::Still);
        assert_eq!(p.working_hue(Instant::now()), None, "the account's colour");
        p.s.busy = true;
        assert_eq!(p.activity(true), Activity::Working);
        // Working, it's in the working line's colour: the turn's first word's, reddening as the
        // line does when Claude is quiet.
        let (t0, n) = (Instant::now(), p.turn_number() * 11);
        assert_eq!(p.working_hue(t0), Some(ramp(TONES[n % TONES.len()], 0.0)[1]));
        assert_eq!(p.working_hue(t0 + Duration::from_secs(9)), Some(ramp(TONES[n % TONES.len()], 1.0)[1]));
        // Finished while elsewhere: a still ring (not pulsing: nothing's asked).
        (p.s.busy, p.s.attention) = (false, true);
        assert_eq!(p.activity(false), Activity::Done);
        assert_eq!(p.working_hue(t0), None);
        // Less movement asked for: still, but finished still shows.
        p.s.settings_detail = Some(json!({"effective": {"prefersReducedMotion": true}}));
        assert_eq!(p.activity(false), Activity::Done);
        p.s.attention = false;
        p.s.busy = true;
        assert_eq!(p.activity(false), Activity::Still);
    }

    #[test]
    fn the_working_line_makes_few_colours() {
        // The theme remembers every colour it maps: the line mustn't make new ones each frame.
        let seen: std::collections::HashSet<u32> = (0..=1000).flat_map(|i| ramp(TONES[0], i as f32 / 1000.0)).collect();
        assert!(seen.len() <= 3 * 7, "{}", seen.len());
        assert_eq!(ramp(TONES[0], 0.0)[1], crate::desk::hue::PINK, "the glyph and the light's edges: the word's colour");
        assert_eq!(ramp(TONES[2], 1.0)[1], STALL_RED, "quiet: red, whatever the colour was");
        let [lo, mid, hi] = ramp(TONES[0], 0.0);
        assert!(lo != mid && mid != hi);
        // A word's colours coming in: a few steps, not one a frame.
        let blend: std::collections::HashSet<(u32, u32)> = (0..=1000).map(|i| word_tones(7, false, i as f64 * CHANGE_SECS / 1000.0)).collect();
        assert!(blend.len() <= HUE_STEPS as usize + 1, "{}", blend.len());
    }

    #[test]
    fn each_word_fades_into_a_colour_of_its_own() {
        for n in 0..20 {
            // From the word before's colours into its own, then staying.
            assert_eq!(word_tones(n + 1, false, 0.0), word_tones(n, false, 60.0));
            assert_eq!(word_tones(n, false, CHANGE_SECS), TONES[n % TONES.len()]);
            assert_eq!(word_tones(n, false, 60.0), word_tones(n, true, 0.0), "a turn's first word: its own at once");
            assert_ne!(word_tones(n, false, CHANGE_SECS / 2.0), word_tones(n, false, CHANGE_SECS), "fading, not switching");
            assert_ne!(TONES[n % TONES.len()].0, TONES[(n + 1) % TONES.len()].0, "the next word looks different");
        }
        // Two tones each; turns start on different ones.
        assert!(TONES.iter().all(|(a, b)| a != b));
        assert_eq!((0..9).map(|turn| TONES[turn * 11 % TONES.len()]).collect::<std::collections::HashSet<_>>().len(), 9);
        // None of them the colour of a quiet line.
        for h in TONES.iter().flat_map(|&(a, b)| [a, b]) {
            let [r, g, b] = [h >> 16, (h >> 8) & 0xff, h & 0xff];
            assert!(!(r > g + 0x50 && r > b + 0x50), "{h:06x} reads as red");
        }
    }

    #[test]
    fn there_are_plenty_of_words_each_its_own() {
        let mut seen = std::collections::HashSet::new();
        for w in WORDS {
            assert!(seen.insert(w), "{w} twice");
            assert!(w.ends_with("ing") && w.len() <= 14 && w.chars().all(|c| c.is_ascii_alphabetic()), "{w}");
        }
        // A long turn's words, a step at a time from where its turn starts: all of them come.
        assert_eq!((0..WORDS.len()).map(|k| spin_word(3 * 11 + k, None)).collect::<std::collections::HashSet<_>>().len(), WORDS.len());
        // And turns start in different places.
        let starts: std::collections::HashSet<_> = (1..=20).map(|n| spin_word(n * 11, None)).collect();
        assert_eq!(starts.len(), 20);
    }

    #[test]
    fn the_working_word_can_be_the_accounts_own() {
        // Claude Code's spinnerVerbs: added to ours, or instead of them.
        assert_eq!(spin_word(1, None), "Churning");
        let add = json!({"mode": "append", "verbs": ["Herding cats", "  "]});
        assert_eq!(spin_word(WORDS.len(), Some(&add)), "Herding cats");
        assert_eq!(spin_word(WORDS.len() + 1, Some(&add)), "Baking", "blank ones left out");
        let only = json!({"mode": "replace", "verbs": ["Deploying", "Shipping"]});
        assert_eq!((spin_word(0, Some(&only)), spin_word(3, Some(&only))), ("Deploying", "Shipping"));
        // Replacing with nothing keeps ours.
        assert_eq!(spin_word(1, Some(&json!({"mode": "replace", "verbs": []}))), "Churning");
    }

    /// Every command Crud-Code runs itself is in the / menu (or is another name for one).
    #[test]
    fn every_command_handled_here_is_in_the_menu() {
        const OTHER_NAMES: &[&str] = &["sessions", "continue", "fork", "settings", "exit", "stats", "rc", "bashes", "worktrees"];
        let src = include_str!("ui.rs");
        let body = &src[src.find("fn command(&mut self").unwrap()..];
        let body = &body[..body.find("\n    fn ").unwrap_or(body.len())];
        let mut missing = Vec::new();
        for line in body.lines().map(str::trim).filter(|l| l.starts_with("\"/") && l.contains("=>")) {
            let arms = &line[..line.find("=>").unwrap()];
            for name in arms.split('"').skip(1).step_by(2).filter_map(|t| t.strip_prefix('/')) {
                if !CLIENT_COMMANDS.iter().any(|(n, _)| *n == name) && !OTHER_NAMES.contains(&name) && !missing.contains(&name) {
                    missing.push(name);
                }
            }
        }
        assert!(missing.is_empty(), "not in CLIENT_COMMANDS: {missing:?}");
    }

    #[test]
    fn pictures_go_on_their_rows_but_never_over_a_menu() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        // Enough before it that the picture is at the bottom, where the / menu opens.
        for i in 0..60 {
            s.blocks.push(Block::new(Kind::Assistant, format!("line {i}")));
        }
        let mut b = Block::new(Kind::Result, "[image]");
        b.tool = Some("Read".into());
        b.input = Some(serde_json::json!({"file_path": "/tmp/shot.png"}));
        b.pics = vec![crate::pics::Pic::bytes(vec![1, 2, 3])];
        s.blocks.push(b);
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(40, 100);
        p.draw(&mut g, Instant::now());
        let bands = p.bands().to_vec();
        assert_eq!(bands.len(), 1);
        let b = &bands[0];
        assert_eq!((b.block, b.col, b.open.len()), (60, 5, 1));
        assert_eq!(b.open[0].1 - b.open[0].0, crate::pics::ROWS as f32, "all its rows are bare");
        assert!((b.row..b.row + crate::pics::ROWS as i32).all(|y| (b.col..b.col + b.cols).all(|x| g.cell(y, x).ch == ' ')));
        assert_eq!(p.pictures().iter().map(|q| q.1.as_str()).collect::<Vec<_>>(), ["Read shot.png"], "in the tab's folder: from there");
        // The / menu opens over the conversation's bottom rows: none of the picture goes on them.
        p.text("/");
        p.draw(&mut g, Instant::now());
        let menu_top = (0..40).find(|&y| g.panels().iter().any(|q| q.y0 <= y as f32 && q.y1 > y as f32 && q.x0 < 50.0)).unwrap_or(40);
        assert!(menu_top < b.row + crate::pics::ROWS as i32, "the menu is over where the picture was");
        let open: f32 = p.bands().iter().flat_map(|b| &b.open).map(|&(y0, y1)| y1 - y0).sum();
        assert!(open < crate::pics::ROWS as f32, "fewer of its rows show");
        assert!(p.bands().iter().flat_map(|b| &b.open).all(|&(_, y1)| y1 <= menu_top as f32), "{:?} under a menu from {menu_top}", p.bands());
    }

    #[test]
    fn between_two_rows_the_conversation_is_on_a_sheet_and_a_whole_row_is_as_ever() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        for i in 0..200 {
            s.blocks.push(Block::new(Kind::Assistant, format!("line {i}")));
            if i == 180 {
                let mut b = Block::new(Kind::Result, "[image]");
                b.pics = vec![crate::pics::Pic::bytes(vec![1, 2, 3])];
                s.blocks.push(b);
            }
        }
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (mut g, now) = (Grid::new(40, 100), Instant::now());
        let row = |g: &Grid, y: i32| (0..99).map(|x| g.cell(y, x).ch).collect::<String>().trim_end().to_string();
        p.draw(&mut g, now);
        while p.stale {
            p.draw(&mut g, now);
        }
        assert!(p.sheet().is_none() && !p.scroll_by(-1.0), "at its end");
        assert!(p.scroll_by(10.4));
        p.draw(&mut g, now);
        let (hdr, body) = (p.geo.hdr, p.geo.body - 1);
        let (under, shift, rows) = p.sheet().expect("between two rows");
        assert!((shift - 0.6).abs() < 1e-3 && rows == (hdr, hdr + body), "{shift} {rows:?}");
        let seen: Vec<String> = (hdr..=hdr + body).map(|y| row(under, y)).collect();
        assert!((hdr..hdr + body - 1).all(|y| row(&g, y).is_empty()), "nothing of it on the window's own rows");
        assert!(row(&g, hdr + body - 1).contains("↓ 10 more"));
        // What's under the pointer is what's seen there: the sheet's row.
        let k = seen.iter().position(|l| l.contains("line 19")).expect("a line") as i32;
        assert_eq!(p.view_line(p.view[p.sel_hit(hdr + k, 0).0]).map(|l| l.text().trim_end().to_string()).as_deref(), Some(seen[k as usize].as_str()));
        // Its picture's window is the rows shown, where they're drawn.
        let open = p.bands()[0].open.clone();
        assert!(open.iter().all(|&(a, b)| a >= hdr as f32 + shift - 1e-3 && b <= (hdr + body) as f32 + shift + 1e-3 && a < b), "{open:?}");
        let bar = p.bar().expect("its scrollbar");
        assert!((bar.offset - (bar.total - bar.view - 10.4)).abs() < 1e-2, "{bar:?}");
        // On the row it was nearest: the window's own rows again, a row further on.
        p.settle();
        p.draw(&mut g, now);
        assert!(p.sheet().is_none() && p.scroll == 10);
        for r in 0..body - 1 {
            assert_eq!(row(&g, hdr + r), seen[r as usize + 1], "row {r}");
        }
        // To its beginning, and no further: a whole row.
        assert!(p.scroll_by(3.7) && !p.scroll_by(1e5));
        p.draw(&mut g, now);
        assert!(p.sheet().is_none() && row(&g, hdr).contains("line 0"), "{}", row(&g, hdr));
        // Its scrollbar dragged there and back.
        p.scroll_to(25.0);
        p.draw(&mut g, now);
        assert_eq!(p.bar().unwrap().offset, 25.0);
        // A menu over it: on whole rows.
        p.scroll_by(0.5);
        p.text("/");
        p.draw(&mut g, now);
        assert!(p.sheet().is_none() && !p.scrolls());
    }

    #[test]
    fn a_long_transcripts_end_then_the_whole_keep_the_view_where_it_was() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let blocks = |ts: &[&str]| ts.iter().map(|t| Block::new(Kind::Assistant, *t)).collect::<Vec<_>>();
        let texts = |p: &Pane| p.s.blocks.iter().map(|b| b.text.clone()).collect::<Vec<_>>();
        p.load_gen = 1;
        let loaded = |b: &[&str], more: bool, ask: u64| Job::Loaded { blocks: blocks(b), what: "w".into(), fork: false, more, ask };
        // The end first; then something said since, opened, laid out, and where the view is.
        p.job_done(loaded(&["c", "d"], true, 1));
        assert_eq!(p.status_line.as_deref(), Some("Reading the earlier conversation"));
        p.note(Kind::Sys, "said since");
        assert_eq!(texts(&p), ["c", "d", "✦ resumed “w”", "said since"]);
        p.expanded.insert(1);
        p.cache.resize_with(4, || None);
        p.ensure(1, 80);
        p.anchor = Some(Anchor { block: 3, line: 0, row: 2, lines: 1, width: 80 });
        // What an earlier read says now is too late.
        p.job_done(loaded(&["zzz"], false, 0));
        assert_eq!(texts(&p).len(), 4);
        // The whole takes the end's place, once; everything that pointed at a block moved with it.
        p.job_done(loaded(&["a", "b", "c", "d"], false, 1));
        assert_eq!(texts(&p), ["a", "b", "c", "d", "✦ resumed “w”", "said since"]);
        assert_eq!(p.expanded.iter().copied().collect::<Vec<_>>(), [3]);
        assert!(p.cache[3].is_some() && p.cache[..3].iter().all(Option::is_none), "d kept its layout");
        assert_eq!(p.anchor.map(|a| a.block), Some(5));
        assert_eq!((p.status_line.as_deref(), p.front), (None, None));
    }

    #[test]
    fn a_dropped_file_goes_into_the_message() {
        let dir = std::env::temp_dir().join(format!("crud-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("my docs")).unwrap();
        std::fs::write(dir.join("notes.txt"), "hi").unwrap();
        std::fs::write(dir.join("shot.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, dir.clone(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        p.ed.paste("look at");
        p.drop_path(&dir.join("notes.txt"));
        p.drop_path(&dir.join("my docs"));
        p.drop_path(&dir.join("shot.png"));
        assert_eq!(p.ed.text(), "look at @notes.txt @\"my docs\" [Image #1] ");
        assert_eq!(p.images.len(), 1);
        assert_eq!(p.images[0].media_type, "image/png");
        // A sandbox kept to the folder can't see a file elsewhere in home: said, not mentioned.
        p.s.sandbox = Some(crate::sandbox::Policy { kind: crate::sandbox::Kind::Allow, rw: vec![dir.join("my docs")], ro: vec![], hide: vec![], gpg: None, home: None, shared: Default::default() });
        let before = p.ed.text().to_string();
        let home = crate::config::home().join(".bashrc-not-bound");
        p.drop_path(&home);
        assert_eq!(p.ed.text(), before);
        assert!(p.s.blocks.last().unwrap().text.contains("can't see"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arguments_split_as_a_shell_would() {
        assert_eq!(split_args(r#"add --transport http sentry https://x/mcp"#).unwrap(), ["add", "--transport", "http", "sentry", "https://x/mcp"]);
        assert_eq!(split_args(r#"add my -e KEY="a b" -- node './my server.js'"#).unwrap(), ["add", "my", "-e", "KEY=a b", "--", "node", "./my server.js"]);
        assert_eq!(split_args(r#"add-json x '{"type":"http","url":"u"}'"#).unwrap(), ["add-json", "x", r#"{"type":"http","url":"u"}"#]);
        assert_eq!(split_args(r#"a\ b "" c"#).unwrap(), ["a b", "", "c"]);
        assert!(split_args("add 'oops").is_err());
    }

    #[test]
    fn dropped_paths_become_mentions_relative_to_the_folder() {
        let cwd = Path::new("/w/proj");
        assert_eq!(mention_for(Path::new("/w/proj/src/main.rs"), cwd), "@src/main.rs");
        assert_eq!(mention_for(Path::new("/w/other/a.txt"), cwd), "@/w/other/a.txt");
        assert_eq!(mention_for(Path::new("/w/proj/my notes.md"), cwd), "@\"my notes.md\"");
        assert_eq!(mention_for(Path::new("/w/proj"), cwd), "@/w/proj");
        assert_eq!(image_type(Path::new("/a/Shot.JPG")), Some("image/jpeg"));
        assert_eq!(image_type(Path::new("/a/notes.txt")), None);
    }

    #[test]
    fn terminal_command_resumes_by_id_in_the_folder_and_account() {
        use crate::config::Account;
        let mut s = Session::new(Account { name: "w".into(), config_dir: Some("/tmp/a b/.claude-work".into()), work: true }, PathBuf::from("/srv/it's"), "true".into(), Arc::new(|| {}));
        assert_eq!(terminal_command(&s), None);
        s.session_id = "1234-abcd".into();
        assert_eq!(terminal_command(&s).unwrap(), "cd '/srv/it'\\''s' && CLAUDE_CONFIG_DIR='/tmp/a b/.claude-work' claude --resume 1234-abcd");
        s.account.config_dir = None;
        assert_eq!(terminal_command(&s).unwrap(), "cd '/srv/it'\\''s' && claude --resume 1234-abcd");
    }

    #[test]
    fn panel_commands_ask_their_tools_as_claude_would() {
        let c = |cmd: &str, arg: &str| panel_command(cmd, arg);
        assert_eq!(c("/ps", ""), Some(("show_processes", json!({}))));
        assert_eq!(c("/ps", "firefox kwin"), Some(("show_processes", json!({"names": ["firefox", "kwin"]}))));
        assert_eq!(c("/system", ""), Some(("show_system", json!({}))));
        assert_eq!(c("/system", "disk ~/Github"), Some(("show_system", json!({"path": "~/Github", "view": "disk"}))));
        assert_eq!(c("/system", "~/Downloads"), Some(("show_system", json!({"path": "~/Downloads", "view": "disk"}))));
        assert_eq!(c("/system", "journal 2h"), Some(("show_system", json!({"since": "2h", "view": "journal"}))));
        assert_eq!(c("/system", "services sshd tailscaled"), Some(("show_system", json!({"units": ["sshd", "tailscaled"], "view": "services"}))));
        assert_eq!(c("/net", "ports"), Some(("show_network", json!({"view": "ports"}))));
        assert_eq!(c("/net", "example.com"), Some(("show_network", json!({"domain": "example.com", "view": "domain"}))));
        assert_eq!(c("/pkg", "search pipewire jack"), Some(("show_packages", json!({"query": "pipewire jack", "view": "search"}))));
        assert_eq!(c("/pkg", "linux mesa"), Some(("show_packages", json!({"names": ["linux", "mesa"]}))));
        assert_eq!(c("/files", "x"), None);
    }

    #[test]
    fn release_notes_show_the_running_version_and_what_is_newer() {
        let t = "# Changelog\n\n## 2.1.346\n\n- New thing\n\n## 2.1.345\n\n- Fixed a\n- Added b\n\n## 2.1.341\n\n- Old\n";
        let m = release_notes_for(t, "2.1.345");
        assert!(m.starts_with("What's new in Claude Code 2.1.345 (this tab's):\n\n- Fixed a\n- Added b"));
        assert!(m.ends_with("Out since: 2.1.346. Claude Code updates itself; restart a tab after it has."));
        assert!(!m.contains("Old"));
        assert!(release_notes_for(t, "9.9.9").starts_with("What's new in Claude Code 2.1.346:"));
    }

    #[test]
    fn context_sizes_parse_as_the_engine_takes_them() {
        assert_eq!(parse_tokens("150k"), Ok(Some(150_000)));
        assert_eq!(parse_tokens("1m"), Ok(Some(1_000_000)));
        assert_eq!(parse_tokens("1.5M"), Ok(Some(1_500_000)));
        assert_eq!(parse_tokens("200"), Ok(Some(200_000)), "the engine's shorthand");
        assert_eq!(parse_tokens("200000"), Ok(Some(200_000)));
        assert_eq!(parse_tokens("60_000"), Ok(Some(60_000)));
        assert_eq!(parse_tokens("auto"), Ok(None));
        assert!(parse_tokens("5k").is_err(), "under what the system prompt alone takes");
        assert!(parse_tokens("lots").is_err());
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b""), "");
    }

    #[test]
    fn input_cells_wrap_and_place_the_end() {
        // lm 2, width 10: first row text starts at 4 (after "> "), so 6 cells fit.
        let c = input_cells("abcdefgh", 2, 10);
        assert_eq!(c[0], (0, 0, 4));
        assert_eq!(c[6], (6, 1, 2));
        assert_eq!(*c.last().unwrap(), (8, 1, 4));
        let c = input_cells("a\nb", 2, 10);
        assert_eq!(c[2], (2, 1, 2));
        // A word that doesn't fit what's left of the row moves to the next, whole.
        let c = input_cells("ab cdef", 2, 10);
        assert_eq!(c[2], (2, 0, 6));
        assert_eq!(c[3], (3, 1, 2));
        // A space right at the edge stays behind: the next row starts with the word.
        let c = input_cells("abcdef ghi", 2, 10);
        assert_eq!(c[6], (6, 0, 10));
        assert_eq!(c[7], (7, 1, 2));
        // ...and typed last, the cursor waits at the next row's start.
        assert_eq!(*input_cells("abcdef ", 2, 10).last().unwrap(), (7, 1, 2));
        // A word longer than a row is still split at the edge.
        let c = input_cells("a bcdefghijkl", 2, 10);
        assert_eq!(c[2], (2, 0, 6));
        assert_eq!(c[6], (6, 1, 2));
    }

    #[test]
    fn palette_wrap_breaks_at_spaces() {
        assert_eq!(pal_wrap("hello world", 8), (5, 6));
        assert_eq!(pal_wrap("short", 8), (5, 5));
        assert_eq!(pal_wrap("abcdefghij", 4), (4, 4));
    }

    fn screen(g: &Grid, rows: i32, cols: i32) -> Vec<String> {
        (0..rows).map(|y| (0..cols).map(|x| g.cell(y, x).ch).collect::<String>().trim_end().to_string()).collect()
    }

    #[test]
    fn a_lit_option_and_its_page_read_on_their_pill_whatever_the_text_colours() {
        use crate::theme::{ColourMap, Content, Contrast, TEXT_COLOURS, TextColours, contrast_ratio};
        // Its dark text isn't held off the window's background (that lightened it to grey on
        // the pill), whatever the theme, its text colours and the contrast asked for.
        let (dark, light) = (0x111617, 0xf2eef6);
        let mut maps = vec![ColourMap::new(Content::Own), ColourMap::new(Content::ClaudeCode)];
        for c in [Contrast::Normal, Contrast::High, Contrast::Highest] {
            maps.push(ColourMap::new(Content::Own).with_text(Some(TextColours::terminal(false)), c, dark));
            maps.push(ColourMap::new(Content::Light).with_text(Some(TextColours::terminal(true)), c, light));
            maps.push(ColourMap::new(Content::Light).with_text(None, c, light));
            for t in TEXT_COLOURS {
                maps.push(ColourMap::new(if t.light { Content::Light } else { Content::Own }).with_text(Some(*t), c, if t.light { light } else { dark }));
            }
        }
        for (name, (.., pill, text, _)) in
            [("a question", ASK_COLOURS), ("a permission", PERM_COLOURS), ("work", tint_colours(Some(true))), ("personal", tint_colours(Some(false))), ("neither", tint_colours(None))]
        {
            for m in &maps {
                let r = contrast_ratio(m.fg(text), m.bg(pill));
                assert!(r >= 4.5, "{name}: {:06x} on {:06x} is {r:.2} : 1", m.fg(text), m.bg(pill));
            }
        }
    }

    #[test]
    fn a_handoff_prompt_takes_the_colour_of_the_option_hovered_or_lit() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let options = vec!["Send to personal · notes (tab 1)".to_string(), "Send to work · acme (tab 3)".into(), "Don't send it".into()];
        p.handoff = Some(HandoffAsk { id: 1, kind: AskKind::Out, question: "▌ Send it to which tab?".into(), body: "hi".into(), options, sel: 0, tints: vec![Some(false), Some(true), None] });
        let colours = |p: &Pane| p.prompt_view().unwrap().colours;
        assert_eq!(colours(&p), tint_colours(Some(false)));
        // The mouse over the work option: work's colour, though Enter still answers the lit one.
        p.prompt_hover = Some(1);
        assert_eq!(colours(&p), tint_colours(Some(true)));
        assert_eq!(p.prompt_view().unwrap().sel, 0);
        // The mouse gone, "don't send it" lit: neither account's colour.
        p.prompt_hover = None;
        p.handoff.as_mut().unwrap().sel = 2;
        assert_eq!(colours(&p), tint_colours(None));
    }

    #[test]
    fn a_permission_names_the_agent_that_asks() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        p.s.agents.system("task_started", &json!({"task_id": "a1", "tool_use_id": "call1", "task_type": "local_agent", "description": "alpha probe"}));
        let mut asked = |agent: Option<&str>| {
            let agent = agent.map(String::from);
            p.s.perm = Some(crate::protocol::PermissionRequest {
                request_id: "p1".into(),
                tool: "Write".into(),
                input: json!({"file_path": "c.txt"}),
                description: String::new(),
                suggestions: Vec::new(),
                agent,
            });
            p.prompt_view().unwrap().question
        };
        assert_eq!(asked(Some("a1")), "▌ alpha probe: Allow Write?  c.txt", "first: a long command would push it out");
        assert_eq!((asked(None).as_str(), asked(Some("a9")).as_str()), ("▌ Allow Write?  c.txt", "▌ Allow Write?  c.txt"));
    }

    /// A tab where Claude ran `cmd`, which said `out` (and failed, or didn't).
    fn ran(cmd: &str, out: &str, failed: bool) -> Pane {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut p = Pane::bare(Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {})), std::sync::Arc::new(|| {}));
        for (kind, text) in [(Kind::Tool, "Bash"), (Kind::Result, out)] {
            let mut b = Block::new(kind, text);
            (b.tool, b.tool_use_id, b.input, b.is_error) = (Some("Bash".into()), Some("t1".into()), Some(json!({"command": cmd})), failed && kind == Kind::Result);
            p.s.blocks.push(b);
        }
        p
    }

    /// The conversation's rows as drawn, and where the first is.
    fn body(p: &mut Pane) -> (Vec<String>, i32) {
        let mut g = Grid::new(40, 70);
        p.draw(&mut g, Instant::now());
        let (top, n) = (p.geo.hdr, p.view.len() as i32);
        (screen(&g, 40, 70)[top as usize..(top + n) as usize].iter().map(|l| l.trim_end().to_string()).collect(), top)
    }

    fn click(p: &mut Pane, y: i32, x: i32) {
        p.mouse(Mouse::Press { clicks: 1 }, y, x);
        p.mouse(Mouse::Release, y, x);
    }

    const FOUR: &str = "cargo build\ncargo test\ncargo fmt\ncargo doc";
    const EIGHT: &str = "o1\no2\no3\no4\no5\no6\no7\no8";

    #[test]
    fn with_neither_setting_commands_are_as_they_were() {
        let mut p = ran(FOUR, EIGHT, false);
        let (rows, top) = body(&mut p);
        assert_eq!(rows[0], "● $ cargo build");
        assert_eq!(rows.iter().filter(|r| r.contains("ctrl-o to expand")).count(), 2, "{rows:?}");
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0, rows, "the dot does nothing");
    }

    #[test]
    fn a_folded_command_takes_two_rows() {
        let folded = |cmd: &str, out: &str, failed: bool| {
            let mut p = ran(cmd, out, failed);
            p.fold_commands = true;
            body(&mut p).0
        };
        assert_eq!(folded(FOUR, EIGHT, false), ["● $ cargo build…", "  ⎿  … +11 lines  (ctrl-o to expand)"]);
        assert_eq!(folded(FOUR, EIGHT, true)[1], "  ⎿  failed  … +11 lines  (ctrl-o to expand)", "a failure doesn't hide");
        assert_eq!(folded("\n\nls", EIGHT, false), ["● $ ls", "  ⎿  … +8 lines  (ctrl-o to expand)"]);
        // What fits in two rows is there whole; a long line is cut, not wrapped.
        assert_eq!(folded("pwd", "/tmp\n", false), ["● $ pwd", "  ⎿  /tmp"]);
        assert_eq!(folded("true", "", false), ["● $ true", "  ⎿  (no output)"]);
        assert_eq!(folded("echo ok", "ok\n\n\n", false), ["● $ echo ok", "  ⎿  ok"]);
        // A command's other lines are said, however little it printed.
        assert_eq!(folded("cd x\nls", "ok", false), ["● $ cd x…", "  ⎿  … +2 lines  (ctrl-o to expand)"]);
        let long = folded(&format!("echo {}", "x".repeat(200)), "done", false);
        assert_eq!((long.len(), long[1].as_str()), (2, "  ⎿  done"));
        assert!(long[0].starts_with("● $ echo xxx") && long[0].ends_with("x…"), "{long:?}");
        assert_eq!(folded("cat x", &"y".repeat(200), false).len(), 2);
    }

    #[test]
    fn the_arrow_folds_and_opens_its_command() {
        let mut p = ran(FOUR, EIGHT, false);
        p.command_arrows = true;
        let (open, top) = body(&mut p);
        assert_eq!(open[0], "▾ $ cargo build");
        assert!(matches!(p.pointer(top, 0), Pointer::Hand));
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0, ["▸ $ cargo build…", "  ⎿  … +11 lines  (ctrl-o to expand)"]);
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0, open);
        // Folded from the start: the arrow opens it, and it stays open as others come.
        p.folds.clear();
        p.fold_commands = true;
        assert_eq!(body(&mut p).0.len(), 2);
        click(&mut p, top, 0);
        p.s.blocks.push(Block::new(Kind::Assistant, "Done."));
        assert_eq!(body(&mut p).0[..open.len()], open);
    }

    #[test]
    fn the_rest_of_a_folded_command_opens_in_full() {
        for arrows in [false, true] {
            let mut p = ran(FOUR, EIGHT, false);
            (p.fold_commands, p.command_arrows) = (true, arrows);
            let (folded, top) = body(&mut p);
            click(&mut p, top + 1, 8);
            let (rows, _) = body(&mut p);
            assert!(rows.len() == 12 && rows[3].ends_with("cargo doc") && rows[11].ends_with("o8"), "{rows:?}");
            // Its first row folds it again, dot or arrow.
            click(&mut p, top, 0);
            assert_eq!(body(&mut p).0, folded);
        }
    }

    #[test]
    fn ctrl_o_shows_folded_commands_too_and_folds_them_again() {
        let mut p = ran(FOUR, EIGHT, false);
        (p.fold_commands, p.command_arrows) = (true, true);
        let (folded, top) = body(&mut p);
        let o = |p: &mut Pane| p.key(Key::Char('o'), Mods { ctrl: true, ..Default::default() });
        o(&mut p);
        assert_eq!(body(&mut p).0.len(), 12);
        // One can be folded meanwhile.
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0, folded);
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0.len(), 12);
        // Back to how the setting has them, whatever was opened one at a time.
        o(&mut p);
        assert_eq!(body(&mut p).0, folded);
    }

    #[test]
    fn only_claudes_commands_fold() {
        let mut p = ran(FOUR, EIGHT, false);
        // One of your own (`!`), with no call's id; and another tool's.
        let mut r = Block::new(Kind::Result, EIGHT);
        r.tool = Some("Bash".into());
        p.s.blocks = vec![r];
        let mut b = Block::new(Kind::Tool, "Grep");
        (b.tool, b.tool_use_id, b.input) = (Some("Grep".into()), Some("t2".into()), Some(json!({"pattern": "x"})));
        p.s.blocks.push(b);
        let before = body(&mut p).0;
        (p.fold_commands, p.command_arrows) = (true, true);
        assert_eq!(body(&mut p).0, before);
    }

    #[test]
    fn a_click_on_a_cut_address_opens_the_command_not_a_wrong_page() {
        let url = "https://example.com/x";
        for cmd in [format!("open {url}\necho hi"), format!("open {url}/{}", "a".repeat(200))] {
            let mut p = ran(&cmd, EIGHT, false);
            p.fold_commands = true;
            let (_, top) = body(&mut p);
            p.mouse(Mouse::Press { clicks: 1 }, top, 12);
            let fx = p.mouse(Mouse::Release, top, 12);
            assert!(fx.open_link.is_none() && body(&mut p).0.len() > 2);
        }
        // A path cut at its dot isn't the file with the shorter name.
        let dir = std::env::temp_dir().join(format!("crud-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes");
        std::fs::write(&notes, "x").unwrap();
        let notes = notes.to_string_lossy().into_owned();
        // (The row is 70 columns: its lead 2, "$ " 2, and the mark 1. So the dot is its last.)
        let mut p = ran(&format!("{} {notes}.backup.txt and more", "x".repeat(70 - 5 - 2 - notes.len())), EIGHT, false);
        p.fold_commands = true;
        let (rows, top) = body(&mut p);
        let links = (0..70).filter(|x| p.link_at(top, *x).is_some()).count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(rows[0].ends_with("notes.…") && links == 0, "{rows:?}");
        // One that's all there is a link still.
        let mut p = ran(&format!("open {url} now\necho hi"), EIGHT, false);
        p.fold_commands = true;
        let (_, top) = body(&mut p);
        assert!(matches!(p.link_at(top, 12), Some((_, _, _, crate::links::Target::Url(u))) if u == url));
    }

    #[test]
    fn with_the_settings_turned_off_again_nothing_stays_folded() {
        let mut p = ran(FOUR, EIGHT, false);
        let (before, top) = body(&mut p);
        p.command_arrows = true;
        body(&mut p);
        click(&mut p, top, 0);
        assert_eq!(body(&mut p).0.len(), 2);
        p.command_arrows = false;
        assert_eq!(body(&mut p).0, before);
    }

    #[test]
    fn each_chat_has_its_own_folds() {
        let mut p = with_agents();
        let mut cmds = ran(FOUR, EIGHT, false).s.blocks;
        p.s.blocks = cmds.clone();
        cmds.iter_mut().for_each(|b| b.tool_use_id = Some("t2".into()));
        *p.s.chat_mut(Some("a1")) = cmds;
        p.fold_commands = true;
        let (_, top) = body(&mut p);
        click(&mut p, top, 0);
        let open = body(&mut p).0;
        assert!(open.len() > 2);
        p.show(Some("a1"));
        assert_eq!(body(&mut p).0.len(), 2);
        for _ in 0..2 {
            p.key(Key::Char('o'), Mods { ctrl: true, ..Default::default() });
        }
        p.show(None);
        assert_eq!(body(&mut p).0, open, "as it was left");
    }

    #[test]
    fn an_agents_command_in_the_main_chat_says_what_it_folds() {
        // (Its result isn't shown there at all.)
        let mut p = ran(FOUR, EIGHT, false);
        p.s.blocks.iter_mut().for_each(|b| b.parent = Some("call1".into()));
        let (before, top) = body(&mut p);
        p.command_arrows = true;
        body(&mut p);
        click(&mut p, top, 2);
        assert_eq!(body(&mut p).0, before, "no arrow, so nothing to click");
        p.fold_commands = true;
        assert_eq!(body(&mut p).0, ["  ⎿ $ cargo build…", "      … +3 lines  (ctrl-o to expand)"]);
        click(&mut p, top + 1, 8);
        assert!(body(&mut p).0.last().unwrap().ends_with("cargo doc"));
        click(&mut p, top, 2);
        assert_eq!(body(&mut p).0.len(), 2);
        // Only that setting folds it: with it off it's as before, arrows or not.
        p.fold_commands = false;
        assert_eq!(body(&mut p).0, before);
        // Two rows already: there whole.
        let mut p = ran("cd x\nls", EIGHT, false);
        p.s.blocks.iter_mut().for_each(|b| b.parent = Some("call1".into()));
        let before = body(&mut p).0;
        p.fold_commands = true;
        assert_eq!((before.len(), body(&mut p).0), (2, before));
    }

    #[test]
    fn a_folded_command_is_two_rows_at_any_width() {
        for stock in [false, true] {
            markup::set_stock(stock);
            for (cmd, out) in [(FOUR, EIGHT), ("grep -n x a.rs", "12:let x = 1;"), ("grep -rn x src", "src/a.rs:12:let x = 1;"), ("echo 日本語日本語", "日本語日本語日本語"), ("ls", "")]
            {
                let p = ran(cmd, out, true);
                for w in 12..90 {
                    let n = p.s.blocks.iter().map(|b| markup::block_lines_on(b, w, markup::Show { fold: true, ..Default::default() }).len()).collect::<Vec<_>>();
                    assert_eq!(n, [1, 1], "{cmd:?} at {w}, stock {stock}");
                }
            }
            let p = ran(FOUR, EIGHT, true);
            let note = |w: i32| markup::block_lines_on(&p.s.blocks[1], w, markup::Show { fold: true, ..Default::default() })[0].text();
            assert_eq!([note(44), note(43), note(18)], ["  ⎿  failed  … +11 lines  (ctrl-o to expand)", "  ⎿  failed  … +11 lines", "  ⎿  failed  … +1…"]);
            // (No narrower than anything's drawn, but it mustn't fall over.)
            for (cmd, w) in [("", 1), ("", 3), ("\n", 6), (FOUR, 1)] {
                markup::block_lines_on(&ran(cmd, "", false).s.blocks[0], w, markup::Show { fold: true, ..Default::default() });
            }
            let p = ran("pwd", "/tmp", false);
            let row = markup::block_lines_on(&p.s.blocks[0], 40, markup::Show { fold: true, ..Default::default() })[0].text();
            assert_eq!(row, if stock { "● Bash(pwd)" } else { "● $ pwd" });
        }
        markup::set_stock(false);
    }

    #[test]
    fn an_open_command_folds_from_its_mark_so_its_words_can_be_picked() {
        for arrows in [true, false] {
            let mut p = ran(FOUR, EIGHT, false);
            (p.command_arrows, p.fold_commands) = (arrows, !arrows);
            p.folds.insert("t1".into(), false);
            let (open, top) = body(&mut p);
            // A double click on a word.
            click(&mut p, top, 6);
            p.mouse(Mouse::Press { clicks: 2 }, top, 6);
            assert_eq!((body(&mut p).0, p.selection_text().as_deref()), (open, Some("cargo")));
            p.mouse(Mouse::Release, top, 6);
            assert!(matches!(p.pointer(top, 0), Pointer::Hand) && !matches!(p.pointer(top, 6), Pointer::Hand));
            click(&mut p, top, 0);
            assert_eq!(body(&mut p).0.len(), 2);
        }
    }

    #[test]
    fn a_command_opened_keeps_its_first_row_where_it_was() {
        for (clicked, gone) in [(0, false), (1, false), (1, true)] {
            let mut p = ran(FOUR, EIGHT, false);
            for i in 0..60 {
                p.s.blocks.push(Block::new(Kind::Assistant, format!("after {i}")));
                p.s.blocks.insert(0, Block::new(Kind::Assistant, format!("before {i}")));
            }
            p.fold_commands = true;
            let mut g = Grid::new(40, 70);
            let mut rows = |p: &mut Pane| {
                p.draw(&mut g, Instant::now());
                screen(&g, 40, 70)
            };
            p.scroll = 110;
            let at = |s: &[String], what: &str| s.iter().position(|l| l.contains(what)).map(|y| y as i32);
            let y = at(&rows(&mut p), "$ cargo build").expect("in view");
            // (Scrolled to where the call is just off the top, its result the first row.)
            let y = if gone {
                p.scroll -= (y - p.geo.hdr + 1) as usize;
                let s = rows(&mut p);
                assert!(at(&s, "$ cargo build").is_none());
                at(&s, "… +11 lines").unwrap() - 1
            } else {
                y
            };
            click(&mut p, y + clicked, 8);
            let s = rows(&mut p);
            let (what, row) = if gone { ("o1", y + 1) } else { ("$ cargo build", y) };
            assert_eq!(at(&s, what), Some(row), "clicked {clicked}, gone {gone}");
        }
    }

    #[test]
    fn a_command_at_work_folds_before_its_result() {
        let mut p = ran(FOUR, "", false);
        p.s.blocks.pop();
        (p.fold_commands, p.command_arrows) = (true, true);
        let (rows, top) = body(&mut p);
        assert_eq!(rows, ["▸ $ cargo build…"]);
        click(&mut p, top, 0);
        assert!(body(&mut p).0.len() > 2);
    }

    /// A tab whose Claude was asked "go", said "On it.", and has two agents at work: "alpha probe"
    /// (a1) and "beta probe" (a2).
    fn with_agents() -> Pane {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.agent_views = true;
        s.sink = Some(Vec::new());
        s.alive = true;
        s.push(Block::new(Kind::User, "go"));
        s.push(Block::new(Kind::Assistant, "On it."));
        for (id, call, what) in [("a1", "call1", "alpha probe"), ("a2", "call2", "beta probe")] {
            s.agents.system(
                "task_started",
                &json!({"task_id": id, "tool_use_id": call, "task_type": "local_agent", "description": what, "subagent_type": "general-purpose", "prompt": format!("Do the {what}.")}),
            );
        }
        Pane::bare(s, std::sync::Arc::new(|| {}))
    }

    /// What `p` shows on a screen of 24 rows by 100.
    fn drawn(p: &mut Pane) -> String {
        let mut g = Grid::new(24, 100);
        p.draw(&mut g, Instant::now());
        screen(&g, 24, 100).join("\n")
    }

    #[test]
    fn an_agents_chat_shows_only_its_own() {
        let mut p = with_agents();
        p.s.chat_mut(Some("a1")).push(Block::new(Kind::Assistant, "Looking at it now."));
        let main = drawn(&mut p);
        assert!(main.contains("On it.") && !main.contains("Looking at it now.") && !main.contains("esc: back"), "{main}");
        p.show(Some("a1"));
        assert_eq!(p.showing().map(|a| a.description.as_str()), Some("alpha probe"));
        let its = drawn(&mut p);
        assert!(its.contains("Do the alpha probe.") && its.contains("Looking at it now.") && !its.contains("On it."), "{its}");
        // Whose it is, how it stands, and the way back, on the line over the input box.
        let line = its.lines().find(|l| l.contains("alpha probe · running · ")).unwrap_or_else(|| panic!("{its}"));
        assert!(line.contains("esc: back"), "{line}");
        // What's typed and unread, and Claude's own words coming in, are the main chat's.
        p.s.waiting.push(crate::session::Waiting { uuid: "u".into(), text: "and hurry".into(), images: Vec::new() });
        assert!(!drawn(&mut p).contains("and hurry"));
        p.show(None);
        assert!(p.showing().is_none());
        assert!(drawn(&mut p).contains("and hurry"));
        // One that isn't there, or with the setting off: the main chat.
        p.show(Some("a9"));
        assert!(p.showing().is_none());
        p.s.agent_views = false;
        p.show(Some("a1"));
        assert!(p.showing().is_none());
    }

    #[test]
    fn each_chat_keeps_its_place() {
        let mut p = with_agents();
        for i in 0..60 {
            p.s.push(Block::new(Kind::Assistant, format!("main line {i}")));
            p.s.chat_mut(Some("a1")).push(Block::new(Kind::Assistant, format!("agent line {i}")));
        }
        let top = |p: &mut Pane| drawn(p).lines().find_map(|l| l.find(" line ").map(|_| l.trim().to_string())).unwrap();
        drawn(&mut p);
        p.scroll = 40;
        p.expanded.insert(1);
        let was = top(&mut p);
        p.show(Some("a1"));
        assert!(drawn(&mut p).contains("agent line 59"), "at its end, not where the main chat was");
        assert!(p.expanded.is_empty());
        p.scroll = 10;
        let its = top(&mut p);
        // More comes in both, and each is where it was.
        p.s.push(Block::new(Kind::Assistant, "main line 60"));
        p.s.chat_mut(Some("a1")).push(Block::new(Kind::Assistant, "agent line 60"));
        p.show(None);
        assert_eq!(top(&mut p), was);
        assert!(p.expanded.contains(&1));
        p.show(Some("a1"));
        assert_eq!(top(&mut p), its);
        // A note in the main chat is for when that's next shown: at its end.
        p.note(Kind::Sys, "said meanwhile");
        assert_eq!(top(&mut p), its);
        p.show(None);
        assert!(drawn(&mut p).contains("said meanwhile"));
    }

    #[test]
    fn esc_leaves_an_agents_chat_and_the_turn_goes_on() {
        let mut p = with_agents();
        p.s.busy = true;
        p.show(Some("a1"));
        assert!(!drawn(&mut p).contains("to interrupt"), "Esc doesn't, here");
        p.ed.paste("half a thought");
        let stops = |p: &Pane| p.s.sink.as_ref().unwrap().iter().filter(|v| v["request"]["subtype"] == "interrupt").count();
        // What's typed goes first (↑ brings it back), then the chat.
        p.key(Key::Esc, Mods::default());
        assert_eq!((p.ed.text(), p.showing().is_some(), stops(&p)), ("", true, 0));
        p.key(Key::Esc, Mods::default());
        assert_eq!((p.showing().is_some(), p.s.busy, stops(&p)), (false, true, 0));
        assert!(drawn(&mut p).contains("to interrupt"));
        p.key(Key::Esc, Mods::default());
        assert_eq!((p.s.busy, stops(&p)), (false, 1));
    }

    #[test]
    fn esc_leaves_an_agents_chat_with_vim_keys_too() {
        let mut p = with_agents();
        p.ed.set_vim(true);
        p.show(Some("a1"));
        let mut esc = || {
            p.key(Key::Esc, Mods::default());
            (p.ed.vim_mode(), p.showing().is_some())
        };
        // Out of insert mode first, then out of the chat.
        assert_eq!([esc(), esc()], [(Some("NORMAL"), true), (Some("NORMAL"), false)]);
    }

    #[test]
    fn the_way_back_is_said_only_when_esc_is_it() {
        let mut p = with_agents();
        p.show(Some("a1"));
        let mut said = |set: fn(&mut Pane), unset: fn(&mut Pane)| {
            set(&mut p);
            let is = drawn(&mut p).contains("esc: back");
            unset(&mut p);
            assert!(drawn(&mut p).contains("esc: back"));
            is
        };
        assert!(said(|_| (), |_| ()));
        assert!(!said(|p| p.ed.set("half a thought"), |p| p.ed.clear()), "Esc clears it");
        assert!(!said(|p| p.s.perm = Some(question("p1")), |p| p.s.perm = None), "Esc denies");
        assert!(!said(|p| p.find = Some(Find::default()), |p| p.find = None), "Esc closes it");
        assert!(!said(|p| p.rows_sel = Some(None), |p| p.rows_sel = None), "Esc leaves the rows");
        assert!(!said(|p| p.ed.set_vim(true), |p| p.ed.set_vim(false)), "Esc ends insert mode");
    }

    /// Claude's question `id`, whether it can write a file.
    fn question(id: &str) -> crate::protocol::PermissionRequest {
        crate::protocol::PermissionRequest { request_id: id.into(), tool: "Write".into(), input: json!({"file_path": "c.txt"}), description: String::new(), suggestions: Vec::new(), agent: None }
    }

    #[test]
    fn a_key_held_or_pressed_twice_answers_one_question() {
        for (k, said) in [(Key::Enter, "allow"), (Key::Esc, "deny")] {
            let mut p = with_agents();
            p.s.perm = Some(question("p1"));
            p.s.asks.push_back(question("p2"));
            let answers = |p: &Pane| {
                let sent = p.s.sink.iter().flatten().filter(|v| v["type"] == "control_response");
                sent.map(|v| format!("{} {}", v["response"]["request_id"].as_str().unwrap(), v["response"]["response"]["behavior"].as_str().unwrap())).collect::<Vec<_>>()
            };
            // Held: it comes again and again. The next question hasn't been read yet.
            for _ in 0..5 {
                p.key(k, Mods::default());
            }
            assert_eq!(answers(&p), [format!("p1 {said}")]);
            // Each of those starts the wait again.
            p.next_up = p.next_up.map(|t| t - SAME_PRESS);
            p.key(k, Mods::default());
            assert_eq!(answers(&p), [format!("p1 {said}"), format!("p2 {said}")]);
        }
    }

    #[test]
    fn a_macros_line_is_for_claude_whatever_chat_is_shown() {
        let mut p = with_agents();
        p.show(Some("a1"));
        p.run_line("run the tests");
        assert!(p.showing().is_none() && p.s.agents.get("a1").unwrap().waiting.is_empty());
        let sent = p.s.sink.iter().flatten().rfind(|v| v["type"] == "user").unwrap();
        assert_eq!(sent["message"]["content"], "run the tests");
    }

    #[test]
    fn a_note_made_while_an_agent_is_shown_is_said_there() {
        let mut p = with_agents();
        p.note(Kind::Sys, "said in main");
        assert!(p.toast.is_none());
        p.show(Some("a1"));
        p.note(Kind::Error, "couldn't do it\nand why");
        assert_eq!(p.toast.as_ref().map(|t| t.0.as_str()), Some("couldn't do it"));
        assert_eq!(p.s.blocks.last().unwrap().text, "couldn't do it\nand why", "the whole of it's in the main chat");
    }

    #[test]
    fn a_message_come_back_is_with_the_chat_it_was_for() {
        /// What was sent last comes back unread.
        fn back(p: &mut Pane) {
            let w = p.s.waiting.pop().unwrap();
            p.s.put_back.push((w.text, w.images));
            p.pump();
        }
        let shown = |p: &Pane| (p.showing().map(|a| a.id.clone()), p.ed.text().to_string());
        let mut p = with_agents();
        p.s.busy = true;
        // An agent's, while the main chat is shown; and Claude's, while an agent's is.
        p.s.tell_agent("a1", "also check the docs");
        back(&mut p);
        assert_eq!(shown(&p), (Some("a1".into()), "also check the docs".into()));
        p.ed.clear();
        p.s.submit("and hurry", Vec::new());
        back(&mut p);
        assert_eq!(shown(&p), (None, "and hurry".into()));
        // Something's typed already: it's for the chat that's shown.
        p.show(Some("a2"));
        p.s.tell_agent("a1", "also check the docs");
        back(&mut p);
        assert_eq!(shown(&p), (Some("a2".into()), "and hurry\nalso check the docs".into()));
    }

    #[test]
    fn a_transcript_read_back_while_an_agent_is_shown_leaves_both_right() {
        let mut p = with_agents();
        p.front = Some(2);
        drawn(&mut p);
        p.expanded.insert(1);
        p.show(Some("a1"));
        drawn(&mut p);
        let blocks = ["earlier", "and then", "go", "On it."].map(|t| Block::new(if t == "go" { Kind::User } else { Kind::Assistant }, t)).to_vec();
        p.took_transcript(blocks, false);
        assert_eq!(p.showing().map(|a| a.id.as_str()), Some("a1"));
        assert!(p.expanded.is_empty() && drawn(&mut p).contains("Do the alpha probe."));
        p.show(None);
        assert_eq!(p.expanded.iter().copied().collect::<Vec<_>>(), [3], "“On it.”, where it is now");
        let main = drawn(&mut p);
        assert!(["earlier", "and then", "On it."].iter().all(|t| main.contains(t)), "{main}");
    }

    #[test]
    fn find_and_copy_are_of_the_chat_shown() {
        let mut p = with_agents();
        p.s.chat_mut(Some("a1")).push(Block::new(Kind::Assistant, "A needle, and a needle."));
        let found = |p: &mut Pane| {
            p.find = Some(Find { query: "needle".into(), ..Find::default() });
            drawn(p);
            p.find.take().unwrap().hits.len()
        };
        assert_eq!(found(&mut p), 0);
        let mut fx = Fx::default();
        p.show(Some("a1"));
        assert_eq!(found(&mut p), 2);
        p.command("/copy", &mut fx);
        assert_eq!(fx.copy.as_deref(), Some("A needle, and a needle."));
        assert!(p.showing().is_some());
        p.show(None);
        p.command("/copy", &mut fx);
        assert_eq!(fx.copy.as_deref(), Some("On it."));
    }

    #[test]
    fn an_agent_gone_leaves_the_main_chat() {
        let mut p = with_agents();
        for off in [|p: &mut Pane| p.s.agents = Default::default(), |p: &mut Pane| p.s.agent_views = false] {
            p = with_agents();
            p.show(Some("a1"));
            drawn(&mut p);
            off(&mut p);
            assert!(p.pump(), "drawn again");
            assert!(p.showing().is_none() && drawn(&mut p).contains("On it."));
        }
        // Shown again, it starts afresh.
        p.s.agent_views = true;
        p.show(Some("a1"));
        assert!(drawn(&mut p).contains("Do the alpha probe."));
    }

    #[test]
    fn a_panel_in_an_agents_chat_takes_its_own_clicks() {
        let mut p = with_agents();
        let mut shown = Block::new(Kind::Result, "Shown.");
        shown.tool = Some(crate::tree::TOOL.into());
        shown.panel = Some(Arc::new(crate::panel::Panel::Tree(crate::tree::Tree::new(&json!({"nodes": ["one", "two"]})))));
        p.s.chat_mut(Some("a1")).push(shown);
        drawn(&mut p);
        assert!(p.bands().is_empty());
        p.show(Some("a1"));
        drawn(&mut p);
        // (A click names the block by its number, in the chat it was drawn from.)
        let b = p.bands().first().expect("the panel's rows").block;
        assert!(p.blocks()[b].panel.is_some());
    }

    /// The engine asked to `what` (a control request's subtype): the task each names.
    fn asked_of(p: &Pane, what: &str) -> Vec<String> {
        p.s.sink.iter().flatten().filter(|v| v["request"]["subtype"] == what).map(|v| v["request"]["task_id"].as_str().unwrap_or("").to_string()).collect()
    }

    fn task(id: &str, kind: &str, what: &str) -> crate::session::Task {
        crate::session::Task { id: id.into(), kind: kind.into(), description: what.into(), started: 0 }
    }

    /// Agent `id` ended with `status`, 12 seconds in and `ago` seconds ago.
    fn end_agent(p: &mut Pane, id: &str, status: &str, ago: i64) {
        let now = crate::agents::now_ms();
        p.s.agents.system("task_updated", &json!({"task_id": id, "patch": {"status": status, "end_time": now - ago * 1000}}));
        let a = p.s.agents.list.iter_mut().find(|a| a.id == id).unwrap();
        a.started = now - (ago + 12) * 1000;
    }

    #[test]
    fn tasks_enter_goes_to_the_agent() {
        let mut p = with_agents();
        p.s.tasks = vec![task("b1", "local_bash", "Run the tests"), task("a1", "local_agent", "alpha probe"), task("a2", "local_agent", "beta probe")];
        p.command("/tasks", &mut Fx::default());
        p.key(Key::Down, Mods::default());
        p.key(Key::Enter, Mods::default());
        assert_eq!(p.showing().map(|a| a.id.as_str()), Some("a1"));
        assert!(p.overlay.is_none() && asked_of(&p, "get_task_output").is_empty());
    }

    #[test]
    fn tasks_enter_on_a_shell_still_shows_its_output() {
        let mut p = with_agents();
        p.s.tasks = vec![task("b1", "local_bash", "Run the tests")];
        p.show(Some("a1"));
        p.command("/tasks", &mut Fx::default());
        p.key(Key::Enter, Mods::default());
        assert_eq!(asked_of(&p, "get_task_output"), ["b1"]);
        assert!(p.showing().is_none(), "it comes as a note in the main chat");
    }

    #[test]
    fn tasks_lists_ended_agents_after_running_work() {
        let labels = |p: &Pane| match &p.overlay {
            Some(Overlay::Choice { items, .. }) => items.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let mut p = with_agents();
        p.s.tasks = vec![task("b1", "local_bash", "Run the tests")];
        end_agent(&mut p, "a1", "failed", 90);
        // (Claude waits for beta: it's no background task, but it can be gone to.)
        p.command("/tasks", &mut Fx::default());
        let is = labels(&p);
        assert_eq!((is.len(), is[0].as_str(), is[2].as_str()), (3, "Run the tests · shell", "alpha probe · agent · failed · 12.0s"));
        assert!(is[1].starts_with("beta probe · agent · "), "{is:?}");
        // The latest to end first; and with nothing else, the list is of them.
        p.s.tasks.clear();
        end_agent(&mut p, "a2", "completed", 60);
        p.command("/tasks", &mut Fx::default());
        assert_eq!(labels(&p), ["beta probe · agent · finished · 12.0s", "alpha probe · agent · failed · 12.0s"]);
        // There's nothing to stop.
        p.key(Key::Del, Mods::default());
        assert!(p.overlay.is_some() && asked_of(&p, "stop_task").is_empty());
        p.key(Key::Enter, Mods::default());
        assert_eq!(p.showing().map(|a| a.id.as_str()), Some("a2"));
    }

    #[test]
    fn with_agent_views_off_tasks_says_where_to_turn_it_on() {
        let mut p = with_agents();
        p.s.agent_views = false;
        end_agent(&mut p, "a2", "completed", 60);
        p.s.tasks = vec![task("a1", "local_agent", "alpha probe")];
        p.command("/tasks", &mut Fx::default());
        assert!(matches!(&p.overlay, Some(Overlay::Choice { items, .. }) if items.len() == 1), "what's running, as before");
        p.key(Key::Enter, Mods::default());
        assert!(p.showing().is_none() && asked_of(&p, "get_task_output").is_empty());
        assert!(p.s.blocks.last().unwrap().text.contains("Settings › Behaviour"));
    }

    #[test]
    fn down_on_an_empty_prompt_goes_to_the_agents() {
        let mut p = with_agents();
        let main = drawn(&mut p);
        assert!(["● main", "○ alpha probe", "○ beta probe"].iter().all(|r| main.contains(r)), "{main}");
        let keys = |p: &mut Pane, ks: &[Key]| ks.iter().for_each(|k| _ = p.key(*k, Mods::default()));
        keys(&mut p, &[Key::Down, Key::Down, Key::Enter]);
        assert_eq!(p.showing().map(|a| a.id.as_str()), Some("a1"));
        assert!(p.rows_sel.is_none() && drawn(&mut p).contains("● alpha probe"));
        // Up from the first is the prompt again; so is Esc, which leaves no chat then.
        keys(&mut p, &[Key::Down, Key::Up]);
        assert!(p.rows_sel.is_none());
        keys(&mut p, &[Key::Down, Key::Esc]);
        assert!(p.rows_sel.is_none() && p.showing().is_some());
        // Del stops an agent at work, and is nothing for the main chat or one that ended.
        end_agent(&mut p, "a2", "completed", 1);
        keys(&mut p, &[Key::Down, Key::Del, Key::Down, Key::Del, Key::Down, Key::Del, Key::Down]);
        assert_eq!(asked_of(&p, "stop_task"), ["a1"]);
        assert_eq!(p.rows_sel, Some(Some("a2".into())), "the last one's the last");
        // Enter on the first: the main chat.
        keys(&mut p, &[Key::Up, Key::Up, Key::Enter]);
        assert!(p.showing().is_none());
    }

    #[test]
    fn down_while_going_through_history_stays_there() {
        let mut p = with_agents();
        p.ed.load_history(vec!["one".into(), "two".into()]);
        drawn(&mut p);
        let mut at = |k: Key| {
            p.key(k, Mods::default());
            (p.ed.text().to_string(), p.rows_sel.is_some())
        };
        assert_eq!([Key::Up, Key::Up, Key::Down, Key::Down].map(&mut at), [("two", false), ("one", false), ("two", false), ("", false)].map(|(t, r)| (t.to_string(), r)));
        assert_eq!(at(Key::Down), (String::new(), true), "past the newest: the rows");
    }

    #[test]
    fn a_click_on_a_row_shows_that_chat() {
        let mut p = with_agents();
        let row = |p: &mut Pane, what: &str| drawn(p).lines().position(|l| l.contains(what)).unwrap() as i32;
        let y = row(&mut p, "○ beta probe");
        assert!(matches!(p.pointer(y, 6), Pointer::Hand));
        p.mouse(Mouse::Press { clicks: 1 }, y, 6);
        assert_eq!(p.showing().map(|a| a.id.as_str()), Some("a2"));
        let y = row(&mut p, "○ main");
        p.mouse(Mouse::Press { clicks: 1 }, y, 6);
        assert!(p.showing().is_none());
    }

    #[test]
    fn typing_on_the_rows_goes_to_the_prompt() {
        let mut p = with_agents();
        drawn(&mut p);
        p.key(Key::Down, Mods::default());
        p.text("hi");
        assert_eq!((p.ed.text(), p.rows_sel.is_none()), ("hi", true));
        // With something typed, ↓ is the box's.
        p.key(Key::Down, Mods::default());
        assert!(p.rows_sel.is_none());
    }

    #[test]
    fn the_rows_give_way_in_a_short_window_and_to_questions() {
        let mut p = with_agents();
        let mut g = Grid::new(15, 100);
        p.draw(&mut g, Instant::now());
        assert!(!screen(&g, 15, 100).join("\n").contains("beta probe"));
        p.key(Key::Down, Mods::default());
        assert!(p.rows_sel.is_none(), "nothing to go to");
        assert!(drawn(&mut p).contains("beta probe"));
        p.key(Key::Down, Mods::default());
        p.s.perm = Some(crate::protocol::PermissionRequest {
            request_id: "p1".into(),
            tool: "Write".into(),
            input: json!({"file_path": "c.txt"}),
            description: String::new(),
            suggestions: Vec::new(),
            agent: None,
        });
        assert!(!drawn(&mut p).contains("beta probe") && p.rows_sel.is_none());
    }

    #[test]
    fn more_agents_than_rows_scroll() {
        let mut p = with_agents();
        for i in 3..13 {
            p.s.agents.system("task_started", &json!({"task_id": format!("a{i}"), "tool_use_id": format!("call{i}"), "task_type": "local_agent", "description": format!("probe {i}")}));
        }
        // Four rows of thirteen on a screen of 24.
        let s = drawn(&mut p);
        assert!(s.contains("● main") && s.contains("probe 3") && !s.contains("probe 4") && s.contains("+9 more"), "{s}");
        for _ in 0..13 {
            p.key(Key::Down, Mods::default());
        }
        let s = drawn(&mut p);
        assert!(s.contains("probe 12") && !s.contains("● main") && s.contains("+9 more"), "{s}");
        // The chat shown is in view when the keyboard isn't there.
        p.key(Key::Enter, Mods::default());
        assert!(drawn(&mut p).contains("● probe 12"));
    }

    #[test]
    fn with_agent_views_off_the_screen_is_as_it_was() {
        let mut with = with_agents();
        with.s.agent_views = false;
        let mut without = with_agents();
        without.s.agents = Default::default();
        assert_eq!(drawn(&mut with), drawn(&mut without));
        assert!(!with.agents_tick());
        with.key(Key::Down, Mods::default());
        assert!(with.rows_sel.is_none());
    }

    #[test]
    fn the_rows_times_go_on_while_nothing_else_happens() {
        let mut p = with_agents();
        p.agents_tick();
        assert!(!p.agents_tick());
        p.s.agents.list[0].started -= 1000;
        assert!(p.agents_tick(), "a second more");
        // Ended and gone from the rows: drawn once more, then still.
        for id in ["a1", "a2"] {
            end_agent(&mut p, id, "completed", 31);
        }
        assert!(p.agents_tick() && !p.agents_tick());
    }

    #[test]
    fn typing_in_an_agents_chat_messages_it() {
        let mut p = with_agents();
        p.show(Some("a1"));
        assert!(drawn(&mut p).contains("message alpha probe"), "{}", drawn(&mut p));
        p.text("also check the docs");
        p.key(Key::Enter, Mods::default());
        assert_eq!(p.s.agents.get("a1").unwrap().waiting[0].text, "also check the docs");
        assert!(p.ed.is_empty() && p.showing().is_some());
        // It's in the agent's chat; the main one has what Claude was asked.
        assert!(drawn(&mut p).contains("also check the docs"));
        assert!(p.s.blocks.last().unwrap().text.starts_with("I'm looking at your agent"));
        // With no engine: said in the main chat, as for any message.
        p.s.alive = false;
        p.text("hello?");
        p.key(Key::Enter, Mods::default());
        assert!(p.showing().is_none() && p.s.blocks.last().unwrap().text.contains("no engine"));
    }

    #[test]
    fn commands_in_an_agents_chat_are_the_conversations() {
        let mut p = with_agents();
        for line in ["/cost", "!true", "/an-engines-own"] {
            p.show(Some("a1"));
            assert!(p.showing().is_some());
            p.text(line);
            p.menu = None;
            p.key(Key::Enter, Mods::default());
            assert!(p.showing().is_none(), "{line}: what it says is in the main chat");
            assert!(p.s.agents.get("a1").unwrap().waiting.is_empty(), "{line}");
            p.s.busy = false;
        }
    }

    #[test]
    fn a_picture_for_an_agent_stays_in_the_box() {
        let mut p = with_agents();
        p.show(Some("a1"));
        p.images.push(Image { media_type: "image/png".into(), data: "AAAA".into() });
        p.ed.paste("[Image #1] like this");
        p.key(Key::Enter, Mods::default());
        assert_eq!((p.ed.text(), p.images.len()), ("[Image #1] like this", 1));
        assert!(p.toast.as_ref().is_some_and(|(t, _)| t.contains("Pictures")));
        assert!(p.s.agents.get("a1").unwrap().waiting.is_empty() && p.s.sink.as_ref().unwrap().is_empty());
    }

    #[test]
    fn claudes_guess_at_whats_next_is_for_the_main_chat() {
        let mut p = with_agents();
        p.s.suggestion = Some("commit it".into());
        p.show(Some("a1"));
        assert!(!drawn(&mut p).contains("commit it"));
        p.key(Key::Tab, Mods::default());
        assert!(p.ed.is_empty());
        p.show(None);
        assert!(drawn(&mut p).contains("commit it"));
    }

    #[test]
    fn slash_open_finds_a_file_by_name_and_its_line() {
        let d = std::env::temp_dir().join(format!("crud-ui-open-{}", std::process::id()));
        std::fs::create_dir_all(d.join("src/net")).unwrap();
        for f in ["src/lib.rs", "src/net/mod.rs", "mod.rs"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let s = Session::new(account, d.clone(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let typed = |p: &mut Pane, t: &str| {
            p.ed.set(t);
            p.key(Key::Enter, Mods::default())
        };
        assert_eq!(typed(&mut p, "/open lib.rs:3").view, Some((d.join("src/lib.rs"), Some(3))), "found below");
        assert_eq!(typed(&mut p, "/open mod.rs").view, Some((d.join("mod.rs"), None)), "the tab's folder first");
        assert_eq!(typed(&mut p, "/open net/mod.rs").view, Some((d.join("src/net/mod.rs"), None)));
        assert!(typed(&mut p, "/open nothing.rs").view.is_none());
        assert!(p.s.blocks.last().unwrap().text.contains("No file called nothing.rs"));
        assert!(typed(&mut p, "/open src").view.is_none());
        assert!(p.s.blocks.last().unwrap().text.contains("is a folder"));
        assert!(p.s.blocks.iter().all(|b| b.kind != Kind::User), "nothing went to Claude");
        // The git page: the history, or the changes not committed first; of the tab's folder, or
        // one named (a path, or a folder found as /files finds it; a file: its folder).
        assert_eq!(typed(&mut p, "/git").git, Some((None, false)));
        assert_eq!(typed(&mut p, "/diff").git, Some((None, true)));
        assert_eq!(typed(&mut p, "/git src").git, Some((Some(d.join("src")), false)));
        assert_eq!(typed(&mut p, &format!("/diff {}", d.join("src/net").display())).git, Some((Some(d.join("src/net")), true)));
        assert_eq!(typed(&mut p, "/git src/lib.rs").git, Some((Some(d.join("src")), false)));
        assert_eq!(typed(&mut p, "/git nowhere-at-all").git, None);
        assert!(p.s.blocks.last().unwrap().text.contains("No folder called nowhere-at-all"));
        assert!(p.s.blocks.iter().all(|b| b.kind != Kind::User));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn slash_send_alone_sends_the_next_message_and_esc_cancels() {
        let account = crate::config::Account { name: "work".into(), config_dir: Some("/nonexistent".into()), work: true };
        let s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let none = Mods::default();
        let typed = |p: &mut Pane, t: &str| {
            p.ed.set(t);
            p.key(Key::Enter, Mods::default())
        };
        // /send alone: the mode, and main is asked where it'd go. Any account can send.
        let fx = typed(&mut p, "/send");
        assert_eq!(fx.send, Some((None, String::new())));
        assert!(p.sending.is_some());
        // The next message goes to another tab, not to Claude.
        let fx = typed(&mut p, "what's left on the checklist?");
        assert_eq!(fx.send, Some((None, "what's left on the checklist?".to_string())));
        assert!(p.sending.is_none());
        assert!(p.s.blocks.last().unwrap().text.contains("to another tab: what's left"));
        // Esc on an empty box leaves the mode; the next message is Claude's again.
        typed(&mut p, "/send @personal");
        assert_eq!(p.sending.as_ref().and_then(|m| m.only.as_deref()), Some("personal"));
        p.key(Key::Esc, none);
        assert!(p.sending.is_none());
        // With the message right after it, it's sent at once; @who narrows where.
        let fx = typed(&mut p, "/send @2 run the tests");
        assert_eq!(fx.send, Some((Some("2".to_string()), "run the tests".to_string())));
        assert!(p.s.blocks.last().unwrap().text.contains("to tab 2: run the tests"));
        let fx = typed(&mut p, "/send run the tests");
        assert_eq!(fx.send, Some((None, "run the tests".to_string())));
        let fx = typed(&mut p, "/send @work run the tests");
        assert_eq!(fx.send, Some((Some("work".to_string()), "run the tests".to_string())));
        // /send @ offers the accounts and tabs main listed, not files.
        p.peers = vec![("@personal".into(), "personal account".into()), ("@work".into(), "work account".into()), ("@1".into(), "tab 1".into())];
        p.ed.set("/send @p");
        p.menu_update();
        let items: Vec<&str> = p.menu.as_ref().map(|m| m.items.iter().map(|(n, _)| n.as_str()).collect()).unwrap_or_default();
        assert_eq!(items, vec!["@personal"]);
    }

    #[test]
    fn the_working_line_reddens_when_claude_is_quiet() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let t0 = Instant::now();
        s.blocks.push(Block::new(Kind::User, "go"));
        (s.busy, s.turn_started) = (true, Some(t0));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        // The glyph's colour, and the light's, at `secs` into the turn.
        let mut at = |p: &mut Pane, secs: f64| {
            p.draw(&mut g, t0 + Duration::from_secs_f64(secs));
            let row = (0..30).find(|&y| (0..100).map(|x| g.cell(y, x).ch).collect::<String>().contains("esc to interrupt")).expect("the working line");
            let sheen = g.sheens().iter().find(|s| s.y == row).expect("its light");
            assert_eq!(Some(sheen.ramp[1]), g.cell(row, 0).fg.get());
            sheen.ramp[1]
        };
        // The word's colour (the turn's first word's, then the fourth's, after 54 s).
        let turn = p.turn_number();
        let hue = |step: usize| TONES[(turn * 11 + step) % TONES.len()].0;
        assert_eq!(at(&mut p, 0.0), hue(0));
        assert_eq!(at(&mut p, 2.5), hue(0), "not yet");
        assert_eq!(at(&mut p, 9.0), STALL_RED, "nothing for 9 s");
        // Words come: back at once.
        p.s.turn_bytes += 40;
        assert_eq!(at(&mut p, 9.1), hue(0));
        // Waiting on a tool isn't quiet, however long it runs.
        p.s.blocks.push(Block { tool_use_id: Some("t1".into()), ..Block::new(Kind::Tool, "Bash") });
        assert_eq!(at(&mut p, 10.0), hue(0));
        assert_eq!(at(&mut p, 60.0), hue(3));
        assert!(p.shimmering, "the window draws often for it");
    }

    #[test]
    fn the_lines_light_flows_without_cuts() {
        // Frame to frame (50 a second), no part of the line jumps: lights come and go by fading
        // or moving, never popping in or out.
        let w = 100.0;
        for kind in LINE_LIGHTS {
            let at = |t: f64, x: f32| line_light(kind, w, t).at(x);
            for i in 0..1500 {
                let t = i as f64 * 0.02;
                for x in 0..100 {
                    let d = (at(t + 0.02, x as f32) - at(t, x as f32)).abs();
                    assert!(d < 0.15, "{kind:?} jumps by {d} at column {x}, {t:.2} s in");
                }
            }
        }
    }

    #[test]
    fn a_new_word_takes_over_without_a_cut() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let t0 = Instant::now();
        s.blocks.push(Block::new(Kind::User, "go"));
        (s.busy, s.turn_started) = (true, Some(t0));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        // Each light (the words', the line's), either side of the word changing at 18 s.
        let mut lights = |secs: f64| {
            p.s.turn_bytes += 40;
            p.draw(&mut g, t0 + Duration::from_secs_f64(secs));
            g.sheens().to_vec()
        };
        let (before, after) = (lights(17.98), lights(18.0));
        assert_eq!(before.len(), 2);
        for (a, b) in before.iter().zip(&after) {
            assert_eq!(a.y, b.y);
            for x in a.x0.max(b.x0)..a.x1.min(b.x1) {
                let d = (a.lit(x as f32) - b.lit(x as f32)).abs();
                assert!(d < 0.15, "row {}: a jump of {d} at column {x}", a.y);
            }
        }
        // And once it's in, the new word's look is all its own.
        let later = lights(18.0 + CHANGE_SECS);
        assert!(later.iter().all(|s| s.was.is_none_or(|(_, k)| k >= 1.0)));
    }

    #[test]
    fn a_reply_coming_in_is_laid_out_a_piece_at_a_time() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::User, "go"));
        s.blocks.push(Block::new(Kind::Assistant, ""));
        s.busy = true;
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 60);
        let now = Instant::now();
        let reply = "First, some words.\n\n```sh\nls\n\nls -l\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nThen more words, enough of them to wrap at this width.\n\nDone.";
        let whole = |p: &Pane| markup::block_lines(&p.s.blocks[1], p.laid_w, false);
        for (k, piece) in reply.split_inclusive(' ').enumerate() {
            p.s.blocks[1].text.push_str(piece);
            p.draw(&mut g, now + Duration::from_millis(40 * k as u64));
            let c = p.cache[1].as_ref().expect("laid out");
            assert!(c.grown.is_some(), "a piece at a time");
            assert_eq!(c.lines, whole(&p), "after {:?}", p.s.blocks[1].text);
        }
        assert!(p.cache[1].as_ref().and_then(|c| c.grown).is_some_and(|g| g.rows > 0), "most of it kept");
        // The turn over: laid out whole, the same.
        p.s.busy = false;
        p.draw(&mut g, now + Duration::from_secs(60));
        let c = p.cache[1].as_ref().expect("laid out");
        assert!(c.grown.is_none());
        assert_eq!(c.lines, whole(&p));
    }

    #[test]
    fn messages_are_stamped_with_their_time_when_claude_code_says_so() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let at = crate::protocol::parse_iso("2026-12-13T01:23:00Z").unwrap();
        for (kind, text) in [(Kind::User, "hello"), (Kind::Assistant, "Hi there."), (Kind::Sys, "a note")] {
            s.blocks.push(Block { at: Some(at), ..Block::new(kind, text) });
        }
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(24, 80);
        let now = Instant::now();
        let text = |g: &Grid, y: i32| (0..80).map(|x| g.cell(y, x).ch).collect::<String>();
        let stamped = |g: &Grid| (0..24).map(|y| text(g, y)).filter(|l| l.trim_end().ends_with("01:23")).collect::<Vec<_>>();
        p.draw(&mut g, now);
        assert!(stamped(&g).is_empty(), "off unless Claude Code's setting is on");
        p.s.settings_detail = Some(json!({"effective": {"showMessageTimestamps": true, "timeFormat": "24-hour-utc"}}));
        p.draw(&mut g, now);
        let rows = stamped(&g);
        assert_eq!(rows.len(), 2, "your message and Claude's, not notes: {rows:?}");
        assert!(rows[0].contains("hello") && rows[1].contains("Hi there."), "{rows:?}");
        assert!(rows.iter().all(|l| l.chars().nth(78) == Some('3')), "at the right, short of the edge: {rows:?}");
        // A format jiff can't use: no time rather than a crash.
        assert_eq!(stamp(at, "%H:%M %", &jiff::tz::TimeZone::UTC), "");
        assert_eq!(stamp(at, "%I:%M %p", &jiff::tz::TimeZone::UTC), "01:23 AM");
    }

    #[test]
    fn the_status_word_ripples_when_it_changes_and_glints_while_claude_works() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.alive = true;
        s.status = "idle".into();
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(24, 120);
        let lit =
            |g: &Grid, word: &str| g.sheens().iter().find(|sh| (0..120).map(|x| g.cell(sh.y, x).ch).collect::<String>().trim_end().ends_with(word) && sh.x1 - sh.x0 == word.len() as i32).copied();
        let t0 = Instant::now();
        // The first word seen is just there.
        p.draw(&mut g, t0);
        assert!(lit(&g, "idle").is_none());
        // Changed: a ripple goes through it, its letters rising, and it's drawn often meanwhile.
        p.s.status = "tool".into();
        p.draw(&mut g, t0 + Duration::from_millis(10));
        let first = lit(&g, "tool").expect("a ripple");
        assert!(first.lift > 0.0 && p.shimmering && p.animating());
        p.draw(&mut g, t0 + Duration::from_millis(300));
        let later = lit(&g, "tool").expect("still rippling");
        let at = |sh: crate::grid::Sheen| if let crate::grid::Light::Band { at, .. } = sh.light { at } else { f32::NAN };
        assert!(at(later) > at(first), "it moves along");
        // Done, and idle: still. Working: a glint now and then, its letters staying put.
        p.draw(&mut g, t0 + Duration::from_millis(2000));
        assert!(lit(&g, "tool").is_none());
        p.s.busy = true;
        let glints = (0..40).filter_map(|k| {
            p.draw(&mut g, t0 + Duration::from_millis(2000 + k * 100));
            lit(&g, "tool")
        });
        let glints: Vec<_> = glints.collect();
        assert!(!glints.is_empty() && glints.len() < 40 && glints.iter().all(|sh| sh.lift == 0.0), "{}", glints.len());
    }

    #[test]
    fn a_conversation_can_be_named_before_its_first_message() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        // What the engine is sent, by what it has said of its commands (None: nothing yet).
        let sent = |commands: Option<&[&str]>| {
            let mut s = Session::new(account.clone(), "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
            (s.alive, s.sink) = (true, Some(Vec::new()));
            s.init = commands.map(|c| crate::protocol::InitReply { commands: c.iter().map(|c| (c.to_string(), String::new())).collect(), ..Default::default() });
            let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
            p.pending_name = Some("from --name".into());
            p.run_line("/rename install guide");
            let said = p.s.sink.iter().flatten().filter(|v| v["type"] == "user").map(|v| v["message"]["content"].as_str().unwrap().to_string()).collect::<Vec<_>>();
            (said, p.pending_name)
        };
        let named = (vec!["/rename install guide".to_string()], None);
        assert_eq!(sent(Some(&["rename"])), named, "and --name's, still to be given, doesn't undo it");
        assert_eq!(sent(None), named, "typed while the engine starts");
        // One without /rename: it's named here, once it has an id.
        assert_eq!(sent(Some(&["compact"])), (vec![], Some("from --name".into())));
    }

    #[test]
    fn the_footer_counts_down_the_prompt_cache_once_a_turn_has_ended() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::User, "hello"));
        s.blocks.push(Block::new(Kind::Assistant, "Hi there."));
        s.alive = true;
        s.status = "idle".into();
        s.context_tokens = 50_000;
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(24, 120);
        let now = crate::session::now_secs();
        let line = |g: &Grid, y: i32| (0..120).map(|x| g.cell(y, x).ch).collect::<String>();
        let footer = |p: &mut Pane, g: &mut Grid| {
            p.draw(g, Instant::now());
            (0..24).map(|y| line(g, y)).find(|l| l.trim_end().ends_with("idle")).unwrap_or_default()
        };
        // The colour the time is drawn in.
        let at = |g: &Grid| {
            let y = (0..24).find(|&y| line(g, y).contains("cache"))?;
            let x = line(g, y).chars().collect::<Vec<_>>().windows(5).position(|w| w.iter().collect::<String>() == "cache")?;
            g.cell(y, x as i32).fg.get()
        };
        // Before any turn here (and nothing resumed with a time): nothing to count.
        assert!(!footer(&mut p, &mut g).contains("cache"));
        // Ten minutes after the turn, on a plan: fifty left, quietly.
        p.s.cache_from = Some(now - 600);
        let l = footer(&mut p, &mut g);
        assert!(l.trim_end().ends_with("cache 50m · idle"), "{l:?}");
        assert_eq!(at(&g), Some(COL_DIM));
        // The last ten minutes, amber; then gone.
        p.s.cache_from = Some(now - 3000);
        let l = footer(&mut p, &mut g);
        assert!(l.contains("cache 10m · idle"), "{l:?}");
        assert_eq!(at(&g), Some(COL_WARN));
        p.s.cache_from = Some(now - 3601);
        let l = footer(&mut p, &mut g);
        assert!(l.contains("cache gone · idle"), "{l:?}");
        // Five minutes when Claude Code is set so, or on extra usage.
        p.s.cache_from = Some(now - 60);
        p.s.settings_detail = Some(json!({"effective": {"promptCacheTtl": "5m"}}));
        assert!(footer(&mut p, &mut g).contains("cache 4m · idle"));
        p.s.settings_detail = Some(json!({"effective": {"promptCacheTtl": "1h", "env": {"CLAUDE_CODE_PROMPT_CACHE_TTL": "5m"}}}));
        assert!(footer(&mut p, &mut g).contains("cache 4m · idle"), "the variable wins");
        p.s.settings_detail = None;
        p.s.overage = true;
        assert!(footer(&mut p, &mut g).contains("cache 4m · idle"));
        p.s.overage = false;
        // A conversation resumed: from Claude's last reply.
        p.s.cache_from = None;
        p.s.blocks[1].at = Some(now - 120);
        assert!(footer(&mut p, &mut g).contains("cache 58m · idle"));
        // Not while Claude works, nor for a small conversation.
        p.s.context_tokens = 12_000;
        assert!(!footer(&mut p, &mut g).contains("cache"));
        p.s.context_tokens = 50_000;
        p.s.busy = true;
        assert_eq!(p.cache_left(now), None);
        p.s.busy = false;
        // Idle, it's drawn again when the minute changes, not before.
        assert!(p.cache_tick());
        assert!(!p.cache_tick());
        p.s.blocks[1].at = Some(now - 180);
        assert!(p.cache_tick());
    }

    #[test]
    fn claudes_guess_at_whats_next_shows_in_the_empty_box_and_tab_takes_it() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::Assistant, "Done: the tests pass."));
        s.suggestion = Some("commit it".into());
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(24, 80);
        let now = Instant::now();
        p.draw(&mut g, now);
        let text = |g: &Grid, y: i32| (0..80).map(|x| g.cell(y, x).ch).collect::<String>();
        assert!((0..24).any(|y| text(&g, y).contains("commit it  tab")), "shown, with its key");
        // Typed over, it's gone; emptied again, back.
        p.text("x");
        p.draw(&mut g, now);
        assert!(!(0..24).any(|y| text(&g, y).contains("commit it")), "not over what's typed");
        p.key(Key::Backspace, Mods::default());
        p.key(Key::Tab, Mods::default());
        assert_eq!(p.ed.text(), "commit it", "Tab takes it");
        assert_eq!(p.s.suggestion, None);
        // While Claude works, none.
        p.ed.clear();
        (p.s.suggestion, p.s.busy) = (Some("commit it".into()), true);
        p.draw(&mut g, now);
        assert!(!(0..24).any(|y| text(&g, y).contains("commit it")), "not while Claude works");
        p.key(Key::Tab, Mods::default());
        assert!(p.ed.is_empty());
    }

    #[test]
    fn the_light_takes_in_the_time_and_tokens_but_not_the_keys() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let t0 = Instant::now();
        s.blocks.push(Block::new(Kind::User, "go"));
        (s.busy, s.turn_started, s.turn_bytes) = (true, Some(t0), 3600);
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        // (The count eases up: a frame before, to settle.)
        p.draw(&mut g, t0 + Duration::from_secs(1));
        p.draw(&mut g, t0 + Duration::from_secs(5));
        let text = |y: i32| (0..100).map(|x| g.cell(y, x).ch).collect::<String>();
        let row = (0..30).find(|&y| text(y).contains("esc to interrupt")).expect("the working line");
        let line = text(row);
        assert!(line.contains("… 5s · ↓ 1.0k tokens  (esc to interrupt)"), "{line}");
        let sheen = g.sheens().iter().find(|s| s.y == row).expect("its light");
        let col = |pat: &str| line[..line.find(pat).unwrap()].chars().count() as i32;
        assert_eq!(sheen.x0, 2, "from the word");
        assert_eq!(sheen.x1, col("  ("), "to the end of the tokens");
    }

    #[test]
    fn a_toast_sits_at_the_working_lines_end_or_in_the_line_above_the_input() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let t0 = Instant::now();
        s.blocks.push(Block::new(Kind::User, "go"));
        (s.busy, s.turn_started) = (true, Some(t0));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        let text = |g: &Grid, y: i32| (0..100).map(|x| g.cell(y, x).ch).collect::<String>();
        // Working: flush right on the working line, after its words.
        p.toast_for("✓ copied", Duration::from_secs(60));
        p.draw(&mut g, t0 + Duration::from_secs(1));
        let row = (0..30).find(|&y| text(&g, y).contains("esc to interrupt")).expect("the working line");
        let line = text(&g, row);
        assert!(line.trim_end().ends_with("✓ copied"), "{line}");
        assert_eq!(g.cell(row, 99).ch, 'd', "flush right");
        assert_eq!((0..30).filter(|&y| text(&g, y).contains("✓ copied")).count(), 1, "once");
        // Too long to fit beside it: in the line above instead, the line going on either side.
        p.toast_for("w".repeat(80), Duration::from_secs(60));
        p.draw(&mut g, t0 + Duration::from_secs(2));
        let y = (0..30).find(|&y| text(&g, y).contains(&"w".repeat(80))).expect("the toast");
        assert!(y < row && text(&g, y).starts_with('─') && text(&g, y).trim_end().ends_with("w ──"), "{}", text(&g, y));
        // Not working: in the line above the input.
        p.s.busy = false;
        p.toast_for("Stashed", Duration::from_secs(60));
        p.draw(&mut g, t0 + Duration::from_secs(3));
        let y = (0..30).find(|&y| text(&g, y).contains("Stashed")).expect("the toast");
        assert!(text(&g, y).trim_end().ends_with("─ Stashed ──"), "{}", text(&g, y));
    }

    #[test]
    fn the_working_line_doesnt_show_through_the_slash_menu() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let t0 = Instant::now();
        s.blocks.push(Block::new(Kind::User, "go"));
        (s.busy, s.turn_started, s.turn_bytes) = (true, Some(t0), 3600);
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(30, 100);
        let text = |g: &Grid, y: i32| (0..100).map(|x| g.cell(y, x).ch).collect::<String>();
        // Each of the turn's looks (some spin a drawn spinner, all light their words).
        for k in 0..12 {
            let at = t0 + Duration::from_secs_f64(1.0 + k as f64 * WORD_SECS);
            p.draw(&mut g, at);
            let row = (0..30).find(|&y| text(&g, y).contains("esc to interrupt")).expect("the working line");
            assert!(g.sheens().iter().any(|s| s.y == row));
            p.text("/");
            p.draw(&mut g, at);
            assert!(!text(&g, row).contains("esc to interrupt"), "the menu is over it: {}", text(&g, row));
            let menu = *g.panels().iter().find(|m| m.y0 <= row as f32 && m.y1 >= (row + 1) as f32).expect("the menu's panel");
            let input = g.panels().iter().find(|b| b.fill == crate::theme::INPUT_FILL).expect("the input box");
            assert_eq!((menu.x0, menu.x1), (input.x0, input.x1), "the menu's sides are the input box's");
            assert!(!g.spinners().iter().any(|s| s.y == row && (s.x as f32) >= menu.x0 && (s.x as f32) < menu.x1), "no spinner over it");
            for s in g.sheens().iter().filter(|s| s.y == row) {
                assert!(s.x1 as f32 <= menu.x0 || s.x0 as f32 >= menu.x1, "no light over it: {:?} under {menu:?}", (s.x0, s.x1));
            }
            p.key(Key::Esc, Mods::default());
            p.ed.clear();
        }
    }

    #[test]
    fn find_catches_up_a_piece_a_frame_and_keeps_what_it_found() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        for i in 0..3000 {
            let w = if i % 1000 == 0 {
                "needles"
            } else if i % 500 == 0 {
                "needle"
            } else {
                "hay"
            };
            s.blocks.push(Block::new(Kind::Assistant, format!("block{i:04} {w} alpha beta gamma")));
        }
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let now = Instant::now();
        let mut g = Grid::new(40, 120);
        p.draw(&mut g, now);
        p.find = Some(Find { query: "needle".into(), ..Find::default() });
        let mut frames = 0;
        p.draw(&mut g, now);
        while p.stale {
            p.draw(&mut g, now);
            frames += 1;
            assert!(frames < 10_000);
        }
        let f = p.find.as_ref().unwrap();
        assert_eq!(f.hits.len(), 6, "all of them, once laid out");
        assert_eq!(f.cur.map(|c| f.at[c].0), Some(2500), "the nearest the bottom, kept as what's above was laid out");
        // Typed on: what matched is looked through again.
        p.find.as_mut().unwrap().query.push('s');
        p.draw(&mut g, now);
        assert_eq!(p.find.as_ref().unwrap().hits.len(), 3);
        // Back: everything again.
        p.find.as_mut().unwrap().query.pop();
        p.draw(&mut g, now);
        assert_eq!(p.find.as_ref().unwrap().hits.len(), 6);
    }

    #[test]
    fn resizing_keeps_the_top_line_and_catches_up_later() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        for i in 0..3000 {
            s.blocks.push(Block::new(Kind::Assistant, format!("block{i:04} alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau")));
        }
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let now = Instant::now();
        let mut g = Grid::new(40, 120);
        p.draw(&mut g, now);
        while p.stale {
            p.draw(&mut g, now);
        }
        // Scroll to the middle and note the top line's block.
        for _ in 0..1000 {
            p.mouse(Mouse::Wheel(1), 10, 10);
        }
        p.draw(&mut g, now);
        let top = |g: &Grid, hdr: i32, cols: i32| (0..cols).map(|x| g.cell(hdr, x).ch).collect::<String>();
        let id = |t: &str| t.find("block").map(|i| t[i..i + 9].to_string());
        let mut row = p.geo.hdr;
        while id(&top(&g, row, 120)).is_none() {
            row += 1;
        }
        let before = id(&top(&g, row, 120)).unwrap();
        // Narrower: the same block is still at that row, right away and after catching up.
        g.resize(40, 50);
        let t = Instant::now();
        p.draw(&mut g, now);
        let first_frame = t.elapsed();
        assert_eq!(id(&top(&g, row, 50)).as_deref(), Some(before.as_str()), "first frame");
        let mut frames = 0;
        while p.stale {
            p.draw(&mut g, now);
            frames += 1;
            assert!(frames < 10_000);
        }
        let shown = (row..row + 3).filter_map(|r| id(&top(&g, r, 50))).next();
        assert_eq!(shown.as_deref(), Some(before.as_str()), "after catching up ({frames} frames)");
        assert!(first_frame < std::time::Duration::from_millis(200), "first frame took {first_frame:?}");
    }

    #[test]
    fn files_shown_get_rows_to_browse_in_and_a_folder_the_same_whatever_it_has() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let mut b = Block::new(Kind::Result, "Shown to the user: 2 files.");
        b.tool = Some(crate::thumbs::SHOW_TOOL.into());
        let (br, pics) = crate::browse::open(&serde_json::json!({ "paths": ["/nonexistent/a.pdf", "/nonexistent/b.zip"] }));
        (b.pics, b.browse) = (pics, Some(Box::new(br)));
        s.blocks.push(b);
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(60, 130);
        p.draw(&mut g, Instant::now());
        let bands = p.bands().to_vec();
        assert_eq!(bands.len(), 1);
        assert!(bands[0].browse);
        let first = bands[0].rows;
        assert_eq!(first, crate::browse::ROWS as i32, "two files: as tall as a folder's");
        assert!(!g.cell(bands[0].row, 0).ch.is_alphanumeric(), "the reply's text isn't shown");
        // Gone to a folder, and to one with less in it: the same height all along.
        let dir = std::env::temp_dir().join(format!("crud-browse-rows-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("few")).unwrap();
        for k in 0..40 {
            std::fs::write(dir.join(format!("f{k}.txt")), b"x").unwrap();
        }
        crate::browse::go(&mut p.s.blocks[0], &dir);
        p.draw(&mut g, Instant::now());
        assert_eq!(p.bands()[0].rows, first);
        crate::browse::go(&mut p.s.blocks[0], &dir.join("few"));
        p.draw(&mut g, Instant::now());
        assert_eq!(p.bands()[0].rows, first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_selection_stays_on_its_lines_while_the_blocks_above_are_laid_out() {
        // A long conversation: the end is laid out first; the rest a few milliseconds a frame.
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, std::env::temp_dir(), "true".into(), std::sync::Arc::new(|| {}));
        for i in 0..3_000 {
            s.blocks.push(Block::new(Kind::Assistant, format!("message {i}: some words to lay out, and **more** of them, `code` too, enough to wrap at this width")));
        }
        s.blocks.push(Block::new(Kind::Assistant, "the last one, to select"));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (rows, cols) = (20, 60);
        let mut g = Grid::new(rows, cols);
        p.draw(&mut g, Instant::now());
        assert!(p.stale, "not all laid out in one frame");
        let row = screen(&g, rows, cols).iter().position(|l| l.contains("the last one")).unwrap() as i32;
        let line = &screen(&g, rows, cols)[row as usize];
        let col = line.find("last").unwrap() as i32;
        p.mouse(Mouse::Press { clicks: 1 }, row, col);
        p.mouse(Mouse::Drag, row, col + 7);
        // Frames go by: blocks above are laid out, adding lines above the selection.
        while p.stale {
            p.draw(&mut g, Instant::now());
        }
        p.mouse(Mouse::Drag, row, col + 8);
        let fx = p.mouse(Mouse::Release, row, col + 8);
        // Still on that line (not lines above that took its place in the view).
        let got = fx.primary.unwrap_or_default();
        assert!(!got.is_empty() && "the last one, to select".contains(got.as_str()), "selected {got:?}");
    }

    #[test]
    fn links_in_the_conversation_underline_and_open() {
        let d = std::env::temp_dir().join(format!("crud-ui-links-{}", std::process::id()));
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/cache.rs"), "").unwrap();
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, d.clone(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::Assistant, "See https://example.com/docs. Changed src/cache.rs and src/gone.rs."));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (rows, cols) = (20, 100);
        let mut g = Grid::new(rows, cols);
        let now = Instant::now();
        p.draw(&mut g, now);
        let row = screen(&g, rows, cols).iter().position(|l| l.contains("example.com")).unwrap() as i32;
        let line = &screen(&g, rows, cols)[row as usize];
        let col = |s: &str| line.find(s).unwrap() as i32;
        // The web address: a hand, underlined under the mouse, opened by a click.
        assert_eq!(p.pointer(row, col("example") + 2), Pointer::Hand);
        p.mouse(Mouse::Hover, row, col("example") + 2);
        p.draw(&mut g, now);
        assert!(g.cell(row, col("example")).styles & crate::grid::UNDERLINE != 0);
        assert!(g.cell(row, col("See")).styles & crate::grid::UNDERLINE == 0);
        p.mouse(Mouse::Press { clicks: 1 }, row, col("example"));
        let fx = p.mouse(Mouse::Release, row, col("example"));
        assert_eq!(fx.open_link.as_deref(), Some("https://example.com/docs"));
        // A file that exists opens (to look at, here); one that doesn't isn't a link.
        p.mouse(Mouse::Press { clicks: 1 }, row, col("cache.rs"));
        let fx = p.mouse(Mouse::Release, row, col("cache.rs"));
        assert_eq!(fx.view, Some((d.join("src/cache.rs"), None)));
        assert_eq!(p.pointer(row, col("gone.rs")), Pointer::Text);
        p.mouse(Mouse::Press { clicks: 1 }, row, col("gone.rs"));
        assert!(p.mouse(Mouse::Release, row, col("gone.rs")).open_link.is_none());
        // Dragging from a link selects instead.
        p.mouse(Mouse::Press { clicks: 1 }, row, col("example"));
        p.mouse(Mouse::Drag, row, col("example") + 5);
        assert!(p.mouse(Mouse::Release, row, col("example") + 5).open_link.is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_shell_block_goes_to_the_terminal_by_its_button() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let cmd = "sudo perf record -g --call-graph dwarf -o /tmp/perf.data ./target/release/bench";
        s.blocks.push(Block::new(Kind::Assistant, format!("Run this:\n\n```bash\n{cmd}\n```\n\nAnd:\n\n```rust\nfn main() {{}}\n```")));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (rows, cols) = (24, 60);
        let mut g = Grid::new(rows, cols);
        p.draw(&mut g, Instant::now());
        let lines = screen(&g, rows, cols);
        let top = lines.iter().position(|l| l.contains("sudo perf")).unwrap();
        // Beside its copy button, clear of the code (which wraps short of both).
        let (run, copy) = (lines[top].find(">_").expect("a terminal button") as i32, lines[top].find("copy").unwrap() as i32);
        assert!(run < copy && lines[top][..run as usize].trim_end().len() + 2 <= run as usize, "{:?}", lines[top]);
        assert_eq!(p.pointer(top as i32, run), Pointer::Hand);
        let fx = p.mouse(Mouse::Press { clicks: 1 }, top as i32, run);
        assert_eq!(fx.to_terminal.as_deref(), Some(cmd));
        assert!(fx.copy.is_none());
        p.mouse(Mouse::Release, top as i32, run);
        let fx = p.mouse(Mouse::Press { clicks: 1 }, top as i32, copy + 1);
        assert_eq!(fx.copy.as_deref(), Some(cmd));
        p.mouse(Mouse::Release, top as i32, copy + 1);
        // Rust's block: copy only.
        let rust = lines.iter().position(|l| l.contains("fn main")).unwrap();
        assert!(lines[rust].contains("copy") && !lines[rust].contains(">_"), "{:?}", lines[rust]);
        // A block given no language: a command's has the button, a program's output hasn't.
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks.push(Block::new(Kind::Assistant, "Install it:\n\n```\nsudo pacman -U crud.pkg.tar.zst\n```\n\nIt said:\n\n```\ntest result: ok. 12 passed\n```".to_string()));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = Grid::new(rows, cols);
        p.draw(&mut g, Instant::now());
        let lines = screen(&g, rows, cols);
        let install = lines.iter().find(|l| l.contains("sudo pacman")).unwrap();
        let said = lines.iter().find(|l| l.contains("test result")).unwrap();
        assert!(install.contains(">_") && !said.contains(">_"), "{install:?} {said:?}");
    }

    #[test]
    fn a_long_command_copies_whole_by_its_button_or_a_selection() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        let cmd = "Get-ChildItem -Recurse -Filter *.log | Where-Object { $_.Length -gt 1MB } | Remove-Item -WhatIf";
        s.blocks.push(Block::new(Kind::Assistant, format!("Run this:\n\n```powershell\n{cmd}\n\tWrite-Host done\n```\n\nThat's all.")));
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (rows, cols) = (24, 48);
        let mut g = Grid::new(rows, cols);
        let now = Instant::now();
        p.draw(&mut g, now);
        let lines = screen(&g, rows, cols);
        let top = lines.iter().position(|l| l.contains("Get-ChildItem")).unwrap() as i32;
        let end = lines.iter().position(|l| l.contains("Write-Host")).unwrap() as i32;
        assert!(end > top + 1, "the command wraps: {lines:#?}");
        // The button: on the block's first row, a hand; a click copies the code as written.
        let at = lines[top as usize].find("copy").expect("a copy button") as i32 + 1;
        assert!(!lines[top as usize].contains(">_"), "PowerShell isn't the terminal's shell");
        assert_eq!(p.pointer(top, at), Pointer::Hand);
        let fx = p.mouse(Mouse::Press { clicks: 1 }, top, at);
        assert_eq!(fx.copy.as_deref(), Some(format!("{cmd}\n\tWrite-Host done").as_str()));
        p.mouse(Mouse::Release, top, at);
        // A selection over the wrapped rows: the command as one line (no padding, no button).
        p.mouse(Mouse::Press { clicks: 1 }, top, 0);
        p.mouse(Mouse::Drag, end - 1, cols - 1);
        let fx = p.mouse(Mouse::Release, end - 1, cols - 1);
        assert_eq!(fx.primary.as_deref(), Some(cmd));
        // Ctrl+C copies what's selected (it stays selected after the mouse lets go), and only that.
        let fx = p.key(Key::Char('c'), Mods { ctrl: true, ..Mods::default() });
        assert_eq!(fx.copy.as_deref(), Some(cmd));
        assert!(!p.s.busy && p.overlay.is_none(), "not a stop or a quit");
        // Held past the bottom edge: it keeps scrolling while held, then stops.
        p.mouse(Mouse::Press { clicks: 1 }, top, 0);
        p.mouse(Mouse::Drag, rows + 2, 3);
        assert_eq!(p.drag_edge.0, 1);
        assert!(p.animating());
        p.mouse(Mouse::Release, rows + 2, 3);
        assert_eq!(p.drag_edge.0, 0);
    }

    #[test]
    fn clicking_more_lines_expands_that_block_in_place() {
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        for i in 0..30 {
            s.blocks.push(Block::new(Kind::Assistant, format!("filler {i}")));
        }
        let mut t = Block::new(Kind::Tool, "Bash");
        t.tool = Some("Bash".into());
        t.tool_use_id = Some("tu1".into());
        t.input = Some(serde_json::json!({"command": "seq 1 40"}));
        s.blocks.push(t);
        let mut r = Block::new(Kind::Result, (1..=40).map(|n| format!("out {n}")).collect::<Vec<_>>().join("\n"));
        r.tool_use_id = Some("tu1".into());
        s.blocks.push(r);
        for i in 0..30 {
            s.blocks.push(Block::new(Kind::Assistant, format!("after {i}")));
        }
        let mut p = Pane::bare(s, std::sync::Arc::new(|| {}));
        let (rows, cols) = (40, 100);
        let mut g = Grid::new(rows, cols);
        let now = Instant::now();
        p.draw(&mut g, now);
        // Scroll until the "… +N lines" row is on screen.
        let hint = |g: &Grid| screen(g, rows, cols).iter().position(|l| l.contains("+34 lines"));
        while hint(&g).is_none() {
            p.mouse(Mouse::Wheel(1), 10, 10);
            p.draw(&mut g, now);
            assert!(p.scroll < 500, "never found the hint");
        }
        let row = hint(&g).unwrap() as i32;
        assert_eq!(p.pointer(row, 10), Pointer::Hand);
        p.mouse(Mouse::Press { clicks: 1 }, row, 10);
        p.mouse(Mouse::Release, row, 10);
        p.draw(&mut g, now);
        let after = screen(&g, rows, cols);
        // The hint is gone, the rest of the output is there, and it starts where the hint was.
        assert!(after.iter().all(|l| !l.contains("to expand")), "{after:#?}");
        assert!(after[row as usize].contains("out 7"), "row {row}: {:?}", after[row as usize]);
        // Its header collapses it again.
        // Bring the tool's header ("$ seq 1 40") into view.
        let header = |g: &Grid| screen(g, rows, cols).iter().position(|l| l.contains("$ seq 1 40"));
        while header(&g).is_none() {
            p.mouse(Mouse::Wheel(1), 10, 10);
            p.draw(&mut g, now);
            assert!(p.scroll < 500, "never found the tool's header");
        }
        let h = header(&g).unwrap() as i32;
        p.mouse(Mouse::Press { clicks: 1 }, h, 3);
        p.mouse(Mouse::Release, h, 3);
        p.draw(&mut g, now);
        assert!(screen(&g, rows, cols).iter().any(|l| l.contains("+34 lines")));
    }
}

#[cfg(test)]
mod bench {
    /// `CRUD_BENCH=<transcript.jsonl> cargo test --release bench_layout -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_layout() {
        let Ok(path) = std::env::var("CRUD_BENCH") else { return };
        let t = std::time::Instant::now();
        let blocks = crate::history::load(std::path::Path::new(&path));
        eprintln!("load: {} blocks in {:?}", blocks.len(), t.elapsed());
        for w in [120, 119, 80] {
            let t = std::time::Instant::now();
            let n: usize = blocks.iter().map(|b| crate::markup::block_lines(b, w, false).len()).sum();
            eprintln!("layout at {w}: {n} lines in {:?}", t.elapsed());
        } // A window's edge dragged: a frame at each width, as it goes.
        let account = crate::config::Account { name: "personal".into(), config_dir: Some("/nonexistent".into()), work: false };
        let mut s = crate::session::Session::new(account, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {}));
        s.blocks = blocks;
        let mut p = super::Pane::bare(s, std::sync::Arc::new(|| {}));
        let mut g = crate::grid::Grid::new(50, 160);
        let now = std::time::Instant::now();
        p.draw(&mut g, now);
        while p.stale {
            p.draw(&mut g, now);
        }
        let mut times = Vec::new();
        for w in (100..160).rev() {
            g.resize(50, w);
            let t = std::time::Instant::now();
            p.draw(&mut g, now);
            times.push(t.elapsed());
        }
        times.sort();
        eprintln!("a frame while resizing: median {:?}, slowest {:?}", times[times.len() / 2], times[times.len() - 1]);
    }
}

#[cfg(test)]
mod handoff_key_tests {
    use super::*;
    use crate::config::Account;

    #[test]
    fn ctrl_b_while_claude_waits_on_a_handoff_stops_the_wait() {
        let a = Account { name: "personal".into(), config_dir: None, work: false };
        let mut p = Pane::bare(Session::new(a, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {})), std::sync::Arc::new(|| {}));
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        p.s.busy = true;
        p.s.blocks.push(Block::new(Kind::User, "go"));
        let mut t = Block::new(Kind::Tool, "mcp__crud__ask_scratch");
        (t.tool, t.tool_use_id) = (Some("mcp__crud__ask_scratch".into()), Some("t1".into()));
        p.s.blocks.push(t);
        p.s.blocks.push(Block::new(Kind::Sys, "⇄ sent"));
        assert!(p.key(Key::Char('b'), ctrl).handoff_bg);
    }
}

#[cfg(test)]
mod crud_command_tests {
    use super::*;
    use crate::config::Account;

    #[test]
    fn crud_lists_completes_and_runs_a_macro_keeping_what_was_typed() {
        let a = Account { name: "personal".into(), config_dir: None, work: false };
        let mut p = Pane::bare(Session::new(a, "/tmp".into(), "true".into(), std::sync::Arc::new(|| {})), std::sync::Arc::new(|| {}));
        p.macros = vec![("cw".into(), "run: bw unlock".into()), ("deploy".into(), "run: make".into())];
        p.text("/crud ");
        let m = p.menu.as_ref().expect("its macros");
        assert_eq!((m.kind, m.items.len()), ('m', 2));
        p.text("d");
        assert_eq!(p.menu.as_ref().map(|m| m.items[0].0.as_str()), Some("deploy"));
        p.text("eploy now 'two words'");
        let fx = p.key(Key::Enter, Mods::default());
        assert_eq!(fx.crud.as_deref(), Some("deploy now 'two words'"));
        // Alone: the list.
        p.text("/crud");
        p.menu = None;
        p.key(Key::Enter, Mods::default());
        assert!(p.s.blocks.last().is_some_and(|b| b.text.contains("cw: run: bw unlock")));
        // A macro's line typed in: what you were typing stays.
        p.text("half a thought");
        let fx = p.run_line("/crud again");
        assert_eq!(fx.crud.as_deref(), Some("again"));
        assert_eq!(p.ed.text(), "half a thought");
    }
}
