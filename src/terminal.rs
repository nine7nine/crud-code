//! Terminals: shells in tabs of their own, shown in the window's content area in place of the
//! conversation (the title bar's terminal button, or Ctrl+`).
//!
//! The title bar's button opens your own, in your home folder. The rest each belong to a tab
//! (its account, its folder, its sandbox), opened by the tab's own button, and the page shows
//! one tab's at a time. Closing a tab closes its shells, asking first if one is running a
//! program. Its shell starts in that
//! folder with that account's config directory, so `claude` typed there is that account (signed in with the
//! plan: the API key variables are left out, as for engines). An account whose engines are
//! sandboxed gets its shell in the same sandbox: a work terminal sees what a work engine sees.
//!
//! The emulation (escape sequences, the screen, its scrollback) is Alacritty's, from the
//! alacritty_terminal crate, which also runs the shell on a pseudo-terminal and reads it on a
//! thread of its own. Here: what starts the shell, drawing its screen into the grid, and keys,
//! the mouse and pasting turned into what the shell reads.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Indexed, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};

use crate::config::{Account, Config, SandboxMode};
use crate::desk::{self, Desk, Rect};
use crate::engine::{SCRUBBED_ENV, Waker};
use crate::grid::{BOLD, Grid, ITALIC, Panel, UNDERLINE};
use crate::keys::{Key, Mods};
use crate::sandbox::{self, Policy};
use crate::scroll::{Bar, BarId, Lit};

/// Grid rows above the shell's screen, for the terminals' tabs.
pub const STRIP: i32 = 2;

/// How long a warning in the strip stays (and a second close goes ahead).
pub const WARN_FOR: Duration = Duration::from_secs(4);

/// How much each shell keeps above its screen.
const HISTORY: usize = 10_000;

/// The sixteen colours, as Crud-Code's own (its blue, green, amber, pink).
const ANSI: [u32; 16] = [
    0x3b4252, 0xf38ba8, 0x8fd18c, 0xe6c25a, 0x7d9bff, 0xc792ea, 0x5fd7d7, 0xc8ccd4, //
    0x6a6a72, 0xff9db4, 0xa8e6a0, 0xf5d97a, 0x9ab8ff, 0xdcb0ff, 0x8ae8e8, 0xf0f2f8,
];

/// The sixteen colours as the desktop's terminal has them: GNOME Console's (libadwaita's),
/// which VTE terminals built on it share.
const STANDARD: [u32; 16] = [
    0x241f31, 0xc01c28, 0x2ec27e, 0xf5c211, 0x1e78e4, 0x9841bb, 0x0ab9dc, 0xc0bfbc, //
    0x5e5c64, 0xed333b, 0x57e389, 0xf8e45c, 0x51a1ff, 0xc061cb, 0x4fd2fd, 0xf6f5f4,
];

/// The sixteen colours: the desktop terminal's (`standard`, the default) or Crud-Code's.
pub fn palette(standard: bool) -> &'static [u32; 16] {
    if standard { &STANDARD } else { &ANSI }
}

/// The cursor, and the character under a block of it.
const CURSOR: u32 = 0xc7d0e0;
const UNDER_CURSOR: u32 = crate::theme::ON_FILL;
/// Selected cells.
const SELECTED: u32 = crate::ui::SEL_BG;

/// What the shell's thread says (and the screen, when it asks something), passed to the window's
/// thread, which is woken for it.
#[derive(Clone)]
struct Listener {
    tx: mpsc::Sender<Event>,
    wake: Waker,
}

impl EventListener for Listener {
    fn send_event(&self, e: Event) {
        let _ = self.tx.send(e);
        (self.wake)();
    }
}

/// A screen's size, for the emulator.
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// What starts a shell: a program, its arguments, and whether that's a sandbox.
#[derive(Debug, PartialEq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub sandboxed: bool,
    /// Where it runs here (None: the folder it's for).
    pub dir: Option<PathBuf>,
    /// A shell on another computer (ssh): a command waits for its prompt there, however long.
    pub remote: bool,
}

/// How `account`'s shell starts in `cwd`: in its sandbox if `policy` says it has one (bwrap, as
/// its engines; see sandbox.rs), else as it is. Either way with its config directory, its own
/// GitHub CLI login where its engines have one, and without the API key variables. A sandbox's
/// `door` lets its links (and windows) out.
pub fn launch(cfg: &Config, account: &Account, cwd: &Path, policy: Option<&Policy>, door: Option<&crate::door::Door>, shell: &str) -> Launch {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let own = cfg.sandbox_for(account).mode == SandboxMode::OwnFolders;
    let gh = (account.is_work() || own).then(|| s(&account.gh_dir()));
    let config_dir = account.config_dir.as_deref().map(s);
    match policy {
        Some(p) => {
            // The engines' arguments, but its own session: a shell needs the pseudo-terminal as its
            // controlling terminal (Ctrl+C, jobs). bwrap's --new-session guards a terminal shared
            // with what's outside; this one is the sandbox's own, so typing into it (TIOCSTI) only
            // reaches this shell.
            let mut a: Vec<String> = sandbox::bwrap_args(p, &crate::config::home(), sandbox::uid()).into_iter().filter(|x| x != "--new-session").collect();
            if let Some(d) = door.filter(|_| p.kind == sandbox::Kind::Allow) {
                a.extend(d.args(sandbox::uid()));
            }
            for k in SCRUBBED_ENV {
                a.extend(["--unsetenv".into(), k.to_string()]);
            }
            match config_dir {
                Some(d) => a.extend(["--setenv".into(), "CLAUDE_CONFIG_DIR".into(), d]),
                None => a.extend(["--unsetenv".into(), "CLAUDE_CONFIG_DIR".into()]),
            }
            if let Some(g) = gh {
                a.extend(["--setenv".into(), "GH_CONFIG_DIR".into(), g]);
            }
            // Claude Code can't update itself in there (and shouldn't try).
            a.extend(["--setenv", "DISABLE_AUTOUPDATER", "1", "--chdir"].map(String::from));
            a.push(s(cwd));
            a.push(shell.to_string());
            Launch { program: sandbox::program(&a).into(), args: a, sandboxed: true, dir: None, remote: false }
        }
        None => {
            // env(1): the variables gone first, then those set, then the shell.
            let mut a: Vec<String> = Vec::new();
            for k in SCRUBBED_ENV.iter().copied().chain(config_dir.is_none().then_some("CLAUDE_CONFIG_DIR")) {
                a.extend(["-u".into(), k.to_string()]);
            }
            if let Some(d) = config_dir {
                a.push(format!("CLAUDE_CONFIG_DIR={d}"));
            }
            if let Some(g) = gh {
                a.push(format!("GH_CONFIG_DIR={g}"));
            }
            a.push(shell.to_string());
            Launch { program: "env".into(), args: a, sandboxed: false, dir: None, remote: false }
        }
    }
}

/// A root command's screen, as its output: the command line shown first and sudo's own prompts
/// gone, no trailing blanks, the last 64 KB at most.
fn out_of_sudo(screen: &str) -> String {
    let lines: Vec<&str> = screen.lines().skip(1).map(str::trim_end).filter(|l| !(l.starts_with("[sudo] ") || l.starts_with("Sorry, try again."))).collect();
    let mut s = lines.join("\n").trim_end().to_string();
    if s.len() > 64 * 1024 {
        let cut = s.len() - 64 * 1024;
        let at = (cut..s.len()).find(|&i| s.is_char_boundary(i)).unwrap_or(cut);
        s.drain(..at);
    }
    s
}

/// The user's shell.
pub fn user_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/bash".into())
}

/// One terminal: its shell, and the screen it draws.
pub struct Shell {
    /// Stable for its life.
    pub id: u64,
    /// The tab it belongs to (its pane's id); None: one started in your home folder, no tab open.
    pub owner: Option<u64>,
    pub account: Account,
    pub cwd: PathBuf,
    /// What the shell calls itself (its title), if it says.
    pub title: String,
    pub sandboxed: bool,
    /// The folders its sandbox was given besides its own (its tab's /add-dir ones, when it started).
    dirs: Vec<String>,
    /// Its sandbox's way out (links, windows), while it runs.
    pub door: Option<crate::door::Door>,
    term: Arc<FairMutex<Term<Listener>>>,
    tx: EventLoopSender,
    rx: mpsc::Receiver<Event>,
    /// Its screen's size (columns, rows) and a cell's (pixels).
    size: (usize, usize),
    cell: (u16, u16),
    exited: bool,
    /// When it was last in front (its tab's terminals bring back the last one used).
    used: u64,
    /// The pseudo-terminal's other end, a copy: asked which program is in front.
    master: Option<File>,
    /// What's in front while the shell waits at its prompt: the shell, and what started it.
    idle: Vec<String>,
    /// A command to put at its prompt once it's ready (Terminals::put), and whether it's run
    /// then (a macro's step: Terminals::run_in) or left for Enter.
    queued: Option<String>,
    run: bool,
    /// Macro steps that ended here (their token and exit status, from the title they set).
    marks: Vec<(String, i32)>,
    born: Instant,
    /// On another computer (ssh): see Launch::remote.
    remote: bool,
    /// A sandbox's root command run outside (door.rs): its exit status goes back there. Done, it
    /// closes (`back`: to its tab's conversation, where it was asked); failed, it stays with what
    /// it said until it's closed.
    done: Option<std::sync::mpsc::Sender<(i32, String)>>,
    held: bool,
    back: bool,
    /// Its exit status, once it's ended (the screen's last output is read in after).
    code: Option<i32>,
    /// Between two rows of its scrollback, how far past the lower one (0 to 1): only while it's
    /// moving.
    frac: f32,
    /// A root command's line (as `$ …` shows it), and its exit status once, to tell its tab.
    cmd: String,
    ran: Option<i32>,
}

/// How long a new shell gets to come up before a command is put at its prompt, if it doesn't say
/// it's ready by taking pastes whole.
const READY: Duration = Duration::from_millis(1500);

/// How often a selection held past the screen's edge scrolls it a row (the conversation's pace).
const EDGE_STEP: Duration = Duration::from_millis(30);

/// Whether a command needs a terminal: it asks for a password (sudo, su, ssh…), or is a program
/// you work in (an editor, a pager, top). Typed with `!`, it goes to the tab's terminal instead.
pub fn needs_terminal(cmd: &str) -> bool {
    const ASKS: &[&str] = &[
        "sudo", "doas", "su", "passwd", "ssh", "sftp", "scp", "mosh", "telnet", "makepkg", "yay", "paru", "vi", "vim", "nvim", "nano", "emacs", "micro", "helix", "hx", "less", "more", "man", "top",
        "htop", "btop", "atop", "watch", "tmux", "screen", "mc", "ranger", "nnn", "fzf", "mysql", "psql", "sqlite3", "python", "python3", "ipython", "node", "irb", "gdb", "lldb",
    ];
    // Each command of a line (`cd x && sudo make install`), past its variables.
    cmd.split(['\n', ';', '|', '&']).any(|part| {
        let mut words = part.split_whitespace().skip_while(|w| w.contains('=') && !w.starts_with('-'));
        words.next().is_some_and(|w| ASKS.contains(&w.rsplit('/').next().unwrap_or(w)))
    })
}

/// A shell block's code as a command for the prompt: without the blank lines around it, and a
/// console transcript's commands only, their "$ " (or Claude Code's "! ") taken off (when it
/// starts with one).
pub fn command_text(code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    let (a, b) = (lines.iter().position(|l| !l.trim().is_empty()), lines.iter().rposition(|l| !l.trim().is_empty()));
    let (Some(a), Some(b)) = (a, b) else { return String::new() };
    let mut lines = lines[a..=b].to_vec();
    if let Some(last) = lines.last_mut() {
        *last = last.trim_end();
    }
    let Some(p) = ["$ ", "! "].into_iter().find(|p| lines[0].starts_with(p)) else { return lines.join("\n") };
    // A transcript: the "$ " lines (and their continuations), not what they printed.
    let mut out: Vec<&str> = Vec::new();
    let mut more = false;
    for l in &lines {
        if let Some(c) = l.strip_prefix(p) {
            out.push(c);
        } else if more {
            out.push(l);
        } else {
            continue;
        }
        more = l.ends_with('\\');
    }
    out.join("\n")
}

static SHELL_IDS: AtomicU64 = AtomicU64::new(1);

impl Shell {
    /// Whether it has all of `dirs` (its tab's /add-dir folders): one started in its sandbox
    /// before a folder was added never gets it.
    fn reaches(&self, dirs: &[String]) -> bool {
        !self.sandboxed || dirs.iter().all(|d| self.dirs.contains(d))
    }

    /// Start `launch` in `cwd` on a `size` screen (columns, rows) of `cell`-pixel cells, for tab
    /// `owner`.
    #[allow(clippy::too_many_arguments)]
    fn start(owner: Option<u64>, account: Account, cwd: PathBuf, launch: Launch, size: (usize, usize), cell: (u16, u16), wake: Waker) -> std::io::Result<Shell> {
        let size = (size.0.max(2), size.1.max(2));
        let env = HashMap::from([("TERM".to_string(), "xterm-256color".to_string()), ("COLORTERM".to_string(), "truecolor".to_string())]);
        let base = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let idle = [base(&launch.program)].into_iter().chain(launch.args.last().map(|a| base(a))).collect();
        let remote = launch.remote;
        let opts = tty::Options { shell: Some(tty::Shell::new(launch.program, launch.args)), working_directory: Some(launch.dir.unwrap_or_else(|| cwd.clone())), drain_on_exit: true, env };
        let pty = tty::new(&opts, window_size(size, cell), 0)?;
        let master = pty.file().try_clone().ok();
        let (etx, rx) = mpsc::channel();
        let listener = Listener { tx: etx, wake };
        let config = TermConfig { scrolling_history: HISTORY, ..TermConfig::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &Size { cols: size.0, rows: size.1 }, listener.clone())));
        let ev = EventLoop::new(term.clone(), listener, pty, false, false)?;
        let tx = ev.channel();
        // Its thread ends when the shell does, or when this is dropped (Shutdown).
        let _ = ev.spawn();
        let id = SHELL_IDS.fetch_add(1, Ordering::Relaxed);
        Ok(Shell {
            id,
            owner,
            account,
            cwd,
            title: String::new(),
            sandboxed: launch.sandboxed,
            dirs: Vec::new(),
            door: None,
            term,
            tx,
            rx,
            size,
            cell,
            exited: false,
            used: 0,
            master,
            idle,
            queued: None,
            run: false,
            marks: Vec::new(),
            born: Instant::now(),
            remote,
            done: None,
            cmd: String::new(),
            ran: None,
            held: false,
            back: false,
            code: None,
            frac: 0.0,
        })
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.tx.send(Msg::Input(Cow::Owned(bytes)));
        }
    }

    /// The program it's running, if it isn't waiting at its prompt: what the terminal has in
    /// front (its foreground process group), unless that's the shell itself.
    pub fn running(&self) -> Option<String> {
        let pg = rustix::termios::tcgetpgrp(self.master.as_ref()?).ok()?;
        let name = std::fs::read_to_string(format!("/proc/{}/comm", pg.as_raw_nonzero())).ok()?;
        let name = name.trim();
        // (A name is cut to 15 bytes there.)
        let shell = self.idle.iter().any(|i| i == name || (name.len() >= 15 && i.starts_with(name)));
        (!name.is_empty() && !shell).then(|| name.to_string())
    }

    /// The tab's words: the shell's title, else the folder's name.
    pub fn label(&self) -> String {
        if !self.title.trim().is_empty() {
            return self.title.trim().to_string();
        }
        self.cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| crate::config::tilde(&self.cwd))
    }

    /// A new size (columns, rows of `cell`-pixel cells): the screen and the shell both hear.
    fn resize(&mut self, size: (usize, usize), cell: (u16, u16)) {
        let size = (size.0.max(2), size.1.max(2));
        if size == self.size && cell == self.cell {
            return;
        }
        (self.size, self.cell) = (size, cell);
        self.term.lock().resize(Size { cols: size.0, rows: size.1 });
        let _ = self.tx.send(Msg::Resize(window_size(size, cell)));
    }

    /// Take in what the shell's thread said: whether the screen changed, and text it put on the
    /// clipboard (OSC 52).
    fn pump(&mut self, pal: &[u32; 16]) -> (bool, Option<String>) {
        let (mut changed, mut copy) = (false, None);
        while let Ok(e) = self.rx.try_recv() {
            changed = true;
            match e {
                Event::Title(t) => match crate::macros::mark(&t) {
                    Some(m) => self.marks.push(m),
                    None => self.title = t,
                },
                Event::ResetTitle => self.title.clear(),
                Event::PtyWrite(s) => self.send(s.into_bytes()),
                Event::ClipboardStore(_, s) => copy = Some(s),
                Event::ColorRequest(i, reply) => {
                    let c = colour_at(i, self.term.lock().colors(), pal).unwrap_or(if i == NamedColor::Background as usize { 0x101218 } else { 0xd0d0d0 });
                    self.send(reply(Rgb { r: (c >> 16) as u8, g: (c >> 8) as u8, b: c as u8 }).into_bytes());
                }
                Event::TextAreaSizeRequest(reply) => self.send(reply(window_size(self.size, self.cell)).into_bytes()),
                Event::ChildExit(st) if self.held => self.code = Some(st.code().unwrap_or(1)),
                // (After its last output.)
                Event::Exit if self.held => {
                    let code = self.code.unwrap_or(1);
                    if let Some(d) = self.done.take() {
                        let _ = d.send((code, self.output()));
                    }
                    self.ran = Some(code);
                    self.exited = code == 0;
                    self.title = format!("{} · exit {code}", self.title);
                }
                Event::Exit | Event::ChildExit(_) => self.exited |= !self.held,
                _ => {}
            }
        }
        (changed, copy)
    }

    /// What a root command run outside printed, for whoever asked: its screen and scrollback,
    /// without the command line shown first or sudo's password prompts.
    fn output(&self) -> String {
        let t = self.term.lock();
        let g = t.grid();
        let text = t.bounds_to_string(Point::new(g.topmost_line(), Column(0)), Point::new(g.bottommost_line(), g.last_column()));
        out_of_sudo(&text)
    }

    /// Back to the bottom of the screen, nothing selected (typing does this).
    fn back_down(&mut self) {
        self.frac = 0.0;
        let mut t = self.term.lock();
        t.selection = None;
        t.scroll_display(Scroll::Bottom);
    }

    /// Moved by `rows` of its scrollback (up positive; parts of a row too): false once it's at its
    /// end that way.
    fn scroll_by(&mut self, rows: f32) -> bool {
        let mut t = self.term.lock();
        let (off, most) = (t.grid().display_offset(), t.grid().history_size());
        let (to, frac, went) = crate::scroll::along(off, self.frac, rows, most);
        self.frac = frac;
        if to != off {
            t.scroll_display(Scroll::Delta(to as i32 - off as i32));
        }
        went
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Pasted text: bracketed when the program asks (so it's taken as text, not typed keys).
    fn paste(&mut self, t: &str) {
        self.back_down();
        let bytes = if self.mode().contains(TermMode::BRACKETED_PASTE) {
            // Its own end marker inside would end the paste early: taken out.
            format!("\x1b[200~{}\x1b[201~", t.replace("\x1b[201~", "")).into_bytes()
        } else {
            t.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        };
        self.send(bytes);
    }

    /// Put the queued command at the prompt once the shell's ready for it: taking pastes whole,
    /// or a moment after it started. Never run: a shell that would run each line of one that has
    /// several doesn't get it (Err: why). None: nothing to put, or not yet.
    fn deliver(&mut self) -> Option<Result<(), String>> {
        self.queued.as_ref()?;
        let whole = self.mode().contains(TermMode::BRACKETED_PASTE);
        // (Another computer's: its prompt may be a while, and a password prompt before it isn't
        // one to type into.)
        if !whole && (self.remote || self.born.elapsed() < READY) {
            return None;
        }
        let t = self.queued.take()?;
        if self.run {
            // (Each line run as it comes is what's asked here.)
            self.run = false;
            self.paste(&t);
            self.send(b"\r".to_vec());
            return Some(Ok(()));
        }
        if !whole && t.contains('\n') {
            return Some(Err("This shell would run each line as it's pasted, so the command wasn't put in: copy it instead.".into()));
        }
        self.paste(&t);
        Some(Ok(()))
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Its thread stops and lets the shell go (a hangup).
        let _ = self.tx.send(Msg::Shutdown);
    }
}

fn window_size(size: (usize, usize), cell: (u16, u16)) -> WindowSize {
    WindowSize { num_cols: size.0 as u16, num_lines: size.1 as u16, cell_width: cell.0, cell_height: cell.1 }
}

/// A click in the terminals' strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StripHit {
    Tab(usize),
    /// A tab's ×.
    Close(usize),
    New,
    /// An option of the ask shown (door.rs).
    Answer(usize),
}

/// Every terminal, whose are shown, the one in front, and where things were last drawn (for the
/// mouse).
pub struct Terminals {
    pub tabs: Vec<Shell>,
    pub current: usize,
    /// Whose terminals the page shows: a tab's (its pane's id), or None (those in your home
    /// folder).
    pub group: Option<u64>,
    /// Counts each time one comes to the front.
    tick: u64,
    /// Said in the strip for a moment (a program running in one about to close).
    warn: Option<(String, Instant)>,
    wake: Waker,
    /// The screen's top-left in window pixels, and a cell's size.
    at: (f32, f32),
    cell: (f32, f32),
    /// The size the next one starts at (the last screen's).
    size: (usize, usize),
    strip: Vec<(Rect, StripHit)>,
    /// A mouse button held over the screen: reported to the program (its number), or selecting.
    held: Option<u8>,
    selecting: bool,
    /// A selection held past the screen's top (-1) or bottom (1): it keeps scrolling that way,
    /// a row each [`EDGE_STEP`] (since the time kept).
    drag_edge: (i32, Instant),
    /// The last cell a held or moving pointer was reported at.
    last_cell: Option<(usize, usize)>,
    /// The scrollbar as last drawn, in cells (none: no scrollback), and how it's drawn (the
    /// window says: under the pointer, held).
    pub bar: Option<Bar>,
    pub bar_lit: Lit,
    /// The screen while it's between two rows of the scrollback, and how much higher than its
    /// rows it's drawn then (0 to 1 of a row; see `draw`).
    sheet: Option<Grid>,
    shift: f32,
    /// Wheel movement a program is owed: less than a whole step of what it takes.
    owed: f32,
    /// Where the pointer last was (window pixels): what the strip lights under it.
    pub pointer: (f32, f32),
    /// The usual sixteen colours rather than Crud-Code's (config: terminal_colours).
    pub standard: bool,
    /// A terminal's sandbox asking for something (set and answered by main.rs).
    pub ask: Option<TermAsk>,
}

/// What a terminal's sandbox asks, shown in the strip while its terminal's group is.
#[derive(Clone, Debug, PartialEq)]
pub struct TermAsk {
    pub id: u64,
    /// The terminal asking (Shell::id).
    pub shell: u64,
    pub question: String,
    pub options: Vec<String>,
    /// When it was put up: a click that lands as it appears (meant for what was there) doesn't
    /// answer it.
    pub at: Instant,
}

impl TermAsk {
    pub fn settled(&self) -> bool {
        self.at.elapsed() >= Duration::from_millis(500)
    }
}

/// What the terminals' pump found.
#[derive(Default)]
pub struct Pumped {
    pub changed: bool,
    /// Text a program put on the clipboard.
    pub copy: Option<String>,
    /// Shells that ended (their tabs closed).
    pub ended: usize,
    /// A root command run from a tab's conversation is done: back to it.
    pub back: bool,
    /// Root commands asked in a tab's conversation that ended: the tab, the command, its exit
    /// status.
    pub roots: Vec<(u64, String, i32)>,
    /// Macro steps that ended: the shell, the step's token, its exit status.
    pub marks: Vec<(u64, String, i32)>,
}

impl Terminals {
    pub fn new(wake: Waker) -> Terminals {
        Terminals {
            tabs: Vec::new(),
            current: 0,
            wake,
            at: (0.0, 0.0),
            cell: (1.0, 1.0),
            size: (80, 24),
            strip: Vec::new(),
            held: None,
            selecting: false,
            drag_edge: (0, Instant::now()),
            last_cell: None,
            bar: None,
            bar_lit: Lit::Rest,
            sheet: None,
            shift: 0.0,
            owed: 0.0,
            pointer: (-1.0, -1.0),
            standard: false,
            group: None,
            tick: 0,
            warn: None,
            ask: None,
        }
    }

    /// The grid's size now (columns, rows, a cell's pixels): what the next terminal starts at.
    pub fn set_size(&mut self, cols: i32, rows: i32, cell: (f32, f32)) {
        self.size = (cols.max(2) as usize, (rows - STRIP).max(2) as usize);
        self.cell = cell;
    }

    /// A new terminal for tab `owner` (its `account`, in `cwd`), in front.
    /// A terminal for a tab on another computer: a login shell in its folder there, over your own
    /// ssh login to it (Crud-Code's own key only runs Crud-Code there).
    pub fn open_ssh(&mut self, account: &Account, r: &crate::host::Remote, cwd: &Path, owner: Option<u64>) -> Result<(), String> {
        let args = crate::host::terminal_ssh(r, &account.name, cwd)?;
        let l = Launch { program: "ssh".into(), args, sandboxed: false, dir: Some(crate::config::home()), remote: true };
        let cell = (self.cell.0.round().max(1.0) as u16, self.cell.1.round().max(1.0) as u16);
        let sh = Shell::start(owner, account.clone(), cwd.to_path_buf(), l, self.size, cell, self.wake.clone()).map_err(|e| format!("ssh didn't start: {e}"))?;
        self.tabs.push(sh);
        self.group = owner;
        self.focus(self.tabs.len() - 1);
        Ok(())
    }

    /// `dirs`: the folders its tab was given besides its own (/add-dir), in its sandbox too.
    pub fn open(&mut self, cfg: &Config, account: &Account, cwd: &Path, dirs: &[String], owner: Option<u64>) -> Result<(), String> {
        let policy = sandbox::policy(cfg, account, cwd, dirs);
        if policy.is_some() && !sandbox::available() {
            return Err(format!("{}'s terminals run sandboxed, but bubblewrap (bwrap) isn't installed", account.name));
        }
        let door = policy.as_ref().filter(|p| p.kind == sandbox::Kind::Allow).and_then(|_| crate::door::Door::new(&account.name, cfg.sandbox_for(account).windows));
        let l = launch(cfg, account, cwd, policy.as_ref(), door.as_ref(), &user_shell());
        let cell = (self.cell.0.round().max(1.0) as u16, self.cell.1.round().max(1.0) as u16);
        let mut sh = Shell::start(owner, account.clone(), cwd.to_path_buf(), l, self.size, cell, self.wake.clone()).map_err(|e| format!("the shell didn't start: {e}"))?;
        (sh.door, sh.dirs) = (door, dirs.to_vec());
        self.tabs.push(sh);
        self.group = owner;
        self.focus(self.tabs.len() - 1);
        Ok(())
    }

    /// A sandbox's root command (sudo's arguments), outside, in a terminal of its own in front:
    /// the command as typed, then sudo. `done` hears its exit status; `back`: asked in a tab's
    /// conversation (it goes back there once done).
    pub fn open_outside(&mut self, account: &Account, cwd: &Path, owner: Option<u64>, argv: &[String], done: std::sync::mpsc::Sender<(i32, String)>, back: bool) -> Result<(), String> {
        let mut args: Vec<String> = SCRUBBED_ENV.iter().flat_map(|k| ["-u".to_string(), k.to_string()]).collect();
        args.extend(["/bin/sh".into(), "-c".into(), "printf '$ %s\\n' \"$0\"; exec sudo \"$@\"".into(), crate::door::What::command(argv)]);
        args.extend(argv.iter().cloned());
        let dir = if cwd.is_dir() { cwd.to_path_buf() } else { crate::config::home() };
        let l = Launch { program: "env".into(), args, sandboxed: false, dir: Some(dir.clone()), remote: false };
        let cell = (self.cell.0.round().max(1.0) as u16, self.cell.1.round().max(1.0) as u16);
        let mut sh = Shell::start(owner, account.clone(), dir, l, self.size, cell, self.wake.clone()).map_err(|e| format!("sudo didn't start: {e}"))?;
        sh.title = format!("sudo {}", argv.iter().find(|a| !a.starts_with('-')).map(|a| a.rsplit('/').next().unwrap_or(a)).unwrap_or(""));
        (sh.done, sh.held, sh.back, sh.cmd) = (Some(done), true, back, crate::door::What::command(argv));
        self.tabs.push(sh);
        self.group = owner;
        self.focus(self.tabs.len() - 1);
        Ok(())
    }

    /// Tab `owner` has a terminal open (None: one in your home folder).
    pub fn has(&self, owner: Option<u64>) -> bool {
        self.tabs.iter().any(|t| t.owner == owner)
    }

    /// The terminals the page shows, by index.
    fn mine(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.tabs.len()).filter(move |&i| self.tabs[i].owner == self.group)
    }

    /// Terminal `i` to the front.
    pub fn focus(&mut self, i: usize) {
        if let Some(t) = self.tabs.get_mut(i) {
            self.tick += 1;
            t.used = self.tick;
            self.current = i;
        }
    }

    /// Show tab `owner`'s terminals, the one used last that has its added folders (`dirs`) in
    /// front; whether there's one.
    pub fn show(&mut self, owner: Option<u64>, dirs: &[String]) -> bool {
        self.group = owner;
        match self.mine().filter(|&i| self.tabs[i].reaches(dirs)).max_by_key(|&i| self.tabs[i].used) {
            Some(i) => {
                self.focus(i);
                true
            }
            None => false,
        }
    }

    /// After some closed: the one in front stays if it's still there, else the group's last used.
    fn settle(&mut self, front: Option<u64>) {
        match front.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            Some(i) => self.current = i,
            None => {
                self.show(self.group, &[]);
            }
        }
    }

    pub fn close(&mut self, i: usize) {
        if i < self.tabs.len() {
            let front = self.shown().map(|t| t.id);
            self.tabs.remove(i);
            self.settle(front);
        }
    }

    /// Tab `owner` closed: its terminals go with it.
    pub fn close_owned(&mut self, owner: Option<u64>) {
        let front = self.shown().map(|t| t.id);
        self.tabs.retain(|t| t.owner != owner);
        self.settle(front);
    }

    /// A program running in one of tab `owner`'s terminals (what's in front there), if any.
    pub fn running_in(&self, owner: Option<u64>) -> Option<String> {
        self.tabs.iter().filter(|t| t.owner == owner).find_map(Shell::running)
    }

    /// Say `s` in the strip for a moment.
    pub fn warn(&mut self, s: impl Into<String>) {
        self.warn = Some((s.into(), Instant::now()));
    }

    /// The next of the group's terminals along (or back).
    pub fn cycle(&mut self, back: bool) {
        let v: Vec<usize> = self.mine().collect();
        let n = v.len();
        if n > 1 {
            let k = v.iter().position(|&i| i == self.current).unwrap_or(0);
            self.focus(v[if back { (k + n - 1) % n } else { (k + 1) % n }]);
        }
    }

    /// The terminal in front, if the page has one.
    pub fn shown(&self) -> Option<&Shell> {
        self.tabs.get(self.current).filter(|t| t.owner == self.group)
    }

    fn cur(&mut self) -> Option<&mut Shell> {
        let g = self.group;
        self.tabs.get_mut(self.current).filter(|t| t.owner == g)
    }

    /// Take in what every shell said; close those that ended.
    pub fn pump(&mut self) -> Pumped {
        let mut out = Pumped::default();
        let pal = palette(self.standard);
        let mut warn = None;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let (changed, copy) = t.pump(pal);
            out.changed |= changed && i == self.current;
            out.copy = copy.or(out.copy);
            if let Some(code) = t.ran.take()
                && let (true, Some(owner)) = (t.back, t.owner)
            {
                out.roots.push((owner, t.cmd.clone(), code));
            }
            out.marks.extend(t.marks.drain(..).map(|(token, rc)| (t.id, token, rc)));
            match t.deliver() {
                Some(Err(e)) => warn = Some(e),
                Some(Ok(())) => out.changed |= i == self.current,
                None => {}
            }
        }
        if let Some(w) = warn {
            self.warn(w);
            out.changed = true;
        }
        if self.tabs.iter().any(|t| t.exited) {
            let front = self.shown().map(|t| t.id);
            let before = self.tabs.len();
            out.back = self.tabs.iter().any(|t| t.exited && t.back);
            self.tabs.retain(|t| !t.exited);
            out.ended = before - self.tabs.len();
            out.changed = true;
            self.settle(front);
        }
        out
    }

    /// Draw the terminal in front into `g` (its screen from row STRIP), its grid's top-left at
    /// window pixels `at` with `cell`-sized cells. `ink`: the theme's text and background (for
    /// reversed cells); `focused`: the window has the keyboard (a solid cursor, else hollow).
    pub fn draw(&mut self, g: &mut Grid, at: (f32, f32), cell: (f32, f32), ink: (u32, u32), focused: bool) {
        let (rows, cols) = g.dim();
        // (Its last column is the scrollbar's.)
        let size = ((cols - 1).max(2) as usize, (rows - STRIP).max(2) as usize);
        self.at = (at.0, at.1 + STRIP as f32 * cell.1);
        self.cell = cell;
        self.size = size;
        let px = (cell.0.round().max(1.0) as u16, cell.1.round().max(1.0) as u16);
        let group = self.group;
        let Some(sh) = self.tabs.get_mut(self.current).filter(|t| t.owner == group) else { return };
        sh.resize(size, px);
        let term = sh.term.lock();
        let history = term.grid().history_size();
        let c = term.renderable_content();
        let colors = c.colors;
        let pal = palette(self.standard);
        let off = c.display_offset as i32;
        let sel = c.selection;
        // Between two rows (a touchpad's scrolling): the screen goes on a sheet of its own, from the
        // row above it, drawn `shift` of a row higher and cut off at its edges.
        if off as usize >= history {
            sh.frac = 0.0;
        }
        let shift = if sh.frac > 0.0 { 1.0 - sh.frac } else { 0.0 };
        let mut sheet = self.sheet.take().filter(|_| shift > 0.0);
        let mut top = STRIP;
        if shift > 0.0 {
            let sheet = sheet.get_or_insert_with(|| Grid::new(1, 1));
            sheet.resize(rows + 1, cols);
            sheet.erase();
            top += 1;
        }
        self.shift = shift;
        let on = sheet.as_mut().unwrap_or(&mut *g);
        let above = (shift > 0.0).then(|| Line(-(off + 1)));
        let extra = above.into_iter().flat_map(|l| (0..term.columns()).map(move |x| Point::new(l, Column(x)))).map(|point| Indexed { point, cell: &term.grid()[point] });
        for cell in extra.chain(c.display_iter) {
            let f = cell.flags;
            if f.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let y = cell.point.line.0 + off + top;
            let x = cell.point.column.0 as i32;
            let mut fg = resolve(cell.fg, colors, pal);
            let mut bg = resolve(cell.bg, colors, pal);
            if f.contains(Flags::INVERSE) {
                (fg, bg) = (Some(bg.unwrap_or(ink.1)), Some(fg.unwrap_or(ink.0)));
            }
            if f.contains(Flags::DIM) {
                fg = Some(desk::mix(fg.unwrap_or(ink.0), bg.unwrap_or(ink.1), 0.4));
            }
            if f.contains(Flags::HIDDEN) {
                fg = Some(bg.unwrap_or(ink.1));
            }
            if sel.is_some_and(|s| s.contains(cell.point)) {
                bg = Some(SELECTED);
            }
            match fg {
                Some(v) => on.set_fg(v),
                None => on.set_fg_default(),
            }
            match bg {
                Some(v) => on.set_bg(v),
                None => on.set_bg_default(),
            }
            let mut st = 0;
            if f.contains(Flags::BOLD) {
                st |= BOLD;
            }
            if f.contains(Flags::ITALIC) {
                st |= ITALIC;
            }
            if f.intersects(Flags::ALL_UNDERLINES) {
                st |= UNDERLINE;
            }
            on.set_styles(st);
            let ch = if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c };
            on.put_char_yx(y, x, ch);
        }
        // The cursor, where the screen is at its bottom.
        let cur = c.cursor;
        if off == 0 && cur.shape != CursorShape::Hidden {
            let (y, x) = (cur.point.line.0 + top, cur.point.column.0 as i32);
            let colour = colors[NamedColor::Cursor].map(rgb).unwrap_or(CURSOR);
            let (y0, x0) = (y as f32, x as f32);
            match cur.shape {
                CursorShape::Block if focused => {
                    let at = term.grid()[cur.point].c;
                    on.set_fg(UNDER_CURSOR);
                    on.set_bg(colour);
                    on.set_styles(0);
                    on.put_char_yx(y, x, if at == '\0' { ' ' } else { at });
                }
                CursorShape::Beam if focused => on.panel(Panel { y0, x0, y1: y0 + 1.0, x1: x0 + 0.12, fill: colour, border: None, shadow: false, radius: 0.0 }),
                CursorShape::Underline if focused => on.panel(Panel { y0: y0 + 0.88, x0, y1: y0 + 1.0, x1: x0 + 1.0, fill: colour, border: None, shadow: false, radius: 0.0 }),
                _ => on.panel(Panel { y0, x0, y1: y0 + 1.0, x1: x0 + 1.0, fill: ink.1, border: Some(colour), shadow: false, radius: 0.1 }),
            }
        }
        // A slim scrollbar when there's scrollback, as the chat's: wider under the pointer and held.
        self.bar = (history > 0).then(|| {
            let from = (history as i32 - off) as f32 - sh.frac;
            Bar::column(BarId::Shell, cols - 1, (STRIP, rows), history as f32 + size.1 as f32, size.1 as f32, from)
        });
        if let Some(b) = &self.bar {
            g.panel(b.panel(self.bar_lit));
        }
        self.sheet = sheet;
        g.set_bg_default();
        g.set_fg_default();
        g.set_styles(0);
    }

    /// The shown terminals' tabs across `r` (window pixels), narrower as there are more, and a
    /// warning for a moment.
    pub fn draw_strip(&mut self, d: &mut Desk, r: Rect) {
        self.strip.clear();
        let cy = r.cy();
        let mut x = r.x;
        let gap = d.u(6.0);
        let l = d.look;
        // The same pills as the title bar's tabs: a dot, which is the tab's × under the pointer,
        // and its name (chrome.rs draws those).
        let (h, pad, dot) = (d.u(28.0), d.u(crate::chrome::TAB_PAD), d.u(10.0));
        let over = |r: &Rect| r.contains(self.pointer.0, self.pointer.1);
        let mine: Vec<usize> = self.mine().collect();
        let each = ((r.w - d.u(60.0)) / mine.len().max(1) as f32 - gap - 2.0 * pad - d.u(18.0)).clamp(d.u(40.0), d.u(220.0));
        for i in mine {
            let t = &self.tabs[i];
            let tint = if t.account.is_work() { l.work } else { l.accent };
            let lit = i == self.current;
            let label = d.fit(&t.label(), desk::BODY, lit, each);
            // (As wide as its bold name, so nothing moves as another comes to the front.)
            let w = d.width(&label, desk::BODY, true) + 2.0 * pad + dot + d.u(8.0);
            let c = Rect::new(x, (cy - h / 2.0).round(), w.ceil(), h);
            let (cx, near) = (c.x + pad + dot / 2.0, d.u(9.0));
            let close = Rect::new(cx - near, c.cy() - near, 2.0 * near, 2.0 * near);
            if lit || over(&c) {
                d.fill_a(c, h / 2.0, l.fg, if lit { 0.10 } else { 0.05 });
            }
            if over(&close) {
                d.fill_a(close, near, l.err, 0.18);
                d.cross(cx, c.cy(), l.err);
            } else {
                d.fill(Rect::new(cx - dot / 2.0, c.cy() - dot / 2.0, dot, dot), dot / 2.0, tint);
            }
            d.text_a(cx + dot / 2.0 + d.u(8.0), c.cy(), &label, desk::BODY, lit, l.fg, if lit { 1.0 } else { 0.62 });
            // (Ahead of the tab, so the × wins.)
            self.strip.push((close, StripHit::Close(i)));
            self.strip.push((c, StripHit::Tab(i)));
            x = c.r() + gap;
        }
        // The + as the title bar's: plain, with a wash under the pointer.
        let plus = Rect::new(x, (cy - h / 2.0).round(), h, h);
        if over(&plus) {
            d.fill_a(plus, h / 2.0, l.fg, 0.08);
        }
        let (arm, th) = (d.u(10.0), d.u(1.5).max(1.0));
        let (px, py) = (plus.x + h / 2.0, plus.cy());
        d.fill_a(Rect::new(px - arm / 2.0, py - th / 2.0, arm, th), 0.0, l.fg, 0.8);
        d.fill_a(Rect::new(px - th / 2.0, py - arm / 2.0, th, arm), 0.0, l.fg, 0.8);
        self.strip.push((plus, StripHit::New));
        // An ask from one of these terminals' sandboxes: its question, then its options.
        if let Some(ask) = self.ask.clone().filter(|a| self.tabs.iter().any(|t| t.id == a.shell && t.owner == self.group)) {
            let work = self.tabs.iter().find(|t| t.id == ask.shell).is_some_and(|t| t.account.is_work());
            let tint = if work { l.work } else { l.accent };
            let room: f32 = ask.options.iter().enumerate().map(|(i, o)| d.chip_rect(0.0, cy, false, o, i == 0, 0.0).w + gap).sum();
            let mut x = plus.r() + d.u(18.0);
            let q = d.fit(&ask.question, desk::BODY, true, (r.r() - x - room - d.u(12.0)).max(d.u(40.0)));
            x += d.text(x, cy, &q, desk::BODY, true, l.fg) + d.u(12.0);
            for (i, o) in ask.options.iter().enumerate() {
                let c = d.chip(x, cy, None, o, i == 0, if i + 1 == ask.options.len() { l.dim } else { tint });
                self.strip.push((c, StripHit::Answer(i)));
                x = c.r() + gap;
            }
            return;
        }
        if let Some((w, at)) = &self.warn
            && at.elapsed() < WARN_FOR
        {
            let w = d.fit(w, desk::SMALL, false, r.r() - plus.r() - d.u(18.0));
            d.text(plus.r() + d.u(18.0), cy, &w, desk::SMALL, false, l.warn);
        }
    }

    /// A warning in the strip is up (a frame is due when it goes).
    pub fn warning(&self) -> bool {
        self.warn.as_ref().is_some_and(|w| w.1.elapsed() < WARN_FOR)
    }

    /// Terminal `i`'s pill in the strip, as last drawn.
    pub fn strip_tab(&self, i: usize) -> Option<Rect> {
        self.strip.iter().find(|h| h.1 == StripHit::Tab(i)).map(|h| h.0)
    }

    /// What's in the strip at (x, y).
    pub fn strip_at(&self, x: f32, y: f32) -> Option<StripHit> {
        self.strip.iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// The screen's cell at window pixels (x, y), if it's on it: (row, column, which half).
    /// Between two rows of the scrollback, the row above the screen shows too: -1.
    fn cell_at(&self, x: f32, y: f32) -> Option<(i32, usize, Side)> {
        let (cx, cy) = ((x - self.at.0) / self.cell.0, (y - self.at.1) / self.cell.1);
        let (cols, rows) = self.size;
        if cx < 0.0 || cy < 0.0 || cy >= rows as f32 {
            return None;
        }
        let row = if self.shift > 0.0 { (cy + self.shift).floor() as i32 - 1 } else { cy.floor() as i32 };
        Some((row, (cx.floor() as usize).min(cols - 1), if cx.fract() < 0.5 { Side::Left } else { Side::Right }))
    }

    /// A key: to the shell (back at the bottom of its screen).
    pub fn key(&mut self, k: Key, m: Mods) {
        let Some(sh) = self.cur() else { return };
        let app = sh.mode().contains(TermMode::APP_CURSOR);
        if let Some(b) = key_bytes(k, m, app) {
            sh.back_down();
            sh.send(b);
        }
    }

    /// Typed text: to the shell.
    pub fn text(&mut self, t: &str) {
        let Some(sh) = self.cur() else { return };
        sh.back_down();
        sh.send(t.as_bytes().to_vec());
    }

    /// Pasted text: bracketed when the program asks (so it's taken as text, not typed keys).
    pub fn paste(&mut self, t: &str) {
        if let Some(sh) = self.cur() {
            sh.paste(t);
        }
    }

    /// A file or folder dropped on it: its path at the prompt, quoted if the shell needs it, and
    /// a space after (as other terminals do); not run.
    pub fn drop_path(&mut self, path: &std::path::Path) {
        self.paste(&format!("{} ", shell_word(&path.to_string_lossy())));
    }

    /// Put `cmd` at the prompt of one of tab `owner`'s terminals, the one used last that isn't
    /// running a program and has the tab's added folders (`dirs`), and bring it to the front: pasted once its shell is ready, never run
    /// (Enter is yours). False: none of them is free (open one, then put).
    pub fn put(&mut self, owner: Option<u64>, dirs: &[String], cmd: &str) -> bool {
        let free = self.tabs.iter().enumerate().filter(|(_, t)| t.owner == owner && !t.exited && t.reaches(dirs) && t.running().is_none()).max_by_key(|(_, t)| t.used).map(|(i, _)| i);
        let Some(i) = free else { return false };
        self.group = owner;
        self.focus(i);
        let t = &mut self.tabs[i];
        t.queued = Some(cmd.to_string());
        if let Some(Err(e)) = t.deliver() {
            self.warn(e);
        }
        true
    }

    /// Run `text` in shell `id` (a macro's step), once it's ready, and bring it to the front.
    /// False: it's gone, busy with a program, or lacks one of the tab's added folders (`dirs`).
    pub fn run_in(&mut self, id: u64, dirs: &[String], text: &str) -> bool {
        let Some(i) = self.tabs.iter().position(|t| t.id == id && !t.exited && t.reaches(dirs) && t.running().is_none() && t.queued.is_none()) else { return false };
        self.group = self.tabs[i].owner;
        self.focus(i);
        let t = &mut self.tabs[i];
        (t.queued, t.run) = (Some(text.to_string()), true);
        t.deliver();
        true
    }

    /// Shell `id` is still open.
    pub fn alive(&self, id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == id && !t.exited)
    }

    /// The shell opened last (its id).
    pub fn newest(&self) -> Option<u64> {
        self.tabs.iter().map(|t| t.id).max()
    }

    /// Shell `id` runs on another computer.
    pub fn remote(&self, id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == id && t.remote)
    }

    /// A command waits for its shell to be ready.
    pub fn waiting(&self) -> bool {
        self.tabs.iter().any(|t| t.queued.is_some())
    }

    /// The wheel or a touchpad over the screen, `rows` of it (up positive; parts of a row too),
    /// which is `steps` of a wheel: to a program that asked for the mouse, as arrow keys on a
    /// full-screen one that scrolls itself, else through the scrollback. False once that's at its
    /// end that way.
    pub fn scroll_by(&mut self, rows: f32, steps: f32, x: f32, y: f32) -> bool {
        let cell = self.cell_at(x, y);
        let owed = self.owed;
        // Whole ones of what it takes; the rest is owed (turned round, it isn't).
        let whole = |more: f32| {
            let all = if owed * more < 0.0 { more } else { owed + more };
            let n = (all + 1e-3_f32.copysign(all)).trunc();
            (n as i32, all - n)
        };
        let Some(sh) = self.cur() else { return false };
        let mode = sh.mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let (n, rest) = whole(steps);
            if let Some((row, col, _)) = cell {
                let b = if n > 0 { 64 } else { 65 };
                for _ in 0..n.unsigned_abs() {
                    sh.send(mouse_report(b, col, row.max(0) as usize, true, mode.contains(TermMode::SGR_MOUSE)));
                }
            }
            self.owed = rest;
            cell.is_some()
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let (n, rest) = whole(rows);
            let k = if n > 0 { Key::Up } else { Key::Down };
            let app = mode.contains(TermMode::APP_CURSOR);
            for _ in 0..n.unsigned_abs() {
                sh.send(key_bytes(k, Mods::default(), app).unwrap_or_default());
            }
            self.owed = rest;
            true
        } else {
            let went = sh.scroll_by(rows);
            // (A selection being dragged follows: the pointer is over another row now.)
            self.extend();
            went
        }
    }

    /// The terminal in front, and how far past a whole row of its scrollback it is (none: its
    /// program does the scrolling, in steps of its own).
    pub fn between(&mut self) -> Option<(u64, Option<f32>)> {
        let sh = self.cur()?;
        let mode = sh.mode();
        let own = mode.intersects(TermMode::MOUSE_MODE) || mode.contains(TermMode::ALT_SCREEN);
        Some((sh.id, (!own).then_some(sh.frac)))
    }

    /// Terminal `id` onto the nearest whole row.
    pub fn settle_on(&mut self, id: u64) {
        self.owed = 0.0;
        if let Some(sh) = self.tabs.iter_mut().find(|t| t.id == id) {
            let to = if sh.frac >= 0.5 { 1.0 - sh.frac } else { -sh.frac };
            sh.scroll_by(to);
            sh.frac = 0.0;
        }
    }

    /// The scrollbar dragged: `first` rows of the scrollback above what's shown.
    pub fn scroll_to(&mut self, first: f32) {
        let Some(sh) = self.cur() else { return };
        sh.frac = 0.0;
        let mut t = sh.term.lock();
        let want = t.grid().history_size() as i32 - first.round().max(0.0) as i32;
        let now = t.grid().display_offset() as i32;
        if want != now {
            t.scroll_display(Scroll::Delta(want - now));
        }
    }

    /// Between two rows: the screen's own grid, how much higher it's drawn (in rows), and the
    /// window rows it's cut off at.
    pub fn sheet(&self) -> Option<(&Grid, f32, (i32, i32))> {
        self.sheet.as_ref().map(|s| (s, self.shift, (STRIP, s.dim().0 - 1)))
    }

    /// Shift+PageUp/PageDown: a screen of scrollback.
    pub fn page(&mut self, up: bool) {
        if let Some(sh) = self.cur() {
            sh.frac = 0.0;
            sh.term.lock().scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
        }
    }

    /// A mouse button down over the screen: to a program that asked for the mouse (unless Shift is
    /// held), else selecting (a word on a double click, a line on a triple). True if it was on
    /// the screen.
    pub fn press(&mut self, x: f32, y: f32, button: u8, clicks: u8, mods: Mods) -> bool {
        let Some((row, col, side)) = self.cell_at(x, y) else { return false };
        let g = self.group;
        let Some(sh) = self.tabs.get_mut(self.current).filter(|t| t.owner == g) else { return false };
        let mode = sh.mode();
        if mode.intersects(TermMode::MOUSE_MODE) && !mods.shift {
            if let Some(b) = button_code(button) {
                let row = row.max(0) as usize;
                sh.send(mouse_report(b, col, row, true, mode.contains(TermMode::SGR_MOUSE)));
                self.held = Some(b);
                self.last_cell = Some((row, col));
            }
            return true;
        }
        if button != 1 {
            return true;
        }
        let mut t = sh.term.lock();
        let off = t.grid().display_offset() as i32;
        let p = Point::new(Line(row - off), Column(col));
        let ty = match clicks {
            2 => SelectionType::Semantic,
            n if n >= 3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        t.selection = Some(Selection::new(ty, p, side));
        self.selecting = true;
        true
    }

    /// The pointer moved (`held`: with the left button down).
    pub fn motion(&mut self, x: f32, y: f32, held: bool) {
        self.pointer = (x, y);
        let cell = self.cell_at(x, y);
        let (selecting, last, button) = (self.selecting, self.last_cell, self.held);
        let g = self.group;
        let Some(sh) = self.tabs.get_mut(self.current).filter(|t| t.owner == g) else { return };
        if selecting && held {
            let edge = self.edge_at(y);
            if edge != self.drag_edge.0 {
                self.drag_edge = (edge, Instant::now());
            }
            self.extend();
            return;
        }
        let mode = sh.mode();
        let Some((row, col)) = cell.map(|(row, col, _)| (row.max(0) as usize, col)) else { return };
        if last == Some((row, col)) {
            return;
        }
        let report = match button {
            Some(b) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => Some(b + 32),
            None if mode.contains(TermMode::MOUSE_MOTION) => Some(35),
            _ => None,
        };
        if let Some(b) = report {
            sh.send(mouse_report(b, col, row, true, mode.contains(TermMode::SGR_MOUSE)));
            self.last_cell = Some((row, col));
        }
    }

    /// Which edge of the screen `y` is past: its top (-1, the strip too), its bottom (1), or none.
    fn edge_at(&self, y: f32) -> i32 {
        if y < self.at.1 {
            -1
        } else if y >= self.at.1 + self.size.1 as f32 * self.cell.1 {
            1
        } else {
            0
        }
    }

    /// The selection being dragged, to the cell under the pointer (past the screen's edges: its
    /// first or last row), wherever its scrollback is now.
    fn extend(&mut self) {
        if !self.selecting {
            return;
        }
        let (x, y) = self.pointer;
        let (row, col, side) = self.cell_at(x, y).unwrap_or_else(|| {
            let below = y >= self.at.1;
            (if below { self.size.1 as i32 - 1 } else { 0 }, if below { self.size.0 - 1 } else { 0 }, if below { Side::Right } else { Side::Left })
        });
        let g = self.group;
        let Some(sh) = self.tabs.get_mut(self.current).filter(|t| t.owner == g) else { return };
        let mut t = sh.term.lock();
        let off = t.grid().display_offset() as i32;
        if let Some(s) = t.selection.as_mut() {
            s.update(Point::new(Line(row - off), Column(col)), side);
        }
    }

    /// Whether a selection is held past an edge (frames keep coming while it is).
    pub fn drag_scrolling(&self) -> bool {
        self.selecting && self.drag_edge.0 != 0
    }

    /// A frame of a selection held past an edge: its scrollback a row further that way (each
    /// [`EDGE_STEP`]), the selection with it. True if it moved.
    pub fn drag_on(&mut self, now: Instant) -> bool {
        let (edge, last) = self.drag_edge;
        if !self.selecting || edge == 0 || now.duration_since(last) < EDGE_STEP {
            return false;
        }
        self.drag_edge.1 = now;
        let g = self.group;
        let Some(sh) = self.tabs.get_mut(self.current).filter(|t| t.owner == g) else { return false };
        if sh.mode().intersects(TermMode::MOUSE_MODE) || sh.mode().contains(TermMode::ALT_SCREEN) {
            return false;
        }
        sh.frac = 0.0;
        {
            let mut t = sh.term.lock();
            let (off, most) = (t.grid().display_offset(), t.grid().history_size());
            if (edge < 0 && off >= most) || (edge > 0 && off == 0) {
                return false;
            }
            t.scroll_display(Scroll::Delta(-edge));
        }
        self.extend();
        true
    }

    /// A mouse button up: a report's release, or the end of a selection (its text, for the
    /// primary selection).
    pub fn release(&mut self, x: f32, y: f32) -> Option<String> {
        let cell = self.cell_at(x, y);
        let held = self.held.take();
        self.last_cell = None;
        let g = self.group;
        let sh = self.tabs.get_mut(self.current).filter(|t| t.owner == g)?;
        if let Some(b) = held {
            let mode = sh.mode();
            if let Some((row, col, _)) = cell {
                let sgr = mode.contains(TermMode::SGR_MOUSE);
                sh.send(mouse_report(if sgr { b } else { 3 }, col, row.max(0) as usize, false, sgr));
            }
            return None;
        }
        self.drag_edge.0 = 0;
        if !std::mem::take(&mut self.selecting) {
            return None;
        }
        let mut t = sh.term.lock();
        let text = t.selection_to_string().filter(|s| !s.is_empty());
        if text.is_none() {
            t.selection = None;
        }
        text
    }

    /// Whether the program in front takes the mouse (Shift held: it doesn't, for selecting).
    pub fn wants_mouse(&self, mods: Mods) -> bool {
        !mods.shift && self.shown().is_some_and(|sh| sh.mode().intersects(TermMode::MOUSE_MODE))
    }

    /// What's selected in the terminal in front.
    pub fn selected(&self) -> Option<String> {
        self.shown().and_then(|sh| sh.term.lock().selection_to_string()).filter(|s| !s.is_empty())
    }
}

/// A cell's colour as drawn, or None for the theme's own (the default text or background).
fn resolve(c: Color, colors: &Colors, pal: &[u32; 16]) -> Option<u32> {
    match c {
        Color::Spec(r) => Some(rgb(r)),
        Color::Indexed(i) => colour_at(i as usize, colors, pal),
        Color::Named(n) => colour_at(n as usize, colors, pal),
    }
}

/// Colour `i` of the emulator's table (0–255 the palette; then the default text, background,
/// cursor, the dim eight, and the bright and dim text), as a program set it or as ours.
fn colour_at(i: usize, colors: &Colors, pal: &[u32; 16]) -> Option<u32> {
    if let Some(r) = colors[i] {
        return Some(rgb(r));
    }
    const DIM0: usize = NamedColor::DimBlack as usize;
    Some(match i {
        0..=15 => pal[i],
        16..=231 => {
            let n = i - 16;
            let level = |v: usize| if v == 0 { 0 } else { 55 + 40 * v as u32 };
            level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)
        }
        232..=255 => {
            let v = 8 + 10 * (i - 232) as u32;
            v << 16 | v << 8 | v
        }
        _ if (DIM0..DIM0 + 8).contains(&i) => desk::mix(pal[i - DIM0], 0x101218, 0.35),
        _ if i == NamedColor::Cursor as usize => CURSOR,
        // The default text and background (and their bright and dim kinds): the theme's.
        _ => return None,
    })
}

fn rgb(r: Rgb) -> u32 {
    (r.r as u32) << 16 | (r.g as u32) << 8 | r.b as u32
}

/// A mouse button's number in the reports (left, middle, right).
fn button_code(button: u8) -> Option<u8> {
    match button {
        1 => Some(0),
        2 => Some(1),
        3 => Some(2),
        _ => None,
    }
}

/// A mouse report for button code `b` at screen cell (col, row): SGR's form where the program
/// asked for it (any size of screen), else the old one (up to column and row 223).
fn mouse_report(b: u8, col: usize, row: usize, press: bool, sgr: bool) -> Vec<u8> {
    if sgr {
        return format!("\x1b[<{b};{};{}{}", col + 1, row + 1, if press { 'M' } else { 'm' }).into_bytes();
    }
    if col >= 223 || row >= 223 {
        return Vec::new();
    }
    vec![0x1b, b'[', b'M', 32 + b, 33 + col as u8, 33 + row as u8]
}

/// What a key sends to the shell, as xterm does: `app_cursor` when the program switched the
/// arrows to their application form (vim, less). None for a key it doesn't take.
/// `s` as one word to a POSIX shell: as it is if nothing in it is special, else in single quotes.
pub fn shell_word(s: &str) -> String {
    let plain = !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "/._-+,:@%=".contains(c));
    if plain { s.to_string() } else { crate::platform::sh_quote(s) }
}

pub fn key_bytes(k: Key, m: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    // xterm's modifier number: 1 plus Shift 1, Alt 2, Ctrl 4.
    let n = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let arrow = |f: char| {
        if n > 1 {
            format!("\x1b[1;{n}{f}")
        } else if app_cursor {
            format!("\x1bO{f}")
        } else {
            format!("\x1b[{f}")
        }
        .into_bytes()
    };
    let tilde = |code: u8| if n > 1 { format!("\x1b[{code};{n}~") } else { format!("\x1b[{code}~") }.into_bytes();
    let alt = |b: &[u8]| if m.alt { [&[0x1b], b].concat() } else { b.to_vec() };
    Some(match k {
        Key::Enter => alt(b"\r"),
        Key::Esc => alt(b"\x1b"),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => alt(b"\t"),
        Key::Backspace => alt(if m.ctrl { b"\x08" } else { b"\x7f" }),
        Key::Up => arrow('A'),
        Key::Down => arrow('B'),
        Key::Right => arrow('C'),
        Key::Left => arrow('D'),
        Key::Home => arrow('H'),
        Key::End => arrow('F'),
        Key::Insert => tilde(2),
        Key::Del => tilde(3),
        Key::PgUp => tilde(5),
        Key::PgDown => tilde(6),
        Key::F(f @ 1..=4) => {
            let c = b"PQRS"[f as usize - 1] as char;
            if n > 1 { format!("\x1b[1;{n}{c}") } else { format!("\x1bO{c}") }.into_bytes()
        }
        Key::F(f) => tilde(match f {
            5 => 15,
            6 => 17,
            7 => 18,
            8 => 19,
            9 => 20,
            10 => 21,
            11 => 23,
            12 => 24,
            _ => return None,
        }),
        Key::Char(c) if m.ctrl => {
            let code = match c {
                'a'..='z' => c as u8 - b'a' + 1,
                '@' | ' ' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '/' | '7' => 0x1f,
                '8' | '?' => 0x7f,
                _ => return None,
            };
            alt(&[code])
        }
        Key::Char(c) => {
            let c = if m.shift { c.to_ascii_uppercase() } else { c };
            alt(c.to_string().as_bytes())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_commands_output_is_what_it_printed() {
        let screen = "$ sudo pacman -S x\n[sudo] password for me:   \nSorry, try again.\n[sudo] password for me:\nresolving dependencies...\ninstalled x  \n\n\n";
        assert_eq!(out_of_sudo(screen), "resolving dependencies...\ninstalled x");
        assert_eq!(out_of_sudo("$ sudo true\n\n"), "");
    }

    #[test]
    fn a_dropped_path_is_one_word_to_the_shell() {
        assert_eq!(shell_word("/home/me/pkgbuild/Linux-NSPA-pkgbuild"), "/home/me/pkgbuild/Linux-NSPA-pkgbuild");
        assert_eq!(shell_word("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(shell_word("/tmp/it's $HOME"), "'/tmp/it'\\''s $HOME'");
        assert_eq!(shell_word("/tmp/café-1.2+x"), "/tmp/café-1.2+x");
    }
    use std::time::{Duration, Instant};

    fn ctrl() -> Mods {
        Mods { ctrl: true, ..Mods::default() }
    }

    #[test]
    fn keys_send_what_xterm_sends() {
        let none = Mods::default();
        let k = |k, m, app| key_bytes(k, m, app).map(|b| String::from_utf8_lossy(&b).into_owned());
        assert_eq!(k(Key::Enter, none, false).as_deref(), Some("\r"));
        assert_eq!(k(Key::Up, none, false).as_deref(), Some("\x1b[A"));
        assert_eq!(k(Key::Up, none, true).as_deref(), Some("\x1bOA"), "vim's arrows");
        assert_eq!(k(Key::Left, ctrl(), false).as_deref(), Some("\x1b[1;5D"), "a word left");
        assert_eq!(k(Key::Del, none, false).as_deref(), Some("\x1b[3~"));
        assert_eq!(k(Key::F(1), none, false).as_deref(), Some("\x1bOP"));
        assert_eq!(k(Key::F(5), Mods { shift: true, ..none }, false).as_deref(), Some("\x1b[15;2~"));
        assert_eq!(k(Key::Char('c'), ctrl(), false).as_deref(), Some("\x03"), "Ctrl+C");
        assert_eq!(k(Key::Char(' '), ctrl(), false).as_deref(), Some("\0"));
        assert_eq!(k(Key::Char('b'), Mods { alt: true, ..none }, false).as_deref(), Some("\x1bb"), "Alt+B: a word back");
        assert_eq!(k(Key::Tab, Mods { shift: true, ..none }, false).as_deref(), Some("\x1b[Z"));
        assert_eq!(k(Key::Backspace, none, false).as_deref(), Some("\x7f"));
        assert_eq!(k(Key::F(13), none, false), None);
    }

    #[test]
    fn colours_come_from_the_palette_the_cube_and_the_greys() {
        let c = Colors::default();
        assert_eq!(colour_at(1, &c, &ANSI), Some(ANSI[1]));
        assert_eq!(colour_at(1, &c, palette(true)), Some(0xc01c28), "the desktop terminal's red");
        assert_eq!(colour_at(9, &c, palette(true)), Some(0xed333b));
        assert_eq!(colour_at(16, &c, &ANSI), Some(0x000000));
        assert_eq!(colour_at(196, &c, &ANSI), Some(0xff0000));
        assert_eq!(colour_at(232, &c, &ANSI), Some(0x080808));
        assert_eq!(colour_at(255, &c, &ANSI), Some(0xeeeeee));
        assert_eq!(colour_at(NamedColor::Foreground as usize, &c, &ANSI), None, "the theme's own");
        assert_eq!(resolve(Color::Spec(Rgb { r: 1, g: 2, b: 3 }), &c, &ANSI), Some(0x010203));
    }

    #[test]
    fn mouse_reports_in_either_form() {
        assert_eq!(mouse_report(0, 4, 2, true, true), b"\x1b[<0;5;3M");
        assert_eq!(mouse_report(0, 4, 2, false, true), b"\x1b[<0;5;3m");
        assert_eq!(mouse_report(64, 0, 0, true, false), vec![0x1b, b'[', b'M', 96, 33, 33]);
        assert!(mouse_report(0, 300, 0, true, false).is_empty(), "too far for the old form");
    }

    fn accounts() -> (Account, Account) {
        (Account { name: "personal".into(), config_dir: None, work: false }, Account { name: "work".into(), config_dir: Some("/h/.claude-work".into()), work: true })
    }

    #[test]
    fn a_work_shell_starts_in_its_sandbox_with_its_own_account() {
        let (personal, work) = accounts();
        let mut cfg = Config::load_from(Path::new("/nonexistent/crud-code/config.json"));
        cfg.accounts = vec![personal.clone(), work.clone()];
        // Personal, unsandboxed: env without the API keys, with Claude Code's default directory.
        let l = launch(&cfg, &personal, Path::new("/p/site"), None, None, "/bin/bash");
        assert_eq!(l.program, "env");
        assert!(!l.sandboxed);
        assert!(l.args.windows(2).any(|w| w == ["-u", "ANTHROPIC_API_KEY"]));
        assert!(l.args.windows(2).any(|w| w == ["-u", "CLAUDE_CONFIG_DIR"]));
        assert_eq!(l.args.last().map(String::as_str), Some("/bin/bash"));
        // Work, sandboxed: bwrap with the engines' mounts, its own session kept (a shell needs its
        // terminal), its account's directory and GitHub login, started in the folder.
        let p = Policy { kind: sandbox::Kind::Allow, rw: vec![PathBuf::from("/h/job")], ro: Vec::new(), hide: Vec::new(), gpg: None, home: None, shared: Default::default() };
        let l = launch(&cfg, &work, Path::new("/h/job"), Some(&p), None, "/bin/bash");
        assert_eq!(l.program, "bwrap");
        assert!(l.sandboxed);
        assert!(!l.args.iter().any(|a| a == "--new-session"));
        assert!(l.args.iter().any(|a| a == "--die-with-parent"));
        assert!(l.args.windows(3).any(|w| w == ["--setenv", "CLAUDE_CONFIG_DIR", "/h/.claude-work"]));
        assert!(l.args.windows(3).any(|w| w == ["--setenv", "GH_CONFIG_DIR", "/h/.claude-work/home/.config/gh"]));
        assert!(l.args.windows(2).any(|w| w == ["--unsetenv", "ANTHROPIC_API_KEY"]));
        assert!(l.args.windows(2).any(|w| w == ["--chdir", "/h/job"]));
        assert_eq!(l.args.last().map(String::as_str), Some("/bin/bash"));
    }

    /// Pump `t` until `done` says so (or a few seconds pass).
    fn until(t: &mut Terminals, mut done: impl FnMut(&Terminals) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            t.pump();
            if done(t) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn screen(t: &Terminals) -> String {
        let sh = t.shown().unwrap();
        let term = sh.term.lock();
        let mut s = String::new();
        for line in 0..sh.size.1 as i32 {
            for col in 0..sh.size.0 {
                s.push(term.grid()[Point::new(Line(line), Column(col))].c);
            }
            s.push('\n');
        }
        s
    }

    /// A work tab's terminal, in a real sandbox: a folder the tab was given (/add-dir) is there
    /// with what's in it, and one opened before that isn't used for it any more.
    #[test]
    fn a_sandboxed_terminal_has_the_folders_its_tab_was_given() {
        if !sandbox::available() {
            return;
        }
        let name = format!("crud-dirs-{}", std::process::id());
        let root = std::env::temp_dir().join(&name);
        let (cwd, repo) = (root.join("project"), root.join("repo"));
        for d in [&cwd, &repo, &root.join("claude")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(repo.join("requirements.txt"), "x").unwrap();
        let work = Account { name: name.clone(), config_dir: Some(root.join("claude")), work: true };
        let mut cfg = Config::load_from(Path::new("/nonexistent/crud-code/config.json"));
        cfg.accounts = vec![work.clone()];
        let dirs = vec![repo.to_string_lossy().into_owned()];
        let mut t = Terminals::new(Arc::new(|| {}));
        (t.size, t.cell) = ((200, 12), (10.0, 20.0));
        let list = format!("ls {} && echo se''en || echo no''ne\r", repo.display());
        t.open(&cfg, &work, &cwd, &[], Some(1)).expect("a terminal");
        t.text(&list);
        assert!(until(&mut t, |t| screen(t).contains("none")), "not given it: {}", screen(&t));
        assert!(t.show(Some(1), &[]) && !t.show(Some(1), &dirs) && !t.put(Some(1), &dirs, "ls"), "the one from before lacks it");
        t.open(&cfg, &work, &cwd, &dirs, Some(1)).expect("a terminal");
        t.text(&list);
        assert!(until(&mut t, |t| screen(t).contains("requirements.txt") && screen(t).contains("seen")), "{}", screen(&t));
        assert!(t.show(Some(1), &dirs) && t.current == 1);
        drop(t);
        // (The shells are still ending: one may write there once more.)
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            if std::fs::remove_dir_all(&root).is_ok() && !root.exists() {
                std::thread::sleep(Duration::from_millis(100));
            }
            if !root.exists() {
                break;
            }
        }
        let _ = std::fs::remove_dir_all(format!("/tmp/crud-code-{}/{name}", sandbox::uid()));
        if let Some(r) = std::env::var_os("XDG_RUNTIME_DIR") {
            let _ = std::fs::remove_dir_all(Path::new(&r).join("crud-code/accounts").join(&name));
        }
    }

    /// A selection dragged past the screen's top keeps scrolling its scrollback up and takes the
    /// rows it passes; the wheel while selecting moves its end with it.
    #[test]
    fn a_selection_dragged_past_the_edge_or_wheeled_scrolls_with_it() {
        let (personal, _) = accounts();
        let mut t = Terminals::new(Arc::new(|| {}));
        let l = Launch { program: "/bin/sh".into(), args: vec![], sandboxed: false, dir: None, remote: false };
        t.tabs.push(Shell::start(Some(7), personal, std::env::temp_dir(), l, (60, 10), (10, 20), Arc::new(|| {})).expect("a shell"));
        assert!(t.show(Some(7), &[]));
        t.text("PS1='> '; i=0; while [ $i -lt 90 ]; do echo \"row $i\"; i=$((i+1)); done; echo done\r");
        let mut g = Grid::new(12, 60);
        t.draw(&mut g, (0.0, 0.0), (10.0, 20.0), (0xd0d0d0, 0x101218), true);
        // (Its prompt after the rows is printed too: output landing in a selection clears it.)
        assert!(until(&mut t, |t| screen(t).lines().any(|l| l.trim_end() == "done") && screen(t).lines().any(|l| l.trim_end() == ">")), "{}", screen(&t));
        std::thread::sleep(Duration::from_millis(100));
        t.pump();
        let top = t.at.1;
        let offset = |t: &Terminals| t.shown().unwrap().term.lock().grid().display_offset();
        // Held on the screen's last row, then dragged above its top: it scrolls a row a step.
        assert!(t.press(5.0, top + 9.5 * 20.0, 1, 1, Mods::default()));
        t.motion(5.0, top - 10.0, true);
        assert!(t.drag_scrolling());
        let start = Instant::now();
        for n in 1..=20 {
            assert!(t.drag_on(start + EDGE_STEP * n), "step {n}");
        }
        assert!(!t.drag_on(start + EDGE_STEP * 20), "not before the next step");
        assert_eq!(offset(&t), 20);
        let text = t.release(5.0, top - 10.0).expect("selected");
        assert!(!t.drag_scrolling());
        let first = text.lines().next().unwrap_or("");
        assert!(text.lines().count() >= 25 && first.starts_with("row "), "{text}");
        // Back on the screen, the wheel while selecting: the end follows the rows under it.
        assert!(t.press(5.0, top + 0.5 * 20.0, 1, 1, Mods::default()));
        t.motion(5.0, top + 5.5 * 20.0, true);
        assert!(!t.drag_scrolling(), "on the screen: no edge");
        let before = t.selected().unwrap_or_default().lines().count();
        assert!(t.scroll_by(-8.0, -8.0, 5.0, top + 5.5 * 20.0));
        let after = t.release(5.0, top + 5.5 * 20.0).unwrap_or_default().lines().count();
        assert_eq!(after, before + 8, "8 rows more");
    }

    #[test]
    fn a_root_command_asked_in_a_tab_says_how_it_ended_there() {
        let (personal, _) = accounts();
        let mut t = Terminals::new(Arc::new(|| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        let l = Launch { program: "/bin/sh".into(), args: vec!["-c".into(), "echo nope; exit 3".into()], sandboxed: false, dir: None, remote: false };
        let mut sh = Shell::start(Some(7), personal, std::env::temp_dir(), l, (60, 10), (10, 20), Arc::new(|| {})).expect("a shell");
        (sh.done, sh.held, sh.back, sh.cmd) = (Some(tx), true, true, "sudo false".into());
        t.tabs.push(sh);
        let mut roots = Vec::new();
        let end = Instant::now() + Duration::from_secs(10);
        while roots.is_empty() && Instant::now() < end {
            roots = t.pump().roots;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(roots, vec![(7, "sudo false".to_string(), 3)]);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).map(|(c, _)| c), Ok(3), "the sandbox hears it too");
        // Said once; failed, it stays open with what it said.
        assert!(t.pump().roots.is_empty() && t.tabs.len() == 1);
    }

    #[test]
    fn a_shell_runs_reads_keys_draws_colour_and_closes_when_it_ends() {
        let (personal, _) = accounts();
        let mut t = Terminals::new(Arc::new(|| {}));
        let dir = std::env::temp_dir();
        let l = Launch { program: "/bin/sh".into(), args: vec![], sandboxed: false, dir: None, remote: false };
        let sh = Shell::start(Some(7), personal.clone(), dir.clone(), l, (60, 10), (10, 20), Arc::new(|| {})).expect("a shell");
        t.tabs.push(sh);
        assert!(t.show(Some(7), &[]) && t.has(Some(7)) && !t.has(Some(8)) && !t.has(None));
        assert_eq!(t.shown().unwrap().running(), None, "at its prompt");
        t.text("printf '\\033[31mred\\033[0m %s\\n' \"$PWD\"\r");
        assert!(until(&mut t, |t| screen(t).contains(&format!("red {}", dir.display()))), "{}", screen(&t));
        // Drawn: the red word in the palette's red, below the strip.
        let mut g = Grid::new(12, 60);
        t.draw(&mut g, (0.0, 0.0), (10.0, 20.0), (0xd0d0d0, 0x101218), true);
        let y = (STRIP..12).find(|&y| (0..60).map(|x| g.cell(y, x).ch).collect::<String>().starts_with("red ")).expect("the line");
        assert_eq!(g.cell(y, 0).fg.get(), Some(ANSI[1]));
        // Selected by a drag: copied as text.
        assert!(t.press(0.5, (y as f32 + 0.5) * 20.0, 1, 1, Mods::default()));
        t.motion(29.0, (y as f32 + 0.5) * 20.0, true);
        assert_eq!(t.release(29.0, (y as f32 + 0.5) * 20.0).as_deref(), Some("red"));
        // Its tab in the strip: the × closes it, the rest selects it; the + makes another.
        let mut f = crate::desk::test_fonts();
        let look = crate::desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        t.draw_strip(&mut d, Rect::new(0.0, 0.0, 600.0, 40.0));
        let (tab, close) = (t.strip.iter().find(|h| h.1 == StripHit::Tab(0)).unwrap().0, t.strip.iter().find(|h| h.1 == StripHit::Close(0)).unwrap().0);
        // (Its dot, at the left, as the title bar's tabs have it.)
        assert!(close.x >= tab.x && close.r() < tab.x + tab.w / 2.0 && close.y >= tab.y && close.b() <= tab.b(), "{close:?} in {tab:?}");
        assert_eq!(t.strip_at(close.x + close.w / 2.0, close.cy()), Some(StripHit::Close(0)));
        assert_eq!(t.strip_at(tab.x + 4.0, tab.cy()), Some(StripHit::Tab(0)));
        assert!(t.strip.iter().any(|h| h.1 == StripHit::New));
        // Between two rows of its scrollback: on a sheet of its own, from the row above.
        t.text("i=0; while [ $i -lt 90 ]; do echo \"row $i\"; i=$((i+1)); done\r");
        let row = |g: &Grid, y: i32| (0..59).map(|x| g.cell(y, x).ch).collect::<String>().trim_end().to_string();
        assert!(until(&mut t, |t| screen(t).contains("row 89 ")), "{}", screen(&t));
        t.draw(&mut g, (0.0, 0.0), (10.0, 20.0), (0xd0d0d0, 0x101218), true);
        assert!(t.scroll_by(20.25, 0.0, 5.0, 60.0));
        g.erase();
        t.draw(&mut g, (0.0, 0.0), (10.0, 20.0), (0xd0d0d0, 0x101218), true);
        let (under, shift, rows) = t.sheet().expect("between two rows");
        assert_eq!((shift, rows), (0.75, (STRIP, 12)));
        let seen: Vec<String> = (STRIP..=12).map(|y| row(under, y)).collect();
        assert!((STRIP..12).all(|y| row(&g, y).is_empty()), "nothing of it on the window's own rows");
        assert!(seen.windows(2).all(|w| w[0].starts_with("row ") && w[0] != w[1]), "{seen:?}");
        let bar = t.bar.expect("its scrollbar");
        assert_eq!(bar.total - bar.view - bar.offset, 20.25);
        // What's pressed is what's seen there: the row above the screen, at its very top.
        assert_eq!(t.cell_at(5.0, 40.0 + 2.0).map(|c| c.0), Some(-1));
        assert_eq!(t.cell_at(5.0, 40.0 + 6.0).map(|c| c.0), Some(0));
        t.press(0.5, 42.0, 1, 1, Mods::default());
        t.motion(590.0, 42.0, true);
        assert_eq!(t.release(590.0, 42.0).as_deref().map(str::trim_end), Some(seen[0].as_str()));
        // Back on a whole row: the window's own, one on.
        let id = t.shown().unwrap().id;
        t.settle_on(id);
        g.erase();
        t.draw(&mut g, (0.0, 0.0), (10.0, 20.0), (0xd0d0d0, 0x101218), true);
        assert!(t.sheet().is_none() && (STRIP..12).all(|y| row(&g, y) == seen[(y - STRIP) as usize + 1]));
        // Its scrollbar dragged to the top, and it's no further up.
        t.scroll_to(0.0);
        assert!(!t.scroll_by(0.5, 0.0, 5.0, 60.0) && t.scroll_by(-0.5, 0.0, 5.0, 60.0));
        // Ctrl+D ends it: its tab closes.
        t.key(Key::Char('d'), ctrl());
        assert!(until(&mut t, |t| t.tabs.is_empty()), "the tab closes when its shell ends");
    }

    /// A shell of `sh` for tab `owner`, in Terminals `t`.
    fn shell(t: &mut Terminals, owner: Option<u64>) -> u64 {
        let (personal, _) = accounts();
        let l = Launch { program: "/bin/sh".into(), args: vec![], sandboxed: false, dir: None, remote: false };
        let sh = Shell::start(owner, personal, std::env::temp_dir(), l, (60, 10), (10, 20), Arc::new(|| {})).expect("a shell");
        let id = sh.id;
        t.tabs.push(sh);
        id
    }

    #[test]
    fn each_tab_shows_its_own_terminals_and_closing_it_closes_them() {
        let mut t = Terminals::new(Arc::new(|| {}));
        let (a1, a2, b, home) = (shell(&mut t, Some(1)), shell(&mut t, Some(1)), shell(&mut t, Some(2)), shell(&mut t, None));
        // Tab 1's: two, the last used in front; Ctrl+Tab goes round those two only.
        assert!(t.show(Some(1), &[]));
        let front = t.shown().unwrap().id;
        t.cycle(false);
        assert_ne!(t.shown().unwrap().id, front);
        t.cycle(false);
        assert_eq!(t.shown().unwrap().id, front);
        t.cycle(false);
        let used = t.shown().unwrap().id;
        assert!([a1, a2].contains(&used));
        // Tab 2's: its one; back on tab 1, the one used last there.
        assert!(t.show(Some(2), &[]));
        assert_eq!(t.shown().unwrap().id, b);
        assert!(t.show(Some(1), &[]));
        assert_eq!(t.shown().unwrap().id, used);
        // The strip shows tab 1's, not the others'.
        let mut f = crate::desk::test_fonts();
        let look = crate::desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let mut d = Desk::new(&mut f, look, 1.0);
        t.draw_strip(&mut d, Rect::new(0.0, 0.0, 600.0, 40.0));
        let shown: Vec<u64> = t.strip.iter().filter_map(|h| if let StripHit::Tab(i) = h.1 { Some(t.tabs[i].id) } else { None }).collect();
        assert_eq!(shown.len(), 2);
        assert!(shown.contains(&a1) && shown.contains(&a2));
        // Tab 1 closes: its two go; the page has nothing of tab 1's left.
        t.close_owned(Some(1));
        assert!(!t.has(Some(1)) && t.shown().is_none());
        assert_eq!(t.tabs.iter().map(|s| s.id).collect::<Vec<_>>(), vec![b, home]);
        // Yours in your home folder are their own.
        assert!(t.show(None, &[]));
        assert_eq!(t.shown().unwrap().id, home);
        assert!(!t.show(Some(9), &[]) && t.shown().is_none(), "a tab with none");
    }

    #[test]
    fn a_shell_blocks_command_is_its_commands_only() {
        assert_eq!(command_text("\n  sudo pacman -U /tmp/x.pkg.tar.zst  \n\n"), "  sudo pacman -U /tmp/x.pkg.tar.zst");
        assert_eq!(command_text("cd /srv\nmake -j8\n"), "cd /srv\nmake -j8");
        // A heredoc keeps its lines as they are.
        assert_eq!(command_text("cat > f <<'EOF'\n  a  \nEOF"), "cat > f <<'EOF'\n  a  \nEOF");
        // A console transcript: the commands, not what they printed; continued lines go along.
        assert_eq!(command_text("$ uname -r\n7.3.8-rt2\n$ perf record -g \\\n    ./bench\n[ perf record: Woken up 1 times ]"), "uname -r\nperf record -g \\\n    ./bench");
        assert_eq!(command_text("  \n "), "");
        // Claude Code's `!` lines.
        assert_eq!(command_text("! sudo journalctl --vacuum-time=2d"), "sudo journalctl --vacuum-time=2d");
    }

    #[test]
    fn commands_that_ask_for_a_password_or_take_the_screen_need_a_terminal() {
        for yes in ["sudo journalctl --vacuum-time=2d", "cd /srv && sudo make install", "FOO=1 sudo true", "/usr/bin/ssh host", "makepkg -si", "journalctl | less"] {
            assert!(needs_terminal(yes), "{yes}");
        }
        for no in ["ls -la", "git status", "cargo build --release", "echo sudo", "grep -r su ."] {
            assert!(!needs_terminal(no), "{no}");
        }
    }

    #[test]
    fn a_command_goes_to_the_prompt_and_is_never_run() {
        let mut t = Terminals::new(Arc::new(|| {}));
        let (personal, _) = accounts();
        let dir = std::env::temp_dir();
        let l = Launch { program: "/bin/bash".into(), args: vec!["--norc".into(), "--noprofile".into(), "-i".into()], sandboxed: false, dir: None, remote: false };
        let mut sh = Shell::start(Some(5), personal.clone(), dir.clone(), l, (60, 12), (10, 20), Arc::new(|| {})).expect("a shell");
        sh.idle = vec!["bash".into()];
        t.tabs.push(sh);
        // Put as soon as it's there: it waits for the prompt, then two lines go in whole.
        assert!(t.put(Some(5), &[], "echo o''ne\necho t''wo"));
        assert!(t.waiting() || screen(&t).contains("echo o''ne"));
        assert!(until(&mut t, |t| !t.waiting() && screen(t).contains("echo t''wo")), "{}", screen(&t));
        std::thread::sleep(Duration::from_millis(300));
        t.pump();
        let s = screen(&t);
        assert!(!s.lines().any(|l| l.trim_end() == "one" || l.trim_end() == "two"), "nothing ran:\n{s}");
        // Enter is yours: then both run.
        t.key(Key::Enter, Mods::default());
        assert!(
            until(&mut t, |t| {
                let s = screen(t);
                s.lines().any(|l| l.trim_end() == "one") && s.lines().any(|l| l.trim_end() == "two")
            }),
            "{}",
            screen(&t)
        );
        // Busy with a program: not that one (the window starts another).
        t.text("sleep 30\r");
        assert!(until(&mut t, |t| t.running_in(Some(5)).as_deref() == Some("sleep")));
        assert!(!t.put(Some(5), &[], "ls"), "no free terminal");
        assert!(!t.put(Some(6), &[], "ls"), "another tab's aren't used");
        t.key(Key::Char('c'), ctrl());
        // A program that doesn't take pastes whole: one line is typed in (no Enter); several
        // aren't, and the strip says why.
        let l = Launch { program: "/bin/cat".into(), args: vec![], sandboxed: false, dir: None, remote: false };
        let mut cat = Shell::start(Some(8), personal, dir, l, (60, 12), (10, 20), Arc::new(|| {})).expect("cat");
        cat.born -= READY;
        t.tabs.push(cat);
        assert!(t.put(Some(8), &[], "one line"));
        assert!(!t.waiting());
        assert!(until(&mut t, |t| screen(t).contains("one line")), "{}", screen(&t));
        assert!(t.put(Some(8), &[], "a\nb"));
        assert!(!t.waiting() && t.warning(), "refused, and said");
        assert!(!screen(&t).lines().any(|l| l.trim_end() == "a"));
    }

    #[test]
    fn a_program_in_front_is_what_a_shell_is_running() {
        let mut t = Terminals::new(Arc::new(|| {}));
        let (personal, _) = accounts();
        // An interactive shell (job control: the program it runs gets the terminal).
        let l = Launch { program: "/bin/bash".into(), args: vec!["--norc".into(), "--noprofile".into(), "-i".into()], sandboxed: false, dir: None, remote: false };
        let mut sh = Shell::start(Some(3), personal, std::env::temp_dir(), l, (60, 10), (10, 20), Arc::new(|| {})).expect("a shell");
        // Started as "bash … -i": the shell is named by its program.
        sh.idle = vec!["bash".into()];
        t.tabs.push(sh);
        t.show(Some(3), &[]);
        assert!(until(&mut t, |t| t.shown().unwrap().running().is_none()), "at its prompt");
        t.text("sleep 30\r");
        assert!(until(&mut t, |t| t.running_in(Some(3)).as_deref() == Some("sleep")), "sleep runs in front");
        assert_eq!(t.running_in(Some(4)), None);
        // Ctrl+C: back at the prompt.
        t.key(Key::Char('c'), ctrl());
        assert!(until(&mut t, |t| t.running_in(Some(3)).is_none()), "back at its prompt");
    }
}
