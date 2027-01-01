//! Crud-Code: a standalone SDL front-end for the Claude Code CLI.
//!
//! One window, a tab per session, each session the official `claude` engine running headless under
//! the account the tab belongs to (personal or work). The conversation is drawn into a character
//! grid (grid.rs) the way the C version drew into a notcurses plane, so it keeps Crud-Code's look;
//! the window around it (chrome.rs, theme.rs) is the app's own.
//!
//! Phase 2 (this): real sessions. Each tab runs an engine under its account; the view is plain
//! until Phase 3 ports the full UI.
//!
//!   crud-code [dir] [--account <name>] [--resume <id>] [--model <m>] [--claude-bin <path>]
//!            [--theme <preset>] [--font <family>] [--font-size <pt>] [--snapshot <out.png>]
//!   CRUD_SHADOW=0: no KWin window shadow.  Accounts: ~/.config/crud-code/config.json (config.rs).

mod about;
mod agents;
mod ask;
mod bars;
mod bench;
mod browse;
mod browser;
mod checks;
mod chrome;
mod closing;
mod codemap;
mod config;
mod copy;
mod crudedit;
mod desk;
mod diagram;
mod docs;
mod door;
mod editor;
mod engine;
mod filecheck;
mod fileedit;
mod find;
mod fonts;
mod github;
mod gitview;
mod grid;
mod handoff;
mod history;
mod host;
mod input;
mod instance;
mod ipc;
mod jsonview;
mod keymap;
mod keys;
mod launcher;
mod links;
mod lsp;
mod macros;
mod manpage;
mod markup;
mod network;
mod packages;
mod panel;
mod pics;
mod place;
mod platform;
mod problems;
mod procs;
mod profile;
mod protocol;
mod render;
mod reopen;
mod report;
mod robot;
mod running;
mod sandbox;
mod sanitizer;
mod scratch;
mod scroll;
mod search;
mod session;
mod sessions;
mod settings;
mod shadow;
mod share;
mod sidebar;
mod sprites;
mod statusline;
mod system;
mod table;
mod terminal;
mod textarea;
mod theme;
mod thumbs;
mod tree;
mod ui;
mod usage;
mod worktree;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdl3::event::{Event, WindowEvent};

use chrome::{Button, Chrome, Hit, HitGeom, SharedGeom, Tab};
use config::Config;
use fonts::Fonts;
use grid::Grid;
use input::{Input, Key};
use render::{Renderer, Theme};
use session::Session;
use theme::Appearance;
use ui::{Fx, Mouse, Pane};

/// Space between the window's edges and the grid, in logical pixels.
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 8.0;
/// The desktop-style text's size in points (the title bar's, and the contents' at 100%).
const UI_PT: f32 = 10.5;

struct Args {
    theme: String,
    font: String,
    font_pt: f32,
    snapshot: Option<String>,
    size: (u32, u32),
    dir: Option<PathBuf>,
    account: Option<String>,
    resume: Option<String>,
    model: Option<String>,
    claude_bin: Option<String>,
    /// --host: no window; tabs that windows (here, or elsewhere over SSH) open.
    host: bool,
    /// --attach-stdio: this computer's host on stdin and stdout (SSH runs it).
    attach_stdio: bool,
    /// --handover <file>: a host taking over from the one before it (Crud-Code was updated).
    handover: Option<String>,
    /// Snapshot test hook: send this message first and snapshot once the turn ends or asks.
    send: Option<String>,
    /// -c: continue the most recent session here.
    cont: bool,
    /// Snapshot test hook: type this into the input (opens menus) before the snapshot (\x1e: wait,
    /// then type the rest into what's in front then); a newline
    /// presses Enter.
    type_: Option<String>,
    /// Start on the launcher (folder and account picker) rather than a tab.
    pick: bool,
    /// Start on a scratch chat.
    scratch: bool,
    /// The launcher's folder browser open (with --pick; for snapshots).
    browse: bool,
    /// Start with the settings page open.
    settings: bool,
    /// --size was given (else the config's size).
    size_given: bool,
    /// --new-window: a window of its own, even with Crud-Code already running.
    new_window: bool,
    /// --sidebar: start with the sidebar shown.
    sidebar: bool,
    /// The first tab's start: crud-cli's flags and a first message.
    start: instance::Start,
}

const USAGE: &str = "usage: crud-code [dir] [message…] [--account <name>] [-c | -r <name|id>] [--model <m>] [--effort <level>] [--permission-mode <mode>]\n                [-n <name>] [--agent <agent>] [--add-dir <dir>]… [--pick] [--scratch] [--settings] [--claude-bin <path>]\n                [--theme <preset>] [--font <family>] [--font-size <pt>] [--size WxH] [--new-window] [--sidebar] [--snapshot <out.png>] [--version]\n\nWith Crud-Code already running, it opens what was asked for in that window (--new-window: a window of its own).";

fn args() -> Args {
    let mut a = Args {
        theme: String::new(),
        font: "Hack".into(),
        font_pt: 0.0,
        snapshot: None,
        size: config::DEFAULT_WINDOW,
        dir: None,
        account: None,
        resume: None,
        model: None,
        claude_bin: None,
        host: false,
        attach_stdio: false,
        handover: None,
        send: None,
        cont: false,
        type_: None,
        pick: false,
        browse: false,
        settings: false,
        scratch: false,
        size_given: false,
        new_window: false,
        sidebar: false,
        start: instance::Start::default(),
    };
    let mut words: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--theme" => a.theme = it.next().unwrap_or_default(),
            "--font" => a.font = it.next().unwrap_or_default(),
            "--font-size" => a.font_pt = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0),
            "--snapshot" => a.snapshot = it.next(),
            "--size" => {
                a.size_given = true;
                if let Some((w, h)) = it.next().as_deref().and_then(|v| v.split_once('x')) {
                    a.size = (w.parse().unwrap_or(a.size.0), h.parse().unwrap_or(a.size.1));
                }
            }
            "--account" => a.account = it.next(),
            "--resume" | "-r" => a.resume = it.next(),
            "--continue" | "-c" => a.cont = true,
            "--model" => a.model = it.next(),
            "--effort" => a.start.effort = it.next(),
            "--permission-mode" => a.start.mode = it.next(),
            "-n" | "--name" => a.start.name = it.next(),
            "--agent" => a.start.agent = it.next(),
            "--add-dir" => a.start.add_dirs.extend(it.next()),
            "--claude-bin" | "--bin" => a.claude_bin = it.next(),
            "--host" => a.host = true,
            "--attach-stdio" => a.attach_stdio = true,
            "--handover" => a.handover = it.next(),
            "--send" => a.send = it.next(),
            "--type" => a.type_ = it.next(),
            "--pick" => a.pick = true,
            "--scratch" => a.scratch = true,
            "--browse" => {
                a.pick = true;
                a.browse = true;
            }
            "--settings" => a.settings = true,
            "--new-window" => a.new_window = true,
            "--sidebar" => a.sidebar = true,
            "-V" | "--version" => {
                println!("crud-code {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                eprintln!("themes: {}, {} (your own, from Settings)", theme::PRESETS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "), theme::CUSTOM);
                std::process::exit(0);
            }
            // The folder first (one that exists), then the words of a first message, as
            // crud-cli took them. Something written as a path that isn't a folder is a mistake.
            d if !d.starts_with('-') && a.dir.is_none() && words.is_empty() && (Path::new(d).is_dir() || d.starts_with(['/', '~', '.'])) => {
                if !config::expand(d).is_dir() {
                    eprintln!("crud-code: {d} isn't a folder");
                    std::process::exit(2);
                }
                a.dir = Some(config::expand(d));
            }
            w if !w.starts_with('-') => words.push(w.to_string()),
            // An option it doesn't know stops it (it doesn't go on to open a tab without it).
            other => {
                eprintln!("crud-code: {other} isn't an option\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    a.start.prompt = (!words.is_empty()).then(|| words.join(" "));
    // crud-cli's: the model when --model isn't given.
    if a.model.is_none() {
        a.model = std::env::var("CRUD_MODEL").ok().filter(|m| !m.trim().is_empty());
    }
    a
}

/// A new tab's start flags, on its session before it starts (checked as a tab checks them:
/// an effort the engine takes, folders its sandbox allows). What was refused is said in the tab.
fn apply_start(s: &mut Session, cfg: &config::Config, model: Option<String>, st: &instance::Start) {
    if model.is_some() {
        s.opts.model = model;
    }
    if let Some(e) = &st.effort {
        if ["low", "medium", "high", "xhigh", "max"].contains(&e.as_str()) {
            s.opts.effort = Some(e.clone());
        } else {
            s.note(session::Kind::Error, format!("--effort {e}: it's one of low, medium, high, xhigh, max"));
        }
    }
    if let Some(m) = &st.mode {
        s.opts.permission_mode = m.clone();
        s.permission_mode = m.clone();
    }
    if st.agent.is_some() {
        s.opts.agent = st.agent.clone();
    }
    for d in &st.add_dirs {
        let raw = config::expand(d);
        let raw = if raw.is_absolute() { raw } else { s.cwd.join(raw) };
        match std::fs::canonicalize(&raw) {
            Ok(p) if p.is_dir() => match sandbox::may_add(cfg, &s.account, &p) {
                Ok(()) => s.opts.add_dirs.push(p.to_string_lossy().into_owned()),
                Err(why) => s.note(session::Kind::Error, format!("--add-dir: {why}")),
            },
            _ => s.note(session::Kind::Error, format!("--add-dir: {} isn't a folder", config::tilde(&raw))),
        }
    }
}

/// The event a worker thread posts to wake the main loop (an engine has output, a lookup finished).
struct Wake;

/// Notifications clicked: (the tab, the activation token to come forward with).
type Clicked = Arc<Mutex<Vec<(u64, Option<String>)>>>;

/// The grid's place in the window: (x, y, rows, cols) for the conversation from `x`, `w` pixels
/// wide, in a window `h` pixels tall, under a title bar `bar` pixels tall, at content scale `cs`.
fn layout(x: f32, w: f32, h: f32, bar: f32, cs: f32, m: &fonts::Metrics) -> (f32, f32, i32, i32) {
    let top = bar + (PAD_Y * cs).round();
    let pad = (PAD_X * cs).round();
    let rows = ((h - top - PAD_Y * cs) / m.ch as f32).floor().max(1.0) as i32;
    let cols = ((w - 2.0 * pad) / m.cw as f32).floor().max(1.0) as i32;
    (x + pad, top, rows, cols)
}

/// The palette and grid colours for theme `name`, `opacity` (percent) overriding its own, with
/// the text colours and contrast chosen in `cfg`; and the terminals' colours left as they are
/// (for terminal_colours "standard").
fn themed(name: &str, opacity: Option<u8>, cfg: &Config) -> (theme::Palette, Theme, Theme) {
    let mut appearance = Appearance::of(name, cfg.custom_theme).unwrap_or_else(|| {
        eprintln!("crud-code: no theme \"{name}\"; using Crud-Code");
        Appearance::default()
    });
    if let Some(o) = opacity {
        appearance.opacity = o;
    }
    let content = theme::Content::of(name, &appearance);
    markup::set_stock(content == theme::Content::ClaudeCode);
    let fg = if content == theme::Content::Light { 0x2a2630 } else { 0xd0d0d0 };
    let light = theme::is_light(appearance.background);
    let chosen = if light { cfg.text_colours_light.as_deref() } else { cfg.text_colours_dark.as_deref() };
    let text = theme::chosen_text(chosen, light, content, if light { &cfg.text_custom_light } else { &cfg.text_custom_dark });
    let map = theme::ColourMap::new(content).with_text(text, theme::Contrast::named(cfg.contrast.as_deref()), appearance.background);
    // The terminals in the desktop terminal's colours: its own text, white (black on light).
    let raw = Theme { fg: if light { 0x000000 } else { 0xffffff }, map: theme::ColourMap::new(theme::Content::Own), generation: render::generation() };
    (theme::palette(&appearance), Theme { fg: map.plain(fg), map, generation: render::generation() }, raw)
}

fn main() {
    // Inside a sandbox, as its xdg-open: hand the link to the window and go.
    if door::is_shim() {
        door::shim();
    }
    let mut a = args();
    config::migrate();
    // Scratch sessions left by a run that didn't get to clean up. (Not by a host taking over:
    // it's the same process, and the scratch chats it's carrying on are its own.)
    if a.handover.is_none() {
        std::thread::spawn(scratch::sweep);
    }
    let cfg = Config::load();
    config::move_gh_logins(&cfg);
    if a.host || a.attach_stdio {
        let bin = a.claude_bin.clone().or_else(|| std::env::var("CRUD_CLAUDE_BIN").ok()).or_else(|| cfg.claude_bin.clone()).unwrap_or_else(|| "claude".into());
        std::process::exit(if a.host { host::run(bin, a.handover.clone()) } else { host::attach_stdio(&bin) });
    }
    // A window answers for this computer too (found again by its id when its address changes),
    // with no host running.
    if a.snapshot.is_none() {
        find::answer();
    }
    // The command line wins; else config.json (the settings page); else Crud-Code's own.
    if a.theme.is_empty() {
        a.theme = cfg.theme.clone().unwrap_or_else(|| "Crud-Code".into());
    }
    if a.font_pt <= 0.0 {
        a.font_pt = cfg.font_size.filter(|s| (6.0..=48.0).contains(s)).unwrap_or(12.0);
    }
    let (mut palette, mut grid_theme, mut raw_theme) = themed(&a.theme, cfg.opacity, &cfg);

    // From the desktop (no folder, started in $HOME; or from the binary's own folder, as a file
    // manager does): the first window opens on a scratch chat on the default account, a window
    // already open on the launcher. --pick: the launcher.
    let cwd = a.dir.clone().map(|d| std::fs::canonicalize(&d).unwrap_or(d)).or_else(|| std::env::current_dir().ok()).unwrap_or_else(config::home);
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
    let plain = a.dir.is_none() && a.account.is_none() && !a.cont && a.resume.is_none();
    let desktop = plain && (cwd == config::home() || exe_dir.as_deref() == Some(cwd.as_path()));
    let pick = !a.scratch && (a.pick || desktop);
    // Crud-Code already running: it opens this, and this start ends (snapshots and scripted runs
    // are always their own).
    let solo = a.snapshot.is_none() && a.type_.is_none() && a.send.is_none() && !a.new_window;
    if solo {
        let req = instance::Request {
            dir: (!pick && !a.scratch && !a.settings || a.dir.is_some()).then(|| cwd.clone()),
            account: a.account.clone(),
            cont: a.cont,
            resume: a.resume.clone(),
            model: a.model.clone(),
            scratch: a.scratch,
            pick,
            settings: a.settings,
            token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()),
            start: a.start.clone(),
        };
        if instance::hand_over(&req) {
            return;
        }
    }

    sdl3::hint::set("SDL_APP_ID", "crud-code");
    // GLVND's libOpenGL rather than libGL (as CodeName).
    sdl3::hint::set("SDL_OPENGL_LIBRARY", "libOpenGL.so.0");
    // Closing the window is ours to decide (it may only hide); SDL's quit is then a signal's
    // (logging out, shutting down), and quits.
    sdl3::hint::set("SDL_QUIT_ON_LAST_WINDOW_CLOSE", "0");
    let sdl = sdl3::init().expect("SDL init");
    let video = sdl.video().expect("SDL video");
    let keyboard = sdl.keyboard();

    let attr = video.gl_attr();
    attr.set_context_profile(sdl3::video::GLProfile::Core);
    attr.set_context_version(3, 3);
    attr.set_double_buffer(true);
    attr.set_alpha_size(8);
    // --size, else the size set in Settings, else the default: never bigger than the screen's
    // usable area (less room for the title bar and the window's shadow).
    let size = if a.size_given { a.size } else { cfg.window_size.unwrap_or(a.size) };
    // The sidebar as it was left: shown, the window starts wider by it (the conversation keeps its
    // size, as when it's opened).
    let (side_w, side_open) = sidebar::saved();
    let side_open = side_open && a.snapshot.is_none();
    let size = if side_open { (size.0 + (side_w * cfg.zoom()).round() as u32, size.1) } else { size };
    let size = match video.get_primary_display().and_then(|d| d.get_usable_bounds()) {
        Ok(r) if !a.size_given && r.width() > 0 && r.height() > 0 => {
            (size.0.min(r.width().saturating_sub(24)).max(config::MIN_WINDOW.0), size.1.min(r.height().saturating_sub(48)).max(config::MIN_WINDOW.1))
        }
        _ => size,
    };
    // What draws: OpenGL unless the settings (or CRUD_GRAPHICS) ask for Vulkan, and OpenGL where
    // Vulkan can't start (why shows in Settings). A Vulkan window can't take OpenGL, so falling
    // back makes the window again: it's shown only once something draws it.
    let graphics = std::env::var("CRUD_GRAPHICS").ok().and_then(|g| config::Graphics::parse(&g)).unwrap_or(cfg.graphics);
    let no_vulkan = |e: String| if e.trim().is_empty() { "Vulkan couldn't start".to_string() } else { format!("Vulkan couldn't start: {}", e.trim()) };
    let mut why_not = None;
    let device = match graphics {
        config::Graphics::Vulkan => render::gpu_device().map_err(|e| why_not = Some(no_vulkan(e))).ok(),
        config::Graphics::Auto | config::Graphics::OpenGl => None,
    };
    let make_window = |vulkan: bool| {
        let mut b = video.window("Crud-Code", size.0, size.1);
        if vulkan {
            b.vulkan();
        } else {
            b.opengl();
        }
        b.resizable().borderless().high_pixel_density().hidden();
        let flags = b.window_flags() | sdl3::sys::video::SDL_WINDOW_TRANSPARENT.0 as u32;
        b.set_window_flags(flags);
        let mut window = b.build().expect("window");
        // The robot, for desktops that take the icon from the window rather than the .desktop file.
        if let Ok(mut icon) = sdl3::surface::Surface::new(128, 128, sdl3::pixels::PixelFormat::RGBA32) {
            let px = robot::icon_rgba(128, ui::COL_BRAND);
            let pitch = icon.pitch() as usize;
            icon.with_lock_mut(|buf| {
                for (y, row) in px.as_chunks::<{ 128 * 4 }>().0.iter().enumerate() {
                    buf[y * pitch..][..row.len()].copy_from_slice(row);
                }
            });
            let _ = window.set_icon(icon);
        }
        let _ = window.set_minimum_size(config::MIN_WINDOW.0, config::MIN_WINDOW.1);
        window
    };
    let mut window = make_window(device.is_some());
    // Snapshots draw offscreen: no swapchain for the hidden window.
    let vulkan = device.map(|d| Renderer::vulkan(d, a.snapshot.is_none().then_some(&window)));
    let (mut r, _gl_ctx) = match vulkan {
        Some(Ok(r)) => (r, None),
        other => {
            if let Some(Err(e)) = other {
                why_not = Some(no_vulkan(e));
                window = make_window(false);
            }
            if let Some(w) = &why_not {
                eprintln!("crud-code: {w}; drawing with OpenGL");
            }
            let gl_ctx = window.gl_create_context().expect("GL context");
            window.gl_make_current(&gl_ctx).expect("GL current");
            let _ = video.gl_set_swap_interval(sdl3::video::SwapInterval::VSync);
            // SAFETY: the GL context is current on this thread, and SDL's loader hands out that context's functions.
            let gl = unsafe { glow::Context::from_loader_function(|s| video.gl_get_proc_address(s).map_or(std::ptr::null(), |f| f as *const std::ffi::c_void)) };
            (Renderer::opengl(gl, why_not.as_deref()), Some(gl_ctx))
        }
    };
    if a.snapshot.is_none() {
        window.show();
    }

    let scale = window.display_scale().max(0.5);
    let zoom = cfg.zoom();
    let fonts = Fonts::new(&a.font, a.font_pt, UI_PT, scale * zoom);
    // A shadow from KWin around the borderless window (CRUD_SHADOW=0: none; never on snapshots).
    let mut _shadow = if a.snapshot.is_some() || matches!(std::env::var("CRUD_SHADOW").as_deref(), Ok("0")) { None } else { shadow::attach(&window, chrome::WINDOW_RADIUS as i32) };
    let geom: SharedGeom = Arc::new(Mutex::new(HitGeom::default()));
    {
        let g = geom.clone();
        let _ = window.set_hit_test(move |p| chrome::hit_test(&g, p.x, p.y));
    }

    // Engines wake the loop with one SDL event; `pending` keeps a burst of output to one event.
    let events = sdl.event().expect("SDL events");
    events.register_custom_event::<Wake>().expect("SDL user event");
    let pending = Arc::new(AtomicBool::new(false));
    let waker: engine::Waker = {
        let sender = events.event_sender();
        let pending = pending.clone();
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = sender.push_custom_event(Wake);
            }
        })
    };
    fonts::start_listing(Some(waker.clone()));
    // Sandboxes' doors are answered here (before the first tab gets one).
    let door_rx = door::serve(waker.clone());

    // Later starts hand over to this one.
    let (host_tx, host_rx) = std::sync::mpsc::channel();
    let (instance_rx, _listening) = match solo.then(|| instance::listen(waker.clone())).flatten() {
        Some((rx, l)) => (Some(rx), Some(l)),
        None => (None, None),
    };
    let account = match a.account.as_deref() {
        Some(n) => cfg.account(n).cloned().unwrap_or_else(|| {
            eprintln!("crud-code: no account \"{n}\" (have: {})", cfg.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "));
            std::process::exit(2);
        }),
        None => cfg.account_for(&cwd).clone(),
    };
    let bin = a.claude_bin.clone().or_else(|| std::env::var("CRUD_CLAUDE_BIN").ok()).or_else(|| cfg.claude_bin.clone()).unwrap_or_else(|| "claude".into());
    // From the desktop with the reopen switch on: the tabs open last time, rather than a scratch
    // chat (a folder, an account, --pick or --scratch asked for: as asked).
    // CRUD_REOPEN=1 (snapshots): started as from the desktop, with the tabs kept.
    let test_reopen = a.snapshot.is_some() && std::env::var("CRUD_REOPEN").is_ok_and(|v| v == "1");
    let reopen_state = if a.snapshot.is_none() || test_reopen { reopen::load() } else { reopen::State::default() };
    let restoring = reopen_state.on && !reopen_state.tabs.is_empty() && (desktop || test_reopen) && !a.pick && !a.scratch && (solo || test_reopen);
    // This is the first window: from the desktop, it starts on a scratch chat.
    let scratch = !restoring && (a.scratch || (desktop && !a.pick));
    let pick = pick && !scratch && !restoring;
    // --scratch: a scratch chat on --account, else the default account.
    let account = if scratch && a.account.is_none() { cfg.account(&cfg.default_account).cloned().unwrap_or(account) } else { account };
    let cwd = if scratch {
        scratch::open(&account).unwrap_or_else(|e| {
            eprintln!("crud-code: couldn't make a scratch folder: {e}");
            std::process::exit(1);
        })
    } else {
        cwd
    };
    let first_tab = (!pick && !restoring).then(|| {
        let mut first = Session::new(account, cwd, bin.clone(), waker.clone());
        first.scratch = scratch;
        apply_start(&mut first, &cfg, a.model.clone(), &a.start);
        prepare(&mut first, &cfg);
        first.start(None, false);
        let mut first = Pane::new(first, waker.clone());
        first.pending_name = a.start.name.clone();
        first.first_prompt = a.start.prompt.clone();
        if a.cont || a.resume.is_some() {
            first.resume_at_start(a.resume.as_deref());
        }
        if scratch {
            first.s.note(session::Kind::Sys, SCRATCH_NOTE);
        }
        first
    });

    let pic_waker = waker.clone();
    let mut app = App {
        quit: false,
        hosts: Vec::new(),
        host_tx,
        host_rx,
        moving: Vec::new(),
        copied: std::collections::HashMap::new(),
        here: (None, host::Here::default()),
        routes: (None, String::new()),
        hidden: false,
        reshadow: false,
        dirty: true,
        panes: first_tab.into_iter().collect(),
        current: 0,
        chrome: Chrome::from_system(),
        maximized: false,
        focused: true,
        scale,
        zoom,
        density: window.pixel_density().max(0.5),
        fonts,
        font: a.font.clone(),
        font_pt: a.font_pt,
        cfg,
        bin,
        waker: waker.clone(),
        grid_at: (0.0, 0.0),
        clipboard: video.clipboard(),
        pointer: None,
        cursor: None,
        page: None,
        record: a.snapshot.is_none(),
        reopen: reopen_state.clone(),
        terms: terminal::Terminals::new(waker.clone()),
        closing: None,
        close_ask: None,
        handoffs: handoff::Handoffs::new(),
        macro_run: None,
        macro_seq: 0,
        macro_shells: std::collections::HashMap::new(),
        usage_asked: std::collections::HashMap::new(),
        held_asks: Vec::new(),
        wheel_acc: 0.0,
        theme: a.theme.clone(),
        theme_fixed: std::env::args().any(|x| x == "--theme"),
        font_fixed: std::env::args().any(|x| x == "--font-size"),
        retheme: false,
        opacity_preview: None,
        colour_preview: None,
        mru: Vec::new(),
        tab_drag: None,
        side_tab_drag: None,
        sidebar: sidebar::Sidebar::new(side_w),
        side: Side::Closed,
        side_w: 0.0,
        side_drag: false,
        pointer_unsure: false,
        keys: None,
        pics: pics::Pics::new(pic_waker),
        pic_hits: Vec::new(),
        viewer: None,
        browse_hits: Vec::new(),
        panel_hits: Vec::new(),
        refit: false,
        strips: Vec::new(),
        mouse: (-1.0, -1.0),
        bars: Vec::new(),
        hand: scroll::Hand::default(),
        grab: 0.0,
        glide: scroll::Glide::default(),
        gliding: None,
        clicked: Arc::new(Mutex::new(Vec::new())),
        awake: platform::Awake::default(),
        instance_rx,
        door_rx,
        door_asks: Vec::new(),
        door_next: 0,
        running: running::Running::shared(),
    };
    if let Some(p) = app.panes.first() {
        app.mru.push(p.id);
    }
    // The other computers in the config, connected from the start (the sidebar lists them).
    // Other computers' conversations shown last time aren't kept past it.
    let _ = std::fs::remove_dir_all(config::cache_dir().join("remote"));
    app.sync_hosts();
    // Snapshots: CRUD_TABS=<n> more tabs on the first one's folder ("tab 2", "tab 3"…),
    // CRUD_TAB=<k> the one shown (from 1), CRUD_ATTENTION=<k> one that wants you.
    if !app.record
        && let Some(n) = std::env::var("CRUD_TABS").ok().and_then(|v| v.parse::<usize>().ok())
        && let Some((account, cwd)) = app.panes.first().map(|p| (p.s.account.clone(), p.s.cwd.clone()))
    {
        for k in 0..n {
            app.new_tab(account.clone(), cwd.clone());
            if let Some(p) = app.panes.last_mut() {
                p.s.renamed(&format!("tab {}", k + 2));
            }
        }
        if let Some(k) = std::env::var("CRUD_ATTENTION").ok().and_then(|v| v.parse::<usize>().ok())
            && let Some(p) = app.panes.get_mut(k.saturating_sub(1))
        {
            p.s.attention = true;
        }
        let k = std::env::var("CRUD_TAB").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(1);
        app.switch(k.clamp(1, app.panes.len()) - 1);
    }
    // CRUD_TOAST=<words>: a toast in the tab, as copying or stashing would say.
    if !app.record
        && let (Ok(t), Some(p)) = (std::env::var("CRUD_TOAST"), app.panes.get_mut(app.current))
    {
        p.toast_for(t, Duration::from_secs(120));
    }
    if side_open {
        // Shown from the start, in the room the window was given for it.
        let (pw, _) = window.size_in_pixels();
        app.side = Side::Open { content: Some((pw as f32 - app.sidebar.width(app.cs())).max(1.0)), asked: None };
        app.chrome.put_away_now();
        app.running.borrow_mut().load_live(&app.bin, &app.cfg.accounts, app.waker.clone());
    } else if a.sidebar {
        // Shown from the start: the tabs are already away.
        app.toggle_sidebar(&mut window);
        app.chrome.put_away_now();
        // Snapshots: CRUD_SIDEBAR_KEYS, with the keyboard in it.
        if !app.record && std::env::var_os("CRUD_SIDEBAR_KEYS").is_some() {
            app.sidebar.focus(app.current);
        }
    }
    if app.record
        && let Some(p) = app.panes.first()
    {
        launcher::remember(&p.s.account.name, &p.s.cwd);
    }
    app.chrome.reopen = app.reopen.on;
    if restoring {
        app.reopen_tabs();
    }
    if app.panes.is_empty() {
        app.open_launcher();
        if let (Some(n), Some(Page::Launcher(l))) = (&a.account, &mut app.page) {
            l.prefer(n);
        }
        if let (true, Some(Page::Launcher(l))) = (a.browse, &mut app.page) {
            l.browse_when_loaded();
        }
    }
    if a.settings {
        app.toggle_settings();
        // CRUD_SETTINGS_AT=<section> (snapshots): that section.
        if let (Ok(sec), Some(Page::Settings(st))) = (std::env::var("CRUD_SETTINGS_AT"), app.page.as_mut()) {
            st.show_section(&sec);
        }
    }
    let mut grid = Grid::new(1, 1);

    if a.snapshot.is_none() {
        video.text_input().start(&window);
    }
    let mut pump = sdl.event_pump().expect("event pump");
    // The animations' clock starts with the window.
    chrome::clock();
    // When a new Vulkan device was last tried for, after the GPU was reset under the old one.
    let mut gpu_tried: Option<Instant> = None;
    let snap_deadline = Instant::now() + Duration::from_secs(if a.send.is_some() { 120 } else { 8 });
    let mut sent: Option<Instant> = None;
    // CRUD_SNAP_AFTER=<ms>: with --send, the snapshot that long after sending, turn over or not
    // (the working line mid-turn).
    let snap_after = std::env::var("CRUD_SNAP_AFTER").ok().and_then(|v| v.parse().ok()).map(Duration::from_millis);
    let mut typed_at: Option<Instant> = None;
    // (CRUD_CLICK's steps, one a frame.)
    let mut clicks: Vec<String> =
        if a.snapshot.is_some() { std::env::var("CRUD_CLICK").unwrap_or_default().split(';').filter(|c| !c.trim().is_empty()).map(str::to_string).rev().collect() } else { Vec::new() };
    // CRUD_TERMINAL=1: the terminals shown once it's ready (before --type, which goes to them), as
    // the title bar's button does; CRUD_TERMINAL=tab: the tab's own, as its terminal button does;
    // CRUD_TERMINAL=home: one in your home folder started, the tab left in front.
    let mut terminal_shown = std::env::var_os("CRUD_TERMINAL").is_none();
    // CRUD_RESIZE_RUN=<frames>: resizing timed. Five seconds in, the window narrows and widens a
    // few pixels a frame for that many frames, as a drag does; then the frames' times are written
    // out and it quits.
    let mut resize_run = std::env::var("CRUD_RESIZE_RUN").ok().and_then(|v| v.parse().ok()).map(ResizeRun::new);
    while !app.quit {
        // Settings offers this window's size as the one to open at.
        if let Some(Page::Settings(st)) = &mut app.page {
            st.window_now = window.size();
        }
        // No tab and nothing else open (the last tab closed, Settings closed over none): pick one.
        if app.page.is_none() && app.panes.is_empty() {
            app.open_launcher();
            app.dirty = true;
        }
        // The sidebar's next step (the window's size it asked for, or the tabs gone).
        {
            let (pw, _) = window.size_in_pixels();
            app.side_step(&mut window, pw as f32);
        }
        // Every tab knows the grid's size before it's drawn (its status line's COLUMNS and LINES).
        {
            let (pw, ph) = window.size_in_pixels();
            let (cx, cw, _) = app.content_span(pw as f32);
            let (_, _, rows, cols) = layout(cx, cw, ph as f32, app.bar_h(), app.cs(), &app.fonts.m);
            for p in app.panes.iter_mut() {
                p.set_grid_size(cols, rows);
            }
            // (And the terminals: one started now starts at its screen's size.)
            app.terms.set_size(cols, rows, (app.fonts.m.cw as f32, app.fonts.m.ch as f32));
        }
        // The GPU reset under Vulkan (a hang, the driver's reset): a new device, tried every second
        // until there is one, and drawn again.
        if r.lost() && gpu_tried.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            gpu_tried = Some(Instant::now());
            match r.recover(a.snapshot.is_none().then_some(&window)) {
                Ok(()) => {
                    eprintln!("crud-code: drawing with Vulkan again");
                    gpu_tried = None;
                    app.dirty = true;
                }
                Err(e) => eprintln!("crud-code: Vulkan isn't back yet: {e}"),
            }
        }
        // Spinners tick while a turn runs; otherwise sleep until something happens.
        // The bar's animations (and the sidebar waiting on the window) draw every frame.
        if app.chrome.animating() || app.close_ask.as_ref().is_some_and(closing::Ask::animating) || matches!(app.side, Side::Opening | Side::Growing { .. } | Side::Shrinking { .. }) {
            app.dirty = true;
        }
        // (And a touchpad's scrolling, until it's still.)
        app.dirty |= app.glide.active();
        let busy = app.panes.iter().any(|p| p.animating())
            || match &app.page {
                Some(Page::Settings(st)) => st.animating(),
                Some(Page::Launcher(l)) => l.animating(),
                Some(Page::File(f, _)) => f.animating(),
                Some(Page::Git(g)) => g.animating(),
                // (A warning in its strip goes after a moment.)
                Some(Page::Terminal) => app.terms.warning() || app.terms.drag_scrolling(),
                None => false,
            }
            // (A command waiting for its new shell's prompt.)
            || app.terms.waiting();
        // The working line's light, where it can be seen, and a busy tab's breathing dot move at 25
        // frames a second.
        let shimmer = !window.is_minimized()
            && ((app.page.is_none() && app.panes.get(app.current).is_some_and(|p| p.shimmering)) || app.panes.iter().enumerate().any(|(i, p)| p.activity(i == app.current).moves()));
        if !app.dirty {
            let wait = match (shimmer, busy) {
                (true, _) => 40,
                (_, true) => 100,
                _ => 500,
            };
            if let Some(ev) = pump.wait_event_timeout(Duration::from_millis(wait)) {
                app.handle(ev, &mut window, keyboard.mod_state(), &pending);
            } else if app.share_usage() {
                app.dirty = true;
            } else if busy || shimmer || app.live_shown() || app.panes.iter().any(|p| p.s.continue_at.is_some() || p.s.held_until.is_some()) {
                // Timers (the file editor's check, auto-continue) run on this tick, not on a wake
                // from a thread (whose sleep would stop while the computer does).
                app.pump_engines(&mut window);
                app.dirty = true;
            } else if app.page.is_none()
                && let Some(p) = app.panes.get_mut(app.current)
                && (p.cache_tick() | p.agents_tick())
            {
                // The footer's prompt cache time: a minute less (or gone); the agents' times.
                app.dirty = true;
            }
        }
        while let Some(ev) = pump.poll_event() {
            app.handle(ev, &mut window, keyboard.mod_state(), &pending);
        }
        if app.pics.pump() {
            app.dirty = true;
        }
        app.glide_on(Instant::now());
        // (A terminal's selection held past its edge keeps scrolling.)
        if matches!(app.page, Some(Page::Terminal)) && app.terms.drag_on(Instant::now()) {
            app.dirty = true;
        }
        if a.snapshot.is_some() {
            // Snapshots wait for the engine's handshake, so the header shows real data, and with
            // --send for the turn to end or stop on a question.
            let ready = app.panes.iter().all(|p| (p.s.settled() && !p.status_line_pending() && p.first_prompt.is_none() && !p.s.busy && !p.jobs_running()) || !p.s.alive)
                && !matches!(&app.page, Some(Page::Launcher(l)) if !l.settled())
                && !matches!(&app.page, Some(Page::Settings(st)) if st.animating())
                && !matches!(&app.page, Some(Page::Git(g)) if g.loading())
                && !(!matches!(app.side, Side::Closed) && app.running.borrow().live_loading());
            if ready
                && sent.is_none()
                && let Some(t) = &a.send
            {
                // As if typed and entered, so Crud-Code's own commands run too.
                app.panes[0].paste_text(t);
                let fx = app.panes[0].key(Key::Enter, keys::Mods::default());
                app.effects(fx, 0);
                sent = Some(Instant::now());
            }
            let now_please = sent.is_some_and(|t| snap_after.is_some_and(|d| t.elapsed() >= d));
            let done = a.send.is_none() || sent.is_some() && app.panes.iter().all(|p| (!p.animating() || p.s.perm.is_some() || p.handoff.is_some()) && !p.s.working());
            // After --type, give what it started (an answer sent, a menu) a moment to land.
            let typed_settled = typed_at.is_none_or(|t| t.elapsed() > Duration::from_millis(600));
            let done = done && typed_settled;
            if ready && done && !terminal_shown {
                terminal_shown = true;
                match std::env::var("CRUD_TERMINAL").as_deref() {
                    Ok("tab") => app.tab_terminal(app.current),
                    // Yours in your home folder, with the tab open (the sidebar's row for them).
                    Ok("home") => {
                        app.home_terminal();
                        app.page = None;
                    }
                    _ => app.toggle_terminal(),
                }
                typed_at = Some(Instant::now());
                continue;
            }
            if ready
                && done
                && let Some(all) = a.type_.take()
            {
                // \x1e separates stages: each is typed into whatever is in front once things settle.
                let t = match all.split_once('\x1e') {
                    Some((t, rest)) => {
                        a.type_ = Some(rest.to_string());
                        t.to_string()
                    }
                    None => all,
                };
                typed_at = Some(Instant::now());
                // As if typed: a newline is Enter; another control character is Ctrl+ its letter
                // (\x07: Ctrl+G, \x14: Ctrl+T), but \t is Tab, \x1d Ctrl+Tab and \x1f Ctrl+/; \x1b then a
                // character is Alt+ it (\x1b1: Alt+1); all of it through the window, as real keys go.
                let mut run = String::new();
                let mut alt = false;
                for c in t.chars().chain(std::iter::once('\0')) {
                    let key = match c {
                        '\x1b' => {
                            alt = true;
                            None
                        }
                        c if std::mem::take(&mut alt) => Some((Key::Char(c), keys::Mods { alt: true, ..keys::Mods::default() })),
                        '\n' => Some((Key::Enter, keys::Mods::default())),
                        '\t' => Some((Key::Tab, keys::Mods::default())),
                        '\x1d' => Some((Key::Tab, keys::Mods { ctrl: true, ..keys::Mods::default() })),
                        '\x1f' => Some((Key::Char('/'), keys::Mods { ctrl: true, ..keys::Mods::default() })),
                        '\x01'..='\x1a' => Some((Key::Char((b'a' + c as u8 - 1) as char), keys::Mods { ctrl: true, ..keys::Mods::default() })),
                        '\0' => None,
                        _ => {
                            run.push(c);
                            continue;
                        }
                    };
                    if !run.is_empty() {
                        app.input(Input::Text(std::mem::take(&mut run)), &mut window);
                    }
                    if let Some((k, m)) = key {
                        app.input(Input::Key(k, m), &mut window);
                    }
                }
                continue;
            }
            if !(ready && done) && !now_please && Instant::now() < snap_deadline {
                // Nothing is drawn until then: wait on events rather than spin.
                app.dirty = false;
                continue;
            }
            // CRUD_BROWSE=<folder>: the last files shown go there; CRUD_BROWSE_SCROLL=<px>: along;
            // CRUD_MOUSE=<x,y>: the pointer there.
            if let Some(p) = app.panes.get_mut(app.current)
                && let Some(b) = p.blocks_mut().iter_mut().rev().find(|b| b.browse.is_some())
            {
                if let Some(dir) = std::env::var_os("CRUD_BROWSE").map(PathBuf::from)
                    && b.browse.as_ref().is_some_and(|x| !x.whole || x.dir.as_deref() != Some(dir.as_path()))
                {
                    browse::go(b, &dir);
                }
                if let Some(px) = std::env::var("CRUD_BROWSE_SCROLL").ok().and_then(|v| v.parse::<f32>().ok())
                    && let Some(br) = b.browse.as_mut()
                {
                    br.scroll = px;
                }
            }
            if let Some((x, y)) = std::env::var("CRUD_MOUSE").ok().and_then(|v| v.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))) {
                app.mouse = (x, y);
            }
            // CRUD_VIEW=<file>[:line]: that file to look at; CRUD_VIEW_EDIT=1: being edited.
            if let Some(v) = std::env::var("CRUD_VIEW").ok().filter(|_| app.page.is_none()) {
                let (p, n) = match v.rsplit_once(':') {
                    Some((p, n)) if n.parse::<u32>().is_ok() => (p.to_string(), n.parse().ok()),
                    _ => (v, None),
                };
                app.view_file(app.current, std::path::Path::new(&p), n, false);
                if std::env::var_os("CRUD_VIEW_EDIT").is_some()
                    && let Some(Page::File(f, _)) = app.page.as_mut()
                {
                    f.key(keys::Key::Char('e'), keys::Mods { ctrl: true, ..Default::default() });
                }
                // CRUD_VIEW_FIND=<text>: found (CRUD_VIEW_REPLACE=<text>: to be replaced by it);
                // CRUD_VIEW_LINE=1: going to a line.
                if let Some(Page::File(f, _)) = app.page.as_mut() {
                    let ctrl = keys::Mods { ctrl: true, ..Default::default() };
                    if let Ok(what) = std::env::var("CRUD_VIEW_FIND") {
                        f.key(keys::Key::Char('f'), ctrl);
                        f.text_input(&what);
                        if let Ok(with) = std::env::var("CRUD_VIEW_REPLACE") {
                            f.key(keys::Key::Char('h'), ctrl);
                            f.text_input(&with);
                        }
                    }
                    if std::env::var_os("CRUD_VIEW_LINE").is_some() {
                        f.key(keys::Key::Char('g'), ctrl);
                        f.text_input("12");
                    }
                }
            }
            // CRUD_GIT=<folder>: its git page (CRUD_GIT_CHANGES=1: the changes not committed first);
            // CRUD_GIT_DOWN=<n>: the nth commit down chosen; CRUD_GIT_SCROLL=<px>: its changes along.
            if let Some(dir) = std::env::var_os("CRUD_GIT").map(PathBuf::from).filter(|_| app.page.is_none()) {
                app.open_git(app.current, Some(dir), std::env::var_os("CRUD_GIT_CHANGES").is_some());
                continue;
            }
            if let Some(Page::Git(g)) = app.page.as_mut() {
                if let Some(n) = std::env::var("CRUD_GIT_DOWN").ok().and_then(|v| v.parse::<i32>().ok())
                    && g.sel == gitview::Sel::Commit(0)
                    && !g.loading()
                {
                    for _ in 0..n {
                        g.key(keys::Key::Down, keys::Mods::default());
                    }
                    continue;
                }
                if std::env::var_os("CRUD_GIT_MESSAGE").is_some() {
                    g.show_messages();
                }
                if let Some(px) = std::env::var("CRUD_GIT_SCROLL").ok().and_then(|v| v.parse::<f32>().ok()) {
                    g.scroll_to(px);
                }
            }
            // CRUD_PICTURE=<n>: the tab's nth picture from its end shown whole (1: the last).
            if let Some(k) = std::env::var("CRUD_PICTURE").ok().and_then(|v| v.parse::<usize>().ok()).filter(|k| *k > 0)
                && app.viewer.is_none()
                && let Some((b, n)) = app.panes.get(app.current).and_then(|p| p.pictures().iter().rev().nth(k - 1).map(|q| (q.2, q.3)))
            {
                app.show_picture(app.current, b, n, false);
            }
            // CRUD_SELECT=<n>: the last n rows of the conversation selected, as a drag would.
            if let Some(n) = std::env::var("CRUD_SELECT").ok().and_then(|v| v.parse().ok())
                && let Some(p) = app.panes.get_mut(app.current)
            {
                p.select_tail = Some(n);
            }
            app.dirty = true;
        }
        if std::mem::take(&mut app.reshadow) && _shadow.is_some() {
            _shadow = None;
            _shadow = shadow::attach(&window, chrome::WINDOW_RADIUS as i32);
        }
        if !app.dirty || app.quit || app.hidden {
            continue;
        }
        app.dirty = false;
        // A colour being picked in Settings: the window shows it as it's picked.
        let picking = match &app.page {
            Some(Page::Settings(st)) => st.picking(),
            _ => None,
        };
        if picking != app.colour_preview {
            app.colour_preview = picking;
            app.retheme = true;
        }
        if std::mem::take(&mut app.retheme) {
            let previewed = app.colour_preview.map(|(p, c)| app.cfg.with_colour(p, c));
            (palette, grid_theme, raw_theme) = themed(&app.theme, app.opacity_preview.or(app.cfg.opacity), previewed.as_ref().unwrap_or(&app.cfg));
            // Tool headers change shape with the stock look: lay everything out again.
            for p in &mut app.panes {
                p.relayout();
            }
        }
        let (pw, ph) = window.size_in_pixels();
        if a.snapshot.is_some() {
            r.offscreen(pw, ph);
        }
        let now = Instant::now();
        // The working line's colour as it's drawn (through the theme), for the tabs' dots; and
        // which tabs have a terminal open (their account's, in their folder).
        let hues: Vec<Option<u32>> = app.panes.iter_mut().map(|p| p.working_hue(now).map(|c| grid_theme.map.fg(c))).collect();
        let live: Vec<bool> = app.panes.iter().map(|p| app.terms.has(Some(p.id))).collect();
        let tabs: Vec<Tab> = app
            .panes
            .iter()
            .enumerate()
            .map(|(i, p)| Tab {
                title: p.s.title(),
                account: p.s.account.name.clone(),
                work: p.s.account.is_work(),
                scratch: p.s.scratch && !p.s.kept,
                named: app.cfg.colour_shared(&p.s.account),
                attention: p.s.attention,
                activity: p.activity(i == app.current),
                hue: hues[i],
                terminal: live[i],
                hosted: p.s.hosted.map(|local| !local),
            })
            .collect();
        // The window's title follows the tab (task switchers, docks).
        let want = match (tabs.get(app.current), app.terms.shown()) {
            (_, Some(t)) if matches!(app.page, Some(Page::Terminal)) => format!("{} · {}{} — Crud-Code", t.account.name, t.label(), if t.sandboxed { " (sandboxed)" } else { "" }),
            (Some(t), _) if app.page.is_none() => format!("{} · {} — Crud-Code", t.account, t.title),
            _ => "Crud-Code".to_string(),
        };
        // (Lit for yours; a tab's light their tab's own button.)
        app.chrome.terminal = matches!(app.page, Some(Page::Terminal)) && app.terms.group.is_none();
        app.chrome.terminals_open = app.terms.has(None);
        app.terms.standard = app.cfg.terminal_standard();
        if want != window.title() {
            let _ = window.set_title(&want);
        }
        app.chrome.tick(now, app.scale);
        let (cx, cw, side_w) = app.content_span(pw as f32);
        app.side_w = side_w;
        let side_tabs: Vec<sidebar::TabInfo> = if side_w > 0.0 {
            app.panes
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    // Another computer's tab: under that computer.
                    let remote = p.s.link().filter(|l| !l.local()).and_then(|l| app.hosts.iter().position(|h| Arc::ptr_eq(h, &l.remote)).map(|h| (h, l.tab)));
                    let mut info = sidebar::TabInfo { hue: hues[i], terminal: live[i], remote, ..p.sidebar_info(i == app.current) };
                    if remote.is_some() {
                        // (Under its computer's name already.)
                        info.title = p.s.own_title();
                    }
                    info
                })
                .collect()
        } else {
            Vec::new()
        };
        let side_hosts = if side_w > 0.0 { app.side_hosts() } else { Vec::new() };
        app.fonts.catch_up();
        loop {
            r.begin(pw, ph);
            // The scrollbars this frame, to take hold of (and the grid's, lit from the last).
            let (chat, shell) = (app.lit(scroll::BarId::Chat), app.lit(scroll::BarId::Shell));
            app.bars.clear();
            app.chrome.draw(&mut r, &mut app.fonts, &palette, pw as f32, ph as f32, app.scale, UI_PT / app.zoom, app.maximized, &tabs, app.current, side_w);
            let cs = app.cs();
            let (gx, gy, rows, cols) = layout(cx, cw, ph as f32, app.bar_h(), cs, &app.fonts.m);
            app.grid_at = (gx, gy);
            grid.resize(rows, cols);
            // Crud-Code's own pages are drawn desktop-style (desk.rs); the conversation is the grid.
            let bar_h = (chrome::BAR_H * app.scale).round() + app.scale.max(1.0).round();
            let area = desk::Rect::new(cx, bar_h, cw, ph as f32 - bar_h);
            let mut ops: Vec<desk::Op> = Vec::new();
            // The keys sheet: a page of its own, over whatever is open (its search in the bar).
            let keys_bar = app.chrome.free_span().map(|(a, b)| desk::Rect::new(a, 0.0, b - a, (chrome::BAR_H * app.scale).round()));
            match app.page.as_mut() {
                _ if app.keys.is_some() => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    if let Some(k) = app.keys.as_mut() {
                        k.draw(&mut d, area, keys_bar);
                    }
                    (ops, app.bars) = (d.ops, d.bars);
                }
                _ if app.viewer.is_some() => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    if let Some(v) = app.viewer.as_mut() {
                        let size = v.current().and_then(|p| app.pics.size(p.key));
                        v.draw(&mut d, area, size);
                    }
                    (ops, app.bars) = (d.ops, d.bars);
                }
                Some(Page::Settings(st)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    st.draw(&mut d, area, now, &grid_theme.map);
                    (ops, app.bars) = (d.ops, d.bars);
                }
                Some(Page::Launcher(l)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    l.draw(&mut d, area, now);
                    (ops, app.bars) = (d.ops, d.bars);
                }
                Some(Page::Git(g)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    g.draw(&mut d, area, &grid_theme.map);
                    (ops, app.bars) = (d.ops, d.bars);
                }
                Some(Page::Terminal) => {
                    grid.erase();
                    let cell = (app.fonts.m.cw as f32, app.fonts.m.ch as f32);
                    let t = if app.terms.standard { &raw_theme } else { &grid_theme };
                    app.terms.bar_lit = shell;
                    app.terms.draw(&mut grid, (gx, gy), cell, (t.fg, palette.background), app.focused);
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    app.terms.draw_strip(&mut d, desk::Rect::new(gx, gy, cols as f32 * cell.0, terminal::STRIP as f32 * cell.1));
                    (ops, app.bars) = (d.ops, d.bars);
                }
                Some(Page::File(f, _)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                    let (mx, my, foot_h) = (d.u(28.0), d.u(18.0), d.u(46.0));
                    d.fill(desk::Rect::new(area.x, area.b() - foot_h, area.w, d.u(1.0).max(1.0)), 0.0, d.look.sep);
                    f.draw(&mut d, desk::Rect::new(area.x + mx, area.y + my, area.w - 2.0 * mx, area.h - my), now, &grid_theme.map);
                    (ops, app.bars) = (d.ops, d.bars);
                }
                None => match app.panes.get_mut(app.current) {
                    Some(p) => {
                        p.keys_elsewhere = app.sidebar.focused && side_w > 0.0;
                        p.bar_lit = chat;
                        p.draw(&mut grid, now);
                    }
                    None => grid.erase(),
                },
            }
            // The sidebar, in its strip of tinted glass.
            if side_w > 0.0 {
                let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                let current = if app.page.is_none() && app.keys.is_none() && app.viewer.is_none() { app.current } else { usize::MAX };
                app.sidebar.draw(&mut d, desk::Rect::new(0.0, bar_h, side_w, ph as f32 - bar_h), &app.cfg, &app.running.borrow(), &side_tabs, &side_hosts, current);
                ops.extend(d.ops);
                app.bars.extend(d.bars);
            }
            // The terminals' standard colours are drawn as they are.
            let shown = if matches!(app.page, Some(Page::Terminal)) && app.terms.standard { &raw_theme } else { &grid_theme };
            // What's between two rows of its scrolling goes under the grid, cut off at its edges.
            let cell = (app.fonts.m.cw as f32, app.fonts.m.ch as f32);
            let front = app.front();
            let (sheet, bar) = match front {
                Front::Chat => app.panes.get(app.current).map_or((None, None), |p| (p.sheet(), p.bar())),
                Front::Shell => (app.terms.sheet(), app.terms.bar),
                Front::Other => (None, None),
            };
            if let Some((under, shift, (y0, y1))) = sheet {
                r.clip(Some([cx, gy + y0 as f32 * cell.1, cx + cw, gy + y1 as f32 * cell.1]));
                r.grid(under, &mut app.fonts, gx, gy - (shift * cell.1).round(), shown);
                r.clip(None);
            }
            app.bars.extend(bar.map(|b| b.scaled((gx, gy), cell)));
            r.grid(&grid, &mut app.fonts, gx, gy, shown);
            desk::play(&ops, &mut r, &mut app.fonts);
            // Pictures: the one shown whole, or the tab's over the rows kept for them.
            app.pic_hits.clear();
            app.browse_hits.clear();
            app.panel_hits.clear();
            app.strips.clear();
            app.refit = false;
            if app.keys.is_none() {
                let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                if let Some(v) = &app.viewer {
                    v.draw_pic(&mut r, &mut d, &mut app.pics);
                } else if app.page.is_none()
                    && let Some(p) = app.panes.get_mut(app.current)
                {
                    let bands = p.bands().to_vec();
                    // (Drawn with their rows.)
                    let gy = gy - p.sheet().map_or(0.0, |s| (s.1 * cell.1).round());
                    app.pic_hits = pics::draw_bands(&mut r, &mut d, &mut app.pics, &bands, p.blocks(), (gx, gy), cell);
                    (app.browse_hits, app.strips) = browse::draw(&mut r, &mut d, &mut app.pics, &bands, p.blocks_mut(), (gx, gy), cell, app.mouse);
                    (app.panel_hits, app.refit) = panel::draw(&mut r, &mut d, &bands, p.blocks(), (gx, gy), cell, app.mouse, panel::zoom(app.font_pt));
                    // A panel needs other rows than it was given: laid out again, drawn again.
                    app.dirty |= app.refit;
                }
                let ops = d.ops;
                app.bars.extend(d.bars);
                desk::play(&ops, &mut r, &mut app.fonts);
            }
            // Closing something, asked: the tab slid out, over everything (back in: gone).
            if app.close_ask.as_ref().is_some_and(closing::Ask::gone) {
                app.close_ask = None;
            }
            if app.close_ask.is_some() {
                let anchor = app.close_anchor();
                let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), cs).with(app.hand);
                if let Some(a) = app.close_ask.as_mut() {
                    a.draw(&mut d, anchor, desk::Rect::new(0.0, bar_h, pw as f32, ph as f32 - bar_h));
                }
                let ops = d.ops;
                desk::play(&ops, &mut r, &mut app.fonts);
            }
            if !app.fonts.overflowed {
                break;
            }
            app.fonts.overflowed = false;
        }
        let ending = resize_run.is_some().then(Instant::now);
        r.end(&mut app.fonts);
        if let (Some(run), Some(at)) = (&mut resize_run, ending) {
            run.drawn(at, window.size_in_pixels().0);
        }
        if let Ok(mut g) = geom.lock() {
            // The bar's clickable things (and the keys sheet's search box there) don't move the window.
            let mut controls = app.chrome.controls();
            if let Some(f) = app.keys.as_ref().and_then(|k| k.bar_field()) {
                controls.push(chrome::Rect { x0: f.x, y0: f.y, x1: f.r(), y1: f.b() });
            }
            // (A tab sliding out to ask about closing: its buttons are there.)
            if let Some(f) = app.close_ask.as_ref().and_then(closing::Ask::card) {
                controls.push(chrome::Rect { x0: f.x, y0: f.y, x1: f.r(), y1: f.b() });
            }
            *g = HitGeom { w: pw as f32, h: ph as f32, bar_h: (chrome::BAR_H * app.scale).round(), controls, density: app.density, scale: app.scale, maximized: app.maximized };
        }
        // A snapshot waits for the pictures it shows, for the bar to settle, for a command to
        // reach its terminal and for a diagram's links.
        if a.snapshot.is_some() && (!app.pics.idle() || app.chrome.animating() || app.refit || app.terms.waiting() || diagram::routing()) && Instant::now() < snap_deadline {
            continue;
        }
        // CRUD_CLICK=<x,y>: a click there once it's drawn (what's to click is known then), then
        // drawn again. <x,y>x2,y2>: pressed there and dragged to x2,y2, still held. Steps
        // separated by ; are taken a frame apart; wait:<ms> lets that long go by;
        // wheel:<x,y,lines> turns the wheel there (up, or down if less than none);
        // swipe:<x,y,lines,n> is a touchpad's flick there, n movements of that much, 8 ms apart;
        // hover:<x,y> the pointer there; type:<text> types it, enter presses Enter, paste Ctrl+V,
        // and ctrl:<key> Ctrl and that key.
        if let Some(v) = clicks.pop() {
            if let Some(c) = v.trim().strip_prefix("ctrl:").and_then(|k| k.chars().next()) {
                app.input(Input::Key(Key::Char(c), keys::Mods { ctrl: true, ..keys::Mods::default() }), &mut window);
                app.dirty = true;
                continue;
            }
            if let Some(t) = v.strip_prefix("type:") {
                app.input(Input::Text(t.to_string()), &mut window);
                app.dirty = true;
                continue;
            }
            if v.trim() == "enter" {
                app.input(Input::Key(Key::Enter, keys::Mods::default()), &mut window);
                app.dirty = true;
                continue;
            }
            if v.trim() == "paste" {
                app.input(Input::Key(Key::Char('v'), keys::Mods { ctrl: true, ..keys::Mods::default() }), &mut window);
                app.dirty = true;
                continue;
            }
            if let Some(ms) = v.trim().strip_prefix("wait:").and_then(|m| m.parse().ok()) {
                std::thread::sleep(Duration::from_millis(ms));
                app.pump_engines(&mut window);
                app.dirty = true;
                continue;
            }
            let after = |what: &str| v.trim().strip_prefix(what).and_then(|w| w.split(',').map(|n| n.trim().parse::<f32>().ok()).collect::<Option<Vec<f32>>>());
            if let Some(&[x, y]) = after("hover:").as_deref() {
                app.input(Input::Motion { x, y, held: false }, &mut window);
                continue;
            }
            if let Some(&[x, y, lines]) = after("wheel:").as_deref() {
                app.input(Input::Motion { x, y, held: false }, &mut window);
                app.input(Input::Wheel { lines, across: 0.0, x, y, at: 0, touchpad: false }, &mut window);
                app.dirty = true;
                continue;
            }
            if let Some(&[x, y, lines, n]) = after("swipe:").as_deref() {
                app.input(Input::Motion { x, y, held: false }, &mut window);
                for k in 0..n as u64 {
                    app.input(Input::Wheel { lines, across: 0.0, x, y, at: k * 8_000_000, touchpad: true }, &mut window);
                }
                continue;
            }
            let point = |p: &str| p.split_once(',').and_then(|(x, y)| Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?)));
            let (from, to) = match v.split_once('>') {
                Some((a, b)) => (point(a), point(b)),
                None => (point(&v), None),
            };
            if let Some((x, y)) = from {
                app.input(Input::Motion { x, y, held: false }, &mut window);
                app.input(Input::Press { x, y, button: 1, clicks: 1, mods: keys::Mods::default() }, &mut window);
                match to {
                    Some((x2, y2)) => {
                        for k in 1..=12 {
                            let t = k as f32 / 12.0;
                            app.input(Input::Motion { x: x + (x2 - x) * t, y: y + (y2 - y) * t, held: true }, &mut window);
                        }
                    }
                    None => app.input(Input::Release { x, y, button: 1 }, &mut window),
                }
            }
            continue;
        }
        if let Some(path) = &a.snapshot {
            let (w, h, px) = r.read_pixels();
            write_png(path, w, h, &px);
            eprintln!("crud-code: wrote {path} ({w}x{h}, cell {}x{})", app.fonts.m.cw, app.fonts.m.ch);
            app.quit_scratch();
            pics::forget_spilled();
            return;
        }
        r.present(&window);
        if let Some(run) = &mut resize_run {
            app.quit |= run.next(&mut window);
            app.dirty = true;
        }
    }
    app.quit_scratch();
    pics::forget_spilled();
}

/// What the config says about a tab's engine: the handoff tool, and its sandbox.
/// /add-dir in tab `s` (on the computer it runs on): the folder checked and added, the engine
/// started again. What to say, and whether it's an error.
fn add_dir_to(cfg: &config::Config, s: &mut Session, arg: &str) -> (bool, String) {
    let raw = config::expand(arg);
    let raw = if raw.is_absolute() { raw } else { s.cwd.join(raw) };
    let path = match std::fs::canonicalize(&raw) {
        Ok(d) if d.is_dir() => d,
        Ok(_) => return (true, format!("{} isn't a folder", config::tilde(&raw))),
        Err(e) => return (true, format!("can't add {}: {e}", config::tilde(&raw))),
    };
    let shown = config::tilde(&path);
    if path.starts_with(&s.cwd) || s.opts.add_dirs.iter().any(|d| path.starts_with(d)) {
        return (false, format!("Claude can already work in {shown}."));
    }
    if let Err(why) = sandbox::may_add(cfg, &s.account, &path) {
        return (true, why);
    }
    if s.busy {
        return (false, "Claude is still working. /add-dir again once it's done (or after Esc): adding a folder restarts the engine.".into());
    }
    s.opts.add_dirs.push(path.to_string_lossy().into_owned());
    prepare(s, cfg);
    s.restart();
    (false, format!("✦ Claude can now read and edit {shown} too, in this tab and terminals opened from it (it's forgotten when the tab closes)."))
}

/// A sandbox's ask let through: its link opened in your browser.
fn door_let(a: door::Asked) {
    if let door::What::Link(url) = &a.what {
        platform::open(std::ffi::OsStr::new(url));
    }
    let _ = a.reply.send(true);
}

/// A door ask's question, what's shown with it, and its options (`tab`: a tab's, else a
/// terminal's).
fn door_prompt(a: &door::Asked) -> (String, String, Vec<String>) {
    let opts = |yes: &str| vec![yes.to_string(), "Always".into(), "No".into()];
    match &a.what {
        // (The link itself under it, on one line: ui.rs.)
        door::What::Link(url) => (format!("▌ Open {}?", door::link_host(url)), url.clone(), opts("Open")),
        door::What::Window => ("▌ Allow windows?".into(), String::new(), opts("Allow")),
        // Every time: never saved.
        door::What::Root { argv, .. } => ("▌ Run as root?".into(), door::What::command(argv), vec!["Run".into(), "No".into()]),
    }
}

fn prepare(s: &mut Session, cfg: &config::Config) {
    // A tab opened in one of Claude Code's worktrees knows it (its header says how it stands).
    if s.worktree.is_none() && s.cwd.to_string_lossy().contains("/.claude/worktrees/") {
        s.worktree = worktree::detect(&s.cwd);
    }
    s.handoff_tool = !s.account.is_work() && handoff::available(cfg);
    s.scratch_tool = true;
    s.tab_tool = true;
    s.about_tool = true;
    s.suggestions = cfg.prompt_suggestions;
    s.session_names = cfg.session_names;
    s.agent_views = cfg.agent_views;
    s.usage = cfg.usage_settings();
    s.extra_ok = cfg.extra_usage_ok(&s.account.name);
    s.set_tools_off(&cfg.tools_off);
    s.sandbox = sandbox::policy(cfg, &s.account, &s.cwd, &s.opts.add_dirs);
    // An allowlist's way out (links, windows), kept for the tab's life.
    let sb = cfg.sandbox_for(&s.account);
    if s.sandbox.as_ref().is_some_and(|p| p.kind == sandbox::Kind::Allow) {
        match &mut s.door {
            Some(d) => d.set_windows(sb.windows),
            None => s.door = door::Door::new(&s.account.name, sb.windows),
        }
    }
    // Work engines use their own GitHub CLI login (and so git's gh credential helper does too),
    // never the one in your keyring; so does any engine sandboxed to its own folders (the keyring
    // is out of its reach).
    let own = sb.mode == config::SandboxMode::OwnFolders;
    if (s.account.is_work() || own) && !s.opts.env.iter().any(|(k, _)| k == "GH_CONFIG_DIR") {
        s.opts.env.push(("GH_CONFIG_DIR".into(), s.account.gh_dir().to_string_lossy().into_owned()));
    }
    s.blocked = (s.sandbox.is_some() && !sandbox::available()).then(|| {
        format!("this {} tab should run sandboxed, but bubblewrap (bwrap) isn't installed. Install it, or turn its sandbox off in Settings › Sandbox & handoffs, then Ctrl+Shift+R.", s.account.name)
    });
}

/// A host's answer to a request made on a thread.
enum HostDone {
    /// A tab started on host `host` (its address; None: this computer's): opened here.
    Started {
        host: Option<String>,
        tab: u64,
        /// What the host said of it (its account, folder, a scratch chat…).
        info: serde_json::Value,
        /// A branch from before a prompt: what came before it, the prompt, and the tab it's of.
        branch: Option<(Vec<session::Block>, String, String)>,
    },
    /// Another computer's settings.json for tab `pane`'s editor (at `key`), read there; saved
    /// there through `place`.
    Edit {
        pane: u64,
        key: &'static str,
        got: Result<(PathBuf, Option<String>), String>,
        place: place::Place,
    },
    /// A host's word for the tab you're on (a tab ended there kept its worktree).
    Note(String),
    /// A host's answer for tab `pane` to show (`dirs`: its /add-dir folders there now).
    Said {
        pane: u64,
        error: bool,
        note: String,
        dirs: Option<serde_json::Value>,
    },
    /// A file of another computer's, read there for tab `pane` (to look at, at `line`).
    View {
        pane: u64,
        line: Option<u32>,
        got: Result<place::Read, String>,
    },
    /// A host tab's conversation before it was resumed there, read (in a file of its own here).
    History {
        host: Option<String>,
        tab: u64,
        blocks: Vec<session::Block>,
    },
    /// Where a branch of tab `from`'s session `id` from before a prompt starts (None: the prompt
    /// isn't saved; Some(None): it's the first), and what came before it.
    Branch {
        from: u64,
        account: config::Account,
        cwd: PathBuf,
        id: String,
        text: String,
        before: Option<Option<String>>,
        blocks: Vec<session::Block>,
    },
    /// The answer to tab `pane`'s host's question `ask` didn't get there (`error`): asked again.
    Unsent {
        pane: u64,
        ask: u64,
        error: String,
    },
    /// A host opened tab `tab` for a tab's handoff (what it is): opened here too (`front`: and
    /// shown; else behind).
    Behind {
        host: Option<String>,
        tab: u64,
        info: serde_json::Value,
        front: bool,
    },
    Failed(String),
}

/// A macro `/crud` is running (one at a time).
struct MacroRun {
    name: String,
    steps: Vec<macros::Step>,
    /// The next step.
    at: usize,
    args: Vec<String>,
    /// The tab its steps go to (a pane id).
    tab: u64,
    wait: MacroWait,
    /// This run's number (its run steps' tokens start with it).
    seq: u64,
}

/// What a macro waits for before its next step.
#[derive(PartialEq)]
enum MacroWait {
    No,
    /// A run step's end: its shell, its token.
    Run(u64, String),
    /// Claude's reply in the tab.
    Reply,
}

struct App {
    quit: bool,
    /// The hosts this window knows (crate::host): this computer's first, then the config's
    /// other computers.
    hosts: Vec<Arc<host::Remote>>,
    /// What host requests made on threads came back with.
    host_tx: std::sync::mpsc::Sender<HostDone>,
    host_rx: std::sync::mpsc::Receiver<HostDone>,
    /// Tabs to move onto this computer's host (true) or back (false) once their turn ends.
    moving: Vec<(u64, bool)>,
    /// Sessions running elsewhere here, opened in a tab from the sidebar (followed live while
    /// they run there): their tabs (clicked again, that tab).
    copied: std::collections::HashMap<String, u64>,
    /// How other computers reach this one, and when that was looked at (while Settings › Hosts
    /// is open).
    here: (Option<Instant>, host::Here),
    /// This computer's routes when last looked at (every 2 s while another computer isn't
    /// connected): another network means trying it again now.
    routes: (Option<Instant>, String),
    /// The window closed with tabs still working (`keep_running`): it's hidden, they carry on, and
    /// Crud-Code started again shows it.
    hidden: bool,
    /// The window just came back: KWin's shadow goes on again.
    reshadow: bool,
    dirty: bool,
    panes: Vec<Pane>,
    current: usize,
    chrome: Chrome,
    maximized: bool,
    focused: bool,
    /// The display's scale: the title bar's. Everything below it is drawn at `cs()`.
    scale: f32,
    /// Settings › Appearance › Zoom, as a factor.
    zoom: f32,
    density: f32,
    fonts: Fonts,
    font: String,
    font_pt: f32,
    cfg: Config,
    bin: String,
    waker: engine::Waker,
    /// Where the grid's top-left cell is, in window pixels (for the mouse).
    grid_at: (f32, f32),
    clipboard: sdl3::clipboard::ClipboardUtil,
    pointer: Option<ui::Pointer>,
    /// The live system cursor (SDL needs it kept).
    cursor: Option<sdl3::mouse::Cursor>,
    /// A full-window page over the tabs.
    page: Option<Page>,
    /// Note opened folders in the launcher's recents (not for snapshot test runs).
    record: bool,
    /// Reopening the tabs at start: the switch, and the tabs as last kept.
    reopen: reopen::State,
    /// The terminals (shown as Page::Terminal).
    terms: terminal::Terminals,
    /// What sandboxes ask through their doors (door.rs), and those waiting on you (with their
    /// ids, as their prompts know them).
    door_rx: std::sync::mpsc::Receiver<door::Asked>,
    door_asks: Vec<(u64, door::Asked)>,
    door_next: u64,
    /// A close that was asked about (a program running in a terminal), and when: the same close
    /// again soon goes ahead.
    closing: Option<(Armed, Instant)>,
    /// Closing a tab or a terminal, asked first: the card under it.
    close_ask: Option<closing::Ask>,
    /// Notifications clicked (on their threads): the tab, and the token to come forward with.
    clicked: Clicked,
    /// The sleep lock, held while a tab is working.
    awake: platform::Awake,
    /// The sessions running on this computer outside the tabs, shared with the Sessions page.
    running: running::Shared,
    /// What later starts of Crud-Code handed over (see instance.rs).
    instance_rx: Option<std::sync::mpsc::Receiver<instance::Request>>,
    handoffs: handoff::Handoffs,
    macro_run: Option<MacroRun>,
    macro_seq: u64,
    /// Each macro's terminal in a tab ((name, tab) → shell), kept for its next run.
    macro_shells: std::collections::HashMap<(String, u64), u64>,
    /// ask_tab calls waiting for the host's tab they name, opened here for them, to catch up:
    /// (the tab that asked, the call, the tab opened, when).
    held_asks: Vec<(u64, session::McpCall, u64, Instant)>,
    /// When each account's plan usage (on each computer) was last asked for while idle.
    usage_asked: std::collections::HashMap<(Option<String>, String), Instant>,
    /// The wheel's leftover fraction of a step.
    wheel_acc: f32,
    /// The theme, whether the command line fixed it, and that it changed (the loop re-dresses).
    theme: String,
    theme_fixed: bool,
    /// The command line set the font size (the settings page doesn't change it then).
    font_fixed: bool,
    retheme: bool,
    /// The opacity slider is being dragged: the window shows this until it's let go.
    opacity_preview: Option<u8>,
    /// A colour being picked in Settings, shown until it's kept or let go.
    colour_preview: Option<(config::Pick, u32)>,
    /// Tab ids, least recently shown first (handoffs go to the work tab used last).
    mru: Vec<u64>,
    /// A tab held by the mouse (dragging it reorders the tabs).
    tab_drag: Option<TabDrag>,
    /// A tab's row held in the sidebar (dragging it up or down reorders the tabs).
    side_tab_drag: Option<TabDrag>,
    /// The sidebar, where it's at, its width as shown last frame (0: not shown), and its edge
    /// being dragged.
    sidebar: sidebar::Sidebar,
    side: Side,
    side_w: f32,
    side_drag: bool,
    /// Crud-Code resized its window and the pointer hasn't moved since: where it is in the window
    /// isn't known (the desktop may have moved the window under it, and Wayland says nothing
    /// until it moves), so a click then could land on what used to be there.
    pointer_unsure: bool,
    /// The sheet of every key (F1), over whatever is open.
    keys: Option<keymap::Keys>,
    /// Pictures being read and decoded; where the tab's were drawn (to click); one shown whole.
    pics: pics::Pics,
    pic_hits: Vec<pics::Hit>,
    viewer: Option<pics::Viewer>,
    /// Files shown to browse: what's to click in them, where their strips are; where the
    /// pointer is (to light what's under it).
    browse_hits: Vec<browse::Hit>,
    /// Display tools' panels: what's to click in them (Stop, …).
    panel_hits: Vec<panel::Hit>,
    /// A panel found it needs other rows than it was given (a snapshot waits for it to settle).
    refit: bool,
    strips: Vec<browse::Strip>,
    mouse: (f32, f32),
    /// The scrollbars as last drawn (the last one there is on top), the pointer as they see it,
    /// and how far down the thumb the one held is held.
    bars: Vec<scroll::Bar>,
    hand: scroll::Hand,
    grab: f32,
    /// A touchpad's scrolling, and what it's scrolling.
    glide: scroll::Glide,
    gliding: Option<Under>,
}

/// What a touchpad scrolls smoothly: a tab's conversation, or a terminal (their ids), from where
/// the pointer is.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Under {
    Chat(u64),
    Shell(u64, (f32, f32)),
}

impl Under {
    fn same(&self, o: &Under) -> bool {
        match (self, o) {
            (Under::Chat(a), Under::Chat(b)) => a == b,
            (Under::Shell(a, _), Under::Shell(b, _)) => a == b,
            _ => false,
        }
    }
}

/// What fills the window: the tab's conversation, the terminals, or something else.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Front {
    Chat,
    Shell,
    Other,
}

/// The sidebar: ☰ puts the tabs away, then it shows, the window grown by its width so the
/// conversation keeps its size. Hiding it, the window shrinks back, then the tabs come out.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Side {
    Closed,
    /// The tabs going into ☰.
    Opening,
    /// The window asked to grow by `want` pixels wide: the sidebar shows when it has.
    Growing {
        asked: Instant,
        want: f32,
    },
    /// Shown. `content`: the conversation's width, kept (None: the window couldn't grow, so the
    /// conversation makes room); `asked`: when the window was last asked to change for it.
    Open {
        content: Option<f32>,
        asked: Option<Instant>,
    },
    /// The window asked to shrink back to `content` pixels: the sidebar goes when it has.
    Shrinking {
        asked: Instant,
        content: f32,
    },
}

/// CRUD_RESIZE_RUN's frames: each one's time from being asked for a size to drawn, and the part
/// of it in drawing (Renderer::end: the GPU's image waited for, and handed over).
struct ResizeRun {
    left: usize,
    start: Instant,
    from: Option<(u32, u32)>,
    step: u32,
    asked: Option<Instant>,
    frames: Vec<(Duration, Duration)>,
    widths: std::collections::HashSet<u32>,
}

impl ResizeRun {
    fn new(frames: usize) -> ResizeRun {
        ResizeRun { left: frames, start: Instant::now(), from: None, step: 0, asked: None, frames: Vec::new(), widths: Default::default() }
    }

    fn drawn(&mut self, ending: Instant, width: u32) {
        if let Some(asked) = self.asked.take() {
            self.frames.push((asked.elapsed(), ending.elapsed()));
            self.widths.insert(width);
        }
    }

    /// The next size asked for; true when it's over (the times written out).
    fn next(&mut self, window: &mut sdl3::video::Window) -> bool {
        if self.start.elapsed() < Duration::from_secs(5) {
            return false;
        }
        let (w, h) = *self.from.get_or_insert(window.size());
        if self.left == 0 {
            let pick = |f: &dyn Fn(&(Duration, Duration)) -> Duration| {
                let mut v: Vec<f64> = self.frames.iter().map(|t| f(t).as_secs_f64() * 1e3).collect();
                v.sort_by(f64::total_cmp);
                let at = |q: f64| v.get(((v.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
                format!("median {:.1} ms, p90 {:.1}, max {:.1}", at(0.5), at(0.9), at(1.0))
            };
            let all: Duration = self.frames.iter().map(|t| t.0).sum();
            eprintln!(
                "crud-code: resized {} frames ({} widths) at {:.1} a second\n  frame: {}\n  drawing before the GPU: {}\n  the GPU's part: {}",
                self.frames.len(),
                self.widths.len(),
                self.frames.len() as f64 / all.as_secs_f64().max(1e-9),
                pick(&|t| t.0),
                pick(&|t| t.0.saturating_sub(t.1)),
                pick(&|t| t.1)
            );
            return true;
        }
        self.left -= 1;
        self.step += 1;
        let k = self.step % 100;
        let off = if k < 50 { k } else { 100 - k };
        let _ = window.set_size(w.saturating_sub(off * 6).max(400), h);
        self.asked = Some(Instant::now());
        false
    }
}

/// How long the window has to take a size Crud-Code asked for (else it's refused).
const RESIZE_WAIT: Duration = Duration::from_millis(500);

struct TabDrag {
    id: u64,
    /// Where the press was, and how far in from the tab's edge (its left in the bar, its top
    /// in the sidebar).
    press: f32,
    grab: f32,
    /// It has moved far enough to be a drag (not a click).
    live: bool,
}

enum Page {
    Settings(Box<settings::Settings>),
    Launcher(Box<launcher::Launcher>),
    /// A file to look at (and edit), opened from the tab with this id (where a quote goes).
    File(Box<fileedit::FileEditor>, u64),
    /// A repository's history.
    Git(Box<gitview::GitPage>),
    /// The terminals (their shells are in App::terms, running while it's away).
    Terminal,
}

impl App {
    fn handle(&mut self, ev: Event, window: &mut sdl3::video::Window, mods: sdl3::keyboard::Mod, pending: &AtomicBool) {
        match &ev {
            Event::Quit { .. } => self.quit = true,
            Event::User { .. } if ev.as_user_event_type::<Wake>().is_some() => {
                pending.store(false, Ordering::Release);
                self.pump_engines(window);
                return;
            }
            Event::DropFile { filename, .. } => {
                self.dropped(PathBuf::from(filename));
                return;
            }
            Event::DropText { filename, .. } => {
                if matches!(self.page, Some(Page::Terminal)) {
                    self.terms.paste(filename);
                    self.dirty = true;
                } else if self.page.is_none()
                    && let Some(p) = self.panes.get_mut(self.current)
                {
                    p.paste_text(filename);
                    self.dirty = true;
                }
                return;
            }
            Event::Window { win_event, .. } => {
                match win_event {
                    WindowEvent::CloseRequested => self.close_window(window),
                    WindowEvent::Maximized => self.maximized = true,
                    WindowEvent::Restored => self.maximized = false,
                    WindowEvent::FocusGained => {
                        self.focused = true;
                        if let Some(p) = self.panes.get_mut(self.current) {
                            p.s.attention = false;
                        }
                    }
                    WindowEvent::FocusLost => self.focused = false,
                    WindowEvent::MouseLeave => self.hand.at = (-1.0, -1.0),
                    WindowEvent::DisplayChanged(..) | WindowEvent::PixelSizeChanged(..) | WindowEvent::Resized(..) => {
                        let s = window.display_scale().max(0.5);
                        self.density = window.pixel_density().max(0.5);
                        if (s - self.scale).abs() > 1e-3 {
                            self.scale = s;
                            self.fonts = Fonts::new(&self.font, self.font_pt, UI_PT, s * self.zoom);
                        }
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            _ => {}
        }
        let Some(inp) = input::translate(&ev, self.density, mods) else { return };
        self.input(inp, window);
    }

    /// Input from the user (or a snapshot's --type): the window's own keys and the title bar
    /// first; then a page if one is open; then the tab.
    fn input(&mut self, inp: Input, window: &mut sdl3::video::Window) {
        self.dirty = true;
        // After resizing the window: until the pointer moves, a click isn't trusted.
        match inp {
            Input::Motion { .. } => self.pointer_unsure = false,
            Input::Press { .. } | Input::Release { .. } if self.pointer_unsure => return,
            _ => {}
        }
        if self.bar_input(&inp) {
            return;
        }
        // A key or a click stops what a touchpad left gliding (the click where it's seen to be).
        match inp {
            Input::Key(..) | Input::Text(_) => self.stop_glide(),
            Input::Press { .. } if self.glide.active() => {
                self.route(inp, window);
                self.stop_glide();
                return;
            }
            _ => {}
        }
        self.route(inp, window);
    }

    /// Input that isn't a scrollbar's, to what has it.
    fn route(&mut self, inp: Input, window: &mut sdl3::video::Window) {
        // Closing something, asked: it has the keyboard and the pointer until it's answered (put
        // away, it slides back in, and they go where they would).
        if let Some(ask) = self.close_ask.as_mut().filter(|a| !a.leaving()) {
            let out = match &inp {
                Input::Key(k, m) => ask.key(*k, *m),
                Input::Text(t) => ask.text(t),
                Input::Press { x, y, .. } => ask.press(*x, *y),
                Input::Motion { x, y, .. } => {
                    // Nothing under it is under the pointer (no tab's × left lit once it's put away).
                    (self.chrome.hover, self.sidebar.hover, self.terms.pointer) = (None, None, (-1.0, -1.0));
                    let over = ask.motion(*x, *y);
                    self.set_pointer(if over { ui::Pointer::Hand } else { ui::Pointer::Arrow });
                    closing::Out::Stay
                }
                Input::Release { .. } | Input::Wheel { .. } => closing::Out::Stay,
            };
            match out {
                closing::Out::Close => self.close_asked(),
                closing::Out::End => self.end_asked(),
                closing::Out::Cancel => {
                    if let Some(a) = self.close_ask.as_mut() {
                        a.retract();
                    }
                    self.set_pointer(ui::Pointer::Arrow);
                }
                closing::Out::Stay => {}
            }
            return;
        }
        // F1 or Ctrl+/: the sheet of every key, from anywhere.
        let terminal = matches!(self.page, Some(Page::Terminal));
        if let Input::Key(k, m) = &inp
            && keymap::Keys::is_toggle(*k, *m)
            && !terminal
        {
            self.keys = match self.keys {
                Some(_) => None,
                None => Some(keymap::Keys::new(self.place())),
            };
            return;
        }
        // Settings, or a click on the title bar, put it (or a picture shown whole) away first.
        if (self.keys.is_some() || self.viewer.is_some())
            && match &inp {
                Input::Key(Key::Char(','), m) => m.ctrl,
                Input::Press { x, y, .. } => self.chrome.hit(*x, *y).is_some(),
                _ => false,
            }
        {
            self.keys = None;
            self.viewer = None;
        }
        match &inp {
            // (In a terminal Ctrl+Q is the shell's; Ctrl+Shift+Q quits there.)
            Input::Key(Key::Char('q'), m) if m.ctrl && !terminal => {
                self.quit = true;
                return;
            }
            // Ctrl+Shift+`: the tab's own terminals (Shift makes it ~ on most keyboards).
            Input::Key(Key::Char('`' | '~'), m) if m.ctrl && m.shift => {
                if self.panes.is_empty() {
                    self.toggle_terminal();
                } else {
                    self.tab_terminal(self.current);
                }
                return;
            }
            Input::Key(Key::Char('`'), m) if m.ctrl => {
                self.toggle_terminal();
                return;
            }
            Input::Key(Key::Char(','), m) if m.ctrl => {
                self.toggle_settings();
                return;
            }
            Input::Key(Key::Char('b'), m) if m.ctrl && m.shift => {
                self.sidebar_key(window);
                return;
            }
            Input::Wheel { lines, across, x, y, .. } if self.chrome.wheel(*x, *y, *lines, *across, self.scale) => return,
            // A held tab follows the pointer and changes places with the tabs it passes.
            Input::Motion { x, held, .. } if self.tab_drag.is_some() => {
                if !*held {
                    self.end_tab_drag();
                    return;
                }
                let Some(d) = self.tab_drag.as_mut() else { return };
                if !d.live && (x - d.press).abs() < 6.0 * self.scale {
                    return;
                }
                d.live = true;
                let (id, left) = (d.id, x - d.grab);
                let Some(i) = self.panes.iter().position(|p| p.id == id) else {
                    self.end_tab_drag();
                    return;
                };
                let slots = self.chrome.tab_slots();
                let mut at = i;
                if let Some(&(x0, x1)) = slots.get(i) {
                    at = chrome::drop_slot(&slots, i, left + (x1 - x0) / 2.0);
                    if at != i {
                        self.move_tab(i, at);
                    }
                }
                self.chrome.drag = Some((at, left));
                self.chrome.hover = None;
                self.set_pointer(ui::Pointer::Hand);
                return;
            }
            Input::Release { button: 1, .. } if self.tab_drag.is_some() => {
                self.end_tab_drag();
                return;
            }
            // (A tab's row held in the sidebar follows the pointer over the bar too.)
            Input::Motion { x, y, .. } if self.side_tab_drag.is_none() => {
                self.chrome.hover = self.chrome.hit(*x, *y);
                if self.chrome.hover.is_some() {
                    self.set_pointer(ui::Pointer::Hand);
                    return;
                }
            }
            Input::Press { x, y, button: 1, .. } => match self.chrome.hit(*x, *y) {
                Some(Hit::Button(Button::Close)) => {
                    self.close_window(window);
                    return;
                }
                Some(Hit::Button(Button::Minimize)) => {
                    window.minimize();
                    return;
                }
                Some(Hit::Button(Button::Maximize)) => {
                    if self.maximized {
                        window.restore();
                    } else {
                        window.maximize();
                    }
                    return;
                }
                Some(Hit::Tab(i)) => {
                    if self.page_kept() {
                        return;
                    }
                    self.page = None;
                    self.switch(i);
                    // Held, it can be dragged along the bar.
                    let x0 = self.chrome.tab_slots().get(i).map_or(*x, |s| s.0);
                    self.tab_drag = Some(TabDrag { id: self.panes[self.current].id, press: *x, grab: x - x0, live: false });
                    return;
                }
                Some(Hit::CloseTab(i)) => {
                    self.ask_close_tab(i, closing::From::Bar);
                    return;
                }
                Some(Hit::TabTerminal(i)) => {
                    self.tab_terminal(i);
                    return;
                }
                Some(Hit::NewTab) => {
                    self.open_launcher();
                    return;
                }
                Some(Hit::Settings) => {
                    self.toggle_settings();
                    return;
                }
                Some(Hit::Reopen) => {
                    self.toggle_reopen();
                    return;
                }
                Some(Hit::Terminal) => {
                    self.toggle_terminal();
                    return;
                }
                Some(Hit::Menu) => {
                    self.toggle_sidebar(window);
                    return;
                }
                Some(Hit::More(way)) => {
                    self.chrome.page(way);
                    return;
                }
                None => {}
            },
            Input::Press { x, y, button: 2, .. } => {
                if let Some(Hit::Tab(i) | Hit::CloseTab(i) | Hit::TabTerminal(i)) = self.chrome.hit(*x, *y) {
                    self.ask_close_tab(i, closing::From::Bar);
                    return;
                }
            }
            _ => {}
        }
        if self.side_w > 0.0 && self.sidebar_input(&inp, window) {
            return;
        }
        // The keyboard in the sidebar: its keys; shortcuts go on.
        if self.sidebar.focused && !matches!(self.side, Side::Closed) {
            match &inp {
                Input::Key(k, m) => match self.sidebar.key(*k, *m) {
                    sidebar::KeyOut::Pass => {}
                    sidebar::KeyOut::Stay => return,
                    sidebar::KeyOut::Leave => {
                        self.sidebar.focused = false;
                        return;
                    }
                    sidebar::KeyOut::Do(act) => {
                        self.sidebar_act(act);
                        return;
                    }
                    sidebar::KeyOut::Move(from, to) => {
                        self.move_tab(from, to);
                        return;
                    }
                },
                Input::Text(_) => return,
                _ => {}
            }
        }
        if self.keys.is_some() {
            self.keys_input(inp);
            return;
        }
        if self.viewer.is_some() {
            self.viewer_input(inp);
            return;
        }
        if self.page.is_some() {
            self.page_input(inp);
            return;
        }
        if self.panes.is_empty() {
            self.open_launcher();
            return;
        }
        let cur = self.current;
        // What `/send @…` can name (the accounts, the other tabs), for its menu.
        let peers = handoff::peers(&self.cfg, &self.panes, self.panes[cur].id);
        self.panes[cur].peers = peers;
        // … and what `/crud` runs.
        self.panes[cur].macros = self.cfg.macros.iter().map(|m| (m.name.clone(), m.steps.iter().map(macros::Step::summary).collect::<Vec<_>>().join(" · "))).collect();
        let fx = match inp {
            // Ctrl+T: the launcher (Enter reopens this tab's folder and account); Ctrl+Shift+T:
            // the same folder on the other account, right away.
            Input::Key(Key::Char('t'), m) if m.ctrl => {
                if m.shift {
                    let p = &self.panes[cur];
                    let account = self.cfg.other(&p.s.account.name).clone();
                    let cwd = p.s.cwd.clone();
                    self.new_tab(account, cwd);
                } else {
                    self.open_launcher();
                }
                return;
            }
            Input::Key(Key::Char('w'), m) if m.ctrl && m.shift => {
                self.ask_close_tab(cur, closing::From::Keys);
                return;
            }
            // Ctrl+Shift+N: a scratch chat, on this tab's account.
            Input::Key(Key::Char('n'), m) if m.ctrl && m.shift => {
                let account = self.panes[cur].s.account.clone();
                self.new_scratch(account);
                return;
            }
            Input::Key(Key::Char('r'), m) if m.ctrl && m.shift => {
                let p = &mut self.panes[cur];
                // With the config as it is now (the sandbox and handoff settings may have changed).
                prepare(&mut p.s, &self.cfg);
                p.s.restart();
                p.s.note(session::Kind::Sys, "✦ engine restarted");
                return;
            }
            Input::Key(Key::Tab, m) if m.ctrl => {
                let n = self.panes.len();
                self.switch(if m.shift { (cur + n - 1) % n } else { (cur + 1) % n });
                return;
            }
            // Ctrl+Shift+PgUp/PgDn: move this tab left or right.
            Input::Key(k @ (Key::PgUp | Key::PgDown), m) if m.ctrl && m.shift => {
                let n = self.panes.len();
                let to = if k == Key::PgUp { cur.checked_sub(1) } else { Some(cur + 1).filter(|&t| t < n) };
                if let Some(to) = to {
                    self.move_tab(cur, to);
                }
                return;
            }
            Input::Key(Key::PgUp, m) if m.ctrl => {
                let n = self.panes.len();
                self.switch((cur + n - 1) % n);
                return;
            }
            Input::Key(Key::PgDown, m) if m.ctrl => {
                self.switch((cur + 1) % self.panes.len());
                return;
            }
            Input::Key(Key::Char(c @ '1'..='9'), m) if m.alt => {
                self.switch((c as usize - '1' as usize).min(self.panes.len() - 1));
                return;
            }
            Input::Key(k, m) => self.panes[cur].key(k, m),
            Input::Text(t) => self.panes[cur].text(&t),
            Input::Motion { x, y, held } => {
                self.mouse = (x, y);
                let (row, col) = self.cell_at(x, y);
                let shape = if self.pic_at(x, y).is_some() || self.browse_at(x, y).is_some() || self.panel_click(x, y).is_some() { ui::Pointer::Hand } else { self.panes[cur].pointer(row, col) };
                self.set_pointer(shape);
                if !held { self.panes[cur].mouse(Mouse::Hover, row, col) } else { self.panes[cur].mouse(Mouse::Drag, row, col) }
            }
            Input::Press { x, y, button: 1, .. } if self.panel_click(x, y).is_some() => {
                if let Some(h) = self.panel_click(x, y) {
                    // What was clicked stays under the pointer while the panel grows or shrinks.
                    // A copy button: the table or report on the clipboard, formatted (HTML, and
                    // plain text for what can't take it) or as Markdown; the button says so a moment.
                    if let panel::Act::Copy(_) = h.act {
                        match panel::copy(self.panes[cur].blocks(), &h) {
                            Some(copy::Clip::Rich { html, plain }) => {
                                if !clipboard_rich(html, plain.clone()) {
                                    let _ = self.clipboard.set_clipboard_text(&plain);
                                }
                            }
                            Some(copy::Clip::Text(t)) => {
                                let _ = self.clipboard.set_clipboard_text(&t);
                            }
                            None => {}
                        }
                        panel::act(self.panes[cur].blocks(), &h);
                        self.panes[cur].redraw_until = Some(Instant::now() + copy::COPIED_FOR);
                        self.dirty = true;
                        return;
                    }
                    // A link in it: the page in the browser.
                    if let panel::Act::Link(_) = h.act {
                        if let Some(url) = panel::link(self.panes[cur].blocks(), &h) {
                            platform::open(std::ffi::OsStr::new(&url));
                        }
                        return;
                    }
                    // A place in it: its file, at the line.
                    if let panel::Act::Place(..) = h.act {
                        let p = &self.panes[cur];
                        if let Some((path, line)) = panel::place(p.blocks(), &h, &p.s.cwd) {
                            self.view_file(cur, &path, line, false);
                        }
                        return;
                    }
                    let (row, _) = self.cell_at(x, y);
                    self.panes[cur].hold_row(row);
                    panel::act(self.panes[cur].blocks(), &h);
                    self.dirty = true;
                }
                return;
            }
            Input::Press { x, y, button: 1, .. } if self.browse_at(x, y).is_some() => {
                if let Some(h) = self.browse_at(x, y) {
                    self.browse_act(cur, h);
                }
                return;
            }
            Input::Wheel { across, x, y, .. } if across != 0.0 && self.strips.iter().any(|s| s.r.contains(x, y)) => {
                if let Some(s) = self.strips.iter().find(|s| s.r.contains(x, y)).copied() {
                    browse::scroll(self.panes[cur].blocks_mut(), &self.strips, s.block, across * 3.0 * self.fonts.m.cw as f32);
                }
                return;
            }
            Input::Press { x, y, button: 1, .. } if self.pic_at(x, y).is_some() => {
                if let Some(h) = self.pic_at(x, y) {
                    self.show_picture(cur, h.block, h.n, h.more);
                }
                return;
            }
            Input::Press { x, y, button: 1, clicks, .. } => {
                let (row, col) = self.cell_at(x, y);
                self.panes[cur].mouse(Mouse::Press { clicks }, row, col)
            }
            Input::Press { button: 2, .. } => {
                if let Ok(t) = self.clipboard.primary_selection_text() {
                    self.panes[cur].paste_text(&t);
                }
                return;
            }
            Input::Release { x, y, button: 1 } => {
                let (row, col) = self.cell_at(x, y);
                self.panes[cur].mouse(Mouse::Release, row, col)
            }
            Input::Wheel { lines, x, y, at, touchpad, .. } => {
                // The conversation, while a touchpad's at it, whatever comes under the pointer.
                let chat = Under::Chat(self.panes[cur].id);
                let on = self.panes[cur].scrolls() && self.gliding.is_some_and(|g| g.same(&chat)) && self.glide.at_it(Instant::now());
                // A long list in a panel under the pointer scrolls, until its end.
                let list = self.panel_hits.iter().find(|h| matches!(h.act, panel::Act::Scroll(_)) && h.r.contains(x, y)).copied();
                let up = if self.cfg.reverse_scroll { -lines } else { lines };
                if let Some(h) = list.filter(|_| !on)
                    && panel::scroll(self.panes[cur].blocks(), &h, up)
                {
                    self.wheel_acc = 0.0;
                    self.dirty = true;
                    return;
                }
                if self.panes[cur].scrolls() {
                    self.glide_wheel(chat, lines, touchpad, at);
                    return;
                }
                let n = self.wheel_lines(lines);
                if n == 0 {
                    return;
                }
                let (row, col) = self.cell_at(x, y);
                self.panes[cur].mouse(Mouse::Wheel(n), row, col)
            }
            _ => return,
        };
        self.effects(fx, cur);
    }

    /// Where the window is, for the keys sheet (its part comes first).
    fn place(&self) -> keymap::Place {
        if self.viewer.is_some() {
            return keymap::Place::Picture;
        }
        if self.sidebar.focused && self.side_w > 0.0 {
            return keymap::Place::Sidebar;
        }
        match &self.page {
            Some(Page::Settings(st)) if st.editing_file() => keymap::Place::File,
            Some(Page::Settings(_)) => keymap::Place::Settings,
            Some(Page::Launcher(l)) if l.browsing() => keymap::Place::Browse,
            Some(Page::Launcher(_)) => keymap::Place::Sessions,
            Some(Page::File(..)) => keymap::Place::File,
            Some(Page::Git(_)) => keymap::Place::Git,
            Some(Page::Terminal) | None => keymap::Place::Tab,
        }
    }

    /// What's to click in files shown to browse at (x, y), if anything is.
    fn browse_at(&self, x: f32, y: f32) -> Option<browse::Hit> {
        self.browse_hits.iter().find(|h| h.r.contains(x, y)).cloned()
    }

    /// A click in files shown: a folder goes there; a file shows (a picture here, others in
    /// their usual apps); ‹ › scroll.
    fn browse_act(&mut self, tab: usize, h: browse::Hit) {
        let Some(b) = self.panes.get_mut(tab).and_then(|p| p.blocks_mut().get_mut(h.block)) else { return };
        let folders = b.browse.as_ref().map_or(0, |x| x.folders.len());
        match h.act {
            browse::Act::Go(dir) => browse::go(b, &dir),
            browse::Act::Open(k) if k < folders => {
                if let Some(dir) = b.browse.as_ref().map(|x| x.folders[k].clone()) {
                    browse::go(b, &dir);
                }
            }
            browse::Act::Open(k) => {
                // Pictures shown whole, ← → through the others; text to look at here (another
                // computer's: read there, to look at only).
                match b.pics.get(k - folders) {
                    Some(q) if crate::thumbs::whole(q).is_some() => self.show_picture(tab, h.block, k - folders, false),
                    Some(pics::Pic { src: pics::Src::Thumb(path), .. }) => {
                        let path = path.to_path_buf();
                        self.view_file(tab, &path, None, true);
                    }
                    Some(pics::Pic { src: pics::Src::Away(a), .. }) => {
                        let path = a.path.to_path_buf();
                        self.view_file(tab, &path, None, true);
                    }
                    _ => self.show_picture(tab, h.block, k - folders, false),
                }
            }
            browse::Act::Page(way) => {
                if let Some(s) = self.strips.iter().find(|s| s.block == h.block).copied() {
                    browse::scroll(self.panes[tab].blocks_mut(), &self.strips, h.block, way as f32 * browse::page(&s));
                }
            }
        }
    }

    /// A file to look at: text in Crud-Code's viewer, a picture it shows itself whole, anything
    /// else (and from the browser, pages made for a web browser) in its usual app.
    fn view_file(&mut self, tab: usize, path: &std::path::Path, line: Option<u32>, browsing: bool) {
        if self.page_kept() {
            return;
        }
        // Another computer's tab: its file, from there.
        if let Some(p) = self.panes.get(tab)
            && let Some(ask) = p.s.away()
        {
            let pane = p.id;
            // A picture: made there, shown here.
            let away = pics::Away::new(ask, self.waker.clone());
            let pic = pics::Pic::away(pics::AwayFile { path: Arc::from(path), what: String::new(), size: String::new(), whole: true, away });
            if let Some(w) = crate::thumbs::whole(&pic) {
                self.viewer = Some(pics::Viewer::new(vec![(w, path.display().to_string())], 0));
                self.set_pointer(ui::Pointer::Arrow);
                return;
            }
            let (tx, wake, place, path) = (self.host_tx.clone(), self.waker.clone(), p.s.place(), path.to_path_buf());
            std::thread::spawn(move || {
                let got = place.read(&path);
                let _ = tx.send(HostDone::View { pane, line, got });
                wake();
            });
            return;
        }
        if path.is_dir() {
            platform::open(path.as_os_str());
            return;
        }
        if let Some(w) = crate::thumbs::whole(&crate::thumbs::pic(path)) {
            self.viewer = Some(pics::Viewer::new(vec![(w, config::tilde(path))], 0));
            self.set_pointer(ui::Pointer::Arrow);
            return;
        }
        // A PDF in Crud-Edit, where it's installed.
        if crate::crudedit::opens(path) {
            let (tx, wake, path) = (self.host_tx.clone(), self.waker.clone(), path.to_path_buf());
            let pane = self.panes.get(tab).map_or(0, |p| p.id);
            std::thread::spawn(move || {
                if let Err(e) = crate::crudedit::open(&path) {
                    let _ = tx.send(HostDone::Said { pane, error: true, note: format!("Crud-Edit: {e}"), dirs: None });
                    wake();
                }
            });
            return;
        }
        let web = browsing && path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "html" | "htm" | "xhtml" | "svg"));
        if web || !fileedit::viewable(path) {
            platform::open(path.as_os_str());
            return;
        }
        let from = self.panes.get(tab).map_or(0, |p| p.id);
        self.page = Some(Page::File(Box::new(fileedit::FileEditor::view(path, line, &self.bin, self.waker.clone())), from));
        self.keys = None;
        self.set_pointer(ui::Pointer::Arrow);
        self.dirty = true;
    }

    /// Another computer's file, read there for tab `pane`: in the viewer (a folder: listed in
    /// the tab).
    fn viewed_away(&mut self, pane: u64, line: Option<u32>, got: Result<place::Read, String>) {
        let Some(i) = self.panes.iter().position(|p| p.id == pane) else { return };
        let (path, text) = match got {
            Ok(place::Read::Text(path, text)) => (path, text),
            Ok(place::Read::Folder(path)) => return self.panes[i].show_files(&path.to_string_lossy()),
            Err(e) => return self.panes[i].s.note(session::Kind::Error, e),
        };
        if self.page_kept() {
            return;
        }
        let computer = self.panes[i].s.remote_name.clone().unwrap_or_default();
        let fe = fileedit::FileEditor::view_away(&path, text, line, &computer, &self.bin, self.waker.clone());
        self.page = Some(Page::File(Box::new(fe), pane));
        self.keys = None;
        self.set_pointer(ui::Pointer::Arrow);
        self.dirty = true;
    }

    /// /hooks or /permissions in another computer's tab `tab`: its account's settings.json read
    /// there, for the editor.
    fn edit_there(&mut self, tab: usize, key: &'static str) {
        let Some(p) = self.panes.get(tab) else { return };
        let (place, pane) = (p.s.place(), p.id);
        let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let got = place.settings_file();
            let _ = tx.send(HostDone::Edit { pane, key, got, place });
            wake();
        });
    }

    /// That file, read: in the editor, at `key`.
    fn edit_away(&mut self, pane: u64, key: &str, got: Result<(PathBuf, Option<String>), String>, place: place::Place) {
        let Some(i) = self.panes.iter().position(|p| p.id == pane) else { return };
        let (path, text) = match got {
            Ok(r) => r,
            Err(e) => return self.panes[i].s.note(session::Kind::Error, e),
        };
        if self.page_kept() {
            return;
        }
        let computer = self.panes[i].s.remote_name.clone().unwrap_or_default();
        let mut fe = fileedit::FileEditor::edit_away(&path, text, &computer, &self.bin, self.waker.clone(), place);
        fe.find_key(key);
        self.page = Some(Page::File(Box::new(fe), pane));
        self.keys = None;
        self.set_pointer(ui::Pointer::Arrow);
        self.dirty = true;
    }

    /// The git page for tab `tab`'s folder (or `dir`), git run in the tab's sandbox; the changes
    /// not committed first if `changes`.
    fn open_git(&mut self, tab: usize, dir: Option<PathBuf>, changes: bool) {
        if self.page_kept() {
            return;
        }
        let Some(p) = self.panes.get(tab) else { return };
        // Another computer's tab: git runs there, on its files.
        let away = p.s.away().map(gitview::Away);
        let git = gitview::Git { dir: dir.unwrap_or_else(|| p.s.cwd.clone()), sandbox: p.s.opts.sandbox.clone(), away };
        self.page = Some(Page::Git(Box::new(gitview::GitPage::open(git, changes, self.waker.clone()))));
        self.keys = None;
        self.set_pointer(ui::Pointer::Arrow);
        self.dirty = true;
    }

    /// The file page's wishes: copy, open elsewhere, a quote into its tab's message, close.
    fn file_out(&mut self, out: fileedit::Out) {
        if let Some(t) = &out.copy {
            let _ = self.clipboard.set_clipboard_text(t);
            let _ = self.clipboard.set_primary_selection_text(t);
        }
        if let Some(p) = &out.open {
            platform::open(p.as_os_str());
        }
        let from = match &self.page {
            Some(Page::File(_, from)) => *from,
            _ => return,
        };
        if let Some(q) = out.quote
            && let Some(i) = self.panes.iter().position(|p| p.id == from)
        {
            self.page = None;
            self.switch(i);
            self.panes[i].paste_text(&q);
        }
        if out.close {
            self.page = None;
        }
        self.dirty = true;
    }

    /// A page with unsaved changes stays (and asks) rather than being left: true if it did.
    fn page_kept(&mut self) -> bool {
        match self.page.as_mut() {
            Some(Page::File(f, _)) if f.dirty() => {
                f.ask = Some(fileedit::Ask::Discard);
                self.dirty = true;
                true
            }
            Some(Page::Settings(st)) if st.unsaved() => {
                st.ask_close();
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// The picture drawn at (x, y) in the tab, if one is.
    fn pic_at(&self, x: f32, y: f32) -> Option<pics::Hit> {
        self.pic_hits.iter().find(|h| h.r.contains(x, y)).copied()
    }

    /// Tab `tab`'s `n`th picture of block `block` shown whole (← → its others).
    fn show_picture(&mut self, tab: usize, block: usize, n: usize, more: bool) {
        let Some(p) = self.panes.get(tab) else { return };
        // A file's preview: a picture Crud-Code shows itself here, others in their usual apps
        // ("+N" over files: their folder).
        if let Some(q) = p.blocks().get(block).and_then(|b| b.pics.get(n))
            && matches!(q.src, pics::Src::Away(_))
            && crate::thumbs::whole(q).is_none()
        {
            return;
        }
        if let Some(q) = p.blocks().get(block).and_then(|b| b.pics.get(n))
            && let pics::Src::Thumb(path) = &q.src
            && (more || crate::thumbs::whole(q).is_none())
        {
            match path.parent().filter(|_| more) {
                Some(dir) => platform::open(dir.as_os_str()),
                None => platform::open(path.as_os_str()),
            }
            return;
        }
        let all = p.pictures();
        let at = all.iter().position(|q| q.2 == block && q.3 == n).or_else(|| all.iter().position(|q| q.2 == block)).unwrap_or(0);
        if all.is_empty() {
            return;
        }
        self.viewer = Some(pics::Viewer::new(all.into_iter().map(|q| (q.0, q.1)).collect(), at));
        self.set_pointer(ui::Pointer::Arrow);
    }

    /// Input for a picture shown whole.
    fn viewer_input(&mut self, inp: Input) {
        let wheel = match inp {
            Input::Wheel { lines, .. } => self.wheel_lines(lines),
            _ => 0,
        };
        let Some(v) = self.viewer.as_mut() else { return };
        let mut pointer = None;
        let out = match inp {
            Input::Key(k, m) => v.key(k, m),
            Input::Motion { x, y, held } => {
                pointer = Some(v.pointer(x, y));
                v.mouse(if held { Mouse::Drag } else { Mouse::Hover }, x, y)
            }
            Input::Press { x, y, button: 1, clicks, .. } => v.mouse(Mouse::Press { clicks }, x, y),
            Input::Wheel { x, y, .. } if wheel != 0 => v.mouse(Mouse::Wheel(wheel), x, y),
            _ => pics::Out::Stay,
        };
        if matches!(out, pics::Out::Close) {
            self.viewer = None;
        }
        if let Some(p) = pointer {
            self.set_pointer(p);
        }
    }

    /// Input while the keys sheet is open: it has all of it.
    fn keys_input(&mut self, inp: Input) {
        let wheel = match inp {
            Input::Wheel { lines, .. } => self.wheel_lines(lines),
            _ => 0,
        };
        let paste = match &inp {
            Input::Key(Key::Char('v'), m) if m.ctrl => self.clipboard.clipboard_text().ok(),
            _ => None,
        };
        let Some(k) = self.keys.as_mut() else { return };
        let mut pointer = None;
        let out = match inp {
            _ if paste.is_some() => {
                k.text(paste.as_deref().unwrap_or(""));
                keymap::Out::Stay
            }
            Input::Key(key, m) => k.key(key, m),
            Input::Text(t) => {
                k.text(&t);
                keymap::Out::Stay
            }
            Input::Motion { x, y, held } => {
                pointer = Some(k.pointer(x, y));
                k.mouse(if held { Mouse::Drag } else { Mouse::Hover }, x, y)
            }
            Input::Press { x, y, button: 1, clicks, .. } => k.mouse(Mouse::Press { clicks }, x, y),
            Input::Wheel { x, y, .. } if wheel != 0 => k.mouse(Mouse::Wheel(wheel), x, y),
            _ => keymap::Out::Stay,
        };
        if out == keymap::Out::Close {
            self.keys = None;
        }
        if let Some(p) = pointer {
            self.set_pointer(p);
        }
    }

    /// Input for the open page (settings or the launcher).
    fn page_input(&mut self, inp: Input) {
        if matches!(self.page, Some(Page::Terminal)) {
            self.term_input(inp);
            return;
        }
        let wheel = match inp {
            Input::Wheel { lines, .. } => self.wheel_lines(lines),
            _ => 0,
        };
        // The mouse in window pixels (the pages are desktop-style).
        let px = match inp {
            Input::Motion { x, y, held } => Some((if held { Mouse::Drag } else { Mouse::Hover }, x, y)),
            Input::Press { x, y, button: 1, clicks, .. } => Some((Mouse::Press { clicks }, x, y)),
            Input::Release { x, y, button: 1 } => Some((Mouse::Release, x, y)),
            Input::Wheel { x, y, .. } if wheel != 0 => Some((Mouse::Wheel(wheel), x, y)),
            _ => None,
        };
        let primary = match &inp {
            Input::Press { button: 2, .. } => self.clipboard.primary_selection_text().ok(),
            _ => None,
        };
        let paste = match &inp {
            Input::Key(Key::Char('v'), m) if m.ctrl => self.clipboard.clipboard_text().ok(),
            _ => None,
        };
        match self.page.as_mut() {
            Some(Page::Git(g)) => {
                let out = if let Some((ev, x, y)) = px {
                    if matches!(ev, Mouse::Hover | Mouse::Drag) {
                        let shape = g.pointer(x, y);
                        self.set_pointer(shape);
                    }
                    let Some(Page::Git(g)) = self.page.as_mut() else { return };
                    g.mouse(ev, x, y)
                } else {
                    match inp {
                        Input::Key(k, m) => g.key(k, m),
                        Input::Text(t) => {
                            g.text(&t);
                            gitview::Out::default()
                        }
                        _ => return,
                    }
                };
                if let Some(t) = &out.copy {
                    let _ = self.clipboard.set_clipboard_text(t);
                    let _ = self.clipboard.set_primary_selection_text(t);
                }
                if out.close {
                    self.page = None;
                }
                self.dirty = true;
            }
            Some(Page::File(f, _)) => {
                let out = if let Some(t) = paste.or(primary) {
                    f.paste(&t);
                    fileedit::Out::default()
                } else if let Some((ev, x, y)) = px {
                    if matches!(ev, Mouse::Hover | Mouse::Drag) {
                        let shape = f.pointer(x, y);
                        self.set_pointer(shape);
                    }
                    let Some(Page::File(f, _)) = self.page.as_mut() else { return };
                    f.mouse(ev, x, y)
                } else {
                    match inp {
                        Input::Key(k, m) => f.key(k, m),
                        Input::Text(t) => {
                            f.text_input(&t);
                            fileedit::Out::default()
                        }
                        _ => return,
                    }
                };
                self.file_out(out);
            }
            Some(Page::Settings(st)) => {
                let fx = if let Some(t) = paste.or(primary) {
                    st.paste(&t);
                    settings::SetFx::default()
                } else if let Some((ev, x, y)) = px {
                    if matches!(ev, Mouse::Hover | Mouse::Drag) {
                        let shape = st.pointer(x, y);
                        self.set_pointer(shape);
                    }
                    let Some(Page::Settings(st)) = self.page.as_mut() else { return };
                    st.mouse(ev, x, y)
                } else {
                    match inp {
                        Input::Key(k, m) => st.key(k, m),
                        Input::Text(t) => st.text(&t),
                        _ => return,
                    }
                };
                self.settings_effects(fx);
            }
            Some(Page::Launcher(l)) => {
                let fx = if let Some(t) = paste.or(primary) {
                    l.paste(&t);
                    launcher::LaunchFx::default()
                } else if let Some((ev, x, y)) = px {
                    if matches!(ev, Mouse::Hover | Mouse::Drag) {
                        let shape = l.pointer(x, y);
                        self.set_pointer(shape);
                    }
                    let Some(Page::Launcher(l)) = self.page.as_mut() else { return };
                    l.mouse(ev, x, y)
                } else {
                    match inp {
                        Input::Key(k, m) => l.key(k, m),
                        Input::Text(t) => {
                            l.text(&t);
                            launcher::LaunchFx::default()
                        }
                        _ => return,
                    }
                };
                if let Some((account, cwd)) = fx.open {
                    self.page = None;
                    self.new_tab(account, cwd);
                } else if let Some(account) = fx.scratch {
                    self.new_scratch(account);
                } else if let Some(t) = fx.switch_to {
                    self.page = None;
                    self.switch(t);
                } else if let Some((account, cwd, id)) = fx.copy {
                    self.page = None;
                    self.open_copy(account, cwd, &id);
                } else if let Some((account, cwd, id)) = fx.resume {
                    self.page = None;
                    self.open_resumed(account, cwd, &id);
                } else if let Some(s) = fx.start_on {
                    self.page = None;
                    self.start_on(s);
                } else if fx.close {
                    self.page = None;
                }
            }
            Some(Page::Terminal) | None => {}
        }
    }

    /// Input with the terminals shown: their own keys (Ctrl+Shift+T a new one, W closes it, C
    /// and V copy and paste, Q quits; Ctrl+Tab the next; Shift+PageUp/Down the scrollback), their
    /// tabs' strip, then the shell in front.
    fn term_input(&mut self, inp: Input) {
        use terminal::StripHit;
        match inp {
            Input::Key(Key::Char(c), m) if m.ctrl && m.shift && !m.alt => match c {
                't' => self.new_terminal(),
                'w' => self.ask_close_terminal(self.terms.current, closing::From::Keys),
                'c' => {
                    if let Some(t) = self.terms.selected() {
                        let _ = self.clipboard.set_clipboard_text(&t);
                    }
                }
                'v' => {
                    if let Ok(t) = self.clipboard.clipboard_text() {
                        self.terms.paste(&t);
                    }
                }
                'q' => self.quit = true,
                _ => self.terms.key(Key::Char(c), m),
            },
            Input::Key(Key::Tab, m) if m.ctrl && !m.alt => self.terms.cycle(m.shift),
            Input::Key(k @ (Key::PgUp | Key::PgDown), m) if m.shift && !m.ctrl && !m.alt => self.terms.page(k == Key::PgUp),
            Input::Key(k, m) => self.terms.key(k, m),
            Input::Text(t) => self.terms.text(&t),
            Input::Press { x, y, button, clicks, mods } => match self.terms.strip_at(x, y) {
                Some(StripHit::Close(i)) => self.ask_close_terminal(i, closing::From::Strip),
                Some(StripHit::Tab(i)) if button == 2 => self.ask_close_terminal(i, closing::From::Strip),
                Some(StripHit::Tab(i)) => self.terms.current = i,
                Some(StripHit::New) => self.new_terminal(),
                Some(StripHit::Answer(choice)) => {
                    if let Some(id) = self.terms.ask.as_ref().filter(|a| a.settled()).map(|a| a.id) {
                        self.door_answer(id, choice);
                    }
                }
                // The middle button pastes what's selected anywhere (unless the program takes it).
                None if button == 2 && !self.terms.wants_mouse(mods) => {
                    if let Ok(t) = self.clipboard.primary_selection_text() {
                        self.terms.paste(&t);
                    }
                }
                None => _ = self.terms.press(x, y, button, clicks, mods),
            },
            Input::Motion { x, y, held } => {
                self.terms.motion(x, y, held);
                let shape = if self.terms.strip_at(x, y).is_some() { ui::Pointer::Hand } else { ui::Pointer::Text };
                self.set_pointer(shape);
            }
            Input::Release { x, y, .. } => {
                // A selection goes to the primary selection, as in any terminal.
                if let Some(t) = self.terms.release(x, y) {
                    let _ = self.clipboard.set_primary_selection_text(&t);
                }
            }
            Input::Wheel { lines, x, y, at, touchpad, .. } => {
                if let Some((id, _)) = self.terms.between() {
                    self.glide_wheel(Under::Shell(id, (x, y)), lines, touchpad, at);
                }
            }
        }
        self.dirty = true;
    }

    /// The title bar's terminal button (Ctrl+`): your own terminals in your home folder (one
    /// starts if there are none, as a terminal of its own would), or back from them. A tab's are
    /// its own button's.
    fn toggle_terminal(&mut self) {
        self.dirty = true;
        if matches!(self.page, Some(Page::Terminal)) && self.terms.group.is_none() {
            self.page = None;
            return;
        }
        self.home_terminal();
    }

    /// Your terminals in your home folder (one starts if there are none).
    fn home_terminal(&mut self) {
        self.dirty = true;
        if self.page_kept() {
            return;
        }
        if !self.terms.show(None, &[]) {
            let Some(a) = self.personal_account() else { return };
            if !self.open_terminal(&a, &config::home(), &[], None) {
                return;
            }
        }
        self.show_terminals();
    }

    /// A tab's terminals (its terminal button, Ctrl+Shift+`): the one used last, else a new one in
    /// its folder, its account's and in its sandbox; the tab becomes the current one (the
    /// terminals go back to it). Shown already: back to its conversation.
    fn tab_terminal(&mut self, i: usize) {
        self.dirty = true;
        if self.page_kept() {
            return;
        }
        let Some((id, a, cwd)) = self.panes.get(i).map(|p| (p.id, p.s.account.clone(), p.s.cwd.clone())) else { return };
        if matches!(self.page, Some(Page::Terminal)) && self.terms.group == Some(id) {
            self.page = None;
            return;
        }
        if i != self.current {
            self.switch(i);
        }
        if self.terms.show(Some(id), &self.added_dirs(i)) || self.open_tab_terminal(i, &a, &cwd, Some(id)) {
            self.show_terminals();
        }
    }

    /// A new terminal for tab `i`: in its folder here, or (a tab on another computer) there.
    fn open_tab_terminal(&mut self, i: usize, a: &config::Account, cwd: &Path, owner: Option<u64>) -> bool {
        let away = self.panes.get(i).and_then(|p| p.s.link()).filter(|l| !l.local()).map(|l| l.remote.clone());
        let Some(r) = away else { return self.open_terminal(a, cwd, &self.added_dirs(i), owner) };
        match self.terms.open_ssh(a, &r, cwd, owner) {
            Ok(()) => true,
            Err(e) => {
                if let Some(p) = self.panes.get_mut(self.current) {
                    p.toast(format!("No terminal: {e}"));
                }
                false
            }
        }
    }

    /// A shell block's terminal button: its command at the prompt of the tab's terminal (the
    /// one used last that isn't running a program, else a new one in its folder, its account's
    /// and in its sandbox), not run: Enter is yours.
    fn command_to_terminal(&mut self, i: usize, code: &str) {
        self.dirty = true;
        let cmd = terminal::command_text(code);
        if cmd.is_empty() || self.page_kept() {
            return;
        }
        let Some((id, a, cwd)) = self.panes.get(i).map(|p| (p.id, p.s.account.clone(), p.s.cwd.clone())) else { return };
        if i != self.current {
            self.switch(i);
        }
        let dirs = self.added_dirs(i);
        if self.terms.put(Some(id), &dirs, &cmd) || (self.open_tab_terminal(i, &a, &cwd, Some(id)) && self.terms.put(Some(id), &dirs, &cmd)) {
            self.show_terminals();
        }
    }

    fn show_terminals(&mut self) {
        self.keys = None;
        self.viewer = None;
        self.sidebar.focused = false;
        self.page = Some(Page::Terminal);
    }

    /// Your own account: the default one unless it's a work one, else the first that isn't.
    fn personal_account(&self) -> Option<config::Account> {
        let default = self.cfg.account(&self.cfg.default_account);
        default.filter(|a| !a.is_work()).or_else(|| self.cfg.accounts.iter().find(|a| !a.is_work())).or(default).cloned()
    }

    /// Another terminal for the tab whose are shown (its account and folder), or another of yours
    /// in your home folder.
    fn new_terminal(&mut self) {
        let owner = self.terms.group;
        // (A tab's: in its folder, on the computer it runs on.)
        if let Some(i) = owner.and_then(|id| self.panes.iter().position(|p| p.id == id)) {
            let (a, cwd) = (self.panes[i].s.account.clone(), self.panes[i].s.cwd.clone());
            self.open_tab_terminal(i, &a, &cwd, owner);
            return;
        }
        if let Some(a) = self.personal_account() {
            self.open_terminal(&a, &config::home(), &[], owner);
        }
    }

    /// Tab `i`'s folders besides its own (/add-dir): its terminals' too.
    fn added_dirs(&self, i: usize) -> Vec<String> {
        self.panes.get(i).map(|p| p.s.opts.add_dirs.clone()).unwrap_or_default()
    }

    /// Start a terminal for tab `owner`; if it can't, say why (in the tab, back from the
    /// terminals).
    fn open_terminal(&mut self, account: &config::Account, cwd: &Path, dirs: &[String], owner: Option<u64>) -> bool {
        match self.terms.open(&self.cfg, account, cwd, dirs, owner) {
            Ok(()) => true,
            Err(e) => {
                if matches!(self.page, Some(Page::Terminal)) {
                    self.page = None;
                }
                if let Some(p) = self.panes.get_mut(self.current) {
                    p.toast(format!("No terminal: {e}"));
                }
                false
            }
        }
    }

    /// Closing terminal `i`, asked first (its pill slides out).
    fn ask_close_terminal(&mut self, i: usize, from: closing::From) {
        self.dirty = true;
        let Some(t) = self.terms.tabs.get(i) else { return };
        self.close_ask = Some(closing::Ask::new(closing::What::Shell(t.id), from, &t.label()));
    }

    /// Close terminal `i` (asked already); with none of its tab's left, back to the conversation.
    fn close_terminal(&mut self, i: usize) {
        self.dirty = true;
        if i >= self.terms.tabs.len() {
            return;
        }
        self.terms.close(i);
        if self.terms.shown().is_none() && matches!(self.page, Some(Page::Terminal)) {
            self.page = None;
        }
    }

    /// The close asked about a moment ago is asked again: it goes ahead.
    fn armed(&mut self, what: Armed) -> bool {
        matches!(self.closing.take(), Some((a, at)) if a == what && at.elapsed() < terminal::WARN_FOR)
    }

    /// A file or folder dropped on the window: a folder on the Sessions page opens a tab there;
    /// on the terminals, its path goes to the prompt; on a tab, it goes into the message.
    fn dropped(&mut self, path: PathBuf) {
        self.dirty = true;
        match &self.page {
            Some(Page::Terminal) => self.terms.drop_path(&path),
            Some(Page::Launcher(_)) if path.is_dir() => {
                let dir = std::fs::canonicalize(&path).unwrap_or(path);
                let account = self.cfg.account_for(&dir).clone();
                self.page = None;
                self.new_tab(account, dir);
            }
            Some(_) => {}
            None => {
                if let Some(p) = self.panes.get_mut(self.current) {
                    p.drop_path(&path);
                }
            }
        }
    }

    fn open_launcher(&mut self) {
        // (A tab on another computer: the page starts there too.)
        let on = self.panes.get(self.current).and_then(|p| p.s.link()).filter(|l| !l.remote.local()).map(|l| l.remote.clone());
        self.open_launcher_on(on);
    }

    /// The New tab page, on another computer (its host) if `on`.
    fn open_launcher_on(&mut self, on: Option<Arc<host::Remote>>) {
        let here = self.panes.get(self.current).filter(|p| p.s.hosted != Some(false)).map(|p| (p.s.account.clone(), p.s.cwd.clone()));
        let tabs = self.panes.iter().enumerate().filter(|(_, p)| !p.s.session_id.is_empty()).map(|(i, p)| (p.s.session_id.clone(), i)).collect();
        let away: Vec<Arc<host::Remote>> = self.hosts.iter().filter(|r| !r.local()).cloned().collect();
        let pick = on.and_then(|r| away.iter().position(|a| Arc::ptr_eq(a, &r))).map_or(0, |i| i + 1);
        let computers = away.into_iter().map(|remote| launcher::Computer { name: remote.name(), remote }).collect();
        let mut l = launcher::Launcher::new(&self.cfg, here, !self.panes.is_empty(), self.waker.clone(), &self.bin, tabs, self.running.clone(), computers);
        l.pick_computer(pick);
        self.page = Some(Page::Launcher(Box::new(l)));
    }

    /// A tab the New tab page started on another computer (or one of its host's, opened here).
    fn start_on(&mut self, s: launcher::StartOn) {
        let r = s.remote.clone();
        if let Some(tab) = s.tab {
            let info = r.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(tab)).unwrap_or_else(|| serde_json::json!({"tab": tab}));
            self.open_host_tab(&r, tab, &info, true);
            return;
        }
        let (tx, wake, ssh) = (self.host_tx.clone(), self.waker.clone(), r.ssh.clone());
        r.ask(serde_json::json!({"op": "new", "account": s.account, "cwd": s.cwd, "resume": s.resume, "fork": s.fork, "scratch": s.scratch}), move |a| {
            let _ = tx.send(match a {
                Ok(v) => HostDone::Started { host: ssh, tab: v["tab"].as_u64().unwrap_or(0), info: v["info"].clone(), branch: None },
                Err(e) => HostDone::Failed(e),
            });
            wake();
        });
    }

    /// What every open tab knows about its account, for the settings page.
    fn live(&self) -> Vec<settings::Live> {
        let mut v: Vec<settings::Live> = Vec::new();
        for p in &self.panes {
            if v.iter().any(|l| l.account == p.s.account.name) {
                continue;
            }
            v.push(settings::Live { account: p.s.account.name.clone(), settings: p.s.settings_detail.clone(), init: p.s.init.clone() });
        }
        v
    }

    fn toggle_settings(&mut self) {
        if let Some(Page::Settings(st)) = &mut self.page {
            // A file with unsaved changes in the editor: ask first.
            if st.unsaved() {
                st.ask_close();
            } else {
                self.page = None;
            }
            return;
        }
        let mut st = settings::Settings::new(&self.cfg, self.live(), self.waker.clone());
        st.claude_bin = self.bin.clone();
        self.sync_hosts();
        for r in &self.hosts {
            r.want();
        }
        self.here = (Some(Instant::now()), host::here());
        st.host = Some(self.host_view());
        self.page = Some(Page::Settings(Box::new(st)));
    }

    /// Open `path` in Settings' file editor (opening Settings if it isn't).
    fn edit_file(&mut self, path: &std::path::Path) {
        if !matches!(self.page, Some(Page::Settings(_))) {
            self.toggle_settings();
        }
        if let Some(Page::Settings(st)) = &mut self.page {
            st.edit_path(path);
        }
    }

    /// The hosts as the config has them: this computer's, then each address in `remotes` (the
    /// same connection kept for one that stays).
    fn sync_hosts(&mut self) {
        host::set_own_name(&self.cfg);
        let mut keep = std::mem::take(&mut self.hosts);
        let mut want = vec![None];
        want.extend(self.cfg.remotes.iter().cloned().map(Some));
        for ssh in want {
            let r = match keep.iter().position(|r| r.ssh == ssh) {
                Some(i) => keep.remove(i),
                None => {
                    let r = host::Remote::new(ssh.clone(), self.waker.clone());
                    if ssh.is_some() {
                        r.want();
                    }
                    r
                }
            };
            self.hosts.push(r);
        }
        // (One added or removed: Settings shows it now.)
        let v = self.host_view();
        if let Some(Page::Settings(st)) = &mut self.page
            && st.host.is_some()
        {
            st.host = Some(v);
        }
    }

    /// The other computers (and this one's host, when it has tabs not open here), for the
    /// sidebar.
    fn side_hosts(&self) -> Vec<sidebar::HostInfo> {
        let open = |r: &Arc<host::Remote>, tab: u64| self.panes.iter().any(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, r) && l.tab == tab));
        self.hosts
            .iter()
            .enumerate()
            .filter_map(|(index, r)| {
                let tabs: Vec<sidebar::HostTab> = r
                    .tabs()
                    .iter()
                    .map(|t| {
                        let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
                        let badge = if t["asks"].as_bool() == Some(true) {
                            "waiting for you"
                        } else if t["alive"].as_bool() == Some(false) {
                            "stopped"
                        } else {
                            ""
                        };
                        let at = if r.local() { config::tilde(Path::new(&s("cwd"))) } else { s("cwd") };
                        sidebar::HostTab {
                            id: t["tab"].as_u64().unwrap_or(0),
                            title: host::tab_title(t, self.cfg.session_names),
                            sub: format!("{} · {at}", s("account")),
                            badge: badge.into(),
                            work: t["work"].as_bool() == Some(true),
                            busy: t["busy"].as_bool() == Some(true),
                            session: s("session"),
                            runs_as: t["runs_as"].as_str().unwrap_or("").to_string(),
                            pid: t["pid"].as_u64().unwrap_or(0) as u32,
                        }
                    })
                    .collect();
                if r.local() {
                    // This computer's host: only for what isn't open here.
                    let tabs: Vec<sidebar::HostTab> = tabs.into_iter().filter(|t| !open(r, t.id)).collect();
                    return (!tabs.is_empty()).then(|| sidebar::HostInfo { index, name: "This computer's host".into(), note: String::new(), tabs, away: false });
                }
                // Another computer only while it's connected (or a tab here is on it).
                let used = self.panes.iter().any(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, r)));
                if r.standing() != host::Standing::Up && !used {
                    return None;
                }
                let note = match r.standing() {
                    host::Standing::Up | host::Standing::Off => String::new(),
                    host::Standing::Connecting => "Connecting…".into(),
                    host::Standing::NeedsSetup(_) => "Not set up yet: Settings › Hosts".into(),
                    host::Standing::Failed(e) => format!("Can't connect: {e}"),
                };
                Some(sidebar::HostInfo { index, name: r.name(), note, tabs, away: true })
            })
            .collect()
    }

    fn remote(&self, ssh: &Option<String>) -> Option<Arc<host::Remote>> {
        self.hosts.iter().find(|r| r.ssh == *ssh).cloned()
    }

    /// The hosts and their tabs, for Settings.
    fn host_view(&self) -> settings::HostView {
        settings::HostView {
            hosts: self.hosts.iter().map(|r| settings::HostEntry { ssh: r.ssh.clone(), found: r.found_at(), name: r.name(), standing: r.standing(), tabs: r.tabs() }).collect(),
            here: self.here.1.clone(),
        }
    }

    /// Every frame: connections that dropped come back, Settings follows the hosts, answers
    /// arrive, tabs whose turn ended move.
    fn host_tick(&mut self) {
        let mut changed = false;
        if let Some(Page::Settings(st)) = &self.page
            && st.host.is_some()
            && self.here.0.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
        {
            let h = host::here();
            changed |= h != self.here.1;
            self.here = (Some(Instant::now()), h);
        }
        // This computer is on another network now (another Wi-Fi, a hotspot, a cable): the other
        // computers that aren't connected are tried again at once, not after their wait.
        if self.routes.0.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) && self.hosts.iter().any(|r| !r.local() && r.standing() != host::Standing::Up) {
            let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
            if self.routes.0.is_some() && routes != self.routes.1 {
                for r in &self.hosts {
                    r.network_changed();
                }
            }
            self.routes = (Some(Instant::now()), routes);
        }
        for r in &self.hosts {
            r.tick();
            changed |= r.take_changed();
        }
        // A host's tabs open here are on the conversation it says, with its name (a resume or
        // /rename from another window too).
        for p in self.panes.iter_mut().filter(|_| changed) {
            let Some(l) = p.s.link() else { continue };
            let Some(t) = l.remote.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(l.tab)) else { continue };
            if let Some(id) = t["session"].as_str().filter(|s| !s.is_empty())
                && id != p.s.session_id
            {
                p.s.session_id = id.to_string();
            }
            // (A host from before names were sent says nothing of it.)
            if let Some(n) = t.get("named")
                && n.as_str() != p.s.name.as_deref()
            {
                p.s.name = n.as_str().map(String::from);
            }
            // Its added folders (the terminals opened from it here have them too).
            if let Some(d) = t["dirs"].as_array() {
                p.s.opts.add_dirs = d.iter().filter_map(|x| x.as_str()).map(String::from).collect();
            }
        }
        // A host's tabs ended (End, in this window or any other): gone from here too, as a tab
        // closed here is.
        let gone: Vec<(Arc<host::Remote>, u64)> = self.hosts.iter().flat_map(|r| r.take_gone().into_iter().map(move |t| (r.clone(), t))).collect();
        for (r, tab) in gone {
            if let Some(i) = self.panes.iter().position(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, &r) && l.tab == tab)) {
                self.close_tab_now(i);
                self.dirty = true;
            }
        }
        if changed {
            let v = self.host_view();
            if let Some(Page::Settings(st)) = &mut self.page {
                st.host = Some(v);
            }
            self.dirty = true;
        }
        while let Ok(d) = self.host_rx.try_recv() {
            match d {
                HostDone::Unsent { pane, ask, error } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane) {
                        ipc::unsent(p, ask);
                    }
                    self.host_error(&error);
                }
                HostDone::Behind { host, tab, info, front } => {
                    if let Some(r) = self.remote(&host) {
                        self.open_host_tab(&r, tab, &info, front);
                    }
                }
                HostDone::Started { host, tab, info, branch } => {
                    if let Some(r) = self.remote(&host) {
                        let info = if info.is_object() { info } else { r.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(tab)).unwrap_or_else(|| serde_json::json!({"tab": tab})) };
                        self.open_host_tab(&r, tab, &info, true);
                        // A branch: what came before the prompt, and the prompt in the box.
                        if let Some((blocks, text, title)) = branch
                            && let Some(p) = self.panes.last_mut()
                        {
                            p.s.blocks = blocks;
                            p.s.reindex();
                            let one: String = text.lines().next().unwrap_or("").chars().take(60).collect();
                            p.s.note(session::Kind::Sys, format!("✦ A branch of “{title}” from before “{one}”. That prompt is in the box to change and send; the other tab is as it was."));
                            p.paste_text(session::strip_image_note(&text));
                        }
                    }
                }
                HostDone::Said { pane, error, note, dirs } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane) {
                        if let Some(d) = dirs.as_ref().and_then(|d| d.as_array()) {
                            p.s.opts.add_dirs = d.iter().filter_map(|x| x.as_str()).map(String::from).collect();
                        }
                        p.s.note(if error { session::Kind::Error } else { session::Kind::Sys }, note);
                    }
                }
                HostDone::View { pane, line, got } => self.viewed_away(pane, line, got),
                HostDone::History { host, tab, blocks } => self.history_arrived(&host, tab, blocks),
                HostDone::Branch { from, account, cwd, id, text, before, blocks } => self.branch_ready(from, account, cwd, id, &text, before, blocks),
                HostDone::Failed(e) => self.host_error(&e),
                HostDone::Edit { pane, key, got, place } => self.edit_away(pane, key, got, place),
                HostDone::Note(n) => {
                    if let Some(p) = self.panes.get_mut(self.current) {
                        p.s.note(session::Kind::Sys, n);
                    }
                }
            }
            self.dirty = true;
        }
        let ready: Vec<(u64, bool)> = self.moving.iter().copied().filter(|(id, _)| self.panes.iter().find(|p| p.id == *id).is_none_or(|p| !p.s.busy)).collect();
        self.moving.retain(|m| !ready.contains(m));
        for (id, on) in ready {
            self.move_to_host(id, on);
        }
    }

    /// A host's tab, opened here (or the one already open on it).
    /// Open host `r`'s tab `tab` here (`front`: and switch to it; else behind the one in front).
    fn open_host_tab(&mut self, r: &Arc<host::Remote>, tab: u64, info: &serde_json::Value, front: bool) {
        if let Some(i) = self.panes.iter().position(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, r) && l.tab == tab)) {
            if front {
                self.page = None;
                self.switch(i);
            }
            return;
        }
        let name = info["account"].as_str().unwrap_or("");
        let cwd = PathBuf::from(info["cwd"].as_str().unwrap_or("~"));
        let mut s = if r.local() {
            // (Its account by name: a work tab's ! commands run in its sandbox here too.)
            let Some(a) = self.cfg.account(name).cloned() else {
                self.settings_error(&format!("There's no account {name} here."));
                return;
            };
            let mut s = Session::new(a, cwd, self.bin.clone(), self.waker.clone());
            prepare(&mut s, &self.cfg);
            s
        } else {
            // Another computer's: shown with an account of the same name (nothing of it is used
            // here), as work or not as it is there.
            let Some(mut a) = self.cfg.account(name).or_else(|| self.cfg.account(&self.cfg.default_account)).cloned() else { return };
            a.name = name.to_string();
            a.work = info["work"].as_bool().unwrap_or(false);
            Session::new(a, cwd, self.bin.clone(), self.waker.clone())
        };
        // (Its handoffs are its host's: what they ask comes from there.)
        (s.handoff_tool, s.scratch_tool, s.tab_tool) = (false, false, false);
        s.attach(r.link(tab));
        // A scratch chat there: kept or deleted there.
        s.scratch = info["scratch"] == true;
        s.kept = info["kept"] == true;
        s.scratch_name = info["name"].as_str().map(String::from);
        // (A handoff's scratch tab: named for its task.)
        s.topic = info["topic"].as_str().map(String::from);
        let mut p = Pane::new(s, self.waker.clone());
        if p.s.scratch && !p.s.kept {
            p.s.note(session::Kind::Sys, SCRATCH_NOTE);
        }
        self.panes.push(p);
        self.dirty = true;
        if front {
            self.page = None;
            self.switch(self.panes.len() - 1);
        }
        if info["resumed"].as_bool() == Some(true) {
            self.ask_history(r, tab);
        }
    }

    /// Host `r`'s tab `tab`, opened there for a tab's handoff: opened here too, once the host has
    /// said what it is (`front`: and shown; else behind).
    fn open_behind(&mut self, r: &Arc<host::Remote>, tab: u64, front: bool) {
        if let Some(i) = self.panes.iter().position(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, r) && l.tab == tab)) {
            if front {
                self.switch(i);
            }
            return;
        }
        let (tx, wake, host) = (self.host_tx.clone(), self.waker.clone(), r.ssh.clone());
        r.ask(serde_json::json!({"op": "list"}), move |a| {
            let Some(info) = a.ok().and_then(|v| v["tabs"].as_array()?.iter().find(|t| t["tab"].as_u64() == Some(tab)).cloned()) else { return };
            let _ = tx.send(HostDone::Behind { host, tab, info, front });
            wake();
        });
    }

    /// A host tab's conversation before it was resumed there, to put in front of what it has.
    fn ask_history(&self, r: &Arc<host::Remote>, tab: u64) {
        let (tx, wake, host) = (self.host_tx.clone(), self.waker.clone(), r.ssh.clone());
        let name: String = r.name().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        r.ask(serde_json::json!({"op": "history", "tab": tab}), move |a| {
            let Ok(v) = a else { return };
            // Read on a thread of its own (a long conversation takes a while), in a file of its
            // own (pictures in it are read from there when shown).
            let _ = std::thread::Builder::new().name("history".into()).spawn(move || {
                let text = v["text"].as_str().unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let dir = config::cache_dir().join("remote");
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(format!("{name}-{tab}-{}.jsonl", std::process::id()));
                if std::fs::write(&path, text).is_err() {
                    return;
                }
                let _ = tx.send(HostDone::History { host, tab, blocks: crate::history::load(&path) });
                wake();
            });
        });
    }

    /// A resumed host tab's conversation before it: in front of what it has.
    fn history_arrived(&mut self, host: &Option<String>, tab: u64, blocks: Vec<session::Block>) {
        if blocks.is_empty() {
            return;
        }
        let Some(r) = self.remote(host) else { return };
        let Some(i) = self.panes.iter().position(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, &r) && l.tab == tab)) else { return };
        let p = &mut self.panes[i];
        p.s.splice_front(0, blocks);
        p.s.version += 1;
    }

    fn settings_error(&mut self, e: &str) {
        if let Some(Page::Settings(st)) = &mut self.page {
            st.error(e);
        }
    }

    /// A host's answer that something failed: in Settings if it's open, else in the tab shown.
    fn host_error(&mut self, e: &str) {
        if let Some(Page::Settings(st)) = &mut self.page {
            st.error(e);
        } else if let Some(p) = self.panes.get_mut(self.current) {
            p.note(session::Kind::Sys, format!("⇄ {e}"));
        }
    }

    fn host_act(&mut self, h: settings::HostAct) {
        let hosts = self.hosts.clone();
        let at = |i: usize| hosts.get(i).cloned();
        match h {
            settings::HostAct::Start => {
                if !host::start_host(&self.bin) {
                    self.settings_error("The host didn't start: see host.log in Crud-Code's state folder.");
                }
                if let Some(r) = at(0) {
                    r.want();
                }
            }
            // Its tabs end with it: those open here close.
            settings::HostAct::Quit => {
                if let Some(r) = at(0) {
                    r.ask(serde_json::json!({"op": "stop"}), |_| {});
                    while let Some(i) = self.panes.iter().position(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, &r))) {
                        self.close_tab_now(i);
                    }
                }
            }
            settings::HostAct::Run(cmd) => self.run_in_terminal(&cmd),
            settings::HostAct::Retry(i) => {
                if let Some(r) = at(i) {
                    r.retry();
                }
            }
            settings::HostAct::Setup(i) => {
                let Some(addr) = at(i).and_then(|r| r.ssh.clone()) else { return };
                match host::setup_command(&addr) {
                    Ok(cmd) => self.run_in_terminal(&cmd),
                    Err(e) => self.settings_error(&e),
                }
            }
            settings::HostAct::Open { host, tab } => {
                let Some(r) = at(host) else { return };
                let info = r.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(tab)).unwrap_or_else(|| serde_json::json!({"tab": tab}));
                self.open_host_tab(&r, tab, &info, true);
            }
            settings::HostAct::Stop { host, tab } => {
                let Some(r) = at(host) else { return };
                self.end_on_host(&r, tab);
            }
        }
        self.dirty = true;
    }

    /// A command in your own terminal (at its prompt, for you to run).
    fn run_in_terminal(&mut self, cmd: &str) {
        let Some(a) = self.personal_account() else { return };
        if self.terms.put(None, &[], cmd) || (self.open_terminal(&a, &config::home(), &[], None) && self.terms.put(None, &[], cmd)) {
            self.show_terminals();
        }
    }

    /// /crud-control in tab `tab`.
    fn crud_control(&mut self, tab: usize, on: bool) {
        let Some(p) = self.panes.get_mut(tab) else { return };
        let say = match (on, p.s.hosted) {
            (true, Some(true)) => Some("⇄ This tab already runs on this computer's host. /crud-control off brings it back.".to_string()),
            (_, Some(false)) => Some(format!("⇄ This tab runs on {}.", p.s.remote_name.clone().unwrap_or_default())),
            (false, None) => Some("⇄ This tab runs here already.".to_string()),
            _ => None,
        };
        if let Some(m) = say {
            p.note(session::Kind::Sys, m);
            return;
        }
        if p.s.busy {
            p.note(session::Kind::Sys, "⇄ When this turn ends.");
            self.moving.push((p.id, on));
            return;
        }
        let id = p.id;
        self.move_to_host(id, on);
    }

    /// Tab `id` onto this computer's host (its conversation resumed there, the tab here following
    /// it), or back to an engine of its own.
    fn move_to_host(&mut self, id: u64, on: bool) {
        let Some(i) = self.panes.iter().position(|p| p.id == id) else { return };
        self.sync_hosts();
        let r = self.hosts[0].clone();
        let p = &mut self.panes[i];
        let sid = (!p.s.session_id.is_empty()).then(|| p.s.session_id.clone());
        if on {
            // This computer's host, started if there's none.
            let reached = match r.connect_now() {
                Ok(()) => Ok(()),
                Err(_) if host::start_host(&self.bin) => r.connect_now(),
                Err(_) => Err("it didn't start: see host.log in Crud-Code's state folder".to_string()),
            };
            if let Err(e) = reached {
                p.note(session::Kind::Error, format!("⇄ The host couldn't be reached: {e}"));
                return;
            }
            p.s.stop_engine();
            let asked = serde_json::json!({"op": "new", "account": p.s.account.name, "cwd": p.s.cwd, "resume": sid});
            match r.ask_now(asked) {
                Ok(v) => {
                    p.s.attach(r.link(v["tab"].as_u64().unwrap_or(0)));
                    p.note(
                        session::Kind::Sys,
                        "⇄ This tab runs on this computer's host now: closing the window doesn't stop it, and your other computers can open it (Settings › Hosts). /crud-control off brings it back.",
                    );
                }
                Err(e) => {
                    p.note(session::Kind::Error, format!("⇄ The host couldn't take it: {e}"));
                    p.s.start(sid, false);
                }
            }
        } else {
            let tab = p.s.host_tab();
            p.s.unhost();
            if let Some(tab) = tab {
                // (Going on here, in the same folder: a worktree the host made stays.)
                let _ = r.ask_now(serde_json::json!({"op": "close", "tab": tab, "moving": true}));
            }
            prepare(&mut p.s, &self.cfg);
            p.s.start(sid, false);
            p.note(session::Kind::Sys, "⇄ This tab runs here again.");
        }
        p.s.version += 1;
        self.dirty = true;
    }

    fn settings_effects(&mut self, fx: settings::SetFx) {
        if let Some(h) = fx.host.clone() {
            self.host_act(h);
        }
        if let Some(t) = &fx.copy {
            let _ = self.clipboard.set_clipboard_text(t);
            let _ = self.clipboard.set_primary_selection_text(t);
        }
        if let Some(o) = fx.preview_opacity
            && self.opacity_preview != Some(o)
        {
            self.opacity_preview = Some(o);
            self.retheme = true;
        }
        if fx.config_changed {
            let keep_bin = self.bin.clone();
            let was = (self.cfg.opacity, self.opacity_preview.take());
            let text_was = (
                self.cfg.text_colours_dark.take(),
                self.cfg.text_colours_light.take(),
                self.cfg.contrast.take(),
                self.cfg.custom_theme.take(),
                std::mem::take(&mut self.cfg.text_custom_dark),
                std::mem::take(&mut self.cfg.text_custom_light),
            );
            self.cfg = Config::load();
            self.sync_hosts();
            // (The tabs take it up as the window next wakes: now, if they're all idle.)
            (self.waker)();
            let text_is = (
                self.cfg.text_colours_dark.clone(),
                self.cfg.text_colours_light.clone(),
                self.cfg.contrast.clone(),
                self.cfg.custom_theme,
                self.cfg.text_custom_dark.clone(),
                self.cfg.text_custom_light.clone(),
            );
            if text_was != text_is {
                self.retheme = true;
            }
            self.bin = keep_bin;
            if !self.theme_fixed {
                let want = self.cfg.theme.clone().unwrap_or_else(|| "Crud-Code".into());
                if want != self.theme {
                    self.theme = want;
                    self.retheme = true;
                }
            }
            if was != (self.cfg.opacity, None) {
                self.retheme = true;
            }
            // The font size and the zoom, right away.
            let pt = self.cfg.font_size.filter(|s| (6.0..=48.0).contains(s)).unwrap_or(12.0);
            let font = !self.font_fixed && (pt - self.font_pt).abs() > 1e-3;
            let zoom = (self.cfg.zoom() - self.zoom).abs() > 1e-3;
            if font || zoom {
                if font {
                    self.font_pt = pt;
                }
                self.zoom = self.cfg.zoom();
                self.fonts = Fonts::new(&self.font, self.font_pt, UI_PT, self.cs());
                for p in &mut self.panes {
                    p.relayout();
                }
            }
        }
        for name in &fx.accounts_changed {
            for p in self.panes.iter_mut().filter(|p| &p.s.account.name == name) {
                p.s.refresh_settings();
            }
        }
        if let Some(path) = fx.open {
            platform::open(path.as_os_str());
        }
        if fx.close {
            self.page = None;
        }
    }

    fn set_pointer(&mut self, p: ui::Pointer) {
        // (Over a scrollbar it's plain, whatever's under that.)
        let p = if self.bar_at(self.hand.at).is_some() { ui::Pointer::Arrow } else { p };
        if self.pointer == Some(p) {
            return;
        }
        self.pointer = Some(p);
        let sys = match p {
            ui::Pointer::Arrow => sdl3::mouse::SystemCursor::Arrow,
            ui::Pointer::Text => sdl3::mouse::SystemCursor::IBeam,
            ui::Pointer::Hand => sdl3::mouse::SystemCursor::Hand,
            ui::Pointer::ResizeH => sdl3::mouse::SystemCursor::SizeWE,
        };
        if let Ok(c) = sdl3::mouse::Cursor::from_system(sys) {
            c.set();
            self.cursor = Some(c);
        }
    }

    /// Window pixel → grid cell (of the conversation's own grid, where that's drawn higher).
    fn cell_at(&self, x: f32, y: f32) -> (i32, i32) {
        let (cw, ch) = (self.fonts.m.cw.max(1) as f32, self.fonts.m.ch.max(1) as f32);
        let y = (y - self.grid_at.1) / ch;
        let up = match self.panes.get(self.current).and_then(|p| p.sheet()) {
            Some((_, shift, (y0, y1))) if self.front() == Front::Chat && y >= y0 as f32 && y < y1 as f32 => shift,
            _ => 0.0,
        };
        ((y + up).floor() as i32, ((x - self.grid_at.0) / cw).floor() as i32)
    }

    fn front(&self) -> Front {
        match self.page {
            _ if self.keys.is_some() || self.viewer.is_some() => Front::Other,
            None => Front::Chat,
            Some(Page::Terminal) => Front::Shell,
            _ => Front::Other,
        }
    }

    /// The scrollbar to take hold of at a place in the window.
    fn bar_at(&self, (x, y): (f32, f32)) -> Option<scroll::Bar> {
        self.bars.iter().rev().find(|b| b.grip.contains(x, y)).copied()
    }

    /// How a scrollbar is to be drawn, from where it last was.
    fn lit(&self, id: scroll::BarId) -> scroll::Lit {
        self.bars.iter().find(|b| b.id == id).map_or(scroll::Lit::Rest, |b| self.hand.lit(b))
    }

    /// The pointer on a scrollbar: taking hold of its thumb, and dragging it. True if it was the
    /// scrollbar's.
    fn bar_input(&mut self, inp: &Input) -> bool {
        // (The sidebar's edge, to resize it, is ahead of its scrollbar.)
        let edge = |x: f32| self.side_w > 0.0 && (x - self.side_w).abs() <= 4.0 * self.cs();
        match *inp {
            Input::Motion { x, y, held } => {
                let free = self.close_ask.is_none() && !self.side_drag && self.tab_drag.is_none() && self.side_tab_drag.is_none();
                let elsewhere = !free || (edge(x) && self.hand.held.is_none());
                self.hand.at = if elsewhere { (-1.0, -1.0) } else { (x, y) };
                let Some(id) = self.hand.held else { return false };
                if !held {
                    self.hand.held = None;
                    return false;
                }
                if let Some(b) = self.bars.iter().rev().find(|b| b.id == id).copied() {
                    self.scroll_bar(&b, b.offset_at(y - self.grab));
                }
                true
            }
            Input::Press { x, y, button: 1, .. } if self.close_ask.is_none() && !edge(x) => {
                let Some(b) = self.bar_at((x, y)) else { return false };
                self.stop_glide();
                (self.hand.held, self.grab) = (Some(b.id), b.grab(y));
                let (top, h) = b.thumb();
                if y < top || y >= top + h {
                    self.scroll_bar(&b, b.offset_at(y - self.grab));
                }
                true
            }
            Input::Release { button: 1, .. } => self.hand.held.take().is_some(),
            _ => false,
        }
    }

    /// Scroll what `b` is the scrollbar of to `offset`.
    fn scroll_bar(&mut self, b: &scroll::Bar, offset: f32) {
        use scroll::BarId;
        // (Moved again before it's next drawn: from here.)
        if let Some(b) = self.bars.iter_mut().rev().find(|x| x.id == b.id) {
            b.offset = offset;
        }
        match (b.id, &mut self.page) {
            (BarId::Chat, _) => {
                if let Some(p) = self.panes.get_mut(self.current) {
                    p.scroll_to(offset);
                }
            }
            (BarId::List(block, k), _) => {
                let by = (offset - b.offset) / self.cs();
                if let Some(p) = self.panes.get(self.current) {
                    panel::drag(p.blocks(), block, k, by);
                }
            }
            (BarId::Shell, _) => self.terms.scroll_to(offset),
            (BarId::Sidebar, _) => self.sidebar.scroll_to(offset),
            (BarId::Keys, _) => {
                if let Some(k) = &mut self.keys {
                    k.scroll_to(offset);
                }
            }
            (BarId::Page, Some(Page::Settings(st))) => st.scroll_to(offset),
            (BarId::Page, Some(Page::Launcher(l))) => l.scroll_to(offset),
            (BarId::Page, Some(Page::File(f, _))) => f.scroll_to(offset),
            (BarId::Commits, Some(Page::Git(g))) => g.scroll_list_to(offset),
            (BarId::Changes, Some(Page::Git(g))) => g.scroll_to(offset),
            _ => {}
        }
    }

    /// The wheel (or a touchpad) over what can scroll by parts of a row: a touchpad moves it as
    /// the fingers go, and lets it glide on after; a wheel's step moves it whole rows at once.
    fn glide_wheel(&mut self, under: Under, lines: f32, touchpad: bool, at: u64) {
        let now = Instant::now();
        let up = if self.cfg.reverse_scroll { -lines } else { lines };
        if up == 0.0 {
            return;
        }
        // (Its movements can be whole steps too, among the others.)
        let touchpad = touchpad || self.glide.at_it(now);
        if !touchpad || !self.gliding.is_some_and(|g| g.same(&under)) {
            self.stop_glide();
        }
        let px = up * scroll::STEP * self.density;
        if touchpad {
            self.gliding = Some(under);
            self.glide.moved(px, at, now);
            self.scroll_under(under, px);
        } else {
            let ch = self.fonts.m.ch.max(1) as f32;
            self.scroll_under(under, (px / ch).round().abs().max(1.0).copysign(px) * ch);
        }
    }

    /// Move what's `under` by `px` (up positive): false once it's at its end that way.
    fn scroll_under(&mut self, under: Under, px: f32) -> bool {
        self.dirty = true;
        let rows = px / self.fonts.m.ch.max(1) as f32;
        match under {
            Under::Chat(id) => self.panes.iter_mut().find(|p| p.id == id).is_some_and(|p| p.scroll_by(rows)),
            Under::Shell(_, (x, y)) => self.terms.scroll_by(rows, px / (scroll::STEP * self.density), x, y),
        }
    }

    /// A frame of what a touchpad left gliding, if it's still what's shown.
    fn glide_on(&mut self, now: Instant) {
        if !self.glide.active() {
            return;
        }
        let ch = self.fonts.m.ch.max(1) as f32;
        let place = match self.gliding {
            _ if self.hidden || self.close_ask.is_some() => None,
            Some(u @ Under::Chat(id)) if self.front() == Front::Chat => self.panes.get(self.current).filter(|p| p.id == id && p.scrolls()).map(|p| (u, Some(p.between()))),
            Some(u @ Under::Shell(id, _)) if self.front() == Front::Shell => self.terms.between().filter(|t| t.0 == id).map(|t| (u, t.1)),
            _ => None,
        };
        let Some((under, between)) = place else {
            self.stop_glide();
            return;
        };
        // (A program doing its own scrolling: rows of ours don't matter.)
        let by = match between {
            Some(part) => self.glide.tick(now, part * ch, ch),
            None => self.glide.tick(now, 0.0, 0.0),
        };
        if by != 0.0 && !self.scroll_under(under, by) {
            self.stop_glide();
        }
    }

    /// Stop it where it is, on a whole row.
    fn stop_glide(&mut self) {
        self.glide.stop();
        match self.gliding.take() {
            Some(Under::Chat(id)) => {
                if let Some(p) = self.panes.iter_mut().find(|p| p.id == id) {
                    p.settle();
                }
            }
            Some(Under::Shell(id, _)) => self.terms.settle_on(id),
            None => {}
        }
    }

    /// Do what a tab asked of the window.
    fn effects(&mut self, fx: Fx, tab: usize) {
        if let Some(on) = fx.crud_control {
            self.crud_control(tab, on);
        }
        if let Some(t) = fx.copy {
            let _ = self.clipboard.set_clipboard_text(&t);
            let _ = self.clipboard.set_primary_selection_text(&t);
        }
        if let Some(code) = fx.to_terminal {
            self.command_to_terminal(tab, &code);
        }
        if let Some(t) = fx.primary {
            let _ = self.clipboard.set_primary_selection_text(&t);
        }
        if fx.paste {
            match clipboard_paste() {
                Some(Clip::Image(media_type, data)) => self.panes[tab].paste_image(media_type, &data),
                // Copied in a file manager: as if dropped (images attached, the rest @ mentioned).
                Some(Clip::Files(files)) => {
                    for f in files {
                        self.panes[tab].drop_path(&f);
                    }
                }
                // Its text; with none (nor anything above), what it has, said.
                None => match self.clipboard.clipboard_text() {
                    Ok(t) if !t.is_empty() => self.panes[tab].paste_text(&t),
                    _ => {
                        let types = clipboard_types();
                        if !types.is_empty() {
                            self.panes[tab].s.note(session::Kind::Error, format!("Nothing on the clipboard that can be pasted here: it has {}.", types.join(", ")));
                        }
                    }
                },
            }
        }
        if fx.paste_text
            && let Ok(t) = self.clipboard.clipboard_text()
        {
            self.panes[tab].paste_text(&t);
        }
        if let Some((prompt, text)) = fx.branch.clone() {
            self.open_branch(tab, &prompt, &text);
        }
        if let Some(name) = fx.worktree.clone() {
            self.open_worktree(tab, &name);
        }
        if let Some((name, force)) = fx.worktree_remove.clone() {
            self.remove_worktree(tab, &name, force);
        }
        // (Another computer's tab: its files are looked at from here, not changed.)
        if let Some(p) = &fx.edit
            && self.panes.get(tab).is_some_and(|p| p.s.elsewhere())
        {
            self.view_file(tab, p, None, false);
        } else if let Some(p) = &fx.edit {
            self.edit_file(p);
            if let (Some(key), Some(Page::Settings(st))) = (fx.edit_at, &mut self.page) {
                st.editor_find_key(key);
            }
        }
        if let Some(key) = fx.edit_there {
            self.edit_there(tab, key);
        }
        if fx.settings {
            self.toggle_settings();
        }
        if let Some(sec) = fx.settings_at {
            if !matches!(self.page, Some(Page::Settings(_))) {
                self.toggle_settings();
            }
            if let Some(Page::Settings(st)) = &mut self.page {
                st.show_section(sec);
            }
        }
        if let Some(t) = fx.open_link {
            platform::open(std::ffi::OsStr::new(&t));
        }
        if let Some((path, line)) = fx.view {
            self.view_file(tab, &path, line, false);
        }
        if let Some((dir, changes)) = fx.git {
            self.open_git(tab, dir, changes);
        }
        if let Some(arg) = fx.add_dir {
            self.add_dir(tab, &arg);
        }
        if let Some((id, choice, show)) = fx.handoff {
            if self.panes.get(tab).and_then(|p| p.handoff.as_ref()).is_some_and(|h| h.kind == ui::AskKind::Door && h.id == id) {
                self.door_answer(id, choice);
            } else if let Some(p) = self.panes.get_mut(tab).filter(|p| p.host_ask)
                && let Some((r, t)) = p.s.link().map(|l| (l.remote.clone(), l.tab))
            {
                // Its host's: answered there (the next question, if any, comes from there; which one
                // this answers is said, for one answered elsewhere meanwhile).
                let kind = p.handoff.as_ref().map(|h| h.kind);
                ipc::answered(p);
                let (tx, wake, host, pane) = (self.host_tx.clone(), self.waker.clone(), r.ssh.clone(), p.id);
                r.ask(serde_json::json!({"op": "handoff", "tab": t, "handoff": id, "kind": kind, "choice": choice, "show": show}), move |a| {
                    let v = match a {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = tx.send(HostDone::Unsent { pane, ask: id, error: e });
                            wake();
                            return;
                        }
                    };
                    if let Some(to) = v["show"].as_u64() {
                        let _ = tx.send(HostDone::Started { host, tab: to, info: v["info"].clone(), branch: None });
                        wake();
                    }
                });
            } else {
                let open = self.handoffs.answer(&self.cfg, &mut self.panes, id, choice, show);
                self.open_for_handoffs(open);
            }
        }
        if fx.handoff_bg
            && let Some(p) = self.panes.get_mut(tab)
        {
            // Its host's tab: the handoff runs there.
            match p.s.link().map(|l| (l.remote.clone(), l.tab)) {
                Some((r, t)) => r.ask(serde_json::json!({"op": "background", "tab": t}), |_| {}),
                None => {
                    let id = p.id;
                    self.handoffs.background(&mut self.panes, id);
                }
            }
        }
        if let Some(t) = fx.crud {
            self.macro_start(&t, tab);
        }
        if let Some((only, task)) = fx.send
            && let Some(from) = self.panes.get(tab).map(|p| p.id)
        {
            if task.is_empty() {
                self.handoffs.where_to(&self.cfg, &mut self.panes, &self.mru, from, only.as_deref());
            } else {
                let open = self.handoffs.user_task(&self.cfg, &mut self.panes, &self.mru, from, only.as_deref(), task);
                self.open_for_handoffs(open);
            }
        }
        if fx.keys {
            self.keys = Some(keymap::Keys::new(keymap::Place::Tab));
        }
        if fx.close {
            self.close_tab(tab);
        }
    }

    /// Take in what every engine said; flash the window when a tab wants the user and they're
    /// elsewhere.
    fn pump_engines(&mut self, window: &mut sdl3::video::Window) {
        // The running sessions first: the launcher rebuilds its rows from them. Its own engines,
        // as they are now; while the list shows, it's kept current.
        {
            let mut run = self.running.borrow_mut();
            for p in &self.panes {
                for id in [&p.s.session_id, &p.s.engine_id] {
                    if !id.is_empty() && !run.own.contains(id) {
                        run.own.insert(id.clone());
                    }
                }
            }
            run.own_pids.clear();
            run.own_pids.extend(self.panes.iter().filter_map(|p| p.s.engine_pid()));
            if self.live_shown() && self.record && run.live_at.is_some() {
                run.keep_current(&self.bin, &self.cfg.accounts, self.waker.clone());
            }
            if run.pump() {
                self.dirty = true;
            }
        }
        let changed = match self.page.as_mut() {
            Some(Page::Settings(st)) => st.pump(),
            Some(Page::Launcher(l)) => l.pump(),
            Some(Page::File(f, _)) => f.pump(),
            Some(Page::Git(g)) => g.pump(),
            Some(Page::Terminal) | None => false,
        };
        if let Some(Page::File(f, _)) = self.page.as_mut()
            && let Some(out) = f.take_out()
        {
            self.file_out(out);
        }
        if let Some(Page::Settings(st)) = self.page.as_mut()
            && let Some(fx) = st.take_fx()
        {
            self.settings_effects(fx);
        }
        if changed {
            self.dirty = true;
        }
        // The terminals: what their shells drew, put on the clipboard, or ended.
        let shown = matches!(self.page, Some(Page::Terminal));
        let t = self.terms.pump();
        if let Some(c) = t.copy {
            let _ = self.clipboard.set_clipboard_text(&c);
        }
        if t.changed && shown {
            self.dirty = true;
        }
        if shown && (t.back || self.terms.shown().is_none()) {
            self.page = None;
            self.dirty = true;
        }
        // A root command Claude asked for ended: said in its tab (and if you're elsewhere, a
        // notification).
        for (owner, cmd, code) in t.roots {
            let Some(p) = self.panes.iter_mut().find(|p| p.id == owner) else { continue };
            let (kind, head, line) = if code == 0 {
                (session::Kind::Sys, "Done as root", format!("✓ `{cmd}` done"))
            } else {
                (session::Kind::Error, "Failed as root", format!("✗ `{cmd}` ended with exit {code} (its terminal is still open)"))
            };
            p.s.tell(ipc::Event::Note(kind, line));
            p.s.tell(ipc::Event::Notice(head.into(), cmd));
            self.dirty = true;
        }
        self.macro_tick(&t.marks);
        let mut wants = false;
        let mut notes = Vec::new();
        let mut first_msgs = Vec::new();
        let mut git_wanted = None;
        let mut reload = Vec::new();
        let mut behind = Vec::new();
        let mut show = None;
        for (i, p) in self.panes.iter_mut().enumerate() {
            p.s.auto_continue = self.cfg.auto_continue;
            p.s.suggestions = self.cfg.prompt_suggestions;
            if p.s.session_names != self.cfg.session_names {
                p.s.session_names = self.cfg.session_names;
                self.dirty = true;
            }
            p.s.agent_views = self.cfg.agent_views;
            let commands = (self.cfg.command_arrows, self.cfg.fold_commands);
            if (p.command_arrows, p.fold_commands) != commands {
                (p.command_arrows, p.fold_commands) = commands;
                self.dirty = true;
            }
            p.s.usage = self.cfg.usage_settings();
            p.s.extra_ok = self.cfg.extra_usage_ok(&p.s.account.name);
            p.s.set_tools_off(&self.cfg.tools_off);
            if !p.s.suggestions {
                p.s.suggestion = None;
            }
            if !p.s.auto_continue {
                p.s.cancel_continue();
            }
            let was = p.s.attention;
            if p.pump() {
                self.dirty = true;
            }
            // What its host told it (crate::ipc): a handoff's question, a tab opened for it. (A tab
            // here has its own asked and opened already.)
            if !p.s.events.is_empty() {
                self.dirty = true;
                for f in ipc::take(p, i == self.current && self.focused && self.page.is_none()) {
                    match (f, p.s.link()) {
                        (ipc::Follow::Open(tab, front), Some(l)) => behind.push((l.remote.clone(), tab, front)),
                        (ipc::Follow::Show(tab), _) => show = Some(tab),
                        _ => {}
                    }
                }
            } else if p.handoff.is_none() && p.host_q.is_some() {
                // (Its host's question, once what was asked here is answered.)
                ipc::take(p, false);
                self.dirty = true;
            }
            // A start's first message, once the engine has answered (as if typed and entered).
            if p.s.init.is_some()
                && let Some(t) = p.first_prompt.take()
            {
                p.paste_text(&t);
                first_msgs.push((i, p.key(Key::Enter, keys::Mods::default())));
                self.dirty = true;
            }
            // Claude's show_git: opened over its tab if that's the one in view, else said there.
            if let Some((dir, changes)) = p.s.git_wanted.take() {
                if i == self.current {
                    git_wanted = Some((i, dir, changes));
                } else {
                    let cmd = if changes { "/diff" } else { "/git" };
                    p.s.note(session::Kind::Sys, format!("Claude showed you the git page for {}: {cmd} {} opens it.", config::tilde(&dir), config::tilde(&dir)));
                }
            }
            if std::mem::take(&mut p.s.reload_history)
                && let Some(l) = p.s.link()
            {
                reload.push((l.remote.clone(), l.tab));
            }
            let notice = p.s.notice.take();
            // A sign-in page the user asked for (an MCP server's, from /mcp).
            if let Some(u) = p.s.open_url.take()
                && self.record
            {
                platform::open(std::ffi::OsStr::new(&u));
            }
            // A scratch tab's sessions are written down as soon as they have ids (to delete later).
            if p.s.scratch && !p.s.kept && p.s.link().is_none() && !p.s.session_id.is_empty() && !p.s.scratch_ids.contains(&p.s.session_id) {
                p.s.scratch_ids.push(p.s.session_id.clone());
                scratch::add_session(&p.s.cwd, &p.s.session_id);
            }
            if i == self.current && self.focused {
                p.s.attention = false;
            } else if p.s.attention && !was {
                wants = true;
            }
            // Only for what you're not looking at.
            if let Some((head, detail)) = notice
                && p.s.attention
                && !(i == self.current && self.focused)
            {
                notes.push(platform::Note { key: p.id, title: format!("{head} — {} ({})", p.s.title(), p.s.account.name), body: detail });
            }
        }
        for (i, fx) in first_msgs {
            self.effects(fx, i);
        }
        if let Some((i, dir, changes)) = git_wanted {
            self.open_git(i, Some(dir), changes);
        }
        for (r, tab) in reload {
            self.ask_history(&r, tab);
        }
        for (r, tab, front) in behind {
            self.open_behind(&r, tab, front);
        }
        if let Some(i) = show.and_then(|t| self.panes.iter().position(|p| p.id == t)) {
            self.switch(i);
            self.dirty = true;
        }
        // Working: busy and not waiting for an answer (a question left overnight shouldn't keep
        // the computer up).
        let working = self.panes.iter().any(|p| p.s.busy && p.s.perm.is_none());
        self.awake.set(self.record && self.cfg.keep_awake && working);
        if self.cfg.notifications && self.record {
            for n in notes {
                let (clicked, wake) = (self.clicked.clone(), self.waker.clone());
                let key = n.key;
                platform::notify(n, move |token| {
                    if let Ok(mut c) = clicked.lock() {
                        c.push((key, token));
                    }
                    wake();
                });
            }
        }
        // A notification was clicked: that tab, in front.
        let clicks: Vec<(u64, Option<String>)> = self.clicked.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
        for (id, token) in clicks {
            if let Some(i) = self.panes.iter().position(|p| p.id == id) {
                self.page = None;
                self.switch(i);
                self.dirty = true;
            }
            if !token.as_deref().is_some_and(|t| platform::activate(window, t)) {
                window.raise();
            }
        }
        self.host_tick();
        // Crud-Code started again: open what it asked for, here.
        let asked: Vec<instance::Request> = self.instance_rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for r in asked {
            self.open_request(r, window);
        }
        // Sandboxes asking for links and windows.
        self.pump_doors();
        // The plan's usage, as the newest tab of each account heard it.
        if self.share_usage() {
            self.dirty = true;
        }
        self.relayed_asks();
        self.open_asked();
        // Handoffs: new asks, cancellations, finished work turns.
        let open = self.handoffs.pump(&self.cfg, &mut self.panes, &self.mru);
        self.open_for_handoffs(open);
        // Claude asked what Crud-Code can do, or how it stands.
        for i in 0..self.panes.len() {
            for (req, rpc, view) in std::mem::take(&mut self.panes[i].s.about_calls) {
                let text = if view == "status" { about::status(&self.cfg, Some(&self.hosts), &self.panes[i].s) } else { about::features() };
                self.panes[i].s.mcp_answer(&req, &rpc, &text, false);
            }
        }
        if self.panes.iter().enumerate().any(|(i, p)| p.handoff.is_some() && (i != self.current || !self.focused)) || (self.terms.ask.is_some() && !self.focused) {
            wants = true;
        }
        if wants {
            let _ = window.flash(sdl3::video::FlashOperation::UntilFocused);
        }
        // Settings shows what the engines report; keep it current.
        if matches!(self.page, Some(Page::Settings(_))) {
            let live = self.live();
            if let Some(Page::Settings(st)) = self.page.as_mut() {
                st.update_live(live);
            }
        }
        self.keep_tabs();
    }

    /// Asks from sandboxes' doors: let through or refused as their account says, else shown in
    /// the tab or terminal they came from (one at a time there); refused when that's gone.
    fn pump_doors(&mut self) {
        while let Ok(a) = self.door_rx.try_recv() {
            match self.grant(&a) {
                config::Grant::Always => door_let(a),
                config::Grant::Never => {
                    let _ = a.reply.send(false);
                }
                config::Grant::Ask => {
                    self.door_next += 1;
                    self.door_asks.push((self.door_next, a));
                    self.dirty = true;
                }
            }
        }
        let mut i = 0;
        while i < self.door_asks.len() {
            let (id, door, work) = {
                let (id, a) = &self.door_asks[i];
                (*id, a.door, self.cfg.account(&a.account).is_some_and(|x| x.is_work()))
            };
            let pane = self.panes.iter().position(|p| p.s.door.as_ref().is_some_and(|d| d.id == door));
            let shell = self.terms.tabs.iter().position(|t| t.door.as_ref().is_some_and(|d| d.id == door));
            let (question, body, options) = door_prompt(&self.door_asks[i].1);
            match (pane, shell) {
                (Some(p), _) => {
                    let p = &mut self.panes[p];
                    if p.handoff.is_none() {
                        let tints = if options.len() == 2 { vec![Some(work), None] } else { vec![Some(work), Some(work), None] };
                        p.s.notice = Some(("Waiting for you".into(), question.clone()));
                        p.handoff = Some(ui::HandoffAsk { id, kind: ui::AskKind::Door, question, body, options, sel: 0, tints });
                        p.s.attention = true;
                        self.dirty = true;
                    }
                }
                (None, Some(t)) => {
                    if self.terms.ask.is_none() {
                        let shell = self.terms.tabs[t].id;
                        if let Some(owner) = self.terms.tabs[t].owner.and_then(|o| self.panes.iter_mut().find(|p| p.id == o)) {
                            owner.s.attention = true;
                        }
                        let question = match &self.door_asks[i].1.what {
                            door::What::Root { .. } => format!("Run as root: {body}?"),
                            _ => question.trim_start_matches("▌ ").to_string(),
                        };
                        self.terms.ask = Some(terminal::TermAsk { id, shell, question, options, at: Instant::now() });
                        self.dirty = true;
                    }
                }
                (None, None) => {
                    let (_, a) = self.door_asks.remove(i);
                    let _ = a.reply.send(false);
                    if self.terms.ask.as_ref().is_some_and(|t| t.id == id) {
                        self.terms.ask = None;
                    }
                    continue;
                }
            }
            i += 1;
        }
    }

    /// What `a`'s account says about what it asks.
    fn grant(&self, a: &door::Asked) -> config::Grant {
        let Some(acct) = self.cfg.account(&a.account) else { return config::Grant::Never };
        let sb = self.cfg.sandbox_for(acct);
        match a.what {
            door::What::Link(_) => sb.links,
            door::What::Window => sb.windows,
            door::What::Root { .. } => config::Grant::Ask,
        }
    }

    /// Door ask `id` answered: 0 let it through, 1 always (for its account, saved), else not.
    fn door_answer(&mut self, id: u64, choice: usize) {
        for p in &mut self.panes {
            if p.handoff.as_ref().is_some_and(|h| h.kind == ui::AskKind::Door && h.id == id) {
                p.handoff = None;
            }
        }
        if self.terms.ask.as_ref().is_some_and(|a| a.id == id) {
            self.terms.ask = None;
        }
        self.dirty = true;
        let Some(at) = self.door_asks.iter().position(|(i, _)| *i == id) else { return };
        let (_, a) = self.door_asks.remove(at);
        if let door::What::Root { .. } = a.what {
            if choice == 0 {
                self.run_outside(a);
            } else {
                let _ = a.reply.send(false);
            }
            return;
        }
        if choice == 1 {
            let key = match a.what {
                door::What::Link(_) => "links",
                _ => "windows",
            };
            match settings::set_grant(&config::config_path(), &self.cfg, &a.account, key, config::Grant::Always) {
                Ok(()) => {
                    self.cfg = Config::load();
                    // The same asks from its account waiting behind this one go through too.
                    let mut k = 0;
                    while k < self.door_asks.len() {
                        if self.grant(&self.door_asks[k].1) == config::Grant::Always {
                            let (_, b) = self.door_asks.remove(k);
                            door_let(b);
                        } else {
                            k += 1;
                        }
                    }
                }
                Err(e) => {
                    if let Some(p) = self.panes.get_mut(self.current) {
                        p.toast(format!("Not saved: {e}"));
                    }
                }
            }
        }
        if choice <= 1 {
            door_let(a);
        } else {
            let _ = a.reply.send(false);
        }
    }

    /// A sandbox's root command let through: run outside, in a terminal beside where it came from
    /// (its tab's terminals, or the asking terminal's), shown.
    fn run_outside(&mut self, a: door::Asked) {
        let door::Asked { door: id, account, what, reply, done } = a;
        let door::What::Root { argv, cwd } = what else { return };
        let from = match self.panes.iter().find(|p| p.s.door.as_ref().is_some_and(|d| d.id == id)) {
            Some(p) => Some((Some(p.id), true)),
            None => self.terms.tabs.iter().find(|t| t.door.as_ref().is_some_and(|d| d.id == id)).map(|t| (t.owner, false)),
        };
        let (Some((owner, back)), Some(acct), Some(done)) = (from, self.cfg.account(&account).cloned(), done) else {
            let _ = reply.send(false);
            return;
        };
        match self.terms.open_outside(&acct, &cwd, owner, &argv, done, back) {
            Ok(()) => {
                let _ = reply.send(true);
                self.show_terminals();
            }
            Err(e) => {
                let _ = reply.send(false);
                if let Some(p) = self.panes.get_mut(self.current) {
                    p.toast(e);
                }
            }
        }
    }

    /// With the reopen switch on: the tabs as they are now, kept when they've changed.
    fn keep_tabs(&mut self) {
        if !self.record || !self.reopen.on {
            return;
        }
        // (A host's tabs are the host's: opened here again, they'd be a second engine on them.)
        let tabs: Vec<reopen::Saved> = self
            .panes
            .iter()
            .filter(|p| p.s.hosted.is_none())
            .map(|p| reopen::Saved { account: p.s.account.name.clone(), cwd: p.s.cwd.clone(), session: p.s.session_id.clone(), remote: p.s.remote.kept() })
            .collect();
        let current = self.current.min(tabs.len().saturating_sub(1));
        if tabs != self.reopen.tabs || current != self.reopen.current {
            (self.reopen.tabs, self.reopen.current) = (tabs, current);
            reopen::save(&self.reopen);
        }
    }

    /// The title bar's switch: reopening the tabs at start, on or off.
    fn toggle_reopen(&mut self) {
        self.reopen.on = !self.reopen.on;
        self.chrome.reopen = self.reopen.on;
        if !self.reopen.on {
            self.reopen.tabs.clear();
        }
        if self.record {
            reopen::save(&self.reopen);
        }
        self.keep_tabs();
        let say = if self.reopen.on { "Your tabs reopen when Crud-Code starts" } else { "Tabs won't reopen at start" };
        if let Some(p) = self.panes.get_mut(self.current) {
            p.toast(say);
        }
        self.dirty = true;
    }

    /// At start: the tabs kept last time, in their folders and accounts, each on its
    /// conversation (those whose folder or account is gone are left out).
    fn reopen_tabs(&mut self) {
        let kept = self.reopen.clone();
        for t in &kept.tabs {
            let Some(account) = self.cfg.account(&t.account).cloned() else { continue };
            if !t.cwd.is_dir() {
                continue;
            }
            let had = self.panes.len();
            if t.session.is_empty() {
                self.spawn_tab(account, t.cwd.clone());
            } else {
                self.open_resumed(account, t.cwd.clone(), &t.session);
            }
            // Remote Control as it was (off, what's said here wouldn't reach the app).
            if self.panes.len() > had
                && let Some(p) = self.panes.last_mut()
            {
                p.s.remote.keep(t.remote);
            }
        }
        if !self.panes.is_empty() {
            self.switch(kept.current.min(self.panes.len() - 1));
        }
    }

    /// Whole wheel steps from a (possibly fractional) wheel delta. Touchpads and smooth-scrolling
    /// wheels send a fraction of a step per event; rounding each one alone gives nothing at all.
    /// What a click at (x, y) on a panel does (a list's window only takes the wheel).
    fn panel_click(&self, x: f32, y: f32) -> Option<panel::Hit> {
        self.panel_hits.iter().find(|h| h.r.contains(x, y) && !matches!(h.act, panel::Act::Scroll(_))).copied()
    }

    fn wheel_lines(&mut self, lines: f32) -> i32 {
        let lines = if self.cfg.reverse_scroll { -lines } else { lines };
        if lines.signum() != self.wheel_acc.signum() {
            self.wheel_acc = 0.0;
        }
        self.wheel_acc += lines;
        // (Ten tenths add up to 0.99999994 in f32.)
        let n = (self.wheel_acc + 1e-3_f32.copysign(self.wheel_acc)).trunc();
        self.wheel_acc -= n;
        n as i32
    }

    fn switch(&mut self, i: usize) {
        if self.panes.is_empty() {
            return;
        }
        self.current = i.min(self.panes.len() - 1);
        self.panes[self.current].s.attention = false;
        let id = self.panes[self.current].id;
        self.mru.retain(|t| *t != id);
        self.mru.push(id);
    }

    /// `/crud <name> [args]` typed in tab `tab` (`/crud stop`: the one running stops).
    fn macro_start(&mut self, typed: &str, tab: usize) {
        let words = macros::words(typed);
        let Some(name) = words.first().cloned() else { return };
        if name == "stop" && self.macro_run.is_some() {
            return self.macro_end(Err("stopped".into()));
        }
        self.dirty = true;
        let Some(p) = self.panes.get_mut(tab) else { return };
        if let Some(r) = &self.macro_run {
            p.s.note(session::Kind::Error, format!("/crud {} is still running (/crud stop stops it)", r.name));
            return;
        }
        let Some(m) = self.cfg.macros.iter().find(|m| m.name == name) else {
            p.s.note(session::Kind::Error, format!("No macro “{name}”: /crud lists them; Settings › Macros makes them."));
            return;
        };
        self.macro_seq += 1;
        self.macro_run = Some(MacroRun { name, steps: m.steps.clone(), at: 0, args: words[1..].to_vec(), tab: p.id, wait: MacroWait::No, seq: self.macro_seq });
        self.macro_step();
    }

    /// The macro's steps, in order, until one has to be waited for or the last is done.
    fn macro_step(&mut self) {
        loop {
            let Some(r) = self.macro_run.as_mut() else { return };
            if r.wait != MacroWait::No {
                return;
            }
            let Some(step) = r.steps.get(r.at).cloned() else { return self.macro_end(Ok(())) };
            r.at += 1;
            let (n, tab, seq, args, name) = (r.at, r.tab, r.seq, r.args.clone(), r.name.clone());
            let Some(i) = self.panes.iter().position(|p| p.id == tab) else { return self.macro_end(Err("its tab closed".into())) };
            self.dirty = true;
            let wait = match step {
                macros::Step::Tab { account, folder } => {
                    let a = if account.trim().is_empty() { Some(self.panes[i].s.account.clone()) } else { self.cfg.account(account.trim()).cloned() };
                    let Some(a) = a else { return self.macro_end(Err(format!("step {n}: there's no account “{account}”"))) };
                    let to = if folder.trim().is_empty() {
                        match self.spawn_scratch(a, None, None) {
                            Ok(id) => id,
                            Err(e) => return self.macro_end(Err(format!("step {n}: no scratch folder ({e})"))),
                        }
                    } else {
                        let dir = config::expand(folder.trim());
                        if !dir.is_dir() {
                            return self.macro_end(Err(format!("step {n}: there's no folder {}", folder.trim())));
                        }
                        let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                        // (One on this computer, already open there.)
                        let open = self.panes.iter().find(|p| p.s.account.name == a.name && p.s.link().is_none_or(|l| l.local()) && (p.s.cwd == dir || p.s.cwd == real));
                        match open {
                            Some(p) => p.id,
                            None => {
                                self.new_tab(a, dir);
                                self.panes[self.current].id
                            }
                        }
                    };
                    if let Some(j) = self.panes.iter().position(|p| p.id == to) {
                        self.switch(j);
                    }
                    self.page = None;
                    if let Some(r) = self.macro_run.as_mut() {
                        r.tab = to;
                    }
                    MacroWait::No
                }
                macros::Step::Type(text) => {
                    let line = macros::fill(&text, &args);
                    if line.trim_start().starts_with("/crud") {
                        return self.macro_end(Err(format!("step {n}: a macro doesn't run macros")));
                    }
                    if i != self.current {
                        self.switch(i);
                    }
                    self.page = None;
                    let fx = self.panes[i].run_line(&line);
                    self.effects(fx, i);
                    // A message: Claude's reply comes before the next step.
                    if self.panes.iter().any(|p| p.id == tab && p.s.busy) { MacroWait::Reply } else { MacroWait::No }
                }
                macros::Step::Run(lines) => {
                    let (a, cwd) = (self.panes[i].s.account.clone(), self.panes[i].s.cwd.clone());
                    let dirs = self.added_dirs(i);
                    let key = (name, tab);
                    let token = format!("{seq}.{n}");
                    let script = |terms: &terminal::Terminals, id: u64| macros::script(&lines, &args, &token, !terms.remote(id) && terminal::user_shell().ends_with("fish"));
                    // Its terminal from before, unless that's gone or busy with a program; else
                    // a new one.
                    let kept = self.macro_shells.get(&key).copied().filter(|&id| {
                        let s = script(&self.terms, id);
                        self.terms.run_in(id, &dirs, &s)
                    });
                    let shell = match kept {
                        Some(id) => id,
                        None => {
                            let opened = self.open_tab_terminal(i, &a, &cwd, Some(tab)).then(|| self.terms.newest()).flatten();
                            let Some(id) = opened else { return self.macro_end(Err(format!("step {n}: no terminal"))) };
                            let s = script(&self.terms, id);
                            if !self.terms.run_in(id, &dirs, &s) {
                                return self.macro_end(Err(format!("step {n}: its terminal didn't take it")));
                            }
                            self.macro_shells.insert(key, id);
                            id
                        }
                    };
                    if i != self.current {
                        self.switch(i);
                    }
                    self.show_terminals();
                    MacroWait::Run(shell, token)
                }
            };
            if let Some(r) = self.macro_run.as_mut() {
                r.wait = wait;
            }
        }
    }

    /// What the running macro waits for, come (or gone): its next step.
    fn macro_tick(&mut self, marks: &[(u64, String, i32)]) {
        let Some(r) = self.macro_run.as_ref() else { return };
        let done = match &r.wait {
            MacroWait::No => return,
            MacroWait::Run(shell, token) => match marks.iter().find(|(s, t, _)| s == shell && t == token) {
                Some((_, _, 0)) => Ok(()),
                Some((_, _, rc)) => Err(format!("step {} ended with exit {rc}", r.at)),
                None if self.terms.alive(*shell) => return,
                None => Err("its terminal closed".into()),
            },
            MacroWait::Reply => match self.panes.iter().find(|p| p.id == r.tab) {
                Some(p) if p.s.busy => return,
                Some(_) => Ok(()),
                None => Err("its tab closed".into()),
            },
        };
        match done {
            Ok(()) => {
                if let Some(r) = self.macro_run.as_mut() {
                    r.wait = MacroWait::No;
                }
                self.macro_step();
            }
            Err(e) => self.macro_end(Err(e)),
        }
    }

    /// The running macro is done (Err: stopped, and why): said in the tab it ended in.
    fn macro_end(&mut self, how: Result<(), String>) {
        let Some(r) = self.macro_run.take() else { return };
        self.dirty = true;
        let i = self.panes.iter().position(|p| p.id == r.tab).unwrap_or(self.current);
        let Some(p) = self.panes.get_mut(i) else { return };
        match how {
            Ok(()) => p.s.note(session::Kind::Sys, format!("✓ /crud {} done", r.name)),
            Err(e) => p.s.note(session::Kind::Error, format!("✗ /crud {} stopped: {e}", r.name)),
        }
    }

    /// The plan's usage, the same in every tab of an account (on a computer): the newest any of
    /// them heard; asked for again every few minutes while they're idle (a turn's own rate-limit
    /// events keep a busy one current). True if a tab's meters changed.
    fn share_usage(&mut self) -> bool {
        const EVERY: Duration = Duration::from_secs(300);
        type Key = (Option<String>, String);
        let key = |p: &Pane| -> Key { (p.s.remote_name.clone(), p.s.account.name.clone()) };
        let mut newest: std::collections::HashMap<Key, (Instant, Option<protocol::Window>, Option<protocol::Window>)> = std::collections::HashMap::new();
        for p in &self.panes {
            if let Some(at) = p.s.usage_at
                && newest.get(&key(p)).is_none_or(|n| n.0 < at)
            {
                newest.insert(key(p), (at, p.s.five_hour, p.s.seven_day));
            }
        }
        let mut changed = false;
        for p in &mut self.panes {
            if let Some(&(at, five, seven)) = newest.get(&key(p))
                && p.s.usage_at.is_none_or(|a| a < at)
            {
                (p.s.five_hour, p.s.seven_day, p.s.usage_at) = (five.or(p.s.five_hour), seven.or(p.s.seven_day), Some(at));
                p.s.version += 1;
                changed = true;
            }
        }
        // Due again: asked in one idle tab of the account (the one in front if it's one).
        let now = Instant::now();
        let order: Vec<usize> = std::iter::once(self.current).chain(0..self.panes.len()).filter(|&i| i < self.panes.len()).collect();
        for (k, (at, ..)) in newest {
            let last = self.usage_asked.get(&k).map_or(at, |&a| a.max(at));
            if now.duration_since(last) < EVERY {
                continue;
            }
            if let Some(&i) = order.iter().find(|&&i| key(&self.panes[i]) == k && self.panes[i].s.alive && !self.panes[i].s.busy && self.panes[i].s.init.is_some()) {
                self.panes[i].s.ask_usage();
                self.usage_asked.insert(k, now);
            }
        }
        changed
    }

    /// ask_tab calls naming a host's tab that isn't open here (only listed): it's opened, behind,
    /// and the call waits until the tab has caught up with its host (whether it's in a turn is
    /// known then), then goes on as any.
    fn open_asked(&mut self) {
        let now = Instant::now();
        // Caught up (its conversation's start heard), or new there (nothing to hear).
        let ready = |p: &Pane, at: Instant| !p.s.session_id.is_empty() || now.duration_since(at) > Duration::from_secs(2);
        let mut i = 0;
        while i < self.held_asks.len() {
            let (from, _, to, at) = &self.held_asks[i];
            match (self.panes.iter().position(|p| p.id == *from), self.panes.iter().find(|p| p.id == *to)) {
                (Some(f), Some(t)) if ready(t, *at) => {
                    let (_, c, ..) = self.held_asks.remove(i);
                    self.panes[f].s.mcp_calls.push(c);
                }
                // (The tab that asked is gone; or the one opened closed again: said as for any.)
                (None, _) => drop(self.held_asks.remove(i)),
                (Some(f), None) => {
                    let (_, c, ..) = self.held_asks.remove(i);
                    self.panes[f].s.mcp_calls.push(c);
                }
                _ => i += 1,
            }
        }
        let mut open: Vec<(usize, session::McpCall, Arc<host::Remote>, u64, serde_json::Value)> = Vec::new();
        for f in 0..self.panes.len() {
            if !self.panes[f].s.mcp_calls.iter().any(|c| c.peer) {
                continue;
            }
            let (from, account) = (self.panes[f].id, self.panes[f].s.account.name.clone());
            for c in std::mem::take(&mut self.panes[f].s.mcp_calls) {
                let name = c.tab.clone().unwrap_or_default();
                let missing = c.peer && matches!(handoff::tab_named(&self.panes, from, &self.panes[f].s.account, &name), handoff::Found::None(_));
                match self.host_tab_named(&account, &name).filter(|_| missing) {
                    Some((r, tab, info)) => open.push((f, c, r, tab, info)),
                    None => self.panes[f].s.mcp_calls.push(c),
                }
            }
        }
        for (f, c, r, tab, info) in open {
            let from = self.panes[f].id;
            self.open_host_tab(&r, tab, &info, false);
            match self.panes.iter().find(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, &r) && l.tab == tab)) {
                Some(t) => self.held_asks.push((from, c, t.id, now)),
                None => self.panes[f].s.mcp_calls.push(c),
            }
        }
    }

    /// A connected host's tab on `account`, not open here, that ask_tab's `name` names: its title,
    /// or its title and the computer (`name@computer`).
    fn host_tab_named(&self, account: &str, name: &str) -> Option<(Arc<host::Remote>, u64, serde_json::Value)> {
        let is = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
        let mut hits = Vec::new();
        for r in &self.hosts {
            for t in r.tabs() {
                let Some(tab) = t["tab"].as_u64() else { continue };
                if t["account"] != account || self.panes.iter().any(|p| p.s.link().is_some_and(|l| Arc::ptr_eq(&l.remote, r) && l.tab == tab)) {
                    continue;
                }
                let titled = |n: &str| ["title", "plain", "named"].iter().any(|k| t[*k].as_str().is_some_and(|x| is(x, n)));
                let on = |c: &str| if r.local() { is(c, "here") || is(c, &host::own_name()) } else { is(c, &r.name()) };
                if titled(name) || name.rsplit_once('@').is_some_and(|(n, c)| titled(n) && on(c)) {
                    hits.push((r.clone(), tab, t.clone()));
                }
            }
        }
        // (Two of that name: the call says which, from the open ones.)
        if hits.len() == 1 { hits.pop() } else { None }
    }

    /// ask_tab calls hosts handed over (naming tabs they don't have): each the call of the tab
    /// here showing the one that asked, for the handoffs (answered through its host); or, no tab
    /// here showing it, refused back there.
    fn relayed_asks(&mut self) {
        for r in &self.hosts {
            for (tab, c) in r.take_asks() {
                let at = self.panes.iter().position(|p| p.s.link().is_some_and(|l| l.tab == tab && Arc::ptr_eq(&l.remote, r)));
                let (request_id, rpc_id) = (c["request_id"].as_str().unwrap_or("").to_string(), c["rpc_id"].clone());
                let call = |p: &ui::Pane| -> Result<session::McpCall, String> {
                    let (tab, task, files, background) = session::tab_call(&c)?;
                    Ok(session::McpCall {
                        request_id: request_id.clone(),
                        rpc_id: rpc_id.clone(),
                        task,
                        tab: Some(tab),
                        engine: p.s.engine_gen,
                        background,
                        peer: true,
                        files,
                        relayed: true,
                        ..Default::default()
                    })
                };
                match at {
                    Some(i) => match call(&self.panes[i]) {
                        Ok(c) => self.panes[i].s.mcp_calls.push(c),
                        Err(why) => {
                            let c = session::McpCall { request_id, rpc_id, relayed: true, ..Default::default() };
                            self.panes[i].s.mcp_result(&c, &why, true);
                        }
                    },
                    // (Closed here meanwhile.)
                    None => {
                        let rpc = serde_json::json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"content": [{"type": "text", "text": "The Crud-Code window it was handed to doesn't show this tab any more: ask again."}], "isError": true}});
                        r.send_line(tab, &protocol::mcp_reply(&request_id, rpc));
                    }
                }
            }
        }
    }

    /// Open the tabs handoffs need (in the background unless the user asked to see them) and give
    /// each its task.
    fn open_for_handoffs(&mut self, open: Vec<handoff::Open>) {
        for o in open {
            let tab = match o.folder {
                Some(folder) => self.spawn_tab(o.account, folder),
                // (Not shown: the tab that asked stays in front.)
                None => match self.spawn_scratch(o.account, o.model, o.topic) {
                    Ok(tab) => tab,
                    Err(e) => {
                        self.handoffs.failed(&self.cfg, o.id, &mut self.panes, format!("Crud-Code couldn't make a scratch folder: {e}"));
                        continue;
                    }
                },
            };
            let id = o.id;
            self.handoffs.started(id, &mut self.panes, tab);
            if self.handoffs.switch_to == Some(u64::MAX) {
                self.handoffs.switch_to = Some(tab);
            }
        }
        if let Some(t) = self.handoffs.switch_to.take()
            && let Some(i) = self.panes.iter().position(|p| p.id == t)
        {
            self.page = None;
            self.switch(i);
        }
        self.dirty = true;
    }

    /// `/add-dir <path>`: the engine restarts with the folder (and the sandbox lets it in), back
    /// in the same conversation.
    fn add_dir(&mut self, tab: usize, arg: &str) {
        let Some(p) = self.panes.get_mut(tab) else { return };
        // A host's tab: checked and added there (its folders, its sandbox rules).
        if let Some(l) = p.s.link() {
            let (r, t, id) = (l.remote.clone(), l.tab, p.id);
            let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
            r.ask(serde_json::json!({"op": "add_dir", "tab": t, "path": arg}), move |a| {
                let _ = tx.send(match a {
                    Ok(v) => HostDone::Said { pane: id, error: v["error"] == true, note: v["note"].as_str().unwrap_or("").to_string(), dirs: Some(v["dirs"].clone()) },
                    Err(e) => HostDone::Said { pane: id, error: true, note: e, dirs: None },
                });
                wake();
            });
            return;
        }
        let (error, note) = add_dir_to(&self.cfg, &mut p.s, arg);
        p.s.note(if error { session::Kind::Error } else { session::Kind::Sys }, note);
        self.dirty = true;
    }

    /// Quitting: scratch tabs not kept go with the app (here, not on a thread: the process ends).
    fn quit_scratch(&mut self) {
        for p in std::mem::take(&mut self.panes) {
            if p.s.scratch && !p.s.kept && p.s.link().is_none() {
                let folder = p.s.cwd.clone();
                drop(p);
                scratch::discard(&folder);
            }
        }
    }

    /// A kept scratch chat, back where it left off (on its own account).
    /// What a later start of Crud-Code asked for (its folder, a scratch chat, the launcher,
    /// settings), opened here; then the window comes to the front.
    /// The window's close: with tabs working and keep_running on, the window goes and they carry
    /// on (Crud-Code started again brings it back, as it was); else Crud-Code quits. Ctrl+Q and
    /// the menu's Quit always quit.
    fn close_window(&mut self, window: &mut sdl3::video::Window) {
        if self.cfg.keep_running && self.instance_rx.is_some() && self.panes.iter().any(|p| p.s.alive && p.s.hosted.is_none()) {
            window.hide();
            self.hidden = true;
        } else {
            self.quit = true;
        }
    }

    fn open_request(&mut self, r: instance::Request, window: &mut sdl3::video::Window) {
        // Back from hiding: the window as it was, unless something else was asked for.
        if std::mem::take(&mut self.hidden) {
            window.show();
            window.raise();
            self.reshadow = true;
            self.dirty = true;
            if r.dir.is_none() && r.resume.is_none() && !r.cont && !r.scratch && !r.settings {
                return;
            }
        }
        let account = r.account.as_deref().and_then(|n| self.cfg.account(n).cloned());
        if r.settings {
            if !matches!(self.page, Some(Page::Settings(_))) {
                self.toggle_settings();
            }
        } else if r.scratch {
            if let Some(a) = account.or_else(|| self.cfg.account(&self.cfg.default_account).cloned()) {
                self.new_scratch(a);
            }
        } else if let Some(dir) = r.dir.filter(|d| d.is_dir() && !r.pick) {
            let a = account.unwrap_or_else(|| self.cfg.account_for(&dir).clone());
            self.page = None;
            if r.cont || r.resume.is_some() || r.model.is_some() || r.start.any() {
                if self.record {
                    launcher::remember(&a.name, &dir);
                }
                let mut s = Session::new(a, dir, self.bin.clone(), self.waker.clone());
                apply_start(&mut s, &self.cfg, r.model.clone(), &r.start);
                prepare(&mut s, &self.cfg);
                s.start(None, false);
                let mut p = Pane::new(s, self.waker.clone());
                p.pending_name = r.start.name.clone();
                p.first_prompt = r.start.prompt.clone();
                if r.cont || r.resume.is_some() {
                    p.resume_at_start(r.resume.as_deref());
                }
                self.panes.push(p);
                self.switch(self.panes.len() - 1);
            } else {
                self.new_tab(a, dir);
            }
        } else {
            self.open_launcher();
            if let (Some(n), Some(Page::Launcher(l))) = (&r.account, &mut self.page) {
                l.prefer(n);
            }
        }
        if window.is_minimized() {
            window.restore();
        }
        if !r.token.as_deref().is_some_and(|t| platform::activate(window, t)) {
            window.raise();
        }
        self.dirty = true;
    }

    /// Show the sidebar (the tabs go into ☰ first), or hide it (the window shrinks back, then the
    /// tabs come out). Showing it asks again what's running on this computer.
    fn toggle_sidebar(&mut self, window: &mut sdl3::video::Window) {
        self.sidebar.hover = None;
        self.sidebar.focused = false;
        match self.side {
            Side::Closed => {
                self.side = Side::Opening;
                self.chrome.put_away(true);
                self.running.borrow_mut().load_live(&self.bin, &self.cfg.accounts, self.waker.clone());
            }
            // Changed its mind while the tabs were going: they come back.
            Side::Opening => {
                self.side = Side::Closed;
                self.chrome.put_away(false);
            }
            Side::Open { content: Some(c), .. } if !self.maximized => {
                let (_, hp) = window.size();
                self.resize_window(window, (c / self.density).round().max(config::MIN_WINDOW.0 as f32) as u32, hp);
                self.side = Side::Shrinking { asked: Instant::now(), content: c };
            }
            Side::Open { .. } => {
                self.side = Side::Closed;
                self.chrome.put_away(false);
            }
            // Waiting on the window: a moment.
            Side::Growing { .. } | Side::Shrinking { .. } => {}
        }
        // Kept for next time (not a snapshot's).
        if self.record {
            sidebar::save(self.sidebar.width_pt, matches!(self.side, Side::Opening | Side::Growing { .. } | Side::Open { .. }));
        }
        self.dirty = true;
    }

    /// The running sessions are on screen (the sidebar, or the Sessions page's Running view).
    fn live_shown(&self) -> bool {
        !matches!(self.side, Side::Closed) || matches!(&self.page, Some(Page::Launcher(l)) if l.showing_running())
    }

    /// Ctrl+Shift+B: show the sidebar and go to it; shown, go to it; in it, hide it.
    fn sidebar_key(&mut self, window: &mut sdl3::video::Window) {
        match self.side {
            Side::Closed => {
                self.toggle_sidebar(window);
                self.sidebar.focus(self.current);
            }
            Side::Open { .. } if !self.sidebar.focused => self.sidebar.focus(self.current),
            _ => self.toggle_sidebar(window),
        }
        self.dirty = true;
    }

    /// A sidebar row chosen (a click, or Enter): a tab, closing one, a new tab, a copy of a
    /// session running here. Anything but closing goes on to what was chosen.
    fn sidebar_act(&mut self, act: sidebar::Act) {
        if !matches!(act, sidebar::Act::Close(_) | sidebar::Act::EndHost(..)) {
            self.sidebar.focused = false;
        }
        match act {
            sidebar::Act::Close(i) => self.ask_close_tab(i, closing::From::Sidebar),
            sidebar::Act::EndHost(hi, tab) => {
                let Some(r) = self.hosts.get(hi) else { return };
                let info = r.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(tab)).unwrap_or_default();
                let name = host::tab_title(&info, self.cfg.session_names);
                self.close_ask = Some(closing::Ask::new(closing::What::Host(hi, tab), closing::From::Sidebar, &name).ending(false));
            }
            sidebar::Act::Terminal(i) => self.tab_terminal(i),
            sidebar::Act::Tab(i) => {
                if self.page_kept() {
                    return;
                }
                self.page = None;
                self.keys = None;
                self.viewer = None;
                self.switch(i);
            }
            sidebar::Act::New => self.open_launcher_on(None),
            sidebar::Act::NewOn(hi) => {
                let r = self.hosts.get(hi).cloned();
                self.open_launcher_on(r);
            }
            sidebar::Act::HostTab(hi, tab) => {
                if self.page_kept() {
                    return;
                }
                let Some(r) = self.hosts.get(hi).cloned() else { return };
                let info = r.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(tab)).unwrap_or_else(|| serde_json::json!({"tab": tab}));
                self.open_host_tab(&r, tab, &info, true);
            }
            sidebar::Act::Here(k) => {
                let live = self.running.borrow().find(k).map(|s| (s.account, s.cwd.clone(), s.session.clone()));
                if let Some((a, cwd, id)) = live
                    && let Some(account) = self.cfg.accounts.get(a).cloned()
                {
                    self.page = None;
                    match self.copied.get(&id).and_then(|t| self.panes.iter().position(|p| p.id == *t)) {
                        Some(i) => self.switch(i),
                        None => {
                            let n = self.panes.len();
                            self.open_resumed(account, cwd, &id);
                            if let Some(p) = self.panes.get(n) {
                                self.copied.insert(id, p.id);
                            }
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Resize the window to `w`×`h` points. The desktop may move it to keep it on the screen, and
    /// the pointer's place in it is then unknown until it moves: what's under it is forgotten.
    fn resize_window(&mut self, window: &mut sdl3::video::Window, w: u32, h: u32) {
        let _ = window.set_size(w, h);
        self.pointer_unsure = true;
        self.chrome.hover = None;
        self.sidebar.hover = None;
        self.set_pointer(ui::Pointer::Arrow);
    }

    /// The scale everything below the title bar is drawn at: the display's, zoomed.
    fn cs(&self) -> f32 {
        self.scale * self.zoom
    }

    /// The title bar's height in pixels (not zoomed).
    fn bar_h(&self) -> f32 {
        (chrome::BAR_H * self.scale).round()
    }

    /// The sidebar's next step, in a window `pw` pixels wide now.
    fn side_step(&mut self, window: &mut sdl3::video::Window, pw: f32) {
        let w = self.sidebar.width(self.cs());
        match self.side {
            Side::Opening if self.chrome.tabs_gone() >= 1.0 => {
                // The window grows by its width (not when it can't: maximized, or a snapshot).
                let (wp, hp) = window.size();
                let room = window.get_display().ok().and_then(|d| d.get_usable_bounds().ok()).map_or(u32::MAX, |r| r.width());
                let want = (wp + (w / self.density).round() as u32).min(room);
                if self.maximized || !self.record || want <= wp {
                    self.side = Side::Open { content: None, asked: None };
                } else {
                    self.resize_window(window, want, hp);
                    self.side = Side::Growing { asked: Instant::now(), want: pw + (want - wp) as f32 * self.density };
                }
            }
            Side::Growing { asked, want } => {
                if pw >= want - 2.0 {
                    self.side = Side::Open { content: Some(pw - w), asked: None };
                } else if asked.elapsed() > RESIZE_WAIT {
                    // Refused: the conversation makes room.
                    self.side = Side::Open { content: None, asked: None };
                }
            }
            // The window resized by hand (or maximized): the conversation takes what's left.
            Side::Open { content: Some(c), asked } if !self.side_drag && asked.is_none_or(|a| a.elapsed() > RESIZE_WAIT) && (pw - (c + w)).abs() > 2.0 => {
                self.side = Side::Open { content: Some((pw - w).max(1.0)), asked: None };
            }
            Side::Shrinking { asked, content } if pw <= content + 2.0 || asked.elapsed() > RESIZE_WAIT => {
                self.side = Side::Closed;
                self.chrome.put_away(false);
            }
            _ => {}
        }
    }

    /// Across a window `pw` pixels wide: where the conversation (or a page) starts and how wide it
    /// is, and the sidebar's width (0: not shown).
    fn content_span(&self, pw: f32) -> (f32, f32, f32) {
        let w = self.sidebar.width(self.cs());
        match self.side {
            // The window resized by hand: the conversation follows it, pixel for pixel, this frame
            // (not what was kept, which catches up a step later: what's at its right would jump).
            Side::Open { content: Some(_), asked } if !self.side_drag && asked.is_none_or(|a| a.elapsed() > RESIZE_WAIT) => (w, (pw - w).max(1.0), w),
            Side::Open { content: Some(c), .. } | Side::Shrinking { content: c, .. } => (w, c, w),
            Side::Open { content: None, .. } => {
                // Making room, it never takes more than half.
                let w = w.min((pw * 0.5).round());
                (w, (pw - w).max(1.0), w)
            }
            _ => (0.0, pw, 0.0),
        }
    }

    /// The pointer or the wheel over the sidebar (or its edge). True if it was the sidebar's.
    fn sidebar_input(&mut self, inp: &Input, window: &mut sdl3::video::Window) -> bool {
        let bar = (chrome::BAR_H * self.scale).round();
        let w = self.side_w;
        let over = |x: f32, y: f32| x < w && y > bar;
        let edge = |x: f32, y: f32| (x - w).abs() <= 4.0 * self.cs() && y > bar;
        match *inp {
            // A tab's row held: it follows the pointer and changes places with the rows it passes.
            Input::Motion { y, held, .. } if self.side_tab_drag.is_some() => {
                if !held {
                    self.end_side_tab_drag();
                    return true;
                }
                let Some(d) = self.side_tab_drag.as_mut() else { return true };
                if !d.live && (y - d.press).abs() < 6.0 * self.scale {
                    return true;
                }
                d.live = true;
                let (id, top) = (d.id, y - d.grab);
                let Some(i) = self.panes.iter().position(|p| p.id == id) else {
                    self.end_side_tab_drag();
                    return true;
                };
                let slots = self.sidebar.tab_slots();
                // (It's held among the tabs: not over the rows after them.)
                let top = match (slots.first(), slots.last()) {
                    (Some(f), Some(l)) => top.clamp(f.0, l.0.max(f.0)),
                    _ => top,
                };
                let mut at = i;
                if let Some(&(y0, y1)) = slots.get(i) {
                    at = chrome::drop_slot(&slots, i, top + (y1 - y0) / 2.0);
                    if at != i {
                        self.move_tab(i, at);
                    }
                }
                self.sidebar.drag = Some((at, top));
                self.sidebar.hover = None;
                self.set_pointer(ui::Pointer::Hand);
                self.dirty = true;
                true
            }
            Input::Release { button: 1, .. } if self.side_tab_drag.is_some() => {
                self.end_side_tab_drag();
                true
            }
            Input::Press { x, y, button: 1, .. } if edge(x, y) => {
                self.side_drag = true;
                true
            }
            Input::Motion { x, held: true, .. } if self.side_drag => {
                self.sidebar.drag_to(x, self.cs());
                true
            }
            Input::Release { .. } | Input::Motion { held: false, .. } if self.side_drag => {
                self.side_drag = false;
                // Kept for next time (not a snapshot's).
                if self.record {
                    sidebar::save(self.sidebar.width_pt, true);
                }
                // The window follows, so the conversation keeps its size.
                if let Side::Open { content: Some(c), .. } = self.side
                    && !self.maximized
                {
                    let (_, hp) = window.size();
                    let w = ((c + self.sidebar.width(self.cs())) / self.density).round() as u32;
                    self.resize_window(window, w, hp);
                    self.side = Side::Open { content: Some(c), asked: Some(Instant::now()) };
                }
                true
            }
            Input::Motion { x, y, held: false } if edge(x, y) => {
                self.sidebar.hover = None;
                self.set_pointer(ui::Pointer::ResizeH);
                true
            }
            Input::Motion { x, y, held: false } if over(x, y) => {
                self.sidebar.hover = self.sidebar.at(x, y);
                self.set_pointer(if self.sidebar.hover.is_some() { ui::Pointer::Hand } else { ui::Pointer::Arrow });
                true
            }
            Input::Press { x, y, button, .. } if over(x, y) => {
                self.sidebar.focused = false;
                match (self.sidebar.at(x, y), button) {
                    (Some(sidebar::Act::Tab(i) | sidebar::Act::Close(i) | sidebar::Act::Terminal(i)), 2) => self.sidebar_act(sidebar::Act::Close(i)),
                    (Some(sidebar::Act::HostTab(h, t) | sidebar::Act::EndHost(h, t)), 2) => self.sidebar_act(sidebar::Act::EndHost(h, t)),
                    (Some(sidebar::Act::Tab(i)), 1) => {
                        if self.page_kept() {
                            return true;
                        }
                        self.sidebar_act(sidebar::Act::Tab(i));
                        // Held, it can be dragged up and down the list.
                        if let (Some(&(top, _)), Some(p)) = (self.sidebar.tab_slots().get(i), self.panes.get(i)) {
                            self.side_tab_drag = Some(TabDrag { id: p.id, press: y, grab: y - top, live: false });
                        }
                    }
                    (Some(act), 1) => self.sidebar_act(act),
                    _ => {}
                }
                true
            }
            Input::Wheel { lines, x, y, .. } if over(x, y) => {
                let n = self.wheel_lines(lines);
                self.sidebar.wheel(n);
                true
            }
            Input::Motion { .. } => {
                self.sidebar.hover = None;
                false
            }
            // A click elsewhere takes the keyboard back.
            Input::Press { .. } => {
                self.sidebar.focused = false;
                false
            }
            _ => false,
        }
    }

    /// A new tab carrying on a copy of a session running elsewhere on this computer (a fork: the
    /// original keeps going where it is).
    fn open_copy(&mut self, account: config::Account, cwd: PathBuf, id: &str) {
        if !cwd.is_dir() {
            if let Some(p) = self.panes.get_mut(self.current) {
                p.s.note(session::Kind::Error, format!("That session's folder, {}, isn't there any more, so it can't be copied.", config::tilde(&cwd)));
            }
            return;
        }
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.copy_at_start(id);
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.dirty = true;
    }

    /// /worktree <name> in tab `from`: a new tab working in a git worktree of its repository,
    /// made by Claude Code (`--worktree`), or the one there already.
    fn open_worktree(&mut self, from: usize, name: &str) {
        let Some(src) = self.panes.get_mut(from) else { return };
        // A host's tab: the worktree tab starts there, in its repository.
        if let Some(l) = src.s.link() {
            let (r, ssh, pane) = (l.remote.clone(), l.remote.ssh.clone(), src.id);
            let o = &src.s.opts;
            let asked = serde_json::json!({"op": "new", "account": src.s.account.name, "cwd": src.s.cwd, "worktree": name,
                "opts": {"model": o.model, "effort": o.effort, "add_dirs": o.add_dirs, "mode": src.s.permission_mode}});
            let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
            r.ask(asked, move |a| {
                let _ = tx.send(match a {
                    Ok(v) => HostDone::Started { host: ssh, tab: v["tab"].as_u64().unwrap_or(0), info: v["info"].clone(), branch: None },
                    Err(e) => HostDone::Said { pane, error: true, note: e, dirs: None },
                });
                wake();
            });
            return;
        }
        let (top, name, path) = match worktree::plan(&src.s.cwd, name) {
            Ok(p) => p,
            Err(e) => return src.s.note(session::Kind::Error, e),
        };
        let account = src.s.account.clone();
        let mut s = Session::new(account, top.clone(), self.bin.clone(), self.waker.clone());
        if path.is_dir() {
            // There already: a tab in it, as in any folder.
            s.cwd = path.clone();
            s.opts.cwd = path;
            prepare(&mut s, &self.cfg);
            s.start(None, false);
        } else {
            prepare(&mut s, &self.cfg);
            s.start_making_worktree(&top, &name, &path);
        }
        let p = Pane::new(s, self.waker.clone());
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.dirty = true;
    }

    /// /worktree remove <name> [--force] in tab `from` (a host's tab: removed there).
    fn remove_worktree(&mut self, from: usize, name: &str, force: bool) {
        let Some(src) = self.panes.get(from) else { return };
        if let Some(l) = src.s.link() {
            let (r, pane, tab) = (l.remote.clone(), src.id, src.s.host_tab());
            let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
            r.ask(serde_json::json!({"op": "worktree_remove", "tab": tab, "name": name, "force": force}), move |a| {
                let (error, note) = match a {
                    Ok(v) => (false, v["note"].as_str().unwrap_or("").to_string()),
                    Err(e) => (true, e),
                };
                let _ = tx.send(HostDone::Said { pane, error, note, dirs: None });
                wake();
            });
            return;
        }
        let say = worktree::remove_named(&src.s.cwd, name, force, |p| self.panes.iter().any(|q| q.s.cwd == p));
        if let Some(p) = self.panes.get_mut(from) {
            p.s.note(session::Kind::Sys, say);
        }
    }

    /// A past session (found by searching), reopened in a new tab in its folder.
    fn open_resumed(&mut self, account: config::Account, cwd: PathBuf, id: &str) {
        if !cwd.is_dir() {
            if let Some(p) = self.panes.get_mut(self.current) {
                p.s.note(session::Kind::Error, format!("That conversation's folder, {}, isn't there any more, so it can't be reopened.", config::tilde(&cwd)));
            }
            return;
        }
        // (A kept scratch chat's is one still.)
        if let Some(c) = scratch::kept_in(&cwd) {
            return self.open_kept(c, Some(id));
        }
        if self.record {
            launcher::remember(&account.name, &cwd);
        }
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.resume_at_start(Some(id));
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.dirty = true;
    }

    /// A new tab on tab `from`'s conversation as it was before prompt `prompt` (a fork, from the
    /// message before it), with the prompt's text in its input box. Tab `from` stays as it is.
    fn open_branch(&mut self, from: usize, prompt: &str, text: &str) {
        let Some(src) = self.panes.get_mut(from) else { return };
        if src.s.scratch && !src.s.kept {
            src.s.note(session::Kind::Sys, "A scratch chat's folder goes when its tab closes: /keep it first, then branch it.");
            return;
        }
        // A host's tab: the branch starts there, where its conversation is saved.
        if let Some(l) = src.s.link() {
            let (r, ssh) = (l.remote.clone(), l.remote.ssh.clone());
            let blocks = src.s.blocks.iter().position(|b| b.kind == session::Kind::User && b.uuid.as_deref() == Some(prompt)).map(|at| src.s.blocks[..at].to_vec()).unwrap_or_default();
            let o = &src.s.opts;
            let asked = serde_json::json!({"op": "new", "account": src.s.account.name, "cwd": src.s.cwd, "resume": src.s.session_id, "before": prompt,
                "opts": {"model": o.model, "effort": o.effort, "add_dirs": o.add_dirs, "mode": src.s.permission_mode}});
            let branch = Some((blocks, text.to_string(), src.s.title()));
            let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
            r.ask(asked, move |a| {
                let _ = tx.send(match a {
                    Ok(v) => HostDone::Started { host: ssh, tab: v["tab"].as_u64().unwrap_or(0), info: v["info"].clone(), branch },
                    Err(e) => HostDone::Failed(e),
                });
                wake();
            });
            return;
        }
        // Where it starts is read from the saved conversation, on a thread of its own (a long
        // one takes a while); what this tab shows up to the prompt isn't read again.
        let (account, cwd, id) = (src.s.account.clone(), src.s.cwd.clone(), src.s.session_id.clone());
        let path = account.projects_dir(&cwd).join(format!("{id}.jsonl"));
        let shown = src.s.blocks.iter().position(|b| b.kind == session::Kind::User && b.uuid.as_deref() == Some(prompt)).map(|at| src.s.blocks[..at].to_vec());
        let (tx, wake, from, prompt, text) = (self.host_tx.clone(), self.waker.clone(), src.id, prompt.to_string(), text.to_string());
        let work = move || {
            let before = history::message_before(&path, &prompt);
            let blocks = match (&before, shown) {
                (None, _) => Vec::new(),
                (_, Some(b)) => b,
                (_, None) => {
                    let mut b = history::load(&path);
                    if let Some(at) = b.iter().position(|b| b.kind == session::Kind::User && b.uuid.as_deref() == Some(prompt.as_str())) {
                        b.truncate(at);
                    }
                    b
                }
            };
            let _ = tx.send(HostDone::Branch { from, account, cwd, id, text, before, blocks });
            wake();
        };
        if std::thread::Builder::new().name("branch".into()).spawn(work).is_err() {
            src.s.note(session::Kind::Error, "Couldn't start the branch (no thread to be had).");
        }
    }

    /// A branch's start worked out (`open_branch`): its tab.
    #[allow(clippy::too_many_arguments)]
    fn branch_ready(&mut self, from: u64, account: config::Account, cwd: PathBuf, id: String, text: &str, before: Option<Option<String>>, blocks: Vec<session::Block>) {
        let Some(src) = self.panes.iter_mut().find(|p| p.id == from) else { return };
        let Some(before) = before else {
            src.s.note(session::Kind::Error, "That prompt isn't in the saved conversation, so there's nothing to branch from.");
            return;
        };
        let (model, effort, add_dirs, mode, title) = (src.s.opts.model.clone(), src.s.opts.effort.clone(), src.s.opts.add_dirs.clone(), src.s.permission_mode.clone(), src.s.title());
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        s.opts.model = model;
        s.opts.effort = effort;
        s.opts.add_dirs = add_dirs;
        s.permission_mode = mode;
        prepare(&mut s, &self.cfg);
        match before {
            Some(at) => {
                s.blocks = blocks;
                s.reindex();
                s.resume_at = Some(at);
                s.start(Some(id), true);
            }
            None => s.start(None, false),
        }
        let one: String = text.lines().next().unwrap_or("").chars().take(60).collect();
        s.note(session::Kind::Sys, format!("✦ A branch of “{title}” from before “{one}”. That prompt is in the box to change and send; the other tab is as it was."));
        let mut p = Pane::new(s, self.waker.clone());
        p.paste_text(session::strip_image_note(text));
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.dirty = true;
    }

    /// A kept scratch chat in a new tab: its conversation `id`, else its last.
    fn open_kept(&mut self, c: scratch::Chat, id: Option<&str>) {
        let Some(account) = self.cfg.account(&c.account).cloned() else { return };
        let mut s = Session::new(account, c.folder.clone(), self.bin.clone(), self.waker.clone());
        s.scratch = true;
        s.kept = true;
        s.scratch_name = (!c.name.is_empty()).then(|| c.name.clone());
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.resume_at_start(id);
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.page = None;
        self.dirty = true;
    }

    /// A scratch tab: in its own folder, out of the recents, deleted when it closes (unless kept).
    fn new_scratch(&mut self, account: config::Account) {
        if let Err(e) = self.spawn_scratch(account, None, None) {
            eprintln!("crud-code: couldn't make a scratch folder: {e}");
            return;
        }
        self.switch(self.panes.len() - 1);
        self.page = None;
    }

    /// A new scratch tab (not shown), on `model` if one's named; its id.
    fn spawn_scratch(&mut self, account: config::Account, model: Option<String>, topic: Option<String>) -> Result<u64, String> {
        let cwd = scratch::open(&account).map_err(|e| e.to_string())?;
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        (s.scratch, s.topic) = (true, topic);
        prepare(&mut s, &self.cfg);
        if model.is_some() {
            s.opts.model = model;
        }
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.s.note(session::Kind::Sys, SCRATCH_NOTE);
        let id = p.id;
        self.panes.push(p);
        self.dirty = true;
        Ok(id)
    }

    fn new_tab(&mut self, account: config::Account, cwd: PathBuf) {
        // A kept scratch chat opens where it left off; anywhere else among the scratch folders
        // (Ctrl+T or Ctrl+Shift+T from a scratch tab) is a new scratch chat.
        if scratch::is_scratch(&cwd) {
            return match scratch::kept_in(&cwd) {
                Some(c) => self.open_kept(c, None),
                None => self.new_scratch(account),
            };
        }
        if self.record {
            launcher::remember(&account.name, &cwd);
        }
        self.spawn_tab(account, cwd);
        self.switch(self.panes.len() - 1);
    }

    /// A new tab (not shown); its id.
    fn spawn_tab(&mut self, account: config::Account, cwd: PathBuf) -> u64 {
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let p = Pane::new(s, self.waker.clone());
        let id = p.id;
        self.panes.push(p);
        id
    }

    /// Move tab `from` to `to` (the current tab stays current).
    fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.panes.len() || to >= self.panes.len() || from == to {
            return;
        }
        let cur = self.panes[self.current].id;
        let p = self.panes.remove(from);
        self.panes.insert(to, p);
        self.current = self.panes.iter().position(|p| p.id == cur).unwrap_or(0);
        self.dirty = true;
    }

    fn end_tab_drag(&mut self) {
        self.tab_drag = None;
        self.chrome.drag = None;
        self.dirty = true;
    }

    fn end_side_tab_drag(&mut self) {
        self.side_tab_drag = None;
        self.sidebar.drag = None;
        self.dirty = true;
    }

    /// Close a tab (its engine is killed with it, and its terminals: asked again first if one is
    /// running a program); the last tab closing goes back to the launcher.
    fn close_tab(&mut self, i: usize) {
        let Some(id) = self.panes.get(i).map(|p| p.id) else { return };
        if let Some(prog) = self.terms.running_in(Some(id))
            && !self.armed(Armed::Tab(id))
        {
            self.closing = Some((Armed::Tab(id), Instant::now()));
            let m = format!("{prog} is running in the tab's terminal: close the tab again to stop it too");
            if matches!(self.page, Some(Page::Terminal)) {
                self.terms.warn(m);
            } else if let Some(p) = self.panes.get_mut(self.current) {
                p.toast_for(m, terminal::WARN_FOR);
            }
            self.dirty = true;
            return;
        }
        self.close_tab_now(i);
    }

    /// Closing tab `i`, asked first: it slides out (in the bar or the sidebar).
    fn ask_close_tab(&mut self, i: usize, from: closing::From) {
        self.dirty = true;
        let Some(p) = self.panes.get(i) else { return };
        let ask = closing::Ask::new(closing::What::Tab(p.id), from, &p.s.title());
        // On a host: Close puts it away here, End stops it there.
        self.close_ask = Some(if p.s.link().is_some() { ask.ending(true) } else { ask });
    }

    /// End, asked: the tab stopped where it runs (and closed here, if it's open).
    fn end_asked(&mut self) {
        let Some(ask) = self.close_ask.take() else { return };
        self.dirty = true;
        let (r, tab) = match ask.what {
            closing::What::Tab(id) => {
                let Some(i) = self.panes.iter().position(|p| p.id == id) else { return };
                let Some(l) = self.panes[i].s.link().map(|l| (l.remote.clone(), l.tab)) else { return self.close_tab_now(i) };
                self.close_tab_now(i);
                l
            }
            closing::What::Host(hi, tab) => match self.hosts.get(hi) {
                Some(r) => (r.clone(), tab),
                None => return,
            },
            closing::What::Shell(_) => return,
        };
        self.end_on_host(&r, tab);
    }

    /// Host `r`'s tab `tab` stopped there (a scratch chat not kept is deleted there).
    fn end_on_host(&self, r: &Arc<host::Remote>, tab: u64) {
        let (tx, wake) = (self.host_tx.clone(), self.waker.clone());
        r.ask(serde_json::json!({"op": "close", "tab": tab}), move |a| {
            let said = match a {
                Err(e) => HostDone::Failed(e),
                // (A worktree it made, kept there for the work in it.)
                Ok(v) => match v["note"].as_str() {
                    Some(n) => HostDone::Note(n.to_string()),
                    None => return,
                },
            };
            let _ = tx.send(said);
            wake();
        });
    }

    /// What was asked about, closed (if it's still there).
    fn close_asked(&mut self) {
        let Some(ask) = self.close_ask.take() else { return };
        self.dirty = true;
        match ask.what {
            closing::What::Tab(id) => {
                if let Some(i) = self.panes.iter().position(|p| p.id == id) {
                    self.close_tab_now(i);
                }
            }
            closing::What::Shell(id) => {
                if let Some(i) = self.terms.tabs.iter().position(|t| t.id == id) {
                    self.close_terminal(i);
                }
            }
            // (Not open here: only End.)
            closing::What::Host(..) => {
                self.close_ask = Some(ask);
                self.end_asked();
            }
        }
    }

    /// Where the card asking about a close goes under: the tab in the bar or its row in the
    /// sidebar (where it was asked from first), or the terminal's pill. None: it's gone (and so
    /// is the question), or it doesn't show.
    fn close_anchor(&mut self) -> Option<desk::Rect> {
        let ask = self.close_ask.as_ref()?;
        let (what, from) = (ask.what, ask.from);
        match what {
            closing::What::Tab(id) => {
                let Some(i) = self.panes.iter().position(|p| p.id == id) else {
                    self.close_ask = None;
                    return None;
                };
                let bar = self.chrome.tab_rect(i).map(|r| desk::Rect::new(r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0));
                let side = if self.side_w > 0.0 { self.sidebar.tab_row(i) } else { None };
                if from == closing::From::Sidebar { side.or(bar) } else { bar.or(side) }
            }
            closing::What::Shell(id) => {
                let Some(i) = self.terms.tabs.iter().position(|t| t.id == id) else {
                    self.close_ask = None;
                    return None;
                };
                if matches!(self.page, Some(Page::Terminal)) { self.terms.strip_tab(i) } else { None }
            }
            closing::What::Host(hi, tab) => {
                let row = if self.side_w > 0.0 { self.sidebar.host_row(hi, tab) } else { None };
                if row.is_none() {
                    self.close_ask = None;
                }
                row
            }
        }
    }

    /// Close tab `i` now (asked already), with its engine and terminals.
    fn close_tab_now(&mut self, i: usize) {
        let Some(id) = self.panes.get(i).map(|p| p.id) else { return };
        self.terms.close_owned(Some(id));
        if matches!(self.page, Some(Page::Terminal)) && self.terms.shown().is_none() {
            self.page = None;
        }
        let p = self.panes.remove(i);
        let gone = p.id;
        // Its notification (if one's still up) no longer brings it forward.
        platform::notify_forget(gone);
        let wt = p.s.worktree.clone().filter(|w| w.created && w.path.is_dir() && !self.panes.iter().any(|q| q.s.cwd == w.path));
        forget_scratch(p);
        // Its conversation is gone: what it took goes back to the system.
        platform::give_back_memory();
        // A worktree this tab made goes with it if nothing was done in it; otherwise it's kept,
        // and the tab you're on says so.
        if let Some(m) = wt.as_ref().and_then(worktree::tidy) {
            let at = if i < self.panes.len() { i } else { self.panes.len().saturating_sub(1) };
            if let Some(q) = self.panes.get_mut(at) {
                q.s.note(session::Kind::Sys, m);
            }
        }
        self.mru.retain(|t| *t != gone);
        // The last one: back to picking a session (Ctrl+Q or the window's × quits).
        if self.panes.is_empty() {
            self.current = 0;
            self.open_launcher();
            self.dirty = true;
            return;
        }
        if self.current >= self.panes.len() || self.current > i {
            self.current = self.current.saturating_sub(1).min(self.panes.len() - 1);
        }
        // A handoff waiting on that tab finds out now, not at the next engine event.
        let open = self.handoffs.pump(&self.cfg, &mut self.panes, &self.mru);
        self.open_for_handoffs(open);
    }
}

/// What a close asked about was for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Armed {
    /// A tab (its pane's id), with its terminals.
    Tab(u64),
}

const SCRATCH_NOTE: &str = "✎ A scratch chat: it isn't kept. Closing the tab deletes it, unless you /keep it (/keep <name> names it too).";

/// A closed scratch tab: stop its engine, then delete its sessions (on another thread), unless
/// it was kept.
fn forget_scratch(p: Pane) {
    // (A host's tab: its host deletes it, when it's closed there.)
    if !p.s.scratch || p.s.kept || p.s.link().is_some() {
        return;
    }
    let folder = p.s.cwd.clone();
    drop(p);
    std::thread::spawn(move || scratch::discard(&folder));
}

/// Rich text on the clipboard: HTML for what can take it (mail, Teams, documents, spreadsheets),
/// plain text for what can't. Whether SDL took it.
fn clipboard_rich(html: String, plain: String) -> bool {
    use sdl3::sys::clipboard::SDL_SetClipboardData;
    use std::ffi::{CStr, c_char, c_void};
    struct Offer {
        html: String,
        plain: String,
    }
    /// What's offered, by type: SDL asks when something pastes it.
    unsafe extern "C" fn data(user: *mut c_void, mime: *const c_char, size: *mut usize) -> *const c_void {
        // SAFETY: `user` is the Offer boxed below, which SDL keeps until it calls `cleanup`; `mime`
        // is one of the types offered (or a C string SDL passes); `size` is SDL's to write.
        unsafe {
            let o = &*(user as *const Offer);
            let html = !mime.is_null() && CStr::from_ptr(mime).to_bytes().starts_with(b"text/html");
            let b = if html { o.html.as_bytes() } else { o.plain.as_bytes() };
            *size = b.len();
            b.as_ptr().cast()
        }
    }
    /// SDL is done with it (something else was copied, or it's quitting).
    unsafe extern "C" fn cleanup(user: *mut c_void) {
        // SAFETY: `user` is the Offer boxed below, freed once, here.
        unsafe { drop(Box::from_raw(user as *mut Offer)) }
    }
    let offer = Box::into_raw(Box::new(Offer { html, plain }));
    let types = [c"text/html".as_ptr(), c"text/plain;charset=utf-8".as_ptr(), c"text/plain".as_ptr(), c"UTF8_STRING".as_ptr(), c"TEXT".as_ptr(), c"STRING".as_ptr()];
    // SAFETY: SDL copies the types (static C strings anyway) and keeps `offer` until it calls
    // `cleanup`, which frees it. It only fails before taking it with bad arguments or no video,
    // neither of which can be here; so it's never freed on this side.
    unsafe { SDL_SetClipboardData(Some(data), Some(cleanup), offer.cast(), types.as_ptr(), types.len()) }
}

/// What Ctrl+V pastes besides text.
enum Clip {
    /// An image Claude takes (its media type).
    Image(&'static str, Vec<u8>),
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
}

/// An image on the clipboard (PNG first, then the other kinds Claude takes, as other apps copy
/// them), else files copied in a file manager; None: paste its text.
fn clipboard_paste() -> Option<Clip> {
    for (mime, media_type) in [(c"image/png", "image/png"), (c"image/jpeg", "image/jpeg"), (c"image/webp", "image/webp"), (c"image/gif", "image/gif")] {
        if let Some(data) = clipboard_data(mime).filter(|d| d.len() > 64) {
            return Some(Clip::Image(media_type, data));
        }
    }
    let files = clipboard_data(c"text/uri-list").map(|l| file_uris(&String::from_utf8_lossy(&l))).unwrap_or_default();
    (!files.is_empty()).then_some(Clip::Files(files))
}

/// The kinds of data the clipboard has, as what's on it offers them.
fn clipboard_types() -> Vec<String> {
    use sdl3::sys::clipboard::SDL_GetClipboardMimeTypes;
    // SAFETY: SDL returns `n` C strings (or null) in one allocation, read before SDL_free.
    unsafe {
        let mut n: usize = 0;
        let p = SDL_GetClipboardMimeTypes(&mut n);
        if p.is_null() {
            return Vec::new();
        }
        let v = (0..n).map(|i| *p.add(i)).filter(|s| !s.is_null()).map(|s| std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned()).collect();
        sdl3::sys::stdinc::SDL_free(p.cast());
        v
    }
}

/// The clipboard's data as `mime`, if it has it, straight from SDL.
fn clipboard_data(mime: &std::ffi::CStr) -> Option<Vec<u8>> {
    use sdl3::sys::clipboard::{SDL_GetClipboardData, SDL_HasClipboardData};
    // SAFETY: SDL owns the data until SDL_free, and n bytes of it are copied out before that.
    unsafe {
        if !SDL_HasClipboardData(mime.as_ptr()) {
            return None;
        }
        let mut n: usize = 0;
        let p = SDL_GetClipboardData(mime.as_ptr(), &mut n);
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p as *const u8, n).to_vec();
        sdl3::sys::stdinc::SDL_free(p);
        Some(v)
    }
}

/// The files in a text/uri-list (`file://` ones, %-escapes undone; comments and web links left
/// out).
fn file_uris(list: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let undo = |s: &str| {
        let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
        while i < b.len() {
            let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
            match hex {
                Some(c) => (out.push(c), i += 3),
                None => (out.push(b[i]), i += 1),
            };
        }
        PathBuf::from(std::ffi::OsString::from_vec(out))
    };
    list.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // (file:///path, or file://host/path.)
        .filter_map(|rest| rest.find('/').map(|at| undo(&rest[at..])))
        .collect()
}

fn write_png(path: &str, w: u32, h: u32, rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().expect("png header");
    wr.write_image_data(rgba).expect("png data");
}

#[cfg(test)]
mod tests {

    #[test]
    fn files_copied_in_a_file_manager_are_read_off_the_clipboard() {
        let list = "# copied\r\nfile:///home/a%20b/%C3%9Cn%C3%AF.png\r\nfile://box/etc/x%2Fy\r\nhttps://example.com/a.png\r\n\r\nfile:///bad%zz%2\n";
        let want: Vec<std::path::PathBuf> = ["/home/a b/Ünï.png", "/etc/x/y", "/bad%zz%2"].iter().map(std::path::PathBuf::from).collect();
        assert_eq!(super::file_uris(list), want);
        assert!(super::file_uris("hello\nfile:relative").is_empty());
    }
    /// The formatted copy as other programs see it: in a KWin of its own (on a virtual screen,
    /// never the desktop's clipboard), SDL offers HTML and plain text over Wayland, each what was
    /// given. `cargo test -- --ignored copy_offers`, with kwin_wayland and wl-clipboard installed.
    #[test]
    #[ignore = "needs kwin_wayland and wl-paste"]
    fn copy_offers_html_and_plain_text() {
        let dir = std::env::temp_dir().join(format!("crud-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut kwin = std::process::Command::new("kwin_wayland")
            .args(["--virtual", "--no-lockscreen", "--socket", "copy", "--width", "640", "--height", "480"])
            .env("XDG_RUNTIME_DIR", &dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("kwin_wayland");
        let socket = dir.join("copy");
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // SAFETY: before SDL starts, run alone (ignored); nothing else reads these meanwhile.
        unsafe { std::env::set_var("WAYLAND_DISPLAY", &socket) };
        sdl3::hint::set("SDL_VIDEO_DRIVER", "wayland");
        let sdl = sdl3::init().unwrap();
        let video = sdl.video().unwrap();
        let window = video.window("copy", 200, 100).build().unwrap();
        let mut events = sdl.event_pump().unwrap();
        for _ in 0..30 {
            events.pump_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut ask = |args: &[&str]| {
            let child = std::process::Command::new("wl-paste").args(["--no-newline"]).args(args).env("WAYLAND_DISPLAY", &socket).stdout(std::process::Stdio::piped()).spawn().expect("wl-paste");
            let done = std::thread::spawn(move || child.wait_with_output().unwrap());
            // SDL writes what's asked for as its events are pumped.
            while !done.is_finished() {
                events.pump_events();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            String::from_utf8(done.join().unwrap().stdout).unwrap()
        };
        let took = super::clipboard_rich("<b>Hosts</b> &amp; more".into(), "Hosts & more".into());
        let types = ask(&["--list-types"]);
        let html = ask(&["-t", "text/html"]);
        let plain = ask(&["-t", "text/plain;charset=utf-8"]);
        // Copying again: SDL frees the first offer (its cleanup), then the second as it quits.
        let again = super::clipboard_rich("<i>2</i>".into(), "2".into());
        let html2 = ask(&["-t", "text/html"]);
        drop(window);
        drop(sdl);
        let _ = kwin.kill();
        let _ = kwin.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(took && again);
        assert!(types.contains("text/html") && types.contains("text/plain;charset=utf-8"), "{types}");
        assert_eq!((html.as_str(), plain.as_str(), html2.as_str()), ("<b>Hosts</b> &amp; more", "Hosts & more", "<i>2</i>"));
    }
}
