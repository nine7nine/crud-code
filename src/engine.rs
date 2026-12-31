//! One `claude` engine: the official binary, headless over stream-json, as a child process.
//!
//! Each tab owns one. It runs under its account's config directory (`CLAUDE_CONFIG_DIR`) with an
//! environment cleaned of anything that would override that login (an API key or OAuth token in
//! the environment wins over the stored login). It dies with Crud-Code (PR_SET_PDEATHSIG) and is
//! killed when its tab goes. A reader thread turns its stdout into JSON values and wakes the UI;
//! stderr is kept (the last lines) to explain a failed start.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// Wakes the UI thread (pushes an SDL event); called from reader threads.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Environment variables that would override an account's stored login.
pub const SCRUBBED_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"];

#[derive(Clone, Debug, Default)]
pub struct SpawnOpts {
    pub bin: String,
    /// The account's config directory; None: Claude Code's default.
    pub config_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub permission_mode: String,
    pub resume: Option<String>,
    pub fork: bool,
    /// With `resume`: only the conversation up to this message (`--resume-session-at`).
    pub resume_at: Option<String>,
    /// `--session-id`: the id a new conversation or a copy runs under, so it's known before the
    /// engine says it (Claude Code refuses it for a conversation resumed as itself).
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub add_dirs: Vec<String>,
    /// `--autocompact`: the context size the engine compacts within (100k or more).
    pub autocompact: Option<String>,
    /// `--mcp-config` JSON (Crud-Code's in-process tools).
    pub mcp_config: Option<String>,
    /// Extra environment for the engine.
    pub env: Vec<(String, String)>,
    /// Run it under `bwrap` with these arguments (see sandbox.rs).
    pub sandbox: Option<Vec<String>>,
    /// More arguments, last.
    pub extra_args: Vec<String>,
    /// `--settings` JSON laid over the account's (attribution_off).
    pub settings: Option<String>,
    /// `--prompt-suggestions`: after each turn, a guess at the next prompt (a prompt_suggestion
    /// message).
    pub suggestions: bool,
    /// `--worktree <name>`: Claude Code makes a git worktree of the folder's repository and works
    /// there (only for the engine that makes it: later ones start in the worktree's folder).
    pub worktree: Option<String>,
}

impl SpawnOpts {
    /// A `claude` command run as this engine runs (its sandbox, account, folder and environment),
    /// for its other subcommands (`claude mcp …`).
    pub fn claude_command(&self) -> Command {
        let mut cmd = match &self.sandbox {
            Some(b) => {
                let mut c = Command::new(crate::sandbox::program(b));
                c.args(b).arg(&self.bin);
                c.env("DISABLE_AUTOUPDATER", "1");
                c
            }
            None => Command::new(&self.bin),
        };
        cmd.current_dir(&self.cwd).stdin(Stdio::null());
        for k in SCRUBBED_ENV {
            cmd.env_remove(k);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        match &self.config_dir {
            Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
            None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
        };
        cmd
    }

    /// The engine's arguments (after the binary).
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> =
            ["-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--include-hook-events", "--replay-user-messages"]
                .map(String::from)
                .to_vec();
        // No mode given: the account's own default (permissions.defaultMode, e.g. auto).
        if !self.permission_mode.is_empty() {
            a.push("--permission-mode".into());
            a.push(self.permission_mode.clone());
        }
        a.push("--permission-prompt-tool".into());
        a.push("stdio".into());
        if self.suggestions {
            a.push("--prompt-suggestions".into());
            a.push("true".into());
        }
        if let Some(id) = self.resume.as_deref().filter(|s| !s.is_empty()) {
            a.push("--resume".into());
            a.push(id.into());
            if self.fork {
                a.push("--fork-session".into());
            }
            if let Some(at) = self.resume_at.as_deref().filter(|s| !s.is_empty()) {
                a.push("--resume-session-at".into());
                a.push(at.into());
            }
        }
        let resumed = self.resume.as_deref().is_some_and(|s| !s.is_empty()) && !self.fork;
        if let Some(id) = self.session_id.as_deref().filter(|s| !s.is_empty() && !resumed) {
            a.push("--session-id".into());
            a.push(id.into());
        }
        for (flag, v) in [("--model", &self.model), ("--effort", &self.effort), ("--agent", &self.agent), ("--autocompact", &self.autocompact)] {
            if let Some(v) = v.as_deref().filter(|s| !s.is_empty()) {
                a.push(flag.into());
                a.push(v.into());
            }
        }
        if let Some(w) = self.worktree.as_deref().filter(|w| !w.is_empty()) {
            a.push("--worktree".into());
            a.push(w.into());
        }
        if let Some(c) = &self.mcp_config {
            a.push("--mcp-config".into());
            a.push(c.clone());
        }
        if let Some(s) = &self.settings {
            a.push("--settings".into());
            a.push(s.clone());
        }
        for d in &self.add_dirs {
            a.push("--add-dir".into());
            a.push(d.clone());
        }
        a.extend(self.extra_args.iter().cloned());
        a
    }
}

pub enum Ev {
    Line(Value),
    /// What someone else sent a host tab's engine (another window, or the host itself).
    Sent(Value),
    /// A host tab's engine started again.
    Restart,
    /// A host tab's conversation is running in another program there, followed (its process,
    /// and where it runs), or no longer (None).
    Watch(Option<(u32, String)>),
    /// The lines a host tab follows (each with where it starts in the transcript).
    Followed(Vec<(u64, Vec<u8>)>),
    /// Another window put a host tab on another conversation: what's shown goes, and the
    /// history is read again.
    Switched,
    /// The connection to a host tab's host went (false) or came back (true).
    Link(bool),
    /// A panel a host tab's tool made on another computer, for its result to show.
    Panel(String, std::sync::Arc<crate::panel::Panel>),
    /// Files a host tab's tool result shows on another computer (a browser, previews): that
    /// result's tool use id, then them.
    Files(String, Option<crate::browse::Browse>, Vec<crate::pics::Pic>),
    /// A host tab's Claude showed the git page (show_git): its folder there, and changes first.
    Git(std::path::PathBuf, bool),
    /// What Crud-Code told a host tab's user there (crate::ipc), and whether it's from before
    /// this window opened the tab.
    Tell(crate::ipc::Event, bool),
    /// A line that wasn't JSON (skipped).
    Junk,
    /// stdout closed: the engine exited (or is about to).
    Closed,
}

/// A tab's engine: its own claude process, or a host tab's (crate::host).
pub struct Engine(Inner);

enum Inner {
    Own(Own),
    Hosted(crate::host::Link),
}

struct Own {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Ev>,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl Engine {
    pub fn spawn(o: &SpawnOpts, wake: Waker) -> std::io::Result<Engine> {
        let mut cmd = match &o.sandbox {
            Some(b) => {
                let mut c = Command::new(crate::sandbox::program(b));
                c.args(b).arg(&o.bin);
                // It can't update itself in there (and shouldn't try).
                c.env("DISABLE_AUTOUPDATER", "1");
                c
            }
            None => Command::new(&o.bin),
        };
        cmd.args(o.args()).current_dir(&o.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for k in SCRUBBED_ENV {
            cmd.env_remove(k);
        }
        // Checkpoints of the files Claude edits, so /rewind can put them back (as the CLI does).
        cmd.env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1");
        for (k, v) in &o.env {
            cmd.env(k, v);
        }
        match &o.config_dir {
            Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
            None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
        };
        // The engine dies the moment Crud-Code does, however it goes.
        crate::platform::die_with_parent(&mut cmd);
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let (tx, rx) = channel();
        // CRUD_TRACE=<file>: append everything the engine says (it includes the conversation).
        let mut trace = std::env::var_os("CRUD_TRACE").and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
        {
            let wake = wake.clone();
            std::thread::Builder::new().name(format!("engine-{pid}")).spawn(move || {
                let reader = BufReader::with_capacity(1 << 16, stdout);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Some(t) = trace.as_mut() {
                        let _ = writeln!(t, "{line}");
                    }
                    let ev = match serde_json::from_str::<Value>(&line) {
                        Ok(v) => Ev::Line(v),
                        Err(_) => Ev::Junk,
                    };
                    if tx.send(ev).is_err() {
                        return;
                    }
                    wake();
                }
                let _ = tx.send(Ev::Closed);
                wake();
            })?;
        }
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        {
            let keep = stderr.clone();
            std::thread::Builder::new().name(format!("engine-{pid}-err")).spawn(move || {
                for line in BufReader::new(stderr_pipe).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut k) = keep.lock() {
                        if k.len() == 40 {
                            k.pop_front();
                        }
                        k.push_back(line);
                    }
                }
            })?;
        }
        let stdin = child.stdin.take();
        Ok(Engine(Inner::Own(Own { child, stdin, rx, stderr })))
    }

    /// A host tab's engine.
    pub fn hosted(link: crate::host::Link) -> Engine {
        Engine(Inner::Hosted(link))
    }

    /// The host tab it is, if it's one.
    pub fn link(&self) -> Option<&crate::host::Link> {
        match &self.0 {
            Inner::Hosted(l) => Some(l),
            Inner::Own(_) => None,
        }
    }

    /// Its process (for a sandboxed engine, the sandbox's; a host's: none here, 0).
    pub fn pid(&self) -> u32 {
        match &self.0 {
            Inner::Own(o) => o.child.id(),
            Inner::Hosted(_) => 0,
        }
    }

    /// Write one message (a JSON line). False once the engine's stdin is gone.
    pub fn send(&mut self, v: &Value) -> bool {
        let o = match &mut self.0 {
            Inner::Own(o) => o,
            Inner::Hosted(l) => return l.send(v),
        };
        let Some(w) = o.stdin.as_mut() else { return false };
        let mut line = v.to_string();
        line.push('\n');
        if w.write_all(line.as_bytes()).and_then(|_| w.flush()).is_err() {
            o.stdin = None;
            return false;
        }
        true
    }

    /// Everything the engine has said since the last call.
    pub fn drain(&self) -> Vec<Ev> {
        match &self.0 {
            Inner::Own(o) => o.rx.try_iter().collect(),
            Inner::Hosted(l) => l.drain(),
        }
    }

    /// The exit status, once it has exited.
    pub fn exit_code(&mut self) -> Option<i32> {
        match &mut self.0 {
            Inner::Own(o) => o.child.try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1)),
            Inner::Hosted(l) => l.exit_code(),
        }
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        match &self.0 {
            Inner::Own(o) => o.stderr.lock().map(|k| k.iter().cloned().collect()).unwrap_or_default(),
            Inner::Hosted(l) => l.stderr_tail(),
        }
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        // Close stdin first (a clean EOF), then make sure: kill the exact child we started, reap it.
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What Claude Code adds to the commits and pull requests Claude makes, kept off for Crud-Code's
/// engines unless the account's settings (`user`) turn it on: the claude.ai session link, and
/// Co-Authored-By (with its line in PR descriptions). None: the account says for itself.
pub fn attribution_off(user: &Value) -> Option<Value> {
    let set = |path: &[&str]| path.iter().try_fold(user, |v, k| v.get(k)).is_some();
    let mut a = serde_json::Map::new();
    if !set(&["attribution", "sessionUrl"]) {
        a.insert("sessionUrl".into(), Value::Bool(false));
    }
    if !set(&["includeCoAuthoredBy"]) {
        for k in ["commit", "pr"] {
            if !set(&["attribution", k]) {
                a.insert(k.into(), Value::String(String::new()));
            }
        }
    }
    (!a.is_empty()).then(|| serde_json::json!({ "attribution": a }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claudes_marks_on_commits_stay_off_unless_an_account_turns_them_on() {
        use serde_json::json;
        // Nothing said: all of it off.
        assert_eq!(attribution_off(&json!({})), Some(json!({"attribution": {"sessionUrl": false, "commit": "", "pr": ""}})));
        assert_eq!(attribution_off(&Value::Null), attribution_off(&json!({})));
        // What the account says, it keeps.
        assert_eq!(attribution_off(&json!({"includeCoAuthoredBy": true})), Some(json!({"attribution": {"sessionUrl": false}})));
        assert_eq!(attribution_off(&json!({"attribution": {"sessionUrl": true, "commit": "Made with care"}})), Some(json!({"attribution": {"pr": ""}})));
        assert_eq!(attribution_off(&json!({"includeCoAuthoredBy": false, "attribution": {"sessionUrl": false}})), None);
        // Given to the engine as --settings.
        let o = SpawnOpts { settings: attribution_off(&json!({})).map(|v| v.to_string()), ..Default::default() };
        assert!(o.args().join(" ").contains(r#"--settings {"attribution":{"#));
    }

    #[test]
    fn args_carry_the_session_settings() {
        let o = SpawnOpts {
            bin: "claude".into(),
            permission_mode: "plan".into(),
            resume: Some("abc".into()),
            fork: true,
            model: Some("opus".into()),
            effort: Some("high".into()),
            autocompact: Some("150000".into()),
            add_dirs: vec!["/a".into(), "/b".into()],
            ..Default::default()
        };
        let a = o.args().join(" ");
        assert!(a.starts_with("-p --verbose --input-format stream-json --output-format stream-json --include-partial-messages"));
        assert!(a.contains("--permission-mode plan --permission-prompt-tool stdio"));
        assert!(a.contains("--resume abc --fork-session"));
        assert!(!a.contains("--resume-session-at"));
        assert!(a.contains("--model opus --effort high --autocompact 150000"));
        assert!(!a.contains("--worktree"));
        assert!(SpawnOpts { worktree: Some("feat".into()), ..o.clone() }.args().join(" ").contains("--worktree feat"));
        assert!(!o.args().iter().any(|a| a == "--prompt-suggestions"), "no guesses at the next prompt unless asked");
        assert!(SpawnOpts { suggestions: true, ..o.clone() }.args().join(" ").contains("--prompt-suggestions true"));
        let at = SpawnOpts { resume_at: Some("m7".into()), ..o.clone() }.args().join(" ");
        assert!(at.contains("--resume abc --fork-session --resume-session-at m7"));
        // A copy, and a new conversation, run under the id given; one resumed as itself under its own.
        assert!(SpawnOpts { session_id: Some("u2".into()), ..o.clone() }.args().join(" ").contains("--fork-session --session-id u2"));
        assert!(SpawnOpts { session_id: Some("u1".into()), ..Default::default() }.args().join(" ").contains("--session-id u1"));
        assert!(!SpawnOpts { session_id: Some("u3".into()), fork: false, ..o.clone() }.args().iter().any(|a| a == "--session-id"));
        assert!(a.ends_with("--add-dir /a --add-dir /b"));
    }

    #[test]
    fn a_fresh_session_uses_the_accounts_default_mode() {
        let a = SpawnOpts::default().args().join(" ");
        assert!(!a.contains("--permission-mode"), "the account's permissions.defaultMode (e.g. auto) must apply");
        assert!(!a.contains("--resume"));
    }
}
