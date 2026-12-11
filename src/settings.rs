//! The settings page (gear button, Ctrl+, or /config): accounts, folders, each account's Claude
//! Code settings, handoffs, appearance and the raw files. A full-window page over the tabs.
//!
//! STUB: the interface main.rs uses. The real page replaces this file.

use std::path::PathBuf;
use std::time::Instant;

use serde_json::Value;

use crate::config::Config;
use crate::engine::Waker;
use crate::grid::Grid;
use crate::keys::{Key, Mods};
use crate::protocol::InitReply;
use crate::ui::{Mouse, Pointer};

/// What a running tab knows about its account, for the page (effective settings and where each
/// came from, the account's plan): one per account that has a tab open.
#[derive(Clone)]
pub struct Live {
    pub account: String,
    /// The engine's get_settings reply: `effective`, `sources` [{source, settings}], `applied`.
    pub settings: Option<Value>,
    pub init: Option<InitReply>,
}

/// What the page asks of the window.
#[derive(Default)]
pub struct SetFx {
    /// Close the page.
    pub close: bool,
    /// crud-cli's config.json changed: reload it.
    pub config_changed: bool,
    /// These accounts' settings changed: tabs on them re-read their engine's settings, and offer a
    /// restart where a change only applies to a new engine.
    pub accounts_changed: Vec<String>,
    /// Open this file or folder with the desktop's handler (or $VISUAL).
    pub open: Option<PathBuf>,
}

pub struct Settings {
    _cfg: Config,
}

impl Settings {
    pub fn new(cfg: &Config, _live: Vec<Live>, _wake: Waker) -> Settings {
        Settings { _cfg: cfg.clone() }
    }
    /// New live data (a tab's engine answered get_settings again).
    pub fn update_live(&mut self, _live: Vec<Live>) {}
    /// Background work finished (auth status checks, …). True if anything changed.
    pub fn pump(&mut self) -> bool {
        false
    }
    pub fn animating(&self) -> bool {
        false
    }
    pub fn draw(&mut self, g: &mut Grid, _now: Instant) {
        g.erase();
        g.set_fg(crate::ui::COL_OV_TITLE);
        g.put_str_yx(1, 2, "Settings (coming)  ·  esc to close");
    }
    pub fn key(&mut self, k: Key, _m: Mods) -> SetFx {
        SetFx { close: k == Key::Esc, ..SetFx::default() }
    }
    pub fn text(&mut self, _t: &str) -> SetFx {
        SetFx::default()
    }
    pub fn paste(&mut self, _t: &str) {}
    pub fn mouse(&mut self, _ev: Mouse, _row: i32, _col: i32) -> SetFx {
        SetFx::default()
    }
    pub fn pointer(&self, _row: i32, _col: i32) -> Pointer {
        Pointer::Arrow
    }
}
