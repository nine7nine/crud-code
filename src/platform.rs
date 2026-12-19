//! What differs between desktops, kept in one place for the Windows and macOS ports: desktop
//! notifications, bringing the window forward when one is clicked, and opening a terminal or the
//! user's editor.
//!
//! Linux: notifications go through `notify-send` (libnotify, any freedesktop notification
//! server). A click comes back with an XDG activation token, which `activate` hands to the
//! compositor on SDL's own wl_display, so Wayland lets the window come forward. Elsewhere both
//! are no-ops for now (the taskbar flash still says a tab wants you).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Holds off sleep while Claude works: a logind "sleep" lock (what `systemd-inhibit` takes; KDE
/// and GNOME list it as blocking sleep). The screen still locks and blanks as usual. The locked
/// command is `tail --pid=<this process>`, so a crash can't leave the lock behind.
#[derive(Default)]
pub struct Awake {
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
    /// `systemd-inhibit` couldn't start: don't try again every frame.
    #[cfg(target_os = "linux")]
    failed: bool,
}

impl Awake {
    /// Take the lock (`on`) or let it go; a no-op when it's already so.
    #[cfg(target_os = "linux")]
    pub fn set(&mut self, on: bool) {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        if on && self.child.is_none() && !self.failed {
            let pid = std::process::id().to_string();
            let spawned = Command::new("systemd-inhibit")
                .args(["--what=sleep", "--mode=block", "--who=Crud-Code", "--why=Claude is working", "tail", "--pid", &pid, "-f", "/dev/null"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
            match spawned {
                Ok(c) => self.child = Some(c),
                Err(_) => self.failed = true,
            }
        } else if !on && let Some(mut c) = self.child.take() {
            // systemd-inhibit and its tail are one process group.
            if let Some(p) = i32::try_from(c.id()).ok().and_then(rustix::process::Pid::from_raw) {
                let _ = rustix::process::kill_process_group(p, rustix::process::Signal::TERM);
            }
            let _ = c.wait();
        }
    }
    #[cfg(not(target_os = "linux"))]
    pub fn set(&mut self, _: bool) {}
    /// The lock is held.
    #[cfg(test)]
    pub fn held(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.child.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// A notification: `key` groups them (one tab's newest replaces its previous one).
pub struct Note {
    pub key: u64,
    pub title: String,
    pub body: String,
}

/// A key's newest notification: its id at the server (the next one replaces it), and its
/// `notify-send` while it waits for a click (until it's closed, replaced, or its tab is). Its
/// thread owns it: it takes its pid out of here before it reaps it, so a pid in here is never
/// another process's.
#[cfg(target_os = "linux")]
struct Shown {
    id: Option<u32>,
    pid: Option<u32>,
    /// Which `notify` it's from (a newer one for the key takes over).
    seq: u64,
}

#[cfg(target_os = "linux")]
type ShownMap = std::sync::Mutex<Option<(u64, std::collections::HashMap<u64, Shown>)>>;

#[cfg(target_os = "linux")]
static SHOWN: ShownMap = std::sync::Mutex::new(None);

/// Show `n`; `clicked` runs (on another thread) if the user clicks it, with an activation token
/// when the notification server gave one.
#[cfg(target_os = "linux")]
pub fn notify(n: Note, clicked: impl FnOnce(Option<String>) + Send + 'static) {
    notify_with("notify-send".into(), n, clicked);
}

/// Key `key`'s notification isn't wanted any more (its tab closed): its `notify-send` stops
/// waiting for a click.
#[cfg(target_os = "linux")]
pub fn notify_forget(key: u64) {
    if let Ok(mut g) = SHOWN.lock()
        && let Some(pid) = g.as_mut().and_then(|(_, m)| m.remove(&key)?.pid)
    {
        stop(pid);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn notify_forget(_: u64) {}

/// A waiting `notify-send` stopped (called with SHOWN held: its thread reaps it).
#[cfg(target_os = "linux")]
fn stop(pid: u32) {
    if let Some(p) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
    }
}

#[cfg(target_os = "linux")]
fn notify_with(program: std::ffi::OsString, n: Note, clicked: impl FnOnce(Option<String>) + Send + 'static) {
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    std::thread::spawn(move || {
        let Some((replace, seq)) = SHOWN.lock().ok().map(|mut g| {
            let (next, m) = g.get_or_insert_with(Default::default);
            *next += 1;
            let e = m.entry(n.key).or_insert(Shown { id: None, pid: None, seq: 0 });
            e.seq = *next;
            (e.id, *next)
        }) else {
            return;
        };
        // The activation token arrives on its own pipe (fd 3 in notify-send).
        let Ok((rd, wr)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC) else { return };
        let wr_raw = wr.as_raw_fd();
        let mut cmd = Command::new(&program);
        cmd.args(["--app-name=Crud-Code", "--print-id", "--action=default=Open", "--activation-token-fd=3", "--hint=string:desktop-entry:crud-code"]);
        cmd.arg(format!("--icon={}", notify_icon()));
        if let Some(id) = replace {
            cmd.arg(format!("--replace-id={id}"));
        }
        cmd.arg("--").arg(&n.title).arg(&n.body);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: the hook runs in the child between fork and exec and only calls fcntl or dup2 (async-signal-safe); wr_raw stays open in the parent until spawn returns.
        unsafe {
            cmd.pre_exec(move || {
                // dup2 onto itself keeps close-on-exec: clear it instead.
                let ok = if wr_raw == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(wr_raw, 3) };
                if ok < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        // (Not started: the one before, if any, stays as it was.)
        let Ok(mut child) = cmd.spawn() else { return };
        drop(wr);
        let me = child.id();
        // Ours now. The one it replaces stops waiting: it's this one now. One it doesn't (its id
        // wasn't known yet: two at once) stays, a notification of its own. One newer than this
        // already: this one's stopped.
        let mine = SHOWN.lock().ok().and_then(|mut g| {
            let e = g.as_mut()?.1.get_mut(&n.key).filter(|e| e.seq == seq)?;
            if let Some(old) = e.pid.filter(|_| replace.is_some()) {
                stop(old);
            }
            e.pid = Some(me);
            Some(())
        });
        if mine.is_none() {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        let mut chosen = false;
        if let Some(out) = child.stdout.take() {
            for (i, line) in BufReader::new(out).lines().map_while(Result::ok).enumerate() {
                let line = line.trim().to_string();
                if i == 0 {
                    if let (Ok(id), Ok(mut g)) = (line.parse::<u32>(), SHOWN.lock())
                        && let Some(e) = g.as_mut().and_then(|(_, m)| m.get_mut(&n.key)).filter(|e| e.seq == seq)
                    {
                        e.id = Some(id);
                    }
                } else if line == "default" {
                    chosen = true;
                }
            }
        }
        // Done (closed, clicked or stopped): out of the map, then reaped.
        if let Ok(mut g) = SHOWN.lock()
            && let Some(e) = g.as_mut().and_then(|(_, m)| m.get_mut(&n.key)).filter(|e| e.pid == Some(me))
        {
            e.pid = None;
        }
        let _ = child.wait();
        if chosen {
            let mut token = String::new();
            let _ = std::fs::File::from(rd).read_to_string(&mut token);
            let token = token.trim().to_string();
            clicked((!token.is_empty()).then_some(token));
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn notify(_: Note, _: impl FnOnce(Option<String>) + Send + 'static) {}

/// Crud-Code's own icon once it's installed (the package puts it in hicolor); a terminal's before.
#[cfg(target_os = "linux")]
fn notify_icon() -> &'static str {
    let home = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let dirs = std::env::var_os("XDG_DATA_DIRS").filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let installed = home.into_iter().chain(std::env::split_paths(&dirs)).any(|d| d.join("icons/hicolor/scalable/apps/crud-code.svg").is_file());
    if installed { "crud-code" } else { "utilities-terminal" }
}

/// The process `cmd` starts is killed the moment Crud-Code exits, however it goes (an engine, a
/// login check).
pub fn die_with_parent(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: pre_exec is unsafe because the hook runs in the child between fork and exec; this
    // one makes a single system call (prctl) and touches no memory or locks.
    unsafe {
        cmd.pre_exec(|| {
            let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
            Ok(())
        });
    }
}

/// A connection on SDL's own Wayland display, and the id of the window's surface on it; None when
/// SDL isn't on Wayland. The connection mustn't outlive the window (SDL owns the display).
#[cfg(target_os = "linux")]
pub fn wayland(window: &sdl3::video::Window) -> Option<(wayland_client::Connection, wayland_client::backend::ObjectId)> {
    use sdl3::sys::{properties::SDL_GetPointerProperty, video::*};
    use wayland_client::{
        Connection, Proxy,
        backend::{Backend, ObjectId},
        protocol::wl_surface::WlSurface,
    };
    // SAFETY: the window is alive (borrowed); these read pointer properties it owns, null when
    // missing (checked below).
    let (display, surface) = unsafe {
        let props = SDL_GetWindowProperties(window.raw());
        (SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER, std::ptr::null_mut()), SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, std::ptr::null_mut()))
    };
    if display.is_null() || surface.is_null() {
        return None;
    }
    // SAFETY: `display` is SDL's live wl_display; callers keep the connection no longer than the
    // window (see above).
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
    // SAFETY: `surface` is the window's live wl_surface, and the interface given is wl_surface's.
    let sid = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
    Some((conn, sid))
}

/// Bring the window forward with an activation token from a notification click (Wayland). False
/// when it couldn't (not Wayland, no xdg_activation): raise it the ordinary way then.
#[cfg(target_os = "linux")]
pub fn activate(window: &sdl3::video::Window, token: &str) -> bool {
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        protocol::{wl_registry, wl_surface},
    };
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1;

    #[derive(Default)]
    struct G {
        activation: Option<(u32, u32)>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for G {
        fn event(s: &mut Self, _: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = e
                && interface == "xdg_activation_v1"
            {
                s.activation = Some((name, version));
            }
        }
    }
    impl Dispatch<xdg_activation_v1::XdgActivationV1, ()> for G {
        fn event(_: &mut Self, _: &xdg_activation_v1::XdgActivationV1, _: xdg_activation_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    let Some((conn, sid)) = wayland(window) else { return false };
    let mut queue = conn.new_event_queue::<G>();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut g = G::default();
    if queue.roundtrip(&mut g).is_err() {
        return false;
    }
    let Some((name, _)) = g.activation else { return false };
    let act: xdg_activation_v1::XdgActivationV1 = registry.bind(name, 1, &qh, ());
    let Ok(surface) = wl_surface::WlSurface::from_id(&conn, sid) else { return false };
    act.activate(token.to_string(), &surface);
    act.destroy();
    conn.flush().is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn activate(_: &sdl3::video::Window, _: &str) -> bool {
    false
}

// ------------------------------------------------------------------------------ memory ---

/// Hand the memory the C allocator holds free back to the system. glibc keeps what a big piece of
/// work freed (reading a long transcript, a tab closing) for the process to reuse, and a long
/// transcript's reading frees hundreds of megabytes. On a thread of its own: it can take a moment.
pub fn give_back_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    std::thread::spawn(|| {
        // SAFETY: malloc_trim takes no pointers; it only walks glibc's own heaps, under their locks.
        unsafe { libc::malloc_trim(0) };
    });
}

// ------------------------------------------------------------- terminals and editors ---

/// Open a file, folder or web address with the desktop's handler.
pub fn open(target: &std::ffi::OsStr) {
    #[cfg(target_os = "linux")]
    let prog = "xdg-open";
    #[cfg(target_os = "macos")]
    let prog = "open";
    #[cfg(windows)]
    let prog = "explorer";
    let _ = std::process::Command::new(prog).arg(target).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

/// Terminals to try, after $TERMINAL and the desktop's own choice.
const TERMINALS: &[&str] = &["kgx", "chiguiro", "ptyxis", "konsole", "kitty", "alacritty", "foot", "wezterm", "ghostty", "gnome-terminal", "xterm"];

/// Terminals that are forks of one another (the same command line): if the desktop names one
/// that isn't installed, another that is will do.
const FAMILIES: &[&[&str]] = &[&["kgx", "chiguiro", "gnome-console"]];

/// This computer's name, as the system knows it.
#[cfg(unix)]
pub fn hostname() -> Option<String> {
    let name = rustix::system::uname().nodename().to_string_lossy().trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(not(unix))]
pub fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty())
}

pub fn which(prog: &str) -> Option<PathBuf> {
    #[cfg(unix)]
    let exe = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    #[cfg(not(unix))]
    let exe = |p: &Path| p.is_file();
    if prog.contains('/') {
        let p = PathBuf::from(prog);
        return exe(&p).then_some(p);
    }
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(prog)).find(|p| exe(p)))
}

/// A variable from the environment: Crud-Code's own, else the one your login shell sets up
/// (an app started from the desktop doesn't get what ~/.bashrc exports).
pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).or_else(|| shell_env().get(name).cloned().filter(|v| !v.trim().is_empty()))
}

/// What your login shell sets for the variables Crud-Code looks at: read once, on first use.
fn shell_env() -> &'static std::collections::HashMap<String, String> {
    static ENV: std::sync::OnceLock<std::collections::HashMap<String, String>> = std::sync::OnceLock::new();
    ENV.get_or_init(read_shell_env)
}

const SHELL_VARS: [&str; 3] = ["VISUAL", "EDITOR", "TERMINAL"];

fn read_shell_env() -> std::collections::HashMap<String, String> {
    use std::io::Read;
    let mut out = std::collections::HashMap::new();
    #[cfg(unix)]
    {
        const MARK: &str = "__crud_code_env__";
        let shell = std::env::var("SHELL").ok().filter(|s| Path::new(s).is_absolute()).unwrap_or_else(|| "/bin/sh".into());
        // printf and "$VAR" read the same in sh, bash, zsh and fish.
        let mut script = format!("printf '\\n%s\\n' {MARK};");
        for v in SHELL_VARS {
            script.push_str(&format!(" printf '{v}=%s\\n' \"${v}\";"));
        }
        let Ok(mut child) =
            std::process::Command::new(&shell).args(["-i", "-l", "-c", &script]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn()
        else {
            return out;
        };
        // A shell that never finishes starting (it waits on something) isn't waited on long.
        let t0 = Instant::now();
        while child.try_wait().ok().flatten().is_none() {
            if t0.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                return out;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut text = String::new();
        if let Some(mut so) = child.stdout.take() {
            let _ = so.read_to_string(&mut text);
        }
        if let Some((_, after)) = text.rsplit_once(MARK) {
            for line in after.lines() {
                if let Some((k, v)) = line.split_once('=')
                    && SHELL_VARS.contains(&k)
                {
                    out.insert(k.to_string(), v.to_string());
                }
            }
        }
    }
    out
}

/// The desktop's chosen terminal: KDE's (kdeglobals, [General] TerminalApplication).
fn desktop_terminal() -> Option<String> {
    let cfg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| crate::config::home().join(".config"));
    let text = std::fs::read_to_string(cfg.join("kdeglobals")).ok()?;
    let mut general = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            general = line == "[General]";
        } else if general && let Some(v) = line.strip_prefix("TerminalApplication=") {
            return Some(v.trim().to_string()).filter(|v| !v.is_empty());
        }
    }
    None
}

/// Your terminal: $TERMINAL, else the desktop's choice (or an installed fork of it), else the
/// first known one installed.
pub fn find_terminal() -> Option<Vec<String>> {
    find_terminal_with(env_var("TERMINAL"), desktop_terminal(), |p| which(p).is_some())
}

fn find_terminal_with(env: Option<String>, desktop: Option<String>, installed: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let words = |t: &str| -> Option<Vec<String>> {
        let parts: Vec<String> = t.split_whitespace().map(String::from).collect();
        parts.first().is_some_and(|p| installed(p)).then_some(parts)
    };
    if let Some(v) = env.as_deref().and_then(words) {
        return Some(v);
    }
    if let Some(d) = desktop {
        if let Some(v) = words(&d) {
            return Some(v);
        }
        let prog = d.split_whitespace().next().map(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_default();
        if let Some(alt) = FAMILIES.iter().find(|f| f.contains(&prog.as_str())).and_then(|f| f.iter().find(|p| installed(p))) {
            return Some(vec![alt.to_string()]);
        }
    }
    TERMINALS.iter().find(|t| installed(t)).map(|t| vec![t.to_string()])
}

/// The command line that runs `script` (sh) in terminal `term`.
pub fn terminal_argv(term: &[String], script: &str) -> Vec<String> {
    let prog = Path::new(&term[0]).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let mut v = term.to_vec();
    let tail: &[&str] = match prog.as_str() {
        "konsole" => &["--separate", "-e"],
        "gnome-terminal" => &["--wait", "--"],
        "kgx" | "chiguiro" | "gnome-console" | "ptyxis" => &["--"],
        "kitty" | "foot" => &[],
        "wezterm" => &["start", "--always-new-process", "--"],
        _ => &["-e"],
    };
    v.extend(tail.iter().map(|s| s.to_string()));
    v.extend(["sh".to_string(), "-c".to_string(), script.to_string()]);
    v
}

/// Run `script` (sh) in a terminal and wait until it has finished, whether or not the terminal
/// waits for it (some hand a new window to one already running and return at once): the script
/// leaves a mark when it ends, however it ends. `stop`: give up waiting (Ok(false)).
pub fn run_in_terminal(term: &[String], script: &str, scrub: &[&str], stop: &std::sync::atomic::AtomicBool) -> Result<bool, String> {
    let done = temp_path("done", "mark");
    let d = sh_quote(&done.to_string_lossy());
    let wrapped = format!("trap 'touch {d}' EXIT; trap 'exit 1' HUP INT TERM; {script}");
    let argv = terminal_argv(term, &wrapped);
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    for k in scrub {
        cmd.env_remove(k);
    }
    let mut child = cmd.spawn().map_err(|e| format!("couldn't open {}: {e}", argv[0]))?;
    let mut failed_at: Option<Instant> = None;
    let res = loop {
        if done.exists() {
            break Ok(true);
        }
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break Ok(false);
        }
        // The terminal failed (it couldn't run the command): give the mark a moment, in case it
        // only failed on its way out, then say so.
        if failed_at.is_none()
            && let Ok(Some(st)) = child.try_wait()
            && !st.success()
        {
            failed_at = Some(Instant::now());
        }
        if failed_at.is_some_and(|t| t.elapsed() > Duration::from_millis(800)) {
            break Err(format!("{} couldn't run it", argv[0]));
        }
        std::thread::sleep(Duration::from_millis(120));
    };
    let _ = std::fs::remove_file(&done);
    // Reap the terminal whenever it goes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    res
}

/// `s` in single quotes, for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Editors with their own window, and the flag that makes each wait until you're done with the
/// file ("" when it always does). Anything else is taken to be a terminal editor.
const GUI_EDITORS: &[(&str, &str)] = &[
    ("code", "--wait"),
    ("code-oss", "--wait"),
    ("codium", "--wait"),
    ("cursor", "--wait"),
    ("subl", "--wait"),
    ("zed", "--wait"),
    ("zeditor", "--wait"),
    ("gedit", "--wait"),
    ("gnome-text-editor", "--standalone"),
    ("kate", "--block"),
    ("kwrite", ""),
    ("mousepad", "--disable-server"),
    ("gvim", "--nofork"),
];

/// Your editor: $VISUAL, else $EDITOR (Crud-Code's, else your shell's), else nano or vi.
fn editor() -> Option<String> {
    env_var("VISUAL").or_else(|| env_var("EDITOR")).or_else(|| ["nano", "vim", "vi"].iter().find(|e| which(e).is_some()).map(|e| e.to_string()))
}

/// How `ed` edits a file: as it is with its own window (told to wait), else in a terminal.
#[derive(Debug, PartialEq)]
enum EditWith {
    Window(Vec<String>),
    /// The terminal, and the shell line to run in it.
    Terminal(Vec<String>, String),
}

fn edit_with(ed: &str, path: &Path, term: impl FnOnce() -> Option<Vec<String>>) -> Result<EditWith, String> {
    let mut parts: Vec<String> = ed.split_whitespace().map(String::from).collect();
    let Some(first) = parts.first() else { return Err("no editor set: set $VISUAL or $EDITOR".into()) };
    let prog = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let file = path.to_string_lossy().into_owned();
    if let Some((_, flag)) = GUI_EDITORS.iter().find(|(n, _)| *n == prog) {
        let has = parts.iter().any(|p| p == flag || (*flag == "--wait" && p == "-w") || (*flag == "--nofork" && p == "-f"));
        if !flag.is_empty() && !has {
            parts.push(flag.to_string());
        }
        parts.push(file);
        return Ok(EditWith::Window(parts));
    }
    let term = term().ok_or_else(|| format!("{prog} needs a terminal and none was found: set $TERMINAL"))?;
    let line = format!("{} {}", parts.iter().map(|p| sh_quote(p)).collect::<Vec<_>>().join(" "), sh_quote(&file));
    Ok(EditWith::Terminal(term, line))
}

/// Edit `text` in your editor; blocks until you're done with it, then returns what was saved
/// (None: `stop` was set, so it stopped waiting).
pub fn edit_text(text: &str, stop: &std::sync::atomic::AtomicBool) -> Result<Option<String>, String> {
    use std::io::Write;
    let ed = editor().ok_or("no editor found: set $VISUAL or $EDITOR")?;
    let path = temp_path("prompt", "md");
    let mut f = new_private(&path).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    drop(f);
    let before = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let res = edit_with(&ed, &path, find_terminal).and_then(|how| match how {
        EditWith::Terminal(term, line) => run_in_terminal(&term, &line, &[], stop).map(|finished| (finished, None)),
        EditWith::Window(argv) => {
            let t0 = Instant::now();
            let mut child = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("couldn't start {}: {e}", argv[0]))?;
            loop {
                if child.try_wait().ok().flatten().is_some() {
                    break Ok((true, Some(t0.elapsed())));
                }
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    break Ok((false, None));
                }
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    });
    let out = std::fs::read_to_string(&path);
    let after = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let _ = std::fs::remove_file(&path);
    let (finished, took) = res?;
    if !finished {
        return Ok(None);
    }
    // A window editor back at once with nothing saved: it handed the file to a window that's
    // still open.
    if took.is_some_and(|t| t < Duration::from_secs(1)) && before == after {
        return Err(format!("{ed} came back straight away, so its changes can't come back here. Set $VISUAL to an editor command that stays open until you close the file."));
    }
    out.map(Some).map_err(|e| format!("couldn't read it back: {e}"))
}

/// A fresh file path in the temp folder, with a random part.
fn temp_path(what: &str, ext: &str) -> PathBuf {
    let r: String = crate::protocol::new_uuid().chars().filter(|c| *c != '-').take(12).collect();
    std::env::temp_dir().join(format!("crud-code-{what}-{r}.{ext}"))
}

/// Create `path` new, readable only by you.
fn new_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pid of key `key`'s notify-send, once it's running (not `not`).
    #[cfg(target_os = "linux")]
    fn shown_pid(key: u64, not: Option<u32>) -> Option<u32> {
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            let pid = SHOWN.lock().unwrap().as_ref().and_then(|(_, m)| m.get(&key)?.pid);
            if pid.is_some() && pid != not {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[cfg(target_os = "linux")]
    fn gone(pid: u32) -> bool {
        gone_within(pid, Duration::from_secs(5))
    }

    #[cfg(target_os = "linux")]
    fn gone_within(pid: u32, wait: Duration) -> bool {
        let end = Instant::now() + wait;
        while Instant::now() < end {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_notification_replaced_or_whose_tab_closed_stops_waiting_for_a_click() {
        // notify-send as a server keeping notifications: says its id, then waits.
        let dir = std::env::temp_dir().join(format!("crud-code-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("notify-send");
        std::fs::write(&fake, "#!/bin/sh\necho 42\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let key = 9_000_000 + u64::from(std::process::id());
        let note = |t: &str| Note { key, title: t.into(), body: String::new() };
        // (A script just written can be busy a moment, held by a test forking alongside: tried again.)
        let show = |t: &str, not: Option<u32>| {
            (0..5).find_map(|_| {
                notify_with(fake.clone().into(), note(t), |_| {});
                shown_pid(key, not)
            })
        };
        let first = show("first", None).expect("the first one waiting");
        // (Its id said, as a server says it at once: the next one replaces it, not one beside it.)
        let end = Instant::now() + Duration::from_secs(5);
        while SHOWN.lock().unwrap().as_ref().and_then(|(_, m)| m.get(&key)?.id).is_none() {
            assert!(Instant::now() < end, "the first one's id never came");
            std::thread::sleep(Duration::from_millis(10));
        }
        let second = show("second", Some(first)).expect("the second one waiting");
        assert!(gone(first), "the one it replaced stopped");
        assert!(Path::new(&format!("/proc/{second}")).exists());
        notify_forget(key);
        assert!(gone(second), "its tab closed: stopped");
        assert!(SHOWN.lock().unwrap().as_ref().is_some_and(|(_, m)| !m.contains_key(&key)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_notification_shown_before_the_last_ones_id_came_is_left_to_the_user() {
        // A server that never says the id: the next one can't replace it, so it's a notification
        // of its own, left waiting (stopping it would take it off the screen unasked).
        let dir = std::env::temp_dir().join(format!("crud-code-notify-noid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("notify-send");
        std::fs::write(&fake, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let key = 9_100_000 + u64::from(std::process::id());
        let show = |t: &str, not: Option<u32>| {
            (0..5).find_map(|_| {
                notify_with(fake.clone().into(), Note { key, title: t.into(), body: String::new() }, |_| {});
                shown_pid(key, not)
            })
        };
        let first = show("first", None).expect("the first one waiting");
        let second = show("second", Some(first)).expect("the second one waiting");
        assert!(!gone_within(first, Duration::from_millis(300)), "the first one's left");
        notify_forget(key);
        assert!(gone(second), "its tab closed: the one it knows stopped");
        stop(first);
        assert!(gone(first));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_host_name_is_the_kernels() {
        let want = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        assert_eq!(hostname().as_deref(), Some(want.trim()));
    }

    #[test]
    fn window_editors_wait_and_terminal_ones_get_a_terminal() {
        let p = Path::new("/tmp/x y.md");
        let term = || Some(vec!["konsole".to_string()]);
        let win = |v: &[&str]| EditWith::Window(v.iter().map(|s| s.to_string()).collect());
        assert_eq!(edit_with("code", p, term).unwrap(), win(&["code", "--wait", "/tmp/x y.md"]));
        assert_eq!(edit_with("code -w", p, term).unwrap(), win(&["code", "-w", "/tmp/x y.md"]));
        assert_eq!(edit_with("/usr/bin/kate", p, term).unwrap(), win(&["/usr/bin/kate", "--block", "/tmp/x y.md"]));
        assert_eq!(edit_with("emacs -nw", p, term).unwrap(), EditWith::Terminal(vec!["konsole".into()], "'emacs' '-nw' '/tmp/x y.md'".into()));
        assert!(edit_with("vim", p, || None).unwrap_err().contains("$TERMINAL"));
        assert!(edit_with("  ", p, term).is_err());
    }

    #[test]
    fn the_terminal_is_yours_or_the_desktops_or_a_fork_of_it() {
        let have = |set: &'static [&'static str]| move |p: &str| set.contains(&p);
        let t = |v: Option<Vec<String>>| v.map(|v| v.join(" "));
        let s = |x: &str| Some(x.to_string());
        // $TERMINAL first, with its arguments; one that isn't installed doesn't count.
        assert_eq!(t(find_terminal_with(s("kitty -1"), s("konsole"), have(&["kitty", "konsole"]))), s("kitty -1"));
        assert_eq!(t(find_terminal_with(s("nope"), s("konsole"), have(&["konsole", "xterm"]))), s("konsole"));
        // The desktop names kgx, which isn't installed: its fork is.
        assert_eq!(t(find_terminal_with(None, s("kgx"), have(&["chiguiro", "konsole", "xterm"]))), s("chiguiro"));
        // Nothing named: the list.
        assert_eq!(t(find_terminal_with(None, None, have(&["xterm", "konsole"]))), s("konsole"));
        assert_eq!(find_terminal_with(None, None, have(&[])), None);
        // kgx and its forks take the command after --.
        assert_eq!(terminal_argv(&["chiguiro".into()], "S").join(" "), "chiguiro -- sh -c S");
    }

    #[test]
    fn a_terminal_that_returns_at_once_is_still_waited_for() {
        // A stand-in terminal that starts the command in the background and returns, as a
        // single-instance terminal does.
        let d = std::env::temp_dir().join(format!("crud-term-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let term = d.join("quickterm");
        std::fs::write(&term, "#!/bin/sh\nshift\n\"$@\" &\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&term, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = d.join("out");
        let stop = std::sync::atomic::AtomicBool::new(false);
        let t0 = Instant::now();
        let r = run_in_terminal(&[term.to_string_lossy().into_owned()], &format!("sleep 0.6; echo hi > {}", sh_quote(&out.to_string_lossy())), &[], &stop);
        assert_eq!(r, Ok(true));
        assert!(t0.elapsed() >= Duration::from_millis(550), "returned before the command finished");
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "hi\n");
        // Told to stop: it stops waiting.
        let stop = std::sync::atomic::AtomicBool::new(true);
        assert_eq!(run_in_terminal(&[term.to_string_lossy().into_owned()], "sleep 5", &[], &stop), Ok(false));
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod awake_tests {
    use super::Awake;

    fn listed() -> bool {
        let out = std::process::Command::new("systemd-inhibit").args(["--list", "--no-pager"]).output().expect("systemd-inhibit");
        String::from_utf8_lossy(&out.stdout).contains("Claude is working")
    }

    /// Takes a real logind sleep lock for a moment (run by hand: `cargo test -- --ignored awake`).
    #[test]
    #[ignore]
    fn awake_takes_the_sleep_lock_and_lets_it_go() {
        let mut a = Awake::default();
        a.set(true);
        assert!(a.held());
        let t = std::time::Instant::now();
        while !listed() && t.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(listed(), "logind doesn't list the lock");
        a.set(false);
        assert!(!a.held());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!listed(), "the lock outlived set(false)");
    }
}
