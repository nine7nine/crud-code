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

/// A notification: `key` groups them (one tab's newest replaces its previous one).
pub struct Note {
    pub key: u64,
    pub title: String,
    pub body: String,
}

/// Show `n`; `clicked` runs (on another thread) if the user clicks it, with an activation token
/// when the notification server gave one.
#[cfg(target_os = "linux")]
pub fn notify(n: Note, clicked: impl FnOnce(Option<String>) + Send + 'static) {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    /// The server's id for each key's newest notification, so the next one replaces it.
    static IDS: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

    std::thread::spawn(move || {
        let replace = IDS.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(&n.key).copied()));
        // The activation token arrives on its own pipe (fd 3 in notify-send).
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return;
        }
        let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let wr_raw = fds[1];
        let mut cmd = Command::new("notify-send");
        cmd.args(["--app-name=Crud-Code", "--icon=utilities-terminal", "--print-id", "--action=default=Open", "--activation-token-fd=3"]);
        if let Some(id) = replace {
            cmd.arg(format!("--replace-id={id}"));
        }
        cmd.arg("--").arg(&n.title).arg(&n.body);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                // dup2 onto itself keeps close-on-exec: clear it instead.
                let ok = if wr_raw == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(wr_raw, 3) };
                if ok < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
            });
        }
        let Ok(mut child) = cmd.spawn() else { return };
        drop(wr);
        let mut chosen = false;
        if let Some(out) = child.stdout.take() {
            for (i, line) in BufReader::new(out).lines().map_while(Result::ok).enumerate() {
                let line = line.trim().to_string();
                if i == 0 {
                    if let (Ok(id), Ok(mut m)) = (line.parse::<u32>(), IDS.lock()) {
                        m.get_or_insert_with(HashMap::new).insert(n.key, id);
                    }
                } else if line == "default" {
                    chosen = true;
                }
            }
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

/// Bring the window forward with an activation token from a notification click (Wayland). False
/// when it couldn't (not Wayland, no xdg_activation): raise it the ordinary way then.
#[cfg(target_os = "linux")]
pub fn activate(window: *mut sdl3::sys::video::SDL_Window, token: &str) -> bool {
    use sdl3::sys::{properties::SDL_GetPointerProperty, video::*};
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        backend::{Backend, ObjectId},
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

    let (display, surface) = unsafe {
        let props = SDL_GetWindowProperties(window);
        (SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER, std::ptr::null_mut()), SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, std::ptr::null_mut()))
    };
    if display.is_null() || surface.is_null() {
        return false;
    }
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
    let mut queue = conn.new_event_queue::<G>();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut g = G::default();
    if queue.roundtrip(&mut g).is_err() {
        return false;
    }
    let Some((name, _)) = g.activation else { return false };
    let act: xdg_activation_v1::XdgActivationV1 = registry.bind(name, 1, &qh, ());
    let Ok(sid) = (unsafe { ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface.cast()) }) else { return false };
    let Ok(surface) = wl_surface::WlSurface::from_id(&conn, sid) else { return false };
    act.activate(token.to_string(), &surface);
    act.destroy();
    conn.flush().is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn activate(_: *mut sdl3::sys::video::SDL_Window, _: &str) -> bool {
    false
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

const TERMINALS: &[&str] = &["konsole", "kitty", "alacritty", "foot", "gnome-terminal", "xterm"];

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

/// $TERMINAL (with any arguments it carries), else the first known terminal installed.
pub fn find_terminal() -> Option<Vec<String>> {
    if let Ok(t) = std::env::var("TERMINAL") {
        let parts: Vec<String> = t.split_whitespace().map(String::from).collect();
        if parts.first().is_some_and(|p| which(p).is_some()) {
            return Some(parts);
        }
    }
    TERMINALS.iter().find(|t| which(t).is_some()).map(|t| vec![t.to_string()])
}

/// The command line that runs `script` in terminal `term` and returns when its window closes.
pub fn terminal_argv(term: &[String], script: &str) -> Vec<String> {
    let prog = Path::new(&term[0]).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let mut v = term.to_vec();
    let tail: &[&str] = match prog.as_str() {
        "konsole" => &["--separate", "-e"],
        "gnome-terminal" => &["--wait", "--"],
        "kitty" | "foot" => &[],
        "wezterm" => &["start", "--always-new-process", "--"],
        _ => &["-e"],
    };
    v.extend(tail.iter().map(|s| s.to_string()));
    v.extend(["sh".to_string(), "-c".to_string(), script.to_string()]);
    v
}

fn sh_quote(s: &str) -> String {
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

/// The user's editor: $VISUAL, else $EDITOR, else nano or vi.
fn editor() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    var("VISUAL").or_else(|| var("EDITOR")).or_else(|| ["nano", "vim", "vi"].iter().find(|e| which(e).is_some()).map(|e| e.to_string()))
}

/// The command line that edits `path` with `ed` and returns once you're done: a window editor
/// as it is (told to wait), a terminal one in a terminal.
fn editor_argv(ed: &str, path: &Path, term: impl FnOnce() -> Option<Vec<String>>) -> Result<Vec<String>, String> {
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
        return Ok(parts);
    }
    let term = term().ok_or_else(|| format!("{prog} needs a terminal and none was found: set $TERMINAL (konsole, kitty, alacritty, foot, gnome-terminal and xterm were tried)"))?;
    let script = format!("exec {} {}", parts.iter().map(|p| sh_quote(p)).collect::<Vec<_>>().join(" "), sh_quote(&file));
    Ok(terminal_argv(&term, &script))
}

/// The editor's name, for "editing in …".
pub fn editor_name() -> String {
    editor().and_then(|e| e.split_whitespace().next().map(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string()))).unwrap_or_else(|| "your editor".into())
}

/// Edit `text` in the user's editor; blocks until it's closed, then returns what was saved.
pub fn edit_text(text: &str) -> Result<String, String> {
    use std::io::Write;
    let ed = editor().ok_or("no editor found: set $VISUAL or $EDITOR")?;
    let path = temp_path("prompt", "md");
    let mut f = new_private(&path).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    drop(f);
    let before = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let res = editor_argv(&ed, &path, find_terminal).and_then(|argv| {
        let t0 = Instant::now();
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("couldn't start {}: {e}", argv[0]))?;
        Ok(t0.elapsed())
    });
    let out = std::fs::read_to_string(&path);
    let after = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let _ = std::fs::remove_file(&path);
    let took = res?;
    // Back at once with nothing saved: the editor handed the file to a window that's still open.
    if took < Duration::from_secs(1) && before == after {
        return Err(format!("{ed} came back straight away, so its changes can't come back here. Set $VISUAL to an editor command that stays open until you close the file."));
    }
    out.map_err(|e| format!("couldn't read it back: {e}"))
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

    #[test]
    fn window_editors_wait_and_terminal_ones_get_a_terminal() {
        let p = Path::new("/tmp/x y.md");
        let term = || Some(vec!["konsole".to_string()]);
        assert_eq!(editor_argv("code", p, term).unwrap(), ["code", "--wait", "/tmp/x y.md"]);
        assert_eq!(editor_argv("code -w", p, term).unwrap(), ["code", "-w", "/tmp/x y.md"]);
        assert_eq!(editor_argv("/usr/bin/kate", p, term).unwrap(), ["/usr/bin/kate", "--block", "/tmp/x y.md"]);
        assert_eq!(editor_argv("emacs -nw", p, term).unwrap().join(" "), "konsole --separate -e sh -c exec 'emacs' '-nw' '/tmp/x y.md'");
        assert!(editor_argv("vim", p, || None).unwrap_err().contains("$TERMINAL"));
        assert!(editor_argv("  ", p, term).is_err());
    }
}
