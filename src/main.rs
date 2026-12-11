//! crud-cli: a standalone SDL front-end for the Claude Code CLI.
//!
//! One window, a tab per session, each session the official `claude` engine running headless under
//! the account the tab belongs to (personal or work). The conversation is drawn into a character
//! grid (grid.rs) the way the C version drew into a notcurses plane, so it keeps crud-cli's look;
//! the window around it (chrome.rs, theme.rs) is the app's own.
//!
//! Phase 1 (this): the window, the grid renderer, fonts, chrome and input, on a test screen.
//!
//!   crud-cli [--theme <preset>] [--font <family>] [--font-size <pt>] [--snapshot <out.png>]
//!   CRUD_SHADOW=0: no KWin window shadow.

mod chrome;
mod demo;
mod fonts;
mod grid;
mod input;
mod render;
mod shadow;
mod sprites;
mod theme;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sdl3::event::{Event, WindowEvent};

use chrome::{Account, Button, Chrome, Hit, HitGeom, SharedGeom, Tab};
use fonts::Fonts;
use grid::Grid;
use input::{Input, Key};
use render::{Renderer, Theme};
use theme::Appearance;

/// Space between the window's edges and the grid, in logical pixels.
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 8.0;

struct Args {
    theme: String,
    font: String,
    font_pt: f32,
    snapshot: Option<String>,
    size: (u32, u32),
}

fn args() -> Args {
    let mut a = Args { theme: "crud-cli".into(), font: "Hack".into(), font_pt: 12.0, snapshot: None, size: (1180, 820) };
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
            "-h" | "--help" => {
                eprintln!("usage: crud-cli [--theme <preset>] [--font <family>] [--font-size <pt>] [--size WxH] [--snapshot <out.png>]");
                eprintln!("themes: {}", theme::PRESETS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", "));
                std::process::exit(0);
            }
            _ => {}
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
    let mut app = App {
        quit: false,
        dirty: true,
        demo: demo::Demo { input: String::new(), sent: Vec::new() },
        tabs: vec![
            Tab { title: "crud-cli".into(), account: Account::Personal, attention: false },
            Tab { title: "VICINITY".into(), account: Account::Work, attention: true },
        ],
        current: 0,
        chrome: Chrome::from_system(),
        maximized: false,
        scale,
        density: window.pixel_density().max(0.5),
        fonts,
        font: a.font.clone(),
        font_pt: a.font_pt,
    };
    let mut grid = Grid::new(1, 1);

    if a.snapshot.is_none() {
        video.text_input().start(&window);
    }
    let mut pump = sdl.event_pump().expect("event pump");
    while !app.quit {
        if !app.dirty {
            if let Some(ev) = pump.wait_event_timeout(Duration::from_millis(250)) {
                app.handle(ev, &mut window, keyboard.mod_state());
            }
        }
        while let Some(ev) = pump.poll_event() {
            app.handle(ev, &mut window, keyboard.mod_state());
        }
        if !app.dirty || app.quit {
            continue;
        }
        app.dirty = false;
        let (pw, ph) = window.size_in_pixels();
        if a.snapshot.is_some() {
            r.offscreen(pw, ph);
        }
        loop {
            r.begin(pw, ph);
            app.chrome.draw(&mut r, &mut app.fonts, &palette, pw as f32, ph as f32, app.scale, app.maximized, &app.tabs, app.current);
            let (gx, gy, rows, cols) = layout(pw as f32, ph as f32, app.scale, &app.fonts.m);
            grid.resize(rows, cols);
            demo::draw(&mut grid, &app.demo, app.tabs[app.current].account.label());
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

/// The app's state (Phase 1: the test screen and the tabs).
struct App {
    quit: bool,
    dirty: bool,
    demo: demo::Demo,
    tabs: Vec<Tab>,
    current: usize,
    chrome: Chrome,
    maximized: bool,
    scale: f32,
    density: f32,
    fonts: Fonts,
    font: String,
    font_pt: f32,
}

impl App {
    fn handle(&mut self, ev: Event, window: &mut sdl3::video::Window, mods: sdl3::keyboard::Mod) {
        match &ev {
            Event::Quit { .. } => self.quit = true,
            Event::Window { win_event, .. } => {
                match win_event {
                    WindowEvent::Maximized => self.maximized = true,
                    WindowEvent::Restored => self.maximized = false,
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
        match inp {
            Input::Key(Key::Char('q'), m) if m.ctrl => self.quit = true,
            Input::Key(Key::Char('t'), m) if m.ctrl => self.new_tab(),
            Input::Key(Key::Tab, m) if m.ctrl => {
                let n = self.tabs.len();
                self.current = if m.shift { (self.current + n - 1) % n } else { (self.current + 1) % n };
                self.tabs[self.current].attention = false;
            }
            Input::Key(Key::Backspace, _) => {
                self.demo.input.pop();
            }
            Input::Key(Key::Enter, _) if !self.demo.input.is_empty() => {
                self.demo.sent.push(std::mem::take(&mut self.demo.input));
            }
            Input::Text(t) => self.demo.input.push_str(&t),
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
                Some(Hit::Tab(i)) => {
                    self.current = i;
                    self.tabs[i].attention = false;
                }
                Some(Hit::NewTab) => self.new_tab(),
                None => {}
            },
            _ => {}
        }
    }

    fn new_tab(&mut self) {
        let account = if self.tabs.len() % 2 == 0 { Account::Personal } else { Account::Work };
        self.tabs.push(Tab { title: format!("session {}", self.tabs.len() + 1), account, attention: false });
        self.current = self.tabs.len() - 1;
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
