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

mod ask;
mod browser;
mod chrome;
mod desk;
mod config;
mod devices;
mod links;
mod platform;
mod scratch;
mod editor;
mod engine;
mod fonts;
mod grid;
mod handoff;
mod history;
mod instance;
mod running;
mod sidebar;
mod input;
mod keys;
mod launcher;
mod markup;
mod protocol;
mod render;
mod sandbox;
mod session;
mod settings;
mod shadow;
mod sprites;
mod theme;
mod ui;

use std::path::PathBuf;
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
    /// --sidebar [tabs|devices]: start with the sidebar open (on that).
    sidebar: Option<sidebar::Group>,
}

const USAGE: &str = "usage: crud-code [dir] [--account <name>] [-c | -r <name|id>] [--model <m>] [--pick] [--scratch] [--settings] [--claude-bin <path>]\n                [--theme <preset>] [--font <family>] [--font-size <pt>] [--size WxH] [--new-window] [--sidebar [tabs|devices]] [--snapshot <out.png>]\n\nWith Crud-Code already running, it opens what was asked for in that window (--new-window: a window of its own).";

fn args() -> Args {
    let mut a = Args { theme: String::new(), font: "Hack".into(), font_pt: 0.0, snapshot: None, size: config::DEFAULT_WINDOW, dir: None, account: None, resume: None, model: None, claude_bin: None, send: None, cont: false, type_: None, pick: false, browse: false, settings: false, scratch: false, size_given: false, new_window: false, sidebar: None };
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
            "--claude-bin" => a.claude_bin = it.next(),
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
            "--sidebar" => {
                let g = match it.peek().map(String::as_str) {
                    Some("devices") => Some(sidebar::Group::Devices),
                    Some("tabs") => Some(sidebar::Group::Tabs),
                    _ => None,
                };
                if g.is_some() {
                    it.next();
                }
                a.sidebar = Some(g.unwrap_or(sidebar::Group::Tabs));
            }
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                eprintln!("themes: {}", theme::PRESETS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "));
                std::process::exit(0);
            }
            d if !d.starts_with('-') && a.dir.is_none() => a.dir = Some(PathBuf::from(d)),
            other => eprintln!("crud-code: ignoring {other}"),
        }
    }
    a
}

/// The grid's place in the window: (x, y, rows, cols) for a `w`×`h` pixel window whose left
/// `left` pixels are the sidebar's.
fn layout(w: f32, h: f32, left: f32, scale: f32, m: &fonts::Metrics) -> (f32, f32, i32, i32) {
    let top = (chrome::BAR_H * scale).round() + (PAD_Y * scale).round();
    let pad = (PAD_X * scale).round();
    let rows = ((h - top - PAD_Y * scale) / m.ch as f32).floor().max(1.0) as i32;
    let cols = ((w - left - 2.0 * pad) / m.cw as f32).floor().max(1.0) as i32;
    (left + pad, top, rows, cols)
}

/// The window's palette and the conversation's colours for theme `name`.
/// The palette and grid colours for theme `name`, `opacity` (percent) overriding its own.
fn themed(name: &str, opacity: Option<u8>) -> (theme::Palette, Theme) {
    let mut appearance = Appearance::named(name).unwrap_or_else(|| {
        eprintln!("crud-code: no theme \"{name}\"; using Crud-Code");
        Appearance::default()
    });
    if let Some(o) = opacity {
        appearance.opacity = o;
    }
    let content = theme::Content::of(name, &appearance);
    markup::set_stock(content == theme::Content::ClaudeCode);
    let fg = if content == theme::Content::Light { 0x2a2630 } else { 0xd0d0d0 };
    (theme::palette(&appearance), Theme { fg, map: theme::ColourMap::new(content) })
}

fn main() {
    let mut a = args();
    config::migrate();
    // Scratch sessions left by a run that didn't get to clean up.
    std::thread::spawn(scratch::sweep);
    let cfg = Config::load();
    // The command line wins; else config.json (the settings page); else Crud-Code's own.
    if a.theme.is_empty() {
        a.theme = cfg.theme.clone().unwrap_or_else(|| "Crud-Code".into());
    }
    if a.font_pt <= 0.0 {
        a.font_pt = cfg.font_size.filter(|s| (6.0..=48.0).contains(s)).unwrap_or(12.0);
    }
    let (mut palette, mut grid_theme) = themed(&a.theme, cfg.opacity);

    // From the desktop (no folder, started in $HOME) or with --pick: the launcher, no tab yet.
    // (Started from the binary's own folder, as a file manager does, counts as the desktop too.)
    let cwd = a.dir.clone().map(|d| std::fs::canonicalize(&d).unwrap_or(d)).or_else(|| std::env::current_dir().ok()).unwrap_or_else(config::home);
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
    let plain = a.dir.is_none() && a.account.is_none() && !a.cont && a.resume.is_none();
    let pick = !a.scratch && (a.pick || (plain && (cwd == config::home() || exe_dir.as_deref() == Some(cwd.as_path()))));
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
        };
        if instance::hand_over(&req) {
            return;
        }
    }

    sdl3::hint::set("SDL_APP_ID", "crud-code");
    // GLVND's libOpenGL rather than libGL (as CodeName).
    sdl3::hint::set("SDL_OPENGL_LIBRARY", "libOpenGL.so.0");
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
    let size = match video.get_primary_display().and_then(|d| d.get_usable_bounds()) {
        Ok(r) if !a.size_given && r.width() > 0 && r.height() > 0 => (size.0.min(r.width().saturating_sub(24)).max(config::MIN_WINDOW.0), size.1.min(r.height().saturating_sub(48)).max(config::MIN_WINDOW.1)),
        _ => size,
    };
    let mut b = video.window("Crud-Code", size.0, size.1);
    b.opengl().resizable().borderless().high_pixel_density();
    if a.snapshot.is_some() {
        b.hidden();
    }
    let flags = b.window_flags() | sdl3::sys::video::SDL_WINDOW_TRANSPARENT.0 as u32;
    b.set_window_flags(flags);
    let mut window = b.build().expect("window");
    let _ = window.set_minimum_size(config::MIN_WINDOW.0, config::MIN_WINDOW.1);
    let gl_ctx = window.gl_create_context().expect("GL context");
    window.gl_make_current(&gl_ctx).expect("GL current");
    let _ = video.gl_set_swap_interval(sdl3::video::SwapInterval::VSync);
    let gl = unsafe { glow::Context::from_loader_function(|s| video.gl_get_proc_address(s).map_or(std::ptr::null(), |f| f as *const std::ffi::c_void)) };
    let mut r = Renderer::new(gl);

    let scale = window.display_scale().max(0.5);
    let fonts = Fonts::new(&a.font, a.font_pt, 10.5, scale);
    // A shadow from KWin around the borderless window (CRUD_SHADOW=0: none; never on snapshots).
    let _shadow = if a.snapshot.is_some() || matches!(std::env::var("CRUD_SHADOW").as_deref(), Ok("0")) { None } else { shadow::attach(window.raw(), chrome::WINDOW_RADIUS as i32) };
    let geom: SharedGeom = Arc::new(Mutex::new(HitGeom::default()));
    {
        let g = geom.clone();
        let _ = window.set_hit_test(move |p| chrome::hit_test(&g, p.x, p.y));
    }

    // Engines wake the loop with one SDL event; `pending` keeps a burst of output to one event.
    let events = sdl.event().expect("SDL events");
    let wake_type = unsafe { events.register_events(1) }.expect("SDL user event")[0];
    let pending = Arc::new(AtomicBool::new(false));
    let waker: engine::Waker = {
        let sender = events.event_sender();
        let pending = pending.clone();
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = sender.push_event(Event::User { timestamp: 0, window_id: 0, type_: wake_type, code: 0, data1: std::ptr::null_mut(), data2: std::ptr::null_mut() });
            }
        })
    };

    // Later starts hand over to this one.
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
    // --scratch: a scratch chat on --account, else the default account.
    let account = if a.scratch && a.account.is_none() { cfg.account(&cfg.default_account).cloned().unwrap_or(account) } else { account };
    let cwd = if a.scratch {
        scratch::open(&account).unwrap_or_else(|e| {
            eprintln!("crud-code: couldn't make a scratch folder: {e}");
            std::process::exit(1);
        })
    } else {
        cwd
    };
    let first_tab = (!pick).then(|| {
        let mut first = Session::new(account, cwd, bin.clone(), waker.clone());
        first.scratch = a.scratch;
        first.opts.model = a.model.clone();
        prepare(&mut first, &cfg);
        first.start(None, false);
        let mut first = Pane::new(first, waker.clone());
        if a.cont || a.resume.is_some() {
            first.resume_at_start(a.resume.as_deref());
        }
        if a.scratch {
            first.s.note(session::Kind::Sys, SCRATCH_NOTE);
        }
        first
    });

    let no_tab = first_tab.is_none();
    let cfg_sidebar_pt = cfg.sidebar_width.unwrap_or(config::SIDEBAR_DEFAULT) as f32;
    let mut app = App {
        quit: false,
        dirty: true,
        panes: first_tab.into_iter().collect(),
        current: 0,
        chrome: Chrome::from_system(),
        maximized: false,
        focused: true,
        scale,
        density: window.pixel_density().max(0.5),
        fonts,
        font: a.font.clone(),
        font_pt: a.font_pt,
        cfg,
        bin,
        waker,
        wake_type,
        grid_at: (0.0, 0.0),
        clipboard: video.clipboard(),
        pointer: None,
        cursor: None,
        page: None,
        record: a.snapshot.is_none(),
        handoffs: handoff::Handoffs::new(),
        wheel_acc: 0.0,
        theme: a.theme.clone(),
        theme_fixed: std::env::args().any(|x| x == "--theme"),
        font_fixed: std::env::args().any(|x| x == "--font-size"),
        retheme: false,
        opacity_preview: None,
        mru: Vec::new(),
        tab_drag: None,
        clicked: Arc::new(Mutex::new(Vec::new())),
        instance_rx,
        running: running::Running::shared(),
        sidebar: sidebar::Sidebar::new(cfg_sidebar_pt),
        host: platform::hostname(),
        side_w: 0.0,
        side_drag: false,
    };
    if let Some(p) = app.panes.first() {
        app.mru.push(p.id);
    }
    if app.record
        && let Some(p) = app.panes.first()
    {
        launcher::remember(&p.s.account.name, &p.s.cwd);
    }
    if no_tab {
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
    }
    if let Some(g) = a.sidebar {
        app.sidebar.show(g);
        app.toggle_sidebar();
    }
    let mut grid = Grid::new(1, 1);

    if a.snapshot.is_none() {
        video.text_input().start(&window);
    }
    let mut pump = sdl.event_pump().expect("event pump");
    let snap_deadline = Instant::now() + Duration::from_secs(if a.send.is_some() { 120 } else { 8 });
    let mut sent = false;
    let mut typed_at: Option<Instant> = None;
    while !app.quit {
        // Settings offers this window's size as the one to open at.
        if let Some(Page::Settings(st)) = &mut app.page {
            st.window_now = window.size();
            st.sidebar_now = app.sidebar.width_pt.round() as u32;
        }
        // No tab and nothing else open (the last tab closed, Settings closed over none): pick one.
        if app.page.is_none() && app.panes.is_empty() {
            app.open_launcher();
            app.dirty = true;
        }
        // Spinners tick while a turn runs; otherwise sleep until something happens.
        let busy = app.panes.iter().any(|p| p.animating())
            || match &app.page {
                Some(Page::Settings(st)) => st.animating(),
                Some(Page::Launcher(l)) => l.animating(),
                None => false,
            };
        if !app.dirty {
            let wait = if busy { 100 } else { 500 };
            if let Some(ev) = pump.wait_event_timeout(Duration::from_millis(wait)) {
                app.handle(ev, &mut window, keyboard.mod_state(), &pending);
            } else if busy {
                app.dirty = true;
            }
        }
        while let Some(ev) = pump.poll_event() {
            app.handle(ev, &mut window, keyboard.mod_state(), &pending);
        }
        if a.snapshot.is_some() {
            // Snapshots wait for the engine's handshake, so the header shows real data, and with
            // --send for the turn to end or stop on a question.
            let ready = app.panes.iter().all(|p| p.s.settled() || !p.s.alive) && !matches!(&app.page, Some(Page::Launcher(l)) if !l.settled()) && !(app.sidebar.open && app.running.borrow().live_loading());
            if ready && !sent && let Some(t) = &a.send {
                // As if typed and entered, so Crud-Code's own commands run too.
                app.panes[0].paste_text(t);
                let fx = app.panes[0].key(Key::Enter, keys::Mods::default());
                app.effects(fx, 0);
                sent = true;
            }
            let done = a.send.is_none() || (sent && app.panes.iter().all(|p| !p.animating() || p.s.perm.is_some() || p.handoff.is_some()));
            // After --type, give what it started (an answer sent, a menu) a moment to land.
            let typed_settled = typed_at.is_none_or(|t| t.elapsed() > Duration::from_millis(600));
            let done = done && typed_settled;
            if ready && done && let Some(all) = a.type_.take() {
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
                // (\x07: Ctrl+G, \x14: Ctrl+T), but \t is Tab and \x1d Ctrl+Tab; \x1b then a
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
            if !(ready && done) && Instant::now() < snap_deadline {
                // Nothing is drawn until then: wait on events rather than spin.
                app.dirty = false;
                continue;
            }
            app.dirty = true;
        }
        if !app.dirty || app.quit {
            continue;
        }
        app.dirty = false;
        if std::mem::take(&mut app.retheme) {
            (palette, grid_theme) = themed(&app.theme, app.opacity_preview.or(app.cfg.opacity));
            // Tool headers change shape with the stock look: lay everything out again.
            for p in &mut app.panes {
                p.relayout();
            }
        }
        let (pw, ph) = window.size_in_pixels();
        if a.snapshot.is_some() {
            r.offscreen(pw, ph);
        }
        let tabs: Vec<Tab> = app.panes.iter().map(|p| Tab { title: p.s.title(), account: p.s.account.name.clone(), work: p.s.account.is_work(), scratch: p.s.scratch && !p.s.kept, named: app.cfg.colour_shared(&p.s.account), attention: p.s.attention }).collect();
        let now = Instant::now();
        // The window's title follows the tab (task switchers, docks).
        let want = match tabs.get(app.current) {
            Some(t) if app.page.is_none() => format!("{} · {} — Crud-Code", t.account, t.title),
            _ => "Crud-Code".to_string(),
        };
        if want != window.title() {
            let _ = window.set_title(&want);
        }
        let side = app.sidebar.width(app.scale, pw as f32);
        app.side_w = side;
        app.chrome.menu_open = app.sidebar.open;
        app.chrome.side_w = side;
        let tab_info: Vec<sidebar::TabInfo> = if app.sidebar.open { app.panes.iter().map(|p| p.sidebar_info()).collect() } else { Vec::new() };
        loop {
            r.begin(pw, ph);
            app.chrome.draw(&mut r, &mut app.fonts, &palette, pw as f32, ph as f32, app.scale, app.maximized, &tabs, app.current);
            let (gx, gy, rows, cols) = layout(pw as f32, ph as f32, side, app.scale, &app.fonts.m);
            app.grid_at = (gx, gy);
            grid.resize(rows, cols);
            // Crud-Code's own pages are drawn desktop-style (desk.rs); the conversation is the grid.
            let bar_h = (chrome::BAR_H * app.scale).round() + app.scale.max(1.0).round();
            let area = desk::Rect::new(side, bar_h, pw as f32 - side, ph as f32 - bar_h);
            let mut ops: Vec<desk::Op> = Vec::new();
            match app.page.as_mut() {
                Some(Page::Settings(st)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), app.scale);
                    st.draw(&mut d, area, now);
                    ops = d.ops;
                }
                Some(Page::Launcher(l)) => {
                    grid.erase();
                    let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), app.scale);
                    l.draw(&mut d, area, now);
                    ops = d.ops;
                }
                None => match app.panes.get_mut(app.current) {
                    Some(p) => p.draw(&mut grid, now),
                    None => grid.erase(),
                },
            }
            if app.sidebar.open {
                let mut d = desk::Desk::new(&mut app.fonts, desk::Look::new(&palette), app.scale);
                let current = if app.page.is_none() { app.current } else { usize::MAX };
                app.sidebar.draw(&mut d, desk::Rect::new(0.0, bar_h, side, ph as f32 - bar_h), &app.cfg, &app.running.borrow(), &tab_info, current, app.host.as_deref());
                ops.extend(d.ops);
            }
            r.grid(&grid, &mut app.fonts, gx, gy, &grid_theme);
            desk::play(&ops, &mut r, &mut app.fonts);
            if !app.fonts.overflowed {
                break;
            }
            app.fonts.overflowed = false;
        }
        r.end(&mut app.fonts);
        if let Ok(mut g) = geom.lock() {
            *g = HitGeom { w: pw as f32, h: ph as f32, bar_h: (chrome::BAR_H * app.scale).round(), controls: app.chrome.controls(), density: app.density, scale: app.scale, maximized: app.maximized };
        }
        if let Some(path) = &a.snapshot {
            let (w, h, px) = r.read_pixels();
            write_png(path, w, h, &px);
            eprintln!("crud-code: wrote {path} ({w}x{h}, cell {}x{})", app.fonts.m.cw, app.fonts.m.ch);
            app.quit_scratch();
            return;
        }
        window.gl_swap_window();
    }
    app.quit_scratch();
}

/// What the config says about a tab's engine: the handoff tool, and its sandbox.
fn prepare(s: &mut Session, cfg: &config::Config) {
    s.handoff_tool = !s.account.is_work() && handoff::available(cfg);
    s.sandbox = sandbox::policy(cfg, &s.account, &s.cwd, &s.opts.add_dirs);
    // Work engines use their own GitHub CLI login (and so git's gh credential helper does too),
    // never the one in your keyring.
    if s.account.is_work() && !s.opts.env.iter().any(|(k, _)| k == "GH_CONFIG_DIR") {
        s.opts.env.push(("GH_CONFIG_DIR".into(), s.account.dir().join("gh").to_string_lossy().into_owned()));
    }
    s.blocked = (s.sandbox.is_some() && !sandbox::available()).then(|| {
        format!(
            "this {} tab should run sandboxed, but bubblewrap (bwrap) isn't installed. Install it, or turn the sandbox off in ~/.config/crud-code/config.json (\"sandbox\": {{\"{}\": false}}), then Ctrl+Shift+R.",
            s.account.name,
            if s.account.is_work() { "work" } else { "personal_hides_work" }
        )
    });
}

struct App {
    quit: bool,
    dirty: bool,
    panes: Vec<Pane>,
    current: usize,
    chrome: Chrome,
    maximized: bool,
    focused: bool,
    scale: f32,
    density: f32,
    fonts: Fonts,
    font: String,
    font_pt: f32,
    cfg: Config,
    bin: String,
    waker: engine::Waker,
    wake_type: u32,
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
    /// Notifications clicked (on their threads): the tab, and the token to come forward with.
    clicked: Arc<Mutex<Vec<(u64, Option<String>)>>>,
    /// The sessions running outside the tabs (this computer's, other devices', the cloud's),
    /// shared by the Sessions page and the sidebar.
    running: running::Shared,
    /// The sidebar (hidden until ☰ or Ctrl+Shift+B), and this computer's name for it.
    sidebar: sidebar::Sidebar,
    host: Option<String>,
    /// The sidebar's width as last drawn (0: closed), and its edge being dragged.
    side_w: f32,
    side_drag: bool,
    /// What later starts of Crud-Code handed over (see instance.rs).
    instance_rx: Option<std::sync::mpsc::Receiver<instance::Request>>,
    handoffs: handoff::Handoffs,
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
    /// Tab ids, least recently shown first (handoffs go to the work tab used last).
    mru: Vec<u64>,
    /// A tab held by the mouse (dragging it reorders the tabs).
    tab_drag: Option<TabDrag>,
}

struct TabDrag {
    id: u64,
    /// Where the press was, and how far in from the tab's left edge.
    press_x: f32,
    grab: f32,
    /// It has moved far enough to be a drag (not a click).
    live: bool,
}

enum Page {
    Settings(Box<settings::Settings>),
    Launcher(Box<launcher::Launcher>),
}

impl App {
    fn handle(&mut self, ev: Event, window: &mut sdl3::video::Window, mods: sdl3::keyboard::Mod, pending: &AtomicBool) {
        match &ev {
            Event::Quit { .. } => self.quit = true,
            Event::User { type_, .. } if *type_ == self.wake_type => {
                pending.store(false, Ordering::Release);
                self.pump_engines(window);
                return;
            }
            Event::Window { win_event, .. } => {
                match win_event {
                    WindowEvent::Maximized => self.maximized = true,
                    WindowEvent::Restored => self.maximized = false,
                    WindowEvent::FocusGained => {
                        self.focused = true;
                        if let Some(p) = self.panes.get_mut(self.current) {
                            p.s.attention = false;
                        }
                    }
                    WindowEvent::FocusLost => self.focused = false,
                    WindowEvent::DisplayChanged(..) | WindowEvent::PixelSizeChanged(..) | WindowEvent::Resized(..) => {
                        let s = window.display_scale().max(0.5);
                        self.density = window.pixel_density().max(0.5);
                        if (s - self.scale).abs() > 1e-3 {
                            self.scale = s;
                            self.fonts = Fonts::new(&self.font, self.font_pt, 10.5, s);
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
        match &inp {
            Input::Key(Key::Char('q'), m) if m.ctrl => {
                self.quit = true;
                return;
            }
            Input::Key(Key::Char(','), m) if m.ctrl => {
                self.toggle_settings();
                return;
            }
            Input::Key(Key::Char('b'), m) if m.ctrl && m.shift => {
                self.toggle_sidebar();
                return;
            }
            // A held tab follows the pointer and changes places with the tabs it passes.
            Input::Motion { x, held, .. } if self.tab_drag.is_some() => {
                if !*held {
                    self.end_tab_drag();
                    return;
                }
                let Some(d) = self.tab_drag.as_mut() else { return };
                if !d.live && (x - d.press_x).abs() < 6.0 * self.scale {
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
            Input::Motion { x, y, .. } => {
                self.chrome.hover = self.chrome.hit(*x, *y);
                if self.chrome.hover.is_some() {
                    self.set_pointer(ui::Pointer::Hand);
                    return;
                }
            }
            Input::Press { x, y, button: 1, .. } => match self.chrome.hit(*x, *y) {
                Some(Hit::Button(Button::Close)) => {
                    self.quit = true;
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
                    self.page = None;
                    self.switch(i);
                    // Held, it can be dragged along the bar.
                    let x0 = self.chrome.tab_slots().get(i).map_or(*x, |s| s.0);
                    self.tab_drag = Some(TabDrag { id: self.panes[self.current].id, press_x: *x, grab: x - x0, live: false });
                    return;
                }
                Some(Hit::CloseTab(i)) => {
                    self.close_tab(i);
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
                Some(Hit::Menu) => {
                    self.toggle_sidebar();
                    return;
                }
                None => {}
            },
            Input::Press { x, y, button: 2, .. } => {
                if let Some(Hit::Tab(i) | Hit::CloseTab(i)) = self.chrome.hit(*x, *y) {
                    self.close_tab(i);
                    return;
                }
            }
            _ => {}
        }
        // The sidebar's own: its edge (dragged to resize it), the pointer over it (not dragging
        // from elsewhere), a click, the wheel.
        if self.sidebar.open {
            let over = |x: f32, y: f32, s: &Self| x < s.side_w && y > s.bar_px();
            let edge = |x: f32, y: f32, s: &Self| (x - s.side_w).abs() <= 4.0 * s.scale && y > s.bar_px();
            match inp {
                Input::Press { x, y, button: 1, .. } if edge(x, y, self) => {
                    self.side_drag = true;
                    return;
                }
                Input::Motion { x, held: true, .. } if self.side_drag => {
                    self.sidebar.drag_to(x, self.scale);
                    return;
                }
                Input::Release { .. } | Input::Motion { held: false, .. } if self.side_drag => {
                    self.side_drag = false;
                    return;
                }
                Input::Motion { x, y, held: false } if edge(x, y, self) => {
                    self.sidebar.hover = None;
                    self.set_pointer(ui::Pointer::ResizeH);
                    return;
                }
                Input::Motion { x, y, held: false } if over(x, y, self) => {
                    self.sidebar.hover = self.sidebar.at(x, y);
                    self.set_pointer(if self.sidebar.hover.is_some() { ui::Pointer::Hand } else { ui::Pointer::Arrow });
                    return;
                }
                Input::Press { x, y, button: 1, .. } if over(x, y, self) => {
                    if let Some(act) = self.sidebar.at(x, y) {
                        self.sidebar_act(act);
                    }
                    return;
                }
                Input::Press { x, y, .. } | Input::Wheel { x, y, .. } if over(x, y, self) => {
                    if let Input::Wheel { lines, .. } = inp {
                        let n = self.wheel_lines(lines);
                        self.sidebar.wheel(n);
                    }
                    return;
                }
                Input::Motion { .. } => self.sidebar.hover = None,
                _ => {}
            }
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
                self.close_tab(cur);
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
                let (row, col) = self.cell_at(x, y);
                let shape = self.panes[cur].pointer(row, col);
                self.set_pointer(shape);
                if !held {
                    self.panes[cur].mouse(Mouse::Hover, row, col)
                } else {
                    self.panes[cur].mouse(Mouse::Drag, row, col)
                }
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
            Input::Wheel { lines, x, y } => {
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

    /// Input for the open page (settings or the launcher).
    fn page_input(&mut self, inp: Input) {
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
                } else if let Some((account, name, reference, cloud)) = fx.message {
                    self.page = None;
                    self.message_remote(account, &name, &reference, cloud);
                } else if fx.close {
                    self.page = None;
                }
            }
            None => {}
        }
    }

    fn open_launcher(&mut self) {
        let here = self.panes.get(self.current).map(|p| (p.s.account.clone(), p.s.cwd.clone()));
        let tabs = self.panes.iter().enumerate().filter(|(_, p)| !p.s.session_id.is_empty()).map(|(i, p)| (p.s.session_id.clone(), i)).collect();
        let l = launcher::Launcher::new(&self.cfg, here, !self.panes.is_empty(), self.waker.clone(), &self.bin, tabs, self.running.clone());
        self.page = Some(Page::Launcher(Box::new(l)));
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

    /// Open or close the sidebar. Opening it asks again what's running on this computer.
    fn toggle_sidebar(&mut self) {
        self.sidebar.open = !self.sidebar.open;
        self.sidebar.hover = None;
        if self.sidebar.open && self.sidebar.group == sidebar::Group::Devices {
            self.running.borrow_mut().load_live(&self.bin, &self.cfg.accounts, self.waker.clone());
        }
        self.dirty = true;
    }

    /// A click on a sidebar row.
    fn sidebar_act(&mut self, act: sidebar::Act) {
        use sidebar::Act;
        self.dirty = true;
        match act {
            // Devices: this computer's list, asked again.
            Act::Show(g) => {
                if g == sidebar::Group::Devices {
                    self.running.borrow_mut().load_live(&self.bin, &self.cfg.accounts, self.waker.clone());
                }
                self.sidebar.show(g);
            }
            Act::Tab(i) => {
                self.page = None;
                self.switch(i);
            }
            Act::New => self.open_launcher(),
            Act::Here(i) => {
                let Some(l) = self.running.borrow().live.get(i).cloned() else { return };
                if let Some(t) = self.panes.iter().position(|p| p.s.session_id == l.session) {
                    self.page = None;
                    self.switch(t);
                } else if let Some(a) = self.cfg.accounts.get(l.account).cloned() {
                    self.page = None;
                    self.open_copy(a, l.cwd, &l.session);
                }
            }
            Act::Other(i) => {
                let Some(r) = self.running.borrow().remote.get(i).cloned() else { return };
                // Offline: a message couldn't reach it (its row takes no click anyway).
                if r.offline() {
                    return;
                }
                if let Some(a) = self.cfg.accounts.get(r.account).cloned() {
                    self.page = None;
                    self.message_remote(a, &r.name, &r.reference, r.cloud);
                }
            }
            Act::Find => self.running.borrow_mut().load_remote(&self.cfg, &self.bin, self.waker.clone()),
        }
    }

    fn toggle_settings(&mut self) {
        if matches!(self.page, Some(Page::Settings(_))) {
            self.page = None;
            return;
        }
        let st = settings::Settings::new(&self.cfg, self.live(), self.waker.clone());
        self.page = Some(Page::Settings(Box::new(st)));
    }

    fn settings_effects(&mut self, fx: settings::SetFx) {
        if let Some(o) = fx.preview_opacity
            && self.opacity_preview != Some(o)
        {
            self.opacity_preview = Some(o);
            self.retheme = true;
        }
        if fx.config_changed {
            let keep_bin = self.bin.clone();
            let was = (self.cfg.opacity, self.opacity_preview.take());
            let side_was = self.cfg.sidebar_width;
            self.cfg = Config::load();
            self.bin = keep_bin;
            // A width set in Settings applies now (a dragged one stays until then).
            if self.cfg.sidebar_width != side_was {
                self.sidebar.width_pt = self.cfg.sidebar_width.unwrap_or(config::SIDEBAR_DEFAULT) as f32;
            }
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
            // The font size, right away.
            let pt = self.cfg.font_size.filter(|s| (6.0..=48.0).contains(s)).unwrap_or(12.0);
            if !self.font_fixed && (pt - self.font_pt).abs() > 1e-3 {
                self.font_pt = pt;
                self.fonts = Fonts::new(&self.font, pt, 10.5, self.scale);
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

    /// The title bar's height, in pixels.
    fn bar_px(&self) -> f32 {
        (chrome::BAR_H * self.scale).round()
    }

    /// Window pixel → grid cell.
    fn cell_at(&self, x: f32, y: f32) -> (i32, i32) {
        let (cw, ch) = (self.fonts.m.cw.max(1) as f32, self.fonts.m.ch.max(1) as f32);
        (((y - self.grid_at.1) / ch).floor() as i32, ((x - self.grid_at.0) / cw).floor() as i32)
    }

    /// Do what a tab asked of the window.
    fn effects(&mut self, fx: Fx, tab: usize) {
        if let Some(t) = fx.copy {
            let _ = self.clipboard.set_clipboard_text(&t);
            let _ = self.clipboard.set_primary_selection_text(&t);
        }
        if let Some(t) = fx.primary {
            let _ = self.clipboard.set_primary_selection_text(&t);
        }
        if fx.paste {
            match clipboard_png() {
                Some(png) => self.panes[tab].paste_image(&png),
                None => {
                    if let Ok(t) = self.clipboard.clipboard_text() {
                        self.panes[tab].paste_text(&t);
                    }
                }
            }
        }
        if fx.paste_text
            && let Ok(t) = self.clipboard.clipboard_text()
        {
            self.panes[tab].paste_text(&t);
        }
        if fx.settings {
            self.toggle_settings();
        }
        if let Some(t) = fx.open_link {
            platform::open(std::ffi::OsStr::new(&t));
        }
        if let Some(arg) = fx.add_dir {
            self.add_dir(tab, &arg);
        }
        if let Some((id, choice, show)) = fx.handoff {
            let open = self.handoffs.answer(&self.cfg, &mut self.panes, id, choice, show);
            self.open_for_handoffs(open);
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
        if fx.close {
            self.close_tab(tab);
        }
    }

    /// Take in what every engine said; flash the window when a tab wants the user and they're
    /// elsewhere.
    fn pump_engines(&mut self, window: &mut sdl3::video::Window) {
        // The running sessions first: the launcher rebuilds its rows from them.
        if self.running.borrow_mut().pump() {
            self.dirty = true;
        }
        let changed = match self.page.as_mut() {
            Some(Page::Settings(st)) => st.pump(),
            Some(Page::Launcher(l)) => l.pump(),
            None => false,
        };
        if changed {
            self.dirty = true;
        }
        let mut wants = false;
        let mut notes = Vec::new();
        for (i, p) in self.panes.iter_mut().enumerate() {
            let was = p.s.attention;
            if p.pump() {
                self.dirty = true;
            }
            let notice = p.s.notice.take();
            // A scratch tab's sessions are written down as soon as they have ids (to delete later).
            if p.s.scratch && !p.s.kept && !p.s.session_id.is_empty() && !p.s.scratch_ids.contains(&p.s.session_id) {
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
            if !token.as_deref().is_some_and(|t| platform::activate(window.raw(), t)) {
                window.raise();
            }
        }
        // Crud-Code started again: open what it asked for, here.
        let asked: Vec<instance::Request> = self.instance_rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for r in asked {
            self.open_request(r, window);
        }
        // Handoffs: new asks, cancellations, finished work turns.
        let open = self.handoffs.pump(&self.cfg, &mut self.panes, &self.mru);
        self.open_for_handoffs(open);
        if self.panes.iter().enumerate().any(|(i, p)| p.handoff.is_some() && (i != self.current || !self.focused)) {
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
    }

    /// Whole wheel steps from a (possibly fractional) wheel delta. Touchpads and smooth-scrolling
    /// wheels send a fraction of a step per event; rounding each one alone gives nothing at all.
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

    /// Open the tabs handoffs need (in the background unless the user asked to see them) and give
    /// each its task.
    fn open_for_handoffs(&mut self, open: Vec<(config::Account, PathBuf, u64)>) {
        for (account, folder, id) in open {
            let tab = self.spawn_tab(account, folder);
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
        let s = &mut p.s;
        let raw = config::expand(arg);
        let raw = if raw.is_absolute() { raw } else { s.cwd.join(raw) };
        let path = match std::fs::canonicalize(&raw) {
            Ok(d) if d.is_dir() => d,
            Ok(_) => return s.note(session::Kind::Error, format!("{} isn't a folder", config::tilde(&raw))),
            Err(e) => return s.note(session::Kind::Error, format!("can't add {}: {e}", config::tilde(&raw))),
        };
        let shown = config::tilde(&path);
        if path.starts_with(&s.cwd) || s.opts.add_dirs.iter().any(|d| path.starts_with(d)) {
            return s.note(session::Kind::Sys, format!("Claude can already work in {shown}."));
        }
        if let Err(why) = sandbox::may_add(&self.cfg, &s.account, &path) {
            return s.note(session::Kind::Error, why);
        }
        if s.busy {
            return s.note(session::Kind::Sys, "Claude is still working. /add-dir again once it's done (or after Esc): adding a folder restarts the engine.");
        }
        s.opts.add_dirs.push(path.to_string_lossy().into_owned());
        prepare(s, &self.cfg);
        s.restart();
        s.note(session::Kind::Sys, format!("✦ Claude can now read and edit {shown} too, in this tab (it's forgotten when the tab closes)."));
        self.dirty = true;
    }

    /// Quitting: scratch tabs not kept go with the app (here, not on a thread: the process ends).
    fn quit_scratch(&mut self) {
        for p in std::mem::take(&mut self.panes) {
            if p.s.scratch && !p.s.kept {
                let folder = p.s.cwd.clone();
                drop(p);
                scratch::discard(&folder);
            }
        }
    }

    /// A kept scratch chat, back where it left off (on its own account).
    /// What a later start of Crud-Code asked for (its folder, a scratch chat, the launcher,
    /// settings), opened here; then the window comes to the front.
    fn open_request(&mut self, r: instance::Request, window: &mut sdl3::video::Window) {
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
            if r.cont || r.resume.is_some() || r.model.is_some() {
                if self.record {
                    launcher::remember(&a.name, &dir);
                }
                let mut s = Session::new(a, dir, self.bin.clone(), self.waker.clone());
                s.opts.model = r.model.clone();
                prepare(&mut s, &self.cfg);
                s.start(None, false);
                let mut p = Pane::new(s, self.waker.clone());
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
        if !r.token.as_deref().is_some_and(|t| platform::activate(window.raw(), t)) {
            window.raise();
        }
        self.dirty = true;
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

    /// Start a message to a session on another device or in the cloud: Claude sends it, from a tab on that
    /// account with Remote Control on (the current one if it is, else the last such tab, else a
    /// new scratch tab with it turned on). The input gets the start of the request; you finish it.
    /// Only a Claude session with Remote Control on can reach another device's (with its
    /// SendMessage tool): a tab on that account that has it on, else a new scratch chat with it
    /// on, which says why it's there.
    fn message_remote(&mut self, account: config::Account, name: &str, reference: &str, cloud: bool) {
        let place = if cloud { "in the cloud" } else { "on another device" };
        let on = |p: &Pane| p.s.account.name == account.name && p.s.remote.on;
        let at = if self.panes.get(self.current).is_some_and(on) { Some(self.current) } else { self.panes.iter().rposition(on) };
        match at {
            Some(i) => self.switch(i),
            None => {
                self.new_scratch(account);
                // On as the engine starts (its handshake turns it on).
                if let Some(p) = self.panes.last_mut() {
                    p.s.remote.on = true;
                    p.s.remote.state = "connecting".into();
                    p.s.note(session::Kind::Sys, format!("\u{2197} For your message to \u{201c}{name}\u{201d} {place}. Only a Claude session with Remote Control on can reach it, so this scratch chat has it on: send the message below and Claude passes it on (with SendMessage). Close the tab when you're done."));
                }
            }
        }
        if let Some(p) = self.panes.get_mut(self.current) {
            p.ed.set(&format!("Use SendMessage to send this to my session \u{201c}{name}\u{201d} [{reference}] {place}: "));
        }
        self.dirty = true;
    }

    fn open_kept(&mut self, c: scratch::Chat) {
        let Some(account) = self.cfg.account(&c.account).cloned() else { return };
        let mut s = Session::new(account, c.folder.clone(), self.bin.clone(), self.waker.clone());
        s.scratch = true;
        s.kept = true;
        s.scratch_name = (!c.name.is_empty()).then(|| c.name.clone());
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.resume_at_start(None);
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.page = None;
        self.dirty = true;
    }

    /// A scratch tab: in its own folder, out of the recents, deleted when it closes (unless kept).
    fn new_scratch(&mut self, account: config::Account) {
        let cwd = match scratch::open(&account) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("crud-code: couldn't make a scratch folder: {e}");
                return;
            }
        };
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        s.scratch = true;
        prepare(&mut s, &self.cfg);
        s.start(None, false);
        let mut p = Pane::new(s, self.waker.clone());
        p.s.note(session::Kind::Sys, SCRATCH_NOTE);
        self.panes.push(p);
        self.switch(self.panes.len() - 1);
        self.page = None;
        self.dirty = true;
    }

    fn new_tab(&mut self, account: config::Account, cwd: PathBuf) {
        // A kept scratch chat opens where it left off; anywhere else among the scratch folders
        // (Ctrl+T or Ctrl+Shift+T from a scratch tab) is a new scratch chat.
        if scratch::is_scratch(&cwd) {
            return match scratch::kept_in(&cwd) {
                Some(c) => self.open_kept(c),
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

    /// Close a tab (its engine is killed with it); the last tab closing quits.
    fn close_tab(&mut self, i: usize) {
        if i >= self.panes.len() {
            return;
        }
        let p = self.panes.remove(i);
        let gone = p.id;
        forget_scratch(p);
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

const SCRATCH_NOTE: &str = "✎ A scratch chat: it isn't kept. Closing the tab deletes it, unless you /keep it (/keep <name> names it too).";

/// A closed scratch tab: stop its engine, then delete its sessions (on another thread), unless
/// it was kept.
fn forget_scratch(p: Pane) {
    if !p.s.scratch || p.s.kept {
        return;
    }
    let folder = p.s.cwd.clone();
    drop(p);
    std::thread::spawn(move || scratch::discard(&folder));
}

/// A PNG on the clipboard (Ctrl+V image paste), straight from SDL.
fn clipboard_png() -> Option<Vec<u8>> {
    use sdl3::sys::clipboard::{SDL_GetClipboardData, SDL_HasClipboardData};
    let mime = c"image/png";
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
        (v.len() > 64).then_some(v)
    }
}

fn write_png(path: &str, w: u32, h: u32, rgba: &[u8]) {
    let file = std::fs::File::create(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().expect("png header");
    wr.write_image_data(rgba).expect("png data");
}
