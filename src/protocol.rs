//! The engine's wire protocol (stream-json in and out, plus control requests), in one place.
//!
//! Verified against Claude Code 2.1.345 by probing (see the tests for the captured shapes). The
//! permission route (`--permission-prompt-tool stdio`, `control_request/can_use_tool`) is not in
//! the CLI reference; it is what the Agent SDK speaks. Anything unrecognised parses to `Other` and
//! is ignored, so a newer engine degrades instead of breaking.

use serde_json::{Value, json};

// ------------------------------------------------------------------------------- outgoing ---

pub fn control(id: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": id, "request": request})
}

/// The handshake, naming the MCP servers Crud-Code serves in-process (`--mcp-config` declares them
/// as `{"type": "sdk"}`); their JSON-RPC arrives as `mcp_message` control requests.
/// `hooks`: the hook events Crud-Code answers itself (`hook_callback` requests). `agents_text`:
/// what agents say and think is sent too, not only their tool calls.
pub fn initialize_with(id: &str, sdk_servers: &[&str], hooks: Value, agents_text: bool) -> Value {
    let mut r = json!({"subtype": "initialize", "hooks": hooks});
    if !sdk_servers.is_empty() {
        r["sdkMcpServers"] = json!(sdk_servers);
    }
    if agents_text {
        r["forwardSubagentText"] = json!(true);
    }
    control(id, r)
}

/// Answer a `hook_callback` request: `context` added to what Claude reads for `event` (none:
/// nothing to add).
pub fn hook_reply(request_id: &str, event: &str, context: Option<&str>) -> Value {
    let body = match context {
        Some(c) => json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": c}}),
        None => json!({}),
    };
    respond(request_id, body)
}

/// Answer an `mcp_message` control request with a JSON-RPC message (or `{}` for a notification).
pub fn mcp_reply(request_id: &str, rpc: Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": {"mcp_response": rpc}}})
}

pub fn interrupt(id: &str) -> Value {
    control(id, json!({"subtype": "interrupt"}))
}

/// Interrupt, and withdraw the messages waiting to be taken in (the reply lists them under
/// `cancelled`). Needs the engine's `interrupt_cancel_queued_v1`.
pub fn interrupt_cancel_queued(id: &str) -> Value {
    control(id, json!({"subtype": "interrupt", "cancel_queued": true}))
}

/// Withdraw a message sent but not yet taken in; the reply says `cancelled` true or false.
pub fn cancel_async_message(id: &str, uuid: &str) -> Value {
    control(id, json!({"subtype": "cancel_async_message", "message_uuid": uuid}))
}

pub fn set_permission_mode(id: &str, mode: &str) -> Value {
    control(id, json!({"subtype": "set_permission_mode", "mode": mode}))
}

/// Switch model for this session only (no restart; `/model` sent as text would save a default).
pub fn set_model(id: &str, model: &str) -> Value {
    control(id, json!({"subtype": "set_model", "model": model}))
}

/// A request with no arguments: get_usage, get_context_usage, get_status, …
pub fn query(id: &str, subtype: &str) -> Value {
    control(id, json!({"subtype": subtype}))
}

/// "2026-12-11T22:40:00.712610+00:00" (UTC) → unix seconds.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

/// An image for a user message (base64, as the Messages API takes it).
#[derive(Clone, Debug)]
pub struct Image {
    pub media_type: String,
    pub data: String,
}

/// A prompt. `uuid` is ours: the engine stores the message under it, and rewinds name it.
pub fn user_message(text: &str, images: &[Image], uuid: &str) -> Value {
    let content = if images.is_empty() {
        json!(text)
    } else {
        let mut parts = vec![json!({"type": "text", "text": text})];
        for im in images {
            parts.push(json!({"type": "image", "source": {"type": "base64", "media_type": im.media_type, "data": im.data}}));
        }
        Value::Array(parts)
    };
    let mut m = json!({"type": "user", "message": {"role": "user", "content": content}});
    if !uuid.is_empty() {
        m["uuid"] = json!(uuid);
    }
    m
}

/// A random (version 4) UUID.
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    let got = rustix::rand::getrandom(&mut b, rustix::rand::GetRandomFlags::empty());
    if got.ok() != Some(16) {
        // No getrandom: the time and a counter are unique enough for message ids.
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64;
        b[..8].copy_from_slice(&t.to_le_bytes());
        b[8..].copy_from_slice(&N.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Put files back as they were before the prompt `uuid` (`dry_run`: just say what would change).
pub fn rewind_files(id: &str, uuid: &str, dry_run: bool) -> Value {
    let mut r = json!({"subtype": "rewind_files", "user_message_id": uuid});
    if dry_run {
        r["dry_run"] = json!(true);
    }
    control(id, r)
}

/// Drop the prompt `uuid` and everything after it from the conversation.
pub fn rewind_conversation(id: &str, uuid: &str) -> Value {
    control(id, json!({"subtype": "rewind_conversation", "target_message_uuid": uuid}))
}

fn respond(rid: &str, body: Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": body}})
}

/// Allow a tool call (with its input as asked, or edited), optionally applying permission updates.
pub fn allow(rid: &str, input: &Value, updates: &[Value]) -> Value {
    let mut body = json!({"behavior": "allow", "updatedInput": input});
    if !updates.is_empty() {
        body["updatedPermissions"] = Value::Array(updates.to_vec());
    }
    respond(rid, body)
}

pub fn deny(rid: &str, message: &str) -> Value {
    respond(rid, json!({"behavior": "deny", "message": message}))
}

// ------------------------------------------------------------------------------- incoming ---

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(String::from)
}

fn n(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

#[derive(Clone, Debug, Default)]
pub struct ModelInfo {
    /// What `--model` takes ("default", "opus", "sonnet[1m]", …).
    pub value: String,
    /// The model id it currently means.
    pub resolved: String,
    pub display: String,
    pub description: String,
    pub efforts: Vec<String>,
    /// Auto mode (a classifier approves safe actions) works with this model.
    pub supports_auto: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AccountInfo {
    pub email: String,
    pub organization: String,
    pub plan: String,
}

#[derive(Clone, Debug, Default)]
pub struct InitReply {
    pub version: String,
    pub account: AccountInfo,
    pub models: Vec<ModelInfo>,
    /// (name, description)
    pub commands: Vec<(String, String)>,
    pub agents: Vec<(String, String)>,
    pub permission_mode: Option<String>,
    pub output_style: Option<String>,
    /// Remote Control can be turned on for this account (a claude.ai sign-in its org allows).
    pub remote_available: bool,
    /// The account's "Enable Remote Control for all sessions" is on: the host turns it on.
    pub remote_auto: bool,
}

/// A plan usage window from `rate_limit_event`: how much is used (0..1) and when it resets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub used: f64,
    pub resets_at: i64,
}

/// One "Yes, and …" option the engine offers with a permission request.
#[derive(Clone, Debug)]
pub struct Suggestion {
    pub raw: Value,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool: String,
    pub input: Value,
    pub description: String,
    pub suggestions: Vec<Suggestion>,
    /// The agent that asks (its id), if it isn't Claude itself.
    pub agent: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub text: String,
    pub is_error: bool,
    /// Its pictures (a Read of an image, a screenshot).
    pub pics: Vec<crate::pics::Pic>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    InitReply(InitReply),
    ControlError {
        request_id: String,
        error: String,
    },
    /// A hook Crud-Code registered at initialize, run: answer it (protocol::hook_reply).
    Hook {
        request_id: String,
        callback_id: String,
        input: Value,
    },
    /// A reply to one of our control requests (other than initialize).
    ControlReply {
        request_id: String,
        body: Value,
    },
    /// Output of a command the engine ran itself (`<local-command-stdout>` in a user message).
    LocalOutput(String),
    /// The conversation's own name (/rename here or in another window, or the one it was resumed
    /// with); empty: it has none now. Titles Claude Code makes up itself aren't sent.
    Titled(String),
    /// A message that didn't come from this window: typed in the Claude app or on claude.ai
    /// (Remote Control; `peer` None), or sent by another Claude session (`peer`: its name).
    /// `report_of`: one of the conversation's own agents (its id) that ended, with its report.
    Elsewhere {
        peer: Option<String>,
        text: String,
        report_of: Option<String>,
    },
    /// Remote Control's connection: "ready", "connected", "reconnecting", "failed", …
    Bridge(String),
    /// After a turn (with --prompt-suggestions): a guess at what the user sends next.
    Suggestion(String),
    /// The engine withdrew one of its requests (a permission or question answered elsewhere).
    Cancelled(String),
    /// JSON-RPC for an MCP server Crud-Code serves in-process.
    Mcp {
        request_id: String,
        server: String,
        message: Value,
    },
    Init {
        session_id: String,
        model: String,
        permission_mode: Option<String>,
        mcp_servers: Value,
        /// What this engine says it can do (`interrupt_cancel_queued_v1`, …).
        capabilities: Vec<String>,
    },
    /// One of our own messages, echoed back when the engine took it in (--replay-user-messages).
    Echo(String),
    Status(String),
    MessageStart {
        parent: Option<String>,
    },
    TextDelta {
        text: String,
        parent: Option<String>,
    },
    /// A tool call Claude has started writing (its input comes in pieces, then whole in the
    /// assistant message).
    ToolStart {
        id: String,
        name: String,
        parent: Option<String>,
    },
    /// A piece of a tool call's input: how many bytes.
    InputDelta {
        bytes: usize,
        parent: Option<String>,
    },
    ThinkingDelta {
        text: String,
        parent: Option<String>,
    },
    /// Tokens in context after an API call (input incl. cache, plus output).
    ContextTokens(u64),
    /// A complete assistant message's content blocks (text, thinking, tool_use). An agent's names
    /// it (`agent`: its id) and the call that first started it (`parent`).
    Assistant {
        content: Vec<Value>,
        parent: Option<String>,
        agent: Option<String>,
    },
    ToolResults {
        results: Vec<ToolResult>,
        parent: Option<String>,
        agent: Option<String>,
    },
    Permission(PermissionRequest),
    Result {
        cost: f64,
        duration_ms: f64,
        is_error: bool,
        subtype: String,
        text: String,
        context_window: Option<u64>,
        session_id: String,
    },
    RateLimit {
        five_hour: Option<Window>,
        seven_day: Option<Window>,
        /// "allowed", "allowed_warning", "rejected" (the plan's limit is reached), and when the
        /// limit that applies resets (epoch seconds; 0: not said).
        status: String,
        resets_at: i64,
        /// Past the plan's limits, on extra usage (where Claude Code keeps the prompt cache for 5
        /// minutes, not an hour). None: not said.
        overage: Option<bool>,
    },
    ThinkingTokens(f64),
    /// Any other `system` message (api_retry, compact_boundary, hook events, …).
    System {
        subtype: String,
        raw: Value,
    },
    /// Anything else (ignored).
    Other,
}

/// A human label for one permission suggestion.
pub fn suggestion_label(o: &Value) -> String {
    match o.get("type").and_then(Value::as_str).unwrap_or("") {
        "setMode" => match o.get("mode").and_then(Value::as_str).unwrap_or("") {
            "acceptEdits" => "Yes, and accept all edits this session".into(),
            "plan" => "Yes, and switch to plan mode".into(),
            "bypassPermissions" => "Yes, and bypass permissions this session".into(),
            m => format!("Yes, and set mode: {m}"),
        },
        "addRules" | "replaceRules" => {
            // Current shape: rules: [{toolName, ruleContent}]; older engines put them at the top.
            let rules: Vec<Value> = o.get("rules").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![o.clone()]);
            let names: Vec<String> = rules
                .iter()
                .map(|r| match (s(r, "toolName"), s(r, "ruleContent")) {
                    (Some(t), Some(c)) => format!("{t}({c})"),
                    (Some(t), None) => t,
                    _ => "this".into(),
                })
                .collect();
            let scope = match o.get("destination").and_then(Value::as_str) {
                Some("session") => " this session",
                Some("localSettings") => " in this project (local)",
                Some("projectSettings") => " in this project",
                Some("userSettings") => " everywhere",
                _ => "",
            };
            let verb = if o.get("behavior").and_then(Value::as_str) == Some("deny") { "deny" } else { "allow" };
            format!("Yes, and always {verb} {}{scope}", names.join(", "))
        }
        "addDirectories" => {
            let dirs: Vec<String> = o.get("directories").and_then(Value::as_array).map(|a| a.iter().filter_map(|d| d.as_str().map(String::from)).collect()).unwrap_or_default();
            format!("Yes, and add {} to allowed dirs", if dirs.is_empty() { "the directory".into() } else { dirs.join(", ") })
        }
        t => format!("Yes, and apply: {}", if t.is_empty() { "suggestion" } else { t }),
    }
}

fn parent(v: &Value) -> Option<String> {
    s(v, "parent_tool_use_id")
}

fn window(v: Option<&Value>) -> Option<Window> {
    let v = v?;
    Some(Window { used: n(v, "utilization"), resets_at: v.get("resetsAt").and_then(Value::as_i64).unwrap_or(0) })
}

/// An image part's picture (base64, as the engine sends them).
fn image_pic(p: &Value) -> Option<crate::pics::Pic> {
    if p.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    p["source"].get("data").and_then(Value::as_str).and_then(crate::pics::Pic::base64)
}

fn tool_result_text(c: Option<&Value>) -> String {
    match c {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => s(p, "text").unwrap_or_default(),
                Some("image") => "[image]".into(),
                Some(t) => format!("[{t}]"),
                None => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn parse(v: Value) -> Msg {
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "stream_event" => {
            let e = &v["event"];
            let p = parent(&v);
            match e.get("type").and_then(Value::as_str).unwrap_or("") {
                "message_start" => Msg::MessageStart { parent: p },
                "content_block_start" => {
                    let b = &e["content_block"];
                    match (b.get("type").and_then(Value::as_str), s(b, "id"), s(b, "name")) {
                        (Some("tool_use"), Some(id), Some(name)) => Msg::ToolStart { id, name, parent: p },
                        _ => Msg::Other,
                    }
                }
                "content_block_delta" => {
                    let d = &e["delta"];
                    match d.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text_delta" => Msg::TextDelta { text: s(d, "text").unwrap_or_default(), parent: p },
                        "thinking_delta" => Msg::ThinkingDelta { text: s(d, "thinking").unwrap_or_default(), parent: p },
                        "input_json_delta" => Msg::InputDelta { bytes: d.get("partial_json").and_then(Value::as_str).map_or(0, str::len), parent: p },
                        _ => Msg::Other,
                    }
                }
                "message_delta" if p.is_none() => {
                    let u = &e["usage"];
                    let t = n(u, "input_tokens") + n(u, "cache_creation_input_tokens") + n(u, "cache_read_input_tokens") + n(u, "output_tokens");
                    if t > 0.0 { Msg::ContextTokens(t as u64) } else { Msg::Other }
                }
                _ => Msg::Other,
            }
        }
        "assistant" => Msg::Assistant { content: v["message"]["content"].as_array().cloned().unwrap_or_default(), parent: parent(&v), agent: s(&v, "agent_id") },
        "user" => {
            let results = v["message"]["content"]
                .as_array()
                .map(|c| {
                    c.iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .map(|b| ToolResult {
                            tool_use_id: s(b, "tool_use_id").unwrap_or_default(),
                            text: tool_result_text(b.get("content")),
                            is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                            pics: b.get("content").and_then(Value::as_array).into_iter().flatten().filter_map(image_pic).collect(),
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !results.is_empty() {
                return Msg::ToolResults { results, parent: parent(&v), agent: s(&v, "agent_id") };
            }
            // What an agent is told: it's shown from its task's start.
            if parent(&v).is_some() {
                return Msg::Other;
            }
            // Messages from elsewhere come back as replays that say where they came from (our own
            // come back with no origin).
            if v.get("isReplay").and_then(Value::as_bool) == Some(true)
                && let Some(o) = v.get("origin")
            {
                let plain = || match &v["message"]["content"] {
                    Value::String(t) => t.clone(),
                    Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                return match o.get("kind").and_then(Value::as_str) {
                    Some("peer") => Msg::Elsewhere {
                        peer: Some(s(o, "name").unwrap_or_else(|| "another session".into())),
                        text: s(o, "body").unwrap_or_else(plain),
                        report_of: s(o, "from").filter(|_| o["handback"] == true),
                    },
                    Some("human") => Msg::Elsewhere { peer: None, text: plain(), report_of: None },
                    _ => Msg::Other,
                };
            }
            // Compaction summaries are the engine's business; our own messages echoed back say
            // they've been taken in; command output is ours.
            if v.get("isSynthetic").and_then(Value::as_bool) == Some(true) {
                return Msg::Other;
            }
            if v.get("isReplay").and_then(Value::as_bool) == Some(true) {
                return s(&v, "uuid").map_or(Msg::Other, Msg::Echo);
            }
            let text = match &v["message"]["content"] {
                Value::String(t) => t.clone(),
                Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            match (text.find("<local-command-stdout>"), text.find("</local-command-stdout>")) {
                (Some(a), Some(z)) if z > a => Msg::LocalOutput(text[a + "<local-command-stdout>".len()..z].trim().to_string()),
                _ => Msg::Other,
            }
        }
        "control_request" => {
            let r = &v["request"];
            if r.get("subtype").and_then(Value::as_str) == Some("mcp_message") {
                return Msg::Mcp { request_id: s(&v, "request_id").unwrap_or_default(), server: s(r, "server_name").unwrap_or_default(), message: r.get("message").cloned().unwrap_or(Value::Null) };
            }
            if r.get("subtype").and_then(Value::as_str) == Some("hook_callback") {
                return Msg::Hook { request_id: s(&v, "request_id").unwrap_or_default(), callback_id: s(r, "callback_id").unwrap_or_default(), input: r.get("input").cloned().unwrap_or(Value::Null) };
            }
            if r.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
                return Msg::Other;
            }
            let suggestions =
                r.get("permission_suggestions").and_then(Value::as_array).map(|a| a.iter().map(|o| Suggestion { raw: o.clone(), label: suggestion_label(o) }).collect()).unwrap_or_default();
            Msg::Permission(PermissionRequest {
                request_id: s(&v, "request_id").unwrap_or_default(),
                tool: s(r, "tool_name").unwrap_or_else(|| "tool".into()),
                input: r.get("input").cloned().unwrap_or_else(|| json!({})),
                description: s(r, "description").unwrap_or_default(),
                suggestions,
                agent: s(r, "agent_id"),
            })
        }
        "control_response" => {
            let r = &v["response"];
            let rid = s(r, "request_id").unwrap_or_default();
            if r.get("subtype").and_then(Value::as_str) == Some("error") {
                return Msg::ControlError { request_id: rid, error: s(r, "error").unwrap_or_default() };
            }
            let b = &r["response"];
            if b.get("commands").is_some() || b.get("claude_code_version").is_some() {
                let acc = &b["account"];
                let list = |k: &str| -> Vec<(String, String)> {
                    b.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|c| Some((s(c, "name")?, s(c, "description").unwrap_or_default()))).collect()).unwrap_or_default()
                };
                return Msg::InitReply(InitReply {
                    version: s(b, "claude_code_version").unwrap_or_default(),
                    account: AccountInfo { email: s(acc, "email").unwrap_or_default(), organization: s(acc, "organization").unwrap_or_default(), plan: s(acc, "subscriptionType").unwrap_or_default() },
                    models: b
                        .get("models")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|m| {
                                    Some(ModelInfo {
                                        value: s(m, "value")?,
                                        resolved: s(m, "resolvedModel").unwrap_or_default(),
                                        display: s(m, "displayName").unwrap_or_default(),
                                        description: s(m, "description").unwrap_or_default(),
                                        efforts: m.get("supportedEffortLevels").and_then(Value::as_array).map(|e| e.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                                        supports_auto: m.get("supportsAutoMode").and_then(Value::as_bool).unwrap_or(false),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    commands: list("commands"),
                    agents: list("agents"),
                    permission_mode: s(b, "current_permission_mode"),
                    output_style: s(b, "output_style"),
                    remote_available: b.get("remote_control_available").and_then(Value::as_bool).unwrap_or(false),
                    remote_auto: b.get("remote_control_auto_enable").and_then(Value::as_bool).unwrap_or(false),
                });
            }
            Msg::ControlReply { request_id: rid, body: b.clone() }
        }
        "result" => {
            let context_window = v.get("modelUsage").and_then(Value::as_object).and_then(|m| m.values().filter_map(|u| u.get("contextWindow").and_then(Value::as_u64)).max());
            Msg::Result {
                cost: n(&v, "total_cost_usd"),
                duration_ms: n(&v, "duration_ms"),
                is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                subtype: s(&v, "subtype").unwrap_or_default(),
                text: s(&v, "result").unwrap_or_default(),
                context_window,
                session_id: s(&v, "session_id").unwrap_or_default(),
            }
        }
        "control_cancel_request" => Msg::Cancelled(s(&v, "request_id").unwrap_or_default()),
        "prompt_suggestion" => Msg::Suggestion(["suggestion", "prompt", "text"].iter().find_map(|k| s(&v, k)).unwrap_or_default()),
        "rate_limit_event" => {
            let info = &v["rate_limit_info"];
            let w = &info["unifiedWindows"];
            Msg::RateLimit {
                five_hour: window(w.get("five_hour")),
                seven_day: window(w.get("seven_day")),
                status: s(info, "status").unwrap_or_default(),
                resets_at: info.get("resetsAt").and_then(Value::as_i64).unwrap_or(0),
                overage: info.get("isUsingOverage").and_then(Value::as_bool),
            }
        }
        "system" => {
            let sub = s(&v, "subtype").unwrap_or_default();
            match sub.as_str() {
                "init" => Msg::Init {
                    session_id: s(&v, "session_id").unwrap_or_default(),
                    model: s(&v, "model").unwrap_or_default(),
                    permission_mode: s(&v, "permissionMode"),
                    mcp_servers: v.get("mcp_servers").cloned().unwrap_or(Value::Null),
                    capabilities: v.get("capabilities").and_then(Value::as_array).map(|c| c.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default(),
                },
                "status" => Msg::Status(s(&v, "status").unwrap_or_default()),
                "thinking_tokens" => Msg::ThinkingTokens(n(&v, "estimated_tokens")),
                "bridge_state" => Msg::Bridge(s(&v, "state").unwrap_or_default()),
                "session_title_changed" => Msg::Titled(s(&v, "title").unwrap_or_default().trim().to_string()),
                _ => Msg::System { subtype: sub, raw: v },
            }
        }
        _ => Msg::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_request_parses_with_its_current_suggestion_shape() {
        // Captured from 2.1.345.
        let v: Value = serde_json::from_str(r#"{"type":"control_request","request_id":"6fff","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"curl -sI https://example.com -o /dev/null","description":"Send HEAD request"},"description":"Send HEAD request","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"curl -sI https://example.com -o /dev/null"}],"behavior":"allow","destination":"localSettings"}],"decision_reason":"This command requires approval","decision_reason_type":"other","tool_use_id":"toolu_01"}}"#).unwrap();
        let Msg::Permission(p) = parse(v) else { panic!("not a permission request") };
        assert_eq!(p.tool, "Bash");
        assert_eq!(p.suggestions.len(), 1);
        assert_eq!(p.suggestions[0].label, "Yes, and always allow Bash(curl -sI https://example.com -o /dev/null) in this project (local)");
    }

    #[test]
    fn the_older_flat_rule_shape_still_labels() {
        let o = json!({"type": "addRules", "toolName": "Bash", "ruleContent": "ls:*"});
        assert_eq!(suggestion_label(&o), "Yes, and always allow Bash(ls:*)");
        assert_eq!(suggestion_label(&json!({"type": "setMode", "mode": "acceptEdits"})), "Yes, and accept all edits this session");
    }

    #[test]
    fn iso_times_parse_as_utc() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-12-11T22:40:00.712610+00:00"), Some(1797028800));
        assert_eq!(parse_iso("nope"), None);
    }

    #[test]
    fn rate_limits_carry_both_windows() {
        let v: Value = serde_json::from_str(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1797028800,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.07,"resetsAt":1797028800,"status":"allowed"},"seven_day":{"utilization":0.68,"resetsAt":1797087600,"status":"allowed"}}}}"#).unwrap();
        let Msg::RateLimit { five_hour, seven_day, status, resets_at, overage } = parse(v) else { panic!() };
        assert_eq!(overage, None);
        assert_eq!((status.as_str(), resets_at), ("allowed", 1797028800));
        assert_eq!(five_hour, Some(Window { used: 0.07, resets_at: 1797028800 }));
        assert_eq!(seven_day.map(|w| w.used), Some(0.68));
    }

    #[test]
    fn results_report_the_context_window() {
        let v: Value = serde_json::from_str(r#"{"type":"prompt_suggestion","suggestion":"commit it","uuid":"u1","session_id":"s1"}"#).unwrap();
        assert!(matches!(parse(v), Msg::Suggestion(t) if t == "commit it"));
        let v: Value = serde_json::from_str(r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1825,"result":"done","session_id":"s1","total_cost_usd":0.0047,"modelUsage":{"claude-haiku-5-5":{"contextWindow":1000000}}}"#).unwrap();
        let Msg::Result { context_window, cost, text, .. } = parse(v) else { panic!() };
        assert_eq!(context_window, Some(1_000_000));
        assert!((cost - 0.0047).abs() < 1e-9);
        assert_eq!(text, "done");
    }

    #[test]
    fn tool_results_and_messages_round_trip() {
        let v: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Denied by user","is_error":true,"tool_use_id":"t1"}]},"parent_tool_use_id":null}"#,
        )
        .unwrap();
        let Msg::ToolResults { results, parent, .. } = parse(v) else { panic!() };
        assert!(results[0].is_error && results[0].text == "Denied by user" && parent.is_none());
        // A screenshot: its text, and its picture ("TWFu" is "Man").
        let v: Value = serde_json::from_str(r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"shot"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"TWFu"}}]}]}}"#).unwrap();
        let Msg::ToolResults { results, .. } = parse(v) else { panic!() };
        assert_eq!((results[0].text.as_str(), results[0].pics.len()), ("shot\n[image]", 1));
        assert!(matches!(&results[0].pics[0].src, crate::pics::Src::Bytes(b) if &**b == b"Man"));
        let m = user_message("hi", &[Image { media_type: "image/png".into(), data: "AAAA".into() }], "");
        assert_eq!(m["message"]["content"][1]["source"]["data"], "AAAA");
        assert_eq!(user_message("hi", &[], "")["message"]["content"], "hi");
        assert_eq!(user_message("hi", &[], "u-1")["uuid"], "u-1");
        let u = new_uuid();
        assert_eq!((u.len(), &u[14..15]), (36, "4"));
        assert_ne!(u, new_uuid());
        let d = deny("r1", "Denied by user");
        assert_eq!(d["response"]["response"]["behavior"], "deny");
        let a = allow("r1", &json!({"command": "ls"}), &[json!({"type": "setMode", "mode": "plan"})]);
        assert_eq!(a["response"]["response"]["updatedPermissions"][0]["mode"], "plan");
    }

    #[test]
    fn in_process_mcp_messages_round_trip() {
        let v: Value = serde_json::from_str(r#"{"type":"control_request","request_id":"m7","request":{"subtype":"mcp_message","server_name":"crud","message":{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ask_work","arguments":{"task":"hi"}}}}}"#).unwrap();
        let Msg::Mcp { request_id, server, message } = parse(v) else { panic!("not an mcp message") };
        assert_eq!((request_id.as_str(), server.as_str()), ("m7", "crud"));
        assert_eq!(message["params"]["arguments"]["task"], "hi");
        let r = mcp_reply("m7", json!({"jsonrpc": "2.0", "id": 3, "result": {}}));
        assert_eq!(r["response"]["request_id"], "m7");
        assert_eq!(r["response"]["response"]["mcp_response"]["id"], 3);
        assert_eq!(initialize_with("i", &["crud"], json!({}), false)["request"]["sdkMcpServers"][0], "crud");
        assert!(initialize_with("i", &[], json!({}), false)["request"].get("sdkMcpServers").is_none());
    }

    #[test]
    fn agents_words_are_asked_for_only_when_shown() {
        assert_eq!(initialize_with("i", &[], json!({}), true)["request"]["forwardSubagentText"], true);
        assert!(initialize_with("i", &[], json!({}), false)["request"].get("forwardSubagentText").is_none());
    }

    #[test]
    fn an_agents_messages_say_whose_they_are() {
        // (As Claude Code 2.1.354 sends them.)
        let of = |v: Value| match parse(v) {
            Msg::Assistant { parent, agent, .. } | Msg::ToolResults { parent, agent, .. } => (parent, agent),
            _ => panic!("not an agent's message"),
        };
        let (call, id) = (Some("call1".to_string()), Some("a1".to_string()));
        let said = json!({"type": "assistant", "parent_tool_use_id": "call1", "agent_id": "a1", "message": {"content": [{"type": "text", "text": "hi"}]}});
        assert_eq!(of(said), (call.clone(), id.clone()));
        let got = json!({"type": "user", "parent_tool_use_id": "call1", "agent_id": "a1", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}});
        assert_eq!(of(got), (call, id));
        assert_eq!(of(json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": []}})), (None, None));
        // What it's told isn't the user's, nor a command's output.
        let told =
            json!({"type": "user", "parent_tool_use_id": "call1", "agent_id": "a1", "message": {"content": [{"type": "text", "text": "Look for <local-command-stdout>x</local-command-stdout>"}]}});
        assert!(matches!(parse(told), Msg::Other));
        // Its report when it ends, and another session's message.
        let peer = |origin: Value| match parse(json!({"type": "user", "isReplay": true, "message": {"content": "…"}, "origin": origin})) {
            Msg::Elsewhere { peer, text, report_of } => (peer.unwrap(), text, report_of),
            _ => panic!("not a message from elsewhere"),
        };
        let report = json!({"kind": "peer", "from": "a1", "senderTaskId": "a1", "handback": true, "handbackReportText": "done", "name": "alpha probe", "body": "[Subagent hand-back] done"});
        assert_eq!(peer(report), ("alpha probe".into(), "[Subagent hand-back] done".into(), Some("a1".into())));
        assert_eq!(peer(json!({"kind": "peer", "from": "s1", "name": "docs", "body": "hello"})), ("docs".into(), "hello".into(), None));
    }

    #[test]
    fn a_permission_request_names_the_agent_that_asks() {
        let asks = |agent: Value| match parse(json!({"type": "control_request", "request_id": "r1", "request": {"subtype": "can_use_tool", "tool_name": "Write", "input": {}, "agent_id": agent}})) {
            Msg::Permission(p) => p.agent,
            _ => panic!("not a permission request"),
        };
        assert_eq!((asks(json!("a1")), asks(Value::Null)), (Some("a1".into()), None));
    }
}
