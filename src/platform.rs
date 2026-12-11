//! What differs between desktops, kept in one place for the Windows and macOS ports: desktop
//! notifications, and bringing the window forward when one is clicked.
//!
//! Linux: notifications go through `notify-send` (libnotify, any freedesktop notification
//! server). A click comes back with an XDG activation token, which `activate` hands to the
//! compositor on SDL's own wl_display, so Wayland lets the window come forward. Elsewhere both
//! are no-ops for now (the taskbar flash still says a tab wants you).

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
