//! Engine sandboxes (Linux, bubblewrap).
//!
//! Each account picks how much its engine sees (config.rs: `sandbox`). In `own_folders` (work
//! accounts' default) its engine runs on an allowlist: the system read-only; its own home as `$HOME`
//! (`<account dir>/home`, kept between tabs: what it logs into stays logged in, apart from yours);
//! the account's own `/tmp` and `/run/user/<uid>`; then, bound back in, its own config directory, the tab's folder
//! (and `--add-dir`s), the folders mapped to it and `sandbox.allow` read-write, and toolchains, git's
//! config and `sandbox.allow_ro` read-only. Its processes get their own PID namespace: without it,
//! `/proc/<pid>/cwd` of a personal engine would reach past the mounts.
//!
//! Commits are signed as outside (`sandbox.sign_commits`): gpg-agent's restricted ("extra")
//! socket is bound in where gpg looks for the agent, with the public keyring and gpg's options
//! read-only. The agent outside does the signing and asks for the passphrase on the desktop; the
//! secret keys never enter the sandbox, and the extra socket can't export or change them.
//! The session bus and ssh-agent stay out (so does the keyring behind them). Links and windows
//! go through Crud-Code (door.rs).
//!
//! An account's sandboxes are one place, as long as Crud-Code runs: its engines and terminals share
//! one user namespace (so one kernel keyring: a vault unlocked in its terminal is unlocked for its
//! Claude), and an allowlist's `/tmp` and `/run/user/<uid>` are the account's own folders, not
//! each process's (an agent started in one is reached from the others). See [`Shared`].
//!
//! In `hide_others` an engine sees everything but the other accounts' directories and folders
//! (and its own `hide` list); in `off` (personal accounts' default), everything.
//!
//! bwrap creates missing mount points on the real filesystem for some layouts, so only paths that
//! exist are ever bound or hidden.

use std::path::{Path, PathBuf};

use crate::config::{Account, Config, SandboxMode, home, tilde};

/// Read-only by default (relative to `$HOME`; the ones that exist): the engine itself, language
/// toolchains, shell and git configuration.
const TOOLCHAINS: &[&str] = &[
    ".local/bin",
    ".local/share/claude",
    ".cargo",
    ".rustup",
    "go",
    ".npm",
    ".nvm",
    ".bun",
    ".deno",
    ".yarn",
    ".dotnet",
    ".nuget",
    // PowerShell's modules and scripts, and its profile: one setup for every account. Its history
    // (PSReadLine) is each account's own, in its home.
    ".local/share/powershell/Modules",
    ".local/share/powershell/Scripts",
    ".local/share/powershell/Help",
    ".config/powershell",
    ".local/share/uv",
    ".gitconfig",
    ".config/git",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".inputrc",
    ".ssh/known_hosts",
];

/// The shell's start-up files that [`sourced`] looks through.
const SHELL_RC: &[&str] = &[".bashrc", ".bash_profile", ".profile"];

/// The `~/.bash…` files the shell's start-up files name (`source ~/.bash_aliases`, completions…),
/// so a sandboxed shell finds what its own `.bashrc` pulls in. Its history never.
fn sourced(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for rc in SHELL_RC {
        let Ok(text) = std::fs::read_to_string(home.join(rc)) else { continue };
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            for word in line.split(|c: char| c.is_whitespace() || ";&|()[]=\"'`".contains(c)) {
                let rest = ["~/", "$HOME/", "${HOME}/"].iter().find_map(|p| word.strip_prefix(p));
                let Some(name) = rest.map(|r| r.trim_end_matches(['"', '\'', ';'])) else { continue };
                let first = name.split('/').next().unwrap_or("");
                if first.starts_with(".bash") && !first.starts_with(".bash_history") && !name.contains("..") && !out.contains(&home.join(name)) {
                    out.push(home.join(name));
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Allowlist: nothing of home but what's bound.
    Allow,
    /// Everything but the hidden paths.
    Hide,
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub kind: Kind,
    pub rw: Vec<PathBuf>,
    pub ro: Vec<PathBuf>,
    pub hide: Vec<PathBuf>,
    /// Commit signing through the agent outside.
    pub gpg: Option<Gpg>,
    /// Its own home, shown as `$HOME` (an allowlist's; else `$HOME` is empty).
    pub home: Option<PathBuf>,
    /// What it shares with its account's other sandboxes.
    pub shared: Shared,
}

/// What an account's sandboxes share (each part only if it could be made; else that part is each
/// sandbox's own, as before).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shared {
    /// Its user namespace, as a path Crud-Code's own descriptor of it is opened by
    /// (`/proc/<pid>/fd/<n>`): bwrap joins it rather than making one of its own.
    pub ns: Option<String>,
    /// Its `/tmp` (in the system's /tmp: gone at a restart) and `/run/user/<uid>` (in yours).
    pub tmp: Option<PathBuf>,
    pub run: Option<PathBuf>,
}

/// The namespaces made so far, by account: kept open while Crud-Code runs (a namespace lives as
/// long as something holds it, so its keyring does too).
static NAMESPACES: std::sync::Mutex<Vec<(String, std::fs::File)>> = std::sync::Mutex::new(Vec::new());

/// Where bwrap is given the namespace to join.
const NS_FD: &str = "9";

/// A user namespace of its own for `account`'s sandboxes, made once: bwrap makes it (as it would
/// for one sandbox) with a shell that says its pid and waits; Crud-Code opens the namespace and
/// lets the shell go.
fn namespace(account: &str) -> Option<String> {
    use std::io::BufRead;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};
    let mut held = NAMESPACES.lock().ok()?;
    let path = |f: &std::fs::File| format!("/proc/{}/fd/{}", std::process::id(), f.as_raw_fd());
    if let Some((_, f)) = held.iter().find(|(a, _)| a == account) {
        return Some(path(f));
    }
    let mut c = Command::new("bwrap")
        .args(["--unshare-user", "--die-with-parent", "--ro-bind", "/", "/", "/bin/sh", "-c", "echo $$; read x"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut line = String::new();
    let _ = c.stdout.take().map(|o| std::io::BufReader::new(o).read_line(&mut line));
    // (The shell is waiting on its input, so its pid is still its own.)
    let ns = line.trim().parse::<u32>().ok().and_then(|pid| std::fs::File::open(format!("/proc/{pid}/ns/user")).ok());
    drop(c.stdin.take());
    let _ = c.wait();
    let mine = std::fs::metadata("/proc/self/ns/user").ok()?.ino();
    let f = ns.filter(|f| f.metadata().is_ok_and(|m| m.ino() != mine))?;
    let p = path(&f);
    held.push((account.to_string(), f));
    Some(p)
}

/// `account`'s shared `/tmp` and `/run/user/<uid>` folders, made if they aren't there (only
/// yours). /tmp is everyone's, so its `crud-code-<uid>` must already be yours if it's there.
fn shared_dirs(account: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let name: String = account.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let uid = uid();
    let top = PathBuf::from(format!("/tmp/crud-code-{uid}"));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&top);
    let ours = std::fs::symlink_metadata(&top).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0);
    let tmp = Some(top.join(&name)).filter(|d| ours && crate::door::make_private(d).is_ok());
    let run =
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute()).map(|d| d.join("crud-code").join("accounts").join(&name)).filter(|d| crate::door::make_private(d).is_ok());
    (tmp, run)
}

/// The program that starts a sandbox with `args` ([`bwrap_args`]): bwrap, or a shell that opens
/// the account's namespace for it first.
pub fn program(args: &[String]) -> &'static str {
    if args.first().is_some_and(|a| a == "-c") { "/bin/sh" } else { "bwrap" }
}

impl Policy {
    /// Whether the sandboxed engine can read `path` (canonical): for an allowlist, what's bound
    /// and the system outside home, /tmp and the runtime dir; otherwise all but what's hidden.
    pub fn sees(&self, path: &Path, home: &Path, uid: u32) -> bool {
        if self.hide.iter().any(|h| path.starts_with(h)) {
            return false;
        }
        match self.kind {
            Kind::Hide => true,
            Kind::Allow => self.rw.iter().chain(&self.ro).any(|x| path.starts_with(x)) || !(path.starts_with(home) || path.starts_with("/tmp") || path.starts_with(format!("/run/user/{uid}"))),
        }
    }
}

/// gpg-agent, reached through its restricted socket.
#[derive(Clone, Debug, PartialEq)]
pub struct Gpg {
    /// gpg's home, and the public files in it (bound read-only).
    pub home: PathBuf,
    pub public: Vec<PathBuf>,
    /// Where gpg looks for the agent, and the restricted socket bound there.
    pub socket: PathBuf,
    pub extra: PathBuf,
}

/// From gpg's home: public keys, trust and options. Never `private-keys-v1.d` (the secret keys)
/// or `openpgp-revocs.d` (revocation certificates).
const GPG_PUBLIC: &[&str] = &["pubring.kbx", "pubring.gpg", "trustdb.gpg", "gpg.conf", "common.conf", "tofu.db"];

/// The agent's sockets and gpg's public files, if gpg is set up (starting the agent if its
/// socket isn't there yet).
pub fn probe_gpg() -> Option<Gpg> {
    let dirs = || -> Option<Vec<(String, PathBuf)>> {
        let o = std::process::Command::new("gpgconf").arg("--list-dirs").stderr(std::process::Stdio::null()).output().ok()?;
        Some(String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_string(), PathBuf::from(unescape(v)))).collect())
    };
    let d = dirs()?;
    let get = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, p)| p.clone());
    let (home, socket, extra) = (get("homedir")?, get("agent-socket")?, get("agent-extra-socket")?);
    if !is_socket(&extra) {
        let _ = std::process::Command::new("gpgconf").args(["--launch", "gpg-agent"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    }
    let public: Vec<PathBuf> = GPG_PUBLIC.iter().map(|f| home.join(f)).filter(|p| p.is_file()).collect();
    (is_socket(&extra) && public.iter().any(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("pubring")))).then_some(Gpg { home, public, socket, extra })
}

fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket())
}

/// gpgconf's `%XX` escapes.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn available() -> bool {
    which("bwrap").is_some()
}

pub fn which(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(bin)).find(|f| f.is_file()))
}

/// Keep the paths that exist, canonical, without duplicates.
fn existing(v: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in v {
        if let Ok(c) = std::fs::canonicalize(&p)
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

/// Whether `account`'s tabs may be given `path` (/add-dir). A tab in `own_folders`, and any work
/// tab, never gets another account's Claude folder or a folder mapped to another account, nor one
/// holding either; a tab in `hide_others` doesn't get one inside them, or inside its `hide`.
pub fn may_add(cfg: &Config, account: &Account, path: &Path) -> Result<(), String> {
    let t = |p: &Path| crate::config::tilde(p);
    let sb = cfg.sandbox_for(account);
    let strict = account.is_work() || sb.mode == SandboxMode::OwnFolders;
    if !strict && sb.mode == SandboxMode::Off {
        return Ok(());
    }
    let check = |x: &Path, what: String| -> Result<(), String> {
        if path.starts_with(x) {
            Err(format!("{} is in {}, {what}, and this tab keeps out of it.", t(path), t(x)))
        } else if strict && x.starts_with(path) {
            Err(format!("{} holds {}, {what}, and this tab keeps out of it.", t(path), t(x)))
        } else {
            Ok(())
        }
    };
    for a in cfg.accounts.iter().filter(|a| a.name != account.name) {
        check(&a.dir(), format!("the {} account's Claude folder", a.name))?;
    }
    for (f, a) in cfg.folders.iter().filter(|(_, a)| *a != account.name) {
        check(f, format!("a {a} folder"))?;
    }
    if sb.mode == SandboxMode::HideOthers {
        for h in &sb.hide {
            check(h, "which its sandbox hides".into())?;
        }
    }
    Ok(())
}

/// The sandbox for `account`'s engine in `cwd`, if it gets one.
pub fn policy(cfg: &Config, account: &Account, cwd: &Path, add_dirs: &[String]) -> Option<Policy> {
    let mut p = policy_in(cfg, account, cwd, add_dirs, &home(), probe_gpg)?;
    if let Some(h) = &p.home
        && crate::door::make_private(h).is_err()
    {
        p.home = None;
    }
    p.shared.ns = namespace(&account.name);
    if p.kind == Kind::Allow {
        (p.shared.tmp, p.shared.run) = shared_dirs(&account.name);
    }
    Some(p)
}

fn policy_in(cfg: &Config, account: &Account, cwd: &Path, add_dirs: &[String], home: &Path, gpg: impl FnOnce() -> Option<Gpg>) -> Option<Policy> {
    let sb = cfg.sandbox_for(account);
    let folders = |mine: bool| -> Vec<PathBuf> { cfg.folders.iter().filter(|(_, a)| (a.as_str() == account.name) == mine).map(|(f, _)| f.clone()).collect() };
    match sb.mode {
        SandboxMode::Off => None,
        SandboxMode::OwnFolders => {
            let mut rw = vec![account.dir(), cwd.to_path_buf()];
            rw.extend(add_dirs.iter().map(PathBuf::from));
            rw.extend(folders(true));
            rw.extend(sb.allow);
            let mut ro: Vec<PathBuf> = TOOLCHAINS.iter().map(|t| home.join(t)).collect();
            ro.extend(sourced(home));
            ro.extend(sb.allow_ro);
            // The engine binary, wherever it lives.
            if let Some(b) = cfg.claude_bin.as_deref().map(PathBuf::from).filter(|b| b.is_absolute()).or_else(|| which(cfg.claude_bin.as_deref().unwrap_or("claude"))) {
                ro.push(b.clone());
                if let Ok(real) = std::fs::canonicalize(&b) {
                    ro.push(real);
                }
            }
            // Other accounts' folders that aren't under home (home itself is gone already).
            let mut hide = folders(false);
            hide.extend(sb.hide);
            hide.retain(|f| !f.starts_with(home));
            let gpg = if sb.sign_commits { gpg() } else { None };
            Some(Policy { kind: Kind::Allow, rw: existing(rw), ro: existing(ro), hide: existing(hide), gpg, home: Some(account.home_dir()), shared: Shared::default() })
        }
        SandboxMode::HideOthers => {
            let mut hide = Vec::new();
            for a in cfg.accounts.iter().filter(|a| a.name != account.name) {
                hide.push(a.dir());
                // The default directory's account keeps its state (projects, MCP servers) beside it.
                if a.config_dir.is_none() {
                    hide.push(home.join(".claude.json"));
                }
            }
            hide.extend(folders(false));
            hide.extend(sb.hide);
            // The tab's own folder stays visible even inside a hidden one (the user opened it), and
            // so does the account's own directory.
            hide.retain(|h| !cwd.starts_with(h) && !account.dir().starts_with(h) && *h != account.dir());
            let hide = existing(hide);
            if hide.is_empty() {
                return None;
            }
            Some(Policy { kind: Kind::Hide, rw: Vec::new(), ro: Vec::new(), hide, gpg: None, home: None, shared: Shared::default() })
        }
    }
}

/// The arguments (before the engine's command) for `p`'s sandbox, to [`program`]: bwrap's, after
/// a shell's that give it the account's namespace when there is one.
pub fn bwrap_args(p: &Policy, home: &Path, uid: u32) -> Vec<String> {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut a: Vec<String> = match &p.shared.ns {
        Some(ns) => vec!["-c".into(), format!("exec bwrap \"$@\" {NS_FD}<\"$0\""), ns.clone(), "--userns".into(), NS_FD.into()],
        None => Vec::new(),
    };
    a.extend(["--die-with-parent".into(), "--unshare-pid".into(), "--new-session".into()]);
    // Mounts go parents first, so a folder bound inside another lands on top of it.
    let depth = |p: &Path| p.components().count();
    match p.kind {
        Kind::Allow => {
            a.extend(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"].map(String::from));
            // The account's own /tmp and /run/user (or empty ones).
            let run = PathBuf::from(format!("/run/user/{uid}"));
            for (own, at) in [(&p.shared.tmp, Some(PathBuf::from("/tmp"))), (&p.shared.run, run.is_dir().then_some(run))] {
                let Some(at) = at else { continue };
                match own.as_deref().filter(|d| d.is_dir()) {
                    Some(d) => a.extend(["--bind".into(), s(d), s(&at)]),
                    None => a.extend(["--tmpfs".into(), s(&at)]),
                }
            }
            // Its own home, or an empty one. (What's bound inside it below gets an empty folder or
            // file there to be bound on: bwrap makes them.)
            match p.home.as_deref().filter(|h| h.is_dir()) {
                Some(own) => a.extend(["--bind".into(), s(own), s(home)]),
                None => a.extend(["--tmpfs".into(), s(home)]),
            }
            hide_all(&mut a, &p.hide);
            let mut binds: Vec<(&PathBuf, bool)> = p.ro.iter().map(|x| (x, false)).chain(p.rw.iter().map(|x| (x, true))).collect();
            // Parents first; at equal depth read-write wins (it comes last).
            binds.sort_by_key(|(x, rw)| (depth(x), *rw));
            for (x, rw) in binds {
                a.extend([if rw { "--bind" } else { "--ro-bind" }.into(), s(x), s(x)]);
            }
            // The session bus and ssh-agent live in the hidden /run/user, and X's login in the
            // hidden /tmp or /run/user: say so plainly.
            a.extend(["--unsetenv", "DBUS_SESSION_BUS_ADDRESS", "--unsetenv", "SSH_AUTH_SOCK", "--unsetenv", "DISPLAY", "--unsetenv", "XAUTHORITY"].map(String::from));
            if let Some(g) = &p.gpg {
                // gpg wants its home and the agent's directory private (0700).
                for d in [Some(g.home.as_path()), g.socket.parent()].into_iter().flatten() {
                    a.extend(["--perms".into(), "0700".into(), "--dir".into(), s(d)]);
                }
                for f in &g.public {
                    a.extend(["--ro-bind".into(), s(f), s(f)]);
                }
                a.extend(["--bind".into(), s(&g.extra), s(&g.socket)]);
            }
        }
        Kind::Hide => {
            a.extend(["--dev-bind", "/", "/", "--proc", "/proc"].map(String::from));
            hide_all(&mut a, &p.hide);
            // Crud-Edit's socket: its engine reaches the app through Crud-Code, its paths checked.
            #[cfg(not(test))]
            if crate::crudedit::available()
                && let Some(d) = crate::crudedit::socket_dir()
            {
                a.extend(["--tmpfs".into(), d.to_string_lossy().into_owned()]);
            }
        }
    }
    a
}

/// An empty directory over each hidden folder, /dev/null over each hidden file (parents first).
fn hide_all(a: &mut Vec<String>, hide: &[PathBuf]) {
    let mut hide = hide.to_vec();
    hide.sort_by_key(|x| x.components().count());
    for h in &hide {
        let at = h.to_string_lossy().into_owned();
        if h.is_dir() {
            a.extend(["--tmpfs".into(), at]);
        } else {
            a.extend(["--ro-bind".into(), "/dev/null".into(), at]);
        }
    }
}

/// What a tab says about its sandbox.
pub fn describe(p: &Policy) -> String {
    let list = |v: &[PathBuf]| v.iter().map(|x| tilde(x)).collect::<Vec<_>>().join(", ");
    match p.kind {
        Kind::Allow => format!(
            "sandboxed: of your files this engine sees only {} (read-write) and {} toolchain/config paths (read-only); {}, and the rest of home, /tmp and other processes are hidden.{} More in Settings → Sandbox & handoffs.",
            list(&p.rw),
            p.ro.len(),
            match p.home.as_deref().filter(|h| h.is_dir()) {
                Some(h) => format!("its home is its own ({})", tilde(h)),
                None => "its home is empty".into(),
            },
            if p.gpg.is_some() { " Commits are signed by your gpg-agent outside (the key stays out)." } else { "" }
        ),
        Kind::Hide => format!("sandboxed: work's files are hidden from this engine ({})", list(&p.hide)),
    }
}

pub fn uid() -> u32 {
    // The owner of $HOME is the user (no libc call needed for this).
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(home()).map(|m| m.uid()).unwrap_or(1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Handoff, Sandbox, SandboxEntry};
    use std::process::Command;

    fn cfg(home: &Path, work_dir: &Path, personal_out: &Path) -> Config {
        Config {
            claude_bin: Some("/bin/sh".into()),
            accounts: vec![Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: Some(work_dir.to_path_buf()), work: true }],
            default_account: "personal".into(),
            folders: vec![(home.join("job"), "work".into()), (personal_out.to_path_buf(), "personal".into())],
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
        }
    }

    #[test]
    fn add_dir_keeps_personal_out_of_work_and_work_out_of_personal() {
        let home = Path::new("/h");
        let mut c = cfg(home, Path::new("/h/.claude-work"), Path::new("/data/mine"));
        c.sandbox.personal_hides_work = true;
        let (personal, work) = (c.accounts[0].clone(), c.accounts[1].clone());
        // Work: not a personal folder, nor anything holding one or personal's Claude folder.
        assert!(may_add(&c, &work, Path::new("/h/job/api")).is_ok());
        assert!(may_add(&c, &work, Path::new("/srv/shared")).is_ok());
        assert!(may_add(&c, &work, Path::new("/data/mine/x")).unwrap_err().contains("is in /data/mine, a personal folder"));
        assert!(may_add(&c, &work, Path::new("/data")).unwrap_err().contains("holds /data/mine, a personal folder"));
        assert!(may_add(&c, &work, &crate::config::home()).unwrap_err().contains("the personal account's Claude folder"));
        // Personal (keeping out of work): not inside a work folder; a folder above one is fine (it stays hidden).
        assert!(may_add(&c, &personal, Path::new("/h/job/api")).unwrap_err().contains("a work folder"));
        assert!(may_add(&c, &personal, Path::new("/h/.claude-work/projects")).is_err());
        assert!(may_add(&c, &personal, Path::new("/h")).is_ok());
        c.sandbox.personal_hides_work = false;
        assert!(may_add(&c, &personal, Path::new("/h/job/api")).is_ok());
    }

    /// Runs `sh -c script` in the policy's sandbox, with $HOME = `home`.
    fn run(p: &Policy, home: &Path, script: &str) -> (bool, String) {
        let mut args = bwrap_args(p, home, uid());
        args.extend(["/bin/sh".into(), "-c".into(), script.into()]);
        let o = Command::new(program(&args)).args(&args).env("HOME", home).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    }

    #[test]
    fn what_the_shells_start_up_files_source_comes_too_but_never_its_history() {
        let home = std::env::temp_dir().join(format!("crud-rc-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".bashrc"),
            "# source ~/.bash_old\nsource ~/.bash_predict_completions\n[ -f \"$HOME/.bash_aliases\" ] && . \"$HOME/.bash_aliases\"\n. ${HOME}/.bash.d/git.sh; cat ~/.bash_history\nsource ~/.secrets\nsource ~/.bash_x/../.ssh/id\n",
        )
        .unwrap();
        std::fs::write(home.join(".profile"), "if [ -f ~/.bash_functions ]; then . ~/.bash_functions; fi\n").unwrap();
        let names: Vec<String> = sourced(&home).iter().map(|p| p.strip_prefix(&home).unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, [".bash_predict_completions", ".bash_aliases", ".bash.d/git.sh", ".bash_functions"]);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_work_engine_sees_only_its_allowlist() {
        if !available() {
            return;
        }
        let root = std::env::temp_dir().join(format!("crud-sb-{}", std::process::id()));
        let home = root.join("home");
        let personal_out = root.join("elsewhere-personal");
        for d in [home.join("job/repo"), home.join("private"), home.join(".claude-work"), home.join(".claude"), personal_out.clone()] {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::write(home.join("private/secret"), "personal").unwrap();
        std::fs::write(home.join(".claude/settings.json"), "personal").unwrap();
        std::fs::write(personal_out.join("secret"), "personal").unwrap();
        std::fs::write(home.join("job/repo/code"), "work").unwrap();
        let c = cfg(&home, &home.join(".claude-work"), &personal_out);
        let work = c.account("work").unwrap().clone();
        let p = policy_in(&c, &work, &home.join("job/repo"), &[], &home, || None).unwrap();
        let h = home.to_string_lossy();
        let (ok, out) = run(&p, &home, &format!("cat {h}/job/repo/code && echo w > {h}/job/repo/new && echo w > {h}/.claude-work/x && echo ok"));
        assert!(ok, "work files: {out}");
        for hidden in [format!("{h}/private/secret"), format!("{h}/.claude/settings.json"), format!("{}/secret", personal_out.display())] {
            let (ok, out) = run(&p, &home, &format!("cat {hidden}"));
            assert!(!ok, "{hidden} is visible: {out}");
        }
        // Its own home: what it writes in ~ is kept in <account dir>/home, with the tab's folder
        // still there and nothing else of yours.
        for d in [".local/share/powershell/Modules/Az", ".local/share/powershell/PSReadLine"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join(".local/share/powershell/PSReadLine/ConsoleHost_history.txt"), "personal").unwrap();
        let p = policy_in(&c, &work, &home.join("job/repo"), &[], &home, || None).unwrap();
        let mut own = p.clone();
        own.home = Some(home.join(".claude-work/home"));
        std::fs::create_dir_all(home.join(".claude-work/home")).unwrap();
        // PowerShell: the modules are yours (read-only), the history its own.
        let ps = format!("{h}/.local/share/powershell");
        let (ok, out) = run(
            &own,
            &home,
            &format!(
                "ls {ps}/Modules/Az && ! touch {ps}/Modules/x && ! cat {ps}/PSReadLine/ConsoleHost_history.txt && mkdir -p {ps}/PSReadLine && echo w > {ps}/PSReadLine/ConsoleHost_history.txt && echo ok"
            ),
        );
        assert!(ok, "powershell: {out}");
        assert_eq!(std::fs::read_to_string(home.join(".local/share/powershell/PSReadLine/ConsoleHost_history.txt")).unwrap(), "personal");
        let (ok, out) = run(&own, &home, &format!("echo t > {h}/.azure-token && cat {h}/job/repo/code && ! cat {h}/private/secret && echo ok"));
        assert!(ok, "its own home: {out}");
        assert_eq!(std::fs::read_to_string(home.join(".claude-work/home/.azure-token")).unwrap(), "t\n");
        assert!(!home.join(".azure-token").exists());
        assert!(bwrap_args(&own, &home, 7).join(" ").contains("--unsetenv DISPLAY --unsetenv XAUTHORITY"));
        // Other processes (and their /proc/<pid>/cwd) are out of reach.
        let (_, out) = run(&p, &home, "ls /proc | grep -c '^[0-9]'");
        assert!(out.trim().parse::<u32>().unwrap_or(99) <= 4, "sees {out} processes");
        // A personal engine that hides work.
        let mut c2 = c.clone();
        c2.sandbox.personal_hides_work = true;
        let personal = c2.account("personal").unwrap().clone();
        let p2 = policy_in(&c2, &personal, &home.join("private"), &[], &home, || None).unwrap();
        let (ok, _) = run(&p2, &home, &format!("cat {h}/private/secret"));
        assert!(ok);
        let (ok, out) = run(&p2, &home, &format!("cat {h}/job/repo/code"));
        assert!(!ok, "work visible to personal: {out}");
        // Any account can be kept to its own folders, and any can hide the others.
        let mut c3 = c.clone();
        c3.sandbox.accounts.insert("personal".into(), SandboxEntry { mode: Some(SandboxMode::OwnFolders), ..Default::default() });
        c3.sandbox.accounts.insert("work".into(), SandboxEntry { mode: Some(SandboxMode::HideOthers), ..Default::default() });
        let p3 = policy_in(&c3, &personal, &home.join("private"), &[], &home, || None).unwrap();
        assert_eq!(p3.kind, Kind::Allow);
        let pe = personal_out.display();
        let (ok, out) = run(&p3, &home, &format!("cat {h}/private/secret {pe}/secret && echo ok"));
        assert!(ok, "personal's own folders: {out}");
        let (ok, out) = run(&p3, &home, &format!("cat {h}/job/repo/code"));
        assert!(!ok, "work visible to a fenced-in personal: {out}");
        let p4 = policy_in(&c3, &work, &home.join("job/repo"), &[], &home, || None).unwrap();
        assert_eq!(p4.kind, Kind::Hide);
        let (ok, out) = run(&p4, &home, &format!("cat {h}/job/repo/code {h}/private/secret && echo ok"));
        assert!(ok, "hide_others sees the rest: {out}");
        let (ok, out) = run(&p4, &home, &format!("cat {pe}/secret"));
        assert!(!ok, "a personal folder visible to work: {out}");
        std::fs::remove_dir_all(&root).unwrap();
        assert!(!home.exists());
    }

    /// Two sandboxes of an account, one after the other: what the first saves in the kernel
    /// keyring (as a vault's unlock tool does) and in /tmp, the second finds; a sandbox of its own
    /// doesn't.
    #[test]
    fn an_accounts_sandboxes_share_its_keyring_and_tmp() {
        if !available() || which("keyctl").is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!("crud-shared-{}", std::process::id()));
        let tmp = root.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let ns = namespace("crud-test").expect("a namespace");
        assert_eq!(namespace("crud-test").as_deref(), Some(ns.as_str()), "made once");
        let shared = Shared { ns: Some(ns), tmp: Some(tmp.clone()), run: None };
        let p = Policy { kind: Kind::Allow, rw: vec![], ro: vec![], hide: vec![], gpg: None, home: None, shared };
        let a = bwrap_args(&p, &root, 7);
        assert_eq!(program(&a), "/bin/sh");
        assert!(a.join(" ").contains(&format!("--userns 9 --die-with-parent --unshare-pid --new-session --ro-bind / / --dev /dev --proc /proc --bind {} /tmp", tmp.display())), "{a:?}");
        let save = "keyctl session - sh -c 'k=$(keyctl add user crud-test secret @s) && keyctl setperm $k 0x3f3f0000 && keyctl link $k @u && keyctl unlink $k @s' >/dev/null && echo left > /tmp/note";
        let (ok, out) = run(&p, &root, save);
        assert!(ok, "{out}");
        let (ok, out) = run(&p, &root, "keyctl pipe $(keyctl search @u user crud-test) && echo && cat /tmp/note");
        assert!(ok && out.contains("secret") && out.contains("left"), "{out}");
        let own = Policy { shared: Shared::default(), ..p.clone() };
        let (ok, _) = run(&own, &root, "keyctl search @u user crud-test || cat /tmp/note");
        assert!(!ok, "a sandbox of its own sees the account's");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn signing_binds_the_restricted_socket_and_public_files_only() {
        let g = Gpg {
            home: "/h/.gnupg".into(),
            public: vec!["/h/.gnupg/pubring.kbx".into(), "/h/.gnupg/trustdb.gpg".into()],
            socket: "/run/user/7/gnupg/S.gpg-agent".into(),
            extra: "/run/user/7/gnupg/S.gpg-agent.extra".into(),
        };
        let p = Policy { kind: Kind::Allow, rw: vec![], ro: vec![], hide: vec![], gpg: Some(g), home: None, shared: Shared::default() };
        let a = bwrap_args(&p, Path::new("/h"), 7).join(" ");
        assert!(a.contains("--perms 0700 --dir /h/.gnupg --perms 0700 --dir /run/user/7/gnupg"), "{a}");
        assert!(a.contains("--ro-bind /h/.gnupg/pubring.kbx /h/.gnupg/pubring.kbx"));
        assert!(a.ends_with("--bind /run/user/7/gnupg/S.gpg-agent.extra /run/user/7/gnupg/S.gpg-agent"), "{a}");
        assert!(!a.contains("private-keys") && !a.contains("revocs"));
        // The home and /run/user tmpfs go first, so the binds land on top of them.
        assert!(a.find("--tmpfs /h").unwrap() < a.find("--dir /h/.gnupg").unwrap());
        assert!(a.contains("--unsetenv DBUS_SESSION_BUS_ADDRESS --unsetenv SSH_AUTH_SOCK"));
        // Off: nothing of gpg's.
        let mut c = cfg(Path::new("/h"), Path::new("/tmp"), Path::new("/nope"));
        c.sandbox.sign_commits = false;
        let work = c.account("work").unwrap().clone();
        let p = policy_in(&c, &work, Path::new("/tmp"), &[], Path::new("/h"), || panic!("not asked when off")).unwrap();
        assert!(p.gpg.is_none());
        assert_eq!(unescape("/a%3ab%25c"), "/a:b%c");
    }

    #[test]
    #[ignore = "signs a throwaway commit with your real key through your gpg-agent: cargo test -- --ignored signs_commits"]
    fn a_work_engine_signs_commits_through_the_agent_outside() {
        let Some(g) = probe_gpg() else {
            eprintln!("gpg isn't set up here");
            return;
        };
        let home = home();
        let root = std::env::temp_dir().join(format!("crud-sign-{}", std::process::id()));
        let (repo, acct) = (root.join("repo"), root.join("acct"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&acct).unwrap();
        let git = |args: &[&str]| assert!(Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
        git(&["init", "-q"]);
        std::fs::write(repo.join("a"), "a").unwrap();
        git(&["add", "a"]);
        let c = cfg(&home, &acct, &root.join("none"));
        let work = c.account("work").unwrap().clone();
        let p = policy_in(&c, &work, &repo, &[], &home, || Some(g)).unwrap();
        let (ok, out) = run(&p, &home, "ls ~/.gnupg/private-keys-v1.d ~/.gnupg/openpgp-revocs.d");
        assert!(!ok, "secret keys visible: {out}");
        let (ok, out) = run(&p, &home, &format!("cd {} && git commit -q -m signed && git log --show-signature -1", repo.display()));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(ok && out.contains("Good signature"), "{out}");
    }
}
