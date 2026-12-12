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
//!   "window_size": [1180, 820],
//!   "sandbox": {
//!     "work": true,
//!     "allow": ["~/Work/shared"],
//!     "allow_ro": ["~/Work/reference"],
//!     "personal_hides_work": false,
//!     "sign_commits": true
//!   }
//! }
//! ```
//!
//! `sandbox` (Linux, bubblewrap): a work account's engine sees the system read-only and, of your
//! home, only its own config directory, the tab's folder, the folders mapped to it, `allow`
//! (read-write) and a few toolchain folders plus `allow_ro` (read-only). `personal_hides_work`
//! hides the work account's directory and folders from personal engines. `sign_commits` lets work
//! engines sign through gpg-agent outside (the keys stay out). Work engines get their own GitHub
//! CLI login: `GH_CONFIG_DIR` is `<account dir>/gh` (Settings → Work & handoffs logs it in).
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
    pub font_size: Option<f32>,
    /// How solid the window is, in percent (unset: the theme's own).
    pub opacity: Option<u8>,
    /// Scroll the other way from the system's setting.
    pub reverse_scroll: bool,
    /// Desktop notifications when a tab needs you (or finishes) while you're elsewhere.
    pub notifications: bool,
    /// The window's size when it opens (--size wins), width × height.
    pub window_size: Option<(u32, u32)>,
    /// The sidebar's width, in points (SIDEBAR_WIDTH; unset: SIDEBAR_DEFAULT).
    pub sidebar_width: Option<u32>,
}

/// The window's size when nothing says otherwise.
pub const DEFAULT_WINDOW: (u32, u32) = (1180, 820);
/// The smallest it can be (the window's own minimum), and a sane largest.
pub const MIN_WINDOW: (u32, u32) = (480, 320);
const MAX_WINDOW: u32 = 16384;

/// The sidebar's width (points): its default, and what it may be.
pub const SIDEBAR_DEFAULT: u32 = 280;
pub const SIDEBAR_WIDTH: std::ops::RangeInclusive<u32> = 180..=600;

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
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox { work: true, allow: Vec::new(), allow_ro: Vec::new(), personal_hides_work: false, sign_commits: true }
    }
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
struct Raw {
    claude_bin: Option<String>,
    default_account: Option<String>,
    accounts: Option<BTreeMap<String, RawAccount>>,
    folders: Option<BTreeMap<String, String>>,
    handoff: Option<RawHandoff>,
    sandbox: Option<RawSandbox>,
    theme: Option<String>,
    font_size: Option<f32>,
    opacity: Option<u8>,
    reverse_scroll: Option<bool>,
    notifications: Option<bool>,
    window_size: Option<Vec<u32>>,
    sidebar_width: Option<u32>,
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

impl Config {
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
        };
        Config { claude_bin: raw.claude_bin, accounts, default_account, folders, handoff, sandbox, theme: raw.theme, font_size: raw.font_size, opacity: raw.opacity.map(|o| o.clamp(crate::theme::MIN_OPACITY, 100)), reverse_scroll: raw.reverse_scroll.unwrap_or(false), notifications: raw.notifications.unwrap_or(true), window_size: raw.window_size.filter(|v| v.len() == 2 && window_size_ok(v[0], v[1])).map(|v| (v[0], v[1])), sidebar_width: raw.sidebar_width.filter(|w| SIDEBAR_WIDTH.contains(w)) }
    }

    pub fn account(&self, name: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.name == name)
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
            opacity: None,
            reverse_scroll: false,
            notifications: true,
            window_size: None,
            sidebar_width: None,
        }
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
