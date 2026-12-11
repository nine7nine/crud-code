//! Accounts and where they apply. `~/.config/crud-cli/config.json` (all of it optional):
//!
//! ```json
//! {
//!   "claude_bin": "claude",
//!   "default_account": "personal",
//!   "accounts": {
//!     "personal": { "config_dir": null },
//!     "work":     { "config_dir": "~/.claude-work" }
//!   },
//!   "folders": { "~/Github/VICINITY": "work" }
//! }
//! ```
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
}

impl Account {
    /// The directory holding this account's settings and sessions.
    pub fn dir(&self) -> PathBuf {
        self.config_dir.clone().unwrap_or_else(|| home().join(".claude"))
    }
    pub fn is_work(&self) -> bool {
        self.name == "work"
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
}

#[derive(Deserialize, Default)]
struct RawAccount {
    config_dir: Option<String>,
}

#[derive(Deserialize, Default)]
struct Raw {
    claude_bin: Option<String>,
    default_account: Option<String>,
    accounts: Option<BTreeMap<String, RawAccount>>,
    folders: Option<BTreeMap<String, String>>,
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

pub fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("crud-cli/config.json")
}

impl Config {
    pub fn load() -> Config {
        let raw: Raw = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| match serde_json::from_str(&s) {
                Ok(r) => Some(r),
                Err(e) => {
                    eprintln!("crud-cli: {}: {e}", config_path().display());
                    None
                }
            })
            .unwrap_or_default();
        let mut accounts: Vec<Account> = match raw.accounts {
            Some(map) => map.into_iter().map(|(name, a)| Account { name, config_dir: a.config_dir.as_deref().map(expand) }).collect(),
            None => {
                let mut v = vec![Account { name: "personal".into(), config_dir: None }];
                let work = home().join(".claude-work");
                if work.is_dir() {
                    v.push(Account { name: "work".into(), config_dir: Some(work) });
                }
                v
            }
        };
        if accounts.is_empty() {
            accounts.push(Account { name: "personal".into(), config_dir: None });
        }
        // Personal first, then the rest by name (stable tab order and Ctrl+Shift+T's "other").
        accounts.sort_by_key(|a| (a.name != "personal", a.name.clone()));
        let mut folders: Vec<(PathBuf, String)> = raw.folders.unwrap_or_default().into_iter().map(|(f, a)| (expand(&f), a)).collect();
        folders.sort_by_key(|(f, _)| std::cmp::Reverse(f.as_os_str().len()));
        let default_account = raw.default_account.filter(|d| accounts.iter().any(|a| &a.name == d)).unwrap_or_else(|| accounts[0].name.clone());
        Config { claude_bin: raw.claude_bin, accounts, default_account, folders }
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
            accounts: vec![Account { name: "personal".into(), config_dir: None }, Account { name: "work".into(), config_dir: Some("/w".into()) }],
            default_account: "personal".into(),
            folders: vec![("/home/u/Github/VICINITY/sub".into(), "personal".into()), ("/home/u/Github/VICINITY".into(), "work".into())],
        }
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
