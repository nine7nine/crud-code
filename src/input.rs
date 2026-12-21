//! SDL keyboard and mouse events, turned into what the UI handles: the C version's notcurses keys
//! (NCKEY_*) with modifiers, typed text, and mouse events in cell coordinates.
//!
//! A window gets what a terminal couldn't deliver reliably: Shift+Enter, Ctrl+Shift chords, key
//! releases and real clipboard pastes. So there is no "paste burst" guessing as in the C version:
//! a newline is only ever inserted by an explicit key (or a paste), never inferred.

use sdl3::event::Event;
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::MouseButton;

pub use crate::keys::{Key, Mods};

fn mods_of(m: Mod) -> Mods {
    Mods {
        ctrl: m.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD),
        shift: m.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD),
        alt: m.intersects(Mod::LALTMOD | Mod::RALTMOD),
        sup: m.intersects(Mod::LGUIMOD | Mod::RGUIMOD),
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Input {
    Key(Key, Mods),
    /// Typed text (from the input method: composed characters arrive whole).
    Text(String),
    /// A mouse button went down at window pixel (x, y); `clicks` counts multi-clicks.
    Press {
        x: f32,
        y: f32,
        button: u8,
        clicks: u8,
        mods: Mods,
    },
    Release {
        x: f32,
        y: f32,
        button: u8,
    },
    /// The pointer moved; `held` while the left button is down.
    Motion {
        x: f32,
        y: f32,
        held: bool,
    },
    /// Wheel lines (positive: away from the user, i.e. scroll up) at window pixel (x, y);
    /// `across`, sideways (positive: to the right). `at`: when, by the events' clock
    /// (nanoseconds); `touchpad`: parts of a step, as a touchpad sends (or a smooth wheel).
    Wheel {
        lines: f32,
        across: f32,
        x: f32,
        y: f32,
        at: u64,
        touchpad: bool,
    },
}

fn key_of(kc: Keycode) -> Option<Key> {
    Some(match kc {
        Keycode::Return | Keycode::KpEnter => Key::Enter,
        Keycode::Escape => Key::Esc,
        Keycode::Tab => Key::Tab,
        Keycode::Backspace => Key::Backspace,
        Keycode::Delete => Key::Del,
        Keycode::Insert => Key::Insert,
        Keycode::Up => Key::Up,
        Keycode::Down => Key::Down,
        Keycode::Left => Key::Left,
        Keycode::Right => Key::Right,
        Keycode::Home => Key::Home,
        Keycode::End => Key::End,
        Keycode::PageUp => Key::PgUp,
        Keycode::PageDown => Key::PgDown,
        Keycode::F1 => Key::F(1),
        Keycode::F2 => Key::F(2),
        Keycode::F3 => Key::F(3),
        Keycode::F4 => Key::F(4),
        Keycode::F5 => Key::F(5),
        Keycode::F6 => Key::F(6),
        Keycode::F7 => Key::F(7),
        Keycode::F8 => Key::F(8),
        Keycode::F9 => Key::F(9),
        Keycode::F10 => Key::F(10),
        Keycode::F11 => Key::F(11),
        Keycode::F12 => Key::F(12),
        _ => return None,
    })
}

fn button_no(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
        MouseButton::X1 => 4,
        MouseButton::X2 => 5,
        _ => 0,
    }
}

/// The input for an SDL event, if it is one; window coordinates are converted to pixels with
/// `density` (SDL reports points). `held_mods`: the keyboard's modifiers now (for clicks).
pub fn translate(ev: &Event, density: f32, held_mods: Mod) -> Option<Input> {
    match ev {
        Event::KeyDown { keycode: Some(kc), keymod, .. } => {
            let mods = mods_of(*keymod);
            if let Some(k) = key_of(*kc) {
                return Some(Input::Key(k, mods));
            }
            // A printable key: plain typing arrives as TextInput; with Ctrl or Alt it's a chord.
            if mods.ctrl || mods.alt {
                let code = *kc as u32;
                if code < 0x4000_0000
                    && let Some(c) = char::from_u32(code).filter(|c| !c.is_control())
                {
                    return Some(Input::Key(Key::Char(c.to_ascii_lowercase()), mods));
                }
            }
            None
        }
        Event::TextInput { text, .. } => Some(Input::Text(text.clone())),
        Event::MouseButtonDown { mouse_btn, clicks, x, y, .. } => {
            let mods = mods_of(held_mods);
            Some(Input::Press { x: x * density, y: y * density, button: button_no(*mouse_btn), clicks: *clicks, mods })
        }
        Event::MouseButtonUp { mouse_btn, x, y, .. } => Some(Input::Release { x: x * density, y: y * density, button: button_no(*mouse_btn) }),
        Event::MouseMotion { mousestate, x, y, .. } => Some(Input::Motion { x: x * density, y: y * density, held: mousestate.left() }),
        Event::MouseWheel { timestamp, x: across, y, mouse_x, mouse_y, direction, .. } => {
            // As the system delivers it: with natural scrolling on, SDL says "flipped" and the values
            // are already inverted, which is what the user chose. (config.json reverse_scroll flips it.)
            let _ = direction;
            // With Shift held, a wheel goes sideways (down: to the right), as elsewhere.
            let (lines, across) = if mods_of(held_mods).shift && *across == 0.0 { (0.0, -*y) } else { (*y, *across) };
            let touchpad = lines.fract() != 0.0 || across.fract() != 0.0;
            Some(Input::Wheel { lines, across, x: mouse_x * density, y: mouse_y * density, at: *timestamp, touchpad })
        }
        _ => None,
    }
}
