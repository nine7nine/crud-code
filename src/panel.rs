//! What a display tool shows in the conversation besides text: worked out off the window's
//! thread when Claude's call comes (Claude's answer waits for it), then kept for the call's
//! result to show.

use serde_json::Value;

#[derive(Debug)]
pub enum Panel {
    /// show_sanitizer: a log's problems.
    Sanitizer(crate::sanitizer::Log),
    /// show_processes: processes, live.
    Processes(std::sync::Arc<crate::procs::Live>),
    /// show_profile: a flame graph and the hottest functions.
    Profile(crate::profile::Profile),
}

/// What a click on a panel does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// A live panel stops updating, or starts again.
    Stop,
    Resume,
    /// A profile's view: 0 the flame graph, 1 the list.
    Tab(u8),
    /// A profile's flame graph zoomed to this node.
    Zoom(u32),
}

/// Something in a panel to click: where, in which block.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub r: crate::desk::Rect,
    pub block: usize,
    pub act: Act,
}

/// The tab's panels over the rows kept for them (`at`: the grid's corner, `cell`: a cell's size,
/// `mouse`: where the pointer is). Backgrounds now; text in `d`, to play after. What to click.
pub fn draw(
    r: &mut crate::render::Renderer,
    d: &mut crate::desk::Desk,
    bands: &[crate::pics::Band],
    blocks: &[crate::session::Block],
    at: (f32, f32),
    cell: (f32, f32),
    mouse: (f32, f32),
) -> Vec<Hit> {
    let mut hits = Vec::new();
    for band in bands.iter().filter(|b| b.panel) {
        match blocks.get(band.block).and_then(|b| b.panel.as_deref()) {
            Some(Panel::Processes(live)) => crate::procs::draw(r, d, band, live, at, cell, mouse, &mut hits),
            Some(Panel::Profile(p)) => crate::profile::draw(r, d, band, p, at, cell, mouse, &mut hits),
            Some(Panel::Sanitizer(_)) | None => {}
        }
    }
    hits
}

/// A click on a panel in `blocks`.
pub fn act(blocks: &[crate::session::Block], h: &Hit) {
    match blocks.get(h.block).and_then(|b| b.panel.as_deref()) {
        Some(Panel::Processes(live)) => live.stop(h.act == Act::Stop),
        Some(Panel::Profile(p)) => crate::profile::act(p, h.act),
        _ => {}
    }
}

/// A call's work, done: what Claude hears, whether that's an error, and what's shown.
pub struct Done {
    pub text: String,
    pub is_error: bool,
    pub panel: Option<Panel>,
}

/// Which call a panel is for: the tool and its arguments, as both the call (to Crud-Code's
/// server) and its result (in the conversation) have them.
pub fn key(tool: &str, args: &Value) -> String {
    format!("{}\n{}", tool.trim_start_matches("mcp__crud__"), args)
}
