//! The settings page (gear button, Ctrl+, or /config): accounts, folders, each account's Claude
//! Code settings, work and handoffs, appearance and the raw files. A full-window page over the tabs.
//!
//! Left (or along the top, in a small window) the sections; right the section's rows. A row holds
//! widgets — switches, choice pills, text fields, steppers and buttons — and every one is reachable
//! from the keyboard: ↑/↓ rows, Tab every stop, ←/→ change a choice (or walk a row of buttons),
//! Enter/Space toggle or press, typing edits a field (Enter keeps it, Esc drops it), Del puts a
//! Claude Code key back to its default, Esc closes. Everything is clickable too, the wheel scrolls
//! and the pointer hovers.
//!
//! Writes are narrow and careful (`save`): only Crud-Code's config.json and an account's
//! settings.json are ever edited, one key at a time (read the file, change that key, keep every
//! other key in its order), the result is validated, the old file is copied to `<file>.bak`, and the
//! new one goes in atomically (a temp file renamed over it, keeping the old file's permissions).
//! Restoring a .bak swaps the two, so a restore can itself be undone. Credentials are never read,
//! `.claude.json` is never written, and no directory is ever created for an account or deleted.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::config::{self, Account, Config, Grant, SandboxMode};
use crate::desk::{BIG, BODY, Btn, Desk, Look, Rect, SMALL, TITLE, mix};
use crate::editor::Editor;
use crate::engine::{SCRUBBED_ENV, Waker};
use crate::fileedit::{self, FileEditor};
use crate::keys::{Key, Mods};
use crate::protocol::InitReply;
use crate::scroll::BarId;
use crate::theme::PRESETS;
use crate::ui::{COL_BRAND, COL_DIM, COL_ERR, COL_HINT, COL_OK, COL_OV_ITEM, COL_WARN, COL_WORK, Mouse, Pointer};

/// What a running tab knows about its account, for the page (effective settings and where each
/// came from, the account's plan): one per account that has a tab open.
#[derive(Clone)]
pub struct Live {
    pub account: String,
    /// The engine's get_settings reply: `effective`, `sources` [{source, settings}], `applied`.
    pub settings: Option<Value>,
    pub init: Option<InitReply>,
}

/// What the page asks of the window.
#[derive(Default)]
pub struct SetFx {
    /// Close the page.
    pub close: bool,
    /// Crud-Code's config.json changed: reload it.
    pub config_changed: bool,
    /// These accounts' settings changed: tabs on them re-read their engine's settings, and offer a
    /// restart where a change only applies to a new engine.
    pub accounts_changed: Vec<String>,
    /// Open this file or folder with the desktop's handler (or $VISUAL).
    pub open: Option<PathBuf>,
    /// Put this on the clipboard (the file editor's Ctrl+C and Ctrl+X).
    pub copy: Option<String>,
    /// The opacity slider is being dragged: show the window this solid (percent) until it's
    /// let go and saved.
    pub preview_opacity: Option<u8>,
    /// Something for this computer's host (crate::host) to do.
    pub host: Option<HostAct>,
}

/// What the Hosts page asks of the host.
#[derive(Clone, Debug)]
pub enum HostAct {
    /// This computer's host, started or stopped (its tabs end).
    Start,
    Quit,
    Open {
        host: usize,
        tab: u64,
    },
    Stop {
        host: usize,
        tab: u64,
    },
    /// Crud-Code's key put on that computer (in the terminal).
    Setup(usize),
    Retry(usize),
    /// A command in the user's terminal (turning SSH on).
    Run(String),
}

/// The hosts as the Hosts page shows them: this computer's first, then the other computers'.
#[derive(Clone, Debug, Default)]
pub struct HostView {
    pub hosts: Vec<HostEntry>,
    pub here: crate::host::Here,
}

#[derive(Clone, Debug)]
pub struct HostEntry {
    /// None: this computer.
    pub ssh: Option<String>,
    /// Where it was found, when that isn't the address it was added with.
    pub found: Option<String>,
    pub name: String,
    pub standing: crate::host::Standing,
    /// The host's list of its tabs.
    pub tabs: Vec<Value>,
}

impl SetFx {
    fn and(mut self, b: SetFx) -> SetFx {
        self.close |= b.close;
        self.config_changed |= b.config_changed;
        for n in b.accounts_changed {
            if !self.accounts_changed.contains(&n) {
                self.accounts_changed.push(n);
            }
        }
        if b.open.is_some() {
            self.open = b.open;
        }
        if b.host.is_some() {
            self.host = b.host;
        }
        if b.copy.is_some() {
            self.copy = b.copy;
        }
        if b.preview_opacity.is_some() {
            self.preview_opacity = b.preview_opacity;
        }
        self
    }
    fn open(p: PathBuf) -> SetFx {
        SetFx { open: Some(p), ..SetFx::default() }
    }
}

// ------------------------------------------------------------------------------- paths ---

/// Where everything the page reads and writes lives. Injectable: tests point it all at temp dirs.
#[derive(Clone, Debug)]
struct Paths {
    /// Crud-Code's config.json.
    config: PathBuf,
    /// The home folder: an account with no config_dir is `<home>/.claude` (and `<home>/.claude.json`).
    home: PathBuf,
    /// The handoff audit log.
    audit: PathBuf,
    /// The `claude` binary, for `auth status` and the login terminal.
    bin: String,
    /// Run `claude auth status` (off in tests).
    checks: bool,
}

impl Paths {
    fn system(cfg: &Config) -> Paths {
        let home = config::home();
        let bin = std::env::var("CRUD_CLAUDE_BIN").ok().filter(|s| !s.is_empty()).or_else(|| cfg.claude_bin.clone()).unwrap_or_else(|| "claude".into());
        Paths { config: config::config_path(), home, audit: config::state_dir().join("handoffs.jsonl"), bin, checks: true }
    }
}

// ---------------------------------------------------------------------------- sections ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sec {
    Accounts,
    Folders,
    Hosts,
    Claude,
    Work,
    Tools,
    Macros,
    Usage,
    Behaviour,
    Appearance,
    Files,
}

const SECS: [Sec; 11] = [Sec::Accounts, Sec::Folders, Sec::Hosts, Sec::Claude, Sec::Usage, Sec::Work, Sec::Tools, Sec::Macros, Sec::Behaviour, Sec::Appearance, Sec::Files];

/// The pages' names, in order (for Claude: what's where).
pub(crate) fn page_names() -> Vec<&'static str> {
    SECS.iter().map(|s| s.name()).collect()
}

impl Sec {
    fn name(self) -> &'static str {
        match self {
            Sec::Accounts => "Accounts",
            Sec::Folders => "Folders",
            Sec::Hosts => "Hosts",
            Sec::Claude => "Claude Code",
            Sec::Work => "Sandbox & handoffs",
            Sec::Tools => "Built-in tools",
            Sec::Macros => "Macros",
            Sec::Usage => "Plan usage",
            Sec::Behaviour => "Behaviour",
            Sec::Appearance => "Appearance",
            Sec::Files => "Files",
        }
    }
    /// For the narrow window's strip.
    fn short(self) -> &'static str {
        match self {
            Sec::Claude => "Claude",
            Sec::Work => "Sandbox",
            Sec::Tools => "Tools",
            Sec::Usage => "Usage",
            Sec::Appearance => "Look",
            s => s.name(),
        }
    }
    fn blurb(self) -> &'static str {
        match self {
            Sec::Accounts => "Each account is its own Claude Code login: a config folder with its own settings, memory and history.",
            Sec::Folders => "Which account a new tab opens on, by its folder.",
            Sec::Hosts => "Tabs that run with no window: open them here, or from another computer over SSH.",
            Sec::Claude => "Each account's own settings.json, and what actually applies in its tabs.",
            Sec::Work => "What each account's Claude can see on this computer, and how a personal tab hands work a task.",
            Sec::Tools => "Crud-Code's own tools for Claude: each shows you something the terminal can't, or does here what would take Claude several steps.",
            Sec::Macros => "Each macro is a name and its own steps: /crud <name> runs them in order.",
            Sec::Usage => "What Claude Code spends of the plan, in every account's tabs.",
            Sec::Behaviour => "Closing the window, the tabs' names, agents, commands, the New tab page, the mouse, notifications and sleep.",
            Sec::Appearance => "The window's look.",
            Sec::Files => "The files behind these pages. Every write keeps the previous version as .bak.",
        }
    }
}

// --------------------------------------------------------------- the Claude Code keys ---

#[derive(Clone, Copy, Debug)]
enum Ck {
    /// A boolean that is `default` when absent; `invert`: the switch shows its opposite (a
    /// "disable…" key shown as the feature being on). Only a non-default value is written.
    Bool {
        default: bool,
        invert: bool,
    },
    /// A boolean written whichever way it's switched (so `claude` in a terminal goes by it too);
    /// `default` when absent, as Crud-Code keeps it for its tabs (engine::attribution_off).
    Explicit {
        default: bool,
    },
    /// An `env` flag ("1" when set); `invert`: the switch is on while the flag is absent.
    EnvFlag {
        invert: bool,
    },
    /// One of these (value, label); the first value is "" (absent: the default).
    Choice(&'static [(&'static str, &'static str)]),
    Model,
    Effort,
    /// outputStyle: Claude Code's own, the account's, or any name.
    Style,
    /// A whole number of at least `min` (env keys are written as strings).
    Number {
        min: i64,
        placeholder: &'static str,
    },
}

struct CcKey {
    group: &'static str,
    label: &'static str,
    path: &'static [&'static str],
    kind: Ck,
    help: &'static str,
}

const MODES: &[(&str, &str)] = &[("", "ask"), ("acceptEdits", "accept edits"), ("plan", "plan"), ("auto", "auto"), ("dontAsk", "don't ask")];
const CHANNELS: &[(&str, &str)] = &[("", "default"), ("latest", "latest"), ("stable", "stable")];
const TIME_FORMATS: &[(&str, &str)] = &[("", "auto"), ("12-hour", "12-hour"), ("24-hour", "24-hour"), ("24-hour-utc", "UTC")];
/// Effort levels when no tab on the account says which its model takes.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// Model choices when no tab on the account lists them.
const MODEL_ALIASES: &[&str] = &["opus", "sonnet", "haiku"];
/// Claude Code's own output styles (besides the default).
const STYLES: &[&str] = &["Explanatory", "Learning", "Concise"];
const OTHER: &str = "other…";

/// The curated keys (the desktop settings app's list, where the names check out against the CLI).
const CC_KEYS: &[CcKey] = &[
    CcKey { group: "Model & thinking", label: "Model", path: &["model"], kind: Ck::Model, help: "model: the default model for new sessions on this account (other… takes any model id)." },
    CcKey { group: "Model & thinking", label: "Effort", path: &["effortLevel"], kind: Ck::Effort, help: "effortLevel: how hard the model thinks by default. The biggest lever on token spend." },
    CcKey {
        group: "Model & thinking",
        label: "Thinking",
        path: &["alwaysThinkingEnabled"],
        kind: Ck::Bool { default: true, invert: false },
        help: "alwaysThinkingEnabled: extended thinking before Claude answers. Off: none.",
    },
    CcKey {
        group: "Model & thinking",
        label: "Max thinking tokens",
        path: &["env", "MAX_THINKING_TOKENS"],
        kind: Ck::Number { min: 1, placeholder: "model default" },
        help: "env.MAX_THINKING_TOKENS caps extended thinking per turn. Blank: the model's default.",
    },
    CcKey {
        group: "Model & thinking",
        label: "Small/fast model",
        path: &["env", "ANTHROPIC_SMALL_FAST_MODEL"],
        kind: Ck::Model,
        help: "env.ANTHROPIC_SMALL_FAST_MODEL: the model for background calls (titles, summaries); other… takes any model id.",
    },
    CcKey {
        group: "Permissions",
        label: "Default mode",
        path: &["permissions", "defaultMode"],
        kind: Ck::Choice(MODES),
        help: "permissions.defaultMode: how new sessions start. auto lets a classifier approve safe actions, so you're asked far less.",
    },
    CcKey {
        group: "Context weight",
        label: "Compact at",
        path: &["autoCompactWindow"],
        kind: Ck::Number { min: 100_000, placeholder: "the model's whole window" },
        help: "autoCompactWindow: the context size (100000 or more) every tab on this account compacts within, a terminal claude too. Smaller: cheaper turns, earlier summaries. /context 150k sets one tab.",
    },
    CcKey {
        group: "Context weight",
        label: "Auto-compact",
        path: &["autoCompactEnabled"],
        kind: Ck::Bool { default: true, invert: false },
        help: "autoCompactEnabled: the conversation is summarised by itself when its context fills. Off: only /compact does.",
    },
    CcKey {
        group: "Context weight",
        label: "Auto memory",
        path: &["autoMemoryEnabled"],
        kind: Ck::Bool { default: true, invert: false },
        help: "autoMemoryEnabled: Claude's memory for each project (its MEMORY.md read in with every conversation, notes written to it). Off: neither.",
    },
    CcKey {
        group: "Context weight",
        label: "Git instructions",
        path: &["includeGitInstructions"],
        kind: Ck::Bool { default: true, invert: false },
        help: "includeGitInstructions: Claude Code's built-in commit and pull request instructions, sent with every request.",
    },
    CcKey {
        group: "Context weight",
        label: "Workflows",
        path: &["enableWorkflows"],
        kind: Ck::Bool { default: true, invert: false },
        help: "enableWorkflows: multi-agent workflows. Its tool is one of the largest definitions sent with every request.",
    },
    CcKey {
        group: "Context weight",
        label: "claude.ai connectors",
        path: &["disableClaudeAiConnectors"],
        kind: Ck::Bool { default: false, invert: true },
        help: "disableClaudeAiConnectors: the Gmail/Calendar/Drive connectors from your claude.ai account; each adds tool definitions.",
    },
    CcKey {
        group: "Context weight",
        label: "Todo list",
        path: &["todoFeatureEnabled"],
        kind: Ck::Bool { default: true, invert: false },
        help: "todoFeatureEnabled: the TodoWrite tool and its task list.",
    },
    CcKey { group: "Context weight", label: "Artifact tool", path: &["enableArtifact"], kind: Ck::Bool { default: true, invert: false }, help: "enableArtifact: publishing artifacts to claude.ai." },
    CcKey {
        group: "Behaviour",
        label: "Output style",
        path: &["outputStyle"],
        kind: Ck::Style,
        help: "outputStyle: how Claude writes its replies. Your own styles are .md files in this account's output-styles folder; other… takes any name.",
    },
    CcKey {
        group: "Behaviour",
        label: "Co-Authored-By in commits",
        path: &["includeCoAuthoredBy"],
        kind: Ck::Explicit { default: false },
        help: "includeCoAuthoredBy: “Co-Authored-By: Claude” on the commits Claude makes, and its line in pull requests. Off unless you turn it on (Crud-Code keeps it off when it isn't set).",
    },
    CcKey {
        group: "Behaviour",
        label: "Session link in commits",
        path: &["attribution", "sessionUrl"],
        kind: Ck::Explicit { default: false },
        help: "attribution.sessionUrl: a “Claude-Session: https://claude.ai/code/session_…” line on the commits and pull requests Claude makes from a session used on the web or by Remote Control. Off unless you turn it on (Crud-Code keeps it off when it isn't set).",
    },
    CcKey { group: "Behaviour", label: "Spinner tips", path: &["spinnerTipsEnabled"], kind: Ck::Bool { default: true, invert: false }, help: "spinnerTipsEnabled: tips under the working spinner." },
    CcKey {
        group: "Behaviour",
        label: "Message times",
        path: &["showMessageTimestamps"],
        kind: Ck::Bool { default: false, invert: false },
        help: "showMessageTimestamps: each of your messages and Claude's replies stamped at the right with the time it arrived (in timeFormat: 12-hour, 24-hour, 24-hour-utc or a strftime pattern).",
    },
    CcKey {
        group: "Behaviour",
        label: "Time format",
        path: &["timeFormat"],
        kind: Ck::Choice(TIME_FORMATS),
        help: "timeFormat: how message times are written (a strftime pattern set in settings.json shows here too).",
    },
    CcKey {
        group: "Behaviour",
        label: "Reduce motion",
        path: &["prefersReducedMotion"],
        kind: Ck::Bool { default: false, invert: false },
        help: "prefersReducedMotion: the working line stays still (no shimmer, no turning glyph, the token count not running up), in Crud-Code and in Claude Code.",
    },
    CcKey {
        group: "Behaviour",
        label: "Keep transcripts (days)",
        path: &["cleanupPeriodDays"],
        kind: Ck::Number { min: 1, placeholder: "30 (default)" },
        help: "cleanupPeriodDays: how long session transcripts (what /resume lists) are kept. Blank: 30 days.",
    },
    CcKey {
        group: "Behaviour",
        label: "Auto-update",
        path: &["env", "DISABLE_AUTOUPDATER"],
        kind: Ck::EnvFlag { invert: true },
        help: "env.DISABLE_AUTOUPDATER: off stops Claude Code updating itself.",
    },
    CcKey {
        group: "Behaviour",
        label: "Update channel",
        path: &["autoUpdatesChannel"],
        kind: Ck::Choice(CHANNELS),
        help: "autoUpdatesChannel: latest gets releases first; stable waits for them to settle.",
    },
    CcKey {
        group: "Behaviour",
        label: "Telemetry",
        path: &["env", "DISABLE_TELEMETRY"],
        kind: Ck::EnvFlag { invert: true },
        help: "env.DISABLE_TELEMETRY: off opts this account out of usage telemetry.",
    },
];

// ------------------------------------------------------------------------ rows/widgets ---

/// A slider drawn: (row, widget), its track's ends, its range.
type Track = ((usize, usize), f32, f32, i32, i32);

/// What a widget does.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Login(usize),
    /// Log a work account's tabs in to GitHub (their own gh login).
    GithubLogin(usize),
    Logout(usize),
    MakeDefault(usize),
    OpenDir(usize),
    Recheck(usize),
    Remove(usize),
    NewName,
    NewDir,
    NewRole,
    AddAccount,
    HostStart,
    HostQuit,
    HostOpen(usize, u64),
    HostStop(usize, u64),
    HostAddr,
    HostAdd,
    HostRemove(usize),
    ComputerName,
    HostCopy(usize),
    SshOn,
    HostSetup(usize),
    HostRetry(usize),
    DefaultAccount,
    FolderPath(usize),
    FolderAccount(usize),
    FolderRemove(usize),
    NewFolder,
    NewFolderAccount,
    MacroName(usize),
    MacroRemove(usize),
    MacroEdit(usize),
    NewMacro,
    AddMacro,
    StepKind(usize, usize),
    StepText(usize, usize),
    StepAccount(usize, usize),
    StepUp(usize, usize),
    StepRemove(usize, usize),
    StepAdd(usize),
    AddFolder,
    TryFolder,
    CcAccount,
    Cc(usize),
    Plugin(String),
    /// Install language server plugin n (of the account's list) for account `ai`, in a terminal.
    LspInstall(usize, usize),
    OpenSettings,
    Handoff(&'static str),
    HandoffReturns,
    OpenAudit,
    /// Account `n`'s sandbox mode.
    SbMode(usize),
    /// Account `n` signs commits from inside its sandbox.
    SbSign(usize),
    /// Account `n`'s `links` or `windows` (door.rs).
    SbGrant(usize, &'static str),
    /// Entry `i` of account `acct`'s `list` ("allow", "allow_ro" or "hide").
    SbPath {
        acct: usize,
        list: &'static str,
        i: usize,
    },
    NewSbPath {
        acct: usize,
        list: &'static str,
    },
    AddSbPath {
        acct: usize,
        list: &'static str,
    },
    OpenConfig,
    Theme(usize),
    /// The text colours for this kind of theme (dark or light): 0 the theme's own, else
    /// theme::TEXT_COLOURS' n-th of that kind.
    TextColours(usize),
    /// A colour of one's own theme or text colours: opens the colour picker.
    Colour(config::Pick),
    Contrast,
    TerminalColours,
    FontSize,
    Zoom,
    Opacity,
    ReverseScroll,
    Graphics,
    Notifications,
    KeepAwake,
    /// Which tab the New tab page opens on.
    PageOpensOn,
    AutoContinue,
    ExtraUsage(usize),
    PromptSuggestions,
    /// A switch kept in config.json: its key.
    Usage(&'static str),
    /// config::TOOLS' n-th built-in tool, on or off.
    Tool(usize),
    /// The window's size when it opens: typed (or Del for the default).
    WindowSize,
    /// … or this window's.
    WindowSizeNow,
    /// Open file `n` in the editor.
    EditFile(usize),
    RestoreBak(usize),
    Confirm,
    Cancel,
}

/// How a widget was used.
#[derive(Clone, Debug, PartialEq)]
enum How {
    Press,
    Toggle(bool),
    Pick(usize),
    Text(String),
    Step(i32),
    /// Del: back to the default.
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tone {
    Normal,
    Primary,
    Danger,
}

#[derive(Clone, Debug)]
enum Widget {
    Toggle {
        on: bool,
        act: Act,
    },
    Pills {
        opts: Vec<String>,
        sel: Option<usize>,
        act: Act,
    },
    /// `width` 0: whatever is left on the line (within reason).
    Field {
        value: String,
        placeholder: String,
        width: i32,
        act: Act,
    },
    Button {
        label: String,
        act: Act,
        tone: Tone,
    },
    Stepper {
        value: String,
        act: Act,
    },
    Radio {
        label: String,
        on: bool,
        swatch: [u32; 3],
        act: Act,
    },
    /// A value along a track, in whole numbers from `min` to `max`, shown with `unit`.
    Slider {
        value: i32,
        min: i32,
        max: i32,
        unit: &'static str,
        act: Act,
    },
    /// A colour: its swatch and hex; using it opens the colour picker.
    Colour {
        value: u32,
        act: Act,
    },
}

impl Widget {
    fn act(&self) -> &Act {
        match self {
            Widget::Toggle { act, .. }
            | Widget::Pills { act, .. }
            | Widget::Field { act, .. }
            | Widget::Button { act, .. }
            | Widget::Stepper { act, .. }
            | Widget::Radio { act, .. }
            | Widget::Slider { act, .. }
            | Widget::Colour { act, .. } => act,
        }
    }
    fn button(label: &str, act: Act) -> Widget {
        Widget::Button { label: label.into(), act, tone: Tone::Normal }
    }
    fn field(value: &str, placeholder: &str, width: i32, act: Act) -> Widget {
        Widget::Field { value: value.into(), placeholder: placeholder.into(), width, act }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Style {
    #[default]
    Control,
    Heading,
    Info,
    Hint,
    Gap,
    /// An account's title line.
    Card,
}

#[derive(Clone, Debug, Default)]
struct Row {
    style: Style,
    label: String,
    tint: Option<u32>,
    indent: i32,
    /// Text in the widget column (before any widgets).
    value: String,
    value_col: Option<u32>,
    /// Dim text after the widgets (right-aligned unless `note_after`): where a value came from, a
    /// size, a state, a question.
    note: String,
    note_col: Option<u32>,
    note_after: bool,
    /// The footer's line while the row has focus.
    help: String,
    widgets: Vec<Widget>,
    /// Side-by-side values (text, colour).
    cols: Vec<(String, u32)>,
    /// Words that would have Claude use it, between the label and the widgets (a built-in
    /// tool's).
    example: String,
}

impl Row {
    fn heading(t: impl Into<String>) -> Row {
        Row { style: Style::Heading, label: t.into(), ..Row::default() }
    }
    fn gap() -> Row {
        Row { style: Style::Gap, ..Row::default() }
    }
    fn hint(t: impl Into<String>) -> Row {
        Row { style: Style::Hint, label: t.into(), ..Row::default() }
    }
    fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
        Row { style: Style::Info, label: label.into(), value: value.into(), ..Row::default() }
    }
    fn control(label: impl Into<String>, help: impl Into<String>, widgets: Vec<Widget>) -> Row {
        Row { style: Style::Control, label: label.into(), help: help.into(), widgets, ..Row::default() }
    }
    fn note(mut self, t: impl Into<String>, col: u32) -> Row {
        self.note = t.into();
        self.note_col = Some(col);
        self
    }
    fn after(mut self) -> Row {
        self.note_after = true;
        self
    }
    fn indent(mut self, n: i32) -> Row {
        self.indent = n;
        self
    }
    fn tint(mut self, c: u32) -> Row {
        self.tint = Some(c);
        self
    }
    fn value_col(mut self, c: u32) -> Row {
        self.value_col = Some(c);
        self
    }
}

// --------------------------------------------------------------------------- state ---

#[derive(Clone, Debug, Default, PartialEq)]
struct Auth {
    logged_in: bool,
    method: String,
    plan: String,
    email: String,
    org: String,
}

#[derive(Clone, Debug, PartialEq)]
enum AuthState {
    Checking,
    /// The account's folder doesn't exist (checking would create it).
    NoDir,
    Known(Auth),
    Failed(String),
    /// A terminal running `claude auth <login|logout>` is open.
    Terminal(&'static str),
}

enum Msg {
    Auth {
        account: String,
        seq: u64,
        res: Result<Auth, String>,
    },
    Terminal {
        account: String,
        res: Result<(), String>,
    },
    /// Each account's plan usage, as its Claude Code last saw it (by index into the accounts).
    Usage(Vec<Option<crate::usage::Seen>>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileKind {
    Config,
    Settings,
    Memory,
    Local,
    /// `.claude.json`: Claude Code's own state. Open only.
    Main,
}

#[derive(Clone, Debug)]
struct FileEntry {
    kind: FileKind,
    account: Option<usize>,
    label: String,
    path: PathBuf,
    size: Option<u64>,
    bak: bool,
    json_err: Option<String>,
}

/// An account's settings.json, as read.
#[derive(Clone, Debug)]
enum UserFile {
    NoDir,
    Missing,
    Ok(Value),
    Bad(String),
}

#[derive(Default)]
struct Draft {
    name: String,
    dir: String,
    host_addr: String,
    work: bool,
    folder: String,
    folder_account: usize,
    probe: String,
    macro_name: String,
    /// A folder being typed for an account's sandbox list: (account, list).
    sb: BTreeMap<(usize, &'static str), String>,
}

struct Editing {
    act: Act,
    ed: Editor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Whole,
    Opt(usize),
    Prev,
    Next,
    /// A dropdown's face (opens its list).
    Menu,
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Nav(usize),
    W {
        row: usize,
        w: usize,
        part: Part,
    },
    Close,
    /// Back from a macro to the list (Settings › Macros).
    Back,
    /// The open dropdown's items, and the rest of the page (a click there closes it).
    MenuItem(usize),
    MenuOutside,
    /// The colour picker's parts.
    Pick(PickPart),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PickPart {
    /// Saturation across, brightness down.
    Square,
    Hue,
    Hex,
    Use,
    Cancel,
    /// The colour it had (a click goes back to it).
    Was,
    /// The rest of its card.
    Card,
    /// The page around it (a click there lets it go).
    Outside,
}

/// The colour picker, open on one of one's own colours. The window shows the colour as it's
/// picked; it's written when it's used, and Cancel (or Esc, or a click outside) leaves it as it was.
#[derive(Clone, Debug)]
struct Picker {
    pick: config::Pick,
    was: u32,
    /// The colour now; `h`, `s` and `v` (each 0‥1) are where the strip and the square show it (the
    /// hue stays put when it's grey).
    col: u32,
    h: f64,
    s: f64,
    v: f64,
    /// The hex while it's being typed.
    typing: Option<String>,
    /// What the mouse is holding.
    drag: Option<PickPart>,
}

impl Picker {
    fn new(pick: config::Pick, col: u32) -> Picker {
        let (h, s, v) = crate::theme::to_hsv(col);
        Picker { pick, was: col, col, h, s, v, typing: None, drag: None }
    }
    fn set_hsv(&mut self, h: f64, s: f64, v: f64) {
        (self.h, self.s, self.v) = (h.rem_euclid(1.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        self.col = crate::theme::from_hsv(self.h, self.s, self.v);
        self.typing = None;
    }
    /// A colour typed or pasted: kept as given; the square and strip follow (the hue too, unless
    /// it's grey).
    fn set(&mut self, c: u32) {
        let (h, s, v) = crate::theme::to_hsv(c);
        if s > 0.0 && v > 0.0 {
            self.h = h;
        }
        (self.s, self.v, self.col) = (s, v, c);
    }
    /// Hex typed (`#` and digits; at most seven); a whole colour takes effect.
    fn type_hex(&mut self, t: &str) {
        let mut h = self.typing.take().unwrap_or_default();
        for ch in t.chars().filter(|c| c.is_ascii_hexdigit() || *c == '#') {
            if ch == '#' {
                h.clear();
            }
            if h.chars().filter(char::is_ascii_hexdigit).count() < 6 {
                h.push(ch.to_ascii_lowercase());
            }
        }
        if !h.starts_with('#') {
            h.insert(0, '#');
        }
        if h.len() == 7
            && let Some(c) = crate::theme::parse_hex(&h)
        {
            self.set(c);
        }
        self.typing = Some(h);
    }
    fn title(&self) -> &'static str {
        match self.pick {
            config::Pick::Theme(n) => ["Background", "Title bar", "Accent"].get(n).copied().unwrap_or("Accent"),
            config::Pick::Text { role, .. } => crate::theme::ROLE_NAMES.get(role).copied().unwrap_or(""),
        }
    }
}

/// An open dropdown: the widget's (row, widget), the item lit.
#[derive(Clone, Debug)]
struct Menu {
    row: usize,
    w: usize,
    hi: usize,
}

pub struct Settings {
    cfg: Config,
    paths: Paths,
    live: Vec<Live>,
    wake: Waker,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    auth: HashMap<String, AuthState>,
    auth_gen: HashMap<String, u64>,
    /// Each account's settings.json (by index into `cfg.accounts`).
    user: Vec<UserFile>,
    /// Each account's plan usage, as its Claude Code last saw it (read on a thread).
    seen: Vec<Option<crate::usage::Seen>>,
    /// Each account's own output styles (the names in its output-styles folder).
    styles: Vec<Vec<String>>,
    /// Each account's language servers (by index into `cfg.accounts`).
    lsp: Vec<Vec<crate::lsp::Standing>>,
    /// Crud-Code's config.json as JSON (None: no file yet; Some(Err): unreadable).
    raw: Option<Result<Value, String>>,
    /// The folder mappings as written (key, account).
    folders: Vec<(String, String)>,
    files: Vec<FileEntry>,
    audit_size: Option<u64>,
    sec: usize,
    /// Keyboard focus is on the section list.
    nav: bool,
    /// Per section: (row, widget) with focus.
    focus: [(usize, usize); SECS.len()],
    /// The macro being edited (Settings › Macros), by index; None: the list.
    macro_open: Option<usize>,
    /// Per section: how far down it's scrolled (pixels).
    scroll: [f32; SECS.len()],
    /// Bring the focused row into view on the next draw.
    follow: bool,
    /// The Claude Code section's account (== accounts.len(): side by side).
    cc_pick: usize,
    draft: Draft,
    editing: Option<Editing>,
    /// This computer's host and its tabs (main asks it), if one is running.
    pub host: Option<HostView>,
    /// The window's size now (main keeps it current), for "Use this window's".
    pub window_now: (u32, u32),
    confirm: Option<Act>,
    status: Option<(String, u32, Instant)>,
    hover: Option<Target>,
    /// Last frame: what's where, for the mouse.
    hits: Vec<(Rect, Target)>,
    /// The scrolled part of the page, and how many rows a page is (PgUp/PgDn).
    view: Rect,
    page_rows: i32,
    /// The field being edited: its rect and each char boundary's x (empty: it overflows).
    field_at: Option<(Rect, Vec<(usize, f32)>)>,
    /// An open dropdown, and where its face was drawn.
    menu: Option<Menu>,
    menu_anchor: Option<Rect>,
    /// The choices drawn as dropdowns last frame, (row, widget).
    dropdowns: Vec<(usize, usize)>,
    /// Sliders drawn last frame: (row, widget), their track's ends, their range.
    tracks: Vec<Track>,
    /// A slider held by the mouse: (row, widget, value so far). Saved when it's let go.
    slide: Option<(usize, usize, i32)>,
    /// The colour picker, where the swatch it opened from was drawn, and its square and hue strip
    /// as last drawn.
    picker: Option<Picker>,
    pick_anchor: Option<Rect>,
    pick_square: Rect,
    pick_hue: Rect,
    started: Instant,
    /// A file open in the editor (it takes the page's content side).
    fe: Option<Box<FileEditor>>,
    /// The claude binary the window runs (the file editor's check uses it).
    pub claude_bin: String,
}

impl Settings {
    pub fn new(cfg: &Config, live: Vec<Live>, wake: Waker) -> Settings {
        let mut s = Settings::with_paths(cfg, live, wake, Paths::system(cfg));
        // Snapshot test hook: CRUD_SETTINGS_PAGE=<section 1-6>[:<rows down>[:<presses of →>[:<of
        // Enter>[:1 to open a dropdown]]]] opens on a section with the focus that many rows in, then presses keys
        // (`--settings --snapshot`). Keys can change files, so they're pressed only when the
        // config and every account's folder are in the temp dir (XDG_CONFIG_HOME and
        // accounts there).
        if let Ok(v) = std::env::var("CRUD_SETTINGS_PAGE") {
            let tmp = std::env::temp_dir();
            let safe = s.paths.config.starts_with(&tmp) && s.cfg.accounts.iter().all(|a| s.acct_dir(a).starts_with(&tmp));
            let mut it = v.split(':').map(|p| p.trim().parse::<usize>().ok());
            if let Some(Some(n)) = it.next() {
                s.go_sec(n.saturating_sub(1).min(SECS.len() - 1));
            }
            if let Some(Some(d)) = it.next() {
                s.nav = false;
                let rows = s.rows();
                s.clamp_focus(&rows);
                for _ in 0..d {
                    s.move_row(&rows, 1);
                }
            }
            for k in [Key::Right, Key::Enter] {
                if let Some(Some(r)) = it.next() {
                    if !safe {
                        eprintln!("crud-code: CRUD_SETTINGS_PAGE: not pressing keys; the config and accounts aren't in {}", tmp.display());
                        break;
                    }
                    for _ in 0..r {
                        let _ = s.key(k, Mods::default());
                    }
                }
            }
            // A fifth number: open the focused choice's list (dropdowns are known only once drawn).
            // (After the section's keys, below: CRUD_EDIT_FILE.)
            if let Some(Some(1)) = it.next() {
                let rows = s.rows();
                let (row, w) = s.focus[s.sec];
                if let Some(Widget::Pills { sel, .. }) = s.focused(&rows) {
                    s.menu = Some(Menu { row, w, hi: sel.unwrap_or(0) });
                }
            }
        }
        // Snapshot test hook: CRUD_EDIT_FILE=<path>[:<line>] opens a file in the editor. --type can
        // then press keys (Ctrl+S too), so it opens only files in the temp folder.
        if let Ok(v) = std::env::var("CRUD_EDIT_FILE") {
            let (p, line) = match v.rsplit_once(':') {
                Some((p, n)) if n.parse::<usize>().is_ok() => (p.to_string(), n.parse().ok()),
                _ => (v.clone(), None),
            };
            if Path::new(&p).starts_with(std::env::temp_dir()) {
                s.edit_path(Path::new(&p));
            } else {
                eprintln!("crud-code: CRUD_EDIT_FILE: only files in {} are opened", std::env::temp_dir().display());
            }
            if let (Some(f), Some(n)) = (s.fe.as_mut(), line) {
                f.goto_line(n);
            }
        }
        s
    }

    fn with_paths(cfg: &Config, live: Vec<Live>, wake: Waker, paths: Paths) -> Settings {
        let (tx, rx) = channel();
        let cc_pick = live.first().and_then(|l| cfg.accounts.iter().position(|a| a.name == l.account)).unwrap_or(0);
        let mut s = Settings {
            cfg: cfg.clone(),
            paths,
            live,
            wake,
            tx,
            rx,
            auth: HashMap::new(),
            auth_gen: HashMap::new(),
            user: Vec::new(),
            seen: Vec::new(),
            styles: Vec::new(),
            lsp: Vec::new(),
            raw: None,
            folders: Vec::new(),
            files: Vec::new(),
            audit_size: None,
            sec: 0,
            nav: true,
            focus: [(0, 0); SECS.len()],
            macro_open: None,
            scroll: [0.0; SECS.len()],
            follow: false,
            cc_pick,
            draft: Draft::default(),
            editing: None,
            host: None,
            window_now: config::DEFAULT_WINDOW,
            confirm: None,
            status: None,
            hover: None,
            hits: Vec::new(),
            view: Rect::default(),
            page_rows: 10,
            field_at: None,
            menu: None,
            menu_anchor: None,
            dropdowns: Vec::new(),
            tracks: Vec::new(),
            slide: None,
            picker: None,
            pick_anchor: None,
            pick_square: Rect::default(),
            pick_hue: Rect::default(),
            started: Instant::now(),
            fe: None,
            claude_bin: cfg.claude_bin.clone().unwrap_or_else(|| "claude".into()),
        };
        s.reload();
        for i in 0..s.cfg.accounts.len() {
            s.check_auth(i);
        }
        s
    }

    /// New live data (a tab's engine answered get_settings again).
    pub fn update_live(&mut self, live: Vec<Live>) {
        let same = live.len() == self.live.len()
            && live
                .iter()
                .zip(&self.live)
                .all(|(a, b)| a.account == b.account && a.settings == b.settings && a.init.as_ref().map(|i| (&i.version, i.models.len())) == b.init.as_ref().map(|i| (&i.version, i.models.len())));
        if same {
            return;
        }
        self.live = live;
        self.reload();
    }

    /// Background work finished (auth status checks, …). True if anything changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = self.fe.as_mut().is_some_and(|f| f.pump());
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Auth { account, seq, res } => {
                    if self.auth_gen.get(&account) == Some(&seq) {
                        self.auth.insert(account, res.map_or_else(AuthState::Failed, AuthState::Known));
                    }
                }
                Msg::Usage(seen) => self.seen = seen,
                Msg::Terminal { account, res } => {
                    if let Err(e) = res {
                        self.say(e, COL_ERR);
                    }
                    // (An install may have been what it ran.)
                    let dirs: Vec<PathBuf> = self.cfg.accounts.iter().map(|a| self.acct_dir(a)).collect();
                    self.lsp = self.cfg.accounts.iter().zip(&dirs).map(|(a, d)| crate::lsp::standing(&self.cfg, a, d, &dirs)).collect();
                    self.auth.remove(&account);
                    if let Some(i) = self.cfg.accounts.iter().position(|a| a.name == account) {
                        self.check_auth(i);
                    }
                }
            }
        }
        changed
    }

    /// The scrollbar dragged: this far down (the file editor's, while one's open).
    pub fn scroll_to(&mut self, px: f32) {
        match &mut self.fe {
            Some(f) => f.scroll_to(px),
            None => (self.scroll[self.sec], self.follow) = (px, false),
        }
    }

    /// A file is open in the editor.
    pub fn editing_file(&self) -> bool {
        self.fe.is_some()
    }

    pub fn animating(&self) -> bool {
        self.auth.values().any(|s| *s == AuthState::Checking) || self.fe.as_ref().is_some_and(|f| f.animating())
    }

    /// What happened in the background that the window should act on (a file the editor saved
    /// once Claude Code had checked it).
    pub fn take_fx(&mut self) -> Option<SetFx> {
        let out = self.fe.as_mut()?.take_out()?;
        Some(self.fe_out(out))
    }

    /// A file in the editor has unsaved changes.
    pub fn unsaved(&self) -> bool {
        self.fe.as_ref().is_some_and(|f| f.dirty())
    }

    /// Ask whether to drop the editor's unsaved changes (closing the page with them).
    pub fn ask_close(&mut self) {
        if let Some(f) = self.fe.as_mut() {
            f.ask = Some(fileedit::Ask::Discard);
        }
    }

    /// Open `path` in the file editor (from /memory's list, or the Files section).
    pub fn edit_path(&mut self, path: &Path) {
        let who = match self.cfg.accounts.iter().find(|a| path.starts_with(self.acct_dir(a))) {
            Some(a) => a.name.clone(),
            None if path == self.paths.config => "Crud-Code".into(),
            None => {
                // A project's: the folder it belongs to (the one holding .claude/, or its own).
                let dir = path.ancestors().skip(1).find(|d| d.file_name().is_some_and(|n| n != ".claude" && n != "rules")).unwrap_or(Path::new("/"));
                self.tilde(dir)
            }
        };
        self.open_editor(path, who);
    }

    /// Put the editor's cursor on the line that sets `key` (/hooks, /permissions).
    pub fn editor_find_key(&mut self, key: &str) {
        if let Some(f) = self.fe.as_mut() {
            f.find_key(key);
        }
    }

    /// Show a section by name ("appearance"), unless a file in the editor has unsaved changes.
    pub fn show_section(&mut self, name: &str) {
        if self.fe.as_ref().is_some_and(|f| f.dirty()) {
            return;
        }
        if let Some(i) = SECS.iter().position(|s| format!("{s:?}").eq_ignore_ascii_case(name)) {
            self.fe = None;
            self.go_sec(i);
            self.nav = false;
        }
    }

    fn open_editor(&mut self, path: &Path, who: String) {
        if fileedit::refused(path) {
            self.say("Crud-Code doesn't open credentials.", COL_ERR);
            return;
        }
        self.commit_quietly();
        self.menu = None;
        self.confirm = None;
        let kind = fileedit::Kind::of(path, &self.paths.config);
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.fe = Some(Box::new(FileEditor::open(path, title, who, kind, &self.claude_bin, self.wake.clone())));
        if let Some(i) = SECS.iter().position(|s| *s == Sec::Files) {
            self.sec = i;
            self.nav = false;
        }
    }

    /// What the editor asked for, as the page's effects.
    fn fe_out(&mut self, out: fileedit::Out) -> SetFx {
        let mut fx = SetFx { copy: out.copy, open: out.open, ..SetFx::default() };
        if out.saved
            && let Some(f) = &self.fe
        {
            match f.kind {
                fileedit::Kind::Config => {
                    self.cfg = Config::load_from(&self.paths.config);
                    fx.config_changed = true;
                }
                fileedit::Kind::Claude => {
                    // An account's own settings: its tabs; a project's: every tab looks again.
                    let own: Vec<String> = self.cfg.accounts.iter().filter(|a| f.path.starts_with(self.acct_dir(a))).map(|a| a.name.clone()).collect();
                    fx.accounts_changed = if own.is_empty() { self.names() } else { own };
                }
                _ => {}
            }
            self.reload();
        }
        if out.close {
            self.fe = None;
            self.reload();
            self.follow = true;
        }
        fx
    }

    // ------------------------------------------------------------------- reading ---

    /// The chosen theme's own opacity (what the window has with no `opacity` set).
    /// The chosen theme, and whether it's a light one (its text colours are chosen apart).
    fn theme_now(&self) -> (&'static str, crate::theme::Appearance, bool) {
        let (name, ap) = match self.cfg.theme.as_deref() {
            Some(t) if t.eq_ignore_ascii_case(crate::theme::CUSTOM) => (crate::theme::CUSTOM, self.cfg.custom_theme.unwrap_or_default()),
            t => t.and_then(|t| PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(t))).copied().unwrap_or(PRESETS[0]),
        };
        (name, ap, crate::theme::is_light(ap.background))
    }

    /// The text colours in use for this kind of theme, as a set (the theme's own when none is
    /// chosen): where one's own start from.
    fn text_now(&self, light: bool) -> crate::theme::TextColours {
        let (name, ap, _) = self.theme_now();
        let content = crate::theme::Content::of(name, &ap);
        let chosen = if light { self.cfg.text_colours_light.as_deref() } else { self.cfg.text_colours_dark.as_deref() };
        let custom = if light { &self.cfg.text_custom_light } else { &self.cfg.text_custom_dark };
        crate::theme::chosen_text(chosen, light, content, custom).unwrap_or_else(|| crate::theme::TextColours::own(content, light))
    }

    /// The colour picker's colour, while it's open (the window shows it).
    pub fn picking(&self) -> Option<(config::Pick, u32)> {
        self.picker.as_ref().map(|p| (p.pick, p.col))
    }

    /// The text colours offered for this kind of theme.
    fn text_choices(light: bool) -> Vec<&'static crate::theme::TextColours> {
        crate::theme::TEXT_COLOURS.iter().filter(|t| t.light == light).collect()
    }

    fn theme_opacity(&self) -> u8 {
        self.cfg.theme.as_deref().and_then(|t| crate::theme::Appearance::of(t, self.cfg.custom_theme)).unwrap_or_default().opacity
    }

    fn acct_dir(&self, a: &Account) -> PathBuf {
        a.config_dir.clone().unwrap_or_else(|| self.paths.home.join(".claude"))
    }

    /// `~/x` for display and for what's written to config.json.
    fn tilde(&self, p: &Path) -> String {
        match p.strip_prefix(&self.paths.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => p.display().to_string(),
        }
    }

    fn expand(&self, s: &str) -> PathBuf {
        match s.strip_prefix("~/") {
            Some(rest) => self.paths.home.join(rest),
            None if s == "~" => self.paths.home.clone(),
            None => PathBuf::from(s),
        }
    }

    fn live_for(&self, ai: usize) -> Option<&Live> {
        let name = &self.cfg.accounts.get(ai)?.name;
        self.live.iter().find(|l| &l.account == name)
    }

    fn live_settings(&self, ai: usize) -> Option<&Value> {
        self.live_for(ai).and_then(|l| l.settings.as_ref())
    }

    /// Read everything the page shows from disk again.
    fn reload(&mut self) {
        self.user = self.cfg.accounts.iter().map(|a| read_user(&self.acct_dir(a))).collect();
        // Each account's usage, from its state file (big: read off the window's thread).
        let files: Vec<PathBuf> = self.cfg.accounts.iter().map(|a| crate::usage::state_file(a.config_dir.as_ref().map(|_| self.acct_dir(a)).as_deref(), &self.paths.home)).collect();
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let _ = std::thread::Builder::new().name("plan-usage".into()).spawn(move || {
            let _ = tx.send(Msg::Usage(files.iter().map(|f| crate::usage::read(f)).collect()));
            wake();
        });
        self.styles = self.cfg.accounts.iter().map(|a| own_styles(&self.acct_dir(a).join("output-styles"))).collect();
        let dirs: Vec<PathBuf> = self.cfg.accounts.iter().map(|a| self.acct_dir(a)).collect();
        self.lsp = self.cfg.accounts.iter().zip(&dirs).map(|(a, d)| crate::lsp::standing(&self.cfg, a, d, &dirs)).collect();
        self.raw = match fs::read_to_string(&self.paths.config) {
            Ok(s) => Some(serde_json::from_str::<Value>(&s).map_err(|e| format!("not valid JSON ({e})")).and_then(|v| if v.is_object() { Ok(v) } else { Err("not a JSON object".into()) })),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => Some(Err(e.to_string())),
        };
        self.folders = match &self.raw {
            Some(Ok(v)) => v.get("folders").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, a)| a.as_str().map(|a| (k.clone(), a.to_string()))).collect()).unwrap_or_default(),
            _ => self.cfg.folders.iter().map(|(p, a)| (self.tilde(p), a.clone())).collect(),
        };
        self.files = self.list_files();
        self.audit_size = fs::metadata(&self.paths.audit).ok().map(|m| m.len());
        let n = self.cfg.accounts.len();
        if self.cc_pick > n || (self.cc_pick == n && n < 2) {
            self.cc_pick = 0;
        }
        if self.draft.folder_account >= n {
            self.draft.folder_account = 0;
        }
    }

    fn list_files(&self) -> Vec<FileEntry> {
        let entry = |kind: FileKind, account: Option<usize>, label: String, path: PathBuf| {
            let meta = fs::metadata(&path).ok();
            let json = matches!(kind, FileKind::Config | FileKind::Settings | FileKind::Local);
            let json_err = if json && meta.as_ref().is_some_and(|m| m.len() < 8 << 20) {
                fs::read_to_string(&path).ok().and_then(|s| match serde_json::from_str::<Value>(&s) {
                    Ok(v) if v.is_object() => None,
                    Ok(_) => Some("not a JSON object".to_string()),
                    Err(e) => Some(format!("invalid JSON: line {}", e.line())),
                })
            } else {
                None
            };
            FileEntry { kind, account, label, size: meta.map(|m| m.len()), bak: bak_of(&path).is_file(), json_err, path }
        };
        let mut v = vec![entry(FileKind::Config, None, "config.json".into(), self.paths.config.clone())];
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            let dir = self.acct_dir(a);
            v.push(entry(FileKind::Settings, Some(i), "settings.json".into(), dir.join("settings.json")));
            v.push(entry(FileKind::Memory, Some(i), "CLAUDE.md".into(), dir.join("CLAUDE.md")));
            if dir.join("settings.local.json").exists() {
                v.push(entry(FileKind::Local, Some(i), "settings.local.json".into(), dir.join("settings.local.json")));
            }
            let main = if a.config_dir.is_some() { dir.join(".claude.json") } else { self.paths.home.join(".claude.json") };
            v.push(entry(FileKind::Main, Some(i), ".claude.json".into(), main));
        }
        v
    }

    fn user_value(&self, ai: usize, path: &[&str]) -> Option<Value> {
        match self.user.get(ai) {
            Some(UserFile::Ok(v)) => get_path(v, path).cloned(),
            _ => None,
        }
    }

    /// A key of Crud-Code's config.json as written (None: not set, or no file).
    fn raw_get(&self, path: &[&str]) -> Option<&Value> {
        match &self.raw {
            Some(Ok(v)) => get_path(v, path),
            _ => None,
        }
    }

    // -------------------------------------------------------------------- auth ---

    /// Ask `claude auth status` about account `ai`, in the background.
    fn check_auth(&mut self, ai: usize) {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return };
        if !self.acct_dir(&a).is_dir() {
            // Running claude against a missing folder would create it.
            self.auth.insert(a.name, AuthState::NoDir);
            return;
        }
        if !self.paths.checks {
            return;
        }
        let seq = self.auth_gen.get(&a.name).copied().unwrap_or(0) + 1;
        self.auth_gen.insert(a.name.clone(), seq);
        self.auth.insert(a.name.clone(), AuthState::Checking);
        let (tx, wake, bin) = (self.tx.clone(), self.wake.clone(), self.paths.bin.clone());
        let spawned = std::thread::Builder::new().name("auth-status".into()).spawn(move || {
            let res = run_auth_status(&bin, a.config_dir.as_deref());
            let _ = tx.send(Msg::Auth { account: a.name, seq, res });
            wake();
        });
        if spawned.is_err() {
            self.say("couldn't start the login check", COL_ERR);
        }
    }

    /// Log in or out (`what`) in a terminal; the status is checked again when it closes.
    fn open_terminal(&mut self, ai: usize, what: &'static str) {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return };
        let script = auth_script(&self.paths.bin, a.config_dir.as_deref(), what, &a.name);
        let Some(term) = find_terminal() else {
            self.say("No terminal found: set $TERMINAL.", COL_ERR);
            return;
        };
        self.auth.insert(a.name.clone(), AuthState::Terminal(what));
        self.say(format!("{what} for {} is open in {}; this updates when it's done.", a.name, term[0]), COL_DIM);
        self.spawn_terminal(term, script, a.name);
    }

    /// Install account `ai`'s language server plugin `n`, in a terminal (its marketplace added
    /// first if the account doesn't know it); the list is read again when it's done.
    fn install_lsp(&mut self, ai: usize, n: usize) {
        let (Some(a), Some(l)) = (self.cfg.accounts.get(ai).cloned(), self.lsp.get(ai).and_then(|v| v.get(n)).cloned()) else { return };
        let dirs: Vec<PathBuf> = self.cfg.accounts.iter().map(|a| self.acct_dir(a)).collect();
        let Some(cmds) = crate::lsp::install_script(&self.paths.bin, &dirs, &self.acct_dir(&a), &l.server.id) else {
            return self.say(format!("Where {} comes from isn't known here.", l.server.id), COL_ERR);
        };
        let Some(term) = find_terminal() else {
            return self.say("No terminal found: set $TERMINAL.", COL_ERR);
        };
        let mut script = format!("unset {};", SCRUBBED_ENV.join(" "));
        match &a.config_dir {
            Some(d) => script.push_str(&format!(" export CLAUDE_CONFIG_DIR={};", sh_quote(&d.to_string_lossy()))),
            None => script.push_str(" unset CLAUDE_CONFIG_DIR;"),
        }
        script.push_str(&format!(
            " echo {}; echo; {cmds}; echo; printf '%s' {}; read _",
            sh_quote(&format!("Crud-Code: {} for the {} account", l.server.id, a.name)),
            sh_quote("Done. Press Enter to close this window. ")
        ));
        self.spawn_terminal(term, script, a.name);
    }

    /// Log work account `ai`'s tabs in to GitHub, in a terminal: `gh auth login` with a pasted
    /// token, run inside the account's sandbox (so gh can't reach the login in your keyring, let
    /// alone replace it), saved in its own home (`<account dir>/home/.config/gh`), where its tabs
    /// look (GH_CONFIG_DIR).
    fn github_login(&mut self, ai: usize) {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return };
        if self.cfg.sandbox_for(&a).mode != SandboxMode::OwnFolders {
            return self.say(format!("Set {}'s sandbox to “only its own folders” first: outside it, gh could use the GitHub login in your keyring.", a.name), COL_WARN);
        }
        if !crate::sandbox::available() {
            return self.say("bubblewrap (bwrap) isn't installed, so this can't run sandboxed.", COL_ERR);
        }
        let gh = self.acct_dir(&a).join("home/.config/gh");
        if let Err(e) = fs::create_dir_all(&gh) {
            return self.say(format!("couldn't make {}: {e}", self.tilde(&gh)), COL_ERR);
        }
        let Some(p) = crate::sandbox::policy(&self.cfg, &a, &gh, &[]) else { return };
        let Some(term) = find_terminal() else {
            return self.say("No terminal found: set $TERMINAL.", COL_ERR);
        };
        let bwrap = crate::sandbox::bwrap_args(&p, &config::home(), crate::sandbox::uid());
        let script = github_script(&bwrap, &gh, &a.name);
        self.say(format!("The GitHub login for {} tabs is open in {}.", a.name, term[0]), COL_DIM);
        self.spawn_terminal(term, script, a.name);
    }

    /// Run `script` in terminal `term`; when it's done, the account's login is checked again.
    fn spawn_terminal(&mut self, term: Vec<String>, script: String, account: String) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let _ = std::thread::Builder::new().name("auth-terminal".into()).spawn(move || {
            let never = std::sync::atomic::AtomicBool::new(false);
            let res = crate::platform::run_in_terminal(&term, &script, SCRUBBED_ENV, &never).map(|_| ());
            let _ = tx.send(Msg::Terminal { account, res });
            wake();
        });
    }

    fn auth_note(&self, a: &Account) -> (String, u32) {
        const SPIN: [char; 6] = ['✻', '✶', '✷', '✸', '✹', '✺'];
        match self.auth.get(&a.name) {
            None => (String::new(), COL_DIM),
            Some(AuthState::Checking) => (format!("{} checking login…", SPIN[(self.started.elapsed().as_millis() / 200) as usize % SPIN.len()]), COL_DIM),
            Some(AuthState::NoDir) => ("not set up yet".into(), COL_WARN),
            Some(AuthState::Terminal(w)) => (format!("{w} open in a terminal…"), COL_WARN),
            Some(AuthState::Failed(e)) => (format!("couldn't check: {e}"), COL_ERR),
            Some(AuthState::Known(au)) if au.logged_in => (format!("✓ logged in{}", if au.plan.is_empty() { String::new() } else { format!(" · {}", cap(&au.plan)) }), COL_OK),
            Some(AuthState::Known(_)) => ("✗ not logged in".into(), COL_ERR),
        }
    }

    // -------------------------------------------------------------------- rows ---

    fn rows(&self) -> Vec<Row> {
        let mut rows = match SECS[self.sec] {
            Sec::Accounts => self.rows_accounts(),
            Sec::Folders => self.rows_folders(),
            Sec::Hosts => self.rows_hosts(),
            Sec::Claude => self.rows_claude(),
            Sec::Work => self.rows_work(),
            Sec::Tools => self.rows_tools(),
            Sec::Macros => self.rows_macros(),
            Sec::Usage => self.rows_usage(),
            Sec::Behaviour => self.rows_behaviour(),
            Sec::Appearance => self.rows_appearance(),
            Sec::Files => self.rows_files(),
        };
        // A pending confirmation takes over the row of the button that asked for it.
        if let Some(c) = &self.confirm
            && let Some(r) = rows.iter_mut().find(|r| r.widgets.iter().any(|w| w.act() == c))
        {
            let (q, yes) = self.confirm_text(c);
            r.widgets = vec![Widget::Button { label: yes, act: Act::Confirm, tone: Tone::Danger }, Widget::button("Cancel", Act::Cancel)];
            r.note = q;
            r.note_col = Some(COL_WARN);
            r.note_after = true;
            r.help = "enter on the first button confirms · esc cancels".into();
        }
        rows
    }

    fn confirm_text(&self, a: &Act) -> (String, String) {
        let name = |i: &usize| self.cfg.accounts.get(*i).map(|a| a.name.clone()).unwrap_or_default();
        match a {
            Act::Remove(i) => (format!("Remove {} from Crud-Code? Its folder and login stay.", name(i)), "Yes, remove".into()),
            Act::Logout(i) => (format!("Log {} out of Claude Code?", name(i)), "Yes, log out".into()),
            Act::MacroRemove(i) => (format!("Remove /crud {}?", self.cfg.macros.get(*i).map(|m| m.name.as_str()).unwrap_or_default()), "Yes, remove".into()),
            Act::RestoreBak(i) => {
                let f = self.files.get(*i).map(|f| self.tilde(&f.path)).unwrap_or_default();
                (format!("Swap {f} with its .bak?"), "Yes, restore".into())
            }
            _ => ("Sure?".into(), "Yes".into()),
        }
    }

    fn names(&self) -> Vec<String> {
        self.cfg.accounts.iter().map(|a| a.name.clone()).collect()
    }

    fn rows_accounts(&self) -> Vec<Row> {
        let mut v = Vec::new();
        let n = self.cfg.accounts.len();
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            let dir = self.acct_dir(a);
            let is_default = a.name == self.cfg.default_account;
            let (state, col) = self.auth_note(a);
            let role = format!("{}{}", if a.work { "work" } else { "personal" }, if is_default { " · default" } else { "" });
            v.push(Row { style: Style::Card, label: a.name.clone(), value: role, ..Row::default() }.tint(if a.work { COL_WORK } else { COL_BRAND }).note(state, col));
            let missing = if dir.is_dir() { "" } else { "  (not there yet: logging in creates it)" };
            v.push(Row::info("Folder", format!("{}{missing}", self.tilde(&dir))).indent(2));
            if let Some(AuthState::Known(au)) = self.auth.get(&a.name)
                && au.logged_in
            {
                let parts: Vec<String> = [au.method.clone(), cap(&au.plan), au.org.clone(), au.email.clone()].into_iter().filter(|s| !s.is_empty()).collect();
                v.push(Row::info("Login", parts.join(" · ")).indent(2));
            }
            let logged_in = matches!(self.auth.get(&a.name), Some(AuthState::Known(au)) if au.logged_in);
            let mut b = vec![Widget::Button { label: "Log in".into(), act: Act::Login(i), tone: if logged_in { Tone::Normal } else { Tone::Primary } }];
            if logged_in {
                b.push(Widget::button("Log out", Act::Logout(i)));
            }
            if !is_default {
                b.push(Widget::button("Make default", Act::MakeDefault(i)));
            }
            if dir.is_dir() {
                b.push(Widget::button("Open folder", Act::OpenDir(i)));
            }
            b.push(Widget::button("Re-check", Act::Recheck(i)));
            if n > 1 {
                b.push(Widget::Button { label: "Remove".into(), act: Act::Remove(i), tone: Tone::Danger });
            }
            v.push(Row::control("", "Log in / Log out open a terminal running `claude auth` for this account. Remove only takes it out of Crud-Code.", b).indent(2));
            v.push(Row::gap());
        }
        v.push(Row::heading("Add an account"));
        let ph = if self.draft.name.trim().is_empty() { "~/.claude-<name>".to_string() } else { format!("~/.claude-{}", self.draft.name.trim()) };
        v.push(Row::control("Name", "A short name: letters, digits, - and _.", vec![Widget::field(&self.draft.name, "e.g. client", 24, Act::NewName)]));
        v.push(Row::control("Config folder", "Its CLAUDE_CONFIG_DIR. Blank: ~/.claude-<name>. Logging in creates it.", vec![Widget::field(&self.draft.dir, &ph, 0, Act::NewDir)]));
        v.push(Row::control(
            "Role",
            "Work accounts are sandboxed and only reached through approved handoffs.",
            vec![Widget::Pills { opts: vec!["personal".into(), "work".into()], sel: Some(self.draft.work as usize), act: Act::NewRole }],
        ));
        let check = if self.draft.name.trim().is_empty() {
            (String::new(), COL_DIM)
        } else {
            match self.new_account_check() {
                Ok((_, _, dir)) => (format!("Its folder: {}{}", self.tilde(&dir), if dir.is_dir() { "" } else { " (made when you log in)" }), COL_DIM),
                Err(e) => (e, COL_WARN),
            }
        };
        v.push(
            Row::control(
                "",
                "Adds it to Crud-Code's config.json. Nothing is created on disk until you log in.",
                vec![Widget::Button { label: "Add account".into(), act: Act::AddAccount, tone: Tone::Primary }],
            )
            .note(check.0, check.1)
            .after(),
        );
        v.push(Row::hint("Removing an account only takes it out of Crud-Code: its folder, settings and login stay where they are."));
        v
    }

    fn rows_hosts(&self) -> Vec<Row> {
        use crate::host::Standing;
        let mut v = Vec::new();
        let hosts = self.host.as_ref().map(|h| h.hosts.as_slice()).unwrap_or(&[]);
        for (hi, h) in hosts.iter().enumerate() {
            v.push(Row::heading(match h.found.as_ref().or(h.ssh.as_ref()) {
                None => format!("This computer · {}", h.name),
                Some(a) if *a != h.name => format!("{} · {a}", h.name),
                Some(a) => a.clone(),
            }));
            if h.ssh.is_none() {
                self.rows_here(&mut v);
            }
            let retry = || Widget::button("Try again", Act::HostRetry(hi));
            let remove = || Widget::Button { label: "Remove".into(), act: Act::HostRemove(hi), tone: Tone::Danger };
            match (&h.standing, h.ssh.is_some()) {
                (Standing::Off, _) => v.push(Row::control("Host", "", vec![Widget::Button { label: "Start".into(), act: Act::HostStart, tone: Tone::Primary }]).note("not running", COL_DIM).after()),
                (Standing::Connecting, true) => v.push(Row::control("Connecting…", "", vec![remove()])),
                (Standing::NeedsSetup(e), _) => v.push(
                    Row::control("Not set up", "", vec![Widget::Button { label: "Set up".into(), act: Act::HostSetup(hi), tone: Tone::Primary }, retry(), remove()]).note(e.clone(), COL_WARN).after(),
                ),
                (Standing::Failed(e), true) => v.push(Row::control("Can't connect", "", vec![retry(), remove()]).note(e.clone(), COL_ERR).after()),
                (Standing::Up, true) => v.push(Row::control("Connected", "", vec![remove()])),
                (Standing::Up, false) => v.push(Row::control("Host", "", vec![Widget::Button { label: "Stop".into(), act: Act::HostQuit, tone: Tone::Danger }]).note("running", COL_DIM).after()),
                _ => {}
            }
            if h.standing == Standing::Up && h.tabs.is_empty() {
                v.push(Row::info("Tabs", "none running"));
            }
            for t in &h.tabs {
                let tab = t["tab"].as_u64().unwrap_or(0);
                let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
                let state = if t["asks"].as_bool() == Some(true) {
                    "waiting for you".to_string()
                } else if t["alive"].as_bool() == Some(false) {
                    "stopped".to_string()
                } else {
                    s("status")
                };
                let at = if h.ssh.is_none() { self.tilde(std::path::Path::new(&s("cwd"))) } else { s("cwd") };
                let about = format!("{} · {at} · {state}", s("account"));
                let col = if t["asks"].as_bool() == Some(true) { COL_WARN } else { COL_DIM };
                v.push(
                    Row::control(
                        crate::host::tab_title(t, self.cfg.session_names),
                        "",
                        vec![Widget::button("Open", Act::HostOpen(hi, tab)), Widget::Button { label: "Stop".into(), act: Act::HostStop(hi, tab), tone: Tone::Danger }],
                    )
                    .note(about, col)
                    .after(),
                );
            }
            v.push(Row::gap());
        }
        v.push(Row::heading("Add a computer"));
        v.push(Row::control(
            "Address",
            "",
            vec![Widget::field(&self.draft.host_addr, "user@computer", 0, Act::HostAddr), Widget::Button { label: "Add".into(), act: Act::HostAdd, tone: Tone::Primary }],
        ));
        v
    }

    /// This computer: its name, the addresses to add it by elsewhere, its SSH.
    fn rows_here(&self, v: &mut Vec<Row>) {
        use crate::host::Sshd;
        let Some(view) = &self.host else { return };
        v.push(Row::control("Name", "", vec![Widget::field(&self.cfg.computer_name, &crate::host::hostname(), 0, Act::ComputerName)]));
        if view.here.addrs.is_empty() {
            v.push(Row::info("Address", "no network"));
        }
        for (i, (kind, addr)) in view.here.addrs.iter().enumerate() {
            v.push(Row::control(addr.clone(), "", vec![Widget::button("Copy", Act::HostCopy(i))]).note(kind.clone(), COL_DIM).after());
        }
        v.push(match view.here.ssh {
            Sshd::On => Row::info("SSH", "on"),
            Sshd::Off => Row::control("SSH", "", vec![Widget::Button { label: "Turn on".into(), act: Act::SshOn, tone: Tone::Primary }]).note("off", COL_WARN).after(),
            Sshd::Missing => Row::control("SSH", "", vec![Widget::Button { label: "Install".into(), act: Act::SshOn, tone: Tone::Primary }]).note("not installed", COL_WARN).after(),
        });
    }

    fn rows_folders(&self) -> Vec<Row> {
        let names = self.names();
        let mut v = Vec::new();
        let sel = names.iter().position(|n| *n == self.cfg.default_account);
        v.push(Row::control("Default account", "default_account: the account for any folder not listed below.", vec![Widget::Pills { opts: names.clone(), sel, act: Act::DefaultAccount }]));
        v.push(Row::hint("A new tab opens on the account of the longest listed folder that contains it; any other folder opens on the default account."));
        v.push(Row::gap());
        v.push(Row::heading(format!("Folders · {}", self.folders.len())));
        if self.folders.is_empty() {
            v.push(Row::hint("None yet: every folder opens on the default account."));
        }
        for (i, (key, acc)) in self.folders.iter().enumerate() {
            let mut opts = names.clone();
            let sel = opts.iter().position(|n| n == acc).unwrap_or_else(|| {
                opts.push(format!("{acc}?"));
                opts.len() - 1
            });
            let (note, col) = if self.cfg.account(acc).is_none() {
                (format!("no account {acc}"), COL_ERR)
            } else if !self.expand(key).is_dir() {
                ("folder missing".to_string(), COL_WARN)
            } else {
                (String::new(), COL_DIM)
            };
            v.push(
                Row::control(
                    "",
                    "Enter edits the folder; ←→ picks its account; Del removes the mapping.",
                    vec![
                        Widget::field(key, "folder", 0, Act::FolderPath(i)),
                        Widget::Pills { opts, sel: Some(sel), act: Act::FolderAccount(i) },
                        Widget::Button { label: "Remove".into(), act: Act::FolderRemove(i), tone: Tone::Danger },
                    ],
                )
                .note(note, col)
                .after(),
            );
        }
        v.push(Row::gap());
        v.push(Row::heading("Add a folder"));
        v.push(Row::control(
            "",
            "A folder (~/… is fine) and the account its tabs open on.",
            vec![
                Widget::field(&self.draft.folder, "~/Github/project", 0, Act::NewFolder),
                Widget::Pills { opts: names, sel: Some(self.draft.folder_account), act: Act::NewFolderAccount },
                Widget::Button { label: "Add".into(), act: Act::AddFolder, tone: Tone::Primary },
            ],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Try a folder"));
        let probe = self.draft.probe.trim();
        let (res, col) = if probe.is_empty() {
            (String::new(), COL_DIM)
        } else {
            let p = self.expand(probe);
            if !p.is_absolute() {
                ("give a full path (or ~/…)".to_string(), COL_WARN)
            } else {
                let a = self.cfg.account_for(&p);
                let via = self.cfg.folders.iter().find(|(f, _)| p.starts_with(f));
                (format!("Opens on {}, {}", a.name, via.map_or("the default account".to_string(), |(f, _)| format!("because of {}", self.tilde(f)))), if a.work { COL_WORK } else { COL_BRAND })
            }
        };
        v.push(Row::control("", "Type any folder to see which account a tab there would open on.", vec![Widget::field(&self.draft.probe, "any folder", 0, Act::TryFolder)]).note(res, col).after());
        v
    }

    /// The macros, each by name with its steps in short; or the one being edited, its steps.
    fn rows_macros(&self) -> Vec<Row> {
        if let Some((i, m)) = self.macro_open.and_then(|i| self.cfg.macros.get(i).map(|m| (i, m))) {
            return self.rows_macro(i, m);
        }
        let mut v = vec![Row::heading(format!("Macros · {}", self.cfg.macros.len()))];
        if self.cfg.macros.is_empty() {
            v.push(Row::hint("None yet."));
        }
        for (i, m) in self.cfg.macros.iter().enumerate() {
            let steps: Vec<String> = m.steps.iter().map(crate::macros::Step::summary).collect();
            let mut said = if steps.is_empty() { "no steps yet".to_string() } else { steps.join(" · ") };
            if said.chars().count() > 110 {
                said = said.chars().take(109).collect::<String>() + "…";
            }
            v.push(
                Row::control(
                    format!("/crud {}", m.name),
                    "Enter edits its steps; Del removes it.",
                    vec![Widget::button("Edit", Act::MacroEdit(i)), Widget::Button { label: "Remove".into(), act: Act::MacroRemove(i), tone: Tone::Danger }],
                )
                .note(said, COL_DIM),
            );
        }
        v.push(Row::gap());
        v.push(Row::heading("Add a macro"));
        v.push(Row::control(
            "",
            "One word: /crud <name> runs it.",
            vec![Widget::field(&self.draft.macro_name, "name", 0, Act::NewMacro), Widget::Button { label: "Add".into(), act: Act::AddMacro, tone: Tone::Primary }],
        ));
        v
    }

    /// Macro `i` on its own: its name, then its steps in order.
    fn rows_macro(&self, i: usize, m: &crate::macros::Macro) -> Vec<Row> {
        use crate::macros::Step;
        let mut v = vec![Row::control(
            "Name",
            "/crud <name> [args] runs it; Esc goes back to the list.",
            vec![Widget::field(&m.name, "name", 0, Act::MacroName(i)), Widget::Button { label: "Remove".into(), act: Act::MacroRemove(i), tone: Tone::Danger }],
        )];
        v.push(Row::gap());
        v.push(Row::heading(format!("Steps · {}", m.steps.len())));
        if m.steps.is_empty() {
            v.push(Row::hint("None yet."));
        }
        let names = self.names();
        for (j, step) in m.steps.iter().enumerate() {
            let mut w = vec![Widget::Pills { opts: Step::KINDS.iter().map(|k| k.to_string()).collect(), sel: Some(step.kind()), act: Act::StepKind(i, j) }];
            let (help, note) = match step {
                Step::Run(t) => {
                    w.push(Widget::field(t, "shell lines ($1 $@: its arguments)", 0, Act::StepText(i, j)));
                    ("Shell lines, in the macro's own terminal; $1…$9 and $@ are its arguments.", None)
                }
                Step::Type(t) => {
                    w.push(Widget::field(t, "a message or a /command", 0, Act::StepText(i, j)));
                    ("A message to Claude (its reply comes before the next step) or a command.", None)
                }
                Step::Tab { account, folder } => {
                    let mut opts = vec!["this tab's".to_string()];
                    opts.extend(names.iter().cloned());
                    let sel = if account.is_empty() {
                        0
                    } else {
                        names.iter().position(|n| n == account).map(|k| k + 1).unwrap_or_else(|| {
                            opts.push(format!("{account}?"));
                            opts.len() - 1
                        })
                    };
                    w.push(Widget::Pills { opts, sel: Some(sel), act: Act::StepAccount(i, j) });
                    w.push(Widget::field(folder, "folder (empty: a scratch chat)", 0, Act::StepText(i, j)));
                    let note = (!folder.trim().is_empty() && !self.expand(folder.trim()).is_dir()).then_some("folder missing");
                    ("The open tab with this account and folder, else a new one.", note)
                }
            };
            if j > 0 {
                w.push(Widget::button("↑", Act::StepUp(i, j)));
            }
            w.push(Widget::Button { label: "Remove".into(), act: Act::StepRemove(i, j), tone: Tone::Danger });
            let row = Row::control(format!("{}", j + 1), help, w);
            v.push(match note {
                Some(n) => row.note(n, COL_WARN).after(),
                None => row,
            });
        }
        v.push(Row::control("", "Another step, after the last.", vec![Widget::button("Add step", Act::StepAdd(i))]));
        v
    }

    fn rows_claude(&self) -> Vec<Row> {
        let mut names = self.names();
        if names.len() > 1 {
            names.push("side by side".into());
        }
        let mut v = vec![Row::control("Account", "Whose settings.json to show and change.", vec![Widget::Pills { opts: names, sel: Some(self.cc_pick), act: Act::CcAccount }])];
        if self.cc_pick >= self.cfg.accounts.len() {
            v.extend(self.rows_compare());
            return v;
        }
        let ai = self.cc_pick;
        let dir = self.acct_dir(&self.cfg.accounts[ai]);
        let detail = self.live_settings(ai);
        let (src, col) = if detail.is_some() { ("live: a tab on this account is open", COL_OK) } else { ("from the file: no tab open on this account", COL_DIM) };
        v.push(Row::info("File", self.tilde(&dir.join("settings.json"))).note(src, col));
        match &self.user[ai] {
            UserFile::NoDir => {
                v.push(Row::hint(format!("{} doesn't exist yet. Log this account in (Accounts) to set it up.", self.tilde(&dir))));
                return v;
            }
            UserFile::Bad(e) => {
                v.push(
                    Row::control("", "Fix the file first: nothing here writes to a file it can't read.", vec![Widget::button("Open settings.json", Act::OpenSettings)])
                        .note(format!("settings.json is {e}"), COL_ERR)
                        .after(),
                );
                return v;
            }
            _ => {}
        }
        let mut group = "";
        for (k, key) in CC_KEYS.iter().enumerate() {
            if key.group != group {
                v.push(Row::gap());
                v.push(Row::heading(key.group));
                group = key.group;
            }
            v.push(self.cc_row(ai, k, detail));
            if key.path == ["permissions", "defaultMode"] {
                v.push(self.rules_row(ai, detail));
            }
        }
        let plugins = self.plugins(ai);
        if !plugins.is_empty() {
            v.push(Row::gap());
            v.push(Row::heading("Plugins"));
            for id in plugins {
                let path = ["enabledPlugins", id.as_str()];
                let on = self.user_value(ai, &path).or_else(|| detail.and_then(|d| d.get("effective")).and_then(|e| get_path(e, &path)).cloned()).and_then(|v| v.as_bool()).unwrap_or(false);
                let (note, col) = origin_note(detail, &path, self.user_value(ai, &path).is_some(), |v| if v.as_bool() == Some(true) { "on".into() } else { "off".into() });
                let short = id.split('@').next().unwrap_or(&id).to_string();
                v.push(
                    Row::control(short, format!("enabledPlugins.{id}: its skills and agents are described in every request."), vec![Widget::Toggle { on, act: Act::Plugin(id.clone()) }])
                        .note(note, col),
                );
            }
        }
        // Language servers to act on: one to install (its program is here), or one whose program
        // its tabs can't reach. (Those that work, or are switched off, are under Plugins.)
        let servers: Vec<(usize, &crate::lsp::Standing)> = self.lsp.get(ai).into_iter().flatten().enumerate().filter(|(_, l)| !l.installed || (l.enabled && !l.works())).collect();
        if !servers.is_empty() {
            v.push(Row::gap());
            v.push(Row::heading("Language servers"));
            for (n, l) in servers {
                let short = l.server.id.split('@').next().unwrap_or(&l.server.id).to_string();
                let (buttons, col) = if l.installed { (Vec::new(), COL_WARN) } else { (vec![Widget::button("Install", Act::LspInstall(ai, n))], COL_DIM) };
                let note = if l.installed { crate::lsp::say(l) } else { "not installed".into() };
                v.push(Row::control(short, format!("{} · {}", l.server.programs.join(", "), l.server.endings.join(" ")), buttons).note(note, col));
            }
        }
        v.push(Row::gap());
        v.push(Row::hint(
            "The left column is this account's settings.json; the right says what applies: a project's .claude/settings.json or settings.local.json can override it. Del resets a key to its default.",
        ));
        v
    }

    /// Plugin ids this account mentions (its file, and what its tab says is in effect).
    fn plugins(&self, ai: usize) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let mut add = |m: Option<&Value>| {
            for k in m.and_then(Value::as_object).map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                if !ids.contains(&k) {
                    ids.push(k);
                }
            }
        };
        add(self.user_value(ai, &["enabledPlugins"]).as_ref());
        add(self.live_settings(ai).and_then(|d| d.get("effective")).and_then(|e| e.get("enabledPlugins")));
        ids
    }

    fn model_opts(&self, ai: usize, path: &[&str]) -> Vec<String> {
        let mut v = vec!["default".to_string()];
        match self.live_for(ai).and_then(|l| l.init.as_ref()).filter(|i| !i.models.is_empty()) {
            Some(init) => v.extend(init.models.iter().map(|m| m.value.clone()).filter(|m| m != "default" && !m.starts_with("claude-"))),
            None => v.extend(MODEL_ALIASES.iter().map(|s| s.to_string())),
        }
        if let Some(cur) = self.user_value(ai, path).and_then(|v| v.as_str().map(String::from))
            && !v.contains(&cur)
        {
            v.push(cur);
        }
        v.push(OTHER.into());
        v
    }

    /// Output styles: the default, Claude Code's own, the account's, the one set if it's none
    /// of those, and other….
    fn style_opts(&self, ai: usize) -> Vec<String> {
        let mut v = vec!["default".to_string()];
        v.extend(STYLES.iter().map(|s| s.to_string()));
        for s in self.styles.get(ai).into_iter().flatten() {
            if !v.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                v.push(s.clone());
            }
        }
        if let Some(cur) = self.user_value(ai, &["outputStyle"]).and_then(|v| v.as_str().map(String::from))
            && !v.iter().any(|x| x.eq_ignore_ascii_case(&cur))
        {
            v.push(cur);
        }
        v.push(OTHER.into());
        v
    }

    fn effort_opts(&self, ai: usize) -> Vec<String> {
        let mut v = vec!["default".to_string()];
        let model = self.user_value(ai, &["model"]).and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "default".into());
        let live = self
            .live_for(ai)
            .and_then(|l| l.init.as_ref())
            .and_then(|i| i.models.iter().find(|m| m.value == model).or_else(|| i.models.iter().find(|m| m.value == "default")))
            .map(|m| m.efforts.clone())
            .filter(|e| !e.is_empty());
        match live {
            Some(e) => v.extend(e),
            None => v.extend(EFFORTS.iter().map(|s| s.to_string())),
        }
        if let Some(cur) = self.user_value(ai, &["effortLevel"]).and_then(|v| v.as_str().map(String::from))
            && !v.contains(&cur)
        {
            v.push(cur);
        }
        v
    }

    fn cc_row(&self, ai: usize, k: usize, detail: Option<&Value>) -> Row {
        let key = &CC_KEYS[k];
        let file = self.user_value(ai, key.path);
        let act = Act::Cc(k);
        let widget = match key.kind {
            Ck::Bool { default, invert } => Widget::Toggle { on: file.as_ref().and_then(Value::as_bool).unwrap_or(default) != invert, act },
            Ck::Explicit { default } => Widget::Toggle { on: file.as_ref().and_then(Value::as_bool).unwrap_or(default), act },
            Ck::EnvFlag { invert } => Widget::Toggle { on: file.as_ref().is_some_and(env_truthy) != invert, act },
            Ck::Choice(opts) => {
                let cur = file.as_ref().and_then(Value::as_str).unwrap_or("");
                let mut labels: Vec<String> = opts.iter().map(|(_, l)| l.to_string()).collect();
                let sel = opts.iter().position(|(v, _)| *v == cur || (v.is_empty() && matches!(cur, "default" | "manual"))).unwrap_or_else(|| {
                    labels.push(if cur == "bypassPermissions" { "bypass".into() } else { cur.to_string() });
                    labels.len() - 1
                });
                Widget::Pills { opts: labels, sel: Some(sel), act }
            }
            Ck::Model => {
                let opts = self.model_opts(ai, key.path);
                let cur = file.as_ref().and_then(Value::as_str).unwrap_or("default");
                let sel = opts.iter().position(|o| o == cur);
                Widget::Pills { opts, sel, act }
            }
            Ck::Style => {
                let opts = self.style_opts(ai);
                let cur = file.as_ref().and_then(Value::as_str).unwrap_or("default");
                let sel = opts.iter().position(|o| o.eq_ignore_ascii_case(cur));
                Widget::Pills { opts, sel, act }
            }
            Ck::Effort => {
                let opts = self.effort_opts(ai);
                let cur = file.as_ref().and_then(Value::as_str).unwrap_or("default");
                let sel = opts.iter().position(|o| o == cur);
                Widget::Pills { opts, sel, act }
            }
            Ck::Number { placeholder, .. } => Widget::field(&file.as_ref().map(plain).unwrap_or_default(), placeholder, 20, act),
        };
        let (mut note, col) = origin_note(detail, key.path, file.is_some(), |v| fmt_val(key, Some(v)));
        // What the engine resolved the model and effort to.
        let applied = match key.path {
            ["model"] => detail.and_then(|d| d.pointer("/applied/model")).and_then(Value::as_str),
            ["effortLevel"] => detail.and_then(|d| d.pointer("/applied/effort")).and_then(Value::as_str),
            _ => None,
        };
        if let Some(a) = applied.filter(|a| !a.is_empty()) {
            note = format!("{note} · now using {a}");
        }
        let mut help = key.help.to_string();
        if key.path == ["permissions", "defaultMode"] && file.as_ref().and_then(Value::as_str) == Some("bypassPermissions") {
            help = "bypassPermissions skips every prompt. It can only be changed back here; Crud-Code never offers it.".into();
        }
        Row::control(key.label, help, vec![widget]).note(note, col)
    }

    /// permissions.allow / deny / ask: counts, read-only, and the file.
    fn rules_row(&self, ai: usize, detail: Option<&Value>) -> Row {
        let count = |v: Option<&Value>, k: &str| v.and_then(|p| p.get(k)).and_then(Value::as_array).map_or(0, |a| a.len());
        let mine = self.user_value(ai, &["permissions"]);
        let mut s = format!("allow {} · deny {} · ask {}", count(mine.as_ref(), "allow"), count(mine.as_ref(), "deny"), count(mine.as_ref(), "ask"));
        let mut extra = Vec::new();
        for src in detail.and_then(|d| d.get("sources")).and_then(Value::as_array).cloned().unwrap_or_default() {
            let name = src.get("source").and_then(Value::as_str).unwrap_or("");
            if name == "userSettings" {
                continue;
            }
            let p = src.get("settings").and_then(|s| s.get("permissions"));
            let n = count(p, "allow") + count(p, "deny") + count(p, "ask");
            if n > 0 {
                extra.push(format!("+{n} in {}", source_word(name)));
            }
        }
        if !extra.is_empty() {
            s.push_str(&format!(" ({})", extra.join(", ")));
        }
        Row {
            value: s,
            ..Row::control(
                "Rules",
                "permissions.allow / deny / ask: read-only here. Edit them in the file, or answer “always allow” in a tab.",
                vec![Widget::button("Open settings.json", Act::OpenSettings)],
            )
        }
    }

    fn rows_compare(&self) -> Vec<Row> {
        let mut v = Vec::new();
        let n = self.cfg.accounts.len();
        let head: Vec<(String, u32)> = self
            .cfg
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| (format!("{}{}", a.name, if self.live_settings(i).is_some() { " (live)" } else { "" }), if a.work { COL_WORK } else { COL_BRAND }))
            .collect();
        v.push(Row::gap());
        v.push(Row { style: Style::Info, cols: head, ..Row::default() });
        let mut group = "";
        for key in CC_KEYS {
            if key.group != group {
                v.push(Row::heading(key.group));
                group = key.group;
            }
            let vals: Vec<String> = (0..n)
                .map(|i| {
                    let val = match self.live_settings(i) {
                        Some(d) => d.get("effective").and_then(|e| get_path(e, key.path)).cloned(),
                        None => self.user_value(i, key.path),
                    };
                    fmt_val(key, val.as_ref())
                })
                .collect();
            let differ = vals.windows(2).any(|w| w[0] != w[1]);
            v.push(Row { style: Style::Info, label: key.label.into(), cols: vals.into_iter().map(|s| (s, if differ { COL_WARN } else { COL_OV_ITEM })).collect(), ..Row::default() });
        }
        v.push(Row::gap());
        v.push(Row::hint("What applies on each account (from an open tab where there is one, else its settings.json). Differences are highlighted. Pick one account above to change its values."));
        v
    }

    fn rows_work(&self) -> Vec<Row> {
        let h = &self.cfg.handoff;
        let mut v = Vec::new();
        if !crate::sandbox::available() {
            v.push(Row::info("bubblewrap (bwrap) isn't installed", "").note("Tabs whose account is sandboxed won't start until it is.", COL_ERR));
        }
        let modes: Vec<String> = ["sees everything", "hides the other accounts", "only its own folders"].map(String::from).to_vec();
        for (ai, a) in self.cfg.accounts.iter().enumerate() {
            let sb = self.cfg.sandbox_for(a);
            if ai > 0 {
                v.push(Row::gap());
            }
            v.push(Row::heading(format!("{} · {}", a.name, self.tilde(&self.acct_dir(a)))));
            let sel = SandboxMode::ALL.iter().position(|m| *m == sb.mode);
            let others: Vec<String> = self.cfg.accounts.iter().filter(|o| o.name != a.name).map(|o| o.name.clone()).collect();
            let sees = match sb.mode {
                SandboxMode::Off => "Its Claude sees everything you can.".to_string(),
                SandboxMode::HideOthers if others.is_empty() => "Nothing to hide: it's the only account.".to_string(),
                SandboxMode::HideOthers => format!("Its Claude sees everything but the {} account's folders{}.", others.join(" and "), if sb.hide.is_empty() { "" } else { " and the ones below" }),
                SandboxMode::OwnFolders => "Its Claude sees only the tab's folder, this account's folders, and toolchains read-only.".to_string(),
            };
            v.push(
                Row::control(
                    "Sandbox",
                    "sandbox.accounts.<name>.mode: how much of this computer this account's Claude can see. Only its own folders is a bwrap allowlist; hiding the other accounts covers their Claude folders and the folders mapped to them.",
                    vec![Widget::Pills { opts: modes.clone(), sel, act: Act::SbMode(ai) }],
                )
                .note(sees, COL_DIM),
            );
            let lists: &[(&'static str, &str, &str)] = match sb.mode {
                SandboxMode::Off => &[],
                SandboxMode::HideOthers => &[("hide", "Also hidden", "sandbox.accounts.<name>.hide: more folders (or files) its Claude doesn't see.")],
                SandboxMode::OwnFolders => &[
                    ("allow", "Extra folders, read-write", "sandbox.accounts.<name>.allow: folders its Claude may read and write, beyond its own."),
                    ("allow_ro", "Extra folders, read-only", "sandbox.accounts.<name>.allow_ro: folders (or files) its Claude may read but not change."),
                ],
            };
            if sb.mode == SandboxMode::OwnFolders {
                v.push(Row::control(
                    "Sign commits",
                    "sandbox.accounts.<name>.sign_commits: sign commits with your gpg key through the gpg-agent outside the sandbox. The key never goes in; if a passphrase is needed, the prompt shows on your desktop as usual.",
                    vec![Widget::Toggle { on: sb.sign_commits, act: Act::SbSign(ai) }],
                ));
                let grants: Vec<String> = Grant::ALL.iter().map(|g| g.label().to_string()).collect();
                for (key, title, help, now) in [
                    (
                        "links",
                        "Links",
                        "sandbox.accounts.<name>.links: links its programs open (az login, gcloud, npm login…) go to your browser through Crud-Code. Only web links; ask shows each one in its tab first.",
                        sb.links,
                    ),
                    (
                        "windows",
                        "Windows",
                        "sandbox.accounts.<name>.windows: its programs may open windows on your desktop (Wayland only). Ask asks the first time in each tab or terminal.",
                        sb.windows,
                    ),
                ] {
                    let sel = Grant::ALL.iter().position(|g| *g == now);
                    v.push(Row::control(title, help, vec![Widget::Pills { opts: grants.clone(), sel, act: Act::SbGrant(ai, key) }]));
                }
                let gh = self.acct_dir(a).join("home/.config/gh");
                let set = gh.join("hosts.yml").is_file();
                let (note, col) =
                    if set { (format!("Logged in · kept in {}", self.tilde(&gh)), COL_OK) } else { ("Not set up: its tabs can't pull or push private repositories".to_string(), COL_WARN) };
                let help = "Sandboxed tabs use their own GitHub login, never the one in your keyring. Log in with a fine-grained token that only reaches the repositories this account works on.";
                v.push(
                    Row::control(
                        "GitHub",
                        help,
                        vec![Widget::Button { label: if set { "Log in again" } else { "Log in" }.into(), act: Act::GithubLogin(ai), tone: if set { Tone::Normal } else { Tone::Primary } }],
                    )
                    .note(note, col),
                );
            }
            for &(list, title, help) in lists {
                let items = match list {
                    "allow" => &sb.allow,
                    "allow_ro" => &sb.allow_ro,
                    _ => &sb.hide,
                };
                v.push(Row::info(title, if items.is_empty() { "none" } else { "" }).value_col(COL_DIM));
                for (i, p) in items.iter().enumerate() {
                    let missing = !p.exists();
                    v.push(
                        Row::control(
                            "",
                            help,
                            vec![
                                Widget::field(&self.tilde(p), "folder", 0, Act::SbPath { acct: ai, list, i }),
                                Widget::Button { label: "Remove".into(), act: Act::SbPath { acct: ai, list, i }, tone: Tone::Danger },
                            ],
                        )
                        .indent(2)
                        .note(if missing { "missing" } else { "" }, COL_WARN)
                        .after(),
                    );
                }
                let draft = self.draft.sb.get(&(ai, list)).map(String::as_str).unwrap_or("");
                v.push(
                    Row::control("", help, vec![Widget::field(draft, "add a folder (~/… is fine)", 0, Act::NewSbPath { acct: ai, list }), Widget::button("Add", Act::AddSbPath { acct: ai, list })])
                        .indent(2),
                );
            }
        }
        v.push(Row::hint("Sandbox changes apply when a tab's engine restarts (Ctrl+Shift+R) and to new tabs."));
        v.push(Row::gap());
        v.push(Row::heading("Handoffs"));
        v.push(Row::control("Handoffs", "handoff.enabled: offer personal tabs the ask_work tool.", vec![Widget::Toggle { on: h.enabled, act: Act::Handoff("enabled") }]));
        v.push(Row::control(
            "Ask before a task goes to work",
            "handoff.approve_out: a permission prompt before anything is sent to the work account.",
            vec![Widget::Toggle { on: h.approve_out, act: Act::Handoff("approve_out") }],
        ));
        v.push(Row::control(
            "Ask before the answer comes back",
            "handoff.approve_back: you see work's answer before it enters the personal conversation.",
            vec![Widget::Toggle { on: h.approve_back, act: Act::Handoff("approve_back") }],
        ));
        v.push(Row::control(
            "What comes back",
            "handoff.returns: work's full answer, or only a summary line.",
            vec![Widget::Pills { opts: vec!["full answer".into(), "summary".into()], sel: Some(if h.return_full { 0 } else { 1 }), act: Act::HandoffReturns }],
        ));
        v.push(Row::hint("Personal tabs get an ask_work tool that hands a task to a work tab. Work tabs never get a tool to reach personal."));
        let (size, col) = match self.audit_size {
            Some(n) => (fmt_size(n), COL_DIM),
            None => ("nothing logged yet".into(), COL_HINT),
        };
        let mut log =
            Row::control("Audit log", "Every handoff, both ways, is appended here as one JSON line.", if self.audit_size.is_some() { vec![Widget::button("Open", Act::OpenAudit)] } else { vec![] })
                .note(size, col);
        log.value = self.tilde(&self.paths.audit);
        log.style = if log.widgets.is_empty() { Style::Info } else { Style::Control };
        v.push(log);
        v.push(Row::gap());
        v.push(Row::control("", "Everything above lives in Crud-Code's config.json.", vec![Widget::button("Open config.json", Act::OpenConfig)]));
        v
    }

    fn rows_tools(&self) -> Vec<Row> {
        let mut v = Vec::new();
        for (i, &name) in config::TOOLS.iter().enumerate() {
            let (label, about, example) = tool_about(name);
            let on = self.raw_get(&["tools", name]).and_then(Value::as_bool).unwrap_or(true);
            let mut row = Row::control(label, format!("tools.{name}: {about}"), vec![Widget::Toggle { on, act: Act::Tool(i) }]).note(name, COL_HINT);
            row.example = format!("“{example}”");
            v.push(row);
        }
        v.push(Row::hint("A tool switched off isn't offered to Claude, in open tabs too, and its calls are refused. ask_work goes with handoffs (Sandbox & handoffs)."));
        v
    }

    fn rows_appearance(&self) -> Vec<Row> {
        let mut v = vec![Row::heading("Theme")];
        let (name, ap, light) = self.theme_now();
        let custom = name == crate::theme::CUSTOM;
        let cur = if custom { Some(PRESETS.len()) } else { self.cfg.theme.as_deref().and_then(|t| PRESETS.iter().position(|(n, _)| n.eq_ignore_ascii_case(t))) };
        for (i, (name, ap)) in PRESETS.iter().enumerate() {
            let on = cur.unwrap_or(0) == i;
            let note = if i == 0 { "the default" } else { "" };
            v.push(
                Row::control(
                    "",
                    "theme: the window's colours (glass, title bar, accent).",
                    vec![Widget::Radio { label: name.to_string(), on, swatch: [ap.background, ap.bars, ap.accent], act: Act::Theme(i) }],
                )
                .note(note, COL_HINT),
            );
        }
        // One's own: it starts from the theme in use; once chosen, its three colours are picked.
        let my_theme = self.cfg.custom_theme.unwrap_or(ap);
        v.push(
            Row::control(
                "",
                "theme Custom: your own colours (custom_theme). It starts from the theme you had; then pick each.",
                vec![Widget::Radio { label: "Custom".into(), on: custom, swatch: [my_theme.background, my_theme.bars, my_theme.accent], act: Act::Theme(PRESETS.len()) }],
            )
            .note(if custom { "" } else { "your own colours" }, COL_HINT),
        );
        if custom {
            let help = [
                "custom_theme background: the window's glass, under the conversation. Enter (or a click) picks it.",
                "custom_theme bars: the title bar and the tabs. Enter (or a click) picks it.",
                "custom_theme accent: buttons, the selection, what's lit. Enter (or a click) picks it.",
            ];
            for (n, (label, c)) in [("Background", my_theme.background), ("Title bar", my_theme.bars), ("Accent", my_theme.accent)].into_iter().enumerate() {
                v.push(Row::control(label, help[n], vec![Widget::Colour { value: c, act: Act::Colour(config::Pick::Theme(n)) }]));
            }
        }
        v.push(Row::gap());
        // Text colours are kept apart for dark themes and light ones, so going to a light theme
        // doesn't leave a dark palette on it.
        v.push(Row::heading("Text"));
        let chosen = if light { self.cfg.text_colours_light.as_deref() } else { self.cfg.text_colours_dark.as_deref() };
        let choices = Self::text_choices(light);
        let cur = chosen.and_then(|c| choices.iter().position(|t| t.name.eq_ignore_ascii_case(c))).map_or(0, |i| i + 1);
        let kind = if light { "light" } else { "dark" };
        let own = crate::theme::ColourMap::new(crate::theme::Content::of(name, &ap));
        let help = format!("text_colours_{kind}: the colours of the conversation's text and code, a file opened to read, and the git page, for {kind} themes.");
        v.push(Row::control(
            "",
            &help,
            vec![Widget::Radio {
                label: if name == crate::theme::CUSTOM { "The theme's own".into() } else { format!("{name}'s own") },
                on: cur == 0,
                swatch: [crate::markup::HL_KW, crate::markup::HL_STR, crate::markup::HL_FN].map(|c| own.fg(c)),
                act: Act::TextColours(0),
            }],
        ));
        for (i, t) in choices.iter().enumerate() {
            v.push(Row::control("", &help, vec![Widget::Radio { label: t.name.to_string(), on: cur == i + 1, swatch: t.swatch(), act: Act::TextColours(i + 1) }]));
        }
        // The terminal's sixteen as they are, and one's own.
        let n = choices.len();
        let is = |s: &str| chosen.is_some_and(|c| c.eq_ignore_ascii_case(s));
        let (terminal, mine) = (is(crate::theme::TERMINAL), is(crate::theme::CUSTOM));
        let cur = if terminal {
            n + 1
        } else if mine {
            n + 2
        } else {
            cur
        };
        v.push(
            Row::control(
                "",
                format!("text_colours_{kind} Terminal: the terminals' sixteen colours (your desktop terminal's), as a program in one would use them, drawn as they are: no theme, no contrast."),
                vec![Widget::Radio { label: "Terminal's".into(), on: cur == n + 1, swatch: crate::theme::TextColours::terminal(light).swatch(), act: Act::TextColours(n + 1) }],
            )
            .note("as your terminal has them", COL_HINT),
        );
        let custom_text = crate::theme::TextColours::custom(self.text_now(light), if light { &self.cfg.text_custom_light } else { &self.cfg.text_custom_dark });
        v.push(
            Row::control(
                "",
                format!("text_colours_{kind} Custom: your own (text_colours_custom_{kind}). They start from the ones you had; then pick each."),
                vec![Widget::Radio { label: "Custom".into(), on: cur == n + 2, swatch: (if mine { custom_text } else { self.text_now(light) }).swatch(), act: Act::TextColours(n + 2) }],
            )
            .note(if mine { "" } else { "your own colours" }, COL_HINT),
        );
        let contrast = crate::theme::Contrast::named(self.cfg.contrast.as_deref());
        let sel = crate::theme::Contrast::ALL.iter().position(|(c, _, _)| *c == contrast);
        v.push(
            Row::control(
                "Contrast",
                "contrast: how far text is held from the background. High: at least 4.5 : 1; Highest: at least 7 : 1. Colours that have it already stay as they are; lines and fills too.",
                vec![Widget::Pills { opts: crate::theme::Contrast::ALL.iter().map(|(_, _, l)| l.to_string()).collect(), sel, act: Act::Contrast }],
            )
            .note(
                if terminal {
                    "The terminal's colours stay as they are"
                } else if contrast == crate::theme::Contrast::Normal {
                    "The colours as they are"
                } else {
                    ""
                },
                COL_HINT,
            ),
        );
        v.push(Row::hint(format!("These are for {kind} themes like this one; {} themes keep their own choice.", if light { "dark" } else { "light" })));
        let standard = self.cfg.terminal_standard();
        v.push(
            Row::control(
                "Terminal colours",
                "terminal_colours: the terminals' colours. Standard: the desktop terminal's sixteen (GNOME Console's), as programs ask for them, left alone. Crud-Code's: its own sixteen, through the theme, the text colours and the contrast, as the conversation is.",
                vec![Widget::Pills { opts: vec!["Standard".into(), "Crud-Code's".into()], sel: Some(usize::from(!standard)), act: Act::TerminalColours }],
            )
            .note(if standard { "As your terminal has them" } else { "" }, COL_HINT),
        );
        if mine {
            // One's own text colours, each picked.
            let roles = custom_text.roles();
            v.push(Row::gap());
            v.push(Row::heading(format!("Your text colours ({kind} themes)")));
            for (i, label) in crate::theme::ROLE_NAMES.iter().enumerate() {
                let key = crate::theme::ROLES[i];
                v.push(Row::control(
                    *label,
                    format!("text_colours_custom_{kind} {key}: Enter (or a click) picks it."),
                    vec![Widget::Colour { value: roles[i], act: Act::Colour(config::Pick::Text { light, role: i }) }],
                ));
            }
        }
        v.push(Row::gap());
        v.push(Row::heading("Window"));
        let own = self.theme_opacity();
        let op = self.cfg.opacity;
        v.push(
            Row::control(
                "Opacity",
                "opacity: how solid the window is. Lower lets the desktop show through. ← → step; Del goes back to the theme's own.",
                vec![Widget::Slider { value: i32::from(op.unwrap_or(own)), min: i32::from(crate::theme::MIN_OPACITY), max: 100, unit: "%", act: Act::Opacity }],
            )
            .note(if op.is_none() { format!("The theme's own ({own}%)") } else { format!("The theme's own is {own}%") }, COL_HINT),
        );
        let fs = self.cfg.font_size;
        v.push(
            Row::control(
                "Font size",
                "font_size: the text size in points. ←→ step by half a point; Enter types one; Del goes back to 12.",
                vec![Widget::Stepper { value: fmt_pt(fs.unwrap_or(12.0)), act: Act::FontSize }],
            )
            .note(if fs.is_none() { "Default" } else { "" }, COL_HINT),
        );
        let z = self.cfg.zoom;
        v.push(
            Row::control(
                "Zoom",
                "zoom: everything below the title bar, bigger or smaller. ← → step by 5%; Del goes back to 100%.",
                vec![Widget::Slider { value: i32::from(z.unwrap_or(100)), min: i32::from(config::ZOOM.0), max: i32::from(config::ZOOM.1), unit: "%", act: Act::Zoom }],
            )
            .note(if z.is_none() { "Default" } else { "" }, COL_HINT),
        );
        let (ww, wh) = self.window_now;
        let size = self.cfg.window_size.map(|(w, h)| format!("{w} × {h}")).unwrap_or_default();
        let (dw, dh) = config::DEFAULT_WINDOW;
        v.push(
            Row::control(
                "Size when it opens",
                "window_size: the window's width × height when Crud-Code starts. Type one (1400 × 900), or take this window's. Del goes back to the default.",
                vec![Widget::field(&size, &format!("{dw} × {dh}"), 14, Act::WindowSize), Widget::button(&format!("Use this window's ({ww} × {wh})"), Act::WindowSizeNow)],
            )
            .note(if size.is_empty() { "Default" } else { "" }, COL_HINT),
        );
        let g = self.raw_get(&["graphics"]).and_then(Value::as_str).and_then(config::Graphics::parse).unwrap_or_default();
        v.push(
            Row::control(
                "Graphics",
                "graphics: what draws the window. Automatic is OpenGL; Vulkan, where it can't start, is OpenGL too. Takes effect the next time Crud-Code opens.",
                vec![Widget::Pills { opts: config::Graphics::ALL.iter().map(|g| g.label().to_string()).collect(), sel: config::Graphics::ALL.iter().position(|&x| x == g), act: Act::Graphics }],
            )
            .note(crate::render::now().map(|n| format!("Now: {n}")).unwrap_or_default(), COL_HINT),
        );
        v.push(Row::hint("Changes apply right away (the size and graphics, the next time it opens). The --theme, --font-size and --size flags, when given, win over these."));
        v
    }

    fn rows_behaviour(&self) -> Vec<Row> {
        let mut v = vec![Row::heading("Closing the window")];
        let on = self.raw_get(&["keep_running"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Keep tabs running when the window closes",
            "keep_running: closing the window leaves Crud-Code and its working tabs running; starting Crud-Code again brings the window back as it was. Quit (Ctrl+Q) stops them.",
            vec![Widget::Toggle { on, act: Act::Usage("keep_running") }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Tabs"));
        let on = self.raw_get(&["session_names"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Name tabs after their session",
            "session_names: a session named with /rename shows that name on its tab and in the sidebar. One without a name, or with this off, shows its folder's.",
            vec![Widget::Toggle { on, act: Act::Usage("session_names") }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Agents"));
        let on = self.raw_get(&["agent_views"]).and_then(Value::as_bool).unwrap_or(false);
        v.push(Row::control(
            "Agents in chats of their own",
            "agent_views: what an agent does and says is in its own chat, not the main one. Switch with the rows under the prompt, or /tasks. What they say comes from an engine's next start (Ctrl+Shift+R); on another computer, if this is on there too.",
            vec![Widget::Toggle { on, act: Act::Usage("agent_views") }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Commands"));
        let on = |k: &str| self.raw_get(&[k]).and_then(Value::as_bool).unwrap_or(false);
        v.push(Row::control(
            "Arrows to fold them",
            "command_arrows: a command Claude runs starts with an arrow instead of a dot. Click it to fold the command and what it said to two rows, or to open them.",
            vec![Widget::Toggle { on: on("command_arrows"), act: Act::Usage("command_arrows") }],
        ));
        v.push(Row::control(
            "Folded at first",
            "fold_commands: commands come folded to two rows. A click on one opens it, one on its dot or arrow folds it again, and Ctrl+O shows or folds all.",
            vec![Widget::Toggle { on: on("fold_commands"), act: Act::Usage("fold_commands") }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("New tab page"));
        let on = self.raw_get(&["sessions_tab"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Sessions tab",
            "sessions_tab: beside Folders, every past conversation on each account, last used first, found by its name or folder. Enter opens it in its folder, on its account.",
            vec![Widget::Toggle { on, act: Act::Usage("sessions_tab") }],
        ));
        if on {
            let first = usize::from(self.raw_get(&["page_opens_on"]).and_then(Value::as_str) == Some("folders"));
            v.push(Row::control(
                "Opens on",
                "page_opens_on: the tab the page shows first, from + or Ctrl+T.",
                vec![Widget::Pills { opts: vec!["Sessions".into(), "Folders".into()], sel: Some(first), act: Act::PageOpensOn }],
            ));
        }
        v.push(Row::gap());
        v.push(Row::heading("Mouse"));
        let rev = self.raw_get(&["reverse_scroll"]).and_then(Value::as_bool).unwrap_or(false);
        v.push(Row::control(
            "Reverse scroll direction",
            "reverse_scroll: the wheel follows the system's setting (natural scrolling included); this flips it.",
            vec![Widget::Toggle { on: rev, act: Act::ReverseScroll }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Notifications"));
        let on = self.raw_get(&["notifications"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Tell me when a tab needs me",
            "notifications: a desktop notification when Claude asks something, wants permission, has a plan ready, or finishes a long turn, while you're in another tab or app. Click it to go there.",
            vec![Widget::Toggle { on, act: Act::Notifications }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Sleep"));
        let on = self.raw_get(&["keep_awake"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Keep the computer awake while Claude works",
            "keep_awake: no sleep while a tab is working (waiting for you doesn't count). The screen still locks.",
            vec![Widget::Toggle { on, act: Act::KeepAwake }],
        ));
        v
    }

    fn rows_usage(&self) -> Vec<Row> {
        let mut v = Vec::new();
        // Each account's: as its Claude Code last saw it, and whether its tabs use extra usage.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            let seen = self.seen.get(i).cloned().flatten();
            v.push(Row::heading(match &seen {
                Some(s) if s.at > 0 => format!("{} · as of {}", a.name, crate::session::local_clock(s.at / 1000)),
                _ => a.name.clone(),
            }));
            match &seen {
                None => v.push(Row::hint("None kept yet: its Claude Code hasn't checked its usage.")),
                Some(s) => {
                    for (label, w) in [("5-hour", s.five_hour), ("Week", s.week)] {
                        let Some(w) = w else { continue };
                        let pct = w.used * 100.0;
                        let reset = if w.resets_at > now { format!(" · resets {}", crate::session::local_clock(w.resets_at)) } else { String::new() };
                        let row = Row::info(label, format!("{pct:.0}%{reset}"));
                        v.push(match pct {
                            p if p >= 90.0 => row.value_col(COL_ERR),
                            p if p >= 75.0 => row.value_col(COL_WARN),
                            _ => row,
                        });
                    }
                    if let Some(e) = &s.extra {
                        let text = if e.on {
                            match (&e.used, &e.cap) {
                                (Some(u), Some(c)) => format!("on · {u} used of {c} a month"),
                                (None, Some(c)) => format!("on · up to {c} a month"),
                                (Some(u), None) => format!("on · {u} used"),
                                (None, None) => "on".into(),
                            }
                        } else if e.why_off.is_empty() {
                            "off".into()
                        } else {
                            format!("off ({})", e.why_off.join("; "))
                        };
                        let row = Row::info("Extra usage", text);
                        v.push(if e.on { row.value_col(COL_WARN) } else { row });
                    }
                }
            }
            v.push(Row::control(
                "Go on past the limit on extra usage",
                "extra_usage: off, a tab stops when Claude Code says it's gone onto extra usage, and what you send waits for the limit's reset. On: it goes on, as claude in a terminal does, wherever the account has extra usage on (that's set on claude.ai).",
                vec![Widget::Toggle { on: self.cfg.extra_usage_ok(&a.name), act: Act::ExtraUsage(i) }],
            ));
            v.push(Row::gap());
        }
        v.push(Row::heading("Plan limits"));
        let on = self.raw_get(&["auto_continue"]).and_then(Value::as_bool).unwrap_or(false);
        v.push(Row::control(
            "Carry on by itself when the plan's limit resets",
            "auto_continue: when a turn stops at the plan's limit, the tab sends “continue” a minute after the limit resets. That uses plan usage, as any message does. Esc in the tab, or sending something yourself, calls it off.",
            vec![Widget::Toggle { on, act: Act::AutoContinue }],
        ));
        v.push(Row::gap());
        v.push(Row::heading("Extra Claude calls"));
        let on = self.raw_get(&["prompt_suggestions"]).and_then(Value::as_bool).unwrap_or(false);
        v.push(Row::control(
            "Suggest what to send next",
            "prompt_suggestions: after each reply, Claude guesses what you might send next. It shows faintly in the empty input box, and Tab takes it. Each guess uses a little plan usage. Tabs started from now on.",
            vec![Widget::Toggle { on, act: Act::PromptSuggestions }],
        ));
        for (key, label, help) in [
            (
                "background_compacting",
                "Compact long conversations in the background",
                "background_compacting: Claude Code compacts a long conversation while it's idle, or prepares the summary ahead, each a Claude call. Off: it compacts when it has to. Tabs started from now on.",
            ),
            ("background_memory", "Consolidate memory in the background", "background_memory: Claude Code goes over its memory in the background, with Claude calls. Tabs started from now on."),
        ] {
            let on = self.raw_get(&[key]).and_then(Value::as_bool).unwrap_or(false);
            v.push(Row::control(label, help, vec![Widget::Toggle { on, act: Act::Usage(key) }]));
        }
        v.push(Row::gap());
        v.push(Row::heading("Every request"));
        let on = self.raw_get(&["short_skills"]).and_then(Value::as_bool).unwrap_or(true);
        v.push(Row::control(
            "Skills listed in short",
            "short_skills: each skill's description in Claude's list of skills is cut to 100 characters, a smaller start to every request. Every skill stays. Tabs started from now on.",
            vec![Widget::Toggle { on, act: Act::Usage("short_skills") }],
        ));
        v
    }

    fn rows_files(&self) -> Vec<Row> {
        let mut v = Vec::new();
        let mut last: Option<Option<usize>> = None;
        for (i, f) in self.files.iter().enumerate() {
            if last != Some(f.account) {
                if last.is_some() {
                    v.push(Row::gap());
                }
                match f.account.and_then(|a| self.cfg.accounts.get(a)) {
                    Some(a) => v.push(Row::heading(format!("{} · {}", a.name, self.tilde(&self.acct_dir(a))))),
                    None => v.push(Row::heading("Crud-Code")),
                }
                last = Some(f.account);
            }
            let mut b = Vec::new();
            let exists = f.size.is_some();
            if exists {
                let label = if f.kind == FileKind::Main { "View" } else { "Edit" };
                b.push(Widget::Button { label: label.into(), act: Act::EditFile(i), tone: if f.kind == FileKind::Main { Tone::Normal } else { Tone::Primary } });
            } else if f.kind != FileKind::Main && (f.kind == FileKind::Config || f.path.parent().is_some_and(Path::is_dir)) {
                b.push(Widget::button("Create", Act::EditFile(i)));
            }
            if f.bak && f.kind != FileKind::Main {
                b.push(Widget::button("Restore .bak", Act::RestoreBak(i)));
            }
            let mut note = vec![match f.size {
                Some(n) => fmt_size(n),
                None if f.kind == FileKind::Config => "not created yet: the first change here creates it".into(),
                None => "not there".into(),
            }];
            let mut col = COL_DIM;
            if f.kind == FileKind::Main {
                note.push("Claude Code's own state: view only".into());
            } else if f.bak {
                note.push(".bak".into());
            }
            if let Some(e) = &f.json_err {
                note.push(e.clone());
                col = COL_ERR;
            } else if exists && matches!(f.kind, FileKind::Config | FileKind::Settings | FileKind::Local) {
                note.push("valid JSON".into());
            }
            let help = match f.kind {
                FileKind::Config => "Crud-Code's accounts, folders, handoffs and appearance.",
                FileKind::Settings => "This account's Claude Code settings (the Claude Code page edits it).",
                FileKind::Memory => "This account's memory: instructions every session on it reads.",
                FileKind::Local => "Local overrides of this account's settings.",
                FileKind::Main => "Claude Code's own state (MCP servers, projects). Claude Code rewrites it while it runs, so Crud-Code only shows it.",
            };
            note.insert(0, self.tilde(&f.path));
            v.push(Row::control(f.label.clone(), help, b).note(note.join(" · "), col).tint(if f.kind == FileKind::Main { COL_DIM } else { COL_OV_ITEM }));
        }
        v.push(Row::gap());
        v.push(Row::hint("Every write keeps the previous version as <file>.bak. Restoring swaps the file and its .bak, so a restore can be undone the same way."));
        v
    }

    // -------------------------------------------------------------------- focus ---

    fn stops(rows: &[Row]) -> Vec<(usize, usize)> {
        rows.iter().enumerate().flat_map(|(r, row)| (0..row.widgets.len()).map(move |w| (r, w))).collect()
    }

    fn clamp_focus(&mut self, rows: &[Row]) {
        let (r, w) = self.focus[self.sec];
        if !rows.iter().any(|x| !x.widgets.is_empty()) {
            self.focus[self.sec] = (0, 0);
            return;
        }
        let r = r.min(rows.len() - 1);
        let r = if !rows[r].widgets.is_empty() { r } else { (r..rows.len()).find(|&i| !rows[i].widgets.is_empty()).or_else(|| (0..r).rev().find(|&i| !rows[i].widgets.is_empty())).unwrap_or(0) };
        self.focus[self.sec] = (r, w.min(rows[r].widgets.len().saturating_sub(1)));
    }

    fn focused<'a>(&self, rows: &'a [Row]) -> Option<&'a Widget> {
        let (r, w) = self.focus[self.sec];
        rows.get(r).and_then(|row| row.widgets.get(w))
    }

    fn move_row(&mut self, rows: &[Row], d: i32) {
        let (r, w) = self.focus[self.sec];
        let mut i = r as i32 + d;
        while i >= 0 && (i as usize) < rows.len() {
            if !rows[i as usize].widgets.is_empty() {
                self.focus[self.sec] = (i as usize, w.min(rows[i as usize].widgets.len() - 1));
                break;
            }
            i += d;
        }
        self.follow = true;
    }

    fn tab(&mut self, rows: &[Row], d: i32) {
        let stops = Settings::stops(rows);
        let cur = stops.iter().position(|s| *s == self.focus[self.sec]);
        match cur.map(|c| c as i32 + d) {
            Some(n) if n >= 0 && (n as usize) < stops.len() => self.focus[self.sec] = stops[n as usize],
            _ => self.nav = true,
        }
        self.follow = true;
    }

    fn go_sec(&mut self, i: usize) {
        if i < SECS.len() && i != self.sec {
            self.commit_quietly();
            self.confirm = None;
            self.sec = i;
            self.reload();
        }
        self.follow = true;
    }

    // -------------------------------------------------------------------- input ---

    pub fn key(&mut self, k: Key, m: Mods) -> SetFx {
        if let Some(f) = self.fe.as_mut() {
            let out = f.key(k, m);
            return self.fe_out(out);
        }
        if self.picker.is_some() {
            return self.picker_key(k, m);
        }
        if self.menu.is_some() {
            let rows = self.rows();
            let Some(menu) = self.menu.as_mut() else { return SetFx::default() };
            let n = match rows.get(menu.row).and_then(|r| r.widgets.get(menu.w)) {
                Some(Widget::Pills { opts, .. }) => opts.len(),
                _ => 0,
            };
            match k {
                Key::Up => menu.hi = menu.hi.saturating_sub(1),
                Key::Down => menu.hi = (menu.hi + 1).min(n.saturating_sub(1)),
                Key::Home => menu.hi = 0,
                Key::End => menu.hi = n.saturating_sub(1),
                Key::Enter => {
                    let (row, w, hi) = (menu.row, menu.w, menu.hi);
                    self.menu = None;
                    if let Some(wd) = rows.get(row).and_then(|r| r.widgets.get(w)).cloned() {
                        return self.use_widget(wd, Part::Opt(hi));
                    }
                }
                _ => self.menu = None,
            }
            return SetFx::default();
        }
        if self.editing.is_some() {
            return self.edit_key(k, m);
        }
        let n = SECS.len();
        match k {
            Key::Tab if m.ctrl => {
                self.go_sec(if m.shift { (self.sec + n - 1) % n } else { (self.sec + 1) % n });
                return SetFx::default();
            }
            Key::PgDown if m.ctrl => {
                self.go_sec((self.sec + 1) % n);
                return SetFx::default();
            }
            Key::PgUp if m.ctrl => {
                self.go_sec((self.sec + n - 1) % n);
                return SetFx::default();
            }
            Key::Char(c @ '1'..='9') if m.alt => {
                self.go_sec(c as usize - '1' as usize);
                return SetFx::default();
            }
            Key::Esc => {
                if self.confirm.take().is_some() {
                    return SetFx::default();
                }
                // (A macro being edited: back to the list.)
                if SECS[self.sec] == Sec::Macros && self.macro_open.is_some() {
                    self.open_macro(None);
                    return SetFx::default();
                }
                return SetFx { close: true, ..SetFx::default() };
            }
            _ => {}
        }
        let rows = self.rows();
        self.clamp_focus(&rows);
        if self.nav {
            match k {
                Key::Up => self.go_sec(self.sec.saturating_sub(1)),
                Key::Down => self.go_sec((self.sec + 1).min(n - 1)),
                Key::Home | Key::PgUp => self.go_sec(0),
                Key::End | Key::PgDown => self.go_sec(n - 1),
                Key::Enter | Key::Right | Key::Tab if !Settings::stops(&rows).is_empty() => {
                    self.nav = false;
                    self.follow = true;
                }
                _ => {}
            }
            return SetFx::default();
        }
        let page = self.page_rows.max(2) / 2;
        match k {
            Key::Up => self.move_row(&rows, -1),
            Key::Down => self.move_row(&rows, 1),
            Key::PgUp => (0..page).for_each(|_| self.move_row(&rows, -1)),
            Key::PgDown => (0..page).for_each(|_| self.move_row(&rows, 1)),
            Key::Home => {
                self.focus[self.sec] = (0, 0);
                self.clamp_focus(&rows);
                self.follow = true;
            }
            Key::End => {
                self.focus[self.sec] = (rows.len().saturating_sub(1), 0);
                if let Some(&(r, _)) = Settings::stops(&rows).last() {
                    self.focus[self.sec] = (r, 0);
                }
                self.follow = true;
            }
            Key::Tab => self.tab(&rows, if m.shift { -1 } else { 1 }),
            Key::Left | Key::Right => return self.arrow(&rows, if k == Key::Left { -1 } else { 1 }),
            Key::Enter => return self.activate(&rows),
            Key::Del => return self.delete(&rows),
            Key::Backspace => {
                if let Some(Widget::Field { value, act, .. }) = self.focused(&rows) {
                    let mut v = value.clone();
                    v.pop();
                    self.begin_edit(act.clone(), &v);
                }
            }
            _ => {}
        }
        SetFx::default()
    }

    fn arrow(&mut self, rows: &[Row], d: i32) -> SetFx {
        let (r, wi) = self.focus[self.sec];
        let Some(w) = self.focused(rows).cloned() else { return SetFx::default() };
        let neighbour = |me: &mut Settings| {
            let n = wi as i32 + d;
            if n >= 0 && (n as usize) < rows[r].widgets.len() {
                me.focus[me.sec] = (r, n as usize);
            } else if d < 0 {
                me.nav = true;
            }
        };
        match w {
            Widget::Pills { opts, sel, act } => {
                let n = sel.map_or(0, |s| s as i32 + d);
                if n >= 0 && (n as usize) < opts.len() && sel.is_some() {
                    if opts[n as usize] == OTHER {
                        // ← and → walk the choices; "other…" asks for typing, so it waits for Enter.
                        neighbour(self);
                        return SetFx::default();
                    }
                    return self.run(act, How::Pick(n as usize));
                }
                if sel.is_none() && !opts.is_empty() {
                    return self.run(act, How::Pick(0));
                }
                neighbour(self);
            }
            Widget::Toggle { on, act } => {
                if on != (d > 0) {
                    return self.run(act, How::Toggle(d > 0));
                }
                neighbour(self);
            }
            Widget::Stepper { act, .. } | Widget::Slider { act, .. } => return self.run(act, How::Step(d)),
            _ => neighbour(self),
        }
        SetFx::default()
    }

    /// Enter or Space on the focused widget.
    fn activate(&mut self, rows: &[Row]) -> SetFx {
        let Some(w) = self.focused(rows).cloned() else { return SetFx::default() };
        // A dropdown opens its list (last frame drew it as one).
        let (row, wi) = self.focus[self.sec];
        if let Widget::Pills { sel, .. } = &w
            && self.dropdowns.contains(&(row, wi))
        {
            self.menu = Some(Menu { row, w: wi, hi: sel.unwrap_or(0) });
            return SetFx::default();
        }
        self.use_widget(w, Part::Whole)
    }

    fn use_widget(&mut self, w: Widget, part: Part) -> SetFx {
        match w {
            Widget::Toggle { on, act } => self.run(act, How::Toggle(!on)),
            Widget::Pills { opts, sel, act } => {
                let n = opts.len().max(1);
                let i = match part {
                    Part::Opt(i) => i,
                    Part::Prev => sel.map_or(0, |s| (s + n - 1) % n),
                    _ => sel.map_or(0, |s| (s + 1) % n),
                };
                self.run(act, How::Pick(i))
            }
            Widget::Field { value, act, .. } => {
                self.begin_edit(act, &value);
                SetFx::default()
            }
            Widget::Stepper { value, act } => match part {
                Part::Prev => self.run(act, How::Step(-1)),
                Part::Next => self.run(act, How::Step(1)),
                _ => {
                    self.begin_edit(act, &value);
                    SetFx::default()
                }
            },
            Widget::Button { act, .. } | Widget::Radio { act, .. } | Widget::Colour { act, .. } => self.press(act),
            Widget::Slider { act, .. } => match part {
                Part::Opt(v) => self.run(act, How::Pick(v)),
                _ => SetFx::default(),
            },
        }
    }

    /// Del: a Claude Code key back to its default, a folder or sandbox path removed.
    fn delete(&mut self, rows: &[Row]) -> SetFx {
        let (r, _) = self.focus[self.sec];
        let acts: Vec<Act> = rows.get(r).map(|row| row.widgets.iter().map(|w| w.act().clone()).collect()).unwrap_or_default();
        for a in acts {
            match a {
                Act::Cc(_) | Act::Opacity | Act::Zoom | Act::WindowSize => return self.run(a, How::Reset),
                Act::FontSize => return self.run(a, How::Text(String::new())),
                Act::FolderRemove(_) | Act::StepRemove(..) => return self.run(a, How::Press),
                Act::MacroRemove(_) => return self.press(a),
                Act::SbPath { .. } => return self.run(a, How::Press),
                _ => {}
            }
        }
        SetFx::default()
    }

    pub fn text(&mut self, t: &str) -> SetFx {
        if let Some(f) = self.fe.as_mut() {
            f.text_input(t);
            return SetFx::default();
        }
        if let Some(p) = self.picker.as_mut() {
            p.type_hex(t);
            return SetFx::default();
        }
        if let Some(e) = self.editing.as_mut() {
            e.ed.insert(&one_line(t));
            return SetFx::default();
        }
        let rows = self.rows();
        self.clamp_focus(&rows);
        if self.nav {
            if t == " " {
                if !Settings::stops(&rows).is_empty() {
                    self.nav = false;
                }
            } else if let Some(c) = t.chars().next().map(|c| c.to_ascii_lowercase())
                && let Some(i) = SECS.iter().position(|s| s.name().to_ascii_lowercase().starts_with(c))
            {
                self.go_sec(i);
            }
            return SetFx::default();
        }
        if t == " " {
            return self.activate(&rows);
        }
        if let Some(Widget::Field { value, act, .. } | Widget::Stepper { value, act }) = self.focused(&rows).cloned() {
            self.begin_edit(act, &value);
            if let Some(e) = self.editing.as_mut() {
                e.ed.insert(&one_line(t));
            }
        }
        SetFx::default()
    }

    pub fn paste(&mut self, t: &str) {
        if let Some(f) = self.fe.as_mut() {
            f.paste(t);
            return;
        }
        if let Some(p) = self.picker.as_mut() {
            p.typing = None;
            p.type_hex(t.trim());
            return;
        }
        if self.editing.is_none() {
            let rows = self.rows();
            if !self.nav
                && let Some(Widget::Field { value, act, .. }) = self.focused(&rows).cloned()
            {
                self.begin_edit(act, &value);
            }
        }
        if let Some(e) = self.editing.as_mut() {
            e.ed.paste(&one_line(t));
        }
    }

    fn begin_edit(&mut self, act: Act, value: &str) {
        let mut ed = Editor::new();
        ed.set(value);
        self.editing = Some(Editing { act, ed });
        self.confirm = None;
    }

    fn edit_key(&mut self, k: Key, m: Mods) -> SetFx {
        match k {
            Key::Enter => self.commit_edit(),
            Key::Esc => {
                self.editing = None;
                SetFx::default()
            }
            Key::Tab | Key::Up | Key::Down => {
                let fx = self.commit_edit();
                let rows = self.rows();
                self.clamp_focus(&rows);
                match k {
                    Key::Tab => self.tab(&rows, if m.shift { -1 } else { 1 }),
                    Key::Up => self.move_row(&rows, -1),
                    _ => self.move_row(&rows, 1),
                }
                fx
            }
            _ => {
                if let Some(e) = self.editing.as_mut() {
                    e.ed.key(k, m);
                }
                SetFx::default()
            }
        }
    }

    fn commit_edit(&mut self) -> SetFx {
        let Some(e) = self.editing.take() else { return SetFx::default() };
        let text = one_line(e.ed.text()).trim().to_string();
        self.run(e.act, How::Text(text))
    }

    /// Keep what was typed when leaving a section by mouse or shortcut (drafts only: nothing is
    /// written to a file behind the user's back).
    fn commit_quietly(&mut self) {
        if let Some(e) = &self.editing
            && matches!(e.act, Act::NewName | Act::NewDir | Act::NewFolder | Act::TryFolder | Act::NewSbPath { .. } | Act::HostAddr)
        {
            let _ = self.commit_edit();
        }
        self.editing = None;
    }

    /// The mouse at (x, y), window pixels.
    pub fn mouse(&mut self, ev: Mouse, x: f32, y: f32) -> SetFx {
        if self.fe.is_some() {
            // The section list beside it still works (once the file's saved or let go).
            let hit = self.hit(x, y).filter(|h| matches!(h, Target::Nav(_)));
            if matches!(ev, Mouse::Hover | Mouse::Drag) {
                self.hover = hit.clone();
            }
            if let (Mouse::Press { .. }, Some(Target::Nav(i))) = (&ev, hit) {
                if self.unsaved() {
                    self.ask_close();
                } else {
                    self.fe = None;
                    self.go_sec(i);
                    self.reload();
                    self.nav = true;
                }
                return SetFx::default();
            }
            let Some(f) = self.fe.as_mut() else { return SetFx::default() };
            let out = f.mouse(ev, x, y);
            return self.fe_out(out);
        }
        if self.picker.is_some() {
            return self.picker_mouse(ev, x, y);
        }
        match ev {
            Mouse::Drag if self.slide.is_some() => {
                let Some((row, w, _)) = self.slide else { return SetFx::default() };
                self.slide_to(row, w, x)
            }
            Mouse::Hover | Mouse::Drag => {
                let h = self.hit(x, y);
                if let (Some(m), Some(Target::MenuItem(i))) = (self.menu.as_mut(), &h) {
                    m.hi = *i;
                }
                self.hover = h;
                SetFx::default()
            }
            Mouse::Wheel(n) => {
                if self.menu.is_none() && self.view.contains(x, y) {
                    self.scroll[self.sec] -= n as f32 * self.view.h.min(52.0 * 3.0) / 3.0;
                    self.follow = false;
                }
                SetFx::default()
            }
            // A slider let go: its value is saved (and the window stops previewing it).
            Mouse::Release => match self.slide.take() {
                Some((row, w, v)) => {
                    let rows = self.rows();
                    let mut fx = match rows.get(row).and_then(|r| r.widgets.get(w)).cloned() {
                        Some(wd) => self.use_widget(wd, Part::Opt(v.max(0) as usize)),
                        None => SetFx::default(),
                    };
                    fx.config_changed = true;
                    fx
                }
                None => SetFx::default(),
            },
            Mouse::Press { .. } => {
                let hit = self.hit(x, y);
                // The dropdown's list is open: a pick, or a click anywhere else closes it.
                if let Some(m) = self.menu.take() {
                    if let Some(Target::MenuItem(i)) = hit {
                        let rows = self.rows();
                        if let Some(wd) = rows.get(m.row).and_then(|r| r.widgets.get(m.w)).cloned() {
                            return self.use_widget(wd, Part::Opt(i));
                        }
                    }
                    return SetFx::default();
                }
                let mut fx = SetFx::default();
                // A click in the field being edited moves its cursor; anywhere else keeps the edit.
                if let Some(e) = &self.editing {
                    let same = match &hit {
                        Some(Target::W { row, w, .. }) => self.rows().get(*row).and_then(|r| r.widgets.get(*w)).is_some_and(|w| *w.act() == e.act),
                        _ => false,
                    };
                    if same {
                        self.click_cursor(x);
                        return fx;
                    }
                    fx = self.commit_edit();
                }
                match hit {
                    Some(Target::Nav(i)) => {
                        self.go_sec(i);
                        self.nav = true;
                    }
                    Some(Target::Close) => fx.close = true,
                    Some(Target::Back) => self.open_macro(None),
                    Some(Target::W { row, w, part }) => {
                        let rows = self.rows();
                        if let Some(wd) = rows.get(row).and_then(|r| r.widgets.get(w)).cloned() {
                            self.nav = false;
                            self.focus[self.sec] = (row, w);
                            if matches!(wd, Widget::Slider { .. }) {
                                return fx.and(self.slide_to(row, w, x));
                            }
                            if part == Part::Menu {
                                let hi = if let Widget::Pills { sel, .. } = &wd { sel.unwrap_or(0) } else { 0 };
                                self.menu = Some(Menu { row, w, hi });
                            } else {
                                fx = fx.and(self.use_widget(wd, part));
                            }
                        }
                    }
                    _ => {}
                }
                fx
            }
        }
    }

    // -------------------------------------------------------------- the picker ---

    fn picker_key(&mut self, k: Key, m: Mods) -> SetFx {
        let Some(p) = self.picker.as_mut() else { return SetFx::default() };
        let step = if m.shift { 0.1 } else { 0.02 };
        let turn = if m.shift { 30.0 / 360.0 } else { 5.0 / 360.0 };
        match k {
            Key::Esc => self.picker = None,
            Key::Enter => return self.use_picked(),
            Key::Backspace => {
                let mut h = p.typing.take().unwrap_or_else(|| crate::theme::hex(p.col));
                h.pop();
                p.typing = Some(h);
            }
            Key::Left if m.alt => p.set_hsv(p.h - turn, p.s, p.v),
            Key::Right if m.alt => p.set_hsv(p.h + turn, p.s, p.v),
            Key::PgUp => p.set_hsv(p.h - turn, p.s, p.v),
            Key::PgDown => p.set_hsv(p.h + turn, p.s, p.v),
            Key::Left => p.set_hsv(p.h, p.s - step, p.v),
            Key::Right => p.set_hsv(p.h, p.s + step, p.v),
            Key::Up => p.set_hsv(p.h, p.s, p.v + step),
            Key::Down => p.set_hsv(p.h, p.s, p.v - step),
            _ => {}
        }
        SetFx::default()
    }

    fn picker_mouse(&mut self, ev: Mouse, x: f32, y: f32) -> SetFx {
        let hit = self.hit(x, y);
        let held = self.picker.as_ref().and_then(|p| p.drag);
        match ev {
            Mouse::Drag if held.is_some() => self.pick_at(x, y),
            Mouse::Hover | Mouse::Drag => self.hover = hit,
            Mouse::Release => {
                if let Some(p) = self.picker.as_mut() {
                    p.drag = None;
                }
            }
            Mouse::Wheel(n) => {
                // Over the strip, the wheel turns the hue.
                if hit == Some(Target::Pick(PickPart::Hue))
                    && let Some(p) = self.picker.as_mut()
                {
                    p.set_hsv(p.h - f64::from(n) * 5.0 / 360.0, p.s, p.v);
                }
            }
            Mouse::Press { .. } => match hit {
                Some(Target::Pick(part @ (PickPart::Square | PickPart::Hue))) => {
                    if let Some(p) = self.picker.as_mut() {
                        p.drag = Some(part);
                    }
                    self.pick_at(x, y);
                }
                Some(Target::Pick(PickPart::Hex)) => {
                    if let Some(p) = self.picker.as_mut()
                        && p.typing.is_none()
                    {
                        p.typing = Some(crate::theme::hex(p.col));
                    }
                }
                Some(Target::Pick(PickPart::Was)) => {
                    if let Some(p) = self.picker.as_mut() {
                        let was = p.was;
                        p.set(was);
                        p.typing = None;
                    }
                }
                Some(Target::Pick(PickPart::Use)) => return self.use_picked(),
                Some(Target::Pick(PickPart::Cancel | PickPart::Outside)) => self.picker = None,
                _ => {}
            },
        }
        SetFx::default()
    }

    /// The held square or strip follows the pointer.
    fn pick_at(&mut self, x: f32, y: f32) {
        let (sq, hue) = (self.pick_square, self.pick_hue);
        let Some(p) = self.picker.as_mut() else { return };
        let along = |r: Rect, x: f32| if r.w > 0.0 { f64::from(((x - r.x) / r.w).clamp(0.0, 1.0)) } else { 0.0 };
        let down = |r: Rect, y: f32| if r.h > 0.0 { f64::from(((y - r.y) / r.h).clamp(0.0, 1.0)) } else { 0.0 };
        match p.drag {
            Some(PickPart::Square) => p.set_hsv(p.h, along(sq, x), 1.0 - down(sq, y)),
            Some(PickPart::Hue) => p.set_hsv(along(hue, x).min(0.9999), p.s, p.v),
            _ => {}
        }
    }

    /// The picker's colour, written to config.json.
    fn use_picked(&mut self) -> SetFx {
        let Some(p) = self.picker.take() else { return SetFx::default() };
        let c = crate::theme::hex(p.col);
        let what = format!("{} {c}", p.title().to_lowercase());
        match p.pick {
            config::Pick::Theme(n) => {
                let a = self.cfg.custom_theme.unwrap_or_else(|| self.theme_now().1);
                let key = config::CUSTOM_THEME_KEYS.get(n).copied().unwrap_or("accent");
                self.edit_config(&what, |m, _| {
                    let o = m.entry("custom_theme").or_insert_with(|| json!({}));
                    if !o.is_object() {
                        *o = json!({});
                    }
                    if let Some(o) = o.as_object_mut() {
                        for (k, v) in config::CUSTOM_THEME_KEYS.iter().zip([a.background, a.bars, a.accent]) {
                            o.entry(*k).or_insert_with(|| json!(crate::theme::hex(v)));
                        }
                        o.insert(key.into(), json!(c));
                    }
                    Ok(())
                })
            }
            config::Pick::Text { light, role } => {
                let key = crate::theme::ROLES.get(role).copied().unwrap_or("text");
                let set = format!("text_colours_custom_{}", if light { "light" } else { "dark" });
                self.edit_config(&what, |m, _| {
                    let o = m.entry(set).or_insert_with(|| json!({}));
                    if !o.is_object() {
                        *o = json!({});
                    }
                    if let Some(o) = o.as_object_mut() {
                        o.insert(key.into(), json!(c));
                    }
                    Ok(())
                })
            }
        }
    }

    /// The picker's card: what's picked, the square (saturation across, brightness down), the hue
    /// strip, the colour it had and has, its hex, and Use it / Cancel. Under the swatch it opened
    /// from (over it when there's no room below).
    fn draw_picker(&mut self, d: &mut Desk, area: Rect) {
        let Some(p) = self.picker.clone() else { return };
        let l = d.look;
        let pad = d.u(16.0);
        let w = d.u(312.0);
        let (title_h, sq_h, hue_h, line_h, gap) = (d.u(30.0), d.u(168.0), d.u(16.0), d.u(36.0), d.u(14.0));
        let h = pad + title_h + sq_h + gap + hue_h + gap + d.u(4.0) + line_h + gap + line_h + pad;
        let (x, y) = match self.pick_anchor {
            Some(a) => {
                let mut y = a.b() + d.u(6.0);
                if y + h > area.b() - d.u(8.0) {
                    y = a.y - d.u(6.0) - h;
                }
                (a.r() - w, y)
            }
            None => (area.x + (area.w - w) / 2.0, area.y + (area.h - h) / 2.0),
        };
        let x = x.clamp(area.x + d.u(8.0), (area.r() - w - d.u(8.0)).max(area.x + d.u(8.0))).round();
        let y = y.clamp(area.y + d.u(8.0), (area.b() - h - d.u(8.0)).max(area.y + d.u(8.0))).round();
        let card = Rect::new(x, y, w, h);
        self.hits.push((area, Target::Pick(PickPart::Outside)));
        self.hits.push((card, Target::Pick(PickPart::Card)));
        d.shadow(card, d.u(12.0));
        d.frame(card, d.u(12.0), if l.light { 0xffffff } else { mix(l.bg, l.fg, 0.08) }, l.card_line);
        let (x0, iw) = (x + pad, w - pad * 2.0);
        d.text(x0, y + pad + d.u(9.0), p.title(), BODY, true, l.fg);
        let what = match p.pick {
            config::Pick::Theme(_) => "Your theme".to_string(),
            config::Pick::Text { light, .. } => format!("Your text, {} themes", if light { "light" } else { "dark" }),
        };
        d.text_right(x0 + iw, y + pad + d.u(9.0), &what, SMALL, false, l.dim);

        // The square: cells a few pixels across, each its own colour exactly.
        let sq = Rect::new(x0, y + pad + title_h, iw, sq_h);
        let t = d.u(1.0).max(1.0);
        d.fill(sq.inset(-t, -t), d.u(3.0), l.card_line);
        let cell = d.u(4.0).max(2.0);
        let (nx, ny) = ((sq.w / cell).ceil() as usize, (sq.h / cell).ceil() as usize);
        let at = |i: usize, n: usize, from: f32, len: f32| from + (len * i as f32 / n as f32).round();
        for j in 0..ny {
            let (y0, y1) = (at(j, ny, sq.y, sq.h), at(j + 1, ny, sq.y, sq.h));
            let v = 1.0 - (j as f64 + 0.5) / ny as f64;
            for i in 0..nx {
                let (c0, c1) = (at(i, nx, sq.x, sq.w), at(i + 1, nx, sq.x, sq.w));
                d.fill(Rect::new(c0, y0, c1 - c0, y1 - y0), 0.0, crate::theme::from_hsv(p.h, (i as f64 + 0.5) / nx as f64, v));
            }
        }
        let (mx, my) = (sq.x + sq.w * p.s as f32, sq.y + sq.h * (1.0 - p.v as f32));
        d.ring_a(mx, my, d.u(9.0), d.u(1.5), 0x000000, 0.45);
        d.ring(mx, my, d.u(8.0), d.u(2.5), 0xffffff);
        d.fill(Rect::new(mx - d.u(5.5), my - d.u(5.5), d.u(11.0), d.u(11.0)), d.u(5.5), p.col);
        self.pick_square = sq;
        self.hits.push((sq.inset(-d.u(6.0), -d.u(6.0)), Target::Pick(PickPart::Square)));

        // The hue strip.
        let hr = Rect::new(x0, sq.b() + gap, iw, hue_h);
        d.fill(hr.inset(-t, -t), d.u(3.0), l.card_line);
        let n = (hr.w / d.u(3.0).max(1.0)).ceil() as usize;
        for i in 0..n {
            let (c0, c1) = (at(i, n, hr.x, hr.w), at(i + 1, n, hr.x, hr.w));
            d.fill(Rect::new(c0, hr.y, c1 - c0, hr.h), 0.0, crate::theme::from_hsv((i as f64 + 0.5) / n as f64, 1.0, 1.0));
        }
        let kx = hr.x + hr.w * p.h as f32;
        let knob = Rect::new(kx - d.u(5.0), hr.y - d.u(4.0), d.u(10.0), hr.h + d.u(8.0));
        d.fill_a(knob.inset(-t, -t), d.u(4.0), 0x000000, 0.45);
        d.frame(knob, d.u(4.0), crate::theme::from_hsv(p.h, 1.0, 1.0), 0xffffff);
        d.fill(knob.inset(d.u(2.0), d.u(2.0)), d.u(2.5), crate::theme::from_hsv(p.h, 1.0, 1.0));
        self.pick_hue = hr;
        self.hits.push((Rect::new(hr.x - d.u(6.0), hr.y - d.u(6.0), hr.w + d.u(12.0), hr.h + d.u(12.0)), Target::Pick(PickPart::Hue)));

        // What it had and has, and the hex.
        let ly = hr.b() + gap + d.u(4.0);
        let sw = d.u(44.0);
        let was = Rect::new(x0, ly, sw, line_h);
        let now = Rect::new(was.r() + d.u(4.0), ly, sw, line_h);
        d.frame(was, d.u(8.0), p.was, l.card_line);
        if self.hover == Some(Target::Pick(PickPart::Was)) && p.was != p.col {
            let gw = d.width("↺", BODY, true);
            d.text(was.x + (was.w - gw) / 2.0, was.cy(), "↺", BODY, true, if crate::theme::is_light(p.was) { 0x000000 } else { 0xffffff });
        }
        d.frame(now, d.u(8.0), p.col, l.card_line);
        self.hits.push((was, Target::Pick(PickPart::Was)));
        let fr = Rect::new(now.r() + d.u(12.0), ly, x0 + iw - now.r() - d.u(12.0), line_h);
        match &p.typing {
            Some(t) => d.field(fr, t, "#rrggbb", true, Some(t.chars().count())),
            None => d.field(fr, &crate::theme::hex(p.col), "", false, None),
        }
        self.hits.push((fr, Target::Pick(PickPart::Hex)));

        // Use it / Cancel.
        let by = ly + line_h + gap;
        let uw = d.button_w("Use it");
        let cw = d.button_w("Cancel");
        let ur = Rect::new(x0 + iw - uw, by, uw, line_h);
        let cr = Rect::new(ur.x - d.u(8.0) - cw, by, cw, line_h);
        d.button(cr, "Cancel", Btn::Normal, self.hover == Some(Target::Pick(PickPart::Cancel)));
        d.button(ur, "Use it", Btn::Suggested, self.hover == Some(Target::Pick(PickPart::Use)));
        self.hits.push((cr, Target::Pick(PickPart::Cancel)));
        self.hits.push((ur, Target::Pick(PickPart::Use)));
    }

    /// A held slider follows the pointer to `x`; the window previews an opacity.
    fn slide_to(&mut self, row: usize, w: usize, x: f32) -> SetFx {
        let Some(&(_, x0, x1, min, max)) = self.tracks.iter().find(|t| t.0 == (row, w)) else { return SetFx::default() };
        let f = if x1 > x0 { ((x - x0) / (x1 - x0)).clamp(0.0, 1.0) } else { 1.0 };
        let v = min + (f * (max - min) as f32).round() as i32;
        self.slide = Some((row, w, v));
        let rows = self.rows();
        let opacity = matches!(rows.get(row).and_then(|r| r.widgets.get(w)).map(Widget::act), Some(Act::Opacity));
        SetFx { preview_opacity: opacity.then_some(v as u8), ..SetFx::default() }
    }

    fn click_cursor(&mut self, x: f32) {
        let Some((_, xs)) = &self.field_at else { return };
        let Some(e) = self.editing.as_mut() else { return };
        let at = if xs.is_empty() { e.ed.text().len() } else { xs.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |p| p.0) };
        e.ed.set_cursor(at);
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1.clone())
    }

    pub fn pointer(&self, x: f32, y: f32) -> Pointer {
        if let Some(f) = &self.fe {
            return if matches!(self.hit(x, y), Some(Target::Nav(_))) { Pointer::Hand } else { f.pointer(x, y) };
        }
        match self.hit(x, y) {
            None | Some(Target::MenuOutside | Target::Pick(PickPart::Outside | PickPart::Card)) => Pointer::Arrow,
            Some(Target::Pick(PickPart::Hex)) => Pointer::Text,
            Some(Target::W { row, w, part }) => match self.rows().get(row).and_then(|r| r.widgets.get(w)) {
                Some(Widget::Field { .. }) => Pointer::Text,
                Some(Widget::Stepper { .. }) if part == Part::Whole => Pointer::Text,
                _ => Pointer::Hand,
            },
            Some(_) => Pointer::Hand,
        }
    }

    // ------------------------------------------------------------------ actions ---

    /// A problem from main's side (the host), on the status line.
    pub fn error(&mut self, s: impl Into<String>) {
        self.say(s, COL_ERR);
    }

    fn say(&mut self, s: impl Into<String>, col: u32) {
        self.status = Some((s.into(), col, Instant::now()));
    }

    fn fail(&mut self, s: impl Into<String>) -> SetFx {
        self.say(s, COL_ERR);
        SetFx::default()
    }

    /// A button: the ones that can't be undone ask first.
    fn press(&mut self, act: Act) -> SetFx {
        let risky = matches!(act, Act::Remove(_) | Act::Logout(_) | Act::RestoreBak(_) | Act::MacroRemove(_));
        if risky && self.confirm.as_ref() != Some(&act) {
            self.confirm = Some(act);
            let (r, _) = self.focus[self.sec];
            // Cancel has the focus: Enter twice doesn't remove anything.
            self.focus[self.sec] = (r, 1);
            return SetFx::default();
        }
        self.run(act, How::Press)
    }

    fn run(&mut self, act: Act, how: How) -> SetFx {
        let pick = |how: &How| if let How::Pick(i) = how { Some(*i) } else { None };
        let text = |how: &How| if let How::Text(t) = how { Some(t.clone()) } else { None };
        let toggle = |how: &How| if let How::Toggle(b) = how { Some(*b) } else { None };
        match act {
            Act::GithubLogin(i) => {
                self.github_login(i);
                SetFx::default()
            }
            Act::Login(i) => {
                self.open_terminal(i, "login");
                SetFx::default()
            }
            Act::LspInstall(ai, n) => {
                self.install_lsp(ai, n);
                SetFx::default()
            }
            Act::Logout(i) => {
                self.open_terminal(i, "logout");
                SetFx::default()
            }
            Act::MakeDefault(i) => self.set_default(i),
            Act::OpenDir(i) => self.cfg.accounts.get(i).map(|a| SetFx::open(self.acct_dir(a))).unwrap_or_default(),
            Act::Recheck(i) => {
                self.check_auth(i);
                SetFx::default()
            }
            Act::Remove(i) => self.remove_account(i),
            Act::NewName => {
                if let Some(t) = text(&how) {
                    self.draft.name = t;
                }
                SetFx::default()
            }
            Act::NewDir => {
                if let Some(t) = text(&how) {
                    self.draft.dir = t;
                }
                SetFx::default()
            }
            Act::NewRole => {
                if let Some(i) = pick(&how) {
                    self.draft.work = i == 1;
                }
                SetFx::default()
            }
            Act::AddAccount => self.add_account(),
            Act::HostStart => SetFx { host: Some(HostAct::Start), ..SetFx::default() },
            Act::HostQuit => SetFx { host: Some(HostAct::Quit), ..SetFx::default() },
            Act::HostOpen(host, tab) => SetFx { host: Some(HostAct::Open { host, tab }), ..SetFx::default() },
            Act::HostStop(host, tab) => SetFx { host: Some(HostAct::Stop { host, tab }), ..SetFx::default() },
            Act::HostSetup(i) => SetFx { host: Some(HostAct::Setup(i)), ..SetFx::default() },
            Act::HostRetry(i) => SetFx { host: Some(HostAct::Retry(i)), ..SetFx::default() },
            Act::HostCopy(i) => {
                let Some((_, a)) = self.host.as_ref().and_then(|h| h.here.addrs.get(i)).cloned() else { return SetFx::default() };
                self.say(format!("Copied {a}"), COL_OK);
                SetFx { copy: Some(a), ..SetFx::default() }
            }
            Act::SshOn => {
                let on = "sudo systemctl enable --now sshd.service";
                let cmd = match self.host.as_ref().map(|h| h.here.ssh) {
                    Some(crate::host::Sshd::Missing) => format!("sudo pacman -S --needed openssh && {on}"),
                    _ => on.to_string(),
                };
                SetFx { host: Some(HostAct::Run(cmd)), ..SetFx::default() }
            }
            Act::ComputerName => {
                let Some(t) = text(&how) else { return SetFx::default() };
                let name = t.trim().to_string();
                if name.chars().count() > 40 || name.chars().any(char::is_control) {
                    return self.fail("A name of up to 40 characters.");
                }
                let shown = if name.is_empty() { crate::host::hostname() } else { name.clone() };
                self.edit_config(&format!("this computer's name ({shown})"), |m, _| {
                    if name.is_empty() {
                        m.remove("computer_name");
                    } else {
                        m.insert("computer_name".into(), json!(name));
                    }
                    Ok(())
                })
            }
            Act::HostAddr => {
                if let Some(t) = text(&how) {
                    self.draft.host_addr = t;
                }
                SetFx::default()
            }
            Act::HostAdd => {
                let addr = self.draft.host_addr.trim().to_string();
                if !crate::host::valid_address(&addr) {
                    return self.fail("That isn't an address ssh takes: user@computer, an alias from ~/.ssh/config, or ssh://user@computer:port.");
                }
                let ips = self.host.as_ref().map(|h| h.here.ips.clone()).unwrap_or_default();
                if let Some(t) = crate::host::names_this_computer(&addr, &ips) {
                    return self.fail(format!("{t} is this computer. Add the other one by an address from its Settings › Hosts."));
                }
                let fx = self.edit_config(&format!("{addr} added"), |m, _| {
                    let list = m.entry("remotes").or_insert_with(|| json!([]));
                    let Some(list) = list.as_array_mut() else { return Err("remotes isn't a list".into()) };
                    if !list.iter().any(|v| v.as_str() == Some(addr.as_str())) {
                        list.push(json!(addr));
                    }
                    Ok(())
                });
                self.draft.host_addr.clear();
                fx
            }
            Act::HostRemove(i) => {
                let Some(addr) = self.host.as_ref().and_then(|h| h.hosts.get(i)).and_then(|h| h.ssh.clone()) else { return SetFx::default() };
                self.edit_config(&format!("{addr} removed"), |m, _| {
                    if let Some(list) = m.get_mut("remotes").and_then(Value::as_array_mut) {
                        list.retain(|v| v.as_str() != Some(addr.as_str()));
                    }
                    Ok(())
                })
            }
            Act::DefaultAccount => pick(&how).map(|i| self.set_default(i)).unwrap_or_default(),
            Act::FolderPath(i) => text(&how).map(|t| self.rename_folder(i, &t)).unwrap_or_default(),
            Act::FolderAccount(i) => pick(&how).map(|j| self.set_folder_account(i, j)).unwrap_or_default(),
            Act::FolderRemove(i) => self.remove_folder(i),
            Act::NewFolder => {
                if let Some(t) = text(&how) {
                    self.draft.folder = t;
                }
                SetFx::default()
            }
            Act::NewFolderAccount => {
                if let Some(i) = pick(&how) {
                    self.draft.folder_account = i.min(self.cfg.accounts.len().saturating_sub(1));
                }
                SetFx::default()
            }
            Act::AddFolder => self.add_folder(),
            Act::MacroName(i) => text(&how).map(|t| self.rename_macro(i, &t)).unwrap_or_default(),
            Act::MacroRemove(i) => {
                let fx = self.edit_macros("macro removed", |list| (i < list.len()).then(|| list.remove(i)).map(|_| ()).ok_or_else(String::new));
                if fx.config_changed {
                    self.open_macro(None);
                }
                fx
            }
            Act::MacroEdit(i) => {
                self.open_macro(Some(i));
                SetFx::default()
            }
            Act::NewMacro => {
                if let Some(t) = text(&how) {
                    self.draft.macro_name = t;
                }
                SetFx::default()
            }
            Act::AddMacro => {
                let name = self.draft.macro_name.trim().to_string();
                if let Err(e) = self.macro_name_ok(&name, None) {
                    return self.fail(e);
                }
                let fx = self.edit_macros(&format!("macro {name}"), |list| {
                    list.push(crate::macros::Macro { name: name.clone(), steps: vec![crate::macros::Step::Run(String::new())] });
                    Ok(())
                });
                if fx.config_changed {
                    self.draft.macro_name.clear();
                    self.open_macro(self.cfg.macros.len().checked_sub(1));
                }
                fx
            }
            Act::StepKind(i, j) => pick(&how).map(|k| self.edit_step(i, j, |s| *s = s.as_kind(k))).unwrap_or_default(),
            Act::StepText(i, j) => text(&how)
                .map(|t| {
                    self.edit_step(i, j, |s| match s {
                        crate::macros::Step::Run(x) | crate::macros::Step::Type(x) => *x = t,
                        crate::macros::Step::Tab { folder, .. } => *folder = t.trim().to_string(),
                    })
                })
                .unwrap_or_default(),
            Act::StepAccount(i, j) => {
                let names = self.names();
                pick(&how)
                    .map(|k| {
                        self.edit_step(i, j, |s| {
                            if let crate::macros::Step::Tab { account, .. } = s {
                                *account = k.checked_sub(1).and_then(|k| names.get(k)).cloned().unwrap_or_default();
                            }
                        })
                    })
                    .unwrap_or_default()
            }
            Act::StepUp(i, j) => self.edit_macros("the steps' order", |list| {
                let steps = &mut list.get_mut(i).ok_or_else(String::new)?.steps;
                if j > 0 && j < steps.len() {
                    steps.swap(j - 1, j);
                }
                Ok(())
            }),
            Act::StepRemove(i, j) => self.edit_macros("step removed", |list| {
                let steps = &mut list.get_mut(i).ok_or_else(String::new)?.steps;
                if j < steps.len() {
                    steps.remove(j);
                }
                Ok(())
            }),
            Act::StepAdd(i) => self.edit_macros("step added", |list| {
                list.get_mut(i).ok_or_else(String::new)?.steps.push(crate::macros::Step::Run(String::new()));
                Ok(())
            }),
            Act::TryFolder => {
                if let Some(t) = text(&how) {
                    self.draft.probe = t;
                }
                SetFx::default()
            }
            Act::CcAccount => {
                if let Some(i) = pick(&how) {
                    self.cc_pick = i.min(self.cfg.accounts.len());
                }
                SetFx::default()
            }
            Act::Cc(k) => self.set_cc(k, how),
            Act::Plugin(id) => match toggle(&how) {
                Some(on) => self.write_user(self.cc_pick, &["enabledPlugins", id.as_str()], Some(json!(on)), &format!("plugin {id} {}", if on { "on" } else { "off" })),
                None => SetFx::default(),
            },
            Act::OpenSettings => {
                self.cfg.accounts.get(self.cc_pick).map(|a| self.acct_dir(a)).map(|d| SetFx::open(if d.join("settings.json").is_file() { d.join("settings.json") } else { d })).unwrap_or_default()
            }
            Act::Handoff(k) => match toggle(&how) {
                Some(on) => self.edit_config(&format!("handoff.{k} {}", if on { "on" } else { "off" }), |m, _| {
                    obj(m, "handoff")?.insert(k.into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::HandoffReturns => match pick(&how) {
                Some(i) => {
                    let r = if i == 0 { "full" } else { "summary" };
                    self.edit_config(&format!("handoff.returns {r}"), |m, _| {
                        obj(m, "handoff")?.insert("returns".into(), json!(r));
                        Ok(())
                    })
                }
                None => SetFx::default(),
            },
            Act::OpenAudit => SetFx::open(self.paths.audit.clone()),
            Act::OpenConfig => SetFx::open(if self.paths.config.is_file() { self.paths.config.clone() } else { self.paths.config.parent().map(Path::to_path_buf).unwrap_or_default() }),
            Act::SbMode(ai) => match pick(&how).and_then(|i| SandboxMode::ALL.get(i).copied()) {
                Some(mode) => self.sb_set(ai, "mode", json!(mode.key())),
                None => SetFx::default(),
            },
            Act::SbSign(ai) => match toggle(&how) {
                Some(on) => self.sb_set(ai, "sign_commits", json!(on)),
                None => SetFx::default(),
            },
            Act::SbGrant(ai, key) => match pick(&how).and_then(|i| Grant::ALL.get(i).copied()) {
                Some(g) => self.sb_set(ai, key, json!(g.key())),
                None => SetFx::default(),
            },
            Act::SbPath { acct, list, i } => self.sb_path(acct, list, Some(i), text(&how)),
            Act::NewSbPath { acct, list } => {
                if let Some(t) = text(&how) {
                    self.draft.sb.insert((acct, list), t);
                }
                SetFx::default()
            }
            Act::AddSbPath { acct, list } => {
                let t = self.draft.sb.get(&(acct, list)).cloned().unwrap_or_default();
                self.sb_path(acct, list, None, Some(t))
            }
            Act::Theme(i) if i == PRESETS.len() => {
                // One's own: it starts from the theme in use (its glass too, unless the opacity is
                // set), so nothing changes until a colour is picked.
                let (_, ap, _) = self.theme_now();
                let opacity = self.cfg.opacity;
                self.edit_config("theme Custom", |m, _| {
                    if !m.get("custom_theme").is_some_and(Value::is_object) {
                        m.insert("custom_theme".into(), json!({ "background": crate::theme::hex(ap.background), "bars": crate::theme::hex(ap.bars), "accent": crate::theme::hex(ap.accent) }));
                        if opacity.is_none() && ap.opacity < 100 {
                            m.insert("opacity".into(), json!(ap.opacity));
                        }
                    }
                    m.insert("theme".into(), json!(crate::theme::CUSTOM));
                    Ok(())
                })
            }
            Act::Theme(i) => {
                let name = PRESETS.get(i).map(|(n, _)| *n).unwrap_or("Crud-Code");
                self.edit_config(&format!("theme {name}"), |m, _| {
                    m.insert("theme".into(), json!(name));
                    Ok(())
                })
            }
            Act::TextColours(i) => {
                let (_, _, light) = self.theme_now();
                let kind = if light { "light" } else { "dark" };
                let key = format!("text_colours_{kind}");
                let choices = Self::text_choices(light);
                if i == choices.len() + 1 {
                    return self.edit_config("text colours: the terminal's", |m, _| {
                        m.insert(key, json!(crate::theme::TERMINAL));
                        Ok(())
                    });
                }
                if i == choices.len() + 2 {
                    // One's own start from the ones in use.
                    let now = self.text_now(light).roles();
                    return self.edit_config("text colours: your own", |m, _| {
                        let mine = format!("text_colours_custom_{kind}");
                        if !m.get(&mine).is_some_and(Value::is_object) {
                            let set: Map<String, Value> = crate::theme::ROLES.iter().zip(now).map(|(r, c)| (r.to_string(), json!(crate::theme::hex(c)))).collect();
                            m.insert(mine, Value::Object(set));
                        }
                        m.insert(key, json!(crate::theme::CUSTOM));
                        Ok(())
                    });
                }
                match i.checked_sub(1).and_then(|k| choices.get(k).copied()) {
                    Some(t) => self.edit_config(&format!("text colours {}", t.name), |m, _| {
                        m.insert(key, json!(t.name));
                        Ok(())
                    }),
                    None => self.edit_config("text colours: the theme's own", |m, _| {
                        m.shift_remove(&key);
                        Ok(())
                    }),
                }
            }
            Act::Colour(p) => {
                // Opens the picker on it (the colour is written when the picker's is used).
                let now = match p {
                    config::Pick::Theme(n) => {
                        let a = self.cfg.custom_theme.unwrap_or_else(|| self.theme_now().1);
                        [a.background, a.bars, a.accent].get(n).copied().unwrap_or(a.accent)
                    }
                    config::Pick::Text { light, role } => {
                        crate::theme::TextColours::custom(self.text_now(light), if light { &self.cfg.text_custom_light } else { &self.cfg.text_custom_dark }).roles().get(role).copied().unwrap_or(0)
                    }
                };
                self.picker = Some(Picker::new(p, now));
                self.confirm = None;
                SetFx::default()
            }
            Act::Contrast => {
                let (c, name, label) = match how {
                    How::Pick(i) => crate::theme::Contrast::ALL.get(i).copied().unwrap_or(crate::theme::Contrast::ALL[0]),
                    How::Reset => crate::theme::Contrast::ALL[0],
                    _ => return SetFx::default(),
                };
                self.edit_config(&format!("contrast {}", label.to_lowercase()), |m, _| {
                    if c == crate::theme::Contrast::Normal {
                        m.shift_remove("contrast");
                    } else {
                        m.insert("contrast".into(), json!(name));
                    }
                    Ok(())
                })
            }
            Act::TerminalColours => {
                let standard = match how {
                    How::Pick(i) => i == 0,
                    How::Reset => true,
                    _ => return SetFx::default(),
                };
                self.edit_config(if standard { "terminal colours: standard" } else { "terminal colours: Crud-Code's" }, |m, _| {
                    if standard {
                        m.shift_remove("terminal_colours");
                    } else {
                        m.insert("terminal_colours".into(), json!("crud-code"));
                    }
                    Ok(())
                })
            }
            Act::FontSize => {
                let cur = self.cfg.font_size.unwrap_or(12.0);
                let new = match how {
                    How::Step(d) => Some(cur + d as f32 * 0.5),
                    How::Text(t) if t.is_empty() => None,
                    How::Text(t) => match t.trim_end_matches("pt").trim().parse::<f32>() {
                        Ok(v) => Some(v),
                        Err(_) => return self.fail("Font size: a number of points, e.g. 12 or 11.5."),
                    },
                    _ => return SetFx::default(),
                };
                match new {
                    Some(v) if !(6.0..=40.0).contains(&v) => self.fail("Font size: between 6 and 40 points."),
                    Some(v) => self.edit_config(&format!("font size {}", fmt_pt(v)), |m, _| {
                        m.insert("font_size".into(), if v.fract() == 0.0 { json!(v as i64) } else { json!((v * 2.0).round() / 2.0) });
                        Ok(())
                    }),
                    None => self.edit_config("font size default", |m, _| {
                        m.shift_remove("font_size");
                        Ok(())
                    }),
                }
            }
            Act::Zoom => {
                let (lo, hi) = config::ZOOM;
                let cur = self.cfg.zoom.unwrap_or(100);
                let new = match how {
                    How::Step(d) => Some((i32::from(cur) / 5 * 5 + d * 5).clamp(i32::from(lo), i32::from(hi)) as u16),
                    How::Pick(v) => Some((v as u16).clamp(lo, hi) / 5 * 5),
                    How::Reset => None,
                    _ => return SetFx::default(),
                };
                match new.filter(|&z| z != 100) {
                    Some(z) => self.edit_config(&format!("zoom {z}%"), |m, _| {
                        m.insert("zoom".into(), json!(z));
                        Ok(())
                    }),
                    None => self.edit_config("zoom default", |m, _| {
                        m.shift_remove("zoom");
                        Ok(())
                    }),
                }
            }
            Act::Opacity => {
                let own = self.theme_opacity();
                let cur = self.cfg.opacity.unwrap_or(own);
                let new = match how {
                    How::Step(d) => Some((i32::from(cur) + d * 2).clamp(0, 100) as u8),
                    How::Pick(v) => Some(v.min(100) as u8),
                    How::Reset => None,
                    _ => return SetFx::default(),
                };
                match new.map(|v| v.clamp(crate::theme::MIN_OPACITY, 100)) {
                    Some(v) if Some(v) == self.cfg.opacity => SetFx::default(),
                    Some(v) => self.edit_config(&format!("opacity {v}%"), |m, _| {
                        m.insert("opacity".into(), json!(v));
                        Ok(())
                    }),
                    None => self.edit_config("opacity: the theme's own", |m, _| {
                        m.shift_remove("opacity");
                        Ok(())
                    }),
                }
            }
            Act::WindowSize | Act::WindowSizeNow => {
                let new = match (&act, how) {
                    (Act::WindowSizeNow, _) => Some(self.window_now),
                    (_, How::Reset) => None,
                    (_, How::Text(t)) if t.trim().is_empty() => None,
                    (_, How::Text(t)) => match parse_size(&t) {
                        Some(s) => Some(s),
                        None => return self.fail("Size: width × height in pixels, e.g. 1400 × 900."),
                    },
                    _ => return SetFx::default(),
                };
                match new {
                    Some((w, h)) if !config::window_size_ok(w, h) => self.fail(format!("Size: at least {} × {}.", config::MIN_WINDOW.0, config::MIN_WINDOW.1)),
                    Some((w, h)) => self.edit_config(&format!("window size {w} × {h}"), |m, _| {
                        m.insert("window_size".into(), json!([w, h]));
                        Ok(())
                    }),
                    None => self.edit_config("window size default", |m, _| {
                        m.shift_remove("window_size");
                        Ok(())
                    }),
                }
            }
            Act::PageOpensOn => {
                let sessions = match how {
                    How::Pick(i) => i == 0,
                    How::Reset => true,
                    _ => return SetFx::default(),
                };
                self.edit_config(&format!("opens on {}", if sessions { "sessions" } else { "folders" }), |m, _| {
                    // Sessions is the default: no key.
                    if sessions {
                        m.shift_remove("page_opens_on");
                    } else {
                        m.insert("page_opens_on".into(), json!("folders"));
                    }
                    Ok(())
                })
            }
            Act::KeepAwake => match toggle(&how) {
                Some(on) => self.edit_config(&format!("keep awake {}", if on { "on" } else { "off" }), |m, _| {
                    m.insert("keep_awake".into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::Tool(i) => match (toggle(&how), config::TOOLS.get(i).copied()) {
                (Some(on), Some(name)) => self.edit_config(&format!("{name} {}", if on { "on" } else { "off" }), |m, _| {
                    // On is the default: only the ones switched off are written.
                    let mut t = m.get("tools").and_then(Value::as_object).cloned().unwrap_or_default();
                    if on {
                        t.shift_remove(name);
                    } else {
                        t.insert(name.into(), json!(false));
                    }
                    if t.is_empty() {
                        m.shift_remove("tools");
                    } else {
                        m.insert("tools".into(), Value::Object(t));
                    }
                    Ok(())
                }),
                _ => SetFx::default(),
            },
            Act::PromptSuggestions => match toggle(&how) {
                Some(on) => self.edit_config(&format!("suggestions {}", if on { "on" } else { "off" }), |m, _| {
                    m.insert("prompt_suggestions".into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::Usage(key) => match toggle(&how) {
                Some(on) => self.edit_config(&format!("{} {}", key.replace('_', " "), if on { "on" } else { "off" }), |m, _| {
                    m.insert(key.into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::ExtraUsage(i) => match (toggle(&how), self.cfg.accounts.get(i).map(|a| a.name.clone())) {
                (Some(on), Some(name)) => self.edit_config(&format!("{name}: extra usage {}", if on { "used past the limit" } else { "not used" }), move |m, _| {
                    let e = obj(m, "extra_usage")?;
                    if on {
                        e.insert(name, json!(true));
                    } else {
                        e.shift_remove(&name);
                    }
                    Ok(())
                }),
                _ => SetFx::default(),
            },
            Act::AutoContinue => match toggle(&how) {
                Some(on) => self.edit_config(&format!("auto-continue {}", if on { "on" } else { "off" }), |m, _| {
                    m.insert("auto_continue".into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::Notifications => match toggle(&how) {
                Some(on) => self.edit_config(&format!("notifications {}", if on { "on" } else { "off" }), |m, _| {
                    m.insert("notifications".into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::Graphics => match pick(&how).and_then(|i| config::Graphics::ALL.get(i).copied()) {
                Some(g) => self.edit_config(&format!("graphics {}", g.label()), |m, _| {
                    // Automatic is the default: no key.
                    if g == config::Graphics::Auto {
                        m.shift_remove("graphics");
                    } else {
                        m.insert("graphics".into(), json!(g.key()));
                    }
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::ReverseScroll => match toggle(&how) {
                Some(on) => self.edit_config(&format!("reverse scroll {}", if on { "on" } else { "off" }), |m, _| {
                    m.insert("reverse_scroll".into(), json!(on));
                    Ok(())
                }),
                None => SetFx::default(),
            },
            Act::EditFile(i) => {
                if let Some(f) = self.files.get(i).cloned() {
                    let who = match f.account.and_then(|a| self.cfg.accounts.get(a)) {
                        Some(a) => a.name.clone(),
                        None => "Crud-Code".into(),
                    };
                    self.open_editor(&f.path, who);
                }
                SetFx::default()
            }
            Act::RestoreBak(i) => self.restore(i),
            Act::Confirm => match self.confirm.take() {
                Some(a) => self.run(a, How::Press),
                None => SetFx::default(),
            },
            Act::Cancel => {
                self.confirm = None;
                SetFx::default()
            }
        }
    }

    // -------------------------------------------------------- Crud-Code's config ---

    /// Change Crud-Code's config.json with `f` (creating it from the effective config first if
    /// there is none), validate, back up and write it.
    fn edit_config(&mut self, what: &str, f: impl FnOnce(&mut Map<String, Value>, &Config) -> Result<(), String>) -> SetFx {
        let path = self.paths.config.clone();
        let (mut root, orig) = match fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str::<Value>(&s) {
                Ok(v) if v.is_object() => (v, Some(s)),
                _ => return self.fail("Crud-Code's config.json isn't valid JSON, so nothing was changed. Fix it first (Files → Open)."),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => (seed_config(&self.cfg, &self.paths.home), None),
            Err(e) => return self.fail(format!("can't read {}: {e}", self.tilde(&path))),
        };
        let Some(m) = root.as_object_mut() else { return SetFx::default() };
        if let Err(e) = f(m, &self.cfg) {
            return self.fail(e);
        }
        let text = pretty(&root, orig.as_deref());
        if let Err(e) = serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()).and_then(|v| check_config(&v)) {
            return self.fail(format!("not saved: the result would be invalid ({e})"));
        }
        if orig.as_deref() == Some(text.as_str()) {
            self.say(format!("{what}: already so"), COL_DIM);
            return SetFx::default();
        }
        if let Some(dir) = path.parent()
            && let Err(e) = fs::create_dir_all(dir)
        {
            return self.fail(format!("can't create {}: {e}", self.tilde(dir)));
        }
        if let Err(e) = self.save(&path, &text) {
            return self.fail(e);
        }
        self.cfg = Config::load_from(&path);
        self.reload();
        let bak = if orig.is_some() { " (previous kept as config.json.bak)" } else { " (created it)" };
        self.say(format!("Saved {what} to {}{bak}", self.tilde(&path)), COL_OK);
        SetFx { config_changed: true, ..SetFx::default() }
    }

    fn set_default(&mut self, i: usize) -> SetFx {
        let Some(name) = self.cfg.accounts.get(i).map(|a| a.name.clone()) else { return SetFx::default() };
        let home = self.paths.home.clone();
        self.edit_config(&format!("default account {name}"), |m, cfg| {
            accounts_obj(m, cfg, &home)?;
            m.insert("default_account".into(), json!(name));
            Ok(())
        })
    }

    /// The new account's (name, config_dir as written, folder), or what's wrong with it.
    fn new_account_check(&self) -> Result<(String, Option<String>, PathBuf), String> {
        let name = self.draft.name.trim().to_string();
        if name.is_empty() {
            return Err("give it a name".into());
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("names take letters, digits, - and _".into());
        }
        if self.cfg.account(&name).is_some() {
            return Err(format!("there's already an account called {name}"));
        }
        let typed = self.draft.dir.trim();
        let typed = if typed.is_empty() { format!("~/.claude-{name}") } else { typed.to_string() };
        let dir = clean(&self.expand(&typed));
        if !dir.is_absolute() {
            return Err("the folder needs a full path (or ~/…)".into());
        }
        if let Some(a) = self.cfg.accounts.iter().find(|a| self.acct_dir(a) == dir) {
            return Err(format!("{} is already {}'s folder", self.tilde(&dir), a.name));
        }
        if dir.exists() && !dir.is_dir() {
            return Err(format!("{} is a file", self.tilde(&dir)));
        }
        let written = if dir == self.paths.home.join(".claude") { None } else { Some(self.tilde(&dir)) };
        Ok((name, written, dir))
    }

    fn add_account(&mut self) -> SetFx {
        let (name, dir, _) = match self.new_account_check() {
            Ok(v) => v,
            Err(e) => return self.fail(e),
        };
        let role = if self.draft.work { "work" } else { "personal" };
        let home = self.paths.home.clone();
        let n2 = name.clone();
        let fx = self.edit_config(&format!("account {name}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?.insert(n2, json!({ "config_dir": dir, "role": role }));
            Ok(())
        });
        if fx.config_changed {
            self.draft.name.clear();
            self.draft.dir.clear();
            self.draft.work = false;
            if let Some(i) = self.cfg.accounts.iter().position(|a| a.name == name) {
                self.check_auth(i);
            }
            self.say(format!("Added {name}. Log it in to use it."), COL_OK);
        }
        fx
    }

    fn remove_account(&mut self, i: usize) -> SetFx {
        let Some(name) = self.cfg.accounts.get(i).map(|a| a.name.clone()) else { return SetFx::default() };
        if self.cfg.accounts.len() < 2 {
            return self.fail("Crud-Code needs at least one account.");
        }
        let home = self.paths.home.clone();
        let n2 = name.clone();
        let fx = self.edit_config(&format!("removal of {name}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?.shift_remove(&n2);
            let first = m.get("accounts").and_then(Value::as_object).and_then(|a| a.keys().next().cloned()).ok_or("no accounts would be left")?;
            let first = if m.get("accounts").and_then(|a| a.get("personal")).is_some() { "personal".to_string() } else { first };
            if m.get("default_account").and_then(Value::as_str).is_none_or(|d| d == n2) {
                m.insert("default_account".into(), json!(first));
            }
            if let Some(f) = m.get_mut("folders").and_then(Value::as_object_mut) {
                f.retain(|_, a| a.as_str() != Some(n2.as_str()));
            }
            Ok(())
        });
        if fx.config_changed {
            self.auth.remove(&name);
            self.focus[self.sec] = (0, 0);
            self.say(format!("Removed {name} from Crud-Code; its folder and login are untouched."), COL_OK);
        }
        fx
    }

    /// A folder as written to config.json: full path, `~/` where it can, no trailing slash.
    fn norm_folder(&self, s: &str) -> Result<String, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("type a folder first".into());
        }
        let p = clean(&self.expand(s));
        if !p.is_absolute() {
            return Err("a folder needs a full path (or ~/…)".into());
        }
        Ok(self.tilde(&p))
    }

    /// Settings › Macros on macro `i` alone (None: the list), from its top.
    fn open_macro(&mut self, i: Option<usize>) {
        self.macro_open = i;
        let sec = SECS.iter().position(|s| *s == Sec::Macros).unwrap_or(0);
        (self.focus[sec], self.scroll[sec]) = ((0, 0), 0.0);
    }

    /// Change the macros with `f` and save them (any in the file that don't read stay, after
    /// them).
    fn edit_macros(&mut self, what: &str, f: impl FnOnce(&mut Vec<crate::macros::Macro>) -> Result<(), String>) -> SetFx {
        let mut list = self.cfg.macros.clone();
        if f(&mut list).is_err() {
            return SetFx::default();
        }
        self.edit_config(what, move |m, _| {
            let bad: Vec<Value> =
                m.get("macros").and_then(Value::as_array).map(|a| a.iter().filter(|v| crate::macros::parse(std::slice::from_ref(v)).is_empty()).cloned().collect()).unwrap_or_default();
            let mut out: Vec<Value> = list.iter().filter_map(|m| serde_json::to_value(m).ok()).collect();
            out.extend(bad);
            m.insert("macros".into(), Value::Array(out));
            Ok(())
        })
    }

    fn edit_step(&mut self, i: usize, j: usize, f: impl FnOnce(&mut crate::macros::Step)) -> SetFx {
        let what = format!("{}'s steps", self.cfg.macros.get(i).map(|m| m.name.as_str()).unwrap_or_default());
        self.edit_macros(&what, |list| {
            f(list.get_mut(i).and_then(|m| m.steps.get_mut(j)).ok_or_else(String::new)?);
            Ok(())
        })
    }

    /// A macro's name: one word, its own (`except`: the macro being renamed).
    fn macro_name_ok(&self, name: &str, except: Option<usize>) -> Result<(), String> {
        if !crate::macros::name_ok(name) {
            return Err("A macro's name is one word.".into());
        }
        if name == "stop" {
            return Err("“stop” is /crud stop's (it stops a macro running).".into());
        }
        if self.cfg.macros.iter().enumerate().any(|(k, m)| m.name == name && Some(k) != except) {
            return Err(format!("There's already a macro {name}."));
        }
        Ok(())
    }

    fn rename_macro(&mut self, i: usize, typed: &str) -> SetFx {
        let name = typed.trim().to_string();
        if self.cfg.macros.get(i).is_none_or(|m| m.name == name) {
            return SetFx::default();
        }
        if let Err(e) = self.macro_name_ok(&name, Some(i)) {
            return self.fail(e);
        }
        self.edit_macros(&format!("macro {name}"), |list| {
            list[i].name = name.clone();
            Ok(())
        })
    }

    fn rename_folder(&mut self, i: usize, typed: &str) -> SetFx {
        let Some((old, acc)) = self.folders.get(i).cloned() else { return SetFx::default() };
        let new = match self.norm_folder(typed) {
            Ok(n) => n,
            Err(e) => return self.fail(format!("{e} (Remove drops a mapping)")),
        };
        if new == old {
            return SetFx::default();
        }
        if self.folders.iter().any(|(k, _)| *k == new) {
            return self.fail(format!("{new} is already mapped"));
        }
        let home = self.paths.home.clone();
        self.edit_config(&format!("folder {new}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?;
            let f = obj(m, "folders")?;
            let at = f.keys().position(|k| *k == old).unwrap_or(f.len());
            f.shift_remove(&old);
            f.shift_insert(at.min(f.len()), new, json!(acc));
            Ok(())
        })
    }

    fn set_folder_account(&mut self, i: usize, j: usize) -> SetFx {
        let (Some((key, _)), Some(acc)) = (self.folders.get(i).cloned(), self.cfg.accounts.get(j).map(|a| a.name.clone())) else { return SetFx::default() };
        let home = self.paths.home.clone();
        self.edit_config(&format!("{key} → {acc}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?;
            obj(m, "folders")?.insert(key, json!(acc));
            Ok(())
        })
    }

    fn remove_folder(&mut self, i: usize) -> SetFx {
        let Some((key, _)) = self.folders.get(i).cloned() else { return SetFx::default() };
        let home = self.paths.home.clone();
        let k2 = key.clone();
        self.edit_config(&format!("removal of {key}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?;
            obj(m, "folders")?.shift_remove(&k2);
            Ok(())
        })
    }

    fn add_folder(&mut self) -> SetFx {
        let key = match self.norm_folder(&self.draft.folder) {
            Ok(k) => k,
            Err(e) => return self.fail(e),
        };
        let Some(acc) = self.cfg.accounts.get(self.draft.folder_account).map(|a| a.name.clone()) else { return SetFx::default() };
        let home = self.paths.home.clone();
        let fx = self.edit_config(&format!("{key} → {acc}"), move |m, cfg| {
            accounts_obj(m, cfg, &home)?;
            obj(m, "folders")?.insert(key, json!(acc));
            Ok(())
        });
        if fx.config_changed {
            self.draft.folder.clear();
        }
        fx
    }

    /// Set `key` in account `ai`'s entry in sandbox.accounts (only that key; the rest of the
    /// entry, and the older global keys, stay as they are).
    fn sb_set(&mut self, ai: usize, key: &'static str, value: Value) -> SetFx {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return SetFx::default() };
        let what = format!("{}'s sandbox: {key} {}", a.name, value.as_str().map(String::from).unwrap_or_else(|| value.to_string()));
        self.edit_config(&what, move |m, _| {
            let e = obj(obj(obj(m, "sandbox")?, "accounts")?, &a.name)?;
            e.insert(key.into(), value);
            Ok(())
        })
    }

    /// Account `ai`'s `list` ("allow", "allow_ro", "hide"): change entry `i` to `text` (None or
    /// empty: remove it), or add one. A list it doesn't have yet starts from what applies now.
    fn sb_path(&mut self, ai: usize, list: &'static str, i: Option<usize>, text: Option<String>) -> SetFx {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return SetFx::default() };
        let new = match text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => match self.norm_folder(t) {
                Ok(n) => Some(n),
                Err(e) => return self.fail(e),
            },
            None if i.is_none() => return self.fail("type a folder first"),
            None => None,
        };
        let sb = self.cfg.sandbox_for(&a);
        let now: Vec<String> = match list {
            "allow" => &sb.allow,
            "allow_ro" => &sb.allow_ro,
            _ => &sb.hide,
        }
        .iter()
        .map(|p| self.tilde(p))
        .collect();
        let what = match &new {
            Some(n) => format!("{}'s sandbox: {list} {n}", a.name),
            None => format!("{}'s sandbox: {list} entry removed", a.name),
        };
        let fx = self.edit_config(&what, move |m, _| {
            let e = obj(obj(obj(m, "sandbox")?, "accounts")?, &a.name)?;
            let l = e.entry(list).or_insert_with(|| json!(now)).as_array_mut().ok_or(format!("{list} isn't a list"))?;
            match (i, new) {
                (Some(i), Some(n)) if i < l.len() => l[i] = json!(n),
                (Some(i), None) if i < l.len() => {
                    l.remove(i);
                }
                (None, Some(n)) if !l.iter().any(|x| x.as_str() == Some(n.as_str())) => l.push(json!(n)),
                (None, Some(n)) => return Err(format!("{n} is already listed")),
                _ => {}
            }
            Ok(())
        });
        if fx.config_changed && i.is_none() {
            self.draft.sb.remove(&(ai, list));
        }
        fx
    }

    // --------------------------------------------------------- account settings ---

    fn set_cc(&mut self, k: usize, how: How) -> SetFx {
        let ai = self.cc_pick;
        if ai >= self.cfg.accounts.len() {
            return SetFx::default();
        }
        let key = &CC_KEYS[k];
        let new: Option<Value> = match (key.kind, how) {
            (_, How::Reset) => None,
            (Ck::Bool { default, invert }, How::Toggle(on)) => {
                let b = on != invert;
                (b != default).then(|| json!(b))
            }
            (Ck::Explicit { .. }, How::Toggle(on)) => Some(json!(on)),
            (Ck::EnvFlag { invert }, How::Toggle(on)) => (on != invert).then(|| json!("1")),
            (Ck::Choice(opts), How::Pick(i)) => match opts.get(i) {
                Some(("", _)) => None,
                Some((v, _)) => Some(json!(v)),
                None => return SetFx::default(),
            },
            (Ck::Model | Ck::Style, How::Pick(i)) => {
                let opts = if matches!(key.kind, Ck::Style) { self.style_opts(ai) } else { self.model_opts(ai, key.path) };
                match opts.get(i).map(String::as_str) {
                    Some(OTHER) => {
                        let cur = self.user_value(ai, key.path).and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
                        self.begin_edit(Act::Cc(k), &cur);
                        return SetFx::default();
                    }
                    Some("default") => None,
                    Some(m) => Some(json!(m)),
                    None => return SetFx::default(),
                }
            }
            (Ck::Effort, How::Pick(i)) => match self.effort_opts(ai).get(i).map(String::as_str) {
                Some("default") => None,
                Some(e) => Some(json!(e)),
                None => return SetFx::default(),
            },
            (Ck::Model | Ck::Style, How::Text(t)) => (!t.is_empty() && t != "default").then(|| json!(t)),
            (Ck::Number { min, .. }, How::Text(t)) => {
                if t.is_empty() {
                    None
                } else {
                    match t.parse::<i64>() {
                        Ok(n) if n >= min => Some(if key.path[0] == "env" { json!(n.to_string()) } else { json!(n) }),
                        _ => return self.fail(format!("{}: a whole number, at least {min}", key.label)),
                    }
                }
            }
            _ => return SetFx::default(),
        };
        let what = format!("{} = {}", key.path.join("."), new.as_ref().map(plain).unwrap_or_else(|| "default".into()));
        self.write_user(ai, key.path, new, &what)
    }

    /// Set (or with None remove) one key of account `ai`'s settings.json.
    fn write_user(&mut self, ai: usize, path: &[&str], v: Option<Value>, what: &str) -> SetFx {
        let Some(a) = self.cfg.accounts.get(ai).cloned() else { return SetFx::default() };
        let dir = self.acct_dir(&a);
        if !dir.is_dir() {
            return self.fail(format!("{} doesn't exist yet: log {} in first.", self.tilde(&dir), a.name));
        }
        let file = dir.join("settings.json");
        let (mut root, orig) = match fs::read_to_string(&file) {
            Ok(s) if s.trim().is_empty() => (json!({}), Some(s)),
            Ok(s) => match serde_json::from_str::<Value>(&s) {
                Ok(v) if v.is_object() => (v, Some(s)),
                _ => return self.fail(format!("{} isn't valid JSON, so nothing was changed. Fix it first (Files → Open).", self.tilde(&file))),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => (json!({}), None),
            Err(e) => return self.fail(format!("can't read {}: {e}", self.tilde(&file))),
        };
        if let Err(e) = set_path(&mut root, path, v) {
            return self.fail(format!("not saved: {e}"));
        }
        let text = pretty(&root, orig.as_deref());
        if !serde_json::from_str::<Value>(&text).is_ok_and(|v| v.is_object()) {
            return self.fail("not saved: the result wouldn't be valid JSON");
        }
        if orig.as_deref() == Some(text.as_str()) {
            self.say(format!("{what}: already so"), COL_DIM);
            return SetFx::default();
        }
        if let Err(e) = self.save(&file, &text) {
            return self.fail(e);
        }
        self.reload();
        let bak = if orig.is_some() { " (previous kept as settings.json.bak)" } else { " (created it)" };
        self.say(format!("Saved {what} in {}{bak}", self.tilde(&file)), COL_OK);
        SetFx { accounts_changed: vec![a.name], ..SetFx::default() }
    }

    // -------------------------------------------------------------------- files ---

    /// The files this page may write: Crud-Code's config.json, and an account's settings.json,
    /// settings.local.json or CLAUDE.md (the last two only by restoring a .bak).
    fn writable(&self, p: &Path) -> bool {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !matches!(name, "config.json" | "settings.json" | "settings.local.json" | "CLAUDE.md") {
            return false;
        }
        p == self.paths.config || self.cfg.accounts.iter().any(|a| p == self.acct_dir(a).join(name))
    }

    /// Back up `path` to `path.bak` and write `text` over it atomically.
    fn save(&self, path: &Path, text: &str) -> Result<(), String> {
        if !self.writable(path) {
            return Err(format!("{}: not a file Crud-Code writes", self.tilde(path)));
        }
        let target = resolve(path);
        if target.exists() {
            fs::copy(&target, bak_of(&target)).map_err(|e| format!("couldn't back up {}: {e}", self.tilde(&target)))?;
        }
        write_atomic(&target, text.as_bytes()).map_err(|e| format!("couldn't write {}: {e}", self.tilde(&target)))
    }

    /// Swap a file with its .bak (after the confirmation).
    fn restore(&mut self, fi: usize) -> SetFx {
        let Some(f) = self.files.get(fi).cloned() else { return SetFx::default() };
        if f.kind == FileKind::Main || !self.writable(&f.path) {
            return self.fail("Crud-Code doesn't write that file.");
        }
        let target = resolve(&f.path);
        let bak = bak_of(&target);
        let old = match fs::read_to_string(&bak) {
            Ok(s) => s,
            Err(e) => return self.fail(format!("can't read {}: {e}", self.tilde(&bak))),
        };
        if matches!(f.kind, FileKind::Config | FileKind::Settings | FileKind::Local) {
            let ok = serde_json::from_str::<Value>(&old)
                .map_err(|e| e.to_string())
                .and_then(|v| if v.is_object() { Ok(v) } else { Err("not an object".into()) })
                .and_then(|v| if f.kind == FileKind::Config { check_config(&v) } else { Ok(()) });
            if let Err(e) = ok {
                return self.fail(format!("{} isn't usable ({e}); nothing changed.", self.tilde(&bak)));
            }
        }
        let cur = fs::read(&target).ok();
        if let Err(e) = write_atomic(&target, old.as_bytes()) {
            return self.fail(format!("couldn't restore {}: {e}", self.tilde(&target)));
        }
        if let Some(cur) = cur
            && let Err(e) = write_atomic(&bak, &cur)
        {
            self.say(format!("Restored, but couldn't keep the replaced version: {e}"), COL_WARN);
        } else {
            self.say(format!("Restored {} from its .bak (the version it replaced is the .bak now).", self.tilde(&target)), COL_OK);
        }
        let mut fx = SetFx::default();
        match f.kind {
            FileKind::Config => {
                self.cfg = Config::load_from(&self.paths.config);
                fx.config_changed = true;
            }
            FileKind::Settings | FileKind::Local => {
                if let Some(a) = f.account.and_then(|a| self.cfg.accounts.get(a)) {
                    fx.accounts_changed.push(a.name.clone());
                }
            }
            _ => {}
        }
        self.reload();
        fx
    }

    // --------------------------------------------------------------------- draw ---

    /// Draw in `area` (the window below the title bar), desktop-style (desk.rs): the sections in a
    /// sidebar, the page's rows grouped into cards (in columns when the window is wide), the
    /// focused row's help and the keys along the bottom.
    /// `map`: the conversation's colours (for code in a file opened here).
    pub fn draw(&mut self, d: &mut Desk, area: Rect, now: Instant, map: &crate::theme::ColourMap) {
        self.hits.clear();
        self.field_at = None;
        self.menu_anchor = None;
        self.pick_anchor = None;
        self.dropdowns.clear();
        self.tracks.clear();
        if self.status.as_ref().is_some_and(|s| now.saturating_duration_since(s.2) > Duration::from_secs(10)) {
            self.status = None;
        }
        let l = d.look;
        if area.w < d.u(340.0) || area.h < d.u(260.0) {
            d.text(area.x + d.u(16.0), area.y + d.u(20.0), "Settings: the window is too small. Esc closes.", BODY, false, l.dim);
            return;
        }
        let rows = self.rows();
        self.clamp_focus(&rows);
        let sec = SECS[self.sec];

        // ---- the sections: a sidebar, or a strip along the top in a narrow window ----
        let side = area.w >= d.u(780.0);
        let (cx0, mut top) = if side {
            let sw = d.u(232.0);
            let sx = area.x + d.u(14.0);
            let mut y = area.y + d.u(20.0);
            d.text(sx + d.u(12.0), y + d.u(14.0), "Settings", BIG, true, l.fg);
            y += d.u(44.0);
            let rh = d.u(40.0);
            for (i, s) in SECS.iter().enumerate() {
                let r = Rect::new(sx, y, sw - d.u(28.0), rh);
                let sel = i == self.sec;
                if sel {
                    d.fill(r, d.u(8.0), l.sel);
                } else if self.hover == Some(Target::Nav(i)) {
                    d.fill(r, d.u(8.0), l.hover);
                }
                if sel && self.nav {
                    d.fill(Rect::new(r.x, r.y + d.u(9.0), d.u(3.0), r.h - d.u(18.0)), d.u(1.5), l.accent);
                }
                d.text(r.x + d.u(14.0), r.cy(), s.name(), BODY, sel, l.fg);
                self.hits.push((r, Target::Nav(i)));
                y += rh + d.u(4.0);
            }
            d.fill(Rect::new(area.x + sw, area.y, d.u(1.0).max(1.0), area.h), 0.0, l.sep);
            (area.x + sw + d.u(32.0), area.y + d.u(22.0))
        } else {
            let mut x = area.x + d.u(16.0);
            let cy = area.y + d.u(26.0);
            // Too many for the width: the strip starts further along, so the chosen one shows.
            let room = area.r() - d.u(16.0) - x;
            let ws: Vec<f32> = SECS.iter().enumerate().map(|(i, s)| d.width(s.short(), BODY, i == self.sec) + d.u(30.0)).collect();
            let mut first = 0;
            while first < self.sec && ws[first..=self.sec].iter().sum::<f32>() > room {
                first += 1;
            }
            for (i, s) in SECS.iter().enumerate().skip(first) {
                let sel = i == self.sec;
                let w = d.width(s.short(), BODY, sel) + d.u(26.0);
                if x + w > area.r() - d.u(16.0) {
                    break;
                }
                let r = Rect::new(x, cy - d.u(16.0), w, d.u(32.0));
                if sel && self.nav {
                    d.focus_ring(r, d.u(16.0), l.bg);
                }
                if sel {
                    d.fill(r, d.u(16.0), l.sel);
                } else if self.hover == Some(Target::Nav(i)) {
                    d.fill(r, d.u(16.0), l.hover);
                }
                d.text(r.x + d.u(13.0), cy, s.short(), BODY, sel, l.fg);
                self.hits.push((r, Target::Nav(i)));
                x = r.r() + d.u(4.0);
            }
            (area.x + d.u(20.0), area.y + d.u(58.0))
        };
        let cx1 = area.r() - d.u(if side { 32.0 } else { 20.0 });

        // ---- a file open in the editor takes the rest ----
        if let Some(f) = self.fe.as_mut() {
            let foot_h = d.u(46.0);
            d.fill(Rect::new(area.x + if side { d.u(232.0) } else { 0.0 }, area.b() - foot_h, area.w, d.u(1.0).max(1.0)), 0.0, l.sep);
            f.draw(d, Rect::new(cx0, top, cx1 - cx0, area.b() - top), now, map);
            return;
        }

        // ---- the page's title and what it's for; Close ----
        let mut title = sec.name().to_string();
        if sec == Sec::Claude {
            title.push_str(&match self.cfg.accounts.get(self.cc_pick) {
                Some(a) => format!(" · {}", a.name),
                None => " · side by side".into(),
            });
        }
        // (A macro open on its own: its name, and Back to the list.)
        let open = self.macro_open.and_then(|i| self.cfg.macros.get(i)).filter(|_| sec == Sec::Macros);
        if let Some(m) = open {
            title.push_str(&format!(" · {}", m.name));
        }
        let th = d.line_h(TITLE);
        let bw = d.button_w("Close");
        let close = Rect::new(cx1 - bw, top + th / 2.0 - d.u(17.0), bw, d.u(34.0));
        d.button(close, "Close", Btn::Normal, self.hover == Some(Target::Close));
        self.hits.push((close, Target::Close));
        let mut title_end = close.x;
        if open.is_some() {
            let bb = d.button_w("Back");
            let back = Rect::new(close.x - d.u(8.0) - bb, close.y, bb, close.h);
            d.button(back, "Back", Btn::Normal, self.hover == Some(Target::Back));
            self.hits.push((back, Target::Back));
            title_end = back.x;
        }
        let t = d.fit(&title, TITLE, true, title_end - cx0 - d.u(16.0));
        d.text(cx0, top + th / 2.0, &t, TITLE, true, l.fg);
        top += th + d.u(4.0);
        let blurb = d.fit(sec.blurb(), BODY, false, cx1 - cx0);
        d.text(cx0, top + d.u(10.0), &blurb, BODY, false, l.dim);
        top += d.u(34.0);

        // ---- the body: the rows' groups as cards, in columns when there's room ----
        let foot_h = d.u(46.0);
        let view = Rect::new(area.x, top, area.w, area.b() - foot_h - top);
        self.view = view;
        let width = cx1 - cx0;
        let gap = d.u(28.0);
        let ncols = if width >= d.u(1500.0) {
            3
        } else if width >= d.u(940.0) {
            2
        } else {
            1
        };
        let colw = if ncols == 1 { width.min(d.u(860.0)) } else { (width - gap * (ncols - 1) as f32) / ncols as f32 };
        let blocks = blocks(&rows);
        let wide_w = if ncols == 1 { colw } else { width };
        let lays: Vec<BlockLay> = blocks.iter().map(|b| self.lay_block(d, &rows, b, if b.wide { wide_w } else { colw })).collect();
        let mut col_y = vec![0.0f32; ncols];
        let mut at: Vec<(f32, f32, f32)> = Vec::new();
        for (b, bl) in blocks.iter().zip(&lays) {
            if b.wide || ncols == 1 {
                let y = col_y.iter().copied().fold(0.0, f32::max);
                at.push((cx0, y, if b.wide { wide_w } else { colw }));
                col_y.iter_mut().for_each(|c| *c = y + bl.h + d.u(26.0));
            } else {
                let c = (0..ncols).min_by(|a, b| col_y[*a].total_cmp(&col_y[*b])).unwrap_or(0);
                at.push((cx0 + c as f32 * (colw + gap), col_y[c], colw));
                col_y[c] += bl.h + d.u(26.0);
            }
        }
        let total = col_y.iter().copied().fold(0.0, f32::max);
        self.page_rows = ((view.h / d.u(54.0)) as i32).max(2);

        // Keep the focused row in view (with its group's title when it's the first).
        let (fr, fw) = self.focus[self.sec];
        let sc = &mut self.scroll[self.sec];
        if self.follow {
            if self.nav {
                *sc = 0.0;
            } else {
                for ((b, bl), (_, by, _)) in blocks.iter().zip(&lays).zip(&at) {
                    if let Some(k) = b.rows.iter().position(|&r| r == fr) {
                        let ry = by + bl.card_y + bl.rows[k].y;
                        let y0 = if k == 0 { *by } else { ry };
                        let y1 = ry + bl.rows[k].h;
                        if y0 < *sc {
                            *sc = y0;
                        }
                        if y1 > *sc + view.h - d.u(8.0) {
                            *sc = y1 - view.h + d.u(8.0);
                        }
                    }
                }
            }
        }
        self.follow = false;
        *sc = sc.clamp(0.0, (total + d.u(24.0) - view.h).max(0.0));
        let scroll = *sc;
        d.clip(Some(view));
        for ((b, bl), (bx, by, bw)) in blocks.iter().zip(&lays).zip(&at) {
            let y = view.y + by - scroll;
            if y > view.b() || y + bl.h < view.y {
                continue;
            }
            let focus = if self.nav { None } else { Some((fr, fw)) };
            self.draw_block(d, &rows, b, bl, *bx, y, *bw, focus, &view);
        }
        d.clip(None);
        d.scrollbar(BarId::Page, Rect::new(view.x, view.y + d.u(4.0), view.w - d.u(2.0), view.h - d.u(8.0)), total + d.u(24.0), view.h, scroll);

        // ---- the dropdown's list, over everything ----
        if let (Some(m), Some(anchor)) = (self.menu.as_ref(), self.menu_anchor)
            && let Some(Widget::Pills { opts, sel, .. }) = rows.get(m.row).and_then(|r| r.widgets.get(m.w))
        {
            let ih = d.u(36.0);
            let pad = d.u(6.0);
            let mut w = anchor.w.max(d.u(180.0));
            for o in opts {
                w = w.max(d.width(o, BODY, false) + d.u(64.0));
            }
            let h = ih * opts.len() as f32 + pad * 2.0;
            let mut y = anchor.b() + d.u(4.0);
            if y + h > area.b() - d.u(8.0) {
                y = (anchor.y - d.u(4.0) - h).max(area.y + d.u(8.0));
            }
            let x = (anchor.r() - w).max(area.x + d.u(8.0));
            let r = Rect::new(x, y, w, h);
            self.hits.push((area, Target::MenuOutside));
            d.shadow(r, d.u(12.0));
            d.frame(r, d.u(12.0), if l.light { 0xffffff } else { mix(l.bg, l.fg, 0.08) }, l.card_line);
            for (i, o) in opts.iter().enumerate() {
                let ir = Rect::new(r.x + pad, r.y + pad + i as f32 * ih, r.w - pad * 2.0, ih);
                if i == m.hi {
                    d.fill(ir, d.u(8.0), l.sel);
                }
                d.text(ir.x + d.u(12.0), ir.cy(), o, BODY, *sel == Some(i), l.fg);
                if *sel == Some(i) {
                    d.text_right(ir.r() - d.u(12.0), ir.cy(), "✓", BODY, true, l.accent);
                }
                self.hits.push((ir, Target::MenuItem(i)));
            }
        }

        // ---- the colour picker, over everything ----
        if self.picker.is_some() {
            self.draw_picker(d, area);
        }

        // ---- the bottom: a message (or the focused row's help), and the keys ----
        let fy = area.b() - foot_h / 2.0;
        d.fill(Rect::new(area.x + if side { d.u(232.0) } else { 0.0 }, area.b() - foot_h, area.w, d.u(1.0).max(1.0)), 0.0, l.sep);
        let keys = self.keys_hint(&rows);
        let kw: f32 = {
            let mut w = 0.0;
            for (k, what) in &keys {
                w += d.width(k, SMALL, true) + d.u(12.0) + d.u(6.0) + d.width(what, SMALL, false) + d.u(18.0);
            }
            w
        };
        let (msg, col) = match &self.status {
            Some((s, c, _)) => (s.clone(), tone(*c, &l)),
            None if self.nav => ("Choose a section with ↑ ↓, then Enter (or click).".to_string(), l.dim),
            None => (rows.get(fr).map(|r| plain_help(&r.help)).unwrap_or_default(), l.dim),
        };
        let kx = (cx1 - kw).max(cx0 + (cx1 - cx0) / 2.0);
        let msg = d.fit(&msg, SMALL, false, kx - cx0 - d.u(16.0));
        d.text(cx0, fy, &msg, SMALL, false, col);
        d.key_hints(kx, fy, &keys, cx1 + d.u(20.0));
    }

    fn keys_hint(&self, rows: &[Row]) -> Vec<(&'static str, &'static str)> {
        if self.picker.is_some() {
            return vec![("← → ↑ ↓", "shade"), ("PgUp PgDn", "hue"), ("#", "type it"), ("Enter", "use it"), ("Esc", "cancel")];
        }
        if self.menu.is_some() {
            return vec![("↑ ↓", "choose"), ("Enter", "pick"), ("Esc", "close")];
        }
        if self.editing.is_some() {
            return vec![("Enter", "keep"), ("Esc", "drop")];
        }
        if self.confirm.is_some() {
            return vec![("Enter", "confirm"), ("Esc", "cancel")];
        }
        if self.nav {
            return vec![("↑ ↓", "section"), ("Enter", "go in"), ("Esc", "close"), ("F1", "all keys")];
        }
        let mut v = match self.focused(rows) {
            Some(Widget::Toggle { .. }) => vec![("Enter", "switch")],
            Some(Widget::Pills { .. }) if self.dropdowns.contains(&self.focus[self.sec]) => vec![("Enter", "open"), ("← →", "choose")],
            Some(Widget::Pills { .. }) => vec![("← →", "choose")],
            Some(Widget::Field { .. }) => vec![("Type", "to edit")],
            Some(Widget::Stepper { .. }) => vec![("← →", "step")],
            Some(Widget::Slider { .. }) => vec![("← →", "adjust"), ("Del", "reset")],
            Some(Widget::Colour { .. }) => vec![("Enter", "pick")],
            _ => vec![("Enter", "press")],
        };
        v.push(("Tab", "next"));
        v.push(("Esc", if SECS[self.sec] == Sec::Macros && self.macro_open.is_some() { "back" } else { "close" }));
        v.push(("F1", "all keys"));
        v
    }

    /// A widget's width on a row (`room`: what a flexible field may take).
    fn widget_w(&self, d: &mut Desk, wd: &Widget, room: f32) -> f32 {
        match wd {
            Widget::Toggle { .. } => d.u(46.0),
            Widget::Pills { opts, .. } => {
                if segmented(d, opts) {
                    opts.iter().map(|o| d.width(o, BODY, true) + d.u(26.0)).sum::<f32>() + d.u(4.0)
                } else {
                    let mut w: f32 = 0.0;
                    for o in opts {
                        w = w.max(d.width(o, BODY, false));
                    }
                    w + d.u(52.0)
                }
            }
            Widget::Field { width, .. } => {
                if *width > 0 {
                    (*width as f32 * d.u(9.0)).clamp(d.u(160.0), d.u(320.0))
                } else {
                    room.clamp(d.u(200.0), d.u(460.0))
                }
            }
            Widget::Button { label, .. } => d.button_w(label),
            Widget::Stepper { .. } => d.u(150.0),
            Widget::Slider { .. } => d.u(320.0),
            Widget::Radio { .. } => room.max(d.u(200.0)),
            Widget::Colour { .. } => d.u(132.0),
        }
    }

    /// Where a row's parts go, for a card `w` wide.
    fn lay_row(&self, d: &mut Desk, r: &Row, w: f32) -> RowLay {
        let pad = d.u(16.0);
        let inner = w - pad * 2.0;
        let gap = d.u(8.0);
        let (sub, sub_col) = row_sub(r);
        let mut lay = RowLay { h: d.u(50.0), stacked: false, ws: Vec::new(), sub, sub_col, y: 0.0 };
        match r.style {
            Style::Card => {
                lay.h = d.u(64.0);
                return lay;
            }
            Style::Info if !r.cols.is_empty() => {
                lay.h = d.u(40.0);
                return lay;
            }
            Style::Info => {
                let lw = d.width(&r.label, BODY, false);
                let vw = d.width(&r.value, BODY, false);
                if !r.label.is_empty() && lw + vw + d.u(32.0) > inner {
                    lay.stacked = true;
                    lay.h = d.u(62.0);
                } else if !lay.sub.is_empty() {
                    lay.h = d.u(58.0);
                }
                return lay;
            }
            _ => {}
        }
        let has_label = !r.label.is_empty();
        if !has_label && matches!(r.widgets.as_slice(), [Widget::Radio { .. }]) {
            lay.h = d.u(50.0);
            lay.ws.push((pad, 0.0, inner));
            return lay;
        }
        let fixed: f32 = r.widgets.iter().filter(|w| !flexible(w)).map(|w| self.widget_w(d, w, 0.0)).sum::<f32>() + gap * r.widgets.len().saturating_sub(1) as f32;
        let label_w = if has_label { d.width(&r.label, BODY, false).max(d.width(&lay.sub, SMALL, false).min(inner * 0.5)).min(inner * 0.55) } else { 0.0 };
        let flex_room = inner - fixed - if has_label { label_w + d.u(24.0) } else { 0.0 };
        let ws: Vec<f32> = r.widgets.iter().map(|w| if flexible(w) { self.widget_w(d, w, flex_room) } else { self.widget_w(d, w, 0.0) }).collect();
        let sum: f32 = ws.iter().sum::<f32>() + gap * ws.len().saturating_sub(1) as f32;
        let line_h = d.u(50.0);
        let wh = d.u(36.0);
        if has_label && label_w + d.u(24.0) + sum <= inner {
            // One line: the label left, the widgets right.
            lay.h = if lay.sub.is_empty() { line_h } else { d.u(60.0) };
            let mut x = inner - sum;
            for w in ws {
                lay.ws.push((pad + x, 0.0, w));
                x += w + gap;
            }
            return lay;
        }
        // The widgets from the left, wrapping; under the label when there's one.
        lay.stacked = has_label;
        let head = if has_label { if lay.sub.is_empty() { d.u(34.0) } else { d.u(52.0) } } else { 0.0 };
        let (mut x, mut line) = (0.0, 0usize);
        for w in ws {
            if x > 0.0 && x + w > inner {
                x = 0.0;
                line += 1;
            }
            lay.ws.push((pad + x, head + line as f32 * (wh + gap), w.min(inner)));
            x += w + gap;
        }
        let lines = line as f32 + 1.0;
        let tail = if !has_label && !lay.sub.is_empty() { d.u(22.0) } else { 0.0 };
        lay.h = head + lines * wh + (lines - 1.0) * gap + d.u(14.0) * 2.0 + tail;
        lay
    }

    fn lay_block(&self, d: &mut Desk, rows: &[Row], b: &Block, w: f32) -> BlockLay {
        let mut y = 0.0;
        let title_h = if b.title.is_some() { d.u(30.0) } else { 0.0 };
        y += title_h;
        let mut desc = Vec::new();
        for &h in &b.desc {
            desc.extend(d.wrap(&rows[h].label, BODY, false, w));
        }
        y += desc.len() as f32 * d.u(21.0) + if desc.is_empty() { 0.0 } else { d.u(8.0) };
        let card_y = y;
        let mut lays = Vec::new();
        for &ri in &b.rows {
            let mut rl = self.lay_row(d, &rows[ri], w);
            rl.y = y - card_y;
            y += rl.h;
            lays.push(rl);
        }
        let card_h = y - card_y;
        let mut foot = Vec::new();
        for &h in &b.foot {
            foot.extend(d.wrap(&rows[h].label, SMALL, false, w));
        }
        if !foot.is_empty() {
            y += d.u(10.0) + foot.len() as f32 * d.u(18.0);
        }
        BlockLay { h: y, card_y, card_h, rows: lays, desc, foot }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_block(&mut self, d: &mut Desk, rows: &[Row], b: &Block, bl: &BlockLay, x: f32, y: f32, w: f32, focus: Option<(usize, usize)>, view: &Rect) {
        let l = d.look;
        let mut ty = y;
        if let Some(t) = &b.title {
            d.text(x + d.u(2.0), ty + d.u(12.0), t, BODY, true, l.accent);
            ty += d.u(30.0);
        }
        for line in &bl.desc {
            d.text(x + d.u(2.0), ty + d.u(10.0), line, BODY, false, l.dim);
            ty += d.u(21.0);
        }
        if bl.card_h > 0.0 {
            let card = Rect::new(x, y + bl.card_y, w, bl.card_h);
            d.card(card);
            for (k, (&ri, rl)) in b.rows.iter().zip(&bl.rows).enumerate() {
                let rr = Rect::new(x, card.y + rl.y, w, rl.h);
                if k > 0 {
                    d.row_line(rr.x, rr.r(), rr.y);
                }
                if rr.b() < view.y || rr.y > view.b() {
                    continue;
                }
                let fw = focus.filter(|f| f.0 == ri).map(|f| f.1);
                self.draw_row(d, &rows[ri], rl, ri, rr, fw, view);
            }
        }
        let mut fy = y + bl.card_y + bl.card_h + d.u(10.0);
        for line in &bl.foot {
            d.text(x + d.u(2.0), fy + d.u(9.0), line, SMALL, false, l.faint);
            fy += d.u(18.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row(&mut self, d: &mut Desk, r: &Row, rl: &RowLay, ri: usize, rr: Rect, focus: Option<usize>, view: &Rect) {
        let l = d.look;
        let pad = d.u(16.0);
        let (x0, x1) = (rr.x + pad, rr.r() - pad);
        let label_col = r.tint.map_or(l.fg, |c| tone(c, &l));
        match r.style {
            Style::Card => {
                // An account's title: its dot and name, its role; how its login stands at the right.
                let c = r.tint.map_or(l.accent, |c| tone(c, &l));
                d.fill(Rect::new(x0, rr.cy() - d.u(13.0), d.u(10.0), d.u(10.0)), d.u(5.0), c);
                d.text(x0 + d.u(20.0), rr.cy() - d.u(8.0), &r.label, BIG, true, l.fg);
                d.text(x0 + d.u(20.0), rr.cy() + d.u(13.0), &r.value, SMALL, false, l.dim);
                if !r.note.is_empty() {
                    d.text_right(x1, rr.cy(), &r.note, BODY, false, r.note_col.map_or(l.dim, |c| tone(c, &l)));
                }
                return;
            }
            Style::Info if !r.cols.is_empty() => {
                // Side by side: the label, then a column per account.
                let lw = (rr.w * 0.36).min(d.u(260.0));
                let label = d.fit(&r.label, BODY, false, lw - d.u(12.0));
                d.text(x0, rr.cy(), &label, BODY, false, l.fg);
                let n = r.cols.len().max(1) as f32;
                let cw = (x1 - x0 - lw) / n;
                for (i, (t, c)) in r.cols.iter().enumerate() {
                    let head = r.label.is_empty();
                    let t = d.fit(t, BODY, head, cw - d.u(10.0));
                    d.text(x0 + lw + i as f32 * cw, rr.cy(), &t, BODY, head, tone(*c, &l));
                }
                return;
            }
            Style::Info => {
                let vc = r.value_col.map_or(l.dim, |c| tone(c, &l));
                if r.label.is_empty() {
                    let v = d.fit_start(&r.value, BODY, false, x1 - x0);
                    d.text(x0, rr.cy(), &v, BODY, false, vc);
                } else if rl.stacked {
                    d.text(x0, rr.y + d.u(20.0), &r.label, BODY, false, label_col);
                    let v = d.fit_start(&r.value, BODY, false, x1 - x0);
                    d.text(x0, rr.y + d.u(42.0), &v, BODY, false, vc);
                } else {
                    let cy = if rl.sub.is_empty() { rr.cy() } else { rr.cy() - d.u(9.0) };
                    let lw = d.text(x0, cy, &r.label, BODY, false, label_col);
                    let v = d.fit_start(&r.value, BODY, false, x1 - x0 - lw - d.u(24.0));
                    d.text_right(x1, cy, &v, BODY, false, vc);
                    if !rl.sub.is_empty() {
                        let s = d.fit(&rl.sub, SMALL, false, x1 - x0);
                        d.text(x0, rr.cy() + d.u(11.0), &s, SMALL, false, tone(rl.sub_col, &l));
                    }
                }
                return;
            }
            _ => {}
        }
        // The label (and the grey line under it), then the widgets.
        let first_w = rl.ws.first().map_or(x1, |w| rr.x + w.0);
        let room = if rl.stacked || r.label.is_empty() { x1 - x0 } else { first_w - x0 - d.u(16.0) };
        if !r.label.is_empty() {
            let (ly, sy) = if rl.stacked {
                (rr.y + d.u(22.0), rr.y + d.u(42.0))
            } else if rl.sub.is_empty() {
                (rr.cy(), 0.0)
            } else {
                (rr.cy() - d.u(9.0), rr.cy() + d.u(11.0))
            };
            let label = d.fit(&r.label, BODY, false, room);
            d.text(x0, ly, &label, BODY, false, label_col);
            if !rl.sub.is_empty() {
                let s = d.fit(&rl.sub, SMALL, false, room);
                d.text(x0, sy, &s, SMALL, false, tone(rl.sub_col, &l));
            }
            // Its example, in a column of its own, while there's room.
            if !r.example.is_empty() && !rl.stacked {
                let lw = d.width(&r.label, BODY, false).max(d.width(&rl.sub, SMALL, false));
                let ex = x0 + (lw + d.u(32.0)).max((x1 - x0) * 0.3);
                if first_w - d.u(24.0) - ex > d.u(140.0) {
                    let t = d.fit(&r.example, BODY, false, first_w - d.u(24.0) - ex);
                    d.text(ex, rr.cy(), &t, BODY, false, crate::desk::mix(l.fg, l.dim, 0.3));
                }
            }
        } else if let (Some(Widget::Radio { label, on, .. }), false) = (r.widgets.first(), rl.sub.is_empty()) {
            // Beside the theme's name.
            let x = x0 + d.u(32.0) + d.width(label, BODY, *on) + d.u(12.0);
            let s = d.fit(&rl.sub, SMALL, false, x1 - x - d.u(110.0));
            d.text(x, rr.cy(), &s, SMALL, false, tone(rl.sub_col, &l));
        } else if !rl.sub.is_empty() {
            let s = d.fit(&rl.sub, SMALL, false, x1 - x0);
            d.text(x0, rr.b() - d.u(20.0), &s, SMALL, false, tone(rl.sub_col, &l));
        }
        let wh = d.u(36.0);
        let base_y = if rl.stacked || (r.label.is_empty() && rl.ws.len() > 1) || (r.label.is_empty() && !matches!(r.widgets.as_slice(), [Widget::Radio { .. }])) {
            rr.y + d.u(14.0)
        } else {
            rr.cy() - wh / 2.0
        };
        for (wi, (wx, wy, ww)) in rl.ws.iter().enumerate() {
            let Some(wd) = r.widgets.get(wi) else { continue };
            let wr = Rect::new(rr.x + wx, base_y + wy, *ww, wh);
            self.draw_widget(d, wd, ri, wi, wr, focus == Some(wi), view);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_widget(&mut self, d: &mut Desk, wd: &Widget, ri: usize, wi: usize, r: Rect, foc: bool, view: &Rect) {
        let l = d.look;
        let hov = |me: &Settings, part: Part| me.hover == Some(Target::W { row: ri, w: wi, part });
        let push = |me: &mut Settings, rect: Rect, part: Part| {
            let c = rect.and(view);
            if c.w > 0.0 && c.h > 0.0 {
                me.hits.push((c, Target::W { row: ri, w: wi, part }));
            }
        };
        let editing = self.editing.as_ref().filter(|e| &e.act == wd.act()).map(|e| (e.ed.text().to_string(), e.ed.cursor()));
        if foc && editing.is_none() {
            let (fr, rad) = match wd {
                Widget::Toggle { .. } => (Rect::new(r.r() - d.u(46.0), r.cy() - d.u(13.0), d.u(46.0), d.u(26.0)), d.u(13.0)),
                Widget::Radio { .. } => (Rect::new(r.x - d.u(8.0), r.y, r.w + d.u(16.0), r.h), d.u(8.0)),
                _ => (r, d.u(8.0)),
            };
            d.focus_ring(fr, rad, l.card);
        }
        match wd {
            Widget::Toggle { on, .. } => {
                let s = d.switch(r.r(), r.cy(), if *on { 1.0 } else { 0.0 }, true);
                push(self, s, Part::Whole);
            }
            Widget::Pills { opts, sel, .. } if segmented(d, opts) => {
                // Linked buttons: the choice is lit.
                let rad = d.u(8.0);
                d.frame(r, rad, l.card, l.card_line);
                let mut x = r.x + d.u(2.0);
                for (i, o) in opts.iter().enumerate() {
                    let ow = d.width(o, BODY, true) + d.u(26.0);
                    let or = Rect::new(x, r.y + d.u(2.0), ow, r.h - d.u(4.0));
                    let lit = *sel == Some(i);
                    if lit {
                        d.fill(or, d.u(6.0), l.accent);
                    } else if hov(self, Part::Opt(i)) {
                        d.fill(or, d.u(6.0), l.hover);
                    }
                    let tw = d.width(o, BODY, lit);
                    d.text(or.x + (or.w - tw) / 2.0, or.cy(), o, BODY, lit, if lit { l.on_accent } else { l.fg });
                    push(self, or, Part::Opt(i));
                    x += ow;
                }
            }
            Widget::Pills { opts, sel, .. } => {
                // A dropdown: the value and ▾; a click opens the list.
                let rad = d.u(8.0);
                let hot = hov(self, Part::Menu) || self.menu.as_ref().is_some_and(|m| m.row == ri && m.w == wi);
                d.frame(r, rad, if hot { l.hover } else { l.card }, l.card_line);
                let v = sel.and_then(|i| opts.get(i)).map_or("—", String::as_str);
                let v = d.fit(v, BODY, false, r.w - d.u(44.0));
                d.text(r.x + d.u(12.0), r.cy(), &v, BODY, false, l.fg);
                d.chevron_down(r.r() - d.u(18.0), r.cy(), l.fg);
                if self.menu.as_ref().is_some_and(|m| m.row == ri && m.w == wi) {
                    self.menu_anchor = Some(r);
                }
                self.dropdowns.push((ri, wi));
                push(self, r, Part::Menu);
            }
            Widget::Field { value, placeholder, .. } => {
                match &editing {
                    Some((t, cur)) => {
                        let chars = t[..*cur].chars().count();
                        d.field(r, t, placeholder, true, Some(chars));
                        self.note_field(d, r, t);
                    }
                    None => {
                        d.field(r, value, placeholder, false, None);
                    }
                }
                push(self, r, Part::Whole);
            }
            Widget::Button { label, tone: t, .. } => {
                let kind = match t {
                    Tone::Normal => Btn::Normal,
                    Tone::Primary => Btn::Suggested,
                    Tone::Danger => Btn::Danger,
                };
                d.button(r, label, kind, hov(self, Part::Whole) || foc);
                push(self, r, Part::Whole);
            }
            Widget::Stepper { value, .. } => {
                let bw = d.u(36.0);
                let minus = Rect::new(r.x, r.y, bw, r.h);
                let plus = Rect::new(r.r() - bw, r.y, bw, r.h);
                let mid = Rect::new(minus.r() + d.u(4.0), r.y, r.w - 2.0 * bw - d.u(8.0), r.h);
                d.button(minus, "−", Btn::Normal, hov(self, Part::Prev));
                d.button(plus, "+", Btn::Normal, hov(self, Part::Next));
                match &editing {
                    Some((t, cur)) => {
                        let chars = t[..*cur].chars().count();
                        d.field(mid, t, "", true, Some(chars));
                        self.note_field(d, mid, t);
                    }
                    None => {
                        let tw = d.width(value, BODY, true);
                        d.text(mid.x + (mid.w - tw) / 2.0, mid.cy(), value, BODY, true, l.fg);
                    }
                }
                push(self, minus, Part::Prev);
                push(self, plus, Part::Next);
                push(self, mid, Part::Whole);
            }
            Widget::Slider { value, min, max, unit, .. } => {
                // A track with the part up to the knob lit, and the value at the right.
                let v = self.slide.filter(|s| s.0 == ri && s.1 == wi).map_or(*value, |s| s.2);
                let label = format!("{v}{unit}");
                let lw = d.width(&format!("{max}{unit}"), BODY, false) + d.u(14.0);
                let kr = d.u(10.0);
                let (x0, x1) = (r.x + kr, r.r() - lw - kr);
                let f = if max > min { (v - min) as f32 / (max - min) as f32 } else { 1.0 };
                let kx = x0 + (x1 - x0) * f.clamp(0.0, 1.0);
                let th = d.u(4.0);
                d.fill(Rect::new(x0, r.cy() - th / 2.0, x1 - x0, th), th / 2.0, l.switch_off);
                d.fill(Rect::new(x0, r.cy() - th / 2.0, kx - x0, th), th / 2.0, l.accent);
                let held = self.slide.is_some_and(|s| s.0 == ri && s.1 == wi);
                let k = if held || hov(self, Part::Whole) { kr + d.u(1.0) } else { kr };
                d.fill(Rect::new(kx - k, r.cy() - k + d.u(1.0), k * 2.0, k * 2.0), k, mix(l.bg, 0x000000, 0.35));
                d.fill(Rect::new(kx - k, r.cy() - k, k * 2.0, k * 2.0), k, 0xffffff);
                d.text_right(r.r(), r.cy(), &label, BODY, false, l.fg);
                self.tracks.push(((ri, wi), x0, x1, *min, *max));
                push(self, Rect::new(r.x, r.y, r.w - lw, r.h), Part::Whole);
            }
            Widget::Radio { label, on, swatch, .. } => {
                // A check row: the radio, the name, and the theme's colours.
                let hot = hov(self, Part::Whole);
                let row = Rect::new(r.x - d.u(8.0), r.y, r.w + d.u(16.0), r.h);
                if hot {
                    d.fill(row, d.u(8.0), l.hover);
                }
                let cy = r.cy();
                let rad = d.u(10.0);
                d.fill(Rect::new(r.x, cy - rad, rad * 2.0, rad * 2.0), rad, if *on { l.accent } else { l.field_line });
                d.fill(Rect::new(r.x + d.u(2.0), cy - rad + d.u(2.0), rad * 2.0 - d.u(4.0), rad * 2.0 - d.u(4.0)), rad - d.u(2.0), l.card);
                if *on {
                    d.fill(Rect::new(r.x + d.u(5.0), cy - rad + d.u(5.0), rad * 2.0 - d.u(10.0), rad * 2.0 - d.u(10.0)), rad, l.accent);
                }
                d.text(r.x + rad * 2.0 + d.u(12.0), cy, label, BODY, *on, l.fg);
                let sw = d.u(22.0);
                let mut sx = r.r() - 3.0 * (sw + d.u(6.0));
                for c in swatch {
                    let s = Rect::new(sx, cy - sw / 2.0, sw, sw);
                    d.frame(s, sw / 2.0, *c, l.card_line);
                    sx += sw + d.u(6.0);
                }
                push(self, row, Part::Whole);
            }
            Widget::Colour { value, act } => {
                // Its swatch and hex (the picker's colour while it's open on it).
                let open = self.picker.as_ref().filter(|p| Act::Colour(p.pick) == *act);
                if open.is_some() {
                    self.pick_anchor = Some(r);
                }
                let c = open.map_or(*value, |p| p.col);
                d.frame(r, d.u(8.0), if hov(self, Part::Whole) || open.is_some() { l.hover } else { l.card }, l.card_line);
                let s = d.u(22.0);
                d.frame(Rect::new(r.x + d.u(7.0), r.cy() - s / 2.0, s, s), d.u(6.0), c, l.card_line);
                d.text(r.x + d.u(7.0) + s + d.u(10.0), r.cy(), &crate::theme::hex(c), BODY, false, l.fg);
                push(self, r, Part::Whole);
            }
        }
    }

    /// Where the field being edited is, for clicks that move its cursor: each char boundary's x.
    fn note_field(&mut self, d: &mut Desk, r: Rect, text: &str) {
        let x0 = r.x + d.u(12.0);
        if d.width(text, BODY, false) > r.w - d.u(24.0) {
            self.field_at = Some((r, Vec::new()));
            return;
        }
        let mut v = vec![(0usize, x0)];
        let mut x = x0;
        for (i, ch) in text.char_indices() {
            x += d.width(ch.encode_utf8(&mut [0; 4]), BODY, false);
            v.push((i + ch.len_utf8(), x));
        }
        self.field_at = Some((r, v));
    }
}

// -------------------------------------------------------------------------- layout ---

/// A group of rows drawn as one card: its title, the hints under the title (description), the
/// rows, the hints after them (footnotes). `wide`: spans the columns (a page's picker on top).
struct Block {
    title: Option<String>,
    desc: Vec<usize>,
    rows: Vec<usize>,
    foot: Vec<usize>,
    wide: bool,
}

struct RowLay {
    h: f32,
    /// The label on its own line, the widgets under it.
    stacked: bool,
    /// Each widget: (x from the row's left, y from the widgets' first line, width).
    ws: Vec<(f32, f32, f32)>,
    /// The grey line under the label: where a value comes from, a state, a question.
    sub: String,
    sub_col: u32,
    /// From the card's top.
    y: f32,
}

struct BlockLay {
    h: f32,
    card_y: f32,
    card_h: f32,
    rows: Vec<RowLay>,
    desc: Vec<String>,
    foot: Vec<String>,
}

/// The page's rows as cards: a heading starts one, a gap ends it, hints are its description
/// (before its rows) or footnotes (after).
fn blocks(rows: &[Row]) -> Vec<Block> {
    let mut v: Vec<Block> = Vec::new();
    let mut open = false;
    for (i, r) in rows.iter().enumerate() {
        match r.style {
            Style::Heading => {
                v.push(Block { title: Some(r.label.clone()), desc: Vec::new(), rows: Vec::new(), foot: Vec::new(), wide: false });
                open = true;
            }
            Style::Gap => open = false,
            Style::Hint => match v.last_mut() {
                Some(b) if open && b.rows.is_empty() => b.desc.push(i),
                Some(b) if open || !b.rows.is_empty() => b.foot.push(i),
                _ => v.push(Block { title: None, desc: vec![i], rows: Vec::new(), foot: Vec::new(), wide: false }),
            },
            _ => {
                if !open {
                    v.push(Block { title: None, desc: Vec::new(), rows: Vec::new(), foot: Vec::new(), wide: false });
                    open = true;
                }
                if let Some(b) = v.last_mut() {
                    // A hint already under the rows means a new card for these.
                    if !b.foot.is_empty() {
                        v.push(Block { title: None, desc: Vec::new(), rows: vec![i], foot: Vec::new(), wide: false });
                    } else {
                        b.rows.push(i);
                    }
                }
            }
        }
    }
    // The page's own picker (an untitled first card holding a choice of account) spans the
    // columns, and so does a side-by-side table.
    if let Some(b) = v.first_mut()
        && b.title.is_none()
        && b.rows.iter().any(|&i| rows[i].widgets.iter().any(|w| matches!(w.act(), Act::CcAccount | Act::DefaultAccount)))
    {
        b.wide = true;
    }
    // A side-by-side table spans them, and so do rows with an example between label and switch,
    // and macros (a step's line on one line).
    let macro_row = |r: &Row| r.widgets.iter().any(|w| matches!(w.act(), Act::MacroName(_) | Act::MacroEdit(_) | Act::StepKind(..) | Act::StepAdd(_) | Act::NewMacro));
    for b in &mut v {
        if b.rows.iter().any(|&i| !rows[i].cols.is_empty() || !rows[i].example.is_empty() || macro_row(&rows[i])) {
            b.wide = true;
        }
    }
    v
}

/// A field that takes what's left of its line.
fn flexible(w: &Widget) -> bool {
    matches!(w, Widget::Field { width: 0, .. } | Widget::Radio { .. })
}

/// Few, short choices are linked buttons; others a dropdown.
fn segmented(d: &mut Desk, opts: &[String]) -> bool {
    opts.len() <= 4 && opts.iter().map(|o| d.width(o, BODY, true) + d.u(26.0)).sum::<f32>() <= d.u(380.0)
}

/// A row's grey line: its value and note, in words.
fn row_sub(r: &Row) -> (String, u32) {
    let mut parts: Vec<String> = Vec::new();
    if matches!(r.style, Style::Control) && !r.value.is_empty() {
        parts.push(r.value.clone());
    }
    if !r.note.is_empty() {
        parts.push(r.note.clone());
    }
    (parts.join(" · "), r.note_col.filter(|_| !r.note.is_empty()).unwrap_or(COL_DIM))
}

/// Crud-Code's grid colours, in the page's theme.
fn tone(c: u32, l: &Look) -> u32 {
    match c {
        COL_ERR => l.err,
        COL_WARN => l.warn,
        COL_OK => l.ok,
        COL_WORK => l.work,
        COL_BRAND => l.accent,
        COL_OV_ITEM => l.fg,
        _ => l.dim,
    }
}

/// A row's help without the key it's about in front ("model: the default…" → "The default…").
fn plain_help(h: &str) -> String {
    match h.split_once(": ") {
        Some((k, rest)) if !k.contains(' ') && (k.contains('.') || k.chars().any(|c| c.is_ascii_uppercase()) || k.chars().all(|c| c.is_ascii_lowercase() || c == '_')) => {
            let mut c = rest.chars();
            match c.next() {
                Some(f) => format!("{}{}  ({k})", f.to_uppercase(), c.as_str()),
                None => h.to_string(),
            }
        }
        _ => h.to_string(),
    }
}

// ------------------------------------------------------------------------- helpers ---

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn fmt_size(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1 << 20) as f64)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn fmt_pt(v: f32) -> String {
    if v.fract() == 0.0 { format!("{v:.0} pt") } else { format!("{v:.1} pt") }
}

/// A JSON value as plain text (strings without quotes).
fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn env_truthy(v: &Value) -> bool {
    match v {
        Value::String(s) => !matches!(s.trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "no" | "off"),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => false,
    }
}

/// A key's value as the page shows it ("default" when absent).
/// The output styles in `dir`: each .md file's `name:` (in its front matter), or its file name.
fn own_styles(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .filter_map(|p| {
            let text = fs::read_to_string(&p).unwrap_or_default();
            let front = text.strip_prefix("---").and_then(|t| t.split("\n---").next()).unwrap_or("");
            let named = front.lines().find_map(|l| l.trim().strip_prefix("name:")).map(|n| n.trim().trim_matches(['"', '\'']).to_string()).filter(|n| !n.is_empty());
            named.or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

fn fmt_val(key: &CcKey, v: Option<&Value>) -> String {
    match key.kind {
        Ck::Bool { default, invert } => if v.and_then(Value::as_bool).unwrap_or(default) != invert { "on" } else { "off" }.into(),
        Ck::Explicit { default } => if v.and_then(Value::as_bool).unwrap_or(default) { "on" } else { "off" }.into(),
        Ck::EnvFlag { invert } => if v.is_some_and(env_truthy) != invert { "on" } else { "off" }.into(),
        Ck::Choice(opts) => {
            let cur = v.and_then(Value::as_str).unwrap_or("");
            match opts.iter().find(|(o, _)| *o == cur || (o.is_empty() && matches!(cur, "default" | "manual"))) {
                Some((o, l)) if o.is_empty() && *l != "default" => format!("{l} (default)"),
                Some((_, l)) => l.to_string(),
                None => cur.to_string(),
            }
        }
        _ => v.map(plain).filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into()),
    }
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r', '\t'], " ")
}

fn get_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, k| cur.get(*k))
}

fn rank(s: &str) -> u8 {
    match s {
        "userSettings" => 1,
        "projectSettings" => 2,
        "localSettings" => 3,
        "flagSettings" => 4,
        "policySettings" => 5,
        _ => 0,
    }
}

/// A settings source, in words.
fn source_word(s: &str) -> &str {
    match s {
        "userSettings" => "this account's settings.json",
        "projectSettings" => "the project's .claude/settings.json",
        "localSettings" => "the project's settings.local.json",
        "flagSettings" => "a command-line flag",
        "policySettings" => "your organisation's policy",
        other => other.strip_suffix("Settings").unwrap_or(other),
    }
}

/// Where the value in force comes from, for the line under a key: this account's file, a source
/// that overrides it (the project, a flag, policy), or the default. `file_has`: the account's
/// settings.json sets it (read fresh, so it's right even before the engine re-reads the file).
fn origin_note(detail: Option<&Value>, path: &[&str], file_has: bool, fmt: impl Fn(&Value) -> String) -> (String, u32) {
    const MINE: &str = "Set in settings.json";
    const DEFAULT: &str = "Default";
    let Some(d) = detail else {
        return if file_has { (MINE.into(), COL_DIM) } else { (DEFAULT.into(), COL_HINT) };
    };
    let mut set: Vec<String> = d
        .get("sources")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|s| s.get("settings").and_then(|st| get_path(st, path)).is_some())
                .filter_map(|s| s.get("source").and_then(Value::as_str).map(String::from))
                .filter(|s| s != "userSettings")
                .collect()
        })
        .unwrap_or_default();
    set.sort_by_key(|s| rank(s));
    let eff = d.get("effective").and_then(|e| get_path(e, path));
    let val = eff.map(&fmt).unwrap_or_else(|| "?".into());
    match set.last() {
        Some(top) if rank(top) > 1 => {
            let col = if top == "policySettings" { COL_ERR } else { COL_WARN };
            let who = source_word(top);
            if file_has { (format!("Overridden by {who}: {val}"), col) } else { (format!("Set by {who}: {val}"), col) }
        }
        _ if file_has => (MINE.into(), COL_DIM),
        Some(other) => (format!("Set by {}: {val}", source_word(other)), COL_DIM),
        None => (DEFAULT.into(), COL_HINT),
    }
}

fn read_user(dir: &Path) -> UserFile {
    if !dir.is_dir() {
        return UserFile::NoDir;
    }
    match fs::read_to_string(dir.join("settings.json")) {
        Err(e) if e.kind() == ErrorKind::NotFound => UserFile::Missing,
        Err(e) => UserFile::Bad(format!("unreadable ({e})")),
        Ok(s) if s.trim().is_empty() => UserFile::Ok(json!({})),
        Ok(s) => match serde_json::from_str::<Value>(&s) {
            Ok(v) if v.is_object() => UserFile::Ok(v),
            Ok(_) => UserFile::Bad("not a JSON object".into()),
            Err(e) => UserFile::Bad(format!("not valid JSON (line {})", e.line())),
        },
    }
}

/// Set (Some) or remove (None) the value at `path`, creating parent objects as needed and
/// keeping every other key where it was. A parent left empty by a removal goes too.
fn set_path(root: &mut Value, path: &[&str], v: Option<Value>) -> Result<(), String> {
    let Some((last, parents)) = path.split_last() else { return Err("no key".into()) };
    match v {
        Some(v) => {
            let mut cur = root;
            for p in parents {
                let o = cur.as_object_mut().ok_or_else(|| format!("{} isn't an object", path.join(".")))?;
                cur = o.entry(p.to_string()).or_insert_with(|| json!({}));
            }
            cur.as_object_mut().ok_or_else(|| format!("{} isn't an object", parents.join(".")))?.insert(last.to_string(), v);
        }
        None => {
            remove_path(root, path);
        }
    }
    Ok(())
}

/// True if something was removed.
fn remove_path(cur: &mut Value, path: &[&str]) -> bool {
    let Some(o) = cur.as_object_mut() else { return false };
    if path.len() == 1 {
        return o.shift_remove(path[0]).is_some();
    }
    let Some(child) = o.get_mut(path[0]) else { return false };
    let removed = remove_path(child, &path[1..]);
    if removed && child.as_object().is_some_and(Map::is_empty) {
        o.shift_remove(path[0]);
    }
    removed
}

/// Two-space JSON (Claude Code's own format), ending in a newline when the original did.
fn pretty(v: &Value, orig: Option<&str>) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".into());
    if orig.is_none_or(|o| o.ends_with('\n')) {
        s.push('\n');
    }
    s
}

/// `m[key]` as an object, created if absent.
fn obj<'a>(m: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Map<String, Value>, String> {
    m.entry(key).or_insert_with(|| json!({})).as_object_mut().ok_or_else(|| format!("{key} in config.json isn't an object"))
}

/// The config's `accounts`, seeded from the accounts in effect if the file has none (so writing
/// any one key never drops the defaults the app was running on).
fn accounts_obj<'a>(m: &'a mut Map<String, Value>, cfg: &Config, home: &Path) -> Result<&'a mut Map<String, Value>, String> {
    if !m.contains_key("accounts") {
        m.insert("accounts".into(), seed_accounts(cfg, home));
    }
    obj(m, "accounts")
}

fn seed_accounts(cfg: &Config, home: &Path) -> Value {
    let mut accounts = Map::new();
    for a in &cfg.accounts {
        let dir = a.config_dir.as_ref().map(|d| match d.strip_prefix(home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => d.display().to_string(),
        });
        accounts.insert(a.name.clone(), json!({ "config_dir": dir, "role": if a.work { "work" } else { "personal" } }));
    }
    Value::Object(accounts)
}

/// A config.json for a first write: the configuration Crud-Code is running on, spelled out.
fn seed_config(cfg: &Config, home: &Path) -> Value {
    json!({ "default_account": cfg.default_account, "accounts": seed_accounts(cfg, home) })
}

/// The shape config.rs reads; a file that fails this would load as the defaults.
/// A built-in tool's name on its switch, what it gives, and a few words that would have Claude
/// use it.
pub(crate) fn tool_about(name: &str) -> (&'static str, &'static str, &'static str) {
    match name {
        "show_files" => {
            ("Files and folders", "files and folders shown in the conversation as a small browser, with thumbnails of pictures, PDFs, documents and videos.", "show me what's in ~/Downloads")
        }
        "show_git" => ("Git history", "a repository's commits, or its changes not committed yet, on Crud-Code's git page.", "what changed here this week?"),
        "show_github" => {
            ("GitHub", "a GitHub profile or repository: its figures, languages, recent commits and workflow runs, through gh as the tab's own login.", "how is this repo doing on GitHub?")
        }
        "show_table" => ("Tables", "rows, or a CSV or TSV file, as a sortable table that copies formatted into mail, Teams or a document.", "compare these hosts in a table"),
        "show_report" => ("Reports", "a long piece of work summed up: its parts as bars that open, with tables, lists and progress.", "sum up what you did overnight"),
        "show_tree" => ("Trees", "a hierarchy drawn instead of typed with ├─ and └─: names as pills, notes in a column, parts that fold.", "show this crate's APIs as a tree"),
        "show_diagram" => {
            ("Diagrams", "boxes and the links between them drawn instead of typed with characters: a program's layers, a network, what talks to what.", "draw this system's architecture")
        }
        "show_problems" => ("Problems", "a build's, a check's or a test run's problems read from its log, and PowerShell scripts checked without running them.", "build it and show me what's wrong"),
        "show_sanitizer" => ("Sanitizer logs", "AddressSanitizer, ThreadSanitizer, UBSan and Valgrind findings, each problem once, with its stacks.", "run the tests under ASan"),
        "show_profile" => ("CPU profiles", "a perf recording or folded stacks as a flame graph, with the hottest functions.", "profile it and show me where the time goes"),
        "show_bench" => ("Benchmarks", "a benchmark run's results: each one's time and spread, and against an earlier run what got faster or slower beyond the noise.", "benchmark it against main"),
        "show_processes" => ("Processes", "running processes or threads, live: CPU, memory, threads and scheduling.", "what's using my CPU?"),
        "show_packages" => (
            "Packages",
            "this Arch system's packages answered here: updates, orphans, why a package is installed, its libraries, files and history, searches, owners, a built package or PKGBUILD checked.",
            "which packages are orphans?",
        ),
        "show_system" => ("System", "this computer's state answered here: uptime, memory, disks and what could go from them, failed services, the journal's errors.", "why is my disk full?"),
        "show_network" => ("Network", "addresses, the route out, what's listening and connected, and a domain's records, mail settings and certificate.", "what ports are open?"),
        "show_json" => ("JSON", "a JSON file's shape: its keys as a tree with types and sizes, and which keys a list's objects have.", "what's in this JSON file?"),
        "local_docs" => (
            "Local docs",
            "man pages, C and C++ declarations from the installed headers (or the running kernel's), and PowerShell help, looked up here before Claude goes online: for the versions installed.",
            "what does O_NONBLOCK do here?",
        ),
        "lookup" => (
            "Project memory",
            "a map of the project's code kept on this computer as files change: Claude finds several definitions in one call, and gets its bearings at the start and after each compaction.",
            "where is Session::mcp?",
        ),
        "crud_code" => ("Crud-Code itself", "what Crud-Code can do, and how it stands: accounts, this tab, the other computers and why one won't connect.", "why won't my other computer connect?"),
        "ask_scratch" => ("Scratch tabs", "a task handed to a new scratch tab you can watch and steer, its answer back here, instead of a sub-agent.", "research this in a scratch tab"),
        "ask_tab" => (
            "Other tabs",
            "a task or a question handed to another open tab of the account, here or on another computer, with files copied over; its answer back here.",
            "give this log to my teams tab",
        ),
        "crud_edit" => (
            "Crud-Edit",
            "Crud-Edit's tools, where it's installed: Claude opens, reads, marks up, fills and saves PDFs in its window; a sandboxed tab only those in its sandbox.",
            "fill in this form in Crud-Edit",
        ),
        _ => ("", "", ""),
    }
}

pub(crate) fn check_config(v: &Value) -> Result<(), String> {
    let m = v.as_object().ok_or("not an object")?;
    let is = |k: &str, ok: fn(&Value) -> bool| -> Result<(), String> { if m.get(k).is_none_or(|x| x.is_null() || ok(x)) { Ok(()) } else { Err(format!("{k} has the wrong type")) } };
    is("claude_bin", Value::is_string)?;
    is("default_account", Value::is_string)?;
    is("theme", Value::is_string)?;
    is("font_size", Value::is_number)?;
    is("zoom", |v| v.as_u64().is_some_and(|z| (u64::from(config::ZOOM.0)..=u64::from(config::ZOOM.1)).contains(&z)))?;
    is("window_size", |v| v.as_array().is_some_and(|a| a.len() == 2 && a.iter().all(Value::is_u64)))?;
    is("graphics", |v| v.as_str().is_some_and(|s| config::Graphics::parse(s).is_some()))?;
    is("reverse_scroll", Value::is_boolean)?;
    is("notifications", Value::is_boolean)?;
    is("keep_awake", Value::is_boolean)?;
    is("auto_continue", Value::is_boolean)?;
    is("session_names", Value::is_boolean)?;
    is("agent_views", Value::is_boolean)?;
    is("command_arrows", Value::is_boolean)?;
    is("fold_commands", Value::is_boolean)?;
    is("sessions_tab", Value::is_boolean)?;
    is("page_opens_on", |v| matches!(v.as_str(), Some("folders" | "sessions")))?;
    is("tools", |t| t.as_object().is_some_and(|t| t.values().all(Value::is_boolean)))?;
    // One's own colours: hex, #rrggbb (or #rgb).
    let colours: fn(&Value) -> bool = |x| x.as_object().is_some_and(|o| o.values().all(|c| c.as_str().is_some_and(|c| crate::theme::parse_hex(c).is_some())));
    is("custom_theme", colours)?;
    is("text_colours_custom_dark", colours)?;
    is("text_colours_custom_light", colours)?;
    is("folders", |f| f.as_object().is_some_and(|f| f.values().all(Value::is_string)))?;
    is("extra_usage", |e| e.as_object().is_some_and(|e| e.values().all(Value::is_boolean)))?;
    is("macros", |m| m.as_array().is_some_and(|m| m.iter().all(|x| x.get("name").is_some_and(Value::is_string))))?;
    is("accounts", |a| {
        a.as_object().is_some_and(|a| {
            !a.is_empty()
                && a.values().all(|x| x.as_object().is_some_and(|x| x.get("config_dir").is_none_or(|d| d.is_null() || d.is_string()) && x.get("role").is_none_or(|r| r.is_null() || r.is_string())))
        })
    })?;
    is("handoff", |h| {
        h.as_object().is_some_and(|h| {
            ["enabled", "approve_out", "approve_back"].iter().all(|k| h.get(*k).is_none_or(|x| x.is_null() || x.is_boolean())) && h.get("returns").is_none_or(|r| r.is_null() || r.is_string())
        })
    })?;
    fn strings(x: Option<&Value>) -> bool {
        x.is_none_or(|x| x.is_null() || x.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
    }
    fn flag(x: Option<&Value>) -> bool {
        x.is_none_or(|x| x.is_null() || x.is_boolean())
    }
    fn grant(x: Option<&Value>) -> bool {
        x.is_none_or(|x| x.is_null() || x.as_str().is_some_and(|g| Grant::parse(g).is_some()))
    }
    is("sandbox", |s| {
        s.as_object().is_some_and(|s| {
            ["work", "personal_hides_work", "sign_commits"].iter().all(|k| flag(s.get(*k)))
                && ["allow", "allow_ro"].iter().all(|k| strings(s.get(*k)))
                && ["links", "windows"].iter().all(|k| grant(s.get(*k)))
                && s.get("accounts").is_none_or(|a| {
                    a.as_object().is_some_and(|a| {
                        a.values().all(|e| {
                            e.as_object().is_some_and(|e| {
                                e.get("mode").is_none_or(|m| m.as_str().is_some_and(|m| SandboxMode::parse(m).is_some()))
                                    && ["allow", "allow_ro", "hide"].iter().all(|k| strings(e.get(*k)))
                                    && flag(e.get("sign_commits"))
                                    && ["links", "windows"].iter().all(|k| grant(e.get(*k)))
                            })
                        })
                    })
                })
        })
    })?;
    Ok(())
}

/// Normalise a path's spelling (no `.`, no trailing slash) without touching the disk.
fn clean(p: &Path) -> PathBuf {
    p.components().collect()
}

/// Account `account`'s `key` ("links", "windows") in config.json at `path`, as a tab's
/// "always" answer sets it: checked as Settings checks it, the old file kept as config.json.bak.
pub fn set_grant(path: &Path, cfg: &Config, account: &str, key: &str, g: Grant) -> Result<(), String> {
    let (mut root, orig) = match fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<Value>(&s) {
            Ok(v) if v.is_object() => (v, Some(s)),
            _ => return Err("config.json isn't valid JSON".into()),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => (seed_config(cfg, &config::home()), None),
        Err(e) => return Err(e.to_string()),
    };
    let m = root.as_object_mut().ok_or("config.json isn't an object")?;
    obj(obj(obj(m, "sandbox")?, "accounts")?, account)?.insert(key.into(), json!(g.key()));
    let text = pretty(&root, orig.as_deref());
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string()).and_then(|v| check_config(&v))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let target = resolve(path);
    if target.exists() {
        fs::copy(&target, bak_of(&target)).map_err(|e| e.to_string())?;
    }
    write_atomic(&target, text.as_bytes()).map_err(|e| e.to_string())
}

pub(crate) fn bak_of(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

/// A symlinked file is written where it points (a dotfiles checkout keeps its link).
pub(crate) fn resolve(p: &Path) -> PathBuf {
    match fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()),
        _ => p.to_path_buf(),
    }
}

/// Write via a temp file in the same folder, renamed over the target; the target's permissions
/// carry over.
pub(crate) fn write_atomic(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = target.parent().ok_or_else(|| std::io::Error::other("no parent folder"))?;
    let name = target.file_name().ok_or_else(|| std::io::Error::other("no file name"))?.to_string_lossy().into_owned();
    let tmp = dir.join(format!(".{name}.crud-code-{}.tmp", std::process::id()));
    let perms = fs::metadata(target).ok().map(|m| m.permissions());
    let _ = fs::remove_file(&tmp);
    let res = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        if let Some(p) = &perms {
            f.set_permissions(p.clone())?;
        }
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

// -------------------------------------------------------------------- claude auth ---

fn parse_auth(s: &str) -> Result<Auth, String> {
    let s = &s[s.find('{').unwrap_or(0)..];
    let v: Value = serde_json::from_str(s.trim()).map_err(|_| "unexpected answer from claude auth status".to_string())?;
    let st = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Ok(Auth {
        logged_in: v.get("loggedIn").and_then(Value::as_bool).unwrap_or(false),
        method: st("authMethod").replace("none", ""),
        plan: st("subscriptionType"),
        email: st("email"),
        org: st("orgName"),
    })
}

/// `claude auth status --json` for an account (CLAUDE_CONFIG_DIR only when it has one, and none
/// of the variables that would override its stored login).
fn run_auth_status(bin: &str, dir: Option<&Path>) -> Result<Auth, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "status", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    for k in SCRUBBED_ENV {
        cmd.env_remove(k);
    }
    match dir {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    crate::platform::die_with_parent(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("can't run {bin} ({e})"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("no answer from claude auth status".into());
            }
        }
    }
    let mut out = String::new();
    if let Some(mut so) = child.stdout.take() {
        let _ = so.read_to_string(&mut out);
    }
    parse_auth(&out)
}

use crate::platform::find_terminal;

/// "1400 × 900", "1400x900", "1400 900" → (1400, 900).
fn parse_size(t: &str) -> Option<(u32, u32)> {
    let nums: Vec<u32> = t.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<Vec<_>>>()?;
    (nums.len() == 2).then(|| (nums[0], nums[1]))
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The shell line a login terminal runs: this account's config folder (or none, for the default
/// one), no variables that would override the stored login, then `claude auth <what>`.
fn auth_script(bin: &str, dir: Option<&Path>, what: &str, name: &str) -> String {
    let mut s = format!("unset {};", SCRUBBED_ENV.join(" "));
    match dir {
        Some(d) => s.push_str(&format!(" export CLAUDE_CONFIG_DIR={};", sh_quote(&d.to_string_lossy()))),
        None => s.push_str(" unset CLAUDE_CONFIG_DIR;"),
    }
    s.push_str(&format!(
        " echo {}; echo; {} auth {what}; echo; printf '%s' {}; read _",
        sh_quote(&format!("Crud-Code: {what} for the {name} account")),
        sh_quote(bin),
        sh_quote("Done. Press Enter to close this window. ")
    ));
    s
}

/// The shell line the GitHub login terminal runs: into the work sandbox (`bwrap` are its
/// arguments), then ask for a fine-grained token and hand it to `gh auth login`, stored in `gh`
/// as a file (there's no keyring in there).
fn github_script(bwrap: &[String], gh: &Path, name: &str) -> String {
    let lines = [
        format!("Crud-Code: GitHub for {name} tabs"),
        String::new(),
        "This runs inside the work sandbox: it can't see or change the GitHub login in your keyring.".into(),
        "Make a fine-grained token at https://github.com/settings/personal-access-tokens/new".into(),
        "  Resource owner: your work organisation. Repositories: only the ones work tabs need.".into(),
        "  Permissions: Contents, read and write (and Pull requests, to use gh pr).".into(),
        String::new(),
    ];
    let mut inner = String::new();
    for l in &lines {
        inner.push_str(&format!("echo {}; ", sh_quote(l)));
    }
    inner.push_str(&format!(
        "printf '%s' {}; stty -echo 2>/dev/null; read -r t; stty echo 2>/dev/null; echo; \
         if [ -z \"$t\" ]; then echo 'Nothing pasted, so nothing changed.'; \
         else printf '%s' \"$t\" | gh auth login --hostname github.com --git-protocol https --insecure-storage --with-token && echo && gh auth status --hostname github.com; fi; \
         unset t; echo; printf '%s' {}; read _",
        sh_quote("Paste the token (it won't show) and press Enter: "),
        sh_quote("Press Enter to close this window. ")
    ));
    let gh = gh.to_string_lossy();
    let mut s = format!("unset {}; exec bwrap", SCRUBBED_ENV.join(" "));
    for a in bwrap.iter().map(String::as_str).chain(["--setenv", "GH_CONFIG_DIR", &gh, "--chdir", &gh, "/bin/sh", "-c"]) {
        s.push(' ');
        s.push_str(&sh_quote(a));
    }
    s.push(' ');
    s.push_str(&sh_quote(&inner));
    s
}

// ---------------------------------------------------------------------------- tests ---

#[cfg(test)]
mod tests {

    #[test]
    fn a_window_size_reads_however_it_is_written() {
        assert_eq!(parse_size("1400 × 900"), Some((1400, 900)));
        assert_eq!(parse_size("1400x900"), Some((1400, 900)));
        assert_eq!(parse_size(" 1400, 900 "), Some((1400, 900)));
        assert_eq!(parse_size("1400"), None);
        assert_eq!(parse_size("1 2 3"), None);
        assert!(config::window_size_ok(1400, 900) && !config::window_size_ok(200, 900));
    }

    use super::*;
    use crate::config::Handoff;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    /// A temp tree, removed when the test ends (pass or fail).
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("crud-settings-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup(tag: &str) -> (Tmp, Settings) {
        let t = Tmp::new(tag);
        let personal = t.0.join("acct-personal");
        let work = t.0.join("acct-work");
        fs::create_dir_all(&personal).unwrap();
        fs::create_dir_all(&work).unwrap();
        let cfg = Config {
            claude_bin: None,
            accounts: vec![Account { name: "personal".into(), config_dir: Some(personal), work: false }, Account { name: "work".into(), config_dir: Some(work), work: true }],
            default_account: "personal".into(),
            folders: Vec::new(),
            handoff: Handoff::default(),
            sandbox: crate::config::Sandbox::default(),
            theme: None,
            font_size: None,
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            agent_views: false,
            command_arrows: false,
            fold_commands: false,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            macros: Vec::new(),
            extra_usage: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let paths = Paths { config: t.0.join("xdg/crud-code/config.json"), home: t.0.join("home"), audit: t.0.join("state/handoffs.jsonl"), bin: "/nonexistent/claude".into(), checks: false };
        let s = Settings::with_paths(&cfg, Vec::new(), Arc::new(|| {}), paths);
        (t, s)
    }

    fn desk(f: &mut crate::fonts::Fonts) -> Desk<'_> {
        Desk::new(f, Look::new(&crate::theme::palette(&crate::theme::Appearance::default())), 1.0)
    }

    fn key_index(path: &[&str]) -> usize {
        CC_KEYS.iter().position(|k| k.path == path).unwrap()
    }

    #[test]
    fn set_path_keeps_order_and_prunes_what_it_emptied() {
        let mut v: Value = serde_json::from_str(r#"{"b":1,"a":{"x":1},"env":{},"c":3}"#).unwrap();
        set_path(&mut v, &["permissions", "defaultMode"], Some(json!("auto"))).unwrap();
        set_path(&mut v, &["a", "y"], Some(json!(2))).unwrap();
        set_path(&mut v, &["b"], Some(json!(9))).unwrap();
        assert_eq!(v.to_string(), r#"{"b":9,"a":{"x":1,"y":2},"env":{},"c":3,"permissions":{"defaultMode":"auto"}}"#);
        set_path(&mut v, &["permissions", "defaultMode"], None).unwrap();
        // Removing a key that isn't there leaves an already-empty object alone.
        set_path(&mut v, &["env", "NOPE"], None).unwrap();
        assert_eq!(v.to_string(), r#"{"b":9,"a":{"x":1,"y":2},"env":{},"c":3}"#);
        assert!(set_path(&mut json!({"model": "x"}), &["model", "deep"], Some(json!(1))).is_err());
    }

    #[test]
    fn a_settings_write_changes_one_key_backs_up_and_keeps_permissions() {
        let (t, mut s) = setup("write");
        let file = t.0.join("acct-work/settings.json");
        let orig = "{\n  \"zeta\": {\"keep\": [1, 2]},\n  \"model\": \"opus\",\n  \"permissions\": {\"allow\": [\"Read\"]},\n  \"alpha\": true\n}\n";
        fs::write(&file, orig).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        s.reload();
        s.cc_pick = 1;
        let fx = s.run(Act::Cc(key_index(&["permissions", "defaultMode"])), How::Pick(3));
        assert_eq!(fx.accounts_changed, vec!["work".to_string()]);
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["zeta", "model", "permissions", "alpha"]);
        assert_eq!(v["permissions"], json!({"allow": ["Read"], "defaultMode": "auto"}));
        assert_eq!(v["zeta"], json!({"keep": [1, 2]}));
        assert_eq!(fs::read_to_string(bak_of(&file)).unwrap(), orig);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // Back to the default mode: the key goes, the rest of `permissions` stays.
        s.run(Act::Cc(key_index(&["permissions", "defaultMode"])), How::Pick(0));
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["permissions"], json!({"allow": ["Read"]}));
        // Only the personal account's folder was ever looked at for writing personal; work's
        // folder holds just the file and its backup.
        let mut names: Vec<String> = fs::read_dir(t.0.join("acct-work")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["settings.json", "settings.json.bak"]);
    }

    #[test]
    fn a_built_in_tool_switched_off_is_written_and_on_again_leaves_no_key() {
        let (_t, mut s) = setup("tools");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        let at = |name: &str| config::TOOLS.iter().position(|t| *t == name).unwrap();
        s.sec = SECS.iter().position(|x| *x == Sec::Tools).unwrap();
        let rows = s.rows();
        let on: Vec<bool> = rows.iter().flat_map(|r| &r.widgets).filter_map(|w| if let Widget::Toggle { on, act: Act::Tool(_) } = w { Some(*on) } else { None }).collect();
        assert_eq!(on, vec![true; config::TOOLS.len()], "a switch for each, all on");
        assert!(config::TOOLS.iter().all(|t| !tool_about(t).0.is_empty() && !tool_about(t).2.is_empty()), "each named, with an example");
        assert!(rows.iter().all(|r| r.widgets.is_empty() || !r.label.is_empty()), "each has a name");
        s.run(Act::Tool(at("show_github")), How::Toggle(false));
        s.run(Act::Tool(at("show_problems")), How::Toggle(false));
        assert_eq!(read(&s)["tools"], json!({"show_github": false, "show_problems": false}));
        assert_eq!(s.cfg.tools_off, vec!["show_github".to_string(), "show_problems".to_string()]);
        let off = s.rows().iter().flat_map(|r| r.widgets.clone()).filter(|w| matches!(w, Widget::Toggle { on: false, .. })).count();
        assert_eq!(off, 2);
        s.run(Act::Tool(at("show_github")), How::Toggle(true));
        assert_eq!(read(&s)["tools"], json!({"show_problems": false}));
        s.run(Act::Tool(at("show_problems")), How::Toggle(true));
        assert!(read(&s).get("tools").is_none(), "all on: nothing written");
        assert!(s.cfg.tools_off.is_empty());
    }

    #[test]
    fn text_colours_are_kept_apart_for_dark_and_light_themes_and_contrast_is_written_when_raised() {
        let (_t, mut s) = setup("textcolours");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        let dark = Settings::text_choices(false);
        let light = Settings::text_choices(true);
        assert!(!dark.is_empty() && !light.is_empty() && dark.iter().all(|t| !t.light) && light.iter().all(|t| t.light));
        // Crud-Code's theme is dark: its pick goes under the dark key.
        s.run(Act::TextColours(1), How::Press);
        assert_eq!(read(&s)["text_colours_dark"], json!(dark[0].name));
        // A light theme offers the light ones, and keeps its own pick.
        let day = PRESETS.iter().position(|(n, _)| *n == "Daylight").unwrap();
        s.run(Act::Theme(day), How::Press);
        s.run(Act::TextColours(2), How::Press);
        let v = read(&s);
        assert_eq!((v["text_colours_dark"].clone(), v["text_colours_light"].clone()), (json!(dark[0].name), json!(light[1].name)));
        // The theme's own: the key goes; Normal contrast isn't written.
        s.run(Act::TextColours(0), How::Press);
        s.run(Act::Contrast, How::Pick(2));
        let v = read(&s);
        assert!(v.get("text_colours_light").is_none());
        assert_eq!(v["contrast"], json!("highest"));
        s.run(Act::Contrast, How::Pick(0));
        assert!(read(&s).get("contrast").is_none());
        // The terminals' colours: standard unless Crud-Code's is chosen (written); standard takes
        // the key away. A config that says "standard" (as one could) is standard too.
        assert!(s.cfg.terminal_standard());
        s.run(Act::TerminalColours, How::Pick(1));
        assert_eq!(read(&s)["terminal_colours"], json!("crud-code"));
        assert!(!s.cfg.terminal_standard());
        s.run(Act::TerminalColours, How::Pick(0));
        assert!(read(&s).get("terminal_colours").is_none());
        assert!(s.cfg.terminal_standard());
        s.cfg.terminal_colours = Some("standard".into());
        assert!(s.cfg.terminal_standard());
        assert_eq!(s.cfg.text_colours_dark.as_deref(), Some(dark[0].name));
    }

    #[test]
    fn ones_own_theme_starts_from_the_one_in_use_and_a_picked_colour_is_kept_only_when_used() {
        let (_t, mut s) = setup("customtheme");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        let mid = PRESETS.iter().position(|(n, _)| *n == "Midnight").unwrap();
        let ap = PRESETS[mid].1;
        s.run(Act::Theme(mid), How::Press);
        // Custom starts as Midnight was (its glass too), so nothing changes until a pick.
        s.run(Act::Theme(PRESETS.len()), How::Press);
        let v = read(&s);
        assert_eq!(v["theme"], json!("Custom"));
        assert_eq!(v["custom_theme"], json!({"background": crate::theme::hex(ap.background), "bars": crate::theme::hex(ap.bars), "accent": crate::theme::hex(ap.accent)}));
        assert_eq!(v["opacity"], json!(ap.opacity));
        assert_eq!(s.theme_now().0, crate::theme::CUSTOM);
        // Its three colours are rows of their own now.
        let rows = s.rows_appearance();
        let picks: Vec<Act> = rows.iter().flat_map(|r| &r.widgets).filter(|w| matches!(w, Widget::Colour { .. })).map(|w| w.act().clone()).collect();
        assert_eq!(picks, (0..3).map(|n| Act::Colour(config::Pick::Theme(n))).collect::<Vec<_>>());
        // The picker shows a colour as it's picked; Esc leaves the file alone.
        s.run(Act::Colour(config::Pick::Theme(2)), How::Press);
        assert_eq!(s.picking(), Some((config::Pick::Theme(2), ap.accent)));
        s.text("#ff8800");
        assert_eq!(s.picking(), Some((config::Pick::Theme(2), 0xff8800)));
        s.key(Key::Esc, Mods::default());
        assert_eq!(s.picking(), None);
        assert_eq!(read(&s)["custom_theme"]["accent"], json!(crate::theme::hex(ap.accent)));
        // Keys move it in the square; Enter keeps it.
        s.run(Act::Colour(config::Pick::Theme(0)), How::Press);
        s.key(Key::Up, Mods::default());
        let (_, c) = s.picking().unwrap();
        assert!(crate::theme::to_hsv(c).2 > crate::theme::to_hsv(ap.background).2, "brighter");
        let fx = s.key(Key::Enter, Mods::default());
        assert!(fx.config_changed && s.picking().is_none());
        assert_eq!(read(&s)["custom_theme"]["background"], json!(crate::theme::hex(c)));
        assert_eq!(s.cfg.custom_theme.map(|a| a.background), Some(c));
        // Choosing it again keeps what was picked.
        s.run(Act::Theme(0), How::Press);
        s.run(Act::Theme(PRESETS.len()), How::Press);
        assert_eq!(read(&s)["custom_theme"]["background"], json!(crate::theme::hex(c)));
    }

    #[test]
    fn ones_own_text_colours_start_from_the_set_in_use_and_the_terminals_are_a_choice() {
        let (_t, mut s) = setup("customtext");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        let n = Settings::text_choices(false).len();
        s.run(Act::TextColours(n + 1), How::Press);
        assert_eq!(read(&s)["text_colours_dark"], json!("Terminal"));
        let term = crate::theme::TextColours::terminal(false);
        assert_eq!(s.text_now(false), term);
        // Custom: all seventeen, from the terminal's set it had.
        s.run(Act::TextColours(n + 2), How::Press);
        let v = read(&s);
        assert_eq!(v["text_colours_dark"], json!("Custom"));
        let set = v["text_colours_custom_dark"].as_object().unwrap();
        assert_eq!(set.len(), 17);
        assert_eq!(set["keyword"], json!(crate::theme::hex(term.keyword)));
        let rows = s.rows_appearance();
        assert_eq!(rows.iter().flat_map(|r| &r.widgets).filter(|w| matches!(w, Widget::Colour { .. })).count(), 17);
        // A pick, by the hex typed, then a click on Use it.
        s.run(Act::Colour(config::Pick::Text { light: false, role: 7 }), How::Press);
        s.paste("  #A0b1C2 ");
        assert_eq!(s.picking().map(|p| p.1), Some(0xa0b1c2));
        assert!(s.use_picked().config_changed);
        assert_eq!(read(&s)["text_colours_custom_dark"]["string"], json!("#a0b1c2"));
        assert_eq!(s.text_now(false).string, 0xa0b1c2);
        // Light themes keep theirs apart.
        assert!(read(&s).get("text_colours_custom_light").is_none());
        // A hand-edited colour that isn't one is refused, not written.
        assert!(check_config(&json!({"custom_theme": {"accent": "orange"}})).is_err());
        assert!(check_config(&json!({"text_colours_custom_light": {"text": "#fff"}})).is_ok());
    }

    /// An account's own output styles are offered by name (front matter, else the file's).
    #[test]
    fn own_output_styles_are_found_by_name() {
        let dir = std::env::temp_dir().join(format!("crud-styles-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("terse.md"), "---\nname: Terse Reviewer\ndescription: x\n---\nBe terse.").unwrap();
        fs::write(dir.join("plain.md"), "No front matter.").unwrap();
        fs::write(dir.join("notes.txt"), "not a style").unwrap();
        assert_eq!(own_styles(&dir), vec!["Terse Reviewer".to_string(), "plain".to_string()]);
        assert!(own_styles(&dir.join("missing")).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A tab's "always" answer: saved for its account only, as Settings would, the old file kept.
    #[test]
    fn an_always_answer_is_saved_for_its_account() {
        let dir = std::env::temp_dir().join(format!("crud-grant-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, "{\n  \"theme\": \"Crud-Code\"\n}\n").unwrap();
        let cfg = Config::load_from(&path);
        set_grant(&path, &cfg, "work", "windows", Grant::Always).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["sandbox"]["accounts"]["work"], json!({"windows": "always"}));
        assert_eq!(v["theme"], json!("Crud-Code"));
        assert!(bak_of(&path).is_file());
        assert!(check_config(&json!({"sandbox": {"accounts": {"work": {"links": "sometimes"}}}})).is_err());
        assert!(check_config(&json!({"sandbox": {"links": "never", "accounts": {"work": {"windows": "ask"}}}})).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_picker_takes_hex_a_digit_at_a_time_and_goes_back_to_what_it_had() {
        let mut p = Picker::new(config::Pick::Theme(0), 0x336699);
        p.type_hex("1");
        assert_eq!((p.typing.as_deref(), p.col), (Some("#1"), 0x336699));
        p.type_hex("2345");
        assert_eq!(p.col, 0x336699, "not a colour yet");
        p.type_hex("6789");
        assert_eq!((p.typing.as_deref(), p.col), (Some("#123456"), 0x123456), "six digits at most");
        // The hue stays where it was for a grey.
        let h = p.h;
        p.set(0x808080);
        assert!((p.h - h).abs() < 1e-9 && p.s == 0.0);
        p.set_hsv(1.2, 2.0, -1.0);
        assert!((p.h - 0.2).abs() < 1e-9 && p.s == 1.0 && p.v == 0.0 && p.col == 0x000000);
        assert_eq!(p.was, 0x336699);
    }

    #[test]
    fn toggles_write_only_non_defaults_and_env_values_are_strings() {
        let (t, mut s) = setup("toggles");
        let file = t.0.join("acct-personal/settings.json");
        s.run(Act::Cc(key_index(&["enableWorkflows"])), How::Toggle(false));
        s.run(Act::Cc(key_index(&["disableClaudeAiConnectors"])), How::Toggle(false));
        s.run(Act::Cc(key_index(&["env", "MAX_THINKING_TOKENS"])), How::Text("8000".into()));
        s.run(Act::Cc(key_index(&["env", "DISABLE_TELEMETRY"])), How::Toggle(false));
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v, json!({"enableWorkflows": false, "disableClaudeAiConnectors": true, "env": {"MAX_THINKING_TOKENS": "8000", "DISABLE_TELEMETRY": "1"}}));
        s.run(Act::Cc(key_index(&["enableWorkflows"])), How::Toggle(true));
        s.run(Act::Cc(key_index(&["env", "MAX_THINKING_TOKENS"])), How::Reset);
        s.run(Act::Cc(key_index(&["env", "DISABLE_TELEMETRY"])), How::Toggle(true));
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v, json!({"disableClaudeAiConnectors": true}));
        // Bad numbers are refused, and transcripts can't be set to vanish.
        s.run(Act::Cc(key_index(&["cleanupPeriodDays"])), How::Text("0".into()));
        assert!(!fs::read_to_string(&file).unwrap().contains("cleanupPeriodDays"));
    }

    #[test]
    fn the_session_link_and_co_author_are_off_and_written_either_way() {
        let (t, mut s) = setup("attribution");
        let file = t.0.join("acct-personal/settings.json");
        let (link, coauthor) = (key_index(&["attribution", "sessionUrl"]), key_index(&["includeCoAuthoredBy"]));
        // Not set: shown off (as Crud-Code keeps them for its tabs).
        assert_eq!(fmt_val(&CC_KEYS[link], None), "off");
        assert_eq!(fmt_val(&CC_KEYS[coauthor], None), "off");
        // Switched on, then off: written both times, so claude in a terminal goes by it too.
        s.run(Act::Cc(link), How::Toggle(true));
        s.run(Act::Cc(coauthor), How::Toggle(false));
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v, json!({"attribution": {"sessionUrl": true}, "includeCoAuthoredBy": false}));
        s.run(Act::Cc(link), How::Toggle(false));
        let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["attribution"], json!({"sessionUrl": false}));
        assert_eq!(crate::engine::attribution_off(&v), None, "the account says it all");
    }

    #[test]
    fn a_file_that_isnt_json_is_never_overwritten() {
        let (t, mut s) = setup("badjson");
        let file = t.0.join("acct-personal/settings.json");
        fs::write(&file, "{ \"model\": \"opus\", oops").unwrap();
        s.reload();
        let fx = s.run(Act::Cc(key_index(&["model"])), How::Text("sonnet".into()));
        assert!(fx.accounts_changed.is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ \"model\": \"opus\", oops");
        assert!(!bak_of(&file).exists());
        assert!(s.status.as_ref().is_some_and(|st| st.1 == COL_ERR));
    }

    #[test]
    fn the_first_config_write_spells_out_the_effective_config() {
        let (t, mut s) = setup("seed");
        let fx = s.run(Act::Handoff("approve_back"), How::Toggle(false));
        assert!(fx.config_changed);
        let c = Config::load_from(&s.paths.config);
        assert_eq!(c.accounts, s.cfg.accounts);
        assert!(c.account("work").unwrap().is_work());
        assert_eq!(c.default_account, "personal");
        assert!(!c.handoff.approve_back && c.handoff.approve_out);
        assert!(!bak_of(&s.paths.config).exists(), "nothing to back up the first time");
        // A second write keeps a backup and the first key.
        s.run(Act::HandoffReturns, How::Pick(1));
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["handoff"], json!({"approve_back": false, "returns": "summary"}));
        assert!(bak_of(&s.paths.config).exists());
        drop(t);
    }

    #[test]
    fn accounts_are_added_and_removed_in_the_config_only() {
        let (t, mut s) = setup("accounts");
        let client = t.0.join("acct-client");
        fs::create_dir_all(&client).unwrap();
        fs::write(client.join("keep.txt"), "x").unwrap();
        s.draft.name = "client".into();
        s.draft.dir = client.display().to_string();
        s.draft.work = true;
        assert!(s.run(Act::AddAccount, How::Press).config_changed);
        let c = Config::load_from(&s.paths.config);
        assert!(c.account("client").is_some_and(|a| a.is_work() && a.config_dir.as_deref() == Some(client.as_path())));
        assert_eq!(c.accounts.len(), 3);
        // Duplicate names and folders are refused.
        s.draft.name = "client".into();
        assert!(s.new_account_check().is_err());
        s.draft.name = "other".into();
        s.draft.dir = client.display().to_string();
        assert!(s.new_account_check().is_err());
        // Remove asks first; then the account goes, with its folder mappings, and its folder stays.
        let i = s.cfg.accounts.iter().position(|a| a.name == "client").unwrap();
        s.draft.folder = "/srv/client-code".into();
        s.draft.folder_account = i;
        s.run(Act::AddFolder, How::Press);
        assert!(!s.press(Act::Remove(i)).config_changed);
        assert_eq!(s.confirm, Some(Act::Remove(i)));
        assert!(s.run(Act::Confirm, How::Press).config_changed);
        let c = Config::load_from(&s.paths.config);
        assert!(c.account("client").is_none());
        assert!(c.folders.is_empty());
        assert!(client.join("keep.txt").is_file());
    }

    #[test]
    fn folders_are_added_renamed_in_place_and_removed() {
        let (_t, mut s) = setup("folders");
        for (f, a) in [("/srv/a", 1), ("/srv/b", 0), ("/srv/c", 1)] {
            s.draft.folder = f.into();
            s.draft.folder_account = a;
            assert!(s.run(Act::AddFolder, How::Press).config_changed);
        }
        s.run(Act::FolderPath(1), How::Text("/srv/b2/".into()));
        s.run(Act::FolderAccount(0), How::Pick(0));
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["folders"].to_string(), r#"{"/srv/a":"personal","/srv/b2":"personal","/srv/c":"work"}"#);
        s.run(Act::FolderRemove(0), How::Press);
        assert_eq!(s.folders.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["/srv/b2", "/srv/c"]);
        assert_eq!(s.cfg.account_for(Path::new("/srv/c/x")).name, "work");
        // Relative paths are refused.
        s.draft.folder = "relative/dir".into();
        assert!(!s.run(Act::AddFolder, How::Press).config_changed);
    }

    #[test]
    fn each_accounts_usage_shows_and_its_extra_usage_is_switched() {
        let (t, mut s) = setup("planuse");
        fs::write(
            t.0.join("acct-work/.claude.json"),
            r#"{"cachedUsageUtilization": {"fetchedAtMs": 1797623552267, "utilization": {"five_hour": {"utilization": 13, "resets_at": "2099-01-01T00:00:00+00:00"}, "seven_day": {"utilization": 91},
                "extra_usage": {"is_enabled": true, "monthly_limit": 5000, "used_credits": 0, "currency": "USD", "decimal_places": 2}}}}"#,
        )
        .unwrap();
        s.reload();
        let deadline = Instant::now() + Duration::from_secs(5);
        while s.seen.get(1).is_none_or(Option::is_none) && Instant::now() < deadline {
            s.pump();
            std::thread::sleep(Duration::from_millis(10));
        }
        s.sec = SECS.iter().position(|x| *x == Sec::Usage).unwrap();
        let rows = s.rows();
        let value = |label: &str| rows.iter().filter(|r| r.label == label).map(|r| r.value.clone()).collect::<Vec<_>>();
        assert!(rows.iter().any(|r| r.label.starts_with("work · as of ")));
        assert!(rows.iter().any(|r| r.label.contains("None kept yet")), "personal has none");
        assert!(value("5-hour")[0].starts_with("13% · resets "));
        assert_eq!(value("Week"), ["91%"]);
        assert_eq!(value("Extra usage"), ["on · $0.00 used of $50.00 a month"]);
        // Off for every account until switched on.
        assert!(!s.cfg.extra_usage_ok("work"));
        assert!(s.run(Act::ExtraUsage(1), How::Toggle(true)).config_changed);
        assert!(s.cfg.extra_usage_ok("work") && !s.cfg.extra_usage_ok("personal"));
        s.run(Act::ExtraUsage(1), How::Toggle(false));
        assert!(!s.cfg.extra_usage_ok("work"));
    }

    #[test]
    fn macros_are_added_their_steps_edited_moved_and_removed() {
        use crate::macros::Step;
        let (_t, mut s) = setup("macros");
        s.draft.macro_name = "two words".into();
        assert!(!s.run(Act::AddMacro, How::Press).config_changed);
        s.draft.macro_name = "cw".into();
        assert!(s.run(Act::AddMacro, How::Press).config_changed);
        assert!(s.draft.macro_name.is_empty());
        // Added: open on its own, its steps to fill in.
        assert_eq!(s.macro_open, Some(0));
        s.open_macro(None);
        assert_eq!(s.macro_open, None);
        s.run(Act::MacroEdit(0), How::Press);
        assert_eq!(s.macro_open, Some(0));
        s.draft.macro_name = "cw".into();
        assert!(!s.run(Act::AddMacro, How::Press).config_changed, "a name taken");
        s.run(Act::StepText(0, 0), How::Text("bw unlock".into()));
        s.run(Act::StepAdd(0), How::Press);
        s.run(Act::StepKind(0, 1), How::Pick(2));
        s.run(Act::StepAccount(0, 1), How::Pick(2));
        s.run(Act::StepText(0, 1), How::Text(" /srv/x ".into()));
        s.run(Act::StepAdd(0), How::Press);
        s.run(Act::StepKind(0, 2), How::Pick(1));
        s.run(Act::StepText(0, 2), How::Text("/check".into()));
        s.run(Act::StepUp(0, 1), How::Press);
        let work = s.cfg.accounts[1].name.clone();
        assert_eq!(s.cfg.macros[0].steps, vec![Step::Tab { account: work.clone(), folder: "/srv/x".into() }, Step::Run("bw unlock".into()), Step::Type("/check".into())]);
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["macros"][0]["steps"][0], json!({"tab": {"account": work, "folder": "/srv/x"}}));
        s.run(Act::StepAccount(0, 0), How::Pick(0));
        assert_eq!(s.cfg.macros[0].steps[0], Step::Tab { account: String::new(), folder: "/srv/x".into() });
        s.run(Act::MacroName(0), How::Text("vicinity".into()));
        s.run(Act::StepRemove(0, 1), How::Press);
        assert_eq!(s.cfg.macros[0].name, "vicinity");
        assert_eq!(s.cfg.macros[0].steps.len(), 2);
        // Removing one is asked first.
        assert!(!s.press(Act::MacroRemove(0)).config_changed);
        assert!(s.run(Act::Confirm, How::Press).config_changed);
        assert!(s.cfg.macros.is_empty());
        assert_eq!(s.macro_open, None);
    }

    #[test]
    fn graphics_is_picked_and_automatic_leaves_no_key() {
        let (_t, mut s) = setup("graphics");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        s.run(Act::Graphics, How::Pick(2));
        assert_eq!(read(&s)["graphics"], json!("opengl"));
        assert_eq!(s.cfg.graphics, config::Graphics::OpenGl);
        s.run(Act::Graphics, How::Pick(1));
        assert_eq!(read(&s)["graphics"], json!("vulkan"));
        s.run(Act::Graphics, How::Pick(0));
        assert!(read(&s).get("graphics").is_none());
        assert_eq!(s.cfg.graphics, config::Graphics::Auto);
        assert!(check_config(&json!({"graphics": "metal"})).is_err());
        assert!(check_config(&json!({"graphics": "OpenGL"})).is_ok());
    }

    #[test]
    fn the_window_size_is_typed_taken_or_reset() {
        let (_t, mut s) = setup("winsize");
        let read = |s: &Settings| -> Value { serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap() };
        s.run(Act::WindowSize, How::Text("1400 × 900".into()));
        assert_eq!(read(&s)["window_size"], json!([1400, 900]));
        assert_eq!(s.cfg.window_size, Some((1400, 900)));
        s.window_now = (1024, 700);
        s.run(Act::WindowSizeNow, How::Press);
        assert_eq!(read(&s)["window_size"], json!([1024, 700]));
        // Too small, or not a size: refused, the file as it was.
        assert!(!s.run(Act::WindowSize, How::Text("100x100".into())).config_changed);
        assert!(!s.run(Act::WindowSize, How::Text("wide".into())).config_changed);
        assert_eq!(read(&s)["window_size"], json!([1024, 700]));
        s.run(Act::WindowSize, How::Reset);
        assert!(read(&s).get("window_size").is_none());
        assert!(check_config(&json!({"window_size": [1, "2"]})).is_err());
    }

    #[test]
    fn session_names_are_switched_in_behaviour() {
        let (_t, mut s) = setup("session-names");
        let shown = |s: &Settings| {
            s.rows_behaviour()
                .iter()
                .flat_map(|r| &r.widgets)
                .find_map(|w| match w {
                    Widget::Toggle { on, act: Act::Usage("session_names") } => Some(*on),
                    _ => None,
                })
                .expect("a switch for it")
        };
        assert!(shown(&s), "on unless turned off");
        let fx = s.run(Act::Usage("session_names"), How::Toggle(false));
        assert!(fx.config_changed, "the tabs take it up right away");
        assert!(!shown(&s) && !s.cfg.session_names);
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["session_names"], json!(false));
        s.run(Act::Usage("session_names"), How::Toggle(true));
        assert!(shown(&s) && s.cfg.session_names);
        assert!(check_config(&json!({"session_names": "yes"})).is_err() && check_config(&json!({"session_names": false})).is_ok());
    }

    #[test]
    fn commands_arrows_and_folding_are_switched_in_behaviour() {
        let (_t, mut s) = setup("commands");
        for key in ["command_arrows", "fold_commands"] {
            let shown = |s: &Settings| {
                s.rows_behaviour().iter().flat_map(|r| &r.widgets).find_map(|w| match w {
                    Widget::Toggle { on, act: Act::Usage(k) } if *k == key => Some(*on),
                    _ => None,
                })
            };
            assert_eq!(shown(&s), Some(false), "{key}: off unless turned on");
            assert!(s.run(Act::Usage(key), How::Toggle(true)).config_changed);
            assert_eq!(shown(&s), Some(true));
            let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
            assert_eq!(v[key], json!(true));
            assert!(check_config(&json!({key: "yes"})).is_err() && check_config(&json!({key: false})).is_ok());
        }
        assert!(s.cfg.command_arrows && s.cfg.fold_commands);
    }

    #[test]
    fn agents_chats_are_switched_in_behaviour() {
        let (_t, mut s) = setup("agent-views");
        let shown = |s: &Settings| {
            s.rows_behaviour()
                .iter()
                .flat_map(|r| &r.widgets)
                .find_map(|w| match w {
                    Widget::Toggle { on, act: Act::Usage("agent_views") } => Some(*on),
                    _ => None,
                })
                .expect("a switch for it")
        };
        assert!(!shown(&s), "off unless turned on");
        let fx = s.run(Act::Usage("agent_views"), How::Toggle(true));
        assert!(fx.config_changed, "the tabs take it up right away");
        assert!(shown(&s) && s.cfg.agent_views);
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["agent_views"], json!(true));
        s.run(Act::Usage("agent_views"), How::Toggle(false));
        assert!(!shown(&s) && !s.cfg.agent_views);
        assert!(check_config(&json!({"agent_views": "yes"})).is_err() && check_config(&json!({"agent_views": true})).is_ok());
    }

    #[test]
    fn the_sessions_tab_is_switched_in_behaviour_and_opens_first_unless_not() {
        let (_t, mut s) = setup("sessions-tab");
        // (The switch, and the choice of tab to open on if it's there.)
        let shown = |s: &Settings| {
            let rows = s.rows_behaviour();
            let all = || rows.iter().flat_map(|r| &r.widgets);
            let on = all().find_map(|w| if let Widget::Toggle { on, act: Act::Usage("sessions_tab") } = w { Some(*on) } else { None });
            let first = all().find_map(|w| if let Widget::Pills { opts, sel, act: Act::PageOpensOn } = w { Some((opts.join(" "), *sel)) } else { None });
            (on, first)
        };
        let read = |s: &Settings| serde_json::from_str::<Value>(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(shown(&s), (Some(true), Some(("Sessions Folders".into(), Some(0)))), "on, and first, unless turned off");
        s.run(Act::PageOpensOn, How::Pick(1));
        assert_eq!(read(&s)["page_opens_on"], json!("folders"));
        assert_eq!(shown(&s).1, Some(("Sessions Folders".into(), Some(1))));
        assert!(s.cfg.sessions_tab && !s.cfg.opens_on_sessions);
        // Sessions is the default: no key.
        s.run(Act::PageOpensOn, How::Pick(0));
        assert!(read(&s).get("page_opens_on").is_none());
        assert!(s.cfg.opens_on_sessions);
        assert!(s.run(Act::Usage("sessions_tab"), How::Toggle(false)).config_changed);
        assert_eq!(read(&s)["sessions_tab"], json!(false));
        assert_eq!(shown(&s), (Some(false), None), "nothing to choose without it");
        assert!(!s.cfg.sessions_tab && !s.cfg.opens_on_sessions);
        assert!(check_config(&json!({"sessions_tab": 1})).is_err());
        assert!(check_config(&json!({"page_opens_on": "running"})).is_err());
        assert!(check_config(&json!({"sessions_tab": true, "page_opens_on": "sessions"})).is_ok() && check_config(&json!({"page_opens_on": "folders"})).is_ok());
    }

    #[test]
    fn sandbox_reverse_scroll_theme_and_font_size_keys() {
        let (_t, mut s) = setup("sandbox");
        // Work keeps to its own folders, personal sees everything: as before, with nothing written.
        let (personal, work) = (s.cfg.accounts[0].clone(), s.cfg.accounts[1].clone());
        assert_eq!((s.cfg.sandbox_for(&work).mode, s.cfg.sandbox_for(&personal).mode), (SandboxMode::OwnFolders, SandboxMode::Off));
        s.draft.sb.insert((1, "allow"), "/srv/shared/".into());
        s.run(Act::AddSbPath { acct: 1, list: "allow" }, How::Press);
        s.draft.sb.insert((1, "allow_ro"), "/srv/docs".into());
        s.run(Act::AddSbPath { acct: 1, list: "allow_ro" }, How::Press);
        s.run(Act::SbPath { acct: 1, list: "allow", i: 0 }, How::Text("/srv/shared2".into()));
        s.run(Act::SbMode(0), How::Pick(1));
        s.draft.sb.insert((0, "hide"), "/srv/private".into());
        s.run(Act::AddSbPath { acct: 0, list: "hide" }, How::Press);
        s.run(Act::SbSign(1), How::Toggle(false));
        s.run(Act::ReverseScroll, How::Toggle(true));
        s.run(Act::Theme(2), How::Press);
        s.run(Act::FontSize, How::Step(1));
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        // Only what was changed is written, each under its account.
        assert_eq!(
            v["sandbox"],
            json!({"accounts": {"work": {"allow": ["/srv/shared2"], "allow_ro": ["/srv/docs"], "sign_commits": false}, "personal": {"mode": "hide_others", "hide": ["/srv/private"]}}})
        );
        assert_eq!(s.cfg.sandbox_for(&personal).mode, SandboxMode::HideOthers);
        assert_eq!(v["reverse_scroll"], json!(true));
        assert_eq!(v["theme"], json!(PRESETS[2].0));
        assert_eq!(v["font_size"], json!(12.5));
        s.run(Act::SbPath { acct: 1, list: "allow_ro", i: 0 }, How::Press);
        let v: Value = serde_json::from_str(&fs::read_to_string(&s.paths.config).unwrap()).unwrap();
        assert_eq!(v["sandbox"]["accounts"]["work"]["allow_ro"], json!([]));
        assert!(check_config(&json!({"sandbox": {"allow": "/x"}})).is_err());
        assert!(check_config(&json!({"sandbox": {"accounts": {"work": {"mode": "sideways"}}}})).is_err());
        assert!(check_config(&json!({"sandbox": {"accounts": {"work": {"hide": "/x"}}}})).is_err());
        assert!(check_config(&json!({"accounts": {}})).is_err());
        assert!(check_config(&json!({"font_size": "12"})).is_err());
        assert!(check_config(&v).is_ok());
        // Zoom: steps of 5% within its range; back to 100% leaves it unset.
        s.run(Act::Zoom, How::Step(1));
        s.run(Act::Zoom, How::Step(1));
        let read = |s: &Settings| serde_json::from_str::<Value>(&fs::read_to_string(&s.paths.config).unwrap()).unwrap()["zoom"].clone();
        assert_eq!((read(&s), s.cfg.zoom()), (json!(110), 1.1));
        s.run(Act::Zoom, How::Pick(500));
        assert_eq!(read(&s), json!(200));
        s.run(Act::Zoom, How::Reset);
        assert_eq!((read(&s), s.cfg.zoom), (Value::Null, None));
        assert!(check_config(&json!({"zoom": 50})).is_err() && check_config(&json!({"zoom": 125})).is_ok());
    }

    #[test]
    fn only_known_files_are_writable() {
        let (t, s) = setup("writable");
        let p = t.0.join("acct-personal");
        assert!(s.writable(&p.join("settings.json")));
        assert!(s.writable(&s.paths.config));
        assert!(!s.writable(&p.join(".credentials.json")));
        assert!(!s.writable(&p.join(".claude.json")));
        assert!(!s.writable(&s.paths.home.join(".claude.json")));
        assert!(!s.writable(&t.0.join("elsewhere/settings.json")));
        assert!(s.save(&p.join(".credentials.json"), "{}").is_err());
        assert!(!p.join(".credentials.json").exists());
    }

    #[test]
    fn restoring_a_bak_swaps_it_with_the_file() {
        let (t, mut s) = setup("restore");
        let file = t.0.join("acct-personal/settings.json");
        fs::write(&file, "{\"model\": \"new\"}\n").unwrap();
        fs::write(bak_of(&file), "{\"model\": \"old\"}\n").unwrap();
        s.reload();
        let i = s.files.iter().position(|f| f.path == file).unwrap();
        assert!(s.files[i].bak);
        s.press(Act::RestoreBak(i));
        let fx = s.run(Act::Confirm, How::Press);
        assert_eq!(fx.accounts_changed, vec!["personal".to_string()]);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"model\": \"old\"}\n");
        assert_eq!(fs::read_to_string(bak_of(&file)).unwrap(), "{\"model\": \"new\"}\n");
        // A .bak that isn't JSON is refused.
        fs::write(bak_of(&file), "nope").unwrap();
        s.reload();
        s.run(Act::RestoreBak(i), How::Press);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"model\": \"old\"}\n");
    }

    #[test]
    fn the_note_says_when_a_project_file_overrides_the_users() {
        let d = json!({
            "effective": {"permissions": {"defaultMode": "plan"}, "model": "opus"},
            "sources": [
                {"source": "userSettings", "settings": {"permissions": {"defaultMode": "auto"}, "model": "opus"}},
                {"source": "projectSettings", "settings": {"permissions": {"defaultMode": "plan"}}}
            ]
        });
        let k = &CC_KEYS[key_index(&["permissions", "defaultMode"])];
        let (n, c) = origin_note(Some(&d), k.path, true, |v| fmt_val(k, Some(v)));
        assert_eq!((n.as_str(), c), ("Overridden by the project's .claude/settings.json: plan", COL_WARN));
        let (n, _) = origin_note(Some(&d), &["model"], true, plain);
        assert_eq!(n, "Set in settings.json");
        let (n, _) = origin_note(Some(&d), &["effortLevel"], false, plain);
        assert_eq!(n, "Default");
        let (n, _) = origin_note(None, &["model"], true, plain);
        assert_eq!(n, "Set in settings.json");
    }

    #[test]
    fn auth_status_and_login_terminal_commands() {
        let a = parse_auth(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "max", "email": "e@x", "orgName": "Org"}"#).unwrap();
        assert!(a.logged_in && a.plan == "max" && a.org == "Org");
        assert!(!parse_auth(r#"{"loggedIn": false, "authMethod": "none"}"#).unwrap().logged_in);
        assert!(parse_auth("garbage").is_err());
        let s = auth_script("claude", Some(Path::new("/h/.claude-work")), "login", "work");
        assert!(s.starts_with(&format!("unset {};", SCRUBBED_ENV.join(" "))));
        assert!(s.contains("export CLAUDE_CONFIG_DIR='/h/.claude-work';"));
        assert!(s.contains("'claude' auth login;"));
        assert!(auth_script("claude", None, "logout", "personal").contains("unset CLAUDE_CONFIG_DIR;"));
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        let argv = |t: &str| crate::platform::terminal_argv(&[t.to_string()], "S").join(" ");
        assert_eq!(argv("konsole"), "konsole --separate -e sh -c S");
        assert_eq!(argv("/usr/bin/gnome-terminal"), "/usr/bin/gnome-terminal --wait -- sh -c S");
        assert_eq!(argv("kitty"), "kitty sh -c S");
        assert_eq!(argv("xterm"), "xterm -e sh -c S");
    }

    /// Every section, at a small and a large size: nothing drawn twice over, nothing off the grid.
    #[test]
    fn every_section_fits_without_overlap() {
        let (t, mut s) = setup("draw");
        fs::write(t.0.join("acct-personal/settings.json"), r#"{"model": "opus", "permissions": {"allow": ["Read"], "defaultMode": "auto"}, "enabledPlugins": {"a@b": true}}"#).unwrap();
        s.draft.folder = "/srv/x".into();
        s.run(Act::AddFolder, How::Press);
        s.reload();
        let mut f = crate::desk::test_fonts();
        for (w, h) in [(560.0, 380.0), (720.0, 600.0), (1180.0, 820.0), (1700.0, 1000.0), (300.0, 200.0)] {
            let area = Rect::new(0.0, 40.0, w, h - 40.0);
            for (sec, name) in SECS.iter().enumerate() {
                for pick in 0..=2 {
                    s.sec = sec;
                    s.cc_pick = pick;
                    s.nav = false;
                    let mut d = desk(&mut f);
                    s.draw(&mut d, area, Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
                    let inside = |r: &Rect| r.x >= area.x - 0.5 && r.y >= area.y - 0.5 && r.r() <= area.r() + 0.5 && r.b() <= area.b() + 0.5 && r.w > 0.0 && r.h > 0.0;
                    for (i, (a, ta)) in s.hits.iter().enumerate() {
                        assert!(inside(a), "{w}x{h} {name:?} off the page: {a:?} {ta:?}");
                        // A widget's own parts may touch; different widgets, nav and Close mustn't.
                        for (b, tb) in &s.hits[i + 1..] {
                            let same = matches!((ta, tb), (Target::W { row: r1, w: w1, .. }, Target::W { row: r2, w: w2, .. }) if r1 == r2 && w1 == w2);
                            let apart = a.r() <= b.x + 0.5 || b.r() <= a.x + 0.5 || a.b() <= b.y + 0.5 || b.b() <= a.y + 0.5;
                            assert!(same || apart, "{w}x{h} {name:?}: {a:?} {ta:?} overlaps {b:?} {tb:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_keyboard_reaches_everything_and_esc_closes() {
        let (_t, mut s) = setup("keys");
        let no = Mods::default();
        for _ in 0..SECS.len() {
            s.key(Key::Enter, no);
            let mut f = crate::desk::test_fonts();
            for _ in 0..60 {
                let mut d = desk(&mut f);
                s.draw(&mut d, Rect::new(0.0, 40.0, 1000.0, 600.0), Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
                s.key(Key::Tab, no);
            }
            s.nav = true;
            s.key(Key::Down, no);
        }
        // Typing into a field and Esc drops the edit; Esc again closes.
        s.go_sec(0);
        s.nav = false;
        let rows = s.rows();
        let name = rows.iter().position(|r| r.widgets.iter().any(|w| *w.act() == Act::NewName)).unwrap();
        s.focus[0] = (name, 0);
        s.text("cl");
        s.text("i");
        assert_eq!(s.editing.as_ref().map(|e| e.ed.text().to_string()).as_deref(), Some("cli"));
        assert!(!s.key(Key::Esc, no).close);
        assert!(s.editing.is_none() && s.draft.name.is_empty());
        s.text("x");
        s.key(Key::Enter, no);
        assert_eq!(s.draft.name, "x");
        assert!(s.key(Key::Esc, no).close);
    }

    #[test]
    fn clicks_toggle_and_the_pointer_matches() {
        let (t, mut s) = setup("mouse");
        s.go_sec(SECS.iter().position(|&x| x == Sec::Claude).unwrap());
        let mut f = crate::desk::test_fonts();
        let area = Rect::new(0.0, 40.0, 1180.0, 1400.0);
        s.draw(&mut desk(&mut f), area, Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
        let k = key_index(&["enableWorkflows"]);
        let rows = s.rows();
        let ri = rows.iter().position(|r| r.widgets.iter().any(|w| *w.act() == Act::Cc(k))).unwrap();
        let (h, _) = s.hits.iter().find(|h| matches!(h.1, Target::W { row, .. } if row == ri)).unwrap().clone();
        assert_eq!(s.pointer(h.x + 4.0, h.cy()), Pointer::Hand);
        let fx = s.mouse(Mouse::Press { clicks: 1 }, h.x + 4.0, h.cy());
        assert_eq!(fx.accounts_changed, vec!["personal".to_string()]);
        assert_eq!(fs::read_to_string(t.0.join("acct-personal/settings.json")).unwrap(), "{\n  \"enableWorkflows\": false\n}\n");
        let (fld, _) = s.hits.iter().find(|h| matches!(&h.1, Target::W { row, w, .. } if matches!(rows.get(*row).and_then(|r| r.widgets.get(*w)), Some(Widget::Field { .. })))).unwrap().clone();
        assert_eq!(s.pointer(fld.x + 2.0, fld.cy()), Pointer::Text);

        // A dropdown: a click opens its list, a click on an item picks it.
        s.draw(&mut desk(&mut f), area, Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
        let (dd, t) = s.hits.iter().find(|h| matches!(h.1, Target::W { part: Part::Menu, .. })).unwrap().clone();
        let Target::W { row, .. } = t else { unreachable!() };
        assert!(s.rows()[row].widgets.iter().any(|w| matches!(w.act(), Act::Cc(_))));
        s.mouse(Mouse::Press { clicks: 1 }, dd.x + 4.0, dd.cy());
        assert!(s.menu.is_some());
        s.draw(&mut desk(&mut f), area, Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
        let (item, _) = s.hits.iter().find(|h| matches!(h.1, Target::MenuItem(1))).unwrap().clone();
        s.mouse(Mouse::Press { clicks: 1 }, item.x + 4.0, item.cy());
        assert!(s.menu.is_none());
    }

    #[test]
    fn the_opacity_slider_previews_while_held_and_saves_when_let_go() {
        let (t, mut s) = setup("slide");
        let sec = SECS.iter().position(|x| *x == Sec::Appearance).unwrap();
        s.go_sec(sec);
        s.nav = false;
        let mut f = crate::desk::test_fonts();
        let area = Rect::new(0.0, 40.0, 1180.0, 1800.0);
        s.draw(&mut desk(&mut f), area, Instant::now(), &crate::theme::ColourMap::new(crate::theme::Content::Own));
        let rows = s.rows();
        let (r, _) = s.hits.iter().find(|h| matches!(h.1, Target::W { row, w, .. } if matches!(rows[row].widgets.get(w), Some(Widget::Slider { .. })))).unwrap().clone();
        // Pressed at the left end: the least; dragged to the right end: fully solid. Nothing saved yet.
        let fx = s.mouse(Mouse::Press { clicks: 1 }, r.x, r.cy());
        assert_eq!(fx.preview_opacity, Some(crate::theme::MIN_OPACITY));
        let fx = s.mouse(Mouse::Drag, r.r() + 50.0, r.cy());
        assert_eq!(fx.preview_opacity, Some(100));
        let fx = s.mouse(Mouse::Drag, r.x + r.w * 0.5, r.cy());
        let mid = fx.preview_opacity.unwrap();
        assert!(mid > 60 && mid < 80, "{mid}");
        let cfg = t.0.join("xdg/crud-code/config.json");
        assert!(!fs::read_to_string(&cfg).unwrap_or_default().contains("opacity"));
        let fx = s.mouse(Mouse::Release, r.x + r.w * 0.5, r.cy());
        assert!(fx.config_changed && fx.preview_opacity.is_none());
        assert!(fs::read_to_string(&cfg).unwrap().contains(&format!("\"opacity\": {mid}")));
        // ← steps it; Del goes back to the theme's own.
        s.key(Key::Left, Mods::default());
        assert_eq!(s.cfg.opacity, Some(mid - 2));
        s.key(Key::Del, Mods::default());
        assert_eq!(s.cfg.opacity, None);
        assert!(!fs::read_to_string(&cfg).unwrap().contains("opacity"));
    }

    #[test]
    fn the_github_login_runs_in_the_sandbox_and_stores_a_file() {
        let s = github_script(&["--ro-bind".into(), "/".into(), "/".into()], Path::new("/h/.claude-work/gh"), "work");
        assert!(s.contains("exec bwrap '--ro-bind' '/' '/' '--setenv' 'GH_CONFIG_DIR' '/h/.claude-work/gh' '--chdir' '/h/.claude-work/gh' '/bin/sh' '-c'"), "{s}");
        assert!(s.contains("--insecure-storage --with-token"));
        assert!(s.contains("stty -echo"));
    }

    #[test]
    #[ignore = "asks github.com to check a made-up token (it's refused): cargo test -- --ignored github_login_live"]
    fn github_login_live_keeps_out_of_the_keyring() {
        let root = std::env::temp_dir().join(format!("crud-gh-{}", std::process::id()));
        let acct = root.join("work-acct");
        fs::create_dir_all(acct.join("home/.config/gh")).unwrap();
        let cfg = Config {
            claude_bin: None,
            accounts: vec![Account { name: "work".into(), config_dir: Some(acct.clone()), work: true }],
            default_account: "work".into(),
            folders: vec![],
            handoff: Handoff::default(),
            sandbox: crate::config::Sandbox::default(),
            theme: None,
            font_size: None,
            zoom: None,
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            keep_awake: true,
            auto_continue: false,
            prompt_suggestions: false,
            short_skills: true,
            background_compacting: false,
            background_memory: false,
            keep_running: true,
            session_names: true,
            agent_views: false,
            command_arrows: false,
            fold_commands: false,
            sessions_tab: false,
            opens_on_sessions: false,
            remotes: Vec::new(),
            macros: Vec::new(),
            extra_usage: Vec::new(),
            computer_name: String::new(),
            tools_off: Vec::new(),
            custom_theme: None,
            text_custom_dark: Vec::new(),
            text_custom_light: Vec::new(),
            window_size: None,
            graphics: crate::config::Graphics::Auto,
            text_colours_dark: None,
            text_colours_light: None,
            contrast: None,
            terminal_colours: None,
        };
        let a = cfg.accounts[0].clone();
        let gh = acct.join("home/.config/gh");
        let p = crate::sandbox::policy(&cfg, &a, &gh, &[]).unwrap();
        let bwrap = crate::sandbox::bwrap_args(&p, &config::home(), crate::sandbox::uid());
        // In there, your own GitHub login (in the keyring) isn't found.
        let o = Command::new("bwrap").args(&bwrap).args(["--setenv", "GH_CONFIG_DIR"]).arg(&gh).args(["gh", "auth", "status"]).output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && out.contains("not logged in"), "{out}");
        // A made-up token is refused, and nothing is stored.
        let mut c = Command::new("sh").args(["-c", &github_script(&bwrap, &gh, "work")]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(b"github_pat_not_a_real_token\n\n").unwrap();
        let o = c.wait_with_output().unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        assert!(out.contains("inside the work sandbox"), "{out}");
        assert!(!gh.join("hosts.yml").exists() || !fs::read_to_string(gh.join("hosts.yml")).unwrap().contains("oauth_token"), "{out}");
        eprintln!("{out}");
        fs::remove_dir_all(&root).unwrap();
    }
}
