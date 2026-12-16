//! Past conversations by name, every account's, for the New tab page's Sessions tab: what each is
//! called and where it was, the last used first. Words said in them are search.rs's.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{Account, tilde};
use crate::history;

/// A past conversation, as the list shows it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Past {
    /// Index into the accounts listed: the one it's saved under.
    pub account: usize,
    pub id: String,
    /// The folder it started in (where it goes on).
    pub cwd: PathBuf,
    /// Its name, else the title Claude Code gave it, else its first prompt (one line).
    pub label: String,
    pub modified: SystemTime,
    /// A scratch chat's (its folder's name says nothing).
    pub scratch: bool,
    /// Its folder isn't there any more, so it can't go on.
    pub gone: bool,
}

/// How often a list being read says what it has so far.
const SAY_EVERY: Duration = Duration::from_millis(200);

/// Every account's conversations something was typed in, last used first. The first time each is
/// read whole, which takes a while with many: `so_far` gets the latest ones meanwhile.
pub fn list(accounts: &[Account], mut so_far: impl FnMut(&[Past])) -> Vec<Past> {
    let mut files: Vec<(SystemTime, PathBuf, usize, String)> = Vec::new();
    let mut seen = HashSet::new();
    for (account, a) in accounts.iter().enumerate() {
        let Ok(dirs) = std::fs::read_dir(a.dir().join("projects")) else { continue };
        for f in dirs.flatten().filter_map(|d| std::fs::read_dir(d.path()).ok()).flatten().flatten() {
            let path = f.path();
            // (Named by a session's id: not an agent's, nor a copy a file sync left.)
            let Some(id) = path.file_name().and_then(|n| n.to_str()?.strip_suffix(".jsonl")).filter(|id| history::is_session_id(id)).map(String::from) else { continue };
            let Some(m) = f.metadata().ok().filter(|m| m.is_file()) else { continue };
            // (Two accounts sharing a config folder have the same ones.)
            if seen.insert(path.clone()) {
                files.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), path, account, id));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.3.cmp(&b.3)));
    let mut names: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let mut out = Vec::new();
    let mut said = Instant::now();
    for (modified, path, account, id) in files {
        let s = history::scan(&path);
        let (Some(prompt), Some(cwd)) = (s.first_prompt, s.cwd) else { continue };
        let dir = path.parent().unwrap_or(Path::new("/"));
        let named = s.custom_title.or_else(|| names.entry(dir.to_path_buf()).or_insert_with(|| history::read_names(dir)).get(&id).cloned());
        let label = history::one_line(&named.or(s.ai_title).unwrap_or(prompt), 200);
        out.push(Past { account, id, label, modified, scratch: crate::scratch::is_scratch(&cwd), gone: !cwd.is_dir(), cwd });
        if said.elapsed() >= SAY_EVERY {
            so_far(&out);
            said = Instant::now();
        }
    }
    out
}

/// Which of `past` have every word of `query` (any case) in their name or folder: those whose
/// name has them all first, each in the order given.
pub fn matching(past: &[Past], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let (mut by_name, mut rest) = (Vec::new(), Vec::new());
    for (i, p) in past.iter().enumerate() {
        let name = p.label.to_lowercase();
        if words.iter().all(|w| name.contains(w.as_str())) {
            by_name.push(i);
            continue;
        }
        let folder = if p.scratch { "scratch chat".to_string() } else { tilde(&p.cwd).to_lowercase() };
        if words.iter().all(|w| name.contains(w.as_str()) || folder.contains(w.as_str())) {
            rest.push(i);
        }
    }
    by_name.append(&mut rest);
    by_name
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDS: [&str; 7] = [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
        "00000000-0000-4000-8000-000000000005",
        "00000000-0000-4000-8000-000000000006",
        "00000000-0000-4000-8000-000000000007",
    ];

    fn prompt(text: &str, cwd: &Path) -> String {
        serde_json::json!({"parentUuid": null, "isSidechain": false, "type": "user", "message": {"role": "user", "content": text}, "uuid": "u", "cwd": cwd}).to_string()
    }

    fn meta(kind: &str, key: &str, v: &str) -> String {
        format!(r#"{{"type":"{kind}","{key}":"{v}","sessionId":"s"}}"#)
    }

    #[test]
    fn every_accounts_conversations_last_used_first() {
        let root = std::env::temp_dir().join(format!("crud-sessions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (site, api) = (root.join("site"), root.join("api"));
        std::fs::create_dir_all(&site).unwrap();
        std::fs::create_dir_all(&api).unwrap();
        let accounts = ["p", "w"].map(|n| Account { name: n.into(), config_dir: Some(root.join(n)), work: n == "w" });
        // (`age`: seconds ago it was last used.)
        let write = |a: usize, folder: &str, file: &str, lines: &[String], age: u64| {
            let d = accounts[a].dir().join("projects").join(folder);
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join(format!("{file}.jsonl"));
            std::fs::write(&p, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
            std::fs::File::options().append(true).open(&p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
            d
        };
        write(
            0,
            "site",
            IDS[0],
            &[prompt("fix the menu", &site), meta("ai-title", "aiTitle", "Menu fix"), meta("custom-title", "customTitle", "Old name"), meta("custom-title", "customTitle", "Menu")],
            300,
        );
        write(1, "api", IDS[1], &[prompt("why is it slow?\nsecond line", &api), meta("ai-title", "aiTitle", "Slow"), meta("ai-title", "aiTitle", "Slow queries")], 100);
        write(0, "site", IDS[2], &[prompt("just a question\nand more", &site)], 200);
        // Named from here, where the engine couldn't (the folder's names file).
        let d = write(0, "site", IDS[3], &[prompt("hi", &site), meta("ai-title", "aiTitle", "Greeting")], 400);
        history::set_name_in(&d, IDS[3], "Kept name").unwrap();
        write(1, "gone", IDS[4], &[prompt("elsewhere", &root.join("gone"))], 500);
        // Not conversations: nothing typed in it, a copy a file sync left, an agent's notes.
        write(0, "site", IDS[5], &[meta("ai-title", "aiTitle", "Empty")], 1);
        write(0, "site", &format!("{}.sync-conflict-20261216-101010-ABCDEFG", IDS[6]), &[prompt("copy", &site)], 2);
        write(0, "site", "agent-notes", &[prompt("notes", &site)], 3);
        let got = list(&accounts, |_| {});
        let rows: Vec<(usize, &str, &str, &Path, bool)> = got.iter().map(|p| (p.account, p.id.as_str(), p.label.as_str(), p.cwd.as_path(), p.gone)).collect();
        assert_eq!(
            rows,
            [
                (1, IDS[1], "Slow queries", api.as_path(), false),
                (0, IDS[2], "just a question and more", site.as_path(), false),
                (0, IDS[0], "Menu", site.as_path(), false),
                (0, IDS[3], "Kept name", site.as_path(), false),
                (1, IDS[4], "elsewhere", root.join("gone").as_path(), true),
            ]
        );
        assert!(got.iter().all(|p| !p.scratch));
        // Gone on with, and renamed: read on from where it was.
        use std::io::Write;
        let mut f = std::fs::File::options().append(true).open(accounts[0].dir().join("projects/site").join(format!("{}.jsonl", IDS[0]))).unwrap();
        writeln!(f, "{}", meta("custom-title", "customTitle", "Menu, again")).unwrap();
        drop(f);
        let got = list(&accounts, |_| {});
        assert_eq!((got[0].id.as_str(), got[0].label.as_str(), got[0].cwd.as_path()), (IDS[0], "Menu, again", site.as_path()));
        // Two accounts on one folder: listed once.
        let twice = [accounts[0].clone(), accounts[0].clone()];
        assert_eq!(list(&twice, |_| {}).len(), 3);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn names_and_folders_are_matched_by_whole_words_typed_names_first() {
        let past = |label: &str, cwd: &str, scratch: bool| Past { account: 0, id: label.into(), cwd: cwd.into(), label: label.into(), modified: SystemTime::UNIX_EPOCH, scratch, gone: false };
        let all = [past("Weekly report", "/srv/docs-site", false), past("Docs Site build", "/srv/ci", false), past("memory", "/x/scratch/me/0a1b2c3d", true), past("Über uns", "/srv/ci", false)];
        let find = |q: &str| matching(&all, q);
        assert_eq!(find(""), [0, 1, 2, 3], "nothing typed: all, in order");
        assert_eq!(find("  "), [0, 1, 2, 3]);
        assert_eq!(find("docs"), [1, 0], "a name before a folder");
        assert_eq!(find("SITE docs"), [1, 0], "any order, any case");
        assert_eq!(find("report docs"), [0], "a word in each");
        assert_eq!(find("wkly"), [] as [usize; 0], "not letters strewn about");
        assert_eq!(find("über"), [3]);
        // A scratch chat's folder isn't a name: "scratch" finds it, its folder's id doesn't.
        assert_eq!(find("scratch"), [2]);
        assert_eq!(find("0a1b"), [] as [usize; 0]);
    }
}
