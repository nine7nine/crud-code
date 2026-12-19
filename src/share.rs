//! Files handed from one tab to another (ask_tab's `files`; a file dropped on another computer's
//! tab): read where the asking tab runs, as its sandbox sees them, and put where the other tab
//! can read them. On another computer they go over Crud-Code's own link to its host (a piece at a
//! time, on a thread), into the folder's `.crud-inbox/`, which git leaves alone (it holds its own
//! `.gitignore`). On the same computer a file the other tab sees is named as it is; one its
//! sandbox doesn't see is linked (or copied) into its inbox.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::host::Remote;
use crate::sandbox::Policy;

pub const INBOX: &str = ".crud-inbox";
/// Bytes a message, over a host's link.
const PIECE: usize = 1 << 20;
/// At most this much a time.
pub const MOST: u64 = 1 << 30;
/// At most this many files a time.
pub const MOST_FILES: usize = 50;

/// Where files come from: this computer (as a sandbox sees it, if the tab has one), or a host's
/// tab (as its sandbox sees it there).
pub enum Source {
    Here(Option<Box<Policy>>),
    Away(Arc<Remote>, u64),
}

/// Where they go: a tab here (its folder, and its sandbox), or a host's tab.
pub enum Dest {
    Here(PathBuf, Option<Box<Policy>>),
    Away(Arc<Remote>, u64),
}

/// A file as it arrived: its path there, and its size.
pub struct Put {
    pub path: String,
    pub size: u64,
}

/// What the files are, said to Claude in the tab they went to.
pub fn said(put: &[Put], copied: bool) -> String {
    let mut s = String::from(if copied { "Files sent with it, copied here:" } else { "Files sent with it:" });
    for p in put {
        s.push_str(&format!("\n- {} ({})", p.path, size(p.size)));
    }
    s
}

pub fn size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

/// `path` as a file the tab (its sandbox) may hand over: its real path and size, else why not.
pub fn readable(path: &str, sandbox: Option<&Policy>) -> Result<(PathBuf, u64), String> {
    let p = crate::config::expand(path.trim());
    if !p.is_absolute() {
        return Err(format!("{path}: not an absolute path"));
    }
    let real = std::fs::canonicalize(&p).map_err(|_| format!("{path}: not found"))?;
    // (A sandboxed tab isn't told what's there outside it.)
    if sandbox.is_some_and(|s| !s.sees(&real, &crate::config::home(), crate::sandbox::uid())) {
        return Err(format!("{path}: not found"));
    }
    let m = std::fs::metadata(&real).map_err(|e| format!("{path}: {e}"))?;
    if !m.is_file() {
        return Err(format!("{path}: not a file (send a folder as an archive)"));
    }
    Ok((real, m.len()))
}

/// A file's name, safe to put in an inbox.
fn safe(name: &str) -> Option<&str> {
    let ok = !name.is_empty() && name != "." && name != ".." && name.len() <= 200 && !name.contains(['/', '\0']);
    ok.then_some(name)
}

/// `name` in `dir`'s inbox: the folder made (with its .gitignore) and the file's path.
fn inbox(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = safe(name).ok_or_else(|| format!("{name:?} isn't a file name"))?;
    let at = dir.join(INBOX);
    std::fs::create_dir_all(&at).map_err(|e| format!("can't make {}: {e}", at.display()))?;
    let ignore = at.join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "*\n");
    }
    Ok(at.join(name))
}

/// A piece of file `name` for `dir`'s inbox, at `at` (0 starts it anew): the file's path. The
/// same piece twice (its answer was lost on the way) is written once.
pub fn write(dir: &Path, name: &str, at: u64, data: &[u8]) -> Result<PathBuf, String> {
    let path = inbox(dir, name)?;
    let mut f = if at == 0 { std::fs::File::create(&path) } else { std::fs::OpenOptions::new().write(true).open(&path) }.map_err(|e| format!("can't write {}: {e}", path.display()))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < at {
        return Err(format!("{} is {len} bytes, not {at}: it changed meanwhile", path.display()));
    }
    f.set_len(at).and_then(|_| f.seek(SeekFrom::Start(at))).and_then(|_| f.write_all(data)).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    Ok(path)
}

/// A piece of the file at `path` (as `sandbox` sees it), from `at`: its bytes and whole size.
pub fn read(path: &str, sandbox: Option<&Policy>, at: u64) -> Result<(Vec<u8>, u64), String> {
    let (real, len) = readable(path, sandbox)?;
    // (Past its end: its size alone.)
    if at >= len {
        return Ok((Vec::new(), len));
    }
    let mut f = std::fs::File::open(&real).map_err(|e| format!("{path}: {e}"))?;
    f.seek(SeekFrom::Start(at)).map_err(|e| format!("{path}: {e}"))?;
    let mut buf = Vec::with_capacity(PIECE.min(len.saturating_sub(at) as usize));
    f.take(PIECE as u64).read_to_end(&mut buf).map_err(|e| format!("{path}: {e}"))?;
    Ok((buf, len))
}

/// A host's answer to `get`: a piece of a file its tab `sandbox` sees.
pub fn serve_get(v: &Value, sandbox: Option<&Policy>) -> Value {
    let at = v["at"].as_u64().unwrap_or(0);
    match read(v["path"].as_str().unwrap_or(""), sandbox, at) {
        Ok((data, size)) => json!({"ev": "got", "data": crate::ui::base64_of(&data), "size": size}),
        Err(e) => json!({"ev": "error", "error": e}),
    }
}

/// A host's answer to `put`: a piece written into its tab's folder `dir`.
pub fn serve_put(v: &Value, dir: &Path) -> Value {
    let Some(data) = v["data"].as_str().and_then(|d| crate::pics::from_base64(d.as_bytes())) else { return json!({"ev": "error", "error": "the piece came damaged"}) };
    match write(dir, v["name"].as_str().unwrap_or(""), v["at"].as_u64().unwrap_or(0), &data) {
        Ok(p) => json!({"ev": "put", "path": p}),
        Err(e) => json!({"ev": "error", "error": e}),
    }
}

/// Names for the files in their inbox: as they are, one taken twice numbered.
fn names(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let base = Path::new(p.trim()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let mut name = base.clone();
        let mut n = 2;
        while out.contains(&name) {
            name = match base.rsplit_once('.').filter(|(a, _)| !a.is_empty()) {
                Some((a, b)) => format!("{a} ({n}).{b}"),
                None => format!("{base} ({n})"),
            };
            n += 1;
        }
        out.push(name);
    }
    out
}

/// Hand `paths` over: where each is for the tab it went to, or why not (nothing half-said: the
/// first that fails stops it). Run on a thread: it reads, and may wait on other computers.
pub fn carry(from: &Source, to: &Dest, paths: &[String]) -> Result<Vec<Put>, String> {
    if paths.len() > MOST_FILES {
        return Err(format!("{} files is too many at once (at most {MOST_FILES}): send an archive", paths.len()));
    }
    // What there is to send, checked whole before any of it goes.
    let mut files: Vec<(String, u64)> = Vec::new();
    for p in paths {
        let (path, len) = match from {
            Source::Here(sb) => {
                let (real, len) = readable(p, sb.as_deref())?;
                (real.to_string_lossy().into_owned(), len)
            }
            Source::Away(r, tab) => {
                // (Asked for nothing: its size, and whether it may go.)
                let v = r.ask_steady(json!({"op": "get", "tab": tab, "path": p, "at": u64::MAX}))?;
                (p.trim().to_string(), v["size"].as_u64().unwrap_or(0))
            }
        };
        files.push((path, len));
    }
    let total: u64 = files.iter().map(|f| f.1).sum();
    if total > MOST {
        return Err(format!("{} is too much to send at once (at most {})", size(total), size(MOST)));
    }
    let names = names(paths);
    let mut put = Vec::new();
    for ((path, len), name) in files.iter().zip(&names) {
        // The same computer: as it is, if the tab there sees it.
        if let (Source::Here(_), Dest::Here(dir, sb)) = (from, to) {
            let real = PathBuf::from(path);
            if sb.as_ref().is_none_or(|s| s.sees(&real, &crate::config::home(), crate::sandbox::uid())) {
                put.push(Put { path: path.clone(), size: *len });
                continue;
            }
            let dest = inbox(dir, name)?;
            let _ = std::fs::remove_file(&dest);
            if std::fs::hard_link(&real, &dest).is_err() {
                std::fs::copy(&real, &dest).map_err(|e| format!("can't copy {path}: {e}"))?;
            }
            put.push(Put { path: dest.to_string_lossy().into_owned(), size: *len });
            continue;
        }
        let mut at = 0u64;
        let mut there = String::new();
        loop {
            let piece = match from {
                Source::Here(sb) => read(path, sb.as_deref(), at)?.0,
                Source::Away(r, tab) => {
                    let v = r.ask_steady(json!({"op": "get", "tab": tab, "path": path, "at": at, "wait": 60}))?;
                    v["data"].as_str().and_then(|d| crate::pics::from_base64(d.as_bytes())).ok_or_else(|| format!("{path}: a piece came damaged"))?
                }
            };
            // (A file that grew meanwhile goes as it was when it was looked at.)
            let piece = &piece[..piece.len().min(len.saturating_sub(at) as usize)];
            let first = at == 0;
            if piece.is_empty() && !first {
                break;
            }
            there = match to {
                Dest::Here(dir, _) => write(dir, name, at, piece)?.to_string_lossy().into_owned(),
                Dest::Away(r, tab) => {
                    let v = r.ask_steady(json!({"op": "put", "tab": tab, "name": name, "at": at, "data": crate::ui::base64_of(piece), "wait": 60}))?;
                    v["path"].as_str().unwrap_or("").to_string()
                }
            };
            at += piece.len() as u64;
            if at >= *len {
                break;
            }
        }
        put.push(Put { path: there, size: *len });
    }
    Ok(put)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("crud-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_taken_twice_are_numbered() {
        let v = names(&["/a/log.json".into(), "/b/log.json".into(), "/c/log.json".into(), "/d/README".into(), "/e/README".into()]);
        assert_eq!(v, ["log.json", "log (2).json", "log (3).json", "README", "README (2)"]);
    }

    #[test]
    fn unsafe_names_are_refused() {
        let d = dir("names");
        for bad in ["", ".", "..", "a/b", "x\0y"] {
            assert!(write(&d, bad, 0, b"x").is_err(), "{bad:?}");
        }
        assert!(!d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_goes_into_the_inbox_in_pieces_ignored_by_git() {
        let src = dir("src");
        let dst = dir("dst");
        // Bigger than a piece, so it goes in three.
        let data: Vec<u8> = (0..(PIECE * 2 + 123)).map(|i| (i % 251) as u8).collect();
        std::fs::write(src.join("net.log"), &data).unwrap();
        // A tab whose sandbox doesn't see the source: it's linked or copied into its inbox.
        let mut sb = Policy { kind: crate::sandbox::Kind::Allow, rw: vec![dst.clone()], ro: Vec::new(), hide: vec![src.clone()], gpg: None, home: None, shared: Default::default() };
        let put = carry(&Source::Here(None), &Dest::Here(dst.clone(), Some(Box::new(sb.clone()))), &[src.join("net.log").to_string_lossy().into()]).unwrap();
        assert_eq!(put[0].path, dst.join(INBOX).join("net.log").to_string_lossy());
        assert_eq!(std::fs::read(&put[0].path).unwrap(), data);
        assert_eq!(std::fs::read_to_string(dst.join(INBOX).join(".gitignore")).unwrap(), "*\n");
        // One that sees it: named as it is.
        sb.hide.clear();
        sb.rw.push(src.clone());
        let put = carry(&Source::Here(None), &Dest::Here(dst.clone(), Some(Box::new(sb))), &[src.join("net.log").to_string_lossy().into()]).unwrap();
        assert_eq!(put[0].path, std::fs::canonicalize(src.join("net.log")).unwrap().to_string_lossy());
        // Piece by piece, as over a link.
        let mut at = 0u64;
        let name = "pieces.log";
        while at < data.len() as u64 {
            let (piece, len) = read(&src.join("net.log").to_string_lossy(), None, at).unwrap();
            assert_eq!(len, data.len() as u64);
            write(&dst, name, at, &piece).unwrap();
            at += piece.len() as u64;
        }
        assert_eq!(std::fs::read(dst.join(INBOX).join(name)).unwrap(), data);
        // The last piece again (its answer lost on the way): written once.
        let last = data.len() as u64 - 123;
        write(&dst, name, last, &data[last as usize..]).unwrap();
        assert_eq!(std::fs::read(dst.join(INBOX).join(name)).unwrap(), data);
        // One missing before it: refused.
        assert!(write(&dst, name, data.len() as u64 + 5, b"x").is_err());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn a_sandbox_hides_what_it_doesnt_see_and_folders_and_missing_files_are_refused() {
        let d = dir("seen");
        std::fs::write(d.join("secret"), "x").unwrap();
        let sb = Policy { kind: crate::sandbox::Kind::Hide, rw: Vec::new(), ro: Vec::new(), hide: vec![d.clone()], gpg: None, home: None, shared: Default::default() };
        let p = d.join("secret").to_string_lossy().into_owned();
        assert!(readable(&p, None).is_ok());
        assert_eq!(readable(&p, Some(&sb)).unwrap_err(), format!("{p}: not found"));
        assert!(readable(&d.to_string_lossy(), None).unwrap_err().contains("not a file"));
        assert!(readable(&format!("{p}-not"), None).unwrap_err().contains("not found"));
        assert!(readable("relative/path", None).unwrap_err().contains("absolute"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
