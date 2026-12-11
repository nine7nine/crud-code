//! crud-cli: a standalone SDL front-end for the Claude Code CLI.
//!
//! One window, a tab per session, each session the official `claude` engine running headless under
//! the account the tab belongs to (personal or work). The conversation is drawn into a character
//! grid (grid.rs) the way the C version drew into a notcurses plane, so it keeps crud-cli's look;
//! the window around it (chrome.rs, theme.rs) is the app's own.
//!
//! Phase 2 (this): real sessions. Each tab runs an engine under its account; the view is plain
//! until Phase 3 ports the full UI.
//!
//!   crud-cli [dir] [--account <name>] [--resume <id>] [--model <m>] [--claude-bin <path>]
//!            [--theme <preset>] [--font <family>] [--font-size <pt>] [--snapshot <out.png>]
//!   CRUD_SHADOW=0: no KWin window shadow.  Accounts: ~/.config/crud-cli/config.json (config.rs).

mod chrome;
mod config;
mod engine;
mod fonts;
mod grid;
mod input;
mod protocol;
mod render;
mod session;
mod shadow;
mod sprites;
mod theme;
mod view;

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
use view::Editor;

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
}

const USAGE: &str = "usage: crud-cli [dir] [--account <name>] [--resume <id>] [--model <m>] [--claude-bin <path>]\n                [--theme <preset>] [--font <family>] [--font-size <pt>] [--size WxH] [--snapshot <out.png>]";

fn args() -> Args {
    let mut a = Args { theme: "crud-cli".into(), font: "Hack".into(), font_pt: 12.0, snapshot: None, size: (1180, 820), dir: None, account: None, resume: None, model: None, claude_bin: None, send: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--theme" => a.theme = it.next().unwrap_or_default(),
            "--font" => a.font = it.next().unwrap_or_default(),
            "--font-size" => a.font_pt = it.next().and_then(|v| v.parse().ok()).unwrap_or(12.0),
            "--snapshot" => a.snapshot = it.next(),
            "--size" => {
                if let Some((w, h)) = it.next().as_deref().and_then(|v| v.split_once('x')) {
                    a.size = (w.parse().unwrap_or(a.size.0), h.parse().unwrap_or(a.size.1));
                }
            }
            "--account" => a.account = it.next(),
            "--resume" | "-r" => a.resume = it.next(),
            "--model" => a.model = it.next(),
            "--claude-bin" => a.claude_bin = it.next(),
            "--send" => a.send = it.next(),
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                eprintln!("themes: {}", theme::PRESETS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "));
                std::process::exit(0);
            }
            d if !d.starts_with('-') && a.dir.is_none() => a.dir = Some(PathBuf::from(d)),
            other => eprintln!("crud-cli: ignoring {other}"),
        }
    }
    a
}

/// The grid's place in the window: (x, y, rows, cols) for a `w`×`h` pixel window.
fn layout(w: f32, h: f32, scale: f32, m: &fonts::Metrics) -> (f32, f32, i32, i32) {
    let top = (chrome::BAR_H * scale).round() + (PAD_Y * scale).round();
    let x = (PAD_X * scale).round();
    let rows = ((h - top - PAD_Y * scale) / m.ch as f32).floor().max(1.0) as i32;
    let cols = ((w - 2.0 * x) / m.cw as f32).floor().max(1.0) as i32;
    (x, top, rows, cols)
}

fn main() {
    let a = args();
    let appearance = Appearance::named(&a.theme).unwrap_or_else(|| {
        eprintln!("crud-cli: no theme \"{}\"; using crud-cli", a.theme);
        Appearance::default()
    });
    let palette = theme::palette(&appearance);
    let grid_theme = Theme { fg: 0xd0d0d0 };

    sdl3::hint::set("SDL_APP_ID", "crud-cli");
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
    let mut b = video.window("crud-cli", a.size.0, a.size.1);
    b.opengl().resizable().borderless().high_pixel_density();
    if a.snapshot.is_some() {
        b.hidden();
    }
    let flags = b.window_flags() | sdl3::sys::video::SDL_WINDOW_TRANSPARENT.0 as u32;
    b.set_window_flags(flags);
    let mut window = b.build().expect("window");
    let _ = window.set_minimum_size(480, 320);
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

    let cfg = Config::load();
    let cwd = a.dir.clone().map(|d| std::fs::canonicalize(&d).unwrap_or(d)).or_else(|| std::env::current_dir().ok()).unwrap_or_else(config::home);
    let account = match a.account.as_deref() {
        Some(n) => cfg.account(n).cloned().unwrap_or_else(|| {
            eprintln!("crud-cli: no account \"{n}\" (have: {})", cfg.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "));
            std::process::exit(2);
        }),
        None => cfg.account_for(&cwd).clone(),
    };
    let bin = a.claude_bin.clone().or_else(|| std::env::var("CRUD_CLAUDE_BIN").ok()).or_else(|| cfg.claude_bin.clone()).unwrap_or_else(|| "claude".into());
    let mut first = Session::new(account, cwd, bin.clone(), waker.clone());
    first.opts.model = a.model.clone();
    first.start(a.resume.clone(), false);

    let mut app = App {
        quit: false,
        dirty: true,
        panes: vec![Pane { s: first, ed: Editor::default(), scroll: 0 }],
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
    };
    let mut grid = Grid::new(1, 1);

    if a.snapshot.is_none() {
        video.text_input().start(&window);
    }
    let mut pump = sdl.event_pump().expect("event pump");
    let snap_deadline = Instant::now() + Duration::from_secs(if a.send.is_some() { 120 } else { 8 });
    let mut sent = false;
    while !app.quit {
        // Spinners tick while a turn runs; otherwise sleep until something happens.
        let busy = app.panes.iter().any(|p| p.s.busy);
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
            let ready = app.panes.iter().all(|p| p.s.init.is_some() || !p.s.alive);
            if ready && !sent && let Some(t) = &a.send {
                app.panes[0].s.submit(t, Vec::new());
                sent = true;
            }
            let done = a.send.is_none() || (sent && app.panes.iter().all(|p| !p.s.busy || p.s.perm.is_some()));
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
        let (pw, ph) = window.size_in_pixels();
        if a.snapshot.is_some() {
            r.offscreen(pw, ph);
        }
        let tabs: Vec<Tab> = app.panes.iter().map(|p| Tab { title: p.s.title(), account: p.s.account.name.clone(), work: p.s.account.is_work(), attention: p.s.attention }).collect();
        let now = Instant::now();
        loop {
            r.begin(pw, ph);
            app.chrome.draw(&mut r, &mut app.fonts, &palette, pw as f32, ph as f32, app.scale, app.maximized, &tabs, app.current);
            let (gx, gy, rows, cols) = layout(pw as f32, ph as f32, app.scale, &app.fonts.m);
            grid.resize(rows, cols);
            let p = &mut app.panes[app.current];
            view::draw(&mut grid, &p.s, &p.ed, &mut p.scroll, now);
            r.grid(&grid, &mut app.fonts, gx, gy, &grid_theme);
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
            eprintln!("crud-cli: wrote {path} ({w}x{h}, cell {}x{})", app.fonts.m.cw, app.fonts.m.ch);
            return;
        }
        window.gl_swap_window();
    }
}

/// A tab: its session, its input and how far it's scrolled.
struct Pane {
    s: Session,
    ed: Editor,
    /// Rows scrolled up from the bottom.
    scroll: usize,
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
                        self.panes[self.current].s.attention = false;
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
        self.dirty = true;
        let cur = self.current;
        let p = &mut self.panes[cur];
        match inp {
            Input::Key(Key::Char('q'), m) if m.ctrl => self.quit = true,
            // Ctrl+T: a new tab like this one; Ctrl+Shift+T: the same folder on the other account.
            Input::Key(Key::Char('t'), m) if m.ctrl => {
                let account = if m.shift { self.cfg.other(&p.s.account.name).clone() } else { p.s.account.clone() };
                let cwd = p.s.cwd.clone();
                self.new_tab(account, cwd);
            }
            Input::Key(Key::Char('w'), m) if m.ctrl => self.close_tab(cur),
            Input::Key(Key::Char('r'), m) if m.ctrl && !p.s.alive => {
                p.s.restart();
                p.s.note(session::Kind::Sys, "engine restarted");
            }
            Input::Key(Key::Tab, m) if m.ctrl => {
                let n = self.panes.len();
                self.switch(if m.shift { (cur + n - 1) % n } else { (cur + 1) % n });
            }
            Input::Key(Key::Tab, m) if m.shift => p.s.cycle_mode(),
            // The permission prompt takes the keys while it's up.
            Input::Key(k, _) if p.s.perm.is_some() && p.ed.text.is_empty() && matches!(k, Key::Up | Key::Down | Key::Enter | Key::Esc) => {
                let n = p.s.perm_options().len();
                match k {
                    Key::Up => p.s.perm_sel = (p.s.perm_sel + n - 1) % n,
                    Key::Down => p.s.perm_sel = (p.s.perm_sel + 1) % n,
                    Key::Enter => {
                        let sel = p.s.perm_sel;
                        p.s.answer(sel);
                    }
                    _ => p.s.answer(n - 1),
                }
            }
            Input::Text(t) if p.s.perm.is_some() && p.ed.text.is_empty() && t.len() == 1 && t.as_bytes()[0].is_ascii_digit() => {
                let n = p.s.perm_options().len();
                let d = (t.as_bytes()[0] - b'0') as usize;
                if (1..=n).contains(&d) {
                    p.s.answer(d - 1);
                }
            }
            Input::Key(Key::Esc, _) if p.s.busy => p.s.interrupt(),
            Input::Key(Key::Char('c'), m) if m.ctrl => {
                if !p.ed.text.is_empty() {
                    p.ed.take();
                } else if p.s.busy {
                    p.s.interrupt();
                }
            }
            Input::Key(Key::Enter, m) if m.shift || m.alt => p.ed.insert("\n"),
            Input::Key(Key::Enter, _) => {
                let text = p.ed.text.trim().to_string();
                if text.is_empty() {
                    return;
                }
                p.ed.take();
                p.scroll = 0;
                match text.as_str() {
                    "/quit" | "/exit" => self.quit = true,
                    t if t.starts_with('/') && p.s.client_command(t) => {}
                    t => p.s.submit(t, Vec::new()),
                }
            }
            Input::Key(Key::Backspace, _) => p.ed.backspace(),
            Input::Key(Key::Del, _) => p.ed.delete(),
            Input::Key(Key::Left, _) => p.ed.left(),
            Input::Key(Key::Right, _) => p.ed.right(),
            Input::Key(Key::Home, _) => p.ed.home(),
            Input::Key(Key::End, _) => p.ed.end(),
            Input::Key(Key::PgUp, _) => p.scroll += 10,
            Input::Key(Key::PgDown, _) => p.scroll = p.scroll.saturating_sub(10),
            Input::Wheel { lines, .. } => {
                let l = lines.round() as i64;
                p.scroll = (p.scroll as i64 + l * 3).max(0) as usize;
            }
            Input::Text(t) => p.ed.insert(&t),
            Input::Motion { x, y, .. } => self.chrome.hover = self.chrome.hit(x, y),
            Input::Press { x, y, button: 1, .. } => match self.chrome.hit(x, y) {
                Some(Hit::Button(Button::Close)) => self.quit = true,
                Some(Hit::Button(Button::Minimize)) => {
                    window.minimize();
                }
                Some(Hit::Button(Button::Maximize)) => {
                    if self.maximized {
                        window.restore();
                    } else {
                        window.maximize();
                    }
                }
                Some(Hit::Tab(i)) => self.switch(i),
                Some(Hit::NewTab) => {
                    let (account, cwd) = (p.s.account.clone(), p.s.cwd.clone());
                    self.new_tab(account, cwd);
                }
                None => {}
            },
            Input::Press { x, y, button: 2, .. } => {
                if let Some(Hit::Tab(i)) = self.chrome.hit(x, y) {
                    self.close_tab(i);
                }
            }
            _ => {}
        }
    }

    /// Take in what every engine said; flash the window when a tab wants the user and they're
    /// elsewhere.
    fn pump_engines(&mut self, window: &mut sdl3::video::Window) {
        let mut wants = false;
        for (i, p) in self.panes.iter_mut().enumerate() {
            let was = p.s.attention;
            if p.s.pump() {
                self.dirty = true;
            }
            if i == self.current && self.focused {
                p.s.attention = false;
            } else if p.s.attention && !was {
                wants = true;
            }
        }
        if wants {
            let _ = window.flash(sdl3::video::FlashOperation::UntilFocused);
        }
    }

    fn switch(&mut self, i: usize) {
        self.current = i.min(self.panes.len() - 1);
        self.panes[self.current].s.attention = false;
    }

    fn new_tab(&mut self, account: config::Account, cwd: PathBuf) {
        let mut s = Session::new(account, cwd, self.bin.clone(), self.waker.clone());
        s.start(None, false);
        self.panes.push(Pane { s, ed: Editor::default(), scroll: 0 });
        self.current = self.panes.len() - 1;
    }

    /// Close a tab (its engine is killed with it); the last tab closing quits.
    fn close_tab(&mut self, i: usize) {
        if self.panes.len() == 1 {
            self.quit = true;
            return;
        }
        self.panes.remove(i);
        if self.current >= self.panes.len() || self.current > i {
            self.current = self.current.saturating_sub(1).min(self.panes.len() - 1);
        }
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
