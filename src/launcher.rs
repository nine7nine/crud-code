//! The new-tab launcher: pick a folder and an account, fast. Opened by the + button and Ctrl+T,
//! and shown at startup when crud-cli is launched from the desktop (no folder given).
//!
//! STUB: the interface main.rs uses.

use std::path::PathBuf;
use std::time::Instant;

use crate::config::{Account, Config};
use crate::engine::Waker;
use crate::grid::Grid;
use crate::keys::{Key, Mods};
use crate::ui::{Mouse, Pointer};

/// Note that a tab opened `cwd` on `account` (recent folders).
pub fn remember(_account: &str, _cwd: &std::path::Path) {}

#[derive(Default)]
pub struct LaunchFx {
    pub open: Option<(Account, PathBuf)>,
    pub close: bool,
}

pub struct Launcher {
    here: Option<(Account, PathBuf)>,
    closable: bool,
}

impl Launcher {
    /// `here`: the current tab's account and folder (Enter right away reopens it). `closable`:
    /// there are tabs to go back to.
    pub fn new(_cfg: &Config, here: Option<(Account, PathBuf)>, closable: bool, _wake: Waker) -> Launcher {
        Launcher { here, closable }
    }
    pub fn pump(&mut self) -> bool {
        false
    }
    pub fn animating(&self) -> bool {
        false
    }
    pub fn draw(&mut self, g: &mut Grid, _now: Instant) {
        g.erase();
        g.set_fg(crate::ui::COL_OV_TITLE);
        g.put_str_yx(1, 2, "New tab · enter opens here");
    }
    pub fn key(&mut self, k: Key, _m: Mods) -> LaunchFx {
        match k {
            Key::Enter => LaunchFx { open: self.here.clone(), close: false },
            Key::Esc if self.closable => LaunchFx { close: true, ..LaunchFx::default() },
            _ => LaunchFx::default(),
        }
    }
    pub fn text(&mut self, _t: &str) {}
    pub fn paste(&mut self, _t: &str) {}
    pub fn mouse(&mut self, _ev: Mouse, _row: i32, _col: i32) -> LaunchFx {
        LaunchFx::default()
    }
    pub fn pointer(&self, _row: i32, _col: i32) -> Pointer {
        Pointer::Arrow
    }
}
