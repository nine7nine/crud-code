//! Worktree tabs: a tab whose Claude works in a git worktree of the folder's repository
//! (`claude --worktree <name>` makes it: `<repo>/.claude/worktrees/<name>`, on branch
//! `worktree-<name>`), so the folder itself is left alone. Here: finding them, saying how far
//! they've gone from where they started, and removing them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A worktree a tab works in.
#[derive(Clone, Debug, PartialEq)]
pub struct Worktree {
    /// The repository's own folder (its main worktree).
    pub top: PathBuf,
    pub name: String,
    pub path: PathBuf,
    pub branch: String,
    /// The branch it was made from (what ahead/behind count against).
    pub base: String,
    /// This tab made it: closing the tab removes it, if nothing was done in it.
    pub created: bool,
}

/// How a worktree stands.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// Uncommitted changes (untracked files count).
    pub dirty: bool,
    pub ahead: u32,
    pub behind: u32,
}

/// `git <args>` in `dir`: its output (trimmed), if it worked.
pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `git <args>` in `dir`; Err: what git said.
fn git_do(dir: &Path, args: &[&str]) -> Result<(), String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
}

/// The repository's own folder, from anywhere in it (or in one of its worktrees).
pub fn main_top(cwd: &Path) -> Option<PathBuf> {
    let list = git(cwd, &["worktree", "list", "--porcelain"])?;
    list.lines().find_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from)
}

pub fn path_for(top: &Path, name: &str) -> PathBuf {
    top.join(".claude").join("worktrees").join(name)
}

/// A name Claude Code takes for a worktree (and git for a branch).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with(['.', '-']) && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A name for a worktree nobody named: wt-<4 hex>, not yet taken.
pub fn fresh_name(top: &Path) -> String {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (0..64u32).map(|i| format!("wt-{:04x}", (seed.wrapping_add(i.wrapping_mul(7919))) & 0xffff)).find(|n| !path_for(top, n).exists()).unwrap_or_else(|| "wt".into())
}

/// The branch checked out in `dir` ("HEAD" if detached).
pub fn branch(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// The worktree `cwd` is, if it's one of Claude Code's (`<repo>/.claude/worktrees/<name>`).
pub fn detect(cwd: &Path) -> Option<Worktree> {
    let name = cwd.file_name()?.to_str()?.to_string();
    let parent = cwd.parent()?;
    if parent.file_name()? != "worktrees" || parent.parent()?.file_name()? != ".claude" {
        return None;
    }
    let top = parent.parent()?.parent()?.to_path_buf();
    if main_top(cwd).as_deref() != Some(top.as_path()) {
        return None;
    }
    Some(Worktree { branch: branch(cwd)?, base: branch(&top).unwrap_or_else(|| "HEAD".into()), top, name, path: cwd.to_path_buf(), created: false })
}

/// The worktrees of `top`'s repository that Claude Code made.
pub fn list(top: &Path) -> Vec<Worktree> {
    let Some(out) = git(top, &["worktree", "list", "--porcelain"]) else { return Vec::new() };
    let base = branch(top).unwrap_or_else(|| "HEAD".into());
    let dir = top.join(".claude").join("worktrees");
    out.split("\n\n")
        .filter_map(|e| {
            let path = PathBuf::from(e.lines().find_map(|l| l.strip_prefix("worktree "))?);
            let name = path.strip_prefix(&dir).ok()?.to_str()?.to_string();
            let branch = e.lines().find_map(|l| l.strip_prefix("branch refs/heads/")).unwrap_or("HEAD").to_string();
            Some(Worktree { top: top.to_path_buf(), name, path, branch, base: base.clone(), created: false })
        })
        .collect()
}

/// How `w` stands: changes not committed, commits ahead of and behind its base.
pub fn state(w: &Worktree) -> Option<State> {
    let dirty = !git(&w.path, &["status", "--porcelain"])?.is_empty();
    let range = format!("{}...HEAD", w.base);
    let counts = git(&w.path, &["rev-list", "--left-right", "--count", &range]).unwrap_or_default();
    let mut n = counts.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
    let (behind, ahead) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
    Some(State { dirty, ahead, behind })
}

/// "⑂ feat-x · 2 ahead, 1 behind main · changes": for the tab's header.
pub fn describe(w: &Worktree, st: Option<State>) -> String {
    let mut s = format!("⑂ {}", w.name);
    if let Some(st) = st {
        match (st.ahead, st.behind) {
            (0, 0) => s.push_str(&format!(" · even with {}", w.base)),
            (a, 0) => s.push_str(&format!(" · {a} ahead of {}", w.base)),
            (0, b) => s.push_str(&format!(" · {b} behind {}", w.base)),
            (a, b) => s.push_str(&format!(" · {a} ahead, {b} behind {}", w.base)),
        }
        if st.dirty {
            s.push_str(" · uncommitted changes");
        }
    }
    s
}

/// Nothing would be lost removing it: no changes, no commits of its own.
pub fn empty(st: &State) -> bool {
    !st.dirty && st.ahead == 0
}

/// Remove `w` and its branch. `force`: even with changes or commits of its own (they're lost).
pub fn remove(w: &Worktree, force: bool) -> Result<(), String> {
    let p = w.path.to_string_lossy().into_owned();
    // Claude Code locks the worktrees it makes, and a print-mode engine leaves the lock behind.
    let _ = git_do(&w.top, &["worktree", "unlock", &p]);
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&p);
    git_do(&w.top, &args)?;
    if w.branch != "HEAD" {
        git_do(&w.top, &["branch", if force { "-D" } else { "-d" }, &w.branch])?;
    }
    Ok(())
}

/// What `/worktree [name]` in `cwd` opens: the repository's own folder, the worktree's name (a
/// fresh one if none was given) and its folder.
pub fn plan(cwd: &Path, name: &str) -> Result<(PathBuf, String, PathBuf), String> {
    let top = main_top(cwd).ok_or("This folder isn't in a git repository, so there's no worktree to make.")?;
    let name = if name.is_empty() { fresh_name(&top) } else { name.to_string() };
    if !valid_name(&name) {
        return Err(format!("“{name}” can't name a worktree: letters, digits, . _ and - only."));
    }
    let path = path_for(&top, &name);
    Ok((top, name, path))
}

/// `/worktree list` in `cwd`: its repository's worktrees and how each stands.
pub fn listing(cwd: &Path) -> String {
    let Some(top) = main_top(cwd) else { return "This folder isn't in a git repository.".into() };
    let all = list(&top);
    let mut m = format!("Worktrees of {} (in .claude/worktrees)", crate::config::tilde(&top));
    if all.is_empty() {
        m.push_str("\n  none yet");
    }
    for w in &all {
        m.push_str(&format!("\n  {}  ({})", describe(w, state(w)), w.branch));
    }
    m.push_str("\n/worktree <name> opens a new tab in one (making it if it isn't there); /worktree remove <name> removes one and its branch.");
    m
}

/// `/worktree remove <name> [--force]` in `cwd`: what was done. `busy`: a tab works in that folder.
pub fn remove_named(cwd: &Path, name: &str, force: bool, busy: impl Fn(&Path) -> bool) -> String {
    let Some(top) = main_top(cwd) else { return "This folder isn't in a git repository.".into() };
    match list(&top).into_iter().find(|w| w.name == name) {
        None => format!("There's no worktree “{name}” in {} (/worktree lists them).", crate::config::tilde(&top)),
        Some(w) if busy(&w.path) => format!("A tab is working in “{name}”: close it first."),
        Some(w) => match state(&w) {
            Some(st) if !force && !empty(&st) => {
                format!("“{name}” has work in it ({}). /worktree remove {name} --force removes it anyway, and that work with it.", describe(&w, Some(st)).trim_start_matches(&format!("⑂ {name} · ")))
            }
            _ => match remove(&w, force) {
                Ok(()) => format!("⑂ Removed the worktree “{name}” and its branch {}.", w.branch),
                Err(e) => format!("“{name}” couldn't be removed: {e}"),
            },
        },
    }
}

/// The tab that made `w` has ended: it's removed if nothing was done in it; otherwise kept, and
/// what to say about it.
pub fn tidy(w: &Worktree) -> Option<String> {
    match state(w) {
        Some(st) if empty(&st) => remove(w, false).err().map(|e| format!("⑂ The worktree “{}” couldn't be removed: {e}", w.name)),
        st => Some(format!(
            "⑂ Kept the worktree “{}” ({}): /worktree {} opens it again; /worktree remove {} removes it.",
            w.name,
            describe(w, st).trim_start_matches(&format!("⑂ {} · ", w.name)),
            w.name,
            w.name
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository in a temp folder, with one commit (removed on drop).
    struct Repo(PathBuf);
    impl Repo {
        fn new(tag: &str) -> Repo {
            let d = std::env::temp_dir().join(format!("crud-wt-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            let d = d.canonicalize().unwrap();
            for a in [&["init", "-q", "-b", "main"][..], &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "one"]] {
                assert!(Command::new("git").arg("-C").arg(&d).args(a).status().unwrap().success());
            }
            Repo(d)
        }
    }
    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// As `claude --worktree feat` makes it.
    fn make(r: &Repo, name: &str) -> Worktree {
        let path = path_for(&r.0, name);
        let br = format!("worktree-{name}");
        git_do(&r.0, &["worktree", "add", "-q", "-b", &br, &path.to_string_lossy()]).unwrap();
        git_do(&r.0, &["worktree", "lock", &path.to_string_lossy()]).unwrap();
        Worktree { top: r.0.clone(), name: name.into(), path, branch: br, base: "main".into(), created: true }
    }

    #[test]
    fn a_worktree_is_found_described_and_removed() {
        let r = Repo::new("a");
        let w = make(&r, "feat");
        let found = detect(&w.path).unwrap();
        assert_eq!((found.top.as_path(), found.name.as_str(), found.branch.as_str(), found.base.as_str(), found.created), (r.0.as_path(), "feat", "worktree-feat", "main", false));
        assert_eq!(main_top(&w.path).as_deref(), Some(r.0.as_path()));
        assert_eq!(detect(&r.0), None, "the repository's own folder isn't one");
        assert_eq!(list(&r.0).iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["feat"]);
        let st = state(&w).unwrap();
        assert!(empty(&st));
        assert_eq!(describe(&w, Some(st)), "⑂ feat · even with main");
        // A commit of its own, and a change: not empty any more.
        git_do(&w.path, &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "two"]).unwrap();
        std::fs::write(w.path.join("new.txt"), "x").unwrap();
        let st = state(&w).unwrap();
        assert_eq!(st, State { dirty: true, ahead: 1, behind: 0 });
        assert_eq!(describe(&w, Some(st)), "⑂ feat · 1 ahead of main · uncommitted changes");
        assert!(remove(&w, false).is_err(), "not without force: it has work in it");
        assert!(w.path.exists());
        remove(&w, true).unwrap();
        assert!(!w.path.exists());
        assert_eq!(git(&r.0, &["branch", "--list", "worktree-feat"]).as_deref(), Some(""));
    }

    #[test]
    fn a_worktree_tab_is_planned_listed_tidied_and_removed_by_name() {
        let r = Repo::new("c");
        let sub = r.0.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(plan(&sub, "feat"), Ok((r.0.clone(), "feat".into(), path_for(&r.0, "feat"))));
        assert!(plan(&r.0, "").unwrap().1.starts_with("wt-"));
        assert!(plan(&r.0, "../up").is_err());
        let w = make(&r, "feat");
        assert!(listing(&sub).contains("⑂ feat · even with main  (worktree-feat)"), "{}", listing(&sub));
        assert_eq!(remove_named(&r.0, "feat", false, |p| p == w.path), "A tab is working in “feat”: close it first.");
        assert!(remove_named(&r.0, "nope", false, |_| false).starts_with("There's no worktree “nope”"));
        // Its tab ended with nothing done in it: gone, and nothing to say.
        assert_eq!(tidy(&w), None);
        assert!(!w.path.exists());
        // With work in it: kept, and said; removed by name only with --force.
        let w = make(&r, "kept");
        std::fs::write(w.path.join("new.txt"), "x").unwrap();
        assert!(tidy(&w).is_some_and(|m| m.starts_with("⑂ Kept the worktree “kept”")));
        assert!(w.path.exists());
        assert!(remove_named(&r.0, "kept", false, |_| false).contains("has work in it"));
        assert_eq!(remove_named(&r.0, "kept", true, |_| false), "⑂ Removed the worktree “kept” and its branch worktree-kept.");
        assert!(!w.path.exists());
    }

    #[test]
    fn an_empty_worktree_goes_quietly() {
        let r = Repo::new("b");
        let w = make(&r, "tidy");
        remove(&w, false).unwrap();
        assert!(!w.path.exists());
        assert!(valid_name("feat-x.2") && !valid_name("-x") && !valid_name("a b") && !valid_name("../up"));
        assert!(fresh_name(&r.0).starts_with("wt-"));
    }
}
