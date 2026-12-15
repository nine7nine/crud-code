//! Full-text search of past conversations, every account's, for the Sessions page: what was typed
//! and what Claude wrote back (not tool output, which is most of a transcript's size), held in
//! memory once read. Transcripts only grow, so a later search reads only what was added since.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::config::Account;
use crate::history::{self, Line};

/// One transcript, as far as it has been read.
#[derive(Default)]
struct Doc {
    /// Bytes read (whole lines only).
    read: u64,
    modified: Option<SystemTime>,
    cwd: Option<PathBuf>,
    title: Option<String>,
    first_prompt: Option<String>,
    /// Each message's text (prompts typed, Claude's replies), and all of it lowercased.
    texts: Vec<String>,
    lower: String,
}

/// Every transcript read so far, by path.
#[derive(Default)]
pub struct Index {
    docs: HashMap<PathBuf, Doc>,
}

/// A conversation that has the words.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Found {
    /// Index into the accounts searched.
    pub account: usize,
    pub id: String,
    pub cwd: PathBuf,
    /// Its name, else its first prompt (one line).
    pub label: String,
    pub modified: SystemTime,
    /// A line from the first message with the words, and where the first word is in it (bytes).
    pub snippet: String,
    pub at: (usize, usize),
    /// Messages that have every word.
    pub hits: usize,
}

impl Index {
    /// Every account's session transcripts (`projects/<folder>/<id>.jsonl`; not subagents').
    fn files(accounts: &[Account]) -> Vec<(usize, PathBuf)> {
        let mut out = Vec::new();
        for (i, a) in accounts.iter().enumerate() {
            let Ok(dirs) = std::fs::read_dir(a.dir().join("projects")) else { continue };
            for d in dirs.flatten() {
                let Ok(files) = std::fs::read_dir(d.path()) else { continue };
                for f in files.flatten() {
                    let p = f.path();
                    if p.extension().is_some_and(|e| e == "jsonl") && f.file_type().is_ok_and(|t| t.is_file()) {
                        out.push((i, p));
                    }
                }
            }
        }
        out
    }

    /// Read what's new in `path` (all of it, if it was replaced).
    fn update(&mut self, path: &Path) {
        let meta = std::fs::metadata(path).ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = meta.and_then(|m| m.modified().ok());
        let d = self.docs.entry(path.to_path_buf()).or_default();
        if d.read > len || d.modified > modified {
            *d = Doc::default();
        }
        if d.read == len {
            return;
        }
        d.modified = modified;
        let Ok(f) = File::open(path) else { return };
        let mut r = BufReader::with_capacity(1 << 20, f);
        if r.seek(SeekFrom::Start(d.read)).is_err() {
            return;
        }
        let mut line = Vec::new();
        loop {
            line.clear();
            match r.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // A line still being written: leave it for next time.
                    if line.last() != Some(&b'\n') {
                        break;
                    }
                    d.read += n as u64;
                    read_line(d, &line);
                }
            }
        }
    }

    /// Sessions with every word of `query` (any case) in their name, prompts and replies: those
    /// whose name has them all first, then the rest, each newest first. Reads what's new first.
    /// An empty query just reads.
    pub fn search(&mut self, accounts: &[Account], query: &str, max: usize) -> Vec<Found> {
        let files = Self::files(accounts);
        for (_, p) in &files {
            self.update(p);
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut names: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
        let mut out = Vec::new();
        for (account, path) in files {
            let Some(d) = self.docs.get(&path) else { continue };
            if d.texts.is_empty() {
                continue;
            }
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
            let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
            let named = d.title.clone().or_else(|| names.entry(dir.clone()).or_insert_with(|| history::read_names(&dir)).get(&id).cloned());
            let name = named.as_deref().unwrap_or("").to_lowercase();
            if !words.iter().all(|w| d.lower.contains(w.as_str()) || name.contains(w.as_str())) {
                continue;
            }
            let by_name = words.iter().all(|w| name.contains(w.as_str()));
            let label = named.or_else(|| d.first_prompt.clone()).unwrap_or_else(|| "(no prompt)".into());
            let all: Vec<&String> = d.texts.iter().filter(|t| words.iter().all(|w| t.to_lowercase().contains(w.as_str()))).collect();
            // The snippet: from a message with every word if there is one, else the first word's.
            let first = &words[0];
            let msg = all.first().copied().or_else(|| d.texts.iter().find(|t| t.to_lowercase().contains(first.as_str())));
            let (snippet, at) = msg.map(|m| snippet(m, first)).unwrap_or_default();
            out.push((
                by_name,
                Found {
                    account,
                    id,
                    cwd: d.cwd.clone().unwrap_or_default(),
                    label: history::one_line(&label, 200),
                    modified: d.modified.unwrap_or(SystemTime::UNIX_EPOCH),
                    snippet,
                    at,
                    hits: all.len(),
                },
            ));
        }
        out.sort_by(|(an, a), (bn, b)| bn.cmp(an).then_with(|| b.modified.cmp(&a.modified)).then_with(|| a.id.cmp(&b.id)));
        out.into_iter().take(max).map(|(_, f)| f).collect()
    }
}

/// Take what a transcript line adds: a prompt typed, a reply's text, a name, the folder.
fn read_line(d: &mut Doc, line: &[u8]) {
    let parse = || serde_json::from_slice::<Value>(line).ok();
    let side = || history::find(&line[..line.len().min(512)], b"\"isSidechain\":true").is_some();
    let text = match history::classify(line) {
        Line::Meta(b"custom-title") => {
            if let Some(t) = parse().and_then(|v| v.get("customTitle").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from)) {
                d.title = Some(t);
            }
            return;
        }
        // Tool results are most of a transcript, and not the conversation.
        Line::User if side() || history::find(line, b"\"tool_result\"").is_some() => return,
        Line::User => parse().and_then(|v| {
            if d.cwd.is_none() {
                d.cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
            }
            history::prompt_of(&v)
        }),
        Line::Queued => parse().and_then(|v| history::queued_prompt(&v)),
        Line::Assistant if side() => return,
        Line::Assistant => parse().and_then(|v| {
            if d.cwd.is_none() {
                d.cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
            }
            let parts = v["message"]["content"].as_array()?;
            let t: Vec<&str> = parts.iter().filter(|p| history::part_type(p) == "text").filter_map(|p| p.get("text").and_then(Value::as_str)).collect();
            (!t.is_empty()).then(|| t.join("\n"))
        }),
        Line::Meta(_) | Line::Other => return,
    };
    let Some(t) = text.filter(|t| !t.trim().is_empty()) else { return };
    if d.first_prompt.is_none() && !matches!(history::classify(line), Line::Assistant) {
        d.first_prompt = Some(t.clone());
    }
    d.lower.push_str(&t.to_lowercase());
    d.lower.push('\n');
    d.texts.push(t);
}

/// About a line's worth of `m` around the first `word` (lowercase), on one line; and where the
/// word is in it.
fn snippet(m: &str, word: &str) -> (String, (usize, usize)) {
    let lower = m.to_lowercase();
    // Lowercasing can change a text's length; then the snippet is shown lowercased.
    let src = if lower.len() == m.len() { m } else { lower.as_str() };
    let Some(pos) = lower.find(word) else { return (history::one_line(m, 160), (0, 0)) };
    let end_w = pos + word.len();
    let back = |mut i: usize| {
        while !src.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let start = back(pos.saturating_sub(60));
    let end = back((end_w + 140).min(src.len()));
    let before = flat(&src[start..pos]);
    let found = flat(&src[pos..end_w]);
    let after = flat(&src[end_w..end]);
    let lead = if start > 0 { "…" } else { "" };
    let tail = if end < src.len() { "…" } else { "" };
    let s = format!("{lead}{before}{found}{after}{tail}");
    let a = lead.len() + before.len();
    (s, (a, a + found.len()))
}

/// Runs of whitespace as one space (an end's too, so what's around a word stays apart).
fn flat(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if c.is_whitespace() {
            gap = true;
        } else {
            if gap {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
    }
    if gap {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn prompts_and_replies_are_found_not_tool_output() {
        let home = std::env::temp_dir().join(format!("crud-search-{}", std::process::id()));
        let dir = home.join("projects").join("-p-site");
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            r#"{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"Why does the cache   expire early?"},"uuid":"u1","cwd":"/p/site","sessionId":"s1"}"#,
            r#"{"parentUuid":"u1","isSidechain":false,"message":{"role":"assistant","content":[{"type":"text","text":"The TTL is read from CACHE_TTL in seconds."},{"type":"tool_use","name":"Read","input":{}}]},"type":"assistant","uuid":"a1","cwd":"/p/site"}"#,
            r#"{"parentUuid":"a1","isSidechain":false,"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"secret zebra in a file"}]},"uuid":"t1","cwd":"/p/site"}"#,
            r#"{"type":"custom-title","customTitle":"cache hunt","sessionId":"s1"}"#,
        ];
        std::fs::write(dir.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();
        std::fs::write(
            dir.join("s2.jsonl"),
            r#"{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"Make the logo bigger"},"uuid":"v1","cwd":"/p/site"}"#.to_string() + "\n",
        )
        .unwrap();
        let acc = [Account { name: "side".into(), config_dir: Some(home.clone()), work: false }];
        let mut ix = Index::default();
        let f = ix.search(&acc, "TTL seconds", 10);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].id.as_str(), f[0].label.as_str(), f[0].cwd.as_path(), f[0].hits), ("s1", "cache hunt", Path::new("/p/site"), 1));
        assert_eq!(&f[0].snippet[f[0].at.0..f[0].at.1], "TTL");
        assert!(ix.search(&acc, "zebra", 10).is_empty(), "tool output isn't searched");
        assert_eq!(ix.search(&acc, "cache EXPIRE", 10)[0].snippet, "Why does the cache expire early?", "any case; whitespace as one");
        assert!(ix.search(&acc, "", 10).is_empty());
        // Appended later: only the new part is read, and found.
        let mut fh = std::fs::OpenOptions::new().append(true).open(dir.join("s2.jsonl")).unwrap();
        writeln!(fh, r#"{{"parentUuid":"v1","isSidechain":false,"message":{{"role":"assistant","content":[{{"type":"text","text":"Done: the logo is 64px now."}}]}},"type":"assistant","uuid":"b1"}}"#)
            .unwrap();
        let f = ix.search(&acc, "logo", 10);
        assert_eq!(f.iter().map(|f| (f.id.as_str(), f.hits)).collect::<Vec<_>>(), [("s2", 2)]);
        // Its name counts: one named with the words is found by them (words from both its name
        // and its messages too), and comes before a newer one that only says them.
        std::fs::write(
            dir.join("s3.jsonl"),
            r#"{"parentUuid":null,"isSidechain":false,"type":"user","message":{"role":"user","content":"Back on the hunt for that bug"},"uuid":"w1","cwd":"/p/site"}"#.to_string() + "\n",
        )
        .unwrap();
        let mut ids = |q: &str| ix.search(&acc, q, 10).into_iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(ids("hunt"), ["s1", "s3"]);
        assert_eq!(ids("hunt TTL"), ["s1"]);
        assert!(ids("cache hunt bug").is_empty());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_snippet_centres_on_the_word() {
        let long = format!("{} needle {}", "a ".repeat(100), "b ".repeat(100));
        let (s, at) = snippet(&long, "needle");
        assert!(s.starts_with('…') && s.ends_with('…'));
        assert_eq!(&s[at.0..at.1], "needle");
        let (s, at) = snippet("Straße needle", "needle");
        assert_eq!(&s[at.0..at.1], "needle");
    }
}
