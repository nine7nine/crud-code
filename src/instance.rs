//! One Crud-Code at a time. Starting it again hands what was asked for (a folder, a scratch chat,
//! the launcher…) to the one already running: it opens it and comes to the front, and the new
//! start exits.
//!
//! The running one listens on a Unix socket in `$XDG_RUNTIME_DIR/crud-code/` (a folder only you
//! can open), named after the config file in use, so a run with its own config (tests,
//! snapshots) never reaches yours. A start tries to connect first:
//! - Something answers: it sends one JSON line, waits for "ok", and exits.
//! - Nothing answers: it clears a stale socket and listens itself.
//!
//! Connections from another user are refused. Not on Windows yet: there every start is its own
//! window.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use serde::{Deserialize, Serialize};

use crate::engine::Waker;

/// What a start asked for, as the running one should open it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The folder (absolute), if one was named.
    pub dir: Option<PathBuf>,
    pub account: Option<String>,
    /// --continue / --resume: carry on the folder's last session, or the one named.
    pub cont: bool,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub scratch: bool,
    /// The launcher (a start from the desktop, or --pick).
    pub pick: bool,
    pub settings: bool,
    /// The desktop's activation token, so the window may come to the front (Wayland).
    pub token: Option<String>,
    /// How the tab starts: the CLI's own flags, and a first message.
    #[serde(default)]
    pub start: Start,
}

/// A new tab's start, as `claude` takes it (crud-cli's flags).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub effort: Option<String>,
    /// The permission mode (default, acceptEdits, plan, …).
    pub mode: Option<String>,
    /// The session's name, once it has an id.
    pub name: Option<String>,
    pub agent: Option<String>,
    pub add_dirs: Vec<String>,
    /// Sent as the first message.
    pub prompt: Option<String>,
}

impl Start {
    pub fn any(&self) -> bool {
        *self != Start::default()
    }
}

/// Where the running Crud-Code listens.
pub fn socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(crate::config::state_dir);
    // FNV-1a of the config file's path: one socket per config.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in crate::config::config_path().to_string_lossy().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    base.join("crud-code").join(format!("{:012x}.sock", h & 0xffff_ffff_ffff))
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::time::Duration;

    /// Give `req` to the Crud-Code listening at `path`. True when it took it.
    pub fn hand_over_at(path: &Path, req: &Request) -> bool {
        let Ok(mut s) = UnixStream::connect(path) else { return false };
        let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(mut line) = serde_json::to_string(req) else { return false };
        line.push('\n');
        if s.write_all(line.as_bytes()).is_err() {
            return false;
        }
        let mut answer = String::new();
        let _ = BufReader::new(s).read_line(&mut answer);
        answer.trim() == "ok"
    }

    /// Listen at `path` (unless another Crud-Code already does): each request arrives on the
    /// receiver, with `wake` called. None: couldn't listen (it runs on, as a window of its own).
    pub fn listen_at(path: &Path, wake: Waker) -> Option<(Receiver<Request>, Listening)> {
        let dir = path.parent()?;
        std::fs::create_dir_all(dir).ok()?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let listener = match UnixListener::bind(path) {
            Ok(l) => l,
            Err(_) => {
                // A socket nobody answers on is left from a Crud-Code that didn't get to clean up.
                if UnixStream::connect(path).is_ok() {
                    return None;
                }
                std::fs::remove_file(path).ok()?;
                UnixListener::bind(path).ok()?
            }
        };
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("instance".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut s) = conn else { continue };
                    if !same_user(&s) {
                        continue;
                    }
                    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut line = String::new();
                    if BufReader::new((&s).take(64 * 1024)).read_line(&mut line).is_err() {
                        continue;
                    }
                    let Ok(req) = serde_json::from_str::<Request>(line.trim()) else { continue };
                    if tx.send(req).is_err() {
                        return;
                    }
                    let _ = s.write_all(b"ok\n");
                    wake();
                }
            })
            .ok()?;
        Some((rx, Listening(path.to_path_buf())))
    }

    /// The other end runs as us.
    fn same_user(s: &UnixStream) -> bool {
        #[cfg(target_os = "linux")]
        {
            rustix::net::sockopt::socket_peercred(s).is_ok_and(|c| c.uid == rustix::process::getuid())
        }
        #[cfg(not(target_os = "linux"))]
        {
            // The socket's folder is ours alone (0700).
            let _ = s;
            true
        }
    }
}

/// While it's held, this Crud-Code is the one others hand over to; dropping it removes the socket.
pub struct Listening(PathBuf);

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Give `req` to the running Crud-Code. True when it took it (this start can exit).
pub fn hand_over(req: &Request) -> bool {
    #[cfg(unix)]
    {
        imp::hand_over_at(&socket_path(), req)
    }
    #[cfg(not(unix))]
    {
        let _ = req;
        false
    }
}

/// Become the one later starts hand over to.
pub fn listen(wake: Waker) -> Option<(Receiver<Request>, Listening)> {
    #[cfg(unix)]
    {
        imp::listen_at(&socket_path(), wake)
    }
    #[cfg(not(unix))]
    {
        let _ = wake;
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_hands_its_request_to_the_first() {
        let dir = std::env::temp_dir().join(format!("crud-instance-{}", std::process::id()));
        let path = dir.join("crud-code").join("t.sock");
        let req = Request { dir: Some("/tmp/proj".into()), account: Some("work".into()), token: Some("tok".into()), ..Request::default() };
        // Nobody listening: not handed over.
        assert!(!imp::hand_over_at(&path, &req));
        let (rx, held) = imp::listen_at(&path, std::sync::Arc::new(|| {})).expect("listens");
        // A second listener backs off: one is running.
        assert!(imp::listen_at(&path, std::sync::Arc::new(|| {})).is_none());
        assert!(imp::hand_over_at(&path, &req));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(), req);
        // Gone (the socket removed with it): the next start listens itself.
        drop(held);
        drop(rx);
        assert!(!path.exists());
        assert!(!imp::hand_over_at(&path, &req));
        // A socket left by one that crashed is cleared.
        let stale = std::os::unix::net::UnixListener::bind(&path).unwrap();
        drop(stale);
        assert!(path.exists());
        // (A process another test forks just then holds the dropped listener until it execs, and
        // a connection goes through meanwhile: so it's tried again, briefly.)
        let listened = (0..50).find_map(|_| {
            let l = imp::listen_at(&path, std::sync::Arc::new(|| {}));
            if l.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            l
        });
        let (_rx, _held) = listened.expect("clears the stale socket");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
