//! Accounts and where they apply. `~/.config/crud-code/config.json` (all of it optional):
//!
//! ```json
//! {
//!   "claude_bin": "claude",
//!   "default_account": "personal",
//!   "accounts": {
//!     "personal": { "config_dir": null },
//!     "work":     { "config_dir": "~/.claude-work" }
//!   },
//!   "folders": { "~/Github/VICINITY": "work" },
//!   "handoff": { "enabled": true, "approve_out": true, "approve_back": true, "returns": "full" },
//!   "reverse_scroll": false,
//!   "notifications": true,
//!   "keep_awake": true,
//!   "auto_continue": false,
//!   "prompt_suggestions": false,
//!   "session_names": true,
//!   "agent_views": false,
//!   "command_arrows": false,
//!   "fold_commands": false,
//!   "sessions_tab": true,
//!   "page_opens_on": "sessions",
//!   "theme": "Custom",
//!   "custom_theme": { "background": "#1b2b4a", "bars": "#111a2c", "accent": "#62a0ea" },
//!   "text_colours_dark": "Custom",
//!   "text_colours_custom_dark": { "keyword": "#c678dd", "string": "#98c379" },
//!   "tools": { "show_github": false },
//!   "window_size": [1180, 820],
//!   "graphics": "auto",
//!   "sandbox": {
//!     "accounts": {
//!       "work":     { "mode": "own_folders", "allow": ["~/Work/shared"], "allow_ro": ["~/Work/reference"], "sign_commits": true, "links": "ask", "windows": "never" },
//!       "personal": { "mode": "hide_others", "hide": ["~/Documents/taxes"] }
//!     }
//!   }
//! }
//! ```
//!
//! `sandbox` (Linux, bubblewrap), per account, in one of three modes:
//! - `own_folders`: its engine sees the system read-only and, of your home, only its own config
//!   directory, the tab's folder, the folders mapped to it, `allow` (read-write) and a few
//!   toolchain folders plus `allow_ro` (read-only). Its home (`~`) is its own, kept between tabs:
//!   `<account dir>/home`. `sign_commits` lets it sign through gpg-agent outside (the keys stay
//!   out); `links` ("ask", "always", "never") whether links it opens reach your browser, and
//!   `windows` whether its programs may open windows (see door.rs).
//! - `hide_others`: everything but the other accounts' directories and folders, and `hide`.
//! - `off`: everything you can see.
//!
//! An account without an entry keeps the older, global keys: work accounts `own_folders` unless
//! `"work": false`, with the global `allow`/`allow_ro`; personal ones `off`, or `hide_others` with
//! `"personal_hides_work": true`; `sign_commits` for all. An entry's missing keys come from there
//! too. Work accounts, and any account in `own_folders` (the keyring is out of reach there), get
//! their own GitHub CLI login, in their own home: `GH_CONFIG_DIR` is
//! `<account dir>/home/.config/gh` (Settings logs it in).
//!
//! An account is a Claude Code login: its own config directory (`CLAUDE_CONFIG_DIR`; null is the
//! default `~/.claude`), so its own credentials, settings, memory and session history. `folders`
//! picks the account a new tab starts on from its working directory (the longest matching prefix
//! wins); anything else uses `default_account`. Without a config file: personal is `~/.claude`, and
//! work is `~/.claude-work` when that directory exists.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub name: String,
    /// None: Claude Code's default (`~/.claude`).
    pub config_dir: Option<PathBuf>,
    /// A work account: sandboxed, and only ever reached through approved handoffs.
    pub work: bool,
}

impl Account {
    /// The directory holding this account's settings and sessions.
    pub fn dir(&self) -> PathBuf {
        self.config_dir.clone().unwrap_or_else(|| home().join(".claude"))
    }
    pub fn is_work(&self) -> bool {
        self.work
    }
    /// Its own home, which its sandbox (own_folders) shows as `~`, kept between tabs.
    pub fn home_dir(&self) -> PathBuf {
        self.dir().join("home")
    }
    /// Its GitHub CLI login (work accounts, and any in own_folders): where gh looks in its home.
    pub fn gh_dir(&self) -> PathBuf {
        self.home_dir().join(".config/gh")
    }
    /// Where this account keeps the session transcripts for `cwd` (what `--resume` picks from).
    pub fn projects_dir(&self, cwd: &Path) -> PathBuf {
        self.dir().join("projects").join(project_slug(cwd))
    }
}

/// The engine's name for a project's folder: the path with every non-alphanumeric made `-`.
pub fn project_slug(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

#[derive(Clone, Debug)]
pub struct Config {
    pub claude_bin: Option<String>,
    pub accounts: Vec<Account>,
    pub default_account: String,
    /// (folder, account name), longest folder first.
    pub folders: Vec<(PathBuf, String)>,
    pub handoff: Handoff,
    pub sandbox: Sandbox,
    /// Theme preset and font size for the window (command-line flags override them).
    pub theme: Option<String>,
    /// The colours of one's own theme ("theme": "Custom"): background, title bar and accent.
    pub custom_theme: Option<crate::theme::Appearance>,
    pub font_size: Option<f32>,
    /// Everything below the title bar, in percent (ZOOM's range; unset: 100).
    pub zoom: Option<u16>,
    /// How solid the window is, in percent (unset: the theme's own).
    pub opacity: Option<u8>,
    /// The text and code colours (theme::TEXT_COLOURS) for dark themes and for light ones (unset:
    /// the theme's own), and the contrast they're held to ("high", "highest"; unset: as they are).
    pub text_colours_dark: Option<String>,
    pub text_colours_light: Option<String>,
    /// One's own text colours ("Custom"), for dark themes and light ones: (role, colour), by
    /// theme::ROLES' names; the roles not given are the theme's own.
    pub text_custom_dark: Vec<(String, u32)>,
    pub text_custom_light: Vec<(String, u32)>,
    pub contrast: Option<String>,
    /// The terminals' colours: unset (or "standard"), the desktop terminal's palette, as programs
    /// ask, left alone by the theme, text colours and contrast; "crud-code": Crud-Code's, through
    /// the theme like the rest.
    pub terminal_colours: Option<String>,
    /// Scroll the other way from the system's setting.
    pub reverse_scroll: bool,
    /// Desktop notifications when a tab needs you (or finishes) while you're elsewhere.
    pub notifications: bool,
    /// Hold off sleep while a tab is working (not while it waits for you).
    pub keep_awake: bool,
    /// When a turn stops at the plan's limit, continue once it resets (uses plan usage).
    pub auto_continue: bool,
    /// After each reply, Claude's guess at what you'll send next, in the empty input box (Tab
    /// takes it). Off unless turned on: each guess uses plan usage.
    pub prompt_suggestions: bool,
    /// Claude's list of skills with each description cut short (`short_skills`): a smaller start
    /// to every request. On unless turned off.
    pub short_skills: bool,
    /// Claude Code compacting long conversations while idle or ahead of time, and consolidating
    /// its memory, in the background: Claude calls each, off unless turned on.
    pub background_compacting: bool,
    pub background_memory: bool,
    /// Closing the window leaves Crud-Code and its working tabs running, the window hidden until
    /// Crud-Code is started again (`keep_running`). On unless turned off.
    pub keep_running: bool,
    /// Tabs show their session's name once it has one (/rename), not their folder's
    /// (`session_names`). On unless turned off.
    pub session_names: bool,
    /// What an agent (Claude's Agent tool) reads, writes and says is in a chat of its own, not
    /// the main one (`agent_views`). Off unless turned on.
    pub agent_views: bool,
    /// A command Claude runs starts with an arrow (▾, ▸) that folds and opens it, not a dot
    /// (`command_arrows`). Off unless turned on.
    pub command_arrows: bool,
    /// Commands come folded to two rows, until opened (`fold_commands`). Off unless turned on.
    pub fold_commands: bool,
    /// The New tab page has a Sessions tab: past conversations by name (`sessions_tab`). On
    /// unless turned off.
    pub sessions_tab: bool,
    /// … and opens on it, unless on Folders (`"page_opens_on": "folders"`).
    pub opens_on_sessions: bool,
    /// Other computers whose hosts Settings › Hosts lists: addresses as ssh takes them
    /// (`remotes`).
    pub remotes: Vec<String>,
    /// What `/crud <name>` runs (`macros`; see macros.rs).
    pub macros: Vec<crate::macros::Macro>,
    /// Accounts whose tabs may go on past the plan's limit on extra usage, where the account has
    /// it on (`"extra_usage": {"work": true}`). Any other stops there (Session::extra_ok).
    pub extra_usage: Vec<String>,
    /// What other computers call this one (`computer_name`); empty: its hostname.
    pub computer_name: String,
    /// Crud-Code's own tools for Claude that are switched off (`"tools": {"show_github": false}`):
    /// left out of what its tabs are offered. Every one is on unless switched off.
    pub tools_off: Vec<String>,
    /// The window's size when it opens (--size wins), width × height.
    pub window_size: Option<(u32, u32)>,
    /// What draws the window (from the next start).
    pub graphics: Graphics,
}

/// What draws the window (`graphics`): `auto`, OpenGL (it resizes faster than Vulkan, and doesn't
/// stall on big diagrams); or either.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Graphics {
    #[default]
    Auto,
    Vulkan,
    OpenGl,
}

impl Graphics {
    pub const ALL: [Graphics; 3] = [Graphics::Auto, Graphics::Vulkan, Graphics::OpenGl];

    pub fn parse(s: &str) -> Option<Graphics> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "automatic" => Some(Graphics::Auto),
            "vulkan" => Some(Graphics::Vulkan),
            "opengl" | "gl" => Some(Graphics::OpenGl),
            _ => None,
        }
    }

    /// As config.json has it.
    pub fn key(self) -> &'static str {
        match self {
            Graphics::Auto => "auto",
            Graphics::Vulkan => "vulkan",
            Graphics::OpenGl => "opengl",
        }
    }

    /// As Settings shows it.
    pub fn label(self) -> &'static str {
        match self {
            Graphics::Auto => "Automatic",
            Graphics::Vulkan => "Vulkan",
            Graphics::OpenGl => "OpenGL",
        }
    }
}

/// Crud-Code's own tools for Claude that can be switched off (`tools`), in the settings' order.
/// (`ask_work` goes with handoffs.)
pub const TOOLS: &[&str] = &[
    "show_files",
    "show_git",
    "show_github",
    "show_table",
    "show_report",
    "show_tree",
    "show_diagram",
    "show_problems",
    "show_sanitizer",
    "show_profile",
    "show_bench",
    "show_processes",
    "show_packages",
    "show_system",
    "show_network",
    "show_json",
    "local_docs",
    "lookup",
    "crud_code",
    "ask_scratch",
    "ask_tab",
    "crud_edit",
];

/// One's own theme's colours (`custom_theme`).
pub const CUSTOM_THEME_KEYS: [&str; 3] = ["background", "bars", "accent"];

/// One's own text colours as config.json gives them: the roles it knows, with colours that read.
fn custom_text(m: Option<BTreeMap<String, String>>) -> Vec<(String, u32)> {
    m.unwrap_or_default().into_iter().filter(|(k, _)| crate::theme::ROLES.contains(&k.as_str())).filter_map(|(k, v)| Some((k, crate::theme::parse_hex(&v)?))).collect()
}

/// A colour being picked in Settings, shown before it's kept: one's own theme's (its
/// CUSTOM_THEME_KEYS' `n`-th), or a role of one's own text colours (theme::ROLES' `role`-th) for
/// light themes or dark ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Theme(usize),
    Text { light: bool, role: usize },
}

impl Config {
    /// Everything below the title bar's size, as a factor (1 unset).
    pub fn zoom(&self) -> f32 {
        self.zoom.map_or(1.0, |z| f32::from(z) / 100.0)
    }

    /// What the plan usage switches tell Claude Code, through its tabs' `--settings`.
    pub fn usage_settings(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        if self.short_skills {
            m.insert("skillListingMaxDescChars".into(), 100.into());
        }
        if !self.background_compacting {
            m.insert("idleCompaction".into(), false.into());
            m.insert("precomputeCompactionEnabled".into(), false.into());
        }
        if !self.background_memory {
            m.insert("autoDreamEnabled".into(), false.into());
        }
        m
    }

    /// As it would be with `c` picked for `p` (the window shows it while it's being picked).
    pub fn with_colour(&self, p: Pick, c: u32) -> Config {
        let mut cfg = self.clone();
        match p {
            Pick::Theme(n) => {
                let mut a = cfg.custom_theme.unwrap_or(crate::theme::Appearance { opacity: 100, ..crate::theme::Appearance::default() });
                match n {
                    0 => a.background = c,
                    1 => a.bars = c,
                    _ => a.accent = c,
                }
                cfg.custom_theme = Some(a);
            }
            Pick::Text { light, role } => {
                let list = if light { &mut cfg.text_custom_light } else { &mut cfg.text_custom_dark };
                let key = crate::theme::ROLES.get(role).copied().unwrap_or("text");
                list.retain(|(k, _)| k != key);
                list.push((key.to_string(), c));
            }
        }
        cfg
    }
}

/// The window's size when nothing says otherwise.
pub const DEFAULT_WINDOW: (u32, u32) = (1180, 820);
/// How small and how big the window's contents may be drawn, in percent (`zoom`).
pub const ZOOM: (u16, u16) = (75, 200);
/// The smallest it can be (the window's own minimum), and a sane largest.
pub const MIN_WINDOW: (u32, u32) = (480, 320);
const MAX_WINDOW: u32 = 16384;

/// A window size if it's a sane one.
pub fn window_size_ok(w: u32, h: u32) -> bool {
    (MIN_WINDOW.0..=MAX_WINDOW).contains(&w) && (MIN_WINDOW.1..=MAX_WINDOW).contains(&h)
}

/// Personal → work handoffs: a personal tab's `ask_work` tool runs a task in a work tab.
#[derive(Clone, Debug, PartialEq)]
pub struct Handoff {
    /// Offer the tool to personal tabs at all.
    pub enabled: bool,
    /// Ask before a task goes to work (the tool's permission prompt).
    pub approve_out: bool,
    /// Ask before work's answer goes back into the personal conversation.
    pub approve_back: bool,
    /// What goes back: the work turn's full answer, or only its first line.
    pub return_full: bool,
}

/// Engine sandboxing (see the header).
#[derive(Clone, Debug, PartialEq)]
pub struct Sandbox {
    /// Run work accounts' engines in the allowlist sandbox.
    pub work: bool,
    /// Extra folders a work engine may read and write.
    pub allow: Vec<PathBuf>,
    /// Extra folders (or files) a work engine may read.
    pub allow_ro: Vec<PathBuf>,
    /// Hide the work account's directory and folders from personal engines.
    pub personal_hides_work: bool,
    /// Work engines sign commits through gpg-agent outside the sandbox.
    pub sign_commits: bool,
    /// Links opened in a sandbox reach the browser (own_folders).
    pub links: Grant,
    /// Programs in a sandbox open windows (own_folders).
    pub windows: Grant,
    /// Per account, by name (overrides the keys above for it).
    pub accounts: BTreeMap<String, SandboxEntry>,
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox { work: true, allow: Vec::new(), allow_ro: Vec::new(), personal_hides_work: false, sign_commits: true, links: Grant::Ask, windows: Grant::Ask, accounts: BTreeMap::new() }
    }
}

/// Whether something a sandbox asks of the desktop is let through (door.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Ask,
    Always,
    Never,
}

impl Grant {
    pub const ALL: [Grant; 3] = [Grant::Ask, Grant::Always, Grant::Never];
    /// As config.json spells it.
    pub fn key(self) -> &'static str {
        match self {
            Grant::Ask => "ask",
            Grant::Always => "always",
            Grant::Never => "never",
        }
    }
    pub fn parse(s: &str) -> Option<Grant> {
        Grant::ALL.into_iter().find(|g| g.key() == s)
    }
    pub fn label(self) -> &'static str {
        match self {
            Grant::Ask => "Ask",
            Grant::Always => "Always",
            Grant::Never => "Never",
        }
    }
}

/// How much of the computer an account's engine sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxMode {
    /// Everything you can.
    Off,
    /// Everything but the other accounts' directories and folders (and its `hide`).
    HideOthers,
    /// Only its own folders, toolchains read-only, and its `allow`/`allow_ro`.
    OwnFolders,
}

impl SandboxMode {
    pub const ALL: [SandboxMode; 3] = [SandboxMode::Off, SandboxMode::HideOthers, SandboxMode::OwnFolders];
    /// As config.json spells it.
    pub fn key(self) -> &'static str {
        match self {
            SandboxMode::Off => "off",
            SandboxMode::HideOthers => "hide_others",
            SandboxMode::OwnFolders => "own_folders",
        }
    }
    pub fn parse(s: &str) -> Option<SandboxMode> {
        SandboxMode::ALL.into_iter().find(|m| m.key() == s)
    }
}

/// One account's sandbox, with the older global keys filled in (Config::sandbox_for).
#[derive(Clone, Debug, PartialEq)]
pub struct AccountSandbox {
    pub mode: SandboxMode,
    /// Extra folders it may read and write (own_folders).
    pub allow: Vec<PathBuf>,
    /// Extra folders or files it may read (own_folders).
    pub allow_ro: Vec<PathBuf>,
    /// More it doesn't see (hide_others; own_folders: those outside home).
    pub hide: Vec<PathBuf>,
    /// It signs commits through gpg-agent outside (own_folders).
    pub sign_commits: bool,
    /// Links it opens reach your browser (own_folders).
    pub links: Grant,
    /// Its programs open windows (own_folders).
    pub windows: Grant,
}

/// An account's entry in `sandbox.accounts`: what it sets (the rest is the global keys').
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SandboxEntry {
    pub mode: Option<SandboxMode>,
    pub allow: Option<Vec<PathBuf>>,
    pub allow_ro: Option<Vec<PathBuf>>,
    pub hide: Option<Vec<PathBuf>>,
    pub sign_commits: Option<bool>,
    pub links: Option<Grant>,
    pub windows: Option<Grant>,
}

impl Default for Handoff {
    fn default() -> Handoff {
        Handoff { enabled: true, approve_out: true, approve_back: true, return_full: true }
    }
}

#[derive(Deserialize, Default)]
struct RawSandbox {
    work: Option<bool>,
    allow: Option<Vec<String>>,
    allow_ro: Option<Vec<String>>,
    personal_hides_work: Option<bool>,
    sign_commits: Option<bool>,
    links: Option<String>,
    windows: Option<String>,
    accounts: Option<BTreeMap<String, RawSandboxEntry>>,
}

#[derive(Deserialize, Default)]
struct RawSandboxEntry {
    mode: Option<String>,
    allow: Option<Vec<String>>,
    allow_ro: Option<Vec<String>>,
    hide: Option<Vec<String>>,
    sign_commits: Option<bool>,
    links: Option<String>,
    windows: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawAccount {
    config_dir: Option<String>,
    /// "work" or "personal"; default: work if the account is named "work".
    role: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawHandoff {
    enabled: Option<bool>,
    approve_out: Option<bool>,
    approve_back: Option<bool>,
    /// "full" or "summary".
    returns: Option<String>,
}

#[derive(Deserialize, Default)]
struct RawCustomTheme {
    background: Option<String>,
    bars: Option<String>,
    accent: Option<String>,
}

#[derive(Deserialize, Default)]
struct Raw {
    claude_bin: Option<String>,
    default_account: Option<String>,
    accounts: Option<BTreeMap<String, RawAccount>>,
    folders: Option<BTreeMap<String, String>>,
    handoff: Option<RawHandoff>,
    sandbox: Option<RawSandbox>,
    theme: Option<String>,
    font_size: Option<f32>,
    zoom: Option<u16>,
    opacity: Option<u8>,
    text_colours_dark: Option<String>,
    text_colours_light: Option<String>,
    custom_theme: Option<RawCustomTheme>,
    text_colours_custom_dark: Option<BTreeMap<String, String>>,
    text_colours_custom_light: Option<BTreeMap<String, String>>,
    contrast: Option<String>,
    terminal_colours: Option<String>,
    reverse_scroll: Option<bool>,
    notifications: Option<bool>,
    keep_awake: Option<bool>,
    auto_continue: Option<bool>,
    prompt_suggestions: Option<bool>,
    short_skills: Option<bool>,
    background_compacting: Option<bool>,
    background_memory: Option<bool>,
    keep_running: Option<bool>,
    session_names: Option<bool>,
    agent_views: Option<bool>,
    command_arrows: Option<bool>,
    fold_commands: Option<bool>,
    sessions_tab: Option<bool>,
    page_opens_on: Option<String>,
    remotes: Option<Vec<String>>,
    macros: Option<Vec<serde_json::Value>>,
    extra_usage: Option<BTreeMap<String, bool>>,
    computer_name: Option<String>,
    tools: Option<BTreeMap<String, bool>>,
    window_size: Option<Vec<u32>>,
    graphics: Option<String>,
}

/// The keys an object at `path` in config.json may have (None: any, as in `accounts` and
/// `folders`, whose keys are names). Keep in step with the Raw structs above (a test checks).
pub fn known_keys(path: &[&str]) -> Option<&'static [&'static str]> {
    Some(match path {
        [] => &[
            "claude_bin",
            "default_account",
            "accounts",
            "folders",
            "handoff",
            "sandbox",
            "theme",
            "font_size",
            "zoom",
            "opacity",
            "text_colours_dark",
            "text_colours_light",
            "custom_theme",
            "text_colours_custom_dark",
            "text_colours_custom_light",
            "contrast",
            "terminal_colours",
            "reverse_scroll",
            "notifications",
            "keep_awake",
            "auto_continue",
            "prompt_suggestions",
            "short_skills",
            "background_compacting",
            "background_memory",
            "keep_running",
            "session_names",
            "agent_views",
            "command_arrows",
            "fold_commands",
            "sessions_tab",
            "page_opens_on",
            "remotes",
            "computer_name",
            "tools",
            "window_size",
            "graphics",
        ],
        ["accounts", _] => &["config_dir", "role"],
        ["tools"] => TOOLS,
        ["custom_theme"] => &CUSTOM_THEME_KEYS,
        ["text_colours_custom_dark"] | ["text_colours_custom_light"] => &crate::theme::ROLES,
        ["handoff"] => &["enabled", "approve_out", "approve_back", "returns"],
        ["sandbox"] => &["work", "allow", "allow_ro", "personal_hides_work", "sign_commits", "links", "windows", "accounts"],
        ["sandbox", "accounts", _] => &["mode", "allow", "allow_ro", "hide", "sign_commits", "links", "windows"],
        _ => return None,
    })
}

/// Whether Crud-Code can read `text` as its config: the parse it makes at start (where it fails,
/// it runs on its defaults). Err: (message, line, column).
pub fn parse_error(text: &str) -> Option<(String, usize, usize)> {
    serde_json::from_str::<Raw>(text).err().map(|e| {
        let m = e.to_string();
        let m = m.rsplit_once(" at line ").map_or(m.as_str(), |(m, _)| m).to_string();
        (m, e.line(), e.column())
    })
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `~/x` → `$HOME/x`.
pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// `$HOME/x` → `~/x`, for display.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// The app's folder names (Crud-Code was crud-cli; `migrate` copies the old folders over).
const APP: &str = "crud-code";
const OLD_APP: &str = "crud-cli";

fn config_base() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config"))
}

fn state_base() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/state"))
}

pub fn config_path() -> PathBuf {
    config_base().join(APP).join("config.json")
}

/// Where the app keeps its recents and the handoff audit log.
pub fn state_dir() -> PathBuf {
    state_base().join(APP)
}

/// Where the app keeps what it can make again (pictures waiting on disk while it runs).
pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".cache")).join(APP)
}

/// The first start as Crud-Code copies crud-cli's config and state folders over (their files,
/// permissions kept). The old folders stay where they are.
pub fn migrate() {
    for base in [config_base(), state_base()] {
        let (old, new) = (base.join(OLD_APP), base.join(APP));
        if new.exists() || !old.is_dir() {
            continue;
        }
        let copied = std::fs::create_dir_all(&new).and_then(|_| {
            for e in std::fs::read_dir(&old)?.flatten() {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    std::fs::copy(e.path(), new.join(e.file_name()))?;
                }
            }
            Ok(())
        });
        match copied {
            Ok(()) => eprintln!("crud-code: copied {} to {} (the old folder is left as it was)", tilde(&old), tilde(&new)),
            Err(e) => eprintln!("crud-code: couldn't copy {} to {}: {e}", tilde(&old), tilde(&new)),
        }
    }
}

/// An account's GitHub CLI login moves into its own home (`<account dir>/gh` before 0.28), where
/// gh finds it in its sandbox without being told.
pub fn move_gh_logins(cfg: &Config) {
    for a in &cfg.accounts {
        let (old, new) = (a.dir().join("gh"), a.gh_dir());
        if !old.is_dir() || new.exists() {
            continue;
        }
        let moved = crate::door::make_private(&a.home_dir()).and_then(|_| std::fs::create_dir_all(new.parent().unwrap_or(&new))).and_then(|_| std::fs::rename(&old, &new));
        if let Err(e) = moved {
            eprintln!("crud-code: couldn't move {} to {}: {e}", tilde(&old), tilde(&new));
        }
    }
}

impl Config {
    /// The terminals' colours are the desktop terminal's (not Crud-Code's).
    pub fn terminal_standard(&self) -> bool {
        self.terminal_colours.as_deref() != Some("crud-code")
    }

    /// Does `account`'s colour (work's, or the accent) fail to say which account it is?
    pub fn colour_shared(&self, account: &Account) -> bool {
        self.accounts.iter().filter(|a| a.is_work() == account.is_work()).count() > 1
    }

    pub fn load() -> Config {
        Config::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Config {
        let raw: Raw = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| match serde_json::from_str(&s) {
                Ok(r) => Some(r),
                Err(e) => {
                    eprintln!("crud-code: {}: {e}", path.display());
                    None
                }
            })
            .unwrap_or_default();
        let mut accounts: Vec<Account> = match raw.accounts {
            Some(map) => map
                .into_iter()
                .map(|(name, a)| {
                    let work = a.role.as_deref().map_or(name == "work", |r| r == "work");
                    Account { name, config_dir: a.config_dir.as_deref().map(expand), work }
                })
                .collect(),
            None => {
                let mut v = vec![Account { name: "personal".into(), config_dir: None, work: false }];
                let work = home().join(".claude-work");
                if work.is_dir() {
                    v.push(Account { name: "work".into(), config_dir: Some(work), work: true });
                }
                v
            }
        };
        if accounts.is_empty() {
            accounts.push(Account { name: "personal".into(), config_dir: None, work: false });
        }
        // Personal first, then the rest by name (stable tab order and Ctrl+Shift+T's "other").
        accounts.sort_by_key(|a| (a.name != "personal", a.name.clone()));
        let mut folders: Vec<(PathBuf, String)> = raw.folders.unwrap_or_default().into_iter().map(|(f, a)| (expand(&f), a)).collect();
        folders.sort_by_key(|(f, _)| std::cmp::Reverse(f.as_os_str().len()));
        let default_account = raw.default_account.filter(|d| accounts.iter().any(|a| &a.name == d)).unwrap_or_else(|| accounts[0].name.clone());
        let h = raw.handoff.unwrap_or_default();
        let d = Handoff::default();
        let handoff = Handoff {
            enabled: h.enabled.unwrap_or(d.enabled),
            approve_out: h.approve_out.unwrap_or(d.approve_out),
            approve_back: h.approve_back.unwrap_or(d.approve_back),
            return_full: h.returns.as_deref().map_or(d.return_full, |r| r != "summary"),
        };
        let sb = raw.sandbox.unwrap_or_default();
        let sandbox = Sandbox {
            work: sb.work.unwrap_or(true),
            allow: sb.allow.unwrap_or_default().iter().map(|p| expand(p)).collect(),
            allow_ro: sb.allow_ro.unwrap_or_default().iter().map(|p| expand(p)).collect(),
            personal_hides_work: sb.personal_hides_work.unwrap_or(false),
            sign_commits: sb.sign_commits.unwrap_or(true),
            links: sb.links.as_deref().and_then(Grant::parse).unwrap_or(Grant::Ask),
            windows: sb.windows.as_deref().and_then(Grant::parse).unwrap_or(Grant::Ask),
            accounts: sb
                .accounts
                .unwrap_or_default()
                .into_iter()
                .map(|(name, e)| {
                    let paths = |v: Option<Vec<String>>| v.map(|v| v.iter().map(|p| expand(p)).collect());
                    // An unknown mode is left to the default (Settings won't write one).
                    let grant = |g: Option<String>| g.as_deref().and_then(Grant::parse);
                    let entry = SandboxEntry {
                        mode: e.mode.as_deref().and_then(SandboxMode::parse),
                        allow: paths(e.allow),
                        allow_ro: paths(e.allow_ro),
                        hide: paths(e.hide),
                        sign_commits: e.sign_commits,
                        links: grant(e.links),
                        windows: grant(e.windows),
                    };
                    (name, entry)
                })
                .collect(),
        };
        Config {
            claude_bin: raw.claude_bin,
            accounts,
            default_account,
            folders,
            handoff,
            sandbox,
            theme: raw.theme,
            font_size: raw.font_size,
            zoom: raw.zoom.filter(|z| (ZOOM.0..=ZOOM.1).contains(z)),
            opacity: raw.opacity.map(|o| o.clamp(crate::theme::MIN_OPACITY, 100)),
            text_colours_dark: raw.text_colours_dark,
            text_colours_light: raw.text_colours_light,
            custom_theme: raw.custom_theme.map(|m| {
                let d = crate::theme::Appearance::default();
                let at = |v: Option<String>, or: u32| v.as_deref().and_then(crate::theme::parse_hex).unwrap_or(or);
                crate::theme::Appearance { background: at(m.background, d.background), bars: at(m.bars, d.bars), accent: at(m.accent, d.accent), opacity: 100 }
            }),
            text_custom_dark: custom_text(raw.text_colours_custom_dark),
            text_custom_light: custom_text(raw.text_colours_custom_light),
            contrast: raw.contrast,
            terminal_colours: raw.terminal_colours,
            reverse_scroll: raw.reverse_scroll.unwrap_or(false),
            notifications: raw.notifications.unwrap_or(true),
            keep_awake: raw.keep_awake.unwrap_or(true),
            auto_continue: raw.auto_continue.unwrap_or(false),
            prompt_suggestions: raw.prompt_suggestions.unwrap_or(false),
            short_skills: raw.short_skills.unwrap_or(true),
            background_compacting: raw.background_compacting.unwrap_or(false),
            background_memory: raw.background_memory.unwrap_or(false),
            keep_running: raw.keep_running.unwrap_or(true),
            session_names: raw.session_names.unwrap_or(true),
            agent_views: raw.agent_views.unwrap_or(false),
            command_arrows: raw.command_arrows.unwrap_or(false),
            fold_commands: raw.fold_commands.unwrap_or(false),
            sessions_tab: raw.sessions_tab.unwrap_or(true),
            opens_on_sessions: raw.sessions_tab != Some(false) && raw.page_opens_on.as_deref() != Some("folders"),
            remotes: raw.remotes.unwrap_or_default(),
            macros: crate::macros::parse(&raw.macros.unwrap_or_default()),
            extra_usage: raw.extra_usage.unwrap_or_default().into_iter().filter(|(_, on)| *on).map(|(name, _)| name).collect(),
            computer_name: raw.computer_name.map(|n| n.trim().to_string()).unwrap_or_default(),
            tools_off: raw.tools.unwrap_or_default().into_iter().filter(|(name, on)| !on && TOOLS.contains(&name.as_str())).map(|(name, _)| name).collect(),
            window_size: raw.window_size.filter(|v| v.len() == 2 && window_size_ok(v[0], v[1])).map(|v| (v[0], v[1])),
            graphics: raw.graphics.as_deref().and_then(Graphics::parse).unwrap_or_default(),
        }
    }

    /// Account `name`'s tabs may use extra usage past the plan's limit.
    pub fn extra_usage_ok(&self, name: &str) -> bool {
        self.extra_usage.iter().any(|n| n == name)
    }

    pub fn account(&self, name: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.name == name)
    }

    /// `a`'s sandbox: its own entry, over what the older global keys give it.
    pub fn sandbox_for(&self, a: &Account) -> AccountSandbox {
        let g = &self.sandbox;
        let base = if a.is_work() {
            AccountSandbox {
                mode: if g.work { SandboxMode::OwnFolders } else { SandboxMode::Off },
                allow: g.allow.clone(),
                allow_ro: g.allow_ro.clone(),
                hide: Vec::new(),
                sign_commits: g.sign_commits,
                links: g.links,
                windows: g.windows,
            }
        } else {
            AccountSandbox {
                mode: if g.personal_hides_work { SandboxMode::HideOthers } else { SandboxMode::Off },
                allow: Vec::new(),
                allow_ro: Vec::new(),
                hide: Vec::new(),
                sign_commits: g.sign_commits,
                links: g.links,
                windows: g.windows,
            }
        };
        let Some(e) = g.accounts.get(&a.name) else { return base };
        AccountSandbox {
            mode: e.mode.unwrap_or(base.mode),
            allow: e.allow.clone().unwrap_or(base.allow),
            allow_ro: e.allow_ro.clone().unwrap_or(base.allow_ro),
            hide: e.hide.clone().unwrap_or(base.hide),
            sign_commits: e.sign_commits.unwrap_or(base.sign_commits),
            links: e.links.unwrap_or(base.links),
            windows: e.windows.unwrap_or(base.windows),
        }
    }

    /// The account a tab in `cwd` starts on.
    pub fn account_for(&self, cwd: &Path) -> &Account {
        let name = self.folders.iter().find(|(f, _)| cwd.starts_with(f)).map(|(_, a)| a.as_str()).unwrap_or(&self.default_account);
        self.account(name).unwrap_or(&self.accounts[0])
    }

    /// The next account after `name` (for "open a tab on the other account").
    pub fn other(&self, name: &str) -> &Account {
        let i = self.accounts.iter().position(|a| a.name == name).unwrap_or(0);
        &self.accounts[(i + 1) % self.accounts.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            claude_bin: None,
            accounts: vec![Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: Some("/w".into()), work: true }],
            default_account: "personal".into(),
            folders: vec![("/home/u/Github/VICINITY/sub".into(), "personal".into()), ("/home/u/Github/VICINITY".into(), "work".into())],
            handoff: Handoff::default(),
            sandbox: Sandbox::default(),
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
            sessions_tab: true,
            opens_on_sessions: true,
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
        }
    }

    #[test]
    fn grants_are_read_per_account_with_ask_by_default() {
        let dir = std::env::temp_dir().join(format!("crud-grants-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"accounts": {"work": {"config_dir": "/w", "role": "work"}}, "sandbox": {"windows": "never", "accounts": {"work": {"links": "always", "windows": "bogus"}}}}"#)
            .unwrap();
        let c = Config::load_from(&path);
        let w = c.sandbox_for(c.account("work").unwrap());
        assert_eq!((w.links, w.windows), (Grant::Always, Grant::Never));
        assert_eq!(c.account("work").unwrap().gh_dir(), PathBuf::from("/w/home/.config/gh"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_github_login_moves_into_the_accounts_home() {
        let dir = std::env::temp_dir().join(format!("crud-ghmove-{}", std::process::id()));
        let acct = dir.join(".claude-work");
        std::fs::create_dir_all(acct.join("gh")).unwrap();
        std::fs::write(acct.join("gh/hosts.yml"), "github.com: {}").unwrap();
        let mut c = Config::load_from(&dir.join("none.json"));
        c.accounts = vec![Account { name: "work".into(), config_dir: Some(acct.clone()), work: true }];
        move_gh_logins(&c);
        assert_eq!(std::fs::read_to_string(acct.join("home/.config/gh/hosts.yml")).unwrap(), "github.com: {}");
        assert!(!acct.join("gh").exists());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(acct.join("home")).unwrap().permissions().mode() & 0o777, 0o700);
        // Once moved, nothing more happens.
        move_gh_logins(&c);
        assert!(acct.join("home/.config/gh/hosts.yml").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn roles_and_handoff_settings_load() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(&p, r#"{"accounts": {"me": {}, "acme": {"config_dir": "/x", "role": "work"}}, "handoff": {"approve_back": false, "returns": "summary"}}"#).unwrap();
        let c = Config::load_from(&p);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(c.account("acme").unwrap().is_work());
        assert!(!c.account("me").unwrap().is_work());
        assert!(c.handoff.enabled && c.handoff.approve_out && !c.handoff.approve_back && !c.handoff.return_full);
    }

    #[test]
    fn each_account_gets_its_sandbox_from_its_entry_over_the_older_keys() {
        let mut c = cfg();
        let (personal, work) = (c.accounts[0].clone(), c.accounts[1].clone());
        // Nothing set: work keeps to its own folders, personal sees everything.
        assert_eq!(c.sandbox_for(&work).mode, SandboxMode::OwnFolders);
        assert_eq!(c.sandbox_for(&personal).mode, SandboxMode::Off);
        // The older global keys still say the same.
        c.sandbox.work = false;
        c.sandbox.personal_hides_work = true;
        c.sandbox.allow = vec!["/shared".into()];
        assert_eq!(c.sandbox_for(&work).mode, SandboxMode::Off);
        assert_eq!(c.sandbox_for(&personal).mode, SandboxMode::HideOthers);
        // An entry wins for what it sets; the rest still comes from them.
        c.sandbox.accounts.insert("work".into(), SandboxEntry { mode: Some(SandboxMode::OwnFolders), allow_ro: Some(vec!["/docs".into()]), ..Default::default() });
        let w = c.sandbox_for(&work);
        assert_eq!((w.mode, w.allow, w.allow_ro, w.sign_commits), (SandboxMode::OwnFolders, vec![PathBuf::from("/shared")], vec![PathBuf::from("/docs")], true));
        assert!(c.sandbox_for(&personal).allow.is_empty(), "the global lists are work's");
    }

    #[test]
    fn tools_are_on_unless_switched_off() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(&p, r#"{"tools": {"show_github": false, "show_git": true, "show_nothing": false}}"#).unwrap();
        let c = Config::load_from(&p);
        std::fs::write(&p, "{}").unwrap();
        let none = Config::load_from(&p);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(c.tools_off, vec!["show_github".to_string()], "only real tools, only those off");
        assert!(none.tools_off.is_empty());
        // Every one the settings can switch is one the editor knows.
        assert_eq!(known_keys(&["tools"]), Some(TOOLS));
    }

    #[test]
    fn tabs_show_session_names_unless_turned_off() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        let on = |text: &str| {
            std::fs::write(&p, text).unwrap();
            Config::load_from(&p).session_names
        };
        let got = [on("{}"), on(r#"{"session_names": false}"#), on(r#"{"session_names": true}"#)];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [true, false, true]);
        assert!(known_keys(&[]).unwrap().contains(&"session_names"), "the editor knows it");
    }

    #[test]
    fn commands_look_as_they_did_unless_asked() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-commands-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        let got = ["{}", r#"{"command_arrows": true}"#, r#"{"fold_commands": true}"#].map(|text| {
            std::fs::write(&p, text).unwrap();
            let c = Config::load_from(&p);
            (c.command_arrows, c.fold_commands)
        });
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [(false, false), (true, false), (false, true)]);
        assert!(["command_arrows", "fold_commands"].iter().all(|k| known_keys(&[]).unwrap().contains(k)), "the editor knows them");
    }

    #[test]
    fn agent_views_is_off_unless_turned_on() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-agents-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        let on = |text: &str| {
            std::fs::write(&p, text).unwrap();
            Config::load_from(&p).agent_views
        };
        let got = [on("{}"), on(r#"{"agent_views": true}"#), on(r#"{"agent_views": false}"#)];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [false, true, false]);
        assert!(known_keys(&[]).unwrap().contains(&"agent_views"), "the editor knows it");
    }

    #[test]
    fn the_sessions_tab_is_on_and_first_unless_turned_off() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        let load = |text: &str| {
            std::fs::write(&p, text).unwrap();
            let c = Config::load_from(&p);
            (c.sessions_tab, c.opens_on_sessions)
        };
        let got = [
            load("{}"),
            load(r#"{"sessions_tab": true}"#),
            load(r#"{"sessions_tab": true, "page_opens_on": "sessions"}"#),
            load(r#"{"page_opens_on": "folders"}"#),
            load(r#"{"sessions_tab": false}"#),
            // A page can't open on a tab it doesn't have.
            load(r#"{"sessions_tab": false, "page_opens_on": "sessions"}"#),
        ];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, [(true, true), (true, true), (true, true), (true, false), (false, false), (false, false)]);
        for k in ["sessions_tab", "page_opens_on"] {
            assert!(known_keys(&[]).unwrap().contains(&k), "the editor knows {k}");
        }
    }

    #[test]
    fn every_known_key_is_one_the_loader_reads() {
        // A key the loader reads rejects a value of the wrong kind; one it ignores doesn't.
        let wrong = serde_json::json!([[[]]]);
        let check = |path: &[&str], wrap: &dyn Fn(serde_json::Value) -> serde_json::Value| {
            for k in known_keys(path).unwrap() {
                let v = wrap(serde_json::json!({ *k: wrong.clone() }));
                assert!(parse_error(&v.to_string()).is_some(), "{path:?}.{k} isn't read");
            }
            assert!(parse_error(&wrap(serde_json::json!({"not_a_key": wrong.clone()})).to_string()).is_none());
        };
        check(&[], &|v| v);
        check(&["accounts", "x"], &|v| serde_json::json!({"accounts": {"x": v}}));
        check(&["handoff"], &|v| serde_json::json!({"handoff": v}));
        check(&["sandbox"], &|v| serde_json::json!({"sandbox": v}));
        check(&["sandbox", "accounts", "x"], &|v| serde_json::json!({"sandbox": {"accounts": {"x": v}}}));
        check(&["custom_theme"], &|v| serde_json::json!({"custom_theme": v}));
        // (One's own text colours are a map of colours: anything in it is read.)
        for set in ["text_colours_custom_dark", "text_colours_custom_light"] {
            for k in known_keys(&[set]).unwrap() {
                assert!(parse_error(&serde_json::json!({ set: { *k: wrong.clone() } }).to_string()).is_some(), "{set}.{k} isn't read");
            }
        }
        assert!(known_keys(&["folders"]).is_none());
    }

    #[test]
    fn ones_own_colours_load_and_a_pick_shows_before_its_kept() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(
            &p,
            r##"{"theme": "Custom", "custom_theme": {"background": "#202020", "accent": "#f80"},
                "text_colours_custom_dark": {"keyword": "#123456", "string": "not a colour", "nonsense": "#ffffff"}}"##,
        )
        .unwrap();
        let c = Config::load_from(&p);
        std::fs::remove_dir_all(&dir).unwrap();
        let def = crate::theme::Appearance::default();
        // What's missing or unreadable is left to the default.
        assert_eq!(c.custom_theme, Some(crate::theme::Appearance { background: 0x202020, bars: def.bars, accent: 0xff8800, opacity: 100 }));
        assert_eq!(c.text_custom_dark, vec![("keyword".to_string(), 0x123456)]);
        assert!(c.text_custom_light.is_empty());
        // A colour being picked: in a copy, over what's there.
        let t = c.with_colour(Pick::Theme(1), 0x0a0b0c);
        assert_eq!(t.custom_theme.map(|a| (a.background, a.bars)), Some((0x202020, 0x0a0b0c)));
        let k = c.with_colour(Pick::Text { light: false, role: 4 }, 0x654321).with_colour(Pick::Text { light: true, role: 0 }, 0x010203);
        assert_eq!(k.text_custom_dark, vec![("keyword".to_string(), 0x654321)]);
        assert_eq!(k.text_custom_light, vec![("text".to_string(), 0x010203)]);
        assert_eq!(c.text_custom_dark, vec![("keyword".to_string(), 0x123456)], "the config itself is as it was");
    }

    #[test]
    fn sandbox_entries_load_and_an_unknown_mode_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("crud-cfg-sb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(
            &p,
            r#"{"accounts": {"me": {}, "acme": {"config_dir": "/x", "role": "work"}}, "sandbox": {"accounts": {"me": {"mode": "own_folders", "hide": ["/srv/x"]}, "acme": {"mode": "sideways"}}}}"#,
        )
        .unwrap();
        let c = Config::load_from(&p);
        std::fs::remove_dir_all(&dir).unwrap();
        let me = c.sandbox_for(c.account("me").unwrap());
        assert_eq!((me.mode, me.hide), (SandboxMode::OwnFolders, vec![PathBuf::from("/srv/x")]));
        assert_eq!(c.sandbox_for(c.account("acme").unwrap()).mode, SandboxMode::OwnFolders);
    }

    #[test]
    fn the_longest_folder_prefix_picks_the_account() {
        let c = cfg();
        assert_eq!(c.account_for(Path::new("/home/u/Github/VICINITY/api")).name, "work");
        assert_eq!(c.account_for(Path::new("/home/u/Github/VICINITY/sub/x")).name, "personal");
        assert_eq!(c.account_for(Path::new("/home/u/Github/crud-cli")).name, "personal");
        // A prefix by characters isn't a prefix by path.
        assert_eq!(c.account_for(Path::new("/home/u/Github/VICINITY2")).name, "personal");
    }

    #[test]
    fn each_account_keeps_its_own_transcripts() {
        let c = cfg();
        let cwd = Path::new("/home/u/Github/Chiguiro-codex");
        assert_eq!(c.accounts[1].projects_dir(cwd), Path::new("/w/projects/-home-u-Github-Chiguiro-codex"));
        assert!(c.accounts[0].projects_dir(cwd).ends_with(".claude/projects/-home-u-Github-Chiguiro-codex"));
    }

    #[test]
    fn other_cycles_through_accounts() {
        let c = cfg();
        assert_eq!(c.other("personal").name, "work");
        assert_eq!(c.other("work").name, "personal");
    }
}
