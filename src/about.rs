//! The `crud_code` tool's answers: what Crud-Code can do (from its own help, commands, settings
//! pages and built-in tools, so it says what this build has) and how it stands (its accounts,
//! the asking tab, the other computers, what's switched off). Nothing secret: no logins, no keys.

use std::fmt::Write;
use std::sync::Arc;

use crate::config::{self, Config, SandboxMode, tilde};
use crate::host::{Remote, Standing};
use crate::session::Session;

/// Its keys, commands, settings pages and built-in tools.
pub fn features() -> String {
    let mut t = format!(
        "Crud-Code {}: a desktop app for Claude Code (the claude CLI, run as it is), with tabs on several accounts, scratch chats, tabs on other computers through their hosts, and built-in tools.\n\n",
        env!("CARGO_PKG_VERSION")
    );
    t.push_str(crate::ui::HELP);
    t.push_str("\n\nCommands (/ in the input box; the engine's own come after these):\n");
    for (name, about) in crate::ui::CLIENT_COMMANDS {
        let _ = writeln!(t, "/{name}: {about}");
    }
    let _ = writeln!(t, "\nSettings pages (/config): {}.", crate::settings::page_names().join(", "));
    t.push_str("\nBuilt-in tools (each can be switched off in Settings › Built-in tools):\n");
    for name in config::TOOLS {
        let (title, about, _) = crate::settings::tool_about(name);
        let _ = writeln!(t, "{name} ({title}): {about}");
    }
    t
}

/// How it stands, as tab `s` sees it: a window's tab (`hosts`: its computers), or a host's (None).
pub fn status(cfg: &Config, hosts: Option<&[Arc<Remote>]>, s: &Session) -> String {
    let mut t = format!("Crud-Code {}. Its settings: {}; its state: {}.\n", env!("CARGO_PKG_VERSION"), tilde(&config::config_path()), tilde(&config::state_dir()));
    let sandbox = |a: &config::Account| {
        let sb = cfg.sandbox_for(a);
        match sb.mode {
            SandboxMode::Off => "not sandboxed".to_string(),
            SandboxMode::HideOthers => "sandboxed: everything but the other accounts' folders".to_string(),
            SandboxMode::OwnFolders => format!(
                "sandboxed: only its own folders, its home its own ({}), its keyring and /tmp shared by its tabs and terminals; links to the browser: {}, windows: {}; sudo asks",
                tilde(&a.home_dir()),
                sb.links.key(),
                sb.windows.key()
            ),
        }
    };
    // This tab.
    let mut tab = format!("\nThis tab: the {} account ({}), in {}", s.account.name, tilde(&s.account.dir()), tilde(&s.cwd));
    if s.scratch {
        tab.push_str(if s.kept { ", a scratch chat kept" } else { ", a scratch chat (deleted when it closes unless kept)" });
    }
    if let Some(w) = &s.worktree {
        let _ = write!(tab, ", in a git worktree of {}", tilde(&w.top));
    }
    let _ = write!(tab, "; {}", if s.sandbox.is_some() { sandbox(&s.account) } else { "not sandboxed".into() });
    if !s.model.is_empty() {
        let _ = write!(tab, "; model {}", s.model);
    }
    if !s.permission_mode.is_empty() {
        let _ = write!(tab, "; permission mode {}", s.permission_mode);
    }
    t.push_str(&tab);
    t.push_str(".\n");
    if hosts.is_none() {
        let _ = writeln!(t, "It runs under the host on {} (Crud-Control), opened from a window there or on another computer.", crate::host::own_name());
    }
    // Language servers (Claude Code's LSP tool), and a C or C++ folder clangd would guess at.
    let dirs: Vec<std::path::PathBuf> = cfg.accounts.iter().map(config::Account::dir).collect();
    let servers = crate::lsp::standing(cfg, &s.account, &s.account.dir(), &dirs);
    if !servers.is_empty() {
        let _ = writeln!(t, "Language servers for this account (Settings › Claude Code):");
        for l in &servers {
            let _ = writeln!(t, "- {} ({}): {}", l.server.id, l.server.programs.join(", "), crate::lsp::say(l));
        }
    }
    if crate::lsp::no_compile_commands(&s.cwd) {
        t.push_str("This folder is C or C++ with no compile_commands.json (in it, build/ or builddir/): clangd guesses the compiler flags without one.\n");
    }
    // Accounts and folders.
    t.push_str("\nAccounts:\n");
    for a in &cfg.accounts {
        let default = if cfg.default_account == a.name { " (the default)" } else { "" };
        let _ = writeln!(t, "- {}: a {} account in {}{default}, {}", a.name, if a.is_work() { "work" } else { "personal" }, tilde(&a.dir()), sandbox(a));
    }
    if !cfg.folders.is_empty() {
        t.push_str("Folders mapped to an account:\n");
        for (f, a) in &cfg.folders {
            let _ = writeln!(t, "- {} → {a}", tilde(f));
        }
    }
    // Computers.
    let hosts = hosts.unwrap_or_default();
    if !hosts.is_empty() {
        t.push_str("\nComputers (Settings › Hosts):\n");
    }
    for r in hosts {
        let standing = match r.standing() {
            Standing::Up => "connected".to_string(),
            Standing::Off => "not running".to_string(),
            Standing::Connecting => "connecting".to_string(),
            Standing::NeedsSetup(e) => format!("not set up ({e}): Set up on Settings › Hosts"),
            Standing::Failed(e) => format!("can't connect: {e}"),
        };
        let tabs = r.tabs().len();
        let tabs = if tabs > 0 { format!(", {tabs} tab{}", if tabs == 1 { "" } else { "s" }) } else { String::new() };
        match &r.ssh {
            None => {
                let _ = writeln!(t, "- this computer's host ({}): {standing}{tabs}", r.name());
            }
            Some(addr) => {
                let at = r.found_at().filter(|f| f != addr).map(|f| format!(", found at {f} now")).unwrap_or_default();
                let _ = writeln!(t, "- {} (added as {addr}{at}): {standing}{tabs}", r.name());
            }
        }
    }
    if !hosts.is_empty() && hosts.iter().all(|r| r.ssh.is_none()) {
        t.push_str("- no other computer added\n");
    }
    // What's off.
    let _ = writeln!(t, "\nBuilt-in tools switched off: {}.", if cfg.tools_off.is_empty() { "none".to_string() } else { cfg.tools_off.join(", ") });
    let h = &cfg.handoff;
    let _ = writeln!(
        t,
        "Handoffs to work (ask_work): {}.",
        if !crate::handoff::available(cfg) {
            "off (no work account, or switched off)".to_string()
        } else {
            format!("on; asks before a task goes: {}; asks before the answer comes back: {}", yes(h.approve_out), yes(h.approve_back))
        }
    );
    t
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_what_this_build_has_and_how_it_stands() {
        let f = features();
        for has in ["/check", "/worktree", "ctrl+shift+n", "Hosts", "Built-in tools", "show_processes", "ask_scratch"] {
            assert!(f.contains(has), "{has}");
        }
        let cfg = Config::load_from(std::path::Path::new("/nonexistent/config.json"));
        let a = cfg.accounts[0].clone();
        let s = Session::new(a.clone(), "/tmp".into(), "true".into(), Arc::new(|| {}));
        let t = status(&cfg, Some(&[]), &s);
        assert!(t.contains(&format!("This tab: the {} account", a.name)), "{t}");
        assert!(t.contains("switched off: none") && !t.contains("under the host"), "{t}");
        // A host's tab says so.
        assert!(status(&cfg, None, &s).contains("under the host on"));
    }
}
