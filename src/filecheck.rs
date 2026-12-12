//! What the file editor checks, and how it colours the text.
//!
//! - **Any JSON:** the syntax (serde's own error, where it found it), and keys set twice in one
//!   object (only the last one counts).
//! - **Claude Code's settings files:** Claude Code's own check (`claude_check`). It runs on a
//!   copy of the draft in a throwaway config folder, sandboxed with no network and none of your
//!   files, with every command in it replaced by `true` and hooks off, so nothing the file names
//!   ever runs. It reports type errors (Claude Code then ignores the whole file) and whatever it
//!   drops without a word: a hook for an event that doesn't exist, a hook of an unknown type.
//!   Misspelt setting names it keeps silently; `near_key` points those out.
//! - **Crud-Code's config.json:** the same parse Crud-Code makes when it starts (one error and it
//!   runs on its defaults), its checks, and keys it doesn't know.
//! - **CLAUDE.md and other memory:** `@imports` that point at no file.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Setting names Claude Code knows, for "did you mean": from schemastore's
/// claude-code-settings.json, kept to the ones claude 2.1.345's binary has, plus three it reads
/// that the schema lacks.
pub const SETTINGS_KEYS: &[&str] = &[
    "$schema",
    "advisorModel",
    "agent",
    "agentPushNotifEnabled",
    "allowAllClaudeAiMcps",
    "allowedChannelPlugins",
    "allowedHttpHookUrls",
    "allowedMcpServers",
    "allowManagedHooksOnly",
    "allowManagedMcpServersOnly",
    "allowManagedPermissionRulesOnly",
    "alwaysThinkingEnabled",
    "apiKeyHelper",
    "askUserQuestionTimeout",
    "attribution",
    "autoCompactEnabled",
    "autoCompactWindow",
    "autoConnectIde",
    "autoInstallIdeExtension",
    "autoMemoryDirectory",
    "autoMemoryEnabled",
    "autoMode",
    "autoScrollEnabled",
    "autoUpdatesChannel",
    "availableModels",
    "awaySummaryEnabled",
    "awsAuthRefresh",
    "awsCredentialExport",
    "axScreenReader",
    "blockedMarketplaces",
    "browserExternalPageTools",
    "channelsEnabled",
    "claudeMd",
    "claudeMdExcludes",
    "cleanupPeriodDays",
    "companyAnnouncements",
    "defaultShell",
    "deniedMcpServers",
    "diffTool",
    "disableAgentView",
    "disableAllHooks",
    "disableArtifact",
    "disableAutoMode",
    "disableBrowserExternalNavigation",
    "disableBundledSkills",
    "disableClaudeAiConnectors",
    "disableDeepLinkRegistration",
    "disabledMcpjsonServers",
    "disableMobileSimulatorTools",
    "disableRemoteControl",
    "disableSideloadFlags",
    "disableSkillShellExecution",
    "disableWorkflows",
    "editorMode",
    "effortLevel",
    "emojiCompletionEnabled",
    "enableAllProjectMcpServers",
    "enableArtifact",
    "enabledMcpjsonServers",
    "enabledPlugins",
    "enableWorkflows",
    "enforceAvailableModels",
    "env",
    "externalEditorContext",
    "extraKnownMarketplaces",
    "fallbackModel",
    "fastMode",
    "fastModePerSessionOptIn",
    "feedbackSurveyRate",
    "fileCheckpointingEnabled",
    "fileSuggestion",
    "footerLinksRegexes",
    "forceLoginGatewayUrl",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "forceRemoteSettingsRefresh",
    "gcpAuthRefresh",
    "hooks",
    "httpHookAllowedEnvVars",
    "includeCoAuthoredBy",
    "includeGitInstructions",
    "inputNeededNotifEnabled",
    "language",
    "managedMcpServers",
    "minimumVersion",
    "model",
    "modelOverrides",
    "otelHeadersHelper",
    "outputStyle",
    "parentSettingsBehavior",
    "permissions",
    "plansDirectory",
    "pluginConfigs",
    "pluginSuggestionMarketplaces",
    "pluginTrustMessage",
    "policyHelper",
    "preferredNotifChannel",
    "prefersReducedMotion",
    "processWrapper",
    "prUrlTemplate",
    "remoteControlAtStartup",
    "requireCoworkFullVmSandbox",
    "requiredMaximumVersion",
    "requiredMinimumVersion",
    "respectGitignore",
    "respondToBashCommands",
    "sandbox",
    "showClearContextOnPlanAccept",
    "showThinkingSummaries",
    "showTurnDuration",
    "skillListingBudgetFraction",
    "skillListingMaxDescChars",
    "skillOverrides",
    "skipDangerousModePermissionPrompt",
    "skipWebFetchPreflight",
    "spinnerTipsEnabled",
    "spinnerTipsOverride",
    "spinnerVerbs",
    "sshConfigs",
    "sshHostAllowlist",
    "statusLine",
    "strictKnownMarketplaces",
    "strictPluginOnlyCustomization",
    "subagentStatusLine",
    "syntaxHighlightingDisabled",
    "teammateMode",
    "terminalProgressBarEnabled",
    "theme",
    "todoFeatureEnabled",
    "tui",
    "useAutoModeDuringPlan",
    "verbose",
    "viewMode",
    "vimInsertModeRemaps",
    "voice",
    "voiceEnabled",
    "wheelScrollAccelerationEnabled",
    "workflowKeywordTriggerEnabled",
    "workflowSizeGuideline",
    "worktree",
    "wslInheritsWindowsSettings",
];
pub const PERMISSION_KEYS: &[&str] = &["additionalDirectories", "allow", "ask", "blockWritesOutsideWorkingDirectories", "defaultMode", "deny", "disableAutoMode", "disableBypassPermissionsMode"];
pub const HOOK_EVENTS: &[&str] = &[
    "ConfigChange",
    "CwdChanged",
    "DirectoryAdded",
    "Elicitation",
    "ElicitationResult",
    "FileChanged",
    "InstructionsLoaded",
    "MessageDisplay",
    "Notification",
    "PermissionDenied",
    "PermissionRequest",
    "PostCompact",
    "PostToolBatch",
    "PostToolUse",
    "PostToolUseFailure",
    "PreCompact",
    "PreToolUse",
    "SessionEnd",
    "SessionStart",
    "Setup",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "TaskCompleted",
    "TaskCreated",
    "TeammateIdle",
    "UserPromptExpansion",
    "UserPromptSubmit",
    "WorktreeCreate",
    "WorktreeRemove",
];

/// Hook types (`hooks.<event>[].hooks[].type`).
pub const HOOK_TYPES: &[&str] = &["command", "prompt", "agent", "http", "mcp_tool"];

/// Top-level settings whose value is a command Claude Code runs (the check replaces them).
const COMMAND_KEYS: &[&str] = &["apiKeyHelper", "awsAuthRefresh", "awsCredentialExport", "gcpAuthRefresh", "otelHeadersHelper", "processWrapper", "customHeadersHelper"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sev {
    Error,
    Warn,
}

/// A problem at `text[at..end]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Diag {
    pub at: usize,
    pub end: usize,
    pub sev: Sev,
    pub msg: String,
}

/// What a stretch of text is, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    /// JSON keys; Markdown headings.
    Key,
    /// JSON strings; Markdown code.
    Str,
    Num,
    /// true, false, null; Markdown @imports.
    Lit,
    /// Brackets, colons, commas; Markdown list markers.
    Punct,
    Bad,
    /// Code, in the colour the conversation gives it.
    Colour(u32),
}

/// A JSON text read loosely (it may be half typed): its tokens, where each key and array item
/// is, and keys set twice.
#[derive(Default, Debug)]
pub struct Scan {
    pub toks: Vec<(usize, usize, Tok)>,
    /// (path, start, end): an object member's key, or an array item's first character. Array
    /// indexes are written as numbers ("hooks", "Stop", "0", …).
    pub places: Vec<(Vec<String>, usize, usize)>,
    pub dups: Vec<Diag>,
}

struct Frame {
    obj: bool,
    idx: usize,
    key: Option<String>,
    want_key: bool,
    seen: Vec<String>,
}

fn path_of(st: &[Frame]) -> Vec<String> {
    st.iter().map(|f| if f.obj { f.key.clone().unwrap_or_default() } else { f.idx.to_string() }).collect()
}

pub fn scan_json(t: &str) -> Scan {
    let b = t.as_bytes();
    let mut s = Scan::default();
    let mut st: Vec<Frame> = Vec::new();
    let mut i = 0;
    // A value starts at `at`: an array item's place.
    let item = |st: &[Frame], s: &mut Scan, at: usize| {
        if st.last().is_some_and(|f| !f.obj) {
            s.places.push((path_of(st), at, at + 1));
        }
    };
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'"' => {
                let mut j = i + 1;
                let mut closed = false;
                while j < b.len() {
                    match b[j] {
                        b'\\' => j += 2,
                        b'"' => {
                            closed = true;
                            j += 1;
                            break;
                        }
                        b'\n' => break,
                        _ => j += 1,
                    }
                }
                let j = j.min(b.len());
                let key = st.last().is_some_and(|f| f.obj && f.want_key);
                if key {
                    let k = t.get(i + 1..if closed { j - 1 } else { j }).unwrap_or("").to_string();
                    if let Some(f) = st.last_mut() {
                        if f.seen.contains(&k) {
                            s.dups.push(Diag { at: i, end: j, sev: Sev::Warn, msg: format!("“{k}” is set twice here; only the last one counts.") });
                        }
                        f.seen.push(k.clone());
                        f.key = Some(k);
                        f.want_key = false;
                    }
                    s.places.push((path_of(&st), i, j));
                } else {
                    item(&st, &mut s, i);
                }
                s.toks.push((
                    i,
                    j,
                    if !closed {
                        Tok::Bad
                    } else if key {
                        Tok::Key
                    } else {
                        Tok::Str
                    },
                ));
                i = j;
            }
            b'{' | b'[' => {
                item(&st, &mut s, i);
                s.toks.push((i, i + 1, Tok::Punct));
                st.push(Frame { obj: c == b'{', idx: 0, key: None, want_key: c == b'{', seen: Vec::new() });
                i += 1;
            }
            b'}' | b']' => {
                let ok = st.last().is_some_and(|f| f.obj == (c == b'}'));
                s.toks.push((i, i + 1, if ok { Tok::Punct } else { Tok::Bad }));
                st.pop();
                i += 1;
            }
            b',' => {
                if let Some(f) = st.last_mut() {
                    if f.obj {
                        f.want_key = true;
                        f.key = None;
                    } else {
                        f.idx += 1;
                    }
                }
                s.toks.push((i, i + 1, Tok::Punct));
                i += 1;
            }
            b':' => {
                s.toks.push((i, i + 1, Tok::Punct));
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let j = i + b[i..].iter().take_while(|x| matches!(x, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')).count();
                item(&st, &mut s, i);
                s.toks.push((i, j, Tok::Num));
                i = j;
            }
            _ if c.is_ascii_alphabetic() => {
                let j = i + b[i..].iter().take_while(|x| x.is_ascii_alphanumeric()).count();
                item(&st, &mut s, i);
                s.toks.push((i, j, if matches!(&t[i..j], "true" | "false" | "null") { Tok::Lit } else { Tok::Bad }));
                i = j;
            }
            _ => {
                let n = t[i..].chars().next().map_or(1, char::len_utf8);
                s.toks.push((i, i + n, Tok::Bad));
                i += n;
            }
        }
    }
    s
}

impl Scan {
    /// Where `path` is (or the nearest thing above it that's there); the whole text's start
    /// for the root.
    pub fn locate(&self, path: &[String]) -> (usize, usize) {
        for n in (1..=path.len()).rev() {
            if let Some((_, a, b)) = self.places.iter().find(|(p, _, _)| p.as_slice() == &path[..n]) {
                return (*a, *b);
            }
        }
        (0, 0)
    }
}

/// The JSON syntax error, if there is one, in plain words, at the place serde found it.
pub fn json_syntax(t: &str) -> Option<Diag> {
    let e = serde_json::from_str::<Value>(t).err()?;
    let at = crate::textarea::offset_of(t, e.line(), e.column());
    let raw = e.to_string();
    let raw = raw.rsplit_once(" at line ").map_or(raw.as_str(), |(m, _)| m);
    let msg = match raw {
        m if m.starts_with("EOF while parsing") => "The file ends before every { and [ is closed.".to_string(),
        "trailing comma" => "A comma before a closing bracket: JSON doesn't allow one there.".to_string(),
        "key must be a string" => "Keys need double quotes.".to_string(),
        "expected value" => "Expected a value here (a string in double quotes, a number, true, false, null, { or [).".to_string(),
        m if m.starts_with("control character") => "A line break inside a string (is a closing quote missing?).".to_string(),
        m if m.starts_with("expected `,` or `}`") => "Expected a comma or a }: is a comma missing at the end of the line before?".to_string(),
        m if m.starts_with("expected `,` or `]`") => "Expected a comma or a ]: is a comma missing?".to_string(),
        m if m.starts_with("expected `:`") => "Expected a colon after the key.".to_string(),
        m if m.starts_with("trailing characters") => "Something after the end of the JSON.".to_string(),
        m => format!("{}{}.", m[..1].to_uppercase(), &m[1..]),
    };
    let end = t[at..].chars().next().map_or(at, |c| at + c.len_utf8());
    Some(Diag { at, end, sev: Sev::Error, msg: format!("Not valid JSON: {msg}") })
}

/// Edit distance with swaps (optimal string alignment), on lower-cased characters.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.to_lowercase().chars().collect(), b.to_lowercase().chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, x) in d[0].iter_mut().enumerate() {
        *x = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// The known name `k` is most likely a misspelling of (not `k` itself).
pub fn near_key<'a>(k: &str, known: &[&'a str]) -> Option<&'a str> {
    if known.contains(&k) {
        return None;
    }
    let most = if k.chars().count() <= 4 { 1 } else { 2 };
    known.iter().map(|n| (distance(k, n), *n)).filter(|(d, _)| *d <= most).min_by_key(|(d, _)| *d).map(|(_, n)| n)
}

/// The keys an object at `path` in Claude Code's settings may have (None: any).
fn claude_keys(path: &[String]) -> Option<&'static [&'static str]> {
    match path {
        [] => Some(SETTINGS_KEYS),
        [p] if p == "permissions" => Some(PERMISSION_KEYS),
        [h] if h == "hooks" => Some(HOOK_EVENTS),
        _ => None,
    }
}

/// Keys in a Claude Code settings file that look like a misspelt setting.
pub fn claude_typos(v: &Value, scan: &Scan) -> Vec<Diag> {
    let mut out = Vec::new();
    walk_keys(
        v,
        &mut Vec::new(),
        &mut |path, k| {
            let known = claude_keys(path)?;
            let n = near_key(k, known)?;
            let mut p = path.to_vec();
            p.push(k.to_string());
            let (at, end) = scan.locate(&p);
            let what = if path.is_empty() {
                "setting"
            } else if path[0] == "hooks" {
                "hook event"
            } else {
                "permissions key"
            };
            Some(Diag { at, end, sev: Sev::Warn, msg: format!("Claude Code has no “{k}” {what} and ignores it. Did you mean “{n}”?") })
        },
        &mut out,
    );
    out
}

/// Keys in Crud-Code's config.json it doesn't know (it ignores them).
pub fn config_unknown(v: &Value, scan: &Scan) -> Vec<Diag> {
    let mut out = Vec::new();
    walk_keys(
        v,
        &mut Vec::new(),
        &mut |path, k| {
            let p: Vec<&str> = path.iter().map(String::as_str).collect();
            let known = crate::config::known_keys(&p)?;
            if known.contains(&k) {
                return None;
            }
            let mut full = path.to_vec();
            full.push(k.to_string());
            let (at, end) = scan.locate(&full);
            let hint = near_key(k, known).map(|n| format!(" Did you mean “{n}”?")).unwrap_or_default();
            Some(Diag { at, end, sev: Sev::Warn, msg: format!("Crud-Code doesn't know “{k}” here and ignores it.{hint}") })
        },
        &mut out,
    );
    out
}

/// Call `f(path, key)` for every object key in `v`, collecting what it returns.
fn walk_keys(v: &Value, path: &mut Vec<String>, f: &mut impl FnMut(&[String], &str) -> Option<Diag>, out: &mut Vec<Diag>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if let Some(d) = f(path, k) {
                    out.push(d);
                }
                path.push(k.clone());
                walk_keys(x, path, f, out);
                path.pop();
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                path.push(i.to_string());
                walk_keys(x, path, f, out);
                path.pop();
            }
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ Claude Code's check ---

/// What Claude Code made of a settings file.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    /// Claude Code's version (from its initialize reply).
    pub version: String,
    /// (path, message) for each type error.
    pub errors: Vec<(Vec<String>, String)>,
    /// What it read the file as (None: it ignored the whole file).
    pub kept: Option<Value>,
    /// Paths in the draft that it dropped.
    pub dropped: Vec<Vec<String>>,
}

/// The draft with every command replaced by `true`: the check must never run one. Env values
/// go empty too (a variable can change what a program does).
pub fn neutralize(v: &Value) -> Value {
    fn walk(v: &Value, top: bool) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, x)| {
                        let x = match x {
                            Value::String(_) if k == "command" || (top && COMMAND_KEYS.contains(&k.as_str())) => Value::String("true".into()),
                            Value::Object(e) if top && k == "env" => Value::Object(e.iter().map(|(k, v)| (k.clone(), if v.is_string() { Value::String(String::new()) } else { v.clone() })).collect()),
                            _ => walk(x, false),
                        };
                        (k.clone(), x)
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(|x| walk(x, false)).collect()),
            _ => v.clone(),
        }
    }
    walk(v, true)
}

/// Paths in `d` (the draft, neutralized) that `k` (what Claude Code kept) doesn't have. Values
/// it changed in place (a number made a string) aren't drops. In a list that got shorter, items
/// pair up in order with the ones that are the same.
pub fn dropped(d: &Value, k: &Value) -> Vec<Vec<String>> {
    fn walk(d: &Value, k: &Value, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match (d, k) {
            (Value::Object(dm), Value::Object(km)) => {
                for (key, dv) in dm {
                    path.push(key.clone());
                    match km.get(key) {
                        Some(kv) => walk(dv, kv, path, out),
                        // A group of groups (hooks) goes when nothing in it is left: say which.
                        None if dv.as_object().is_some_and(|o| !o.is_empty() && o.values().all(|x| x.is_object() || x.is_array())) => walk(dv, &Value::Object(Default::default()), path, out),
                        None => out.push(path.clone()),
                    }
                    path.pop();
                }
            }
            (Value::Array(da), Value::Array(ka)) => {
                let mut j = 0;
                for (i, dv) in da.iter().enumerate() {
                    path.push(i.to_string());
                    // The same item, or the counts left agree (it was changed, not dropped).
                    if j < ka.len() && (dv == &ka[j] || da.len() - i == ka.len() - j) {
                        walk(dv, &ka[j], path, out);
                        j += 1;
                    } else {
                        out.push(path.clone());
                    }
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(d, k, &mut Vec::new(), &mut out);
    out
}

/// Claude Code's own reading of the settings in `draft`: `bin` (the claude binary) is run in a
/// throwaway config folder inside bwrap (no network, an empty home, only that folder writable),
/// with the draft neutralized and hooks off. Takes about a tenth of a second.
pub fn claude_check(bin: &str, draft: &Value) -> Result<Verdict, String> {
    if !crate::sandbox::available() {
        return Err("bubblewrap (bwrap) isn't installed, so Claude Code's own check can't run safely".into());
    }
    let bin = Path::new(bin);
    let bin = if bin.is_absolute() { bin.to_path_buf() } else { crate::sandbox::which(&bin.to_string_lossy()).ok_or_else(|| format!("can't find {}", bin.display()))? };
    let real = std::fs::canonicalize(&bin).map_err(|e| format!("can't find {}: {e}", bin.display()))?;
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("crud-code-check.{}.{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("can't make a folder for the check: {e}"))?;
    }
    let res = (|| {
        for d in ["cfg", "home", "proj"] {
            std::fs::create_dir(dir.join(d)).map_err(|e| e.to_string())?;
        }
        let file = dir.join("cfg").join("settings.json");
        let sent = neutralize(draft);
        std::fs::write(&file, serde_json::to_string(&sent).unwrap_or_default()).map_err(|e| e.to_string())?;
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let home = crate::config::home();
        let mut args: Vec<String> =
            ["--die-with-parent", "--unshare-all", "--new-session", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"].map(String::from).to_vec();
        if home != Path::new("/") {
            args.extend(["--tmpfs".into(), s(&home)]);
        }
        for p in [&bin, &real] {
            args.extend(["--ro-bind".into(), s(p), s(p)]);
        }
        args.extend(["--bind".into(), s(&dir), s(&dir), "--chdir".into(), s(&dir.join("proj")), "--".into(), s(&bin)]);
        args.extend(["-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json", "--settings", r#"{"disableAllHooks":true}"#].map(String::from));
        let mut cmd = Command::new("bwrap");
        cmd.args(&args)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", dir.join("home"))
            .env("CLAUDE_CONFIG_DIR", dir.join("cfg"))
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::platform::die_with_parent(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("can't start the check: {e}"))?;
        let out = (|| {
            use std::io::{BufRead, Write};
            let mut stdin = child.stdin.take().ok_or("no stdin")?;
            for (id, sub) in [("i", "initialize"), ("s", "get_settings")] {
                writeln!(stdin, "{}", serde_json::json!({"type": "control_request", "request_id": id, "request": {"subtype": sub}})).map_err(|e| e.to_string())?;
            }
            let stdout = child.stdout.take().ok_or("no stdout")?;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for l in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
            });
            let end = Instant::now() + Duration::from_secs(15);
            let mut version = String::new();
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let l = rx.recv_timeout(left).map_err(|_| "Claude Code didn't answer".to_string())?;
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                let r = &v["response"];
                match r["request_id"].as_str() {
                    Some("i") => version = r["response"]["claude_code_version"].as_str().unwrap_or("").to_string(),
                    Some("s") if r["subtype"] == "error" => return Err(format!("Claude Code couldn't check it: {}", r["error"].as_str().unwrap_or("?"))),
                    Some("s") => return Ok((version, r["response"].clone())),
                    _ => {}
                }
            }
        })();
        let _ = child.kill();
        let _ = child.wait();
        let (version, reply) = out?;
        let ours = s(&file);
        let errors = reply["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["file"].as_str() == Some(ours.as_str()))
            .map(|e| (e["path"].as_str().unwrap_or("").split('.').filter(|p| !p.is_empty()).map(String::from).collect(), e["message"].as_str().unwrap_or("").to_string()))
            .collect();
        let kept = reply["sources"].as_array().into_iter().flatten().find(|x| x["source"] == "userSettings").map(|x| x["settings"].clone());
        let dropped = kept.as_ref().map(|k| dropped(&sent, k)).unwrap_or_default();
        Ok(Verdict { version, errors, kept, dropped })
    })();
    let _ = std::fs::remove_dir_all(&dir);
    res
}

/// Claude Code's verdict as problems at their places in the text.
pub fn verdict_diags(v: &Verdict, draft: &Value, scan: &Scan) -> Vec<Diag> {
    let mut out = Vec::new();
    for (path, msg) in &v.errors {
        let (at, end) = scan.locate(path);
        let key = if path.is_empty() { String::new() } else { format!("{}: ", path.join(".")) };
        out.push(Diag { at, end, sev: Sev::Error, msg: format!("{key}{msg}") });
    }
    for path in &v.dropped {
        let (at, end) = scan.locate(path);
        let val = path.iter().try_fold(draft, |v, p| match v {
            Value::Object(m) => m.get(p),
            Value::Array(a) => p.parse::<usize>().ok().and_then(|i| a.get(i)),
            _ => None,
        });
        let p: Vec<&str> = path.iter().map(String::as_str).collect();
        let msg = match p.as_slice() {
            ["hooks", ev] => {
                let hint = near_key(ev, HOOK_EVENTS).map(|n| format!(" Did you mean “{n}”?")).unwrap_or_default();
                format!("Claude Code drops these hooks: it has no “{ev}” event.{hint}")
            }
            ["hooks", _, _, "hooks", _] => match val.and_then(|h| h["type"].as_str()) {
                Some(t) if !HOOK_TYPES.contains(&t) => {
                    let hint = near_key(t, HOOK_TYPES).map(|n| format!(" Did you mean “{n}”?")).unwrap_or_default();
                    format!("Claude Code drops this hook: “{t}” isn't a hook type.{hint}")
                }
                _ => "Claude Code drops this hook (a field is missing or of the wrong kind).".to_string(),
            },
            _ => "Claude Code drops this without saying so.".to_string(),
        };
        out.push(Diag { at, end, sev: Sev::Warn, msg });
    }
    out
}

// ------------------------------------------------------------------------- Markdown ---

/// Markdown's colours: headings, code (fenced and `inline`), list markers, @imports.
pub fn md_toks(t: &str) -> Vec<(usize, usize, Tok)> {
    let mut out = Vec::new();
    each_md_line(t, |ls, l, fenced| {
        if fenced || l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~") {
            out.push((ls, ls + l.len(), Tok::Str));
            return;
        }
        if l.starts_with('#') {
            out.push((ls, ls + l.len(), Tok::Key));
            return;
        }
        let ind = l.len() - l.trim_start().len();
        let rest = &l[ind..];
        if let Some(m) = ["- ", "* ", "+ "].iter().find(|m| rest.starts_with(**m)) {
            out.push((ls + ind, ls + ind + m.len() - 1, Tok::Punct));
        }
        for (a, b, code) in md_spans(l) {
            if code {
                out.push((ls + a, ls + b, Tok::Str));
            }
        }
        for (a, b, _) in md_imports_in(l) {
            out.push((ls + a, ls + b, Tok::Lit));
        }
    });
    out.sort_by_key(|x| x.0);
    out
}

/// `@imports` that point at nothing (Claude Code skips those without a word). Paths are
/// relative to the file's folder; `~/` is home. Only words that look like a path (with a / or
/// a .) count: "@work" in a sentence isn't an import.
pub fn md_imports(t: &str, dir: &Path, home: &Path) -> Vec<Diag> {
    let mut out = Vec::new();
    each_md_line(t, |ls, l, fenced| {
        if fenced {
            return;
        }
        for (a, b, p) in md_imports_in(l) {
            let path = match p.strip_prefix("~/") {
                Some(r) => home.join(r),
                None => dir.join(&p),
            };
            if !path.exists() {
                out.push(Diag { at: ls + a, end: ls + b, sev: Sev::Warn, msg: format!("@{p}: there's no such file, so nothing is imported.") });
            }
        }
    });
    out
}

/// Each line with its start, and whether it's inside a fenced code block.
fn each_md_line(t: &str, mut f: impl FnMut(usize, &str, bool)) {
    let mut fenced = false;
    let mut ls = 0;
    for l in t.split('\n') {
        let fence = l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~");
        f(ls, l, fenced && !fence);
        if fence {
            fenced = !fenced;
        }
        ls += l.len() + 1;
    }
}

/// A line cut into (start, end, is_code) at its backticks.
fn md_spans(l: &str) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut code = false;
    for (i, c) in l.char_indices() {
        if c == '`' {
            if code {
                out.push((at, i + 1, true));
                at = i + 1;
            } else {
                if i > at {
                    out.push((at, i, false));
                }
                at = i;
            }
            code = !code;
        }
    }
    if at < l.len() {
        out.push((at, l.len(), false));
    }
    out
}

/// The @imports on a line, outside code: (start, end, path).
fn md_imports_in(l: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    for (a, b, code) in md_spans(l) {
        if code {
            continue;
        }
        let seg = &l[a..b];
        for (i, _) in seg.match_indices('@') {
            if seg[..i].chars().next_back().is_some_and(|c| !c.is_whitespace() && c != '(') {
                continue;
            }
            let word: String = seg[i + 1..].chars().take_while(|c| !c.is_whitespace()).collect();
            let p = word.trim_end_matches(['.', ',', ';', ':', ')', '!', '?']);
            if p.is_empty() || !(p.contains('/') || p.contains('.')) {
                continue;
            }
            out.push((a + i, a + i + 1 + p.len(), p.to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(s: &str) -> Vec<String> {
        s.split('.').map(String::from).collect()
    }

    #[test]
    fn the_scan_finds_keys_items_and_doubles() {
        let t = "{\n  \"model\": \"opus\",\n  \"hooks\": {\"Stop\": [{\"hooks\": [1, {\"type\": \"x\"}]}]},\n  \"model\": 2\n}";
        let s = scan_json(t);
        let (a, b) = s.locate(&p("hooks.Stop.0.hooks.1.type"));
        assert_eq!(&t[a..b], "\"type\"");
        let (a, _) = s.locate(&p("hooks.Stop.0.hooks.1"));
        assert_eq!(&t[a..a + 1], "{");
        // Not there: the nearest thing above it.
        let (a, b) = s.locate(&p("hooks.Nope.3"));
        assert_eq!(&t[a..b], "\"hooks\"");
        assert_eq!(s.dups.len(), 1);
        assert!(s.dups[0].msg.contains("“model” is set twice"));
        assert!(s.toks.iter().any(|&(a, b, k)| k == Tok::Key && &t[a..b] == "\"model\""));
        assert!(s.toks.iter().any(|&(a, b, k)| k == Tok::Str && &t[a..b] == "\"opus\""));
        // Half-typed text doesn't trip it up.
        let s = scan_json("{\"a\": [1, \"unclosed\n");
        assert!(s.toks.iter().any(|t| t.2 == Tok::Bad));
    }

    #[test]
    fn syntax_errors_say_where_and_what_in_plain_words() {
        let t = "{\n  \"a\": 1\n  \"b\": 2\n}";
        let d = json_syntax(t).unwrap();
        assert_eq!(crate::textarea::line_col(t, d.at).0, 3);
        assert!(d.msg.contains("comma"), "{}", d.msg);
        assert!(json_syntax("{\"a\": [1,]}").unwrap().msg.contains("comma before a closing bracket"));
        assert!(json_syntax("{\"a\": 1").unwrap().msg.contains("ends before"));
        assert!(json_syntax("{\"a\": 1}").is_none());
    }

    #[test]
    fn misspelt_settings_get_a_suggestion_and_real_ones_none() {
        assert_eq!(near_key("modle", SETTINGS_KEYS), Some("model"));
        assert_eq!(near_key("PreToolUSe", HOOK_EVENTS), Some("PreToolUse"));
        assert_eq!(near_key("defaultMod", PERMISSION_KEYS), Some("defaultMode"));
        assert_eq!(near_key("model", SETTINGS_KEYS), None);
        assert_eq!(near_key("somethingElseEntirely", SETTINGS_KEYS), None);
        let t = r#"{"modle": "x", "permissions": {"defaultMod": "auto", "allow": []}, "env": {"modle": "1"}}"#;
        let d = claude_typos(&serde_json::from_str(t).unwrap(), &scan_json(t));
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(d[0].msg.contains("Did you mean “model”") && &t[d[0].at..d[0].end] == "\"modle\"");
        assert!(d[1].msg.contains("permissions key"));
    }

    #[test]
    fn commands_never_reach_the_check() {
        let v = json!({"apiKeyHelper": "rm -rf ~", "statusLine": {"type": "command", "command": "evil"}, "env": {"X": "1", "N": 5},
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "evil"}]}]}, "model": "opus"});
        let n = neutralize(&v);
        assert_eq!(n["apiKeyHelper"], "true");
        assert_eq!(n["statusLine"]["command"], "true");
        assert_eq!(n["hooks"]["Stop"][0]["hooks"][0]["command"], "true");
        assert_eq!(n["env"], json!({"X": "", "N": 5}));
        assert_eq!(n["model"], "opus");
        assert!(!n.to_string().contains("evil") && !n.to_string().contains("rm -rf"));
    }

    #[test]
    fn drops_are_found_by_comparing_with_what_was_kept() {
        // What claude 2.1.345 did (probed): the unknown event and the unknown hook type went.
        let d = json!({"modle": "x", "hooks": {"PreToolUSe": [], "Stop": [{"hooks": [{"type": "comand", "command": "true"}, {"type": "command", "command": "true"}]}]}, "env": {"N": 5}});
        let k = json!({"modle": "x", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}, "env": {"N": "5"}});
        assert_eq!(dropped(&d, &k), vec![p("hooks.PreToolUSe"), p("hooks.Stop.0.hooks.0")]);
        // With nothing valid left, the whole hooks key goes: the culprit is still named.
        assert_eq!(dropped(&json!({"hooks": {"PreToolUSe": [1]}, "x": {"y": 1}}), &json!({})), vec![p("hooks.PreToolUSe"), p("x")]);
        let t = serde_json::to_string_pretty(&d).unwrap();
        let v = Verdict { version: "2.1.345".into(), errors: vec![], kept: Some(k), dropped: dropped(&d, &json!(null)) };
        assert!(v.dropped.is_empty());
        let v = Verdict { dropped: vec![p("hooks.PreToolUSe"), p("hooks.Stop.0.hooks.0")], ..v };
        let ds = verdict_diags(&v, &d, &scan_json(&t));
        assert!(ds[0].msg.contains("no “PreToolUSe” event") && ds[0].msg.contains("“PreToolUse”"), "{}", ds[0].msg);
        assert!(ds[1].msg.contains("“comand” isn't a hook type") && ds[1].msg.contains("“command”"), "{}", ds[1].msg);
    }

    #[test]
    fn claude_code_itself_checks_a_draft_without_running_anything_in_it() {
        // Needs the real claude and bwrap; it runs in a throwaway, sandboxed config.
        let Some(bin) = crate::sandbox::which("claude") else { return };
        if !crate::sandbox::available() {
            return;
        }
        let marker = std::env::temp_dir().join(format!("crud-check-marker.{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let cmd = format!("touch {}", marker.display());
        let bad = json!({"cleanupPeriodDays": "abc", "apiKeyHelper": cmd, "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": cmd}]}]}});
        let v = claude_check(&bin.to_string_lossy(), &bad).unwrap();
        assert!(!v.version.is_empty());
        assert_eq!(v.errors.len(), 1, "{v:?}");
        assert_eq!(v.errors[0].0, p("cleanupPeriodDays"));
        assert!(v.kept.is_none(), "with an error Claude Code ignores the whole file");
        let good = json!({"cleanupPeriodDays": 9, "hooks": {"PreToolUSe": [{"hooks": [{"type": "command", "command": cmd}]}]}});
        let v = claude_check(&bin.to_string_lossy(), &good).unwrap();
        assert!(v.errors.is_empty() && v.kept.is_some());
        assert_eq!(v.dropped, vec![p("hooks.PreToolUSe")]);
        assert!(!marker.exists(), "a command from the draft ran");
    }

    #[test]
    fn markdown_imports_that_point_nowhere_are_flagged() {
        let dir = std::env::temp_dir().join(format!("crud-md.{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.md"), "x").unwrap();
        std::fs::write(dir.join("sub/b.md"), "x").unwrap();
        let t = "# Proj\nSee @a.md and @sub/b.md.\nAsk @work about it, mail me@x.org.\n`@c.md` in code\n@missing.md\n```\n@also-missing.md\n```\n";
        let d = md_imports(t, &dir, Path::new("/nonexistent"));
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(&t[d[0].at..d[0].end], "@missing.md");
        let toks = md_toks(t);
        assert!(toks.iter().any(|&(a, b, k)| k == Tok::Key && &t[a..b] == "# Proj"));
        assert!(toks.iter().any(|&(a, b, k)| k == Tok::Lit && &t[a..b] == "@sub/b.md"));
        assert!(toks.iter().any(|&(a, b, k)| k == Tok::Str && &t[a..b] == "`@c.md`"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
