//! The account's status line: settings.json's `statusLine` command. Claude Code runs it only in
//! its own terminal screen, never under `-p` (probed: 2.1.345 doesn't), so Crud-Code runs it for
//! each tab the way the CLI does: on `/bin/sh -c` (as Claude Code runs its hook commands, probed),
//! with the session as JSON on stdin and COLUMNS/LINES set; its rows show under the input box.
//! A sandboxed account's command runs in that account's sandbox: the command comes from a file
//! its Claude can write.

use crate::session::Session;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Changes closer together than this run the command once, after they stop (as the CLI does).
const DEBOUNCE: Duration = Duration::from_millis(300);
/// A command still going after this long is stopped (the CLI doesn't say; this keeps a stuck
/// script from piling up).
const TIMEOUT: Duration = Duration::from_secs(10);
/// Rows shown at most (the window is shared with the conversation).
pub const MAX_ROWS: usize = 4;
/// Output past this is cut (a status line is a line or two).
const MAX_OUT: usize = 16 * 1024;

/// What settings.json's `statusLine` asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub command: String,
    /// Extra columns before the text.
    pub padding: i32,
    /// Run it again this often too (`refreshInterval`, seconds, at least 1).
    pub refresh: Option<Duration>,
}

impl Spec {
    /// From the engine's effective settings. None: no status line (none set, not a command, or
    /// `disableAllHooks`, which turns custom status lines off too).
    pub fn from_settings(eff: &Value) -> Option<Spec> {
        if eff.get("disableAllHooks").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let sl = eff.get("statusLine")?;
        if sl.get("type").and_then(Value::as_str) != Some("command") {
            return None;
        }
        let command = sl.get("command").and_then(Value::as_str)?.trim().to_string();
        if command.is_empty() {
            return None;
        }
        let padding = sl.get("padding").and_then(Value::as_i64).unwrap_or(0).clamp(0, 40) as i32;
        let refresh = sl.get("refreshInterval").and_then(Value::as_f64).filter(|s| *s > 0.0).map(|s| Duration::from_secs_f64(s.max(1.0)));
        Some(Spec { command, padding, refresh })
    }
}

/// How a run of text looks: its colours (None: the default), bold/italic/underline bits, dim.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sty {
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub styles: u8,
    pub dim: bool,
}

pub type Row = Vec<(char, Sty)>;

/// The 16 terminal colours, as the conversation's palette draws them.
const ANSI16: [u32; 16] = [0x1d1f21, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8c8c8, 0x6b6f76, 0xff7a85, 0xb5e890, 0xffd68a, 0x82c4ff, 0xde9cf0, 0x7fd8e3, 0xffffff];

fn xterm256(n: u8) -> u32 {
    match n {
        0..=15 => ANSI16[n as usize],
        16..=231 => {
            let i = n - 16;
            let lvl = |v: u8| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            (lvl(i / 36) << 16) | (lvl(i / 6 % 6) << 8) | lvl(i % 6)
        }
        _ => {
            let g = 8 + 10 * (n as u32 - 232);
            (g << 16) | (g << 8) | g
        }
    }
}

/// Apply one SGR sequence's parameters.
fn sgr(st: &mut Sty, params: &str) {
    let p: Vec<u32> = if params.is_empty() { vec![0] } else { params.split([';', ':']).map(|x| x.parse().unwrap_or(0)).collect() };
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            0 => *st = Sty::default(),
            1 => st.styles |= crate::grid::BOLD,
            2 => st.dim = true,
            3 => st.styles |= crate::grid::ITALIC,
            4 => st.styles |= crate::grid::UNDERLINE,
            22 => {
                st.styles &= !crate::grid::BOLD;
                st.dim = false;
            }
            23 => st.styles &= !crate::grid::ITALIC,
            24 => st.styles &= !crate::grid::UNDERLINE,
            n @ 30..=37 => st.fg = Some(ANSI16[(n - 30) as usize]),
            n @ 90..=97 => st.fg = Some(ANSI16[(n - 90 + 8) as usize]),
            n @ 40..=47 => st.bg = Some(ANSI16[(n - 40) as usize]),
            n @ 100..=107 => st.bg = Some(ANSI16[(n - 100 + 8) as usize]),
            39 => st.fg = None,
            49 => st.bg = None,
            n @ (38 | 48) => {
                let c = match p.get(i + 1) {
                    Some(5) => {
                        i += 2;
                        p.get(i).map(|&v| xterm256(v.min(255) as u8))
                    }
                    Some(2) => {
                        i += 4;
                        (i < p.len()).then(|| (p[i - 2].min(255) << 16) | (p[i - 1].min(255) << 8) | p[i].min(255))
                    }
                    _ => None,
                };
                if let Some(c) = c {
                    if n == 38 {
                        st.fg = Some(c);
                    } else {
                        st.bg = Some(c);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// The command's output as rows of styled characters: SGR colours and styles kept, other escapes
/// (links, cursor moves) and control characters dropped, tabs to the next multiple of 4. Empty
/// rows at the end go.
pub fn parse(out: &str) -> Vec<Row> {
    let mut rows = vec![Row::new()];
    let mut st = Sty::default();
    let mut it = out.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' => rows.push(Row::new()),
            '\t' => {
                let row = rows.last_mut().expect("a row");
                let col: i32 = row.iter().map(|(ch, _)| crate::grid::char_width(*ch).max(0)).sum();
                for _ in 0..4 - col % 4 {
                    row.push((' ', st));
                }
            }
            '\x1b' => match it.peek() {
                Some('[') => {
                    it.next();
                    let mut params = String::new();
                    for d in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&d) {
                            if d == 'm' {
                                sgr(&mut st, &params);
                            }
                            break;
                        }
                        params.push(d);
                    }
                }
                Some(']') => {
                    it.next();
                    while let Some(d) = it.next() {
                        if d == '\x07' {
                            break;
                        }
                        if d == '\x1b' {
                            if it.peek() == Some(&'\\') {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    it.next();
                }
                None => {}
            },
            c if c.is_control() => {}
            c => rows.last_mut().expect("a row").push((c, st)),
        }
    }
    while rows.last().is_some_and(|r| r.iter().all(|(c, _)| *c == ' ')) {
        rows.pop();
    }
    rows
}

/// What the CLI gives the command on stdin, from what this tab knows (fields it can't know are
/// left out, as the CLI leaves out what doesn't apply).
pub fn input(s: &Session) -> Value {
    let cwd = s.cwd.to_string_lossy().into_owned();
    let init = s.init.as_ref();
    let display = init.and_then(|r| r.models.iter().find(|m| m.resolved == s.model || m.value == s.model)).map(|m| m.display.clone()).unwrap_or_else(|| s.model.clone());
    let transcript = s.account.dir().join("projects").join(crate::config::project_slug(&s.cwd)).join(format!("{}.jsonl", s.session_id));
    let tokens = s.context_tokens;
    let size = s.context_window.unwrap_or(200_000);
    // Since 2.1.336: a share of where it compacts (of the whole window if it doesn't).
    let of = s.compact_at.unwrap_or(size).max(1);
    let used = (tokens > 0).then(|| ((tokens as f64 / of as f64) * 100.0).round().min(100.0) as u64);
    let mut v = json!({
        "cwd": cwd,
        "session_id": s.session_id,
        "transcript_path": transcript.to_string_lossy(),
        "model": { "id": s.model, "display_name": display },
        "workspace": { "current_dir": cwd, "project_dir": cwd, "added_dirs": s.opts.add_dirs },
        "version": init.map(|r| r.version.clone()).unwrap_or_default(),
        "output_style": { "name": init.and_then(|r| r.output_style.clone()).unwrap_or_else(|| "default".into()) },
        "cost": { "total_cost_usd": s.cost, "total_duration_ms": s.duration_ms },
        "context_window": {
            "total_input_tokens": tokens,
            "context_window_size": size,
            "used_percentage": used,
            "remaining_percentage": used.map(|u| 100 - u),
            "current_usage": Value::Null,
        },
        "exceeds_200k_tokens": tokens > 200_000,
    });
    if let Some(n) = &s.name {
        v["session_name"] = json!(n);
    }
    if let Some(e) = &s.opts.effort {
        v["effort"] = json!({ "level": e });
    }
    let win = |w: &crate::protocol::Window| json!({ "used_percentage": (w.used * 1000.0).round() / 10.0, "resets_at": w.resets_at });
    let mut rl = serde_json::Map::new();
    if let Some(w) = &s.five_hour {
        rl.insert("five_hour".into(), win(w));
    }
    if let Some(w) = &s.seven_day {
        rl.insert("seven_day".into(), win(w));
    }
    if !rl.is_empty() {
        v["rate_limits"] = Value::Object(rl);
    }
    v
}

/// How to run it: the account's config folder and sandbox, the tab's folder.
pub struct Run {
    pub command: String,
    pub cwd: PathBuf,
    pub config_dir: Option<PathBuf>,
    /// bwrap's arguments, for a sandboxed account.
    pub sandbox: Option<Vec<String>>,
    pub input: String,
    pub cols: i32,
    pub lines: i32,
    /// Another computer's tab: run there, by its host.
    pub away: Option<crate::host::Asker>,
}

/// What a run gave: its stdout if it exited 0 (else None: the line goes blank, as in the CLI).
type Done = (u64, Option<String>);

/// A run in flight, shared with its thread: its process (0 until started, then again once its
/// output is in) and whether it was stopped. Each side writes its own, then reads the other's,
/// so one of them always sees both and kills it.
#[derive(Default)]
struct Ctl {
    pid: AtomicI32,
    stopped: AtomicBool,
}

impl Ctl {
    fn kill(&self) {
        if let Some(p) = rustix::process::Pid::from_raw(self.pid.load(SeqCst)) {
            let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
        }
    }
}

/// One tab's status line: when to run the command, the run in flight, and the rows to show.
pub struct StatusLine {
    pub spec: Option<Spec>,
    pub rows: Vec<Row>,
    /// What the input last depended on: a change means run again.
    key: u64,
    due: Option<Instant>,
    last: Option<Instant>,
    seq: u64,
    /// The run in flight: (its generation, its control, when it started).
    running: Option<(u64, Arc<Ctl>, Instant)>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

impl Default for StatusLine {
    fn default() -> Self {
        let (tx, rx) = channel();
        StatusLine { spec: None, rows: Vec::new(), key: 0, due: None, last: None, seq: 0, running: None, tx, rx }
    }
}

impl StatusLine {
    /// The settings changed: a new command runs at once, none clears the line.
    pub fn set_spec(&mut self, spec: Option<Spec>) {
        if spec == self.spec {
            return;
        }
        let new_cmd = spec.as_ref().map(|s| &s.command) != self.spec.as_ref().map(|s| &s.command);
        self.spec = spec;
        if self.spec.is_none() {
            self.stop();
            self.rows.clear();
            self.due = None;
        } else if new_cmd {
            self.due = Some(Instant::now());
        }
    }

    /// Something the input depends on may have changed (`key` fingerprints it): run again once
    /// the changes stop.
    pub fn touch(&mut self, key: u64) {
        if key != self.key && self.spec.is_some() {
            self.key = key;
            self.due = Some(Instant::now() + DEBOUNCE);
        }
    }

    /// Waiting to run, or running: the window keeps ticking until it's in.
    pub fn animating(&self) -> bool {
        self.due.is_some() || self.running.is_some()
    }

    /// Kill the run in flight (its whole process group).
    fn stop(&mut self) {
        if let Some((_, ctl, _)) = self.running.take() {
            ctl.stopped.store(true, SeqCst);
            ctl.kill();
        }
    }

    /// Take in results, stop a stuck run, start one that's due. `run` builds the run when one
    /// starts. True if the rows changed.
    pub fn pump(&mut self, wake: crate::engine::Waker, run: impl FnOnce(&Spec) -> Run) -> bool {
        let mut changed = false;
        while let Ok((g, out)) = self.rx.try_recv() {
            if self.running.as_ref().is_some_and(|r| r.0 == g) {
                self.running = None;
                let rows = out.map(|o| parse(&o)).unwrap_or_default();
                if rows != self.rows {
                    self.rows = rows;
                    changed = true;
                }
            }
        }
        let now = Instant::now();
        if self.running.as_ref().is_some_and(|r| now.duration_since(r.2) > TIMEOUT) {
            self.stop();
        }
        let Some(spec) = self.spec.clone() else { return changed };
        if let (Some(every), Some(last), None) = (spec.refresh, self.last, self.due)
            && now >= last + every
        {
            self.due = Some(now);
        }
        if self.due.is_some_and(|d| now >= d) {
            // A newer change cancels the run in flight, as in the CLI.
            self.stop();
            self.due = None;
            self.last = Some(now);
            self.seq += 1;
            let g = self.seq;
            let ctl = Arc::new(Ctl::default());
            self.running = Some((g, ctl.clone(), now));
            let r = run(&spec);
            let tx = self.tx.clone();
            let every = spec.refresh;
            std::thread::spawn(move || {
                let out = match &r.away {
                    Some(a) => a.ask(serde_json::json!({"op": "statusline", "input": r.input, "cols": r.cols, "lines": r.lines})).ok().and_then(|v| v["out"].as_str().map(String::from)),
                    None => exec(&r, &ctl),
                };
                let _ = tx.send((g, out));
                wake();
                // refreshInterval: the window sleeps until woken, so wake it when the next is due.
                if let Some(d) = every {
                    std::thread::sleep(d);
                    wake();
                }
            });
        }
        changed
    }
}

impl Drop for StatusLine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Run it once and wait (stopped past the time it may take): its stdout if it exited 0. For a
/// window on another computer.
pub fn run_once(r: &Run) -> Option<String> {
    let ctl = Arc::new(Ctl::default());
    let (watch, done) = (ctl.clone(), Arc::new(AtomicBool::new(false)));
    let over = done.clone();
    std::thread::spawn(move || {
        std::thread::sleep(TIMEOUT);
        if !over.load(SeqCst) {
            watch.stopped.store(true, SeqCst);
            watch.kill();
        }
    });
    let out = exec(r, &ctl);
    done.store(true, SeqCst);
    out
}

/// Run it and wait: its stdout if it exited 0.
fn exec(r: &Run, ctl: &Ctl) -> Option<String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = match &r.sandbox {
        Some(args) => {
            let mut c = Command::new("bwrap");
            c.args(args).arg("/bin/sh");
            c
        }
        None => Command::new("/bin/sh"),
    };
    cmd.arg("-c").arg(&r.command).current_dir(&r.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    for k in crate::engine::SCRUBBED_ENV {
        cmd.env_remove(k);
    }
    match &r.config_dir {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    cmd.env("COLUMNS", r.cols.to_string()).env("LINES", r.lines.to_string());
    // Its own process group, so a stop takes whatever it started too.
    cmd.process_group(0);
    crate::platform::die_with_parent(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    ctl.pid.store(child.id() as i32, SeqCst);
    if ctl.stopped.load(SeqCst) {
        ctl.kill();
    }
    if let Some(mut stdin) = child.stdin.take() {
        // A command that doesn't read it may have exited already: that's fine.
        let _ = stdin.write_all(r.input.as_bytes());
    }
    let mut out = Vec::new();
    if let Some(so) = child.stdout.take() {
        let _ = so.take(MAX_OUT as u64).read_to_end(&mut out);
    }
    // Past the cap: stop it. Either way its output is in: a stop from here on mustn't signal
    // a process id that may be another's once this one is gone.
    if out.len() >= MAX_OUT {
        ctl.kill();
    }
    ctl.pid.store(0, SeqCst);
    let ok = child.wait().ok()?.success();
    ok.then(|| String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_give_the_command_unless_hooks_are_off() {
        let v: Value = serde_json::from_str(r#"{"statusLine":{"type":"command","command":"~/.claude/sl.sh","padding":2,"refreshInterval":5}}"#).unwrap();
        assert_eq!(Spec::from_settings(&v), Some(Spec { command: "~/.claude/sl.sh".into(), padding: 2, refresh: Some(Duration::from_secs(5)) }));
        let off: Value = serde_json::from_str(r#"{"disableAllHooks":true,"statusLine":{"type":"command","command":"x"}}"#).unwrap();
        assert_eq!(Spec::from_settings(&off), None);
        let other: Value = serde_json::from_str(r#"{"statusLine":{"type":"text","command":"x"}}"#).unwrap();
        assert_eq!(Spec::from_settings(&other), None);
        // Under a second is a second.
        let fast: Value = serde_json::from_str(r#"{"statusLine":{"type":"command","command":"x","refreshInterval":0.2}}"#).unwrap();
        assert_eq!(Spec::from_settings(&fast).unwrap().refresh, Some(Duration::from_secs(1)));
    }

    #[test]
    fn colours_and_styles_are_kept_other_escapes_go() {
        let rows = parse("\x1b[1;32mok\x1b[0m \x1b[38;5;196mred\x1b[39m\t|\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\n\x1b[2mdim\x1b[22m\n\n");
        assert_eq!(rows.len(), 2, "empty rows at the end go");
        let text: String = rows[0].iter().map(|c| c.0).collect();
        assert_eq!(text, "ok red  |link");
        assert_eq!(rows[0][0].1.fg, Some(ANSI16[2]));
        assert_eq!(rows[0][0].1.styles & crate::grid::BOLD, crate::grid::BOLD);
        assert_eq!(rows[0][2].1, Sty::default());
        assert_eq!(rows[0][3].1.fg, Some(0xff0000));
        assert_eq!(rows[0][6].1.fg, None);
        assert!(rows[1][0].1.dim);
        let rgb = parse("\x1b[48;2;1;2;3mx");
        assert_eq!(rgb[0][0].1.bg, Some(0x010203));
    }

    #[test]
    fn a_run_gets_the_json_and_a_failure_blanks_it() {
        let run = |command: &str| Run {
            command: command.into(),
            cwd: std::env::temp_dir(),
            config_dir: None,
            sandbox: None,
            input: r#"{"model":{"display_name":"Opus"}}"#.into(),
            cols: 80,
            lines: 24,
            away: None,
        };
        let ctl = Ctl::default();
        let out = exec(&run(r#"read j; echo "$j" | tr -d '{}' ; echo "cols=$COLUMNS""#), &ctl);
        assert_eq!(out.as_deref(), Some("\"model\":\"display_name\":\"Opus\"\ncols=80\n"));
        assert_eq!(exec(&run("echo partial; exit 3"), &ctl), None);
    }

    #[test]
    fn a_newer_change_stops_the_run_in_flight() {
        let mut sl = StatusLine::default();
        sl.set_spec(Some(Spec { command: "x".into(), padding: 0, refresh: None }));
        let mk = |cmd: &'static str| move |_: &Spec| Run { command: cmd.into(), cwd: std::env::temp_dir(), config_dir: None, sandbox: None, input: String::new(), cols: 80, lines: 24, away: None };
        let wake: crate::engine::Waker = Arc::new(|| {});
        // A slow run, then a change: the slow one is killed and only the new one's rows show.
        sl.pump(wake.clone(), mk("sleep 30; echo slow"));
        let first = sl.running.as_ref().map(|r| r.0);
        let ctl = sl.running.as_ref().map(|r| r.1.clone()).unwrap();
        let t0 = Instant::now();
        while ctl.pid.load(SeqCst) == 0 && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let pid = ctl.pid.load(SeqCst);
        sl.due = Some(Instant::now());
        sl.pump(wake.clone(), mk("echo fast"));
        assert_ne!(sl.running.as_ref().map(|r| r.0), first);
        let t0 = Instant::now();
        while sl.animating() && t0.elapsed() < Duration::from_secs(5) {
            sl.pump(wake.clone(), mk("unused"));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "the slow run didn't hold it up");
        let text: String = sl.rows.iter().flatten().map(|c| c.0).collect();
        assert_eq!(text, "fast");
        // The slow one (and its sleep) is gone.
        std::thread::sleep(Duration::from_millis(100));
        assert!(!std::path::Path::new(&format!("/proc/{pid}/cmdline")).exists() || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z ")), "the slow run was killed");
    }
}
