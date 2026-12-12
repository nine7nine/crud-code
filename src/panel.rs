//! What a display tool shows in the conversation besides text: worked out off the window's
//! thread when Claude's call comes (Claude's answer waits for it), then kept for the call's
//! result to show.

use serde_json::Value;

#[derive(Debug)]
pub enum Panel {
    /// show_sanitizer: a log's problems.
    Sanitizer(crate::sanitizer::Log),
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
