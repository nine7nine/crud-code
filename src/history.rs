//! Stored sessions: an account's transcripts for a folder (the resume picker), custom names,
//! loading a transcript back into blocks, and exporting a conversation (/export).
//! Ported from crud-cli's C version, per account: each account keeps its own `projects/`
//! (config.rs).
//!
//! Transcripts are the engine's `<config>/projects/<slug>/<session-id>.jsonl`, one JSON object per
//! line, append-only. As of Claude Code 2.1.345 a line is either a conversation entry
//! (`{"parentUuid":…,"isSidechain":…,…,"type":"user"|"assistant"|"system"|"attachment",…}`) or
//! session metadata, which starts with its type (`{"type":"custom-title","customTitle":…}`,
//! `ai-title`, `last-prompt`, `api-request`, `file-history-snapshot`, …). Metadata dominates the
//! size (files reach hundreds of MB), so listing classifies lines by their first and last bytes and
//! only parses what it needs, and remembers what it has read (appends are read incrementally).
//! A long transcript is read in pieces on several threads at once, and loading skips what is never
//! shown (image data, thinking signatures, the tool results' structured copies) without copying it.
//! A picture's data stays in the transcript: a block knows where (`picture` reads it when shown).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};

use crate::config::Account;
use crate::pics::Pic;
use crate::session::{Block, Kind};

/// Crud-Code's own session names, one `<id> <name>` line each, in the account's project folder.
pub const NAMES_FILE: &str = ".crud-names";

/// One stored session, for the resume picker.
#[derive(Clone, Debug)]
pub struct StoredSession {
    pub id: String,
    /// What to show: its custom name, else its first prompt (one line).
    pub label: String,
    /// The custom name, if it has one.
    pub name: Option<String>,
    pub path: PathBuf,
    pub modified: SystemTime,
    /// User + assistant messages in it.
    pub messages: usize,
}

impl StoredSession {
    /// As sent to a window on another computer (its /resume list).
    pub fn wire(&self) -> serde_json::Value {
        let at = self.modified.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        serde_json::json!({"id": self.id, "label": self.label, "name": self.name, "path": self.path, "modified": at, "messages": self.messages})
    }

    /// One sent from another computer (its `path` is there).
    pub fn from_wire(v: &serde_json::Value) -> Option<StoredSession> {
        Some(StoredSession {
            id: v["id"].as_str()?.to_string(),
            label: v["label"].as_str().unwrap_or("").to_string(),
            name: v["name"].as_str().map(String::from),
            path: PathBuf::from(v["path"].as_str().unwrap_or("")),
            modified: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs_f64(v["modified"].as_f64().unwrap_or(0.0).max(0.0)),
            messages: v["messages"].as_u64().unwrap_or(0) as usize,
        })
    }
}

/// `account`'s sessions in folder `cwd`, newest first (at most `max`).
pub fn list(account: &Account, cwd: &Path, max: usize) -> Vec<StoredSession> {
    list_dir(&account.projects_dir(cwd), max)
}

/// The sessions in one project folder, newest first (at most `max`).
pub fn list_dir(dir: &Path, max: usize) -> Vec<StoredSession> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(PathBuf, SystemTime, String)> = rd
        .filter_map(|e| {
            let e = e.ok()?;
            let path = e.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".jsonl")?.to_string();
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (path, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), id))
        })
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    let names = read_names(dir);
    let mut out = Vec::new();
    for (path, modified, id) in files {
        if out.len() >= max {
            break;
        }
        out.extend(stored(path, modified, id, &names));
    }
    out
}

/// One session by its id, without reading the rest of the folder (opening a session running
/// elsewhere, or a search's find): None if it has no transcript, or nothing typed in it yet.
pub fn session(account: &Account, cwd: &Path, id: &str) -> Option<StoredSession> {
    if id.is_empty() || id.contains(['/', '\\']) {
        return None;
    }
    let dir = account.projects_dir(cwd);
    let path = dir.join(format!("{id}.jsonl"));
    let modified = std::fs::metadata(&path).ok()?.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    stored(path, modified, id.to_string(), &read_names(&dir))
}

/// A whole session id as the engine names transcripts (8-4-4-4-12 hex digits).
pub fn is_session_id(s: &str) -> bool {
    s.len() == 36 && s.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// What the picker shows for one transcript (None until something was typed in it).
fn stored(path: PathBuf, modified: SystemTime, id: String, names: &HashMap<String, String>) -> Option<StoredSession> {
    let s = scan(&path);
    let prompt = s.first_prompt?;
    let name = s.custom_title.or_else(|| names.get(&id).cloned());
    let label = one_line(name.as_deref().unwrap_or(&prompt), 200);
    Some(StoredSession { id, label, name, path, modified, messages: s.entries })
}

// ---------------------------------------------------------------------- reading in pieces ---

/// The least a piece of a transcript is worth a thread for.
const PIECE_MIN: u64 = 8 << 20;

/// Read the whole lines of `path` from byte `from` to its end as it is now: in pieces, on as many
/// threads as are worth it, `each` building one piece's `T` from its lines in order (each with
/// where it starts in the file). The pieces
/// come back in file order, with where the last whole line ended (a line still being written is
/// left for next time).
fn in_pieces<T: Send + Default>(path: &Path, from: u64, each: impl Fn(&mut T, u64, &[u8]) + Sync) -> (Vec<T>, u64) {
    in_pieces_of(path, from, PIECE_MIN, 8, each)
}

/// in_pieces, with pieces of at least `min` bytes, at most `most` of them.
fn in_pieces_of<T: Send + Default>(path: &Path, from: u64, min: u64, most: u64, each: impl Fn(&mut T, u64, &[u8]) + Sync) -> (Vec<T>, u64) {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len <= from {
        return (Vec::new(), from);
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    let n = ((len - from) / min.max(1)).clamp(1, cores.max(2).min(most));
    let step = (len - from) / n;
    let bounds: Vec<(u64, u64)> = (0..n).map(|i| (from + i * step, if i + 1 == n { len } else { from + (i + 1) * step })).collect();
    let piece = |(s, e): (u64, u64)| {
        let mut t = T::default();
        let end = read_piece(path, s, e, from, &mut |at, line| each(&mut t, at, line));
        (t, end)
    };
    let out: Vec<(T, u64)> = if n == 1 {
        vec![piece(bounds[0])]
    } else {
        std::thread::scope(|sc| {
            let piece = &piece;
            let hs: Vec<_> = bounds.iter().map(|&b| sc.spawn(move || piece(b))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
        })
    };
    let end = out.iter().map(|p| p.1).max().unwrap_or(from).max(from);
    (out.into_iter().map(|p| p.0).collect(), end)
}

/// The whole lines that start in [s, e) (`first`: where the reading as a whole began), each with
/// where it starts; where the last of them ends.
fn read_piece(path: &Path, s: u64, e: u64, first: u64, each: &mut dyn FnMut(u64, &[u8])) -> u64 {
    let Ok(f) = File::open(path) else { return s };
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut line = Vec::new();
    let mut pos = s;
    if s > first {
        // A line begun before s is the piece before's: skip from the byte before s to its end.
        if r.seek(SeekFrom::Start(s - 1)).is_err() {
            return s;
        }
        match r.read_until(b'\n', &mut line) {
            Ok(n) if line.last() == Some(&b'\n') => pos = s - 1 + n as u64,
            _ => return s,
        }
    } else if r.seek(SeekFrom::Start(s)).is_err() {
        return s;
    }
    while pos < e {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                // A line still being written: left for next time.
                if line.last() != Some(&b'\n') {
                    break;
                }
                each(pos, &line);
                pos += n as u64;
            }
        }
    }
    pos
}

// ------------------------------------------------------------------------- listing index ---

/// What listing needs from a transcript, and how far into it that was read.
#[derive(Clone, Default)]
pub(crate) struct Scan {
    /// Bytes read (whole lines only).
    read: u64,
    modified: Option<SystemTime>,
    /// User + assistant entries.
    entries: usize,
    pub(crate) first_prompt: Option<String>,
    pub(crate) custom_title: Option<String>,
    /// The title Claude Code gave it by itself.
    pub(crate) ai_title: Option<String>,
    /// The folder it started in.
    pub(crate) cwd: Option<PathBuf>,
}

/// Transcripts already read, by path: a reopened picker only reads what was appended since.
static INDEX: Mutex<Option<HashMap<PathBuf, Scan>>> = Mutex::new(None);

/// What `path` says of itself (read on from where it was last).
pub(crate) fn scan(path: &Path) -> Scan {
    let meta = std::fs::metadata(path).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = meta.and_then(|m| m.modified().ok());
    let cached = INDEX.lock().ok().and_then(|i| i.as_ref().and_then(|m| m.get(path).cloned()));
    let mut s = match cached {
        // Transcripts only grow; anything else means it was replaced: read it again.
        Some(c) if c.read <= len && c.modified <= modified => {
            if c.read == len {
                return c;
            }
            c
        }
        _ => Scan::default(),
    };
    s.modified = modified;
    // Each piece counts its own; the first prompt and the folder are the earliest piece's, the
    // names the latest's.
    let (pieces, end) = in_pieces(path, s.read, |s, _, line| scan_line(s, line));
    for p in pieces {
        s.entries += p.entries;
        if s.first_prompt.is_none() {
            s.first_prompt = p.first_prompt;
        }
        if s.cwd.is_none() {
            s.cwd = p.cwd;
        }
        if p.custom_title.is_some() {
            s.custom_title = p.custom_title;
        }
        if p.ai_title.is_some() {
            s.ai_title = p.ai_title;
        }
    }
    s.read = end;
    if let Ok(mut i) = INDEX.lock() {
        i.get_or_insert_with(HashMap::new).insert(path.to_path_buf(), s.clone());
    }
    s
}

#[derive(Debug, PartialEq)]
pub(crate) enum Line<'a> {
    /// Session metadata, by type.
    Meta(&'a [u8]),
    User,
    Assistant,
    /// A prompt typed while a turn ran.
    Queued,
    Other,
}

/// What a transcript line is, from its first and last bytes (no parsing).
pub(crate) fn classify(line: &[u8]) -> Line<'_> {
    const META: &[u8] = b"{\"type\":\"";
    if let Some(rest) = line.strip_prefix(META) {
        let end = rest.iter().position(|&b| b == b'"').unwrap_or(0);
        let ty = &rest[..end];
        // Conversation entries have always led with parentUuid; if a version puts the type first,
        // still treat them as entries.
        return match ty {
            b"user" => Line::User,
            b"assistant" => Line::Assistant,
            _ => Line::Meta(ty),
        };
    }
    let head = &line[..line.len().min(512)];
    if find(head, b"\"type\":\"user\",\"message\"").is_some() {
        return Line::User;
    }
    if find(head, b"\"attachment\":{\"type\":\"queued_command\"").is_some() {
        return Line::Queued;
    }
    let tail = &line[line.len().saturating_sub(4096)..];
    if find(tail, b"\"type\":\"assistant\"").is_some() {
        return Line::Assistant;
    }
    // Key order changed? Small lines can afford a full look.
    if line.len() < 64 * 1024 {
        for (marker, kind) in [
            (&b"\"type\":\"custom-title\""[..], Line::Meta(b"custom-title")),
            (b"\"type\":\"ai-title\"", Line::Meta(b"ai-title")),
            (b"\"type\":\"queued_command\"", Line::Queued),
            (b"\"type\":\"user\"", Line::User),
            (b"\"type\":\"assistant\"", Line::Assistant),
        ] {
            if find(line, marker).is_some() {
                return kind;
            }
        }
    }
    Line::Other
}

fn scan_line(s: &mut Scan, line: &[u8]) {
    let parse = || serde_json::from_slice::<Value>(line).ok();
    let text = |v: Value, k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    match classify(line) {
        Line::Meta(b"custom-title") => {
            if let Some(t) = parse().and_then(|v| text(v, "customTitle")) {
                s.custom_title = Some(t);
            }
        }
        Line::Meta(b"ai-title") => {
            if let Some(t) = parse().and_then(|v| text(v, "aiTitle")) {
                s.ai_title = Some(t);
            }
        }
        Line::Meta(_) | Line::Other => {}
        Line::User => {
            let head = &line[..line.len().min(512)];
            if find(head, b"\"isSidechain\":true").is_some() {
                return;
            }
            s.entries += 1;
            if (s.first_prompt.is_none() || s.cwd.is_none())
                && let Some(v) = parse()
            {
                if s.first_prompt.is_none() {
                    s.first_prompt = prompt_of(&v);
                }
                if s.cwd.is_none() {
                    s.cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
                }
            }
        }
        Line::Assistant => {
            let head = &line[..line.len().min(512)];
            if find(head, b"\"isSidechain\":true").is_none() {
                s.entries += 1;
            }
        }
        Line::Queued => {
            if s.first_prompt.is_none() {
                s.first_prompt = parse().and_then(|v| queued_prompt(&v));
            }
        }
    }
}

/// A user entry's text if it's a prompt someone typed (not a tool result, command, injected
/// notice or reminder).
pub(crate) fn prompt_of(v: &Value) -> Option<String> {
    if flag(v, "isMeta") || flag(v, "isCompactSummary") || flag(v, "isSidechain") {
        return None;
    }
    if let Some(kind) = v.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str)
        && kind != "human"
    {
        return None;
    }
    prompt_text(&v["message"]["content"])
}

pub(crate) fn queued_prompt(v: &Value) -> Option<String> {
    let a = &v["attachment"];
    let human = flag(a, "humanTurn") && !flag(a, "isMeta") && a.get("commandMode").and_then(Value::as_str).is_none_or(|m| m == "prompt");
    if !human || flag(v, "isSidechain") {
        return None;
    }
    prompt_text(&a["prompt"])
}

/// The typed text in message content (a string or parts), if it is a typed prompt.
fn prompt_text(c: &Value) -> Option<String> {
    match c {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty() && !is_injected(t) && !is_interrupt(t)).then(|| t.to_string())
        }
        Value::Array(parts) => {
            if parts.iter().any(|p| part_type(p) == "tool_result") {
                return None;
            }
            let texts: Vec<&str> = parts
                .iter()
                .filter(|p| part_type(p) == "text")
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .map(str::trim)
                .filter(|t| !t.is_empty() && !is_injected(t) && !is_interrupt(t))
                .collect();
            if !texts.is_empty() {
                Some(texts.join(" "))
            } else if parts.iter().any(|p| part_type(p) == "image") {
                Some("[image]".into())
            } else {
                None
            }
        }
        _ => None,
    }
}

// ----------------------------------------------------------------------------- loading ---

/// A string field's value from a JSON line without parsing it: the first `"key":"…"` at or after
/// byte `from` (`last`: the last one). Message text escapes its quotes, so only real keys match.
pub(crate) fn raw_field(line: &[u8], key: &str, last: bool) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let p = pat.as_bytes();
    let at = if last { memchr::memmem::rfind(line, p)? } else { find(line, p)? };
    let start = at + p.len();
    let end = start + line[start..].iter().position(|&c| c == b'"')?;
    String::from_utf8(line[start..end].to_vec()).ok()
}

/// The messages on a rewound conversation's live branch: from its newest message back to the
/// first. None when the chain doesn't hold together (then everything is shown, as before);
/// `part`: only part of the transcript was read, and the chain going out of it ends the branch.
fn live_branch(parents: &HashMap<String, Option<String>>, leaf: &str, part: bool) -> Option<HashSet<String>> {
    let mut on = HashSet::new();
    let mut cur = leaf.to_string();
    loop {
        if !on.insert(cur.clone()) {
            return None; // a cycle
        }
        match parents.get(&cur) {
            Some(Some(p)) => cur = p.clone(),
            Some(None) => return Some(on),
            None if part => return Some(on),
            None => return None,
        }
    }
}

/// A stored transcript as the blocks a live session would have produced. After a rewind the file
/// keeps the dropped messages: only the conversation's live branch is shown.
pub fn load(path: &Path) -> Vec<Block> {
    load_from(path, 0)
}

/// How much of a long transcript's end is read first, and how long one has to be for that.
pub const TAIL: u64 = 32 << 20;
const TAIL_FROM: u64 = 96 << 20;

/// A long transcript's end, to show while the rest is read: the blocks of its last `tail` bytes
/// (from the first whole line in them). None when it isn't long: then it's read whole at once.
pub fn load_tail(path: &Path, tail: u64) -> Option<Vec<Block>> {
    tail_of(path, tail, TAIL_FROM)
}

/// load_tail, for a transcript at least `least` bytes long.
fn tail_of(path: &Path, tail: u64, least: u64) -> Option<Vec<Block>> {
    let len = std::fs::metadata(path).ok()?.len();
    if len < least.max(tail * 2) {
        return None;
    }
    let mut r = BufReader::new(File::open(path).ok()?);
    let at = len - tail;
    r.seek(SeekFrom::Start(at - 1)).ok()?;
    let mut skip = Vec::new();
    let n = r.read_until(b'\n', &mut skip).ok()?;
    Some(load_from(path, at - 1 + n as u64))
}

/// The blocks of the transcript's lines from byte `from` (a line's start) on.
fn load_from(path: &Path, from: u64) -> Vec<Block> {
    loader_from(path, from).0.blocks
}

/// load_from's loader, as it was at the end, and where the last whole line read ends.
fn loader_from(path: &Path, from: u64) -> (Loader, u64) {
    // Read and parsed in pieces at once; then, in file order, the chain of messages and the blocks.
    let (pieces, end) = in_pieces(path, from, read_entry);
    let mut kept: Vec<(u64, Value)> = Vec::new();
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut leaf: Option<String> = None;
    let mut rewound = false;
    for item in pieces.into_iter().flatten() {
        match item {
            Item::Rewound(to) => {
                leaf = Some(to);
                rewound = true;
            }
            Item::Entry { link, at, v } => {
                if let Some((id, parent, side)) = link {
                    parents.insert(id.clone(), parent);
                    // A subagent's messages are their own chain, never the conversation's end.
                    if !side {
                        leaf = Some(id);
                    }
                }
                kept.extend(v.map(|v| (at, v)));
            }
        }
    }
    // From part way in, the chain leaves what was read: what it reached is the branch there.
    let branch = if rewound { leaf.as_deref().and_then(|lf| live_branch(&parents, lf, from > 0)) } else { None };
    let mut l = Loader { path: Some(Arc::from(path)), ..Loader::default() };
    for (at, v) in kept {
        if let Some(on) = &branch
            && let Some(id) = v.get("uuid").and_then(Value::as_str)
            && !on.contains(id)
        {
            continue;
        }
        l.at = at;
        l.entry(&v);
    }
    (l, end)
}

/// A transcript followed as it grows, as a conversation running in another program is: the
/// lines added since it was last read, as the blocks they make (carrying on from those before).
pub struct Follower {
    l: Loader,
    /// Where the next read starts: after the last whole line read.
    pub at: u64,
}

impl Follower {
    /// The transcript read whole now (its blocks), to be followed from its end. Off the window's
    /// thread: a long one takes a while.
    pub fn start(path: &Path) -> (Vec<Block>, Follower) {
        let (mut l, at) = loader_from(path, 0);
        let blocks = std::mem::take(&mut l.blocks);
        (blocks, Follower { l, at })
    }

    /// One that follows the transcript at `path` (None: lines handed to it from elsewhere, whose
    /// pictures can't be read back) from byte `at`, what's before it shown already (`before`:
    /// what its tool calls were, for their results).
    pub fn from(path: Option<&Path>, at: u64, before: &[Block]) -> Follower {
        let mut l = Loader { path: path.map(Arc::from), ..Loader::default() };
        l.tools = before.iter().filter(|b| b.kind == Kind::Tool).filter_map(|b| Some((b.tool_use_id.clone()?, b.tool.clone()?))).collect();
        Follower { l, at }
    }

    /// Whole lines that were added, each with where it starts: the blocks they make.
    pub fn take(&mut self, lines: &[(u64, Vec<u8>)]) -> Vec<Block> {
        let mut items = Vec::new();
        for (at, line) in lines {
            read_entry(&mut items, *at, line);
            self.at = self.at.max(at + line.len() as u64 + 1);
        }
        for item in items {
            if let Item::Entry { at, v: Some(v), .. } = item {
                self.l.at = at;
                self.l.entry(&v);
            }
        }
        std::mem::take(&mut self.l.blocks)
    }

    /// The whole lines the file at `path` has from byte `at` on (at most about `most` bytes of
    /// them, and always one), each with where it starts. A line still being written waits.
    pub fn read_new(path: &Path, at: u64, most: u64) -> Vec<(u64, Vec<u8>)> {
        let Ok(mut f) = File::open(path) else { return Vec::new() };
        if f.seek(SeekFrom::Start(at)).is_err() {
            return Vec::new();
        }
        let mut r = BufReader::new(f);
        let (mut out, mut pos, mut got) = (Vec::new(), at, 0u64);
        loop {
            let mut line = Vec::new();
            match r.read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && line.last() == Some(&b'\n') => {
                    line.pop();
                    out.push((pos, line));
                    pos += n as u64;
                    got += n as u64;
                    if got >= most {
                        break;
                    }
                }
                _ => break,
            }
        }
        out
    }
}

/// A transcript line, as loading needs it.
enum Item {
    /// A rewind's marker: where the conversation now ends.
    Rewound(String),
    /// A conversation entry: its id, parent and whether it's a subagent's; where its line starts;
    /// what it says (None for what never becomes blocks: attachments other than prompts typed
    /// mid-turn).
    Entry { link: Option<(String, Option<String>, bool)>, at: u64, v: Option<Value> },
}

fn read_entry(items: &mut Vec<Item>, at: u64, line: &[u8]) {
    // Metadata (most of the bytes) never becomes blocks. A rewind's marker names where the
    // conversation now ends.
    if line.starts_with(b"{\"type\":\"") && !line.starts_with(b"{\"type\":\"user\"") && !line.starts_with(b"{\"type\":\"assistant\"") {
        if line.starts_with(b"{\"type\":\"last-prompt\"")
            && find(line, b"\"rewound\":true").is_some()
            && let Some(to) = raw_field(line, "leafUuid", false)
        {
            items.push(Item::Rewound(to));
        }
        return;
    }
    // Conversation entries lead with their parent; their own id comes after the message.
    let link = raw_field(line, "uuid", true).map(|id| {
        let parent = if line.starts_with(b"{\"parentUuid\":null") { raw_field(line, "logicalParentUuid", false) } else { raw_field(&line[..line.len().min(80)], "parentUuid", false) };
        (id, parent, find(&line[..line.len().min(160)], b"\"isSidechain\":true").is_some())
    });
    // Attachments other than prompts typed mid-turn (file contents, reminders, listings)
    // never become blocks.
    let head = &line[..line.len().min(512)];
    let shown = find(head, b"\"attachment\":{\"type\":\"").is_none() || find(head, b"\"attachment\":{\"type\":\"queued_command\"").is_some();
    items.push(Item::Entry { link, at, v: if shown { lean(line) } else { None } });
}

/// A transcript line as JSON, with only what loading reads (`keep`): not images' data, thinking's
/// signatures, the tool results' structured copies (`toolUseResult`) or the many small fields
/// about each request (usage, ids, versions, times). In a long transcript they're most of the
/// bytes, and as JSON values most of the memory; skipped, they're never copied. An image's source
/// becomes `{"n": its number among the line's images}`, for `picture` to find it by.
fn lean(line: &[u8]) -> Option<Value> {
    let mut de = serde_json::Deserializer::from_slice(line);
    let pics = std::cell::Cell::new(0);
    let v = Lean { at: At::Top, pics: &pics }.deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(v)
}

/// Where in a transcript line a value is, for what loading keeps of it.
#[derive(Clone, Copy, PartialEq)]
enum At {
    /// The line's own object.
    Top,
    /// Its `message`.
    Message,
    /// Content: a string, or parts.
    Parts,
    /// A part: text, thinking, a tool's use or result, an image.
    Part,
    /// Kept whole (a tool's input, an attachment).
    All,
}

impl At {
    /// Where the items of an array here are.
    fn items(self) -> At {
        if self == At::Parts { At::Part } else { self }
    }

    /// Where the value of key `k` of an object here (its "type" `kind`) is, if loading reads it.
    /// Images' and documents' sources are never kept (an image's is numbered instead).
    fn keep(self, k: &str, kind: Option<&str>) -> Option<At> {
        if k == "source" && matches!(kind, Some("image" | "document")) {
            return None;
        }
        match self {
            At::Top => match k {
                "message" => Some(At::Message),
                "type" | "uuid" | "subtype" | "content" | "isSidechain" | "isMeta" | "isCompactSummary" | "isApiErrorMessage" | "attachment" | "origin" | "timestamp" => Some(At::All),
                _ => None,
            },
            At::Message => (k == "content").then_some(At::Parts),
            At::Parts | At::Part => match k {
                "content" => Some(At::Parts),
                "type" | "text" | "thinking" | "id" | "name" | "input" | "tool_use_id" | "is_error" => Some(At::All),
                _ => None,
            },
            At::All => match k {
                "signature" | "data" if matches!(kind, Some("thinking" | "redacted_thinking")) => None,
                _ => Some(At::All),
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Lean<'a> {
    at: At,
    /// Images skipped so far on the line.
    pics: &'a std::cell::Cell<u32>,
}

impl<'de> DeserializeSeed<'de> for Lean<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Lean<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }
    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        self.deserialize(d)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut v = Vec::new();
        while let Some(x) = seq.next_element_seed(Lean { at: self.at.items(), ..self })? {
            v.push(x);
        }
        Ok(Value::Array(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut m = serde_json::Map::new();
        // The object's "type" (it comes first in the engine's parts): what its heavy fields are.
        let mut kind: Option<String> = None;
        while let Some(k) = map.next_key::<String>()? {
            let Some(at) = self.at.keep(&k, kind.as_deref()) else {
                map.next_value::<IgnoredAny>()?;
                if k == "source" && kind.as_deref() == Some("image") {
                    let n = self.pics.get();
                    self.pics.set(n + 1);
                    m.insert(k, json!({ "n": n }));
                }
                continue;
            };
            let v = map.next_value_seed(Lean { at, ..self })?;
            if k == "type" {
                kind = v.as_str().map(str::to_owned);
            }
            m.insert(k, v);
        }
        Ok(Value::Object(m))
    }
}

/// The `n`th image on the transcript line at byte `at` of `path` (as `lean` numbered them): its
/// file's bytes.
pub fn picture(path: &Path, at: u64, n: u32) -> Result<Vec<u8>, String> {
    let gone = || "no longer in the transcript".to_string();
    let mut r = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    r.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    let mut line = Vec::new();
    r.read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&line).map_err(|_| gone())?;
    let mut left = n;
    let src = nth_image(&v, At::Top, &mut left).ok_or_else(gone)?;
    match (src.get("type").and_then(Value::as_str), src.get("data").and_then(Value::as_str)) {
        (Some("base64"), Some(data)) => crate::pics::from_base64(data.as_bytes()).ok_or_else(|| "its data is damaged".to_string()),
        _ => Err("not kept in the transcript".into()),
    }
}

/// The source of the `left`th image in `v` (at `at` in its line), counted as `lean` counts them:
/// in the line's order, only where loading looks (`At::keep`), an image's "type" before its
/// "source".
fn nth_image<'a>(v: &'a Value, at: At, left: &mut u32) -> Option<&'a Value> {
    match v {
        Value::Array(a) => a.iter().find_map(|x| nth_image(x, at.items(), left)),
        Value::Object(m) => {
            let mut kind = None;
            for (k, x) in m {
                let Some(inner) = at.keep(k, kind) else {
                    if k == "source" && kind == Some("image") {
                        if *left == 0 {
                            return Some(x);
                        }
                        *left -= 1;
                    }
                    continue;
                };
                if k == "type" {
                    kind = x.as_str();
                }
                if let Some(f) = nth_image(x, inner, left) {
                    return Some(f);
                }
            }
            None
        }
        _ => None,
    }
}

#[derive(Default)]
struct Loader {
    blocks: Vec<Block>,
    /// tool_use id → tool name, for results.
    tools: HashMap<String, String>,
    /// Previews of files read or written (thumbs.rs), for their results, by call.
    previews: HashMap<String, (Vec<Pic>, Option<Box<crate::browse::Browse>>)>,
    seen: HashSet<String>,
    /// Prompts recorded as queued (typed mid-turn): the same text as a later user entry is the
    /// same message.
    queued: HashSet<String>,
    /// The message id of the user entry being read (a prompt's block keeps it, for /rewind).
    uuid: Option<String>,
    /// The transcript, and where the entry being read starts in it (its pictures are read from
    /// there when they're shown).
    path: Option<Arc<Path>>,
    at: u64,
    /// When the entry being read was written (its blocks' time).
    when: Option<i64>,
}

impl Loader {
    fn push(&mut self, mut b: Block) {
        b.at = b.at.or(self.when);
        self.blocks.push(b);
    }

    fn note(&mut self, kind: Kind, text: impl Into<String>) {
        self.push(Block::new(kind, text));
    }

    /// An image part's picture: where it is in the transcript, or its data if that was kept.
    fn pic(&self, p: &Value) -> Option<Pic> {
        let s = p.get("source")?;
        if let Some(n) = s.get("n").and_then(Value::as_u64) {
            return Some(Pic::in_file(self.path.clone()?, self.at, n as u32));
        }
        s.get("data").and_then(Value::as_str).and_then(Pic::base64)
    }

    fn entry(&mut self, v: &Value) {
        self.uuid = None;
        self.when = v.get("timestamp").and_then(Value::as_str).and_then(crate::protocol::parse_iso);
        if flag(v, "isSidechain") {
            return;
        }
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "user" => self.user(v),
            "assistant" => self.assistant(v),
            "system" => self.system(v),
            "attachment" => {
                if let Some(t) = queued_prompt(v) {
                    self.queued.insert(t);
                    self.user_parts(&v["attachment"]["prompt"]);
                }
            }
            _ => {}
        }
    }

    fn user(&mut self, v: &Value) {
        if flag(v, "isMeta") || flag(v, "isCompactSummary") {
            return;
        }
        self.uuid = v.get("uuid").and_then(Value::as_str).map(String::from);
        // Background-task notices and messages from other agents aren't the user's.
        if let Some(kind) = v.get("origin").and_then(|o| o.get("kind")).and_then(Value::as_str)
            && kind != "human"
        {
            return;
        }
        let c = &v["message"]["content"];
        if let Some(s) = c.as_str() {
            if self.queued.remove(s.trim()) {
                return;
            }
            self.user_string(s);
            return;
        }
        let Some(parts) = c.as_array() else { return };
        for p in parts.iter().filter(|p| part_type(p) == "tool_result") {
            let id = p.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
            let mut b = Block::new(Kind::Result, tool_result_text(p.get("content")));
            b.pics = p.get("content").and_then(Value::as_array).into_iter().flatten().filter(|x| part_type(x) == "image").filter_map(|x| self.pic(x)).collect();
            b.is_error = flag(p, "is_error");
            if let Some((pv, br)) = self.previews.remove(&id)
                && b.pics.is_empty()
                && !b.is_error
            {
                b.pics = pv;
                b.browse = br;
            }
            b.tool = self.tools.get(&id).cloned();
            b.tool_use_id = Some(id);
            self.push(b);
        }
        self.user_parts(c);
    }

    /// Typed content given as parts (text and images); interrupts become a note.
    fn user_parts(&mut self, c: &Value) {
        if let Some(s) = c.as_str() {
            self.user_string(s);
            return;
        }
        let Some(parts) = c.as_array() else { return };
        let mut texts = Vec::new();
        let mut images = 0;
        let mut pics = Vec::new();
        for p in parts {
            match part_type(p) {
                "text" => {
                    let t = p.get("text").and_then(Value::as_str).unwrap_or("");
                    if is_interrupt(t.trim()) {
                        self.note(Kind::Sys, "⎿ interrupted");
                    } else if !t.trim().is_empty() && !is_injected(t.trim()) {
                        texts.push(t.to_string());
                    }
                }
                "image" => {
                    images += 1;
                    pics.extend(self.pic(p));
                }
                _ => {}
            }
        }
        if !texts.is_empty() || images > 0 {
            self.user_block(&texts.join("\n"), images, pics);
        }
    }

    /// A user string: a prompt, or one of the engine's wrapped records (commands, ! bash, …).
    fn user_string(&mut self, s: &str) {
        let t = s.trim();
        if t.is_empty() {
            return;
        }
        if is_interrupt(t) {
            self.note(Kind::Sys, "⎿ interrupted");
        } else if t.starts_with("<command-name>") || t.starts_with("<command-message>") {
            if let Some(cmd) = command_line(t) {
                self.push(Block::new(Kind::User, cmd));
            }
        } else if t.starts_with("<local-command-stdout>") || t.starts_with("<local-command-stderr>") {
            let out = [tag(t, "local-command-stdout"), tag(t, "local-command-stderr")]
                .into_iter()
                .flatten()
                .map(strip_ansi)
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !out.is_empty() {
                self.note(Kind::Sys, out);
            }
        } else if t.starts_with("<bash-input>") {
            let cmd = tag(t, "bash-input").unwrap_or("").to_string();
            let mut b = Block::new(Kind::Tool, "Bash");
            b.tool = Some("Bash".into());
            b.input = Some(json!({ "command": cmd }));
            self.push(b);
        } else if t.starts_with("<bash-stdout>") || t.starts_with("<bash-stderr>") {
            let out = strip_ansi(tag(t, "bash-stdout").unwrap_or("")).trim_end().to_string();
            let err = strip_ansi(tag(t, "bash-stderr").unwrap_or("")).trim_end().to_string();
            let mut b = Block::new(Kind::Result, [out.as_str(), err.as_str()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("\n"));
            b.is_error = out.is_empty() && !err.is_empty();
            b.tool = Some("Bash".into());
            self.push(b);
        } else if is_injected(t) {
            // Reminders, caveats, notices: the engine's, not the user's.
        } else {
            self.user_block(s, 0, Vec::new());
        }
    }

    /// A user message block, as Session::submit makes it.
    fn user_block(&mut self, text: &str, images: usize, pics: Vec<Pic>) {
        let mut t = text.to_string();
        if images > 0 {
            t.push_str(&format!("{}[{} image{}]", if text.is_empty() { "" } else { "  " }, images, if images > 1 { "s" } else { "" }));
        }
        let mut b = Block::new(Kind::User, t);
        b.uuid = self.uuid.take();
        b.pics = pics;
        self.push(b);
    }

    fn assistant(&mut self, v: &Value) {
        let Some(parts) = v["message"]["content"].as_array() else { return };
        if flag(v, "isApiErrorMessage") {
            let t: Vec<&str> = parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect();
            if !t.is_empty() {
                self.note(Kind::Error, t.join("\n"));
            }
            return;
        }
        for p in parts {
            match part_type(p) {
                "text" => {
                    if let Some(t) = p.get("text").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                        self.note(Kind::Assistant, t);
                    }
                }
                "thinking" => {
                    if let Some(t) = p.get("thinking").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                        self.note(Kind::Thinking, t);
                    }
                }
                "tool_use" => {
                    let id = p.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    if !id.is_empty() && !self.seen.insert(id.clone()) {
                        continue;
                    }
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                    self.tools.insert(id.clone(), name.clone());
                    let mut b = Block::new(Kind::Tool, name.clone());
                    b.input = p.get("input").cloned();
                    // Files shown: to browse; a file read or written: its preview.
                    match (name.as_str(), b.input.as_ref()) {
                        (crate::thumbs::SHOW_TOOL, Some(input)) => {
                            let (br, pv) = crate::browse::open(input);
                            self.previews.insert(id.clone(), (pv, Some(Box::new(br))));
                        }
                        _ => {
                            let pv = crate::thumbs::pics_for(&name, b.input.as_ref());
                            if !pv.is_empty() {
                                self.previews.insert(id.clone(), (pv, None));
                            }
                        }
                    }
                    if name == "Edit" {
                        b.line = b.input.as_ref().and_then(crate::markup::edit_start_line);
                    }
                    b.tool = Some(name);
                    b.tool_use_id = Some(id);
                    self.push(b);
                }
                _ => {}
            }
        }
    }

    fn system(&mut self, v: &Value) {
        match v.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "compact_boundary" => self.note(Kind::Sys, "↯ context compacted"),
            "local_command" => {
                if let Some(s) = v.get("content").and_then(Value::as_str) {
                    self.user_string(s);
                }
            }
            _ => {}
        }
    }
}

// --------------------------------------------------------------------------------- names ---

pub(crate) fn read_names(dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(dir.join(NAMES_FILE))
        .map(|s| s.lines().filter_map(|l| l.split_once(' ')).map(|(id, n)| (id.to_string(), n.trim().to_string())).filter(|(_, n)| !n.is_empty()).collect())
        .unwrap_or_default()
}

/// Give session `id` a custom name (shown in the picker); an empty name removes it.
/// The prompts typed in this folder on this account (the official CLI's `history.jsonl`, which
/// is only read), oldest first, at most `max`: Up-arrow and Ctrl+R history for a new tab.
/// Where a branch from before prompt `uuid` resumes in transcript `path`: the message just before
/// it (past attachments and system lines). `Some(None)`: it's the first, so a branch starts
/// fresh; None: the prompt isn't in the transcript.
pub fn message_before(path: &Path, uuid: &str) -> Option<Option<String>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut parent: HashMap<String, (Option<String>, bool)> = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(id) = v.get("uuid").and_then(|u| u.as_str()) else { continue };
        let up = v.get("parentUuid").and_then(|u| u.as_str()).map(String::from);
        let message = matches!(v.get("type").and_then(|t| t.as_str()), Some("user" | "assistant"));
        parent.insert(id.to_string(), (up, message));
    }
    let mut at = parent.get(uuid)?.0.clone();
    // Past whatever isn't a message (a loop can't be: each step is a line seen once).
    for _ in 0..parent.len() {
        match at.as_deref().and_then(|a| parent.get(a)) {
            Some((up, false)) => at = up.clone(),
            _ => break,
        }
    }
    Some(at)
}

pub fn prompt_history(account: &Account, cwd: &Path, max: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(account.dir().join("history.jsonl")) else { return Vec::new() };
    let project = cwd.to_string_lossy();
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().rev() {
        if out.len() >= max {
            break;
        }
        // Cheap filter before parsing: the project path must be on the line.
        if !line.contains(project.as_ref()) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("project").and_then(Value::as_str) != Some(project.as_ref()) {
            continue;
        }
        let Some(d) = v.get("display").and_then(Value::as_str) else { continue };
        let d = d.trim();
        if d.is_empty() || out.last().is_some_and(|l| l == d) {
            continue;
        }
        out.push(d.to_string());
    }
    out.reverse();
    out
}

pub fn set_name(account: &Account, cwd: &Path, id: &str, name: &str) -> std::io::Result<()> {
    set_name_in(&account.projects_dir(cwd), id, name)
}

/// `set_name` for a project folder.
pub fn set_name_in(dir: &Path, id: &str, name: &str) -> std::io::Result<()> {
    let path = dir.join(NAMES_FILE);
    let old = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut out: String = old.lines().filter(|l| !l.is_empty() && l.split_once(' ').map_or(*l, |(i, _)| i) != id).map(|l| format!("{l}\n")).collect();
    let name: String = name.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    let name = name.trim();
    if !name.is_empty() {
        out.push_str(&format!("{id} {name}\n"));
    }
    // Before the engine has written anything here, the folder may not exist yet.
    std::fs::create_dir_all(dir)?;
    // Write beside it and rename over, so a crash can't leave half a file.
    let tmp = dir.join(format!("{NAMES_FILE}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)
}

// -------------------------------------------------------------------------------- export ---

/// The conversation as Markdown (/export), with the model and session id in its header (either
/// may be empty).
pub fn export_markdown_with(blocks: &[Block], model: &str, session_id: &str) -> String {
    let mut o = format!("# Conversation export\n\n- exported: {}\n", local_time("%Y-%m-%d %H:%M"));
    if !model.is_empty() {
        o.push_str(&format!("- model: {model}\n"));
    }
    if !session_id.is_empty() {
        o.push_str(&format!("- session: {session_id}\n"));
    }
    o.push('\n');
    for b in blocks {
        let (role, body) = match b.kind {
            Kind::User => ("User", b.text.clone()),
            Kind::Assistant => ("Claude", b.text.clone()),
            Kind::Thinking => ("Claude (thinking)", b.text.clone()),
            Kind::Tool => ("Tool", tool_summary(b)),
            Kind::Result => ("Result", b.text.clone()),
            Kind::Sys | Kind::Error => ("System", b.text.clone()),
        };
        if body.trim().is_empty() {
            continue;
        }
        o.push_str(&format!("## {role}\n\n"));
        if matches!(b.kind, Kind::Tool | Kind::Result) {
            // A fence longer than any backtick run inside, so the content can't close it.
            let run = longest_run(&body, '`').max(2) + 1;
            let fence = "`".repeat(run);
            o.push_str(&format!("{fence}\n{}\n{fence}\n", body.trim_end_matches('\n')));
        } else {
            o.push_str(body.trim_end_matches('\n'));
            o.push('\n');
        }
        o.push('\n');
    }
    o
}

/// A file name for an export, as the C version made them: `crud-export-YYYYmmdd-HHMMSS.md`.
pub fn export_file_name() -> String {
    format!("crud-export-{}.md", local_time("%Y%m%d-%H%M%S"))
}

/// A tool call in one or two lines: its name and what it was given.
fn tool_summary(b: &Block) -> String {
    let name = b.tool.as_deref().unwrap_or(&b.text);
    let get = |k: &str| b.input.as_ref().and_then(|i| i.get(k)).and_then(Value::as_str);
    match (name, get("command"), get("file_path")) {
        ("Bash", Some(c), _) => format!("$ {c}"),
        (_, _, Some(f)) => format!("{name} {f}"),
        _ => match &b.input {
            Some(i) if !i.as_object().is_some_and(|o| o.is_empty()) => format!("{name} {i}"),
            _ => name.to_string(),
        },
    }
}

fn longest_run(s: &str, c: char) -> usize {
    let (mut best, mut cur) = (0, 0);
    for ch in s.chars() {
        cur = if ch == c { cur + 1 } else { 0 };
        best = best.max(cur);
    }
    best
}

fn local_time(fmt: &str) -> String {
    jiff::Zoned::now().strftime(fmt).to_string()
}

// ------------------------------------------------------------------------------- helpers ---

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn part_type(p: &Value) -> &str {
    p.get("type").and_then(Value::as_str).unwrap_or("")
}

/// A tool result's content as text (a string, or parts: text kept, others as `[kind]`).
fn tool_result_text(c: Option<&Value>) -> String {
    match c {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|p| match part_type(p) {
                "text" => p.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                "" => String::new(),
                t => format!("[{t}]"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// "[Request interrupted by user]" / "… for tool use]".
fn is_interrupt(t: &str) -> bool {
    t.starts_with("[Request interrupted by user")
}

/// Text the engine wraps in one of its tags (reminders, caveats, command records, notices):
/// not something the user typed. Unknown tags count as typed (a pasted `<div>` is a prompt).
fn is_injected(t: &str) -> bool {
    const TAGS: &[&str] = &[
        "system-reminder",
        "local-command-caveat",
        "local-command-stdout",
        "local-command-stderr",
        "command-name",
        "command-message",
        "command-args",
        "bash-input",
        "bash-stdout",
        "bash-stderr",
        "task-notification",
        "tools-used-before-summary",
        "user-prompt-submit-hook",
        "new-diagnostics",
        "event",
    ];
    let Some(rest) = t.strip_prefix('<') else { return false };
    let name = rest.split('>').next().unwrap_or("");
    TAGS.contains(&name)
}

/// The text between `<name>` and `</name>`.
fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let a = s.find(&open)? + open.len();
    let b = s[a..].find(&close).map_or(s.len(), |i| a + i);
    Some(&s[a..b])
}

/// A recorded slash command as typed: "/name args".
fn command_line(t: &str) -> Option<String> {
    let name = tag(t, "command-name").map(str::trim).filter(|n| !n.is_empty()).or_else(|| tag(t, "command-message").map(str::trim).filter(|n| !n.is_empty()))?;
    let name = if name.starts_with('/') { name.to_string() } else { format!("/{name}") };
    let args = tag(t, "command-args").map(str::trim).unwrap_or("");
    Some(if args.is_empty() { name } else { format!("{name} {args}") })
}

/// Without terminal colour codes (local command output keeps them).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                // CSI: parameters, then one final byte in @..~
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            } else {
                it.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// One line of at most `max` chars, whitespace collapsed.
pub(crate) fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max { format!("{}…", flat.chars().take(max - 1).collect::<String>()) } else { flat }
}

/// Byte substring search.
pub(crate) fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    memchr::memmem::find(h, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    #[test]
    fn a_branch_resumes_from_the_message_before_the_prompt() {
        let t = Tmp::new("before");
        let path = t.0.join("s.jsonl");
        let lines = [
            r#"{"type":"queue-operation","operation":"enqueue","sessionId":"s"}"#,
            r#"{"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"first"}}"#,
            r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"role":"assistant","content":[{"type":"text","text":"one"}]}}"#,
            r#"{"type":"attachment","uuid":"x1","parentUuid":"a1","attachment":{"type":"file"}}"#,
            r#"{"type":"system","uuid":"y1","parentUuid":"x1","subtype":"turn_duration"}"#,
            r#"{"type":"user","uuid":"u2","parentUuid":"y1","message":{"role":"user","content":"second"}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(message_before(&path, "u2"), Some(Some("a1".into())), "past the attachment and the system line");
        assert_eq!(message_before(&path, "u1"), Some(None), "the first prompt: a fresh start");
        assert_eq!(message_before(&path, "nope"), None);
    }

    #[test]
    fn messages_keep_the_time_they_were_written() {
        let dir = std::env::temp_dir().join(format!("crud-stamps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let lines = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-13T01:23:45.678Z","message":{"role":"user","content":"hello"}}"#,
            r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-12-13T01:24:10.000Z","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let at: Vec<Option<i64>> = load(&path).iter().map(|b| b.at).collect();
        assert_eq!(at, [crate::protocol::parse_iso("2026-12-13T01:23:45Z"), crate::protocol::parse_iso("2026-12-13T01:24:10Z")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_are_named_by_local_time() {
        let n = export_file_name();
        let stamp = n.strip_prefix("crud-export-").and_then(|n| n.strip_suffix(".md")).unwrap();
        assert!(stamp.len() == 15 && stamp.as_bytes()[8] == b'-' && stamp.replace('-', "").bytes().all(|b| b.is_ascii_digit()), "{n}");
        let t = local_time("%Y-%m-%d %H:%M");
        assert_eq!((t.len(), &t[4..5], &t[10..11]), (16, "-", " "), "{t}");
    }

    /// A fresh temp folder per test (removed on drop).
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("crud-history-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(dir: &Path, id: &str, lines: &[String], age_secs: u64) -> PathBuf {
        let p = dir.join(format!("{id}.jsonl"));
        let mut f = File::create(&p).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        f.set_modified(SystemTime::now() - Duration::from_secs(age_secs)).unwrap();
        p
    }

    // Raw lines in 2.1.345's key order (json! would sort the keys): entries lead with
    // parentUuid, metadata with its type.
    fn user(content: Value) -> String {
        user_with(content, "")
    }
    fn user_with(content: Value, extra: &str) -> String {
        let extra = if extra.is_empty() { String::new() } else { format!(",{extra}") };
        format!(r#"{{"parentUuid":null,"isSidechain":false,"promptId":"p","type":"user","message":{{"role":"user","content":{content}}}{extra},"uuid":"u","sessionId":"s"}}"#)
    }
    fn assistant(parts: Value) -> String {
        format!(
            r#"{{"parentUuid":"u","isSidechain":false,"message":{{"model":"m","id":"msg_1","type":"message","role":"assistant","content":{parts}}},"requestId":"r","type":"assistant","uuid":"a","sessionId":"s"}}"#
        )
    }
    fn assistant_error(text: &str) -> String {
        format!(
            r#"{{"parentUuid":"u","isSidechain":false,"message":{{"role":"assistant","content":[{{"type":"text","text":{}}}]}},"type":"assistant","isApiErrorMessage":true,"uuid":"e"}}"#,
            json!(text)
        )
    }
    fn meta(ty: &str, k: &str, val: &str) -> String {
        format!(r#"{{"type":"{ty}","{k}":{},"sessionId":"s"}}"#, json!(val))
    }
    fn system(subtype: &str, content: &str) -> String {
        format!(r#"{{"parentUuid":"u","isSidechain":false,"type":"system","subtype":"{subtype}","content":{},"uuid":"y"}}"#, json!(content))
    }
    fn queued(prompt: Value) -> String {
        format!(
            r#"{{"parentUuid":"u","isSidechain":false,"attachment":{{"type":"queued_command","prompt":{prompt},"source_uuid":"x","commandMode":"prompt","humanTurn":true}},"type":"attachment","uuid":"q"}}"#
        )
    }

    #[test]
    fn a_rewound_transcript_shows_only_the_live_branch() {
        let dir = std::env::temp_dir().join(format!("crud-rewind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let u = |id: &str, parent: &str, text: &str| {
            json!({"parentUuid": if parent.is_empty() { Value::Null } else { json!(parent) }, "isSidechain": false, "type": "user", "message": {"role": "user", "content": text}, "uuid": id})
                .to_string()
        };
        let a = |id: &str, parent: &str, text: &str| {
            json!({"parentUuid": parent, "isSidechain": false, "type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}, "uuid": id}).to_string()
        };
        let lines = [
            u("u1", "", "first"),
            a("a1", "u1", "one"),
            u("u2", "a1", "second"),
            a("a2", "u2", "two"),
            r#"{"type":"last-prompt","lastPrompt":"second","leafUuid":"a1","explicit":true,"rewound":true,"cutUuid":"u2","sessionId":"s"}"#.to_string(),
            u("u3", "a1", "third, after the rewind"),
            a("a3", "u3", "three"),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let texts: Vec<String> = load(&path).iter().map(|b| b.text.clone()).collect();
        assert_eq!(texts, ["first", "one", "third, after the rewind", "three"]);
        let blocks = load(&path);
        assert_eq!(blocks[0].uuid.as_deref(), Some("u1"));
        assert_eq!(blocks[1].uuid, None);
        // Rewound and nothing after: it ends where the rewind went back to.
        std::fs::write(&path, lines[..5].join("\n") + "\n").unwrap();
        assert_eq!(load(&path).iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["first", "one"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_is_newest_first_labelled_by_name_then_prompt() {
        let t = Tmp::new("list");
        let d = &t.0;
        write(d, "old", &[user(json!("first old prompt\nsecond line")), assistant(json!([{"type": "text", "text": "hi"}]))], 300);
        write(
            d,
            "new",
            &[
                meta("ai-title", "aiTitle", "Generated"),
                user(json!("<local-command-caveat>Caveat</local-command-caveat>")),
                user_with(json!("<task-notification>x</task-notification>"), r#""origin":{"kind":"task-notification"}"#),
                user(json!("<command-name>/model</command-name><command-args>opus</command-args>")),
                user(json!("the real one")),
            ],
            100,
        );
        write(d, "titled", &[user(json!("typed")), meta("custom-title", "customTitle", "Old title"), meta("custom-title", "customTitle", "Engine title")], 200);
        write(d, "empty", &[meta("ai-title", "aiTitle", "No prompt here"), user_with(json!("meta"), r#""isMeta":true"#)], 50);
        set_name_in(d, "old", "My name").unwrap();
        set_name_in(d, "titled", "Loses to the engine's").unwrap();

        let l = list_dir(d, 10);
        let ids: Vec<&str> = l.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["new", "titled", "old"], "newest first; no-prompt sessions skipped");
        assert_eq!(l[0].label, "the real one");
        assert_eq!(l[0].name, None);
        assert_eq!(l[1].label, "Engine title", "the engine's own title wins, the last one");
        assert_eq!(l[2].label, "My name");
        assert_eq!(l[2].messages, 2);
        assert_eq!(list_dir(d, 2).len(), 2);
    }

    #[test]
    fn a_prompt_with_only_an_image_or_typed_mid_turn_still_labels() {
        let t = Tmp::new("label-kinds");
        let d = &t.0;
        write(d, "img", &[user(json!([{"type": "image", "source": {}}]))], 10);
        write(d, "queued", &[user(json!([{"type": "tool_result", "tool_use_id": "t", "content": "x"}])), queued(json!("typed while busy"))], 20);
        let l = list_dir(d, 10);
        assert_eq!(l[0].label, "[image]");
        assert_eq!(l[1].label, "typed while busy");
    }

    #[test]
    fn listing_reads_only_what_was_appended() {
        let t = Tmp::new("incremental");
        let d = &t.0;
        let p = write(d, "s", &[user(json!("hello"))], 60);
        assert_eq!(list_dir(d, 5)[0].messages, 1);
        // A half-written line isn't counted until it's whole.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        write!(f, "{}", assistant(json!([{"type": "text", "text": "a"}]))).unwrap();
        assert_eq!(list_dir(d, 5)[0].messages, 1);
        writeln!(f).unwrap();
        writeln!(f, "{}", meta("custom-title", "customTitle", "Renamed")).unwrap();
        drop(f);
        let l = list_dir(d, 5);
        assert_eq!(l[0].messages, 2);
        assert_eq!(l[0].label, "Renamed");
        assert_eq!(l[0].name.as_deref(), Some("Renamed"));
    }

    #[test]
    fn listing_survives_reordered_keys() {
        // If an engine version reorders keys (here: sorted, as json! does), small lines are
        // still recognised by a full look.
        let t = Tmp::new("reordered");
        let lines = [
            json!({"type": "user", "isSidechain": false, "message": {"role": "user", "content": "prompt"}, "parentUuid": null}).to_string(),
            json!({"type": "assistant", "isSidechain": false, "message": {"role": "assistant", "content": []}}).to_string(),
            json!({"aiTitle": "Gen", "sessionId": "s", "type": "ai-title"}).to_string(),
            json!({"customTitle": "Named", "sessionId": "s", "type": "custom-title"}).to_string(),
        ];
        write(&t.0, "s", &lines, 0);
        let l = list_dir(&t.0, 5);
        assert_eq!((l[0].label.as_str(), l[0].messages), ("Named", 2));
    }

    #[test]
    fn classify_ignores_lookalikes_inside_strings() {
        // A prompt quoting the marker is still one user entry; metadata is never an entry.
        assert_eq!(classify(user(json!("look: \"type\":\"assistant\"")).as_bytes()), Line::User);
        assert_eq!(classify(meta("api-request", "id", "\"type\":\"user\"").as_bytes()), Line::Meta(b"api-request"));
        assert_eq!(classify(assistant(json!([])).as_bytes()), Line::Assistant);
        assert_eq!(classify(queued(json!("x")).as_bytes()), Line::Queued);
    }

    #[test]
    fn load_rebuilds_what_the_session_showed() {
        let t = Tmp::new("load");
        let lines = [
            meta("api-request", "id", "x"),
            user(json!("do the thing")),
            assistant(json!([{"type": "thinking", "thinking": "", "signature": "s"}])),
            assistant(json!([{"type": "thinking", "thinking": "hmm"}])),
            assistant(json!([{"type": "text", "text": "Sure."}])),
            assistant(json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}])),
            assistant(json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}])),
            user(json!([{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "a"}, {"type": "image"}], "is_error": false}])),
            assistant(json!([{"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "/nonexistent/x", "old_string": "a", "new_string": "b"}}])),
            user(json!([{"type": "tool_result", "tool_use_id": "t2", "content": "denied", "is_error": true}, {"type": "text", "text": "[Request interrupted by user for tool use]"}])),
            user(json!("[Request interrupted by user]")),
            system("compact_boundary", "Conversation compacted"),
            user_with(json!("This session is being continued… (summary)"), r#""isCompactSummary":true,"isVisibleInTranscriptOnly":true"#),
            user_with(json!("<system-reminder>r</system-reminder>"), r#""isMeta":true"#),
            user(json!("<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>")),
            system("local_command", "<local-command-stdout>\u{1b}[1mSet model to opus\u{1b}[22m</local-command-stdout>"),
            system("local_command", "<command-name>cost</command-name><command-args></command-args>"),
            user(json!("<bash-input>pwd</bash-input>")),
            user(json!("<bash-stdout>/tmp</bash-stdout><bash-stderr></bash-stderr>")),
            user(json!("subagent prompt")).replace(r#""isSidechain":false"#, r#""isSidechain":true"#),
            assistant_error("API Error: overloaded"),
            queued(json!([{"type": "text", "text": "and this"}, {"type": "image"}])),
            user_with(json!("<task-notification>done</task-notification>"), r#""origin":{"kind":"task-notification"}"#),
            user(json!("<div>pasted html is a prompt</div>")),
        ];
        let p = write(&t.0, "s", &lines, 0);
        let b = load(&p);
        let got: Vec<(Kind, &str)> = b.iter().map(|b| (b.kind, b.text.as_str())).collect();
        assert_eq!(
            got,
            [
                (Kind::User, "do the thing"),
                (Kind::Thinking, "hmm"),
                (Kind::Assistant, "Sure."),
                (Kind::Tool, "Bash"),
                (Kind::Result, "a\n[image]"),
                (Kind::Tool, "Edit"),
                (Kind::Result, "denied"),
                (Kind::Sys, "⎿ interrupted"),
                (Kind::Sys, "⎿ interrupted"),
                (Kind::Sys, "↯ context compacted"),
                (Kind::User, "/model opus"),
                (Kind::Sys, "Set model to opus"),
                (Kind::User, "/cost"),
                (Kind::Tool, "Bash"),
                (Kind::Result, "/tmp"),
                (Kind::Error, "API Error: overloaded"),
                (Kind::User, "and this  [1 image]"),
                (Kind::User, "<div>pasted html is a prompt</div>"),
            ]
        );
        assert_eq!(b[3].input.as_ref().unwrap()["command"], "ls");
        assert_eq!((b[4].tool.as_deref(), b[4].tool_use_id.as_deref(), b[4].is_error), (Some("Bash"), Some("t1"), false));
        assert_eq!((b[6].tool.as_deref(), b[6].is_error), (Some("Edit"), true));
        assert_eq!(b[13].input.as_ref().unwrap()["command"], "pwd");
        assert_eq!(b[14].tool.as_deref(), Some("Bash"));
        assert!(b.iter().all(|b| b.parent.is_none() && !b.queued));
    }

    #[test]
    fn a_queued_prompt_recorded_twice_shows_once() {
        let t = Tmp::new("queued-dup");
        let p = write(&t.0, "s", &[user(json!("first")), queued(json!("next")), user(json!("next"))], 0);
        let texts: Vec<String> = load(&p).into_iter().map(|b| b.text).collect();
        assert_eq!(texts, ["first", "next"]);
    }

    #[test]
    fn names_replace_their_line_and_empty_removes() {
        let t = Tmp::new("names");
        let d = &t.0;
        set_name_in(d, "a", "one").unwrap();
        set_name_in(d, "b", "two\nlines").unwrap();
        set_name_in(d, "a", "uno").unwrap();
        assert_eq!(std::fs::read_to_string(d.join(NAMES_FILE)).unwrap(), "b two lines\na uno\n");
        set_name_in(d, "b", "  ").unwrap();
        assert_eq!(std::fs::read_to_string(d.join(NAMES_FILE)).unwrap(), "a uno\n");
        assert_eq!(read_names(d).get("a").map(String::as_str), Some("uno"));
        let acct = Account { name: "work".into(), config_dir: Some(d.clone()), work: true };
        let cwd = Path::new("/x/y");
        std::fs::create_dir_all(acct.projects_dir(cwd)).unwrap();
        set_name(&acct, cwd, "s", "per account").unwrap();
        assert!(std::fs::read_to_string(d.join("projects/-x-y").join(NAMES_FILE)).unwrap().contains("s per account"));
    }

    #[test]
    fn export_fences_tools_and_results() {
        let mut tool = Block::new(Kind::Tool, "Bash");
        tool.tool = Some("Bash".into());
        tool.input = Some(json!({"command": "ls"}));
        let blocks = [Block::new(Kind::User, "hi"), Block::new(Kind::Assistant, "hello"), tool, Block::new(Kind::Result, "has ``` inside"), Block::new(Kind::Sys, ""), Block::new(Kind::Error, "oops")];
        let md = export_markdown_with(&blocks, "opus", "abc");
        assert!(md.starts_with("# Conversation export\n\n- exported: "));
        assert!(md.contains("- model: opus\n- session: abc\n\n## User\n\nhi\n\n## Claude\n\nhello\n\n## Tool\n\n```\n$ ls\n```\n\n## Result\n\n````\nhas ``` inside\n````\n\n## System\n\noops\n"));
        assert_eq!(md.matches("## ").count(), 5, "empty blocks are left out");
        assert!(export_file_name().starts_with("crud-export-") && export_file_name().ends_with(".md"));
    }

    #[test]
    fn helpers() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m ok"), "red ok");
        assert_eq!(one_line("  a\n  b\tc ", 10), "a b c");
        assert_eq!(one_line("abcdefghijk", 5), "abcd…");
        assert_eq!(find(b"hello world", b"o w"), Some(4));
        assert_eq!(find(b"aab", b"ab"), Some(1));
        assert_eq!(find(b"ab", b"abc"), None);
        assert!(is_injected("<system-reminder>x") && !is_injected("<div>x"));
        assert!(is_session_id("af280d3a-d748-4fcf-9b25-7632d1bcd39e"));
        assert!(!is_session_id("af280d3a") && !is_session_id("af280d3a-d748-4fcf-9b25-7632d1bcd39g") && !is_session_id("../../../../etc/passwd-0000000000000"));
    }

    #[test]
    fn a_transcript_read_in_pieces_sees_each_whole_line_once_in_order() {
        let t = Tmp::new("pieces");
        let path = t.0.join("s.jsonl");
        // Lines of every length (some longer than a piece), and one still being written.
        let lines: Vec<String> = (0..400).map(|i| format!("{i}:{}", "x".repeat((i * 37) % 300))).collect();
        let mut text = lines.join("\n");
        text.push_str("\npartial");
        std::fs::write(&path, &text).unwrap();
        let whole = (text.len() - "partial".len()) as u64;
        let seen = |from: u64, min: u64| {
            let (pieces, end) = in_pieces_of(&path, from, min, 16, |v: &mut Vec<(u64, String)>, at, l| v.push((at, String::from_utf8(l.to_vec()).unwrap())));
            (pieces.len(), pieces.concat(), end)
        };
        for min in [1, 50, 333, 1 << 20] {
            let (n, got, end) = seen(0, min);
            assert!(min > 1000 || n > 1, "{min}: one piece");
            assert_eq!(got.len(), lines.len(), "{min}");
            assert!(got.iter().zip(&lines).all(|(g, l)| g.1.trim_end() == l), "{min}");
            // Each where it starts in the file.
            assert!(got.iter().all(|(at, l)| text.as_bytes()[*at as usize..].starts_with(l.as_bytes())), "{min}");
            assert_eq!(end, whole, "{min}: the line being written is left");
        }
        // From where an earlier read stopped: only what follows.
        let at = lines[..250].iter().map(|l| l.len() as u64 + 1).sum::<u64>();
        let (_, got, _) = seen(at, 64);
        assert_eq!(got.len(), 150);
        assert_eq!((got[0].0, got[0].1.trim_end()), (at, lines[250].as_str()));
    }

    #[test]
    fn a_long_transcripts_end_is_the_end_of_the_whole() {
        let t = Tmp::new("tail");
        let path = t.0.join("s.jsonl");
        let mut lines = Vec::new();
        let mut parent = "null".to_string();
        for i in 0..300 {
            let (u, a) = (format!("u{i}"), format!("a{i}"));
            lines.push(format!(r#"{{"parentUuid":{parent},"type":"user","uuid":"{u}","message":{{"role":"user","content":"prompt {i}"}}}}"#));
            lines.push(format!(r#"{{"parentUuid":"{u}","type":"assistant","uuid":"{a}","message":{{"role":"assistant","content":[{{"type":"text","text":"reply {i}"}},{{"type":"tool_use","id":"t{i}","name":"Bash","input":{{"command":"ls"}}}}]}}}}"#));
            lines.push(format!(r#"{{"type":"api-request","data":"{}"}}"#, "x".repeat(200)));
            parent = format!("\"{a}\"");
        }
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let whole = load(&path);
        assert!(tail_of(&path, 10_000, u64::MAX).is_none(), "a short one is read whole");
        let end = tail_of(&path, 10_000, 0).expect("the end");
        assert!(end.len() > 20 && end.len() < whole.len(), "{} of {}", end.len(), whole.len());
        let same = |a: &Block, b: &Block| a.kind == b.kind && a.text == b.text && a.tool_use_id == b.tool_use_id;
        let shared = end.iter().rev().zip(whole.iter().rev()).take_while(|(a, b)| same(a, b)).count();
        assert!(shared >= end.len() - 1, "all but a cut first line: {shared} of {}", end.len());
    }

    #[test]
    fn part_of_a_rewound_transcript_still_shows_only_its_live_branch() {
        // u2 was rewound away; u3 follows u1's reply. Read from u1's reply on, u1 isn't there.
        let mut parents = HashMap::new();
        parents.insert("a1".to_string(), Some("u1".to_string()));
        parents.insert("u2".to_string(), Some("a1".to_string()));
        parents.insert("u3".to_string(), Some("a1".to_string()));
        assert_eq!(live_branch(&parents, "u3", false), None, "the whole was read: a broken chain shows everything");
        let on = live_branch(&parents, "u3", true).unwrap();
        assert!(on.contains("u3") && on.contains("a1") && !on.contains("u2"));
    }

    #[test]
    fn a_transcripts_pictures_stay_in_it_and_are_found_where_they_are() {
        let t = Tmp::new("pics");
        let path = t.0.join("s.jsonl");
        let b64 = |s: &str| crate::ui::base64_of(s.as_bytes());
        let img = |s: &str| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64(s)}});
        let lines = [
            json!({"parentUuid": null, "type": "user", "uuid": "u1", "message": {"role": "user", "content": [{"type": "text", "text": "look"}, img("one")]}}),
            json!({"parentUuid": "u1", "type": "assistant", "uuid": "a1", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "shot", "input": {}}]}}),
            // The structured copy comes first and has a picture of its own: it isn't counted.
            json!({"parentUuid": "a1", "type": "user", "uuid": "u2", "toolUseResult": {"type": "image", "source": {"type": "base64", "data": b64("copy")}}, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "two shots"}, img("two"), img("three")]}]}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| serde_json::to_string(l).unwrap() + "\n").collect::<String>()).unwrap();
        let blocks = load(&path);
        let read = |p: &crate::pics::Pic| match &p.src {
            crate::pics::Src::InFile { path, at, n } => String::from_utf8(picture(path, *at, *n).unwrap()).unwrap(),
            _ => panic!("not left in the transcript"),
        };
        let user = blocks.iter().find(|b| b.kind == Kind::User).unwrap();
        assert_eq!(user.pics.iter().map(read).collect::<Vec<_>>(), ["one"]);
        let res = blocks.iter().find(|b| b.kind == Kind::Result).unwrap();
        assert_eq!(res.text, "two shots\n[image]\n[image]");
        assert_eq!(res.pics.iter().map(read).collect::<Vec<_>>(), ["two", "three"]);
        // The same picture read twice is known the same; others aren't.
        assert_eq!(load(&path).iter().find(|b| b.kind == Kind::Result).unwrap().pics[1].key, res.pics[1].key);
        assert_ne!(res.pics[0].key, res.pics[1].key);
        // Gone from where it was: said, not a crash.
        assert!(picture(&path, 1, 0).is_err() && picture(&path, 0, 5).is_err() && picture(&t.0.join("nope"), 0, 0).is_err());
    }

    #[test]
    fn loading_skips_image_data_signatures_and_tool_result_copies() {
        let line = br#"{"type":"user","toolUseResult":{"file":{"content":"big"}},"message":{"content":[{"type":"tool_result","content":[{"type":"image","source":{"type":"base64","data":"QUJD"}},{"type":"text","text":"ok"}]},{"type":"thinking","thinking":"hm","signature":"sig"},{"type":"tool_use","input":{"source":"kept","signature":"kept"}}]}}"#;
        let v = lean(line).unwrap();
        let full: Value = serde_json::from_slice(line).unwrap();
        assert!(v.get("toolUseResult").is_none() && full.get("toolUseResult").is_some());
        let parts = &v["message"]["content"];
        assert_eq!(parts[0]["content"][0], json!({"type": "image", "source": {"n": 0}}), "the image is still there, without its data");
        assert_eq!(parts[0]["content"][1], full["message"]["content"][0]["content"][1]);
        assert_eq!(parts[1], json!({"type": "thinking", "thinking": "hm"}));
        assert_eq!(parts[2], full["message"]["content"][2], "a tool's own input keeps every field");
        assert!(lean(b"{\"a\":1} trailing").is_none() && lean(b"not json").is_none());
    }
}
