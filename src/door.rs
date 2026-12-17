//! A sandbox's way out. An engine or terminal sandboxed to its own folders can't reach the desktop:
//! no display, no session bus. What it needs from there goes through Crud-Code instead, by a door
//! of its own: a folder of sockets in Crud-Code's runtime folder, bound into the sandbox's empty
//! `/run/user/<uid>`. Each door is one tab's engine or one terminal, so an ask shows where it came
//! from; whatever it says, it can only ask for its own account.
//!
//! - Links: `xdg-open` and `$BROWSER` in there are Crud-Code itself ([`shim`]), which hands the
//!   link through the door. Only http(s) links; the window opens them in your browser, asking
//!   first unless the account's `links` says always (or never).
//! - Windows: with `windows` ask, the Wayland socket in there is the door's. The first program to
//!   connect asks; once allowed (for the door's life), each connection is relayed to the
//!   compositor, file descriptors and all. Always binds the compositor's own socket in; never,
//!   nothing.
//!
//! - Root: `sudo` in there is Crud-Code too. No sandbox can become root (the kernel won't let a
//!   process with no new privileges gain them), so it asks, always, showing the command; run, it
//!   runs outside, in a terminal of its own beside the asker's (sudo asks for your password
//!   there); what it printed and its exit status come back as the stand-in's.
//!
//! The desktop's own openers (kde-open, gio) would start a browser inside the sandbox, with an
//! empty profile, so the sandbox doesn't say which desktop it's on: xdg-open's script (npm's
//! `open` carries its own copy) falls back to `$BROWSER`.

use std::io::{BufRead, BufReader, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::config::Grant;
use crate::engine::Waker;

/// What a sandbox asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// A web page in the browser.
    Link(String),
    /// Its programs' windows on the desktop.
    Window,
    /// A command run as root (sudo's arguments), outside, from this folder.
    Root { argv: Vec<String>, cwd: PathBuf },
}

impl What {
    /// A root command as it would be typed.
    pub fn command(argv: &[String]) -> String {
        let quote = |a: &String| {
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) { a.clone() } else { format!("'{}'", a.replace('\'', "'\\''")) }
        };
        std::iter::once("sudo".to_string()).chain(argv.iter().map(quote)).collect::<Vec<_>>().join(" ")
    }
}

/// An ask, for the window to answer (`reply`: whether it's let through; for a link, the window
/// has opened it).
pub struct Asked {
    pub door: u64,
    pub account: String,
    pub what: What,
    pub reply: Sender<bool>,
    /// A root command's exit status and what it printed, once it's run (dropped unsent: it
    /// didn't finish).
    pub done: Option<Sender<(i32, String)>>,
}

/// Where asks go: set by the window (`serve`); a host has none, so its tabs get no door.
static PORTAL: OnceLock<(Mutex<Sender<Asked>>, Waker)> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

/// The longest link let through (sign-in links run to a few thousand characters).
const LINK_MAX: usize = 16 * 1024;
/// File descriptors one Wayland message batch may carry (the kernel's most per message).
const FDS_MAX: usize = 253;

/// Inside the sandbox: the door, and the stand-in for xdg-open.
fn inside(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/crud-code"))
}

/// The doors' folder outside (only yours).
fn doors_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(crate::config::state_dir);
    base.join("crud-code").join("doors")
}

/// The window answers doors from now on; doors left by a Crud-Code that's gone are cleared.
pub fn serve(wake: Waker) -> Receiver<Asked> {
    let (tx, rx) = channel();
    let _ = PORTAL.set((Mutex::new(tx), wake));
    let dir = doors_dir();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let pid = name.split('.').next().and_then(|p| p.parse::<u32>().ok());
            if pid.is_some_and(|p| !Path::new(&format!("/proc/{p}")).exists()) {
                let _ = std::fs::remove_dir_all(dir.join(&name));
            }
        }
    }
    rx
}

fn ask(door: u64, account: &str, what: What) -> bool {
    ask_with(door, account, what, None)
}

fn ask_with(door: u64, account: &str, what: What, done: Option<Sender<(i32, String)>>) -> bool {
    let Some((tx, wake)) = PORTAL.get() else { return false };
    let (reply, answer) = channel();
    let sent = tx.lock().map(|t| t.send(Asked { door, account: account.to_string(), what, reply, done }).is_ok()).unwrap_or(false);
    if !sent {
        return false;
    }
    wake();
    answer.recv().unwrap_or(false)
}

/// The compositor's socket, if Crud-Code has one.
fn wayland_socket() -> Option<PathBuf> {
    let name = std::env::var_os("WAYLAND_DISPLAY")?;
    let p = PathBuf::from(&name);
    let p = if p.is_absolute() { p } else { PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(p) };
    p.exists().then_some(p)
}

/// One sandbox's door: open while its tab's engine or its terminal is.
pub struct Door {
    pub id: u64,
    account: String,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    /// Whether its windows reach the desktop, as its sandbox starts.
    windows: Grant,
    /// The relay's socket (windows: ask), and the compositor's.
    relay: Option<PathBuf>,
    wayland: Option<PathBuf>,
}

impl Door {
    /// A door for a sandbox of `account`'s, if this is a window (a host's tabs have none).
    pub fn new(account: &str, windows: Grant) -> Option<Door> {
        PORTAL.get()?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = doors_dir().join(format!("{}.{id}", std::process::id()));
        if let Err(e) = make_private(&dir) {
            eprintln!("crud-code: no door for a {account} sandbox ({}: {e})", dir.display());
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let links = UnixListener::bind(dir.join("door")).ok()?;
        {
            let (stop, account) = (stop.clone(), account.to_string());
            std::thread::Builder::new().name(format!("door-{id}")).stack_size(128 * 1024).spawn(move || serve_links(links, id, &account, &stop)).ok()?;
        }
        let wayland = wayland_socket();
        let mut d = Door { id, account: account.to_string(), dir, stop, windows: Grant::Never, relay: None, wayland };
        d.set_windows(windows);
        Some(d)
    }

    /// The account's windows setting, for its sandbox's next start; with ask, the relay listens.
    pub fn set_windows(&mut self, g: Grant) {
        self.windows = g;
        if g != Grant::Ask || self.relay.is_some() || self.wayland.is_none() {
            return;
        }
        let at = self.dir.join("wayland");
        let Ok(l) = UnixListener::bind(&at) else { return };
        let (stop, account, id, real) = (self.stop.clone(), self.account.clone(), self.id, self.wayland.clone().unwrap_or_default());
        if std::thread::Builder::new().name(format!("door-{id}-wl")).stack_size(128 * 1024).spawn(move || serve_windows(l, id, &account, &real, &stop)).is_ok() {
            self.relay = Some(at);
        }
    }

    /// bwrap's arguments for the door (after the sandbox's own, which make `/run/user/<uid>`).
    pub fn args(&self, uid: u32) -> Vec<String> {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let at = inside(uid);
        let mut a: Vec<String> = vec!["--bind".into(), s(&self.dir.join("door")), s(&at.join("door"))];
        // Crud-Code itself, as xdg-open: in the door's folder (for $BROWSER) and over the system's.
        if let Some(exe) = exe() {
            let shim = at.join("xdg-open");
            a.extend(["--ro-bind".into(), s(&exe), s(&shim), "--setenv".into(), "BROWSER".into(), s(&shim)]);
            // And as sudo.
            for name in ["xdg-open", "sudo"] {
                if let Some(sys) = crate::sandbox::which(name).and_then(|p| std::fs::canonicalize(p).ok()) {
                    a.extend(["--ro-bind".into(), s(&exe), s(&sys)]);
                }
            }
        }
        for k in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION", "KDE_FULL_SESSION", "KDE_SESSION_VERSION", "GNOME_DESKTOP_SESSION_ID", "MATE_DESKTOP_SESSION_ID"] {
            a.extend(["--unsetenv".into(), k.into()]);
        }
        // Windows: the relay or the compositor's own socket where programs look, and the GPU.
        let socket = match self.windows {
            Grant::Ask => self.relay.as_ref(),
            Grant::Always => self.wayland.as_ref(),
            Grant::Never => None,
        };
        match (socket, &self.wayland) {
            (Some(from), Some(to)) => a.extend(["--bind".into(), s(from), s(to), "--dev-bind-try".into(), "/dev/dri".into(), "/dev/dri".into()]),
            _ => a.extend(["--unsetenv".into(), "WAYLAND_DISPLAY".into()]),
        }
        a
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the listeners so they see it.
        for f in ["door", "wayland"] {
            let _ = UnixStream::connect(self.dir.join(f));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `dir` made if it isn't there, only yours (0700), and its parents.
pub fn make_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// The running binary (the installed one if it's been replaced since it started).
fn exe() -> Option<PathBuf> {
    let e = std::env::current_exe().ok()?;
    if e.is_file() {
        return Some(e);
    }
    let s = e.to_string_lossy();
    let p = PathBuf::from(s.strip_suffix(" (deleted)")?);
    p.is_file().then_some(p)
}

/// A web link that may be opened: http(s), with a host, nothing that isn't printable.
pub fn web_link(s: &str) -> Option<&str> {
    let s = s.trim();
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"))?;
    let ok = !rest.is_empty() && !rest.starts_with('/') && s.len() <= LINK_MAX && s.chars().all(|c| c.is_ascii_graphic() || (!c.is_ascii() && !c.is_control()));
    ok.then_some(s)
}

/// The host part of a link, for asking about it.
pub fn link_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    host.rsplit_once('@').map_or(host, |x| x.1)
}

fn serve_links(l: UnixListener, id: u64, account: &str, stop: &AtomicBool) {
    for conn in l.incoming() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut c) = conn else { continue };
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        let read = BufReader::new(&c).take_line(&mut line);
        // A root command waits on you, then on itself: its own thread, so links still come through.
        if let Some((argv, cwd)) = line.strip_prefix("root ").filter(|_| read).and_then(root_request) {
            let account = account.to_string();
            let _ = std::thread::Builder::new().name(format!("door-{id}-root")).stack_size(128 * 1024).spawn(move || {
                let _ = c.set_read_timeout(None);
                let (tx, rx) = channel();
                // Its status, then what it printed.
                let answer = if ask_with(id, &account, What::Root { argv, cwd }, Some(tx)) {
                    let (code, out) = rx.recv().unwrap_or((1, String::new()));
                    format!("exit {code}\n{out}")
                } else {
                    "no\n".into()
                };
                let _ = c.write_all(answer.as_bytes());
            });
            continue;
        }
        let yes = match (read, line.strip_prefix("open ").and_then(web_link)) {
            (true, Some(url)) => ask(id, account, What::Link(url.to_string())),
            _ => false,
        };
        let _ = c.write_all(if yes { b"yes\n" } else { b"no\n" });
    }
}

/// A root request's command and folder: `{"args": [...], "cwd": "..."}`.
fn root_request(json: &str) -> Option<(Vec<String>, PathBuf)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let argv: Vec<String> = v.get("args")?.as_array()?.iter().map(|a| a.as_str().map(String::from)).collect::<Option<_>>()?;
    let cwd = PathBuf::from(v.get("cwd")?.as_str()?);
    (!argv.is_empty() && cwd.is_absolute()).then_some((argv, cwd))
}

trait TakeLine {
    fn take_line(self, line: &mut String) -> bool;
}

impl<R: std::io::Read> TakeLine for BufReader<R> {
    /// One line, no longer than a link may be.
    fn take_line(self, line: &mut String) -> bool {
        use std::io::Read;
        let mut r = self.take(LINK_MAX as u64 + 16);
        r.read_line(line).is_ok_and(|n| n > 0) && line.ends_with('\n')
    }
}

fn serve_windows(l: UnixListener, id: u64, account: &str, real: &Path, stop: &AtomicBool) {
    let mut allowed = false;
    for conn in l.incoming() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(c) = conn else { continue };
        if !allowed {
            allowed = ask(id, account, What::Window);
        }
        if !allowed {
            continue;
        }
        let Ok(up) = UnixStream::connect(real) else { continue };
        relay(c, up);
    }
}

/// Bytes and file descriptors both ways between a program and the compositor, until either
/// closes.
fn relay(a: UnixStream, b: UnixStream) {
    let (Ok(a2), Ok(b2)) = (a.try_clone(), b.try_clone()) else { return };
    let _ = std::thread::Builder::new().name("door-wl-up".into()).stack_size(256 * 1024).spawn(move || pump(&a, &b2));
    let _ = std::thread::Builder::new().name("door-wl-down".into()).stack_size(256 * 1024).spawn(move || pump(&b, &a2));
}

fn pump(from: &UnixStream, to: &UnixStream) {
    use rustix::io::Errno;
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg};
    use std::io::{IoSlice, IoSliceMut};
    let mut buf = vec![0u8; 64 * 1024];
    let mut space = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(FDS_MAX))];
    let mut out_space = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(FDS_MAX))];
    'all: loop {
        let mut cmsg = RecvAncillaryBuffer::new(&mut space);
        let n = match recvmsg(from, &mut [IoSliceMut::new(&mut buf)], &mut cmsg, RecvFlags::CMSG_CLOEXEC) {
            Ok(m) if m.bytes > 0 => m.bytes,
            Err(Errno::INTR) => continue,
            _ => break,
        };
        let fds: Vec<OwnedFd> = cmsg
            .drain()
            .filter_map(|m| match m {
                RecvAncillaryMessage::ScmRights(f) => Some(f.collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        let borrowed: Vec<BorrowedFd> = fds.iter().map(|f| f.as_fd()).collect();
        // The descriptors go with the first of the bytes they came with: never after them.
        let mut sent = 0;
        while sent < n {
            let mut out = SendAncillaryBuffer::new(&mut out_space);
            if sent == 0 && !borrowed.is_empty() {
                out.push(SendAncillaryMessage::ScmRights(&borrowed));
            }
            match sendmsg(to, &[IoSlice::new(&buf[sent..n])], &mut out, SendFlags::NOSIGNAL) {
                Ok(k) => sent += k,
                Err(Errno::INTR) => continue,
                Err(_) => break 'all,
            }
        }
    }
    let _ = from.shutdown(std::net::Shutdown::Both);
    let _ = to.shutdown(std::net::Shutdown::Both);
}

/// Crud-Code run as `xdg-open` (or `$BROWSER`), or as `sudo`, inside a sandbox.
pub fn shim() -> ! {
    if called() == Some("sudo".into()) {
        sudo()
    }
    xdg_open()
}

/// sudo: the command to the window through the door, to run outside once you say so; its exit
/// status back. What can't ask you (`-n`) fails as sudo would without a password; what only
/// minds sudo's own login (`-v`, `-k`) has nothing to do.
fn sudo() -> ! {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let opts: Vec<&str> = argv.iter().map(String::as_str).take_while(|a| a.starts_with('-')).collect();
    if opts.iter().any(|o| *o == "-n" || *o == "--non-interactive") {
        eprintln!("sudo: a password is required");
        std::process::exit(1);
    }
    if argv.is_empty() || (opts.len() == argv.len() && opts.iter().all(|o| ["-v", "-k", "-K", "--validate", "--reset-timestamp", "--remove-timestamp"].contains(o))) {
        std::process::exit(if argv.is_empty() { 1 } else { 0 });
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let req = serde_json::json!({ "args": argv, "cwd": cwd.to_string_lossy() });
    let door = inside(rustix::process::getuid().as_raw()).join("door");
    let answer = UnixStream::connect(&door).ok().and_then(|mut c| {
        c.write_all(format!("root {req}\n").as_bytes()).ok()?;
        let mut r = BufReader::new(c);
        let mut answer = String::new();
        r.read_line(&mut answer).ok()?;
        // What it printed, as if it had run here.
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut r, &mut out);
        if !out.is_empty() {
            println!("{out}");
        }
        Some(answer.trim().to_string())
    });
    match answer.as_deref().and_then(|a| a.strip_prefix("exit ")).and_then(|n| n.parse::<i32>().ok()) {
        Some(n) => std::process::exit(n),
        None if answer.is_some() => {
            eprintln!("sudo: not allowed");
            std::process::exit(1);
        }
        None => {
            eprintln!("sudo: Crud-Code isn't there to ask");
            std::process::exit(1);
        }
    }
}

fn xdg_open() -> ! {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let Some(url) = web_link(&arg) else {
        eprintln!("xdg-open: only web links (http, https) open from this sandbox: {arg}");
        std::process::exit(4);
    };
    let door = inside(rustix::process::getuid().as_raw()).join("door");
    let opened = UnixStream::connect(&door).ok().and_then(|mut c| {
        c.write_all(format!("open {url}\n").as_bytes()).ok()?;
        let mut answer = String::new();
        BufReader::new(c).read_line(&mut answer).ok()?;
        Some(answer.trim() == "yes")
    });
    match opened {
        Some(true) => std::process::exit(0),
        Some(false) => std::process::exit(4),
        None => {
            eprintln!("xdg-open: Crud-Code isn't there to open it: {url}");
            std::process::exit(4);
        }
    }
}

/// The name this process was started by.
fn called() -> Option<String> {
    std::env::args_os().next().and_then(|a| Path::new(&a).file_name().map(|n| n.to_string_lossy().into_owned()))
}

/// Whether this process was started as a stand-in (by its name).
pub fn is_shim() -> bool {
    called().is_some_and(|n| n == "xdg-open" || n == "sudo")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_links_are_let_through() {
        assert_eq!(web_link("https://login.microsoftonline.com/x?y=1"), Some("https://login.microsoftonline.com/x?y=1"));
        assert_eq!(web_link(" http://localhost:8400/ \n"), Some("http://localhost:8400/"));
        for bad in ["file:///etc/passwd", "/home/x/evil.desktop", "mailto:a@b", "https://", "https:///x", "https://a b", "https://a\u{7}", "javascript:alert(1)", "-x"] {
            assert_eq!(web_link(bad), None, "{bad}");
        }
        assert_eq!(web_link(&format!("https://a/{}", "x".repeat(LINK_MAX))), None);
    }

    #[test]
    fn a_root_command_is_asked_about_as_typed() {
        let argv: Vec<String> = ["pacman", "-S", "bitwarden-cli", "it's here"].map(String::from).to_vec();
        assert_eq!(What::command(&argv), "sudo pacman -S bitwarden-cli 'it'\\''s here'");
        assert_eq!(root_request(r#"{"args":["pacman","-Syu"],"cwd":"/home/x"}"#), Some((vec!["pacman".into(), "-Syu".into()], PathBuf::from("/home/x"))));
        for bad in [r#"{"args":[],"cwd":"/"}"#, r#"{"args":["a"],"cwd":"rel"}"#, r#"{"args":[1],"cwd":"/"}"#, "nope"] {
            assert_eq!(root_request(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_link_is_asked_about_by_its_host() {
        assert_eq!(link_host("https://login.microsoftonline.com/common/oauth2?x=1"), "login.microsoftonline.com");
        assert_eq!(link_host("http://user:pw@localhost:8400#a"), "localhost:8400");
    }

    fn door(windows: Grant, relay: Option<&str>) -> Door {
        Door {
            id: 1,
            account: "work".into(),
            dir: PathBuf::from("/nonexistent/crud-door-test"),
            stop: Arc::new(AtomicBool::new(false)),
            windows,
            relay: relay.map(PathBuf::from),
            wayland: Some("/run/user/7/wayland-0".into()),
        }
    }

    /// Inside: the door where the stand-in looks, $BROWSER on it, no desktop named; and the
    /// compositor's socket as the account says.
    #[test]
    fn a_door_binds_what_the_account_lets_through() {
        let a = door(Grant::Ask, Some("/d/wayland")).args(7).join(" ");
        assert!(a.starts_with("--bind /nonexistent/crud-door-test/door /run/user/7/crud-code/door"), "{a}");
        assert!(a.contains("--setenv BROWSER /run/user/7/crud-code/xdg-open"), "{a}");
        assert!(a.contains("--unsetenv XDG_CURRENT_DESKTOP") && a.contains("--unsetenv KDE_FULL_SESSION"), "{a}");
        assert!(a.contains("--bind /d/wayland /run/user/7/wayland-0 --dev-bind-try /dev/dri /dev/dri"), "{a}");
        let a = door(Grant::Always, None).args(7).join(" ");
        assert!(a.contains("--bind /run/user/7/wayland-0 /run/user/7/wayland-0"), "{a}");
        let a = door(Grant::Never, Some("/d/wayland")).args(7).join(" ");
        assert!(a.contains("--unsetenv WAYLAND_DISPLAY") && !a.contains("wayland-0") && !a.contains("/dev/dri"), "{a}");
    }

    /// The relay carries bytes and descriptors both ways (a file's descriptor sent through comes
    /// out reading the same file).
    #[test]
    fn the_relay_carries_descriptors() {
        use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, recvmsg, sendmsg};
        use std::io::{IoSlice, IoSliceMut, Read, Seek};
        let (client, relay_in) = UnixStream::pair().unwrap();
        let (relay_out, server) = UnixStream::pair().unwrap();
        relay(relay_in, relay_out);
        let dir = std::env::temp_dir().join(format!("crud-door-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        std::fs::write(&path, b"keymap").unwrap();
        let f = std::fs::File::open(&path).unwrap();
        let mut space = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut out = SendAncillaryBuffer::new(&mut space);
        let fds = [f.as_fd()];
        out.push(SendAncillaryMessage::ScmRights(&fds));
        sendmsg(&client, &[IoSlice::new(b"hello")], &mut out, SendFlags::NOSIGNAL).unwrap();
        let mut buf = [0u8; 16];
        let mut rspace = vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut cm = RecvAncillaryBuffer::new(&mut rspace);
        let got = recvmsg(&server, &mut [IoSliceMut::new(&mut buf)], &mut cm, RecvFlags::CMSG_CLOEXEC).unwrap();
        assert_eq!(&buf[..got.bytes], b"hello");
        let fd: OwnedFd = cm
            .drain()
            .find_map(|m| match m {
                RecvAncillaryMessage::ScmRights(mut f) => f.next(),
                _ => None,
            })
            .expect("a descriptor");
        let mut file = std::fs::File::from(fd);
        file.rewind().unwrap();
        let mut s = String::new();
        file.read_to_string(&mut s).unwrap();
        assert_eq!(s, "keymap");
        // And back, then closing one end closes the other.
        (&server).write_all(b"back").unwrap();
        let mut b = [0u8; 4];
        (&client).read_exact(&mut b).unwrap();
        assert_eq!(&b, b"back");
        drop(server);
        let mut rest = Vec::new();
        assert_eq!((&client).read_to_end(&mut rest).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
