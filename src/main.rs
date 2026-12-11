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
mod editor;
mod engine;
mod fonts;
mod grid;
mod history;
mod input;
mod keys;
mod markup;
mod protocol;
mod render;
mod session;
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
    /// Snapshot test hook: type this into the input (opens menus) before the snapshot.
    type_: Option<String>,
}

const USAGE: &str = "usage: crud-cli [dir] [--account <name>] [-c | -r <name|id>] [--model <m>] [--claude-bin <path>]\n                [--theme <preset>] [--font <family>] [--font-size <pt>] [--size WxH] [--snapshot <out.png>]";

fn args() -> Args {
    let mut a = Args { theme: "crud-cli".into(), font: "Hack".into(), font_pt: 12.0, snapshot: None, size: (1180, 820), dir: None, account: None, resume: None, model: None, claude_bin: None, send: None, cont: false, type_: None };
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
            "--continue" | "-c" => a.cont = true,
            "--model" => a.model = it.next(),
            "--claude-bin" => a.claude_bin = it.next(),
            "--send" => a.send = it.next(),
            "--type" => a.type_ = it.next(),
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
    let mut a = args();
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
    first.start(None, false);
    let mut first = Pane::new(first, waker.clone());
    if a.cont || a.resume.is_some() {
        first.resume_at_start(a.resume.as_deref());
    }

    let mut app = App {
        quit: false,
        dirty: true,
        panes: vec![first],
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
        let busy = app.panes.iter().any(|p| p.animating());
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
            let ready = app.panes.iter().all(|p| p.s.settled() || !p.s.alive);
            if ready && !sent && let Some(t) = &a.send {
                // As if typed and entered, so crud-cli's own commands run too.
                app.panes[0].paste_text(t);
                let fx = app.panes[0].key(Key::Enter, keys::Mods::default());
                app.effects(fx, 0);
                sent = true;
            }
            let done = a.send.is_none() || (sent && app.panes.iter().all(|p| !p.animating() || p.s.perm.is_some()));
            if ready && done && let Some(t) = a.type_.take() {
                app.panes[0].text(&t);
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
        let (pw, ph) = window.size_in_pixels();
        if a.snapshot.is_some() {
            r.offscreen(pw, ph);
        }
        let tabs: Vec<Tab> = app.panes.iter().map(|p| Tab { title: p.s.title(), account: p.s.account.name.clone(), work: p.s.account.is_work(), attention: p.s.attention }).collect();
        let now = Instant::now();
        // The window's title follows the tab (task switchers, docks).
        let t = &tabs[app.current];
        let want = format!("{} · {} — crud-cli", t.account, t.title);
        if want != window.title() {
            let _ = window.set_title(&want);
        }
        loop {
            r.begin(pw, ph);
            app.chrome.draw(&mut r, &mut app.fonts, &palette, pw as f32, ph as f32, app.scale, app.maximized, &tabs, app.current);
            let (gx, gy, rows, cols) = layout(pw as f32, ph as f32, app.scale, &app.fonts.m);
            app.grid_at = (gx, gy);
            grid.resize(rows, cols);
            app.panes[app.current].draw(&mut grid, now);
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
        // The window's own keys: tabs and quitting. Everything else is the tab's.
        let fx = match inp {
            Input::Key(Key::Char('q'), m) if m.ctrl => {
                self.quit = true;
                return;
            }
            // Ctrl+T: a new tab like this one; Ctrl+Shift+T: the same folder on the other account.
            Input::Key(Key::Char('t'), m) if m.ctrl => {
                let p = &self.panes[cur];
                let account = if m.shift { self.cfg.other(&p.s.account.name).clone() } else { p.s.account.clone() };
                let cwd = p.s.cwd.clone();
                self.new_tab(account, cwd);
                return;
            }
            Input::Key(Key::Char('w'), m) if m.ctrl && m.shift => {
                self.close_tab(cur);
                return;
            }
            Input::Key(Key::Char('r'), m) if m.ctrl && m.shift => {
                let p = &mut self.panes[cur];
                p.s.restart();
                p.s.note(session::Kind::Sys, "✦ engine restarted");
                return;
            }
            Input::Key(Key::Tab, m) if m.ctrl => {
                let n = self.panes.len();
                self.switch(if m.shift { (cur + n - 1) % n } else { (cur + 1) % n });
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
                self.chrome.hover = self.chrome.hit(x, y);
                let (row, col) = self.cell_at(x, y);
                let shape = if self.chrome.hover.is_some() { ui::Pointer::Hand } else { self.panes[cur].pointer(row, col) };
                self.set_pointer(shape);
                if !held {
                    self.panes[cur].mouse(Mouse::Hover, row, col)
                } else {
                    self.panes[cur].mouse(Mouse::Drag, row, col)
                }
            }
            Input::Press { x, y, button: 1, clicks, .. } => match self.chrome.hit(x, y) {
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
                    self.switch(i);
                    return;
                }
                Some(Hit::NewTab) => {
                    let (account, cwd) = (self.panes[cur].s.account.clone(), self.panes[cur].s.cwd.clone());
                    self.new_tab(account, cwd);
                    return;
                }
                None => {
                    let (row, col) = self.cell_at(x, y);
                    self.panes[cur].mouse(Mouse::Press { clicks }, row, col)
                }
            },
            Input::Press { x, y, button: 2, .. } => {
                if let Some(Hit::Tab(i)) = self.chrome.hit(x, y) {
                    self.close_tab(i);
                } else if let Ok(t) = self.clipboard.primary_selection_text() {
                    self.panes[cur].paste_text(&t);
                }
                return;
            }
            Input::Release { x, y, button: 1 } => {
                let (row, col) = self.cell_at(x, y);
                self.panes[cur].mouse(Mouse::Release, row, col)
            }
            Input::Wheel { lines, x, y } => {
                let (row, col) = self.cell_at(x, y);
                self.panes[cur].mouse(Mouse::Wheel(lines.round() as i32), row, col)
            }
            _ => return,
        };
        self.effects(fx, cur);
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
        };
        if let Ok(c) = sdl3::mouse::Cursor::from_system(sys) {
            c.set();
            self.cursor = Some(c);
        }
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
        if fx.close {
            self.close_tab(tab);
        }
    }

    /// Take in what every engine said; flash the window when a tab wants the user and they're
    /// elsewhere.
    fn pump_engines(&mut self, window: &mut sdl3::video::Window) {
        let mut wants = false;
        for (i, p) in self.panes.iter_mut().enumerate() {
            let was = p.s.attention;
            if p.pump() {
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
        self.panes.push(Pane::new(s, self.waker.clone()));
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
