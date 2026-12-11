//! Links in the conversation's text: web addresses, and file paths (`src/main.rs:42`) that turn
//! out to exist. Found in a drawn row's plain text, by column, so a click or the mouse over one
//! knows what it's on.

use std::path::{Path, PathBuf};

use crate::grid::char_width;

/// What a span of a row points at.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Url(String),
    /// A file or folder (made absolute), and the line it named, if any.
    File(PathBuf, Option<u32>),
}

impl Target {
    /// What to hand the desktop to open.
    pub fn open_arg(&self) -> String {
        match self {
            Target::Url(u) => u.clone(),
            Target::File(p, _) => p.to_string_lossy().into_owned(),
        }
    }
}

/// A candidate in a row: columns [c0, c1) and what it might be.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub c0: i32,
    pub c1: i32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Url(String),
    /// A path as written, and a `:line` after it.
    Path(String, Option<u32>),
}

const SCHEMES: [&str; 3] = ["https://", "http://", "mailto:"];

/// The links and would-be paths in `text`, left to right.
pub fn spans(text: &str) -> Vec<Span> {
    let chars: Vec<char> = text.chars().collect();
    let mut col = Vec::with_capacity(chars.len() + 1);
    let mut x = 0;
    for c in &chars {
        col.push(x);
        x += char_width(*c);
    }
    col.push(x);
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        // A web address: from its scheme to the first character that can't be in one.
        if let Some(s) = SCHEMES.iter().find(|s| starts_with(&chars[i..], s))
            && (i == 0 || !chars[i - 1].is_alphanumeric())
        {
            let mut j = i + s.chars().count();
            while j < chars.len() && !chars[j].is_whitespace() && !matches!(chars[j], '<' | '>' | '"' | '\'' | '`' | '│') {
                j += 1;
            }
            let j = trim_url_end(&chars, i, j);
            if j > i + s.chars().count() {
                out.push(Span { c0: col[i], c1: col[j], kind: Kind::Url(chars[i..j].iter().collect()) });
            }
            i = j.max(i + 1);
            continue;
        }
        if is_path_char(chars[i]) && (i == 0 || !is_path_char(chars[i - 1])) {
            let mut j = i;
            while j < chars.len() && is_path_char(chars[j]) {
                j += 1;
            }
            if let Some((end, path, line)) = path_token(&chars[i..j]) {
                out.push(Span { c0: col[i], c1: col[i + end], kind: Kind::Path(path, line) });
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

fn starts_with(s: &[char], p: &str) -> bool {
    let mut it = s.iter();
    p.chars().all(|c| it.next() == Some(&c))
}

/// Where a web address really ends: not on sentence punctuation, nor on a bracket it didn't open.
fn trim_url_end(chars: &[char], start: usize, mut end: usize) -> usize {
    loop {
        let Some(&c) = chars[start..end].last() else { return end };
        let unbalanced = |open: char, close: char| {
            let s = &chars[start..end];
            c == close && s.iter().filter(|x| **x == open).count() < s.iter().filter(|x| **x == close).count()
        };
        if matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_') || unbalanced('(', ')') || unbalanced('[', ']') || unbalanced('{', '}') {
            end -= 1;
        } else {
            return end;
        }
    }
}

fn is_path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~' | ':' | '+' | '@')
}

/// A run of path characters that could be a file: (its length used, the path, a line number).
fn path_token(t: &[char]) -> Option<(usize, String, Option<u32>)> {
    let mut s: String = t.iter().collect();
    // Sentence punctuation after it isn't part of it.
    while s.ends_with(['.', ':']) {
        s.pop();
    }
    let mut used = s.chars().count();
    // file:12 or file:12:3
    let mut line = None;
    let mut parts = s.splitn(3, ':');
    let head = parts.next().unwrap_or("").to_string();
    if let Some(n) = parts.next() {
        line = n.parse::<u32>().ok();
        if line.is_none() {
            return None;
        }
    }
    if parts.next().is_some_and(|c| c.parse::<u32>().is_err()) {
        return None;
    }
    if line.is_some() && used > 0 {
        // The whole of file:12[:3] is the link.
    } else {
        used = head.chars().count();
    }
    // A path has a slash, or a name with an extension; not a bare word or a version number.
    let has_slash = head.contains('/');
    let ext = head.rsplit_once('.').map(|(a, e)| (a, e));
    let has_ext = ext.is_some_and(|(a, e)| !a.is_empty() && !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()) && e.chars().any(|c| c.is_ascii_alphabetic()));
    if head.contains("://") || head.chars().all(|c| !c.is_alphanumeric()) || !(has_slash || has_ext) {
        return None;
    }
    Some((used, head, line))
}

/// A written path, if it names something that exists: absolute, `~/`, or under `cwd`.
pub fn resolve(path: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let p = if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        cwd.join(path.strip_prefix("./").unwrap_or(path))
    };
    p.exists().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(t: &str) -> Vec<(i32, i32, Kind)> {
        spans(t).into_iter().map(|s| (s.c0, s.c1, s.kind)).collect()
    }

    #[test]
    fn web_addresses_end_where_the_sentence_resumes() {
        let url = |s: &str| Kind::Url(s.into());
        assert_eq!(kinds("see https://example.com/a?b=1."), [(4, 29, url("https://example.com/a?b=1"))]);
        assert_eq!(kinds("(https://en.wikipedia.org/wiki/Rust_(language))"), [(1, 46, url("https://en.wikipedia.org/wiki/Rust_(language)"))]);
        assert_eq!(kinds("docs (https://docs.rs/x), then"), [(6, 23, url("https://docs.rs/x"))]);
        assert_eq!(kinds("<http://a.b/c>"), [(1, 13, url("http://a.b/c"))]);
        assert_eq!(kinds("xhttps://nope.com"), []);
        assert_eq!(kinds("http:// alone"), []);
    }

    #[test]
    fn paths_need_a_slash_or_an_extension() {
        let path = |s: &str, l: Option<u32>| Kind::Path(s.into(), l);
        assert_eq!(kinds("● Edit(src/cache.rs)"), [(7, 19, path("src/cache.rs", None))]);
        assert_eq!(kinds("at src/main.rs:42: here"), [(3, 17, path("src/main.rs", Some(42)))]);
        assert_eq!(kinds("main.rs:7:3"), [(0, 11, path("main.rs", Some(7)))]);
        assert_eq!(kinds("Cargo.toml."), [(0, 10, path("Cargo.toml", None))]);
        assert_eq!(kinds("~/notes/todo.md"), [(0, 15, path("~/notes/todo.md", None))]);
        // Words, versions and sentences aren't paths.
        assert_eq!(kinds("version 1.2.3 is out. Done."), []);
        assert_eq!(kinds("plain words only"), []);
        assert_eq!(kinds("a ratio of 3:4"), []);
    }

    #[test]
    fn only_existing_paths_resolve() {
        let d = std::env::temp_dir().join(format!("crud-links-{}", std::process::id()));
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.rs"), "").unwrap();
        assert_eq!(resolve("src/a.rs", &d, Path::new("/nonexistent")), Some(d.join("src/a.rs")));
        assert_eq!(resolve("./src/a.rs", &d, Path::new("/nonexistent")), Some(d.join("src/a.rs")));
        assert_eq!(resolve("src/b.rs", &d, Path::new("/nonexistent")), None);
        assert_eq!(resolve("~/src/a.rs", Path::new("/"), &d), Some(d.join("src/a.rs")));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
