//! show_github: GitHub repositories as a panel in the conversation, from the GitHub CLI's JSON:
//! someone's (or your) repositories, each with its language, stars, forks and when it changed;
//! or one repository: its figures, languages, recent commits and workflow runs. A click opens it
//! on GitHub. A work tab runs `gh` inside its sandbox, logged in as the work account (its own
//! GH_CONFIG_DIR), never with your token.

use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::desk::{self, Desk, Rect};
use crate::pics::Band;

pub const TOOL: &str = "mcp__crud__show_github";
/// Repositories listed at most, and shown before "Show more".
const MOST_REPOS: u64 = 100;
const SHOWN: usize = 12;
/// `gh` given this long a call.
const MOST_TIME: Duration = Duration::from_secs(40);

/// Where `gh` runs: a work tab's sandbox (bwrap's arguments), its own login.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Ctx {
    pub sandbox: Option<Vec<String>>,
    pub gh_dir: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Repo {
    pub name: String,
    /// owner/name.
    pub full: String,
    pub description: String,
    pub fork: bool,
    pub private: bool,
    pub archived: bool,
    pub stars: u64,
    pub forks: u64,
    pub language: Option<String>,
    /// Last pushed to (seconds; else updated): what GitHub lists them by.
    pub when: i64,
    pub url: String,
    /// What it's a fork of (owner/name).
    pub parent: Option<String>,
}

impl Repo {
    /// The line under its name: what it's forked from, its description.
    pub fn line(&self) -> String {
        match &self.parent {
            Some(p) if self.description.is_empty() => format!("Forked from {p}"),
            Some(p) => format!("Forked from {p} · {}", self.description),
            None => self.description.clone(),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Commit {
    pub sha: String,
    pub message: String,
    pub author: String,
    pub when: i64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Run {
    /// Passed, failed; none: still running (or queued).
    pub ok: Option<bool>,
    pub workflow: String,
    pub title: String,
    pub branch: String,
    pub when: i64,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Detail {
    pub repo: Repo,
    pub watchers: u64,
    pub issues: u64,
    pub prs: u64,
    /// By bytes, most first.
    pub languages: Vec<(String, u64)>,
    pub release: Option<(String, i64)>,
    pub license: Option<String>,
    pub topics: Vec<String>,
    pub branch: String,
    pub size_kb: u64,
    pub commits: Vec<Commit>,
    pub runs: Vec<Run>,
}

/// A day on the contributions calendar: how many, and GitHub's level for it (0 none, 1–4 its
/// quartiles).
/// A day as "2026-12-14" (sent to another computer's window).
mod date_text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &jiff::civil::Date, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(d)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<jiff::civil::Date, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Day {
    #[serde(with = "date_text")]
    pub date: jiff::civil::Date,
    pub count: u32,
    pub level: u8,
    /// 0 Sunday … 6 Saturday.
    pub weekday: u8,
}

/// Someone's last year on GitHub: the calendar, and what the contributions were.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Activity {
    pub total: u64,
    /// Week by week, oldest first.
    pub weeks: Vec<Vec<Day>>,
    pub commits: u64,
    pub prs: u64,
    pub issues: u64,
    pub reviews: u64,
    /// Repositories committed to, and the most committed to: (owner/name, page, commits).
    pub repos: u64,
    pub top: Vec<(String, String, u64)>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum Data {
    List { owner: String, repos: Vec<Repo>, cut: bool, activity: Option<Activity> },
    One(Box<Detail>),
}

/// What's shown, and what's clicked in it: `links[0]` the owner's or repository's page, then
/// the repositories (or commits) in order.
#[derive(Debug)]
pub struct Shown {
    pub data: Data,
    pub links: Vec<String>,
    /// The repositories' window, scrolled.
    pub scrolls: std::sync::Mutex<crate::bars::Scrolls>,
    /// Its parts' bars opened or shut against how they start.
    pub flipped: std::sync::Mutex<Vec<usize>>,
    /// Its parts as they start (each one's number, and whether it starts open), as last drawn:
    /// what "Expand" and "Collapse" turn.
    pub starts: std::sync::Mutex<Vec<(usize, bool)>>,
    pub fit: crate::panel::Fit,
}

// ------------------------------------------------------------------------------- reading ---

fn time(v: &Value) -> i64 {
    v.as_str().and_then(|s| s.parse::<jiff::Timestamp>().ok()).map_or(0, |t| t.as_second())
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn repo(v: &Value) -> Repo {
    let full = text(&v["nameWithOwner"]);
    Repo {
        name: text(&v["name"]),
        description: text(&v["description"]),
        fork: v["isFork"].as_bool().unwrap_or(false),
        private: v["isPrivate"].as_bool().unwrap_or(false),
        archived: v["isArchived"].as_bool().unwrap_or(false),
        stars: v["stargazerCount"].as_u64().unwrap_or(0),
        forks: v["forkCount"].as_u64().unwrap_or(0),
        language: v["primaryLanguage"]["name"].as_str().map(str::to_string),
        when: Some(time(&v["pushedAt"])).filter(|&t| t > 0).unwrap_or_else(|| time(&v["updatedAt"])),
        url: v["url"].as_str().map_or_else(|| format!("https://github.com/{full}"), str::to_string),
        // (gh gives a parent's name and owner: {"name": "element", "owner": {"login": "kushview"}}.)
        parent: match (v["parent"]["owner"]["login"].as_str(), v["parent"]["name"].as_str()) {
            (Some(o), Some(n)) => Some(format!("{o}/{n}")),
            (None, Some(n)) => Some(n.to_string()),
            _ => None,
        },
        full,
    }
}

/// `gh repo list`'s JSON.
pub fn list(json: &str, owner: &str, limit: u64) -> Result<Data, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("gh said something unexpected: {e}."))?;
    let mut repos: Vec<Repo> = v.as_array().into_iter().flatten().map(repo).collect();
    repos.sort_by_key(|r| std::cmp::Reverse(r.when));
    let owner = repos.first().and_then(|r| r.full.split_once('/')).map_or(owner.to_string(), |(o, _)| o.to_string());
    let cut = repos.len() as u64 >= limit;
    Ok(Data::List { owner, repos, cut, activity: None })
}

/// What's asked of GitHub for someone's activity (GraphQL).
const ACTIVITY: &str = "contributionsCollection { totalCommitContributions totalIssueContributions totalPullRequestContributions totalPullRequestReviewContributions totalRepositoriesWithContributedCommits contributionCalendar { totalContributions weeks { contributionDays { date contributionCount contributionLevel weekday } } } commitContributionsByRepository(maxRepositories: 3) { repository { nameWithOwner url } contributions { totalCount } } }";

/// The GraphQL answer about the viewer (or a user): their activity, if they have one (an
/// organisation hasn't).
pub fn activity(json: &str) -> Option<Activity> {
    let v: Value = serde_json::from_str(json).ok()?;
    let c = &v["data"].as_object()?.values().next()?["contributionsCollection"];
    let cal = &c["contributionCalendar"];
    let weeks: Vec<Vec<Day>> = cal["weeks"]
        .as_array()?
        .iter()
        .map(|w| {
            w["contributionDays"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| {
                    Some(Day {
                        date: d["date"].as_str()?.parse().ok()?,
                        count: u32::try_from(d["contributionCount"].as_u64()?).ok()?,
                        level: match d["contributionLevel"].as_str()? {
                            "FIRST_QUARTILE" => 1,
                            "SECOND_QUARTILE" => 2,
                            "THIRD_QUARTILE" => 3,
                            "FOURTH_QUARTILE" => 4,
                            _ => 0,
                        },
                        weekday: d["weekday"].as_u64()?.min(6) as u8,
                    })
                })
                .collect::<Vec<_>>()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let n = |k: &str| c[k].as_u64().unwrap_or(0);
    Some(Activity {
        total: cal["totalContributions"].as_u64()?,
        weeks,
        commits: n("totalCommitContributions"),
        prs: n("totalPullRequestContributions"),
        issues: n("totalIssueContributions"),
        reviews: n("totalPullRequestReviewContributions"),
        repos: n("totalRepositoriesWithContributedCommits"),
        top: c["commitContributionsByRepository"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let name = r["repository"]["nameWithOwner"].as_str()?.to_string();
                let url = r["repository"]["url"].as_str().map_or_else(|| format!("https://github.com/{name}"), str::to_string);
                Some((name, url, r["contributions"]["totalCount"].as_u64().unwrap_or(0)))
            })
            .collect(),
    })
}

/// "3,162".
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (k, c) in s.chars().enumerate() {
        if k > 0 && (s.len() - k).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "99%", "0.2%", "<0.1%".
fn share(n: u64, of: u64) -> String {
    let p = n as f64 * 100.0 / of.max(1) as f64;
    match p {
        _ if n == 0 => "0%".into(),
        p if p >= 10.0 => format!("{p:.0}%"),
        p if p >= 0.1 => format!("{p:.1}%"),
        _ => "<0.1%".into(),
    }
}

/// `gh repo view`'s JSON, with `gh api …/commits` and `gh run list` (when they answered).
pub fn detail(json: &str, commits: Option<&str>, runs: Option<&str>) -> Result<Data, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("gh said something unexpected: {e}."))?;
    let mut languages: Vec<(String, u64)> = v["languages"].as_array().into_iter().flatten().filter_map(|l| Some((l["node"]["name"].as_str()?.to_string(), l["size"].as_u64()?))).collect();
    languages.sort_by_key(|l| std::cmp::Reverse(l.1));
    let commits = commits
        .and_then(|c| serde_json::from_str::<Value>(c).ok())
        .and_then(|c| c.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|c| Commit {
            sha: c["sha"].as_str().unwrap_or("").chars().take(7).collect(),
            message: c["commit"]["message"].as_str().unwrap_or("").lines().next().unwrap_or("").trim().to_string(),
            author: c["author"]["login"].as_str().or_else(|| c["commit"]["author"]["name"].as_str()).unwrap_or("").to_string(),
            when: time(&c["commit"]["author"]["date"]),
        })
        .collect();
    let runs = runs
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|r| r.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|r| Run {
            ok: (r["status"].as_str() == Some("completed")).then(|| r["conclusion"].as_str() == Some("success")),
            workflow: text(&r["workflowName"]),
            title: text(&r["displayTitle"]),
            branch: text(&r["headBranch"]),
            when: time(&r["createdAt"]),
        })
        .collect();
    Ok(Data::One(Box::new(Detail {
        repo: repo(&v),
        watchers: v["watchers"]["totalCount"].as_u64().unwrap_or(0),
        issues: v["issues"]["totalCount"].as_u64().unwrap_or(0),
        prs: v["pullRequests"]["totalCount"].as_u64().unwrap_or(0),
        languages,
        release: v["latestRelease"]["tagName"].as_str().map(|t| (t.to_string(), time(&v["latestRelease"]["publishedAt"]))),
        license: v["licenseInfo"]["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string),
        topics: v["repositoryTopics"].as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().or_else(|| t["topic"]["name"].as_str()).map(str::to_string)).collect(),
        branch: text(&v["defaultBranchRef"]["name"]),
        size_kb: v["diskUsage"].as_u64().unwrap_or(0),
        commits,
        runs,
    })))
}

impl Shown {
    pub fn new(data: Data) -> Shown {
        let links = match &data {
            // Their page, their repositories, then those they've committed to most.
            Data::List { owner, repos, activity, .. } => {
                std::iter::once(format!("https://github.com/{owner}")).chain(repos.iter().map(|r| r.url.clone())).chain(activity.iter().flat_map(|a| a.top.iter().map(|t| t.1.clone()))).collect()
            }
            Data::One(d) => std::iter::once(d.repo.url.clone()).chain(d.commits.iter().map(|c| format!("{}/commit/{}", d.repo.url, c.sha))).collect(),
        };
        Shown { data, links, scrolls: Default::default(), flipped: Default::default(), starts: Default::default(), fit: crate::panel::Fit::default() }
    }

    /// Rows it might take before it's drawn and known.
    pub fn guess(&self) -> usize {
        match &self.data {
            Data::List { repos, activity, .. } => {
                // Its header, the year's bar open (about 13), the repositories' bar and those its
                // window shows.
                let year = if activity.is_some() { 15.0 } else { 0.0 };
                let n = if repos.len() > SHOWN + 1 { SHOWN } else { repos.len() };
                (3.0 + year + 2.4 + repos.iter().take(n).map(|r| if r.line().is_empty() { 1.5 } else { 2.4 }).sum::<f32>()).ceil() as usize
            }
            Data::One(d) => {
                // Its header (two lines, say), its bars, the commits open (and the runs, if one failed).
                let failed = d.runs.iter().any(|r| r.ok == Some(false));
                let bars = [!d.languages.is_empty(), !d.commits.is_empty(), !d.runs.is_empty()].iter().filter(|b| **b).count() as f32;
                (4.0 + bars * 2.0 + d.commits.len() as f32 * 1.4 + if failed { d.runs.len() as f32 * 1.4 } else { 0.0 } + 1.0).ceil() as usize
            }
        }
    }

    /// What Claude hears: short, the panel says the rest.
    pub fn reply(&self) -> String {
        let n = count;
        match &self.data {
            Data::List { owner, repos, cut, activity } => {
                let stars: u64 = repos.iter().map(|r| r.stars).sum();
                let forks = repos.iter().filter(|r| r.fork).count();
                let names: Vec<&str> = repos.iter().take(8).map(|r| r.name.as_str()).collect();
                let did = activity.as_ref().map_or(String::new(), |a| {
                    let top: Vec<&str> = a.top.iter().map(|t| t.0.as_str()).collect();
                    format!(
                        " {} contributions in the last year ({}, {}, {}, {}){}.",
                        thousands(a.total),
                        n(a.commits, "commit"),
                        n(a.prs, "pull request"),
                        n(a.issues, "issue"),
                        n(a.reviews, "review"),
                        if top.is_empty() { String::new() } else { format!(", most to {}", top.join(", ")) }
                    )
                });
                format!(
                    "Shown to the user: {owner}'s {}{} ({} in all{}). Most recently changed: {}.{did} They see the list (each with its description, language, stars and when it changed){}, so there's no need to repeat it.",
                    if *cut { "most recent " } else { "" },
                    n(repos.len() as u64, "repository"),
                    n(stars, "star"),
                    if forks > 0 { format!(", {forks} of them forks") } else { String::new() },
                    names.join(", "),
                    if activity.is_some() { " and the contributions calendar" } else { "" }
                )
            }
            Data::One(d) => {
                let r = &d.repo;
                let total: u64 = d.languages.iter().map(|l| l.1).sum::<u64>().max(1);
                let langs: Vec<String> = d.languages.iter().take(4).map(|(l, b)| format!("{l} {:.0}%", *b as f64 * 100.0 / total as f64)).collect();
                let mut s = format!(
                    "Shown to the user: {}: {}, {}, {} open issue{}, {} open pull request{}",
                    r.full,
                    n(r.stars, "star"),
                    n(r.forks, "fork"),
                    d.issues,
                    if d.issues == 1 { "" } else { "s" },
                    d.prs,
                    if d.prs == 1 { "" } else { "s" }
                );
                if let Some((t, _)) = &d.release {
                    s.push_str(&format!(", latest release {t}"));
                }
                if !langs.is_empty() {
                    s.push_str(&format!("; {}", langs.join(", ")));
                }
                if let Some(c) = d.commits.first() {
                    s.push_str(&format!("; last commit \"{}\"", c.message));
                }
                if let Some(run) = d.runs.first() {
                    s.push_str(&format!(
                        "; last workflow run {}",
                        match run.ok {
                            Some(true) => "passed",
                            Some(false) => "failed",
                            None => "still running",
                        }
                    ));
                }
                s.push_str(". They see it all, so there's no need to repeat it.");
                s
            }
        }
    }
}

/// "1 star", "3 stars", "2 repositories".
fn count(k: u64, one: &str) -> String {
    let many = match one.strip_suffix('y') {
        Some(stem) => format!("{stem}ies"),
        None => format!("{one}s"),
    };
    format!("{k} {}", if k == 1 { one } else { &many })
}

// ----------------------------------------------------------------------------- the tool ---

/// What Claude is told about it (tools/list).
pub fn definition() -> Value {
    serde_json::json!({
        "name": "show_github",
        "description": "Show GitHub in a panel, instead of running gh: a user's profile (the user's own by default) with contributions and repositories, or one repository's figures, languages, recent commits and workflow runs. Runs gh as this tab's account.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "repo": {"type": "string", "description": "One repository: owner/name, or a name of the user's own."},
                "owner": {"type": "string", "description": "Whose repositories (a user or organisation); left out: the user's."},
                "limit": {"type": "number", "description": "At most this many repositories (30; up to 100)."}
            }
        }
    })
}

/// A user, organisation or repository name GitHub could have (and `gh` can't take for an option).
fn name_ok(s: &str, slash: bool) -> bool {
    !s.is_empty()
        && s.len() <= 140
        && !s.starts_with(['-', '.', '/'])
        && s.matches('/').count() <= usize::from(slash)
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// `gh` with `args`: what it printed, or why not.
fn gh(ctx: &Ctx, args: &[&str]) -> Result<String, String> {
    let mut cmd = match &ctx.sandbox {
        Some(bw) => {
            let mut c = std::process::Command::new("bwrap");
            c.args(bw);
            // The work account's own login, never a token from this desktop's environment.
            for k in ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"] {
                c.args(["--unsetenv", k]);
            }
            if let Some(dir) = &ctx.gh_dir {
                c.args(["--setenv", "GH_CONFIG_DIR", dir]);
            }
            c.args(["--", "gh"]);
            c
        }
        None => {
            let mut c = std::process::Command::new("gh");
            if let Some(dir) = &ctx.gh_dir {
                c.env("GH_CONFIG_DIR", dir);
            }
            c
        }
    };
    cmd.args(args).env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1").env("GH_NO_UPDATE_NOTIFIER", "1");
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "The GitHub CLI (gh) isn't installed.".to_string() } else { format!("Couldn't run gh: {e}.") })?;
    let read = |s: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut s) = s {
                let _ = s.by_ref().take(16 << 20).read_to_end(&mut v);
            }
            v
        })
    };
    let out = read(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + MOST_TIME;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    match status {
        None => Err(format!("gh didn't answer in {} s.", MOST_TIME.as_secs())),
        Some(s) if s.success() => Ok(String::from_utf8_lossy(&out).into_owned()),
        Some(_) => {
            let e = String::from_utf8_lossy(&err);
            let said = e.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("gh failed.");
            Err(if !(said.contains("gh auth login") || said.contains("not logged")) {
                said.to_string()
            } else if ctx.sandbox.is_some() {
                "This account isn't logged in to GitHub: log it in under Settings.".to_string()
            } else {
                "Not logged in to GitHub: run gh auth login.".to_string()
            })
        }
    }
}

/// The call's work, off the window's thread: what Claude hears, whether it's an error, and
/// what's shown.
pub fn run(input: &Value, ctx: &Ctx) -> (String, bool, Option<Shown>) {
    let repo_arg = input.get("repo").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let owner_arg = input.get("owner").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let got = if let Some(r) = repo_arg {
        let r = r.trim_start_matches("https://github.com/").trim_end_matches('/').trim_end_matches(".git");
        if !name_ok(r, true) {
            return (format!("Not a repository name: {r}."), true, None);
        }
        let view = gh(
            ctx,
            &[
                "repo",
                "view",
                r,
                "--json",
                "name,nameWithOwner,description,url,stargazerCount,forkCount,watchers,issues,pullRequests,languages,latestRelease,pushedAt,updatedAt,licenseInfo,defaultBranchRef,repositoryTopics,isPrivate,isFork,isArchived,parent,primaryLanguage,diskUsage",
            ],
        );
        view.and_then(|v| {
            let full = serde_json::from_str::<Value>(&v).ok().and_then(|j| j["nameWithOwner"].as_str().map(str::to_string)).unwrap_or_else(|| r.to_string());
            let commits = gh(ctx, &["api", &format!("repos/{full}/commits?per_page=8")]).ok();
            let runs = gh(ctx, &["run", "list", "-R", &full, "--limit", "5", "--json", "status,conclusion,workflowName,displayTitle,headBranch,createdAt"]).ok();
            detail(&v, commits.as_deref(), runs.as_deref())
        })
    } else {
        if owner_arg.is_some_and(|o| !name_ok(o, false)) {
            return (format!("Not a GitHub user or organisation: {}.", owner_arg.unwrap_or("")), true, None);
        }
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(30).clamp(1, MOST_REPOS);
        let limit_s = limit.to_string();
        let mut args = vec!["repo", "list"];
        args.extend(owner_arg);
        args.extend(["--limit", &limit_s, "--json", "name,nameWithOwner,description,isFork,isPrivate,isArchived,stargazerCount,forkCount,primaryLanguage,updatedAt,pushedAt,url,parent"]);
        gh(ctx, &args).and_then(|v| list(&v, owner_arg.unwrap_or("you"), limit)).map(|mut data| {
            // Their last year, as GitHub's profile has it (an organisation has none).
            if let Data::List { activity, .. } = &mut data {
                let got = match owner_arg {
                    None => gh(ctx, &["api", "graphql", "-f", &format!("query=query {{ viewer {{ login {ACTIVITY} }} }}")]),
                    Some(o) => gh(ctx, &["api", "graphql", "-f", &format!("query=query($login: String!) {{ user(login: $login) {{ login {ACTIVITY} }} }}"), "-f", &format!("login={o}")]),
                };
                *activity = got.ok().and_then(|j| crate::github::activity(&j));
            }
            data
        })
    };
    match got {
        Ok(data) => {
            let s = Shown::new(data);
            (s.reply(), false, Some(s))
        }
        Err(e) => (e, true, None),
    }
}

// ------------------------------------------------------------------------------- drawing ---

/// GitHub's colour for a language (its own list's), else one of its own.
fn lang_colour(name: &str) -> u32 {
    match name {
        "Rust" => 0xdea584,
        "C" => 0x555555,
        "C++" => 0xf34b7d,
        "C#" => 0x178600,
        "Python" => 0x3572a5,
        "Shell" => 0x89e051,
        "JavaScript" => 0xf1e05a,
        "TypeScript" => 0x3178c6,
        "Go" => 0x00add8,
        "Java" => 0xb07219,
        "Kotlin" => 0xa97bff,
        "Swift" => 0xf05138,
        "Lua" => 0x000080,
        "HTML" => 0xe34c26,
        "CSS" => 0x563d7c,
        "QML" => 0x44a51c,
        "Makefile" => 0x427819,
        "CMake" => 0xda3434,
        "Meson" => 0x007800,
        "Zig" => 0xec915c,
        "Nix" => 0x7e7eff,
        "Vala" => 0xa56de2,
        "Assembly" => 0x6e4c13,
        "Dockerfile" => 0x384d54,
        "Ruby" => 0x701516,
        "PHP" => 0x4f5d95,
        "Objective-C" => 0x438eff,
        "Haskell" => 0x5e5086,
        "Dart" => 0x00b4ab,
        "Perl" => 0x0298c3,
        "PowerShell" => 0x012456,
        "GLSL" => 0x5686a5,
        "Vim Script" => 0x199f4b,
        "Emacs Lisp" => 0xc065db,
        "Jupyter Notebook" => 0xda5b0b,
        "Roff" => 0xecdebe,
        _ => {
            let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
            crate::theme::from_hsl((h % 360) as f64 / 360.0, 0.55, 0.55)
        }
    }
}

/// The wheel over the repositories' window: whether it scrolled.
pub fn scroll(s: &Shown, lines: f32) -> bool {
    s.scrolls.lock().is_ok_and(|mut v| v.wheel(0, lines))
}

/// A click: a part opened or shut, or all of them.
pub fn act(s: &Shown, a: crate::panel::Act) {
    let Ok(mut v) = s.flipped.lock() else { return };
    match a {
        crate::panel::Act::Fold(k) => crate::bars::flip(&mut v, k as usize),
        crate::panel::Act::All => {
            let starts = s.starts.lock().map(|st| st.clone()).unwrap_or_default();
            crate::bars::all(&starts, &mut v);
        }
        _ => {}
    }
}

/// The page a click opens (GitHub's only).
pub fn link(s: &Shown, k: u32) -> Option<&str> {
    s.links.get(k as usize).map(String::as_str).filter(|u| u.starts_with("https://github.com/"))
}

/// The panel over its band: the rows it needs (none if none of it is on screen).
pub fn draw(d: &mut Desk, band: &Band, s: &Shown, at: (f32, f32), cell: (f32, f32), mouse: (f32, f32), hits: &mut Vec<crate::panel::Hit>) -> Option<usize> {
    let (cw, ch) = cell;
    let x = at.0 + band.col as f32 * cw;
    let top = at.1 + band.row as f32 * ch;
    let full = band.cols as f32 * cw;
    // As wide as the conversation: no dead space beside it.
    let w = (full - d.u(10.0)).max(d.u(160.0));
    let mut h = None;
    for &(y0, y1) in &band.open {
        let clip = Rect::new(x - 2.0, at.1 + y0 as f32 * ch, full + 4.0, (y1 - y0) as f32 * ch);
        d.clip(Some(clip));
        let m = clip.contains(mouse.0, mouse.1).then_some(mouse);
        let mut hit = |r: Rect, act: crate::panel::Act| {
            let r = r.and(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                hits.push(crate::panel::Hit { r, block: band.block, act });
            }
        };
        h = Some(lay(d, s, x, top, w, m, &mut hit));
        d.clip(None);
    }
    h.map(|h| (h / ch).ceil() as usize)
}

/// A rounded label from `x`: its width.
fn tag(d: &mut Desk, x: f32, cy: f32, text: &str, c: u32) -> f32 {
    let l = d.look;
    let h = d.u(20.0);
    let w = d.width(text, desk::SMALL, false) + d.u(16.0);
    let r = Rect::new(x, (cy - h / 2.0).round(), w, h);
    d.frame(r, h / 2.0, desk::mix(l.card, c, 0.08), desk::mix(l.card, c, 0.35));
    d.text(r.x + d.u(8.0), cy, text, desk::SMALL, false, c);
    w
}

/// A fork's icon (two rings joined, down to one) from `x`, its middle at `cy`: its width.
fn fork_icon(d: &mut Desk, x: f32, cy: f32, c: u32) -> f32 {
    let (w, r, t) = (d.u(11.0), d.u(2.2).max(2.0), d.u(1.2).max(1.0));
    let (top, bottom) = (cy - d.u(4.0), cy + d.u(4.0));
    let (lx, rx, mx) = (x + r, x + w - r, x + w / 2.0);
    d.ring(lx, top, r, t, c);
    d.ring(rx, top, r, t, c);
    d.ring(mx, bottom, r, t, c);
    let join = cy - d.u(0.5);
    d.fill(Rect::new(lx - t / 2.0, top + r - t / 2.0, t, join - top - r + t), 0.0, c);
    d.fill(Rect::new(rx - t / 2.0, top + r - t / 2.0, t, join - top - r + t), 0.0, c);
    d.fill(Rect::new(lx - t / 2.0, join, rx - lx + t, t), 0.0, c);
    d.fill(Rect::new(mx - t / 2.0, join, t, bottom - r - join + t / 2.0), 0.0, c);
    w
}

/// A language's dot and name from `x`: its width.
fn language(d: &mut Desk, x: f32, cy: f32, name: &str, c: u32) -> f32 {
    let r = d.u(4.5);
    d.fill(Rect::new(x, (cy - r).round(), 2.0 * r, 2.0 * r), r, lang_colour(name));
    2.0 * r + d.u(6.0) + d.text(x + 2.0 * r + d.u(6.0), cy, name, desk::SMALL, false, c)
}

/// A contributions level's colour: GitHub's greens (its light or dark ones), none a faint square.
fn level_colour(l: &desk::Look, level: u8) -> u32 {
    const DARK: [u32; 4] = [0x0e4429, 0x006d32, 0x26a641, 0x39d353];
    const LIGHT: [u32; 4] = [0x9be9a8, 0x40c463, 0x30a14e, 0x216e39];
    match level {
        0 => desk::mix(l.card, l.fg, 0.08),
        k => (if l.light { LIGHT } else { DARK })[usize::from(k.min(4) - 1)],
    }
}

/// "Contributed to A, B and 15 other repositories", as words that wrap (a repository's name is
/// one, and a link: `link` the first's).
fn contributed(a: &Activity, link: usize) -> Vec<(String, Option<usize>)> {
    if a.top.is_empty() {
        return format!("{} commits in the last year.", thousands(a.commits)).split(' ').map(|w| (w.to_string(), None)).collect();
    }
    let others = a.repos.saturating_sub(a.top.len() as u64);
    let mut out: Vec<(String, Option<usize>)> = vec![("Contributed".into(), None), ("to".into(), None)];
    let n = a.top.len();
    for (k, t) in a.top.iter().enumerate() {
        // "A, B and C" when they're all; "A, B, C and 15 other repositories" when not.
        if k + 1 == n && k > 0 && others == 0 {
            out.push(("and".into(), None));
        }
        let comma = if others > 0 { k + 1 < n } else { k + 2 < n };
        out.push((format!("{}{}", t.0, if comma { "," } else { "" }), Some(link + k)));
    }
    if others > 0 {
        let rest = format!("and {others} other {}", if others == 1 { "repository" } else { "repositories" });
        out.extend(rest.split(' ').map(|w| (w.to_string(), None)));
    }
    out
}

/// Its best day, longest run of days with contributions, and the run up to today (or
/// yesterday, if there are none yet today).
fn streaks(a: &Activity) -> (Option<Day>, usize, usize) {
    let all: Vec<&Day> = a.weeks.iter().flatten().collect();
    let best = all.iter().filter(|d| d.count > 0).max_by_key(|d| (d.count, d.date)).map(|d| **d);
    let (mut longest, mut run) = (0, 0);
    for d in &all {
        run = if d.count > 0 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let skip = usize::from(all.last().is_some_and(|d| d.count == 0));
    let current = all.iter().rev().skip(skip).take_while(|d| d.count > 0).count();
    (best, longest, current)
}

/// "1 day", "23 days".
fn days(n: usize) -> String {
    format!("{n} day{}", if n == 1 { "" } else { "s" })
}

/// The year: a contributions calendar and what they were (beside it if there's room, else
/// under it), in the bar that holds them, from `y`. `link`: the first repository's link. Its
/// height.
#[allow(clippy::too_many_arguments)]
fn overview(d: &mut Desk, a: &Activity, link: usize, x: f32, y: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, crate::panel::Act)) -> f32 {
    let l = d.look;
    let (pad, gap) = (d.u(crate::bars::PAD), d.u(24.0));
    let bp = crate::report::pitch(d, desk::BODY);
    let lp = crate::report::pitch(d, desk::SMALL);
    let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
    // The calendar's squares as big as fill it; side by side with the rest if that still leaves
    // that room; the latest weeks only if even small ones won't fit.
    let label_w = d.width("Wed", desk::SMALL, false) + d.u(8.0);
    let (most, least, room) = (d.u(22.0), d.u(9.0), d.u(340.0));
    let all = a.weeks.len().max(1);
    // (At least as wide as its dates beside Less ■■■■■ More.)
    let least_w = 2.0 * pad + d.width("Mmm 00, 0000 – Mmm 00, 0000", desk::SMALL, false) + d.u(150.0);
    let fit = (w - 2.0 * pad - label_w) / all as f32;
    let cal_need = (2.0 * pad + label_w + all as f32 * most).max(least_w);
    let beside = fit > most && w - cal_need - gap >= room;
    let col = if beside { most } else { fit.max(least) };
    let shown = (((w - 2.0 * pad - label_w) / col).floor() as usize).clamp(1, all).min(a.weeks.len());
    let weeks = &a.weeks[a.weeks.len() - shown..];
    let cal_w = if beside { cal_need } else { w };
    let sq = (col * 0.8).round();
    let top = y + d.u(6.0);
    let cal_h = lp + 6.0 * col + sq + d.u(10.0) + lp;
    // What they were: where to, then each kind as a bar.
    let (ax, aw) = if beside { (x + cal_w - pad + gap, w - cal_w + pad - gap) } else { (x, w) };
    let kinds = [("Commits", a.commits), ("Pull requests", a.prs), ("Issues", a.issues), ("Code reviews", a.reviews)];
    let of: u64 = kinds.iter().map(|k| k.1).sum();
    let row_h = d.u(28.0);
    let words = contributed(a, link);
    let space = d.width(" ", desk::BODY, false);
    // The words laid from (x0, y0) within `w0`, drawn if `draw`: their height.
    let flow = |d: &mut Desk, x0: f32, y0: f32, w0: f32, draw: bool, hit: &mut dyn FnMut(Rect, crate::panel::Act)| -> f32 {
        let (mut px, mut py) = (x0, y0);
        for (t, to) in &words {
            let tw = d.width(t, desk::BODY, to.is_some());
            if px > x0 && px + tw > x0 + w0 {
                (px, py) = (x0, py + bp);
            }
            if draw {
                let cy = py + bp / 2.0;
                match to {
                    Some(k) => {
                        let name = t.trim_end_matches(',');
                        let nw = d.width(name, desk::BODY, true);
                        let q = Rect::new(px, py, nw, bp);
                        let c = if under(&q) { l.fg } else { l.accent };
                        d.text(px, cy, name, desk::BODY, true, c);
                        if name.len() < t.len() {
                            d.text(px + nw, cy, ",", desk::BODY, false, l.dim);
                        }
                        if under(&q) {
                            d.fill(Rect::new(px, (cy + bp * 0.32).round(), nw, d.u(1.0).max(1.0)), 0.0, c);
                        }
                        hit(q, crate::panel::Act::Link(*k as u32));
                    }
                    None => {
                        d.text(px, cy, t, desk::BODY, false, l.dim);
                    }
                }
            }
            px += tw + space;
        }
        py + bp - y0
    };
    // Its best day and streaks, in words: what each is, and how many.
    let (best, longest, current) = streaks(a);
    let mut figs: Vec<(String, String)> = Vec::new();
    if let Some(b) = best {
        figs.push(("Best day".into(), format!("{} on {}", thousands(u64::from(b.count)), b.date.strftime("%b %-d"))));
    }
    figs.push(("Longest streak".into(), days(longest)));
    figs.push(("Current streak".into(), days(current)));
    let fig_w: Vec<f32> = figs.iter().map(|(k, v)| d.width(k, desk::BODY, false) + space + d.width(v, desk::BODY, true)).collect();
    let fig_gap = d.u(22.0);
    let figs_lines = |w0: f32| {
        let (mut lines, mut used) = (1, 0.0);
        for fw in &fig_w {
            if used > 0.0 && used + fw > w0 {
                (lines, used) = (lines + 1, 0.0);
            }
            used += fw + fig_gap;
        }
        lines
    };
    let words_h = flow(d, ax + pad, 0.0, aw - 2.0 * pad, false, &mut |_, _| {});
    let figs_h = d.u(8.0) + figs_lines(aw - 2.0 * pad) as f32 * bp;
    let act_h = words_h + d.u(8.0) + kinds.len() as f32 * row_h + figs_h;
    // The calendar.
    let ix = x + pad;
    let months_y = top;
    let gx = ix + label_w;
    let gy = months_y + lp;
    // Months, where each starts (none crowding the next).
    let mut marks: Vec<(usize, jiff::civil::Date)> = Vec::new();
    for (k, wk) in weeks.iter().enumerate() {
        let first = wk[0].date;
        if k == 0 || weeks[k - 1][0].date.month() != first.month() {
            marks.push((k, first));
        }
    }
    let crowd = (d.width("Mmm", desk::SMALL, false) / col).ceil() as usize + 1;
    for (n, &(k, date)) in marks.iter().enumerate() {
        if marks.get(n + 1).is_some_and(|&(next, _)| next - k < crowd) {
            continue;
        }
        d.text((gx + k as f32 * col).round(), months_y + lp / 2.0, &date.strftime("%b").to_string(), desk::SMALL, false, l.dim);
    }
    for (row, name) in [(1.0, "Mon"), (3.0, "Wed"), (5.0, "Fri")] {
        d.text(ix, gy + row * col + sq / 2.0, name, desk::SMALL, false, l.dim);
    }
    let mut hovered: Option<Day> = None;
    let rad = (sq * 0.22).round();
    for (k, wk) in weeks.iter().enumerate() {
        for day in wk {
            let q = Rect::new((gx + k as f32 * col).round(), (gy + f32::from(day.weekday) * col).round(), sq, sq);
            if under(&q) {
                hovered = Some(*day);
                let o = d.u(1.5);
                d.fill(Rect::new(q.x - o, q.y - o, q.w + 2.0 * o, q.h + 2.0 * o), rad + o, l.fg);
            }
            d.fill(q, rad, level_colour(&l, day.level));
        }
    }
    // The day under the pointer (else the year's dates), and Less ■■■■■ More.
    let by = gy + 6.0 * col + sq + d.u(10.0) + lp / 2.0;
    let said = match hovered {
        Some(day) => {
            let when = day.date.strftime("%A, %b %-d, %Y");
            match day.count {
                0 => format!("No contributions on {when}"),
                1 => format!("1 contribution on {when}"),
                n => format!("{} contributions on {when}", thousands(u64::from(n))),
            }
        }
        None => match (weeks.first().and_then(|w| w.first()), weeks.last().and_then(|w| w.last())) {
            (Some(a0), Some(z)) => format!("{} – {}", a0.date.strftime("%b %-d, %Y"), z.date.strftime("%b %-d, %Y")),
            _ => String::new(),
        },
    };
    let lsq = sq.min(d.u(11.0));
    let mut lx = x + cal_w - pad - d.width("More", desk::SMALL, false);
    d.text(lx, by, "More", desk::SMALL, false, l.dim);
    for level in (0..5).rev() {
        lx -= lsq + d.u(3.0);
        d.fill(Rect::new(lx, (by - lsq / 2.0).round(), lsq, lsq), (lsq * 0.22).round(), level_colour(&l, level));
    }
    let lw = d.width("Less", desk::SMALL, false);
    lx -= d.u(5.0) + lw;
    d.text(lx, by, "Less", desk::SMALL, false, l.dim);
    let said = d.fit(&said, desk::SMALL, false, (lx - d.u(12.0) - ix).max(d.u(40.0)));
    d.text(ix, by, &said, desk::SMALL, false, if hovered.is_some() { l.fg } else { l.dim });
    // What they were.
    let at = if beside { top } else { top + cal_h + d.u(14.0) };
    let words_h = flow(d, ax + pad, at, aw - 2.0 * pad, true, hit);
    let mut ry = at + words_h + d.u(8.0);
    let label_col = kinds.iter().map(|k| d.width(k.0, desk::BODY, false)).fold(0.0, f32::max) + d.u(16.0);
    let value_col = kinds.iter().map(|k| d.width(&format!("{} · {}", thousands(k.1), share(k.1, of)), desk::BODY, false)).fold(0.0, f32::max) + d.u(14.0);
    for (k, (name, n)) in kinds.iter().enumerate() {
        let cy = ry + row_h / 2.0;
        d.text(ax + pad, cy, name, desk::BODY, false, l.fg);
        let (bx, bw, bh) = (ax + pad + label_col, (aw - 2.0 * pad - label_col - value_col).max(d.u(20.0)), d.u(8.0));
        d.fill(Rect::new(bx, (cy - bh / 2.0).round(), bw, bh), bh / 2.0, desk::mix(l.card, l.fg, 0.1));
        if *n > 0 {
            let fw = bw * *n as f32 / of.max(1) as f32;
            d.fill(Rect::new(bx, (cy - bh / 2.0).round(), fw.max(bh), bh), bh / 2.0, if k == 0 { level_colour(&l, 3) } else { l.accent });
        }
        d.text_right(ax + aw - pad, cy, &format!("{} · {}", thousands(*n), share(*n, of)), desk::BODY, false, if *n > 0 { l.fg } else { l.dim });
        ry += row_h;
    }
    let (mut fx, mut fy) = (ax + pad, ry + d.u(8.0));
    for ((k, v), fw) in figs.iter().zip(&fig_w) {
        if fx > ax + pad && fx + fw > ax + aw - pad {
            (fx, fy) = (ax + pad, fy + bp);
        }
        let cy = fy + bp / 2.0;
        let kw = d.text(fx, cy, k, desk::BODY, false, l.dim);
        d.text(fx + kw + space, cy, v, desk::BODY, true, l.fg);
        fx += fw + fig_gap;
    }
    let h = if beside { cal_h.max(act_h) } else { cal_h + d.u(14.0) + act_h };
    top + h + d.u(12.0) - y
}

/// A bar's state as it's drawn: its click's number, title, count, words at its end, glimpse, and
/// whether it starts open.
struct Part {
    id: usize,
    title: &'static str,
    count: usize,
    tail: Vec<(String, u32)>,
    preview: String,
    open: bool,
}

/// The panel drawn from (x, top), `w` wide: its height.
fn lay(d: &mut Desk, s: &Shown, x: f32, top: f32, w: f32, mouse: Option<(f32, f32)>, hit: &mut dyn FnMut(Rect, crate::panel::Act)) -> f32 {
    use crate::bars;
    use crate::panel::Act;
    let l = d.look;
    let pad = d.u(bars::PAD);
    let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
    let now = jiff::Timestamp::now().as_second();
    let ago = |t: i64| if t > 0 { crate::gitview::ago(t, now) } else { String::new() };
    let n = count;
    let soft = desk::mix(l.fg, l.dim, 0.3);
    let flipped: Vec<usize> = s.flipped.lock().map(|v| v.clone()).unwrap_or_default();
    let mut y = top;
    // The header, then its parts.
    let (status, summary, parts): (Option<(&str, u32)>, bars::Words, Vec<Part>) = match &s.data {
        Data::List { owner, repos, cut, activity } => {
            let stars: u64 = repos.iter().map(|r| r.stars).sum();
            let forks: u64 = repos.iter().map(|r| r.forks).sum();
            let summary = vec![(owner.clone(), l.fg), (format!("{}{}, {}, {}", if *cut { "latest " } else { "" }, n(repos.len() as u64, "repository"), n(stars, "star"), n(forks, "fork")), l.dim)];
            let mut parts = Vec::new();
            if let Some(a) = activity {
                let kinds = [(a.commits, "commit"), (a.prs, "pull request"), (a.issues, "issue"), (a.reviews, "code review")];
                let said: Vec<String> = kinds.iter().filter(|k| k.0 > 0).map(|&(k, one)| n(k, one)).collect();
                let tail = vec![(format!("{} in the last year", thousands(a.total)), soft)];
                parts.push(Part { id: 0, title: "Contributions", count: 0, tail, preview: said.join("  ·  "), open: true });
            }
            if !repos.is_empty() {
                let names: Vec<&str> = repos.iter().take(6).map(|r| r.name.as_str()).collect();
                parts.push(Part { id: 1, title: "Repositories", count: repos.len(), tail: Vec::new(), preview: names.join(", "), open: true });
            }
            (None, summary, parts)
        }
        Data::One(dt) => {
            let r = &dt.repo;
            let status = if r.archived {
                ("Archived", l.err)
            } else if r.private {
                ("Private", l.warn)
            } else {
                ("Public", l.accent)
            };
            let mut summary: Vec<(String, u32)> = Vec::new();
            if !r.description.is_empty() {
                summary.push((r.description.clone(), l.fg));
            }
            summary.push((format!("{}, {}, {} watching", n(r.stars, "star"), n(r.forks, "fork"), dt.watchers), l.fg));
            summary.push((n(dt.issues, "open issue"), if dt.issues > 0 { l.warn } else { l.dim }));
            summary.push((n(dt.prs, "open pull request"), if dt.prs > 0 { l.accent } else { l.dim }));
            if let Some((t, when)) = &dt.release {
                summary.push((format!("{t} released {}", ago(*when)), l.ok));
            }
            let mut facts = Vec::new();
            if let Some(p) = &r.parent {
                facts.push(format!("fork of {p}"));
            }
            if let Some(lic) = &dt.license {
                facts.push(lic.clone());
            }
            if !dt.branch.is_empty() {
                facts.push(format!("{} branch", dt.branch));
            }
            if dt.size_kb > 0 {
                facts.push(if dt.size_kb >= 1024 { format!("{:.1} MB", dt.size_kb as f64 / 1024.0) } else { format!("{} KB", dt.size_kb) });
            }
            facts.push(format!("pushed {}", ago(r.when)));
            summary.push((facts.join(", "), l.dim));
            if !dt.topics.is_empty() {
                summary.push((dt.topics.join(", "), l.accent));
            }
            let mut parts = Vec::new();
            if !dt.languages.is_empty() {
                let total: u64 = dt.languages.iter().map(|l| l.1).sum::<u64>().max(1);
                let said: Vec<String> = dt.languages.iter().take(6).map(|(lang, b)| format!("{lang} {}", percent(*b, total))).collect();
                parts.push(Part { id: 0, title: "Languages", count: dt.languages.len(), tail: Vec::new(), preview: said.join("  ·  "), open: false });
            }
            if !dt.commits.is_empty() {
                let first = dt.commits.first().map_or(String::new(), |c| format!("{}  {}", c.message, ago(c.when)));
                parts.push(Part { id: 1, title: "Recent commits", count: dt.commits.len(), tail: Vec::new(), preview: first, open: true });
            }
            if !dt.runs.is_empty() {
                let (ok, bad) = (dt.runs.iter().filter(|r| r.ok == Some(true)).count(), dt.runs.iter().filter(|r| r.ok == Some(false)).count());
                let going = dt.runs.len() - ok - bad;
                let mut tail = Vec::new();
                if bad > 0 {
                    tail.push((format!("{bad} failed"), l.err));
                }
                if going > 0 {
                    tail.push((format!("{going} running"), l.accent));
                }
                if ok > 0 {
                    tail.push((format!("{ok} passed"), l.ok));
                }
                let names: Vec<&str> = dt.runs.iter().map(|r| r.workflow.as_str()).collect();
                parts.push(Part { id: 2, title: "Workflow runs", count: dt.runs.len(), tail, preview: names.join(", "), open: bad > 0 });
            }
            (Some(status), summary, parts)
        }
    };
    let starts: Vec<(usize, bool)> = parts.iter().map(|p| (p.id, p.open)).collect();
    if let Ok(mut v) = s.starts.lock() {
        v.clone_from(&starts);
    }
    let right = bars::buttons(d, x + w, y + d.u(2.0), &[("Open on GitHub", Act::Link(0))], mouse, hit);
    let right = bars::all_button(d, x + d.u(160.0), right, y + d.u(2.0), &starts, &flipped, mouse, hit);
    y = bars::header(d, x, y, w, right, status, &summary) + d.u(8.0);
    if parts.is_empty() {
        return y - top;
    }
    fn bar_of<'a>(j: usize, p: &'a Part, flipped: &[usize]) -> bars::Bar<'a> {
        bars::Bar {
            title: p.title,
            sub: "",
            count: p.count,
            worst: None,
            tail: &p.tail,
            preview: &p.preview,
            hue: bars::HUES[j % bars::HUES.len()],
            open: p.open != flipped.contains(&p.id),
            folds: true,
        }
    }
    let lead = {
        let bs: Vec<bars::Bar> = parts.iter().enumerate().map(|(j, p)| bar_of(j, p, &flipped)).collect();
        bars::lead(d, &bs, w)
    };
    let mark = d.ops.len();
    let card_top = y;
    let (ix, ir) = (x + pad, x + w - pad);
    for (j, p) in parts.iter().enumerate() {
        let b = bar_of(j, p, &flipped);
        let (q, ny) = bars::bar(d, &b, x, y, w, lead, mouse);
        hit(q, Act::Fold(p.id as u16));
        y = ny;
        if !b.open {
            continue;
        }
        y += d.u(4.0);
        match (&s.data, p.id) {
            (Data::List { activity: Some(a), repos, .. }, 0) => y += overview(d, a, 1 + repos.len(), x, y, w, mouse, hit),
            (Data::List { repos, .. }, _) => {
                // As many as SHOWN in a window the wheel scrolls; the clicks in it gathered for it.
                let shown = repos.len();
                let long = shown > SHOWN + 1;
                let off = if long { s.scrolls.lock().map_or(0.0, |v| v.off(0, d.s)) } else { 0.0 };
                let win_top = y;
                let mark = d.ops.len();
                let mut inner: Vec<(Rect, Act)> = Vec::new();
                let mouse = if long { mouse.filter(|&(_, my)| my >= win_top) } else { mouse };
                let under = |r: &Rect| mouse.is_some_and(|(mx, my)| r.contains(mx, my));
                let mut cut = None;
                y -= off;
                // The right-hand columns: language, stars, forks, when; as wide as their widest.
                let when_w = repos[..shown].iter().map(|r| d.width(&ago(r.when), desk::SMALL, false)).fold(0.0, f32::max);
                let lang_w = repos[..shown].iter().filter_map(|r| r.language.as_deref()).map(|n| d.width(n, desk::SMALL, false) + d.u(15.0)).fold(0.0, f32::max);
                let star_w = d.width("★ 0000", desk::SMALL, false);
                let x_when = ir - when_w;
                let x_fork = x_when - d.u(18.0) - star_w * 0.8;
                let x_star = x_fork - d.u(10.0) - star_w;
                let x_lang = x_star - d.u(14.0) - lang_w;
                let wide = x_lang > ix + d.u(260.0);
                let tx = ix + d.u(18.0);
                for (k, r) in repos[..shown].iter().enumerate() {
                    let below = r.line();
                    let rh = if below.is_empty() { d.u(30.0) } else { d.u(48.0) };
                    let q = Rect::new(x + d.u(5.0), y, w - d.u(10.0), rh);
                    if under(&q) {
                        d.fill(q, d.u(7.0), l.hover);
                    }
                    inner.push((q, Act::Link(k as u32 + 1)));
                    let line1 = if below.is_empty() { y + rh / 2.0 } else { y + d.u(15.0) };
                    let name_room = if wide { x_lang - d.u(16.0) } else { ir - when_w - d.u(16.0) } - tx;
                    let name = d.fit(&r.name, desk::BODY, true, name_room.max(d.u(40.0)));
                    let mut nx = tx + d.text(tx, line1, &name, desk::BODY, true, l.accent) + d.u(8.0);
                    for (on, t, c) in [(r.private, "Private", l.warn), (r.fork, "Fork", l.dim), (r.archived, "Archived", l.err)] {
                        if on && nx + d.u(70.0) < tx + name_room {
                            nx += tag(d, nx, line1, t, c) + d.u(6.0);
                        }
                    }
                    if !below.is_empty() {
                        let room = if wide { x_lang - d.u(16.0) } else { ir } - tx;
                        let t = d.fit(&below, desk::SMALL, false, room);
                        d.text(tx, y + d.u(34.0), &t, desk::SMALL, false, l.dim);
                    }
                    if wide {
                        if let Some(lang) = &r.language {
                            language(d, x_lang, line1, lang, l.dim);
                        }
                        d.text(x_star, line1, &format!("★ {}", r.stars), desk::SMALL, false, if r.stars > 0 { l.fg } else { l.dim });
                        let c = if r.forks > 0 { l.fg } else { l.dim };
                        let iw = fork_icon(d, x_fork, line1, c);
                        d.text(x_fork + iw + d.u(5.0), line1, &r.forks.to_string(), desk::SMALL, false, c);
                    }
                    d.text_right(ir, line1, &ago(r.when), desk::SMALL, false, l.dim);
                    y += rh;
                    if k + 1 == SHOWN {
                        cut = Some(y);
                    }
                }
                match cut.filter(|_| long) {
                    Some(c) => {
                        let full = y - (win_top - off);
                        let view = c - (win_top - off);
                        bars::window(d, mark, Rect::new(x, win_top, w, view), full, off, inner, 0, hit);
                        if let Ok(mut v) = s.scrolls.lock() {
                            v.room(0, full - view, d.s);
                        }
                        y = win_top + view;
                    }
                    None => inner.into_iter().for_each(|(r, a)| hit(r, a)),
                }
            }
            (Data::One(dt), 0) => {
                // A strip of them, by bytes, and their shares.
                let total: u64 = dt.languages.iter().map(|l| l.1).sum::<u64>().max(1);
                let (lx0, iw) = (ix + d.u(18.0), w - 2.0 * pad - d.u(18.0));
                y += d.u(6.0);
                let bh = d.u(10.0);
                d.fill(Rect::new(lx0, y, iw, bh), bh / 2.0, desk::mix(l.card, l.fg, 0.1));
                // Square pieces between round ends: the first's and last's colours.
                let (lo, hi) = (lx0 + bh / 2.0, lx0 + iw - bh / 2.0);
                if let (Some((first, _)), Some((last, _))) = (dt.languages.first(), dt.languages.last()) {
                    d.fill(Rect::new(lx0, y, bh, bh), bh / 2.0, lang_colour(first));
                    d.fill(Rect::new(lx0 + iw - bh, y, bh, bh), bh / 2.0, lang_colour(last));
                }
                let mut bx = lx0;
                for (lang, bytes) in &dt.languages {
                    let sw = iw * *bytes as f32 / total as f32;
                    let (a, b) = (bx.max(lo), (bx + sw).min(hi));
                    if b - a >= 0.5 {
                        d.fill(Rect::new(a, y, (b - a).max(1.0), bh), 0.0, lang_colour(lang));
                    }
                    bx += sw;
                }
                y += bh + d.u(10.0);
                let mut lx = lx0;
                let lp = crate::report::pitch(d, desk::SMALL);
                for (lang, bytes) in &dt.languages {
                    let label = percent(*bytes, total);
                    let lw = d.width(lang, desk::SMALL, true) + d.width(&label, desk::SMALL, false) + d.u(15.0 + 6.0 + 22.0);
                    if lx + lw > lx0 + iw && lx > lx0 {
                        lx = lx0;
                        y += lp;
                    }
                    let cy = y + lp / 2.0;
                    let dot = d.u(4.5);
                    d.fill(Rect::new(lx, (cy - dot).round(), 2.0 * dot, 2.0 * dot), dot, lang_colour(lang));
                    let mut tx = lx + 2.0 * dot + d.u(6.0);
                    tx += d.text(tx, cy, lang, desk::SMALL, true, l.fg) + d.u(6.0);
                    d.text(tx, cy, &label, desk::SMALL, false, l.dim);
                    lx += lw;
                }
                y += lp + d.u(4.0);
            }
            (Data::One(dt), 1) => {
                // A click opens one.
                let tx = ix + d.u(18.0);
                let sha_w = d.width("0000000", desk::SMALL, false) + d.u(14.0);
                let meta_w = dt.commits.iter().map(|c| d.width(&format!("{} · {}", c.author, ago(c.when)), desk::SMALL, false)).fold(0.0, f32::max).min(w * 0.35);
                for (k, c) in dt.commits.iter().enumerate() {
                    let rh = d.u(28.0);
                    let q = Rect::new(x + d.u(5.0), y, w - d.u(10.0), rh);
                    if under(&q) {
                        d.fill(q, d.u(7.0), l.hover);
                    }
                    hit(q, Act::Link(k as u32 + 1));
                    let cy = y + rh / 2.0;
                    d.text(tx, cy, &c.sha, desk::SMALL, false, l.dim);
                    let m = d.fit(&c.message, desk::BODY, false, ir - meta_w - d.u(16.0) - tx - sha_w);
                    d.text(tx + sha_w, cy, &m, desk::BODY, false, l.fg);
                    let meta = d.fit(&format!("{} · {}", c.author, ago(c.when)), desk::SMALL, false, meta_w);
                    d.text_right(ir, cy, &meta, desk::SMALL, false, l.dim);
                    y += rh;
                }
            }
            (Data::One(dt), _) => {
                // Passed, failed, running.
                let tx = ix + d.u(18.0);
                for run in &dt.runs {
                    let rh = d.u(28.0);
                    let cy = y + rh / 2.0;
                    let (m, c) = match run.ok {
                        Some(true) => ("✓", l.ok),
                        Some(false) => ("✗", l.err),
                        None => ("◐", l.accent),
                    };
                    bars::badge(d, tx + d.u(8.0), cy, m, c, d.u(8.0), desk::SMALL);
                    let when = ago(run.when);
                    let when_w = d.width(&when, desk::SMALL, false);
                    let mut rx = tx + d.u(26.0);
                    let wf = d.fit(&run.workflow, desk::BODY, true, (ir - when_w - rx) * 0.45);
                    rx += d.text(rx, cy, &wf, desk::BODY, true, l.fg) + d.u(10.0);
                    if !run.branch.is_empty() && rx + d.u(80.0) < ir - when_w {
                        rx += tag(d, rx, cy, &run.branch, l.dim) + d.u(10.0);
                    }
                    let t = d.fit(&run.title, desk::BODY, false, (ir - when_w - d.u(16.0) - rx).max(0.0));
                    d.text(rx, cy, &t, desk::BODY, false, soft);
                    d.text_right(ir, cy, &when, desk::SMALL, false, l.dim);
                    y += rh;
                }
            }
        }
        y += d.u(6.0);
    }
    y += d.u(4.0);
    bars::under_card(d, mark, Rect::new(x, card_top, w, y - card_top));
    y + d.u(6.0) - top
}

/// "98.1%", "<0.1%": a share of `total`.
fn percent(n: u64, total: u64) -> String {
    let pct = n as f64 * 100.0 / total.max(1) as f64;
    if pct < 0.1 { "<0.1%".to_string() } else { format!("{pct:.1}%") }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[{"description":"","forkCount":0,"isArchived":false,"isFork":false,"isPrivate":false,"name":"crud-code","nameWithOwner":"nine7nine/crud-code","parent":null,"primaryLanguage":{"name":"Rust"},"pushedAt":"2026-12-12T22:07:58Z","stargazerCount":0,"updatedAt":"2026-12-12T06:52:12Z","url":"https://github.com/nine7nine/crud-code","visibility":"PUBLIC"},{"description":"FFWebapps - Run any website as a native Linux app","forkCount":1,"isArchived":false,"isFork":true,"isPrivate":false,"name":"ffwebapps","nameWithOwner":"nine7nine/ffwebapps","parent":{"name":"upstream","owner":{"login":"someone"}},"primaryLanguage":{"name":"Rust"},"pushedAt":"2026-12-12T21:19:53Z","stargazerCount":3,"updatedAt":"2026-11-05T18:05:50Z","url":"https://github.com/nine7nine/ffwebapps"}]"#;
    const VIEW: &str = r#"{"defaultBranchRef":{"name":"main"},"description":"","diskUsage":6555,"forkCount":0,"isFork":false,"isPrivate":false,"issues":{"totalCount":2},"languages":[{"size":1849282,"node":{"name":"Rust"}},{"size":8005,"node":{"name":"Shell"}},{"size":28632,"node":{"name":"Python"}}],"latestRelease":{"name":"Crud-Code 0.4.0","tagName":"v0.4.0","url":"https://github.com/nine7nine/crud-code/releases/tag/v0.4.0","publishedAt":"2026-12-12T20:30:43Z"},"licenseInfo":{"key":"mit","name":"MIT License","nickname":""},"name":"crud-code","nameWithOwner":"nine7nine/crud-code","parent":null,"primaryLanguage":{"name":"Rust"},"pullRequests":{"totalCount":0},"pushedAt":"2026-12-12T22:07:58Z","repositoryTopics":null,"stargazerCount":4,"url":"https://github.com/nine7nine/crud-code","watchers":{"totalCount":1}}"#;
    const COMMITS: &str =
        r#"[{"sha":"6a0ce6f0123456789","commit":{"message":"Text colours and contrast\n\nMore.","author":{"name":"J","date":"2026-12-12T22:04:37Z"}},"author":{"login":"nine7nine"}}]"#;
    const RUNS: &str = r#"[{"conclusion":"success","createdAt":"2026-12-12T21:19:54Z","displayTitle":"pages build and deployment","headBranch":"main","status":"completed","workflowName":"pages-build-deployment"},{"conclusion":"","createdAt":"2026-12-12T21:20:54Z","displayTitle":"ci","headBranch":"dev","status":"in_progress","workflowName":"CI"}]"#;

    #[test]
    fn a_list_of_repositories_is_read_and_told_short() {
        let Ok(Data::List { owner, repos, cut, .. }) = list(LIST, "you", 30) else { panic!() };
        assert_eq!((owner.as_str(), repos.len(), cut), ("nine7nine", 2, false));
        assert_eq!((repos[1].stars, repos[1].fork, repos[1].parent.as_deref()), (3, true, Some("someone/upstream")));
        assert_eq!(repos[0].when, "2026-12-12T22:07:58Z".parse::<jiff::Timestamp>().unwrap().as_second(), "pushed, the later");
        let s = Shown::new(Data::List { owner, repos, cut, activity: None });
        assert_eq!(s.links, ["https://github.com/nine7nine", "https://github.com/nine7nine/crud-code", "https://github.com/nine7nine/ffwebapps"]);
        let said = s.reply();
        assert!(said.starts_with("Shown to the user: nine7nine's 2 repositories (3 stars in all, 1 of them forks). Most recently changed: crud-code, ffwebapps."), "{said}");
    }

    #[test]
    fn a_repository_is_read_with_its_commits_and_runs() {
        let Ok(Data::One(d)) = detail(VIEW, Some(COMMITS), Some(RUNS)) else { panic!() };
        assert_eq!((d.repo.stars, d.watchers, d.issues, d.prs, d.size_kb), (4, 1, 2, 0, 6555));
        assert_eq!(d.languages.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["Rust", "Python", "Shell"], "most first");
        assert_eq!((d.release.as_ref().map(|r| r.0.as_str()), d.license.as_deref()), (Some("v0.4.0"), Some("MIT License")));
        assert_eq!((d.commits[0].sha.as_str(), d.commits[0].message.as_str(), d.commits[0].author.as_str()), ("6a0ce6f", "Text colours and contrast", "nine7nine"));
        assert_eq!((d.runs[0].ok, d.runs[1].ok), (Some(true), None));
        let s = Shown::new(Data::One(d));
        assert_eq!(s.links[1], "https://github.com/nine7nine/crud-code/commit/6a0ce6f");
        let said = s.reply();
        assert!(said.contains("nine7nine/crud-code: 4 stars, 0 forks, 2 open issues, 0 open pull requests, latest release v0.4.0; Rust 98%"), "{said}");
        assert!(said.contains("last commit \"Text colours and contrast\"; last workflow run passed"), "{said}");
    }

    #[test]
    fn names_that_could_be_options_or_paths_are_refused() {
        assert!(name_ok("nine7nine/crud-code", true) && name_ok("crud-code", true) && name_ok("Vicinity-Team", false));
        for bad in ["--help", "-R", "a/b/c", "../x", "/etc", "a b", "a;b", ""] {
            assert!(!name_ok(bad, true), "{bad}");
        }
        assert!(!name_ok("a/b", false), "an owner has no slash");
        let (said, bad, _) = run(&serde_json::json!({"repo": "--version"}), &Ctx::default());
        assert!(bad && said.starts_with("Not a repository"), "{said}");
        assert_eq!(
            link(&Shown::new(Data::List { owner: "x".into(), repos: vec![Repo { url: "file:///etc/passwd".into(), ..Repo::default() }], cut: false, activity: None }), 1),
            None,
            "GitHub's pages only"
        );
    }

    #[test]
    fn a_work_tab_runs_gh_in_its_sandbox_as_its_own_login() {
        if crate::sandbox::which("bwrap").is_none() || crate::sandbox::which("gh").is_none() {
            return;
        }
        // The account's own gh folder (here, never logged in): not this desktop's login or tokens.
        let dir = std::env::temp_dir().join(format!("crud-gh-box-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bw: Vec<String> =
            ["--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]
                .map(String::from)
                .to_vec();
        bw.extend(["--bind".into(), dir.display().to_string(), dir.display().to_string(), "--unshare-net".into()]);
        let ctx = Ctx { sandbox: Some(bw), gh_dir: Some(dir.display().to_string()) };
        let (said, bad, shown) = run(&serde_json::json!({}), &ctx);
        assert!(bad && shown.is_none(), "{said}");
        assert_eq!(said, "This account isn't logged in to GitHub: log it in under Settings.");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const ACTIVITY_JSON: &str = r#"{"data":{"viewer":{"login":"nine7nine","contributionsCollection":{"totalCommitContributions":3142,"totalIssueContributions":1,"totalPullRequestContributions":5,"totalPullRequestReviewContributions":0,"totalRepositoriesWithContributedCommits":18,"contributionCalendar":{"totalContributions":3162,"weeks":[{"contributionDays":[{"date":"2026-11-29","contributionCount":0,"contributionLevel":"NONE","weekday":0},{"date":"2026-11-30","contributionCount":12,"contributionLevel":"FIRST_QUARTILE","weekday":1}]},{"contributionDays":[{"date":"2026-12-06","contributionCount":3,"contributionLevel":"FIRST_QUARTILE","weekday":0},{"date":"2026-12-12","contributionCount":84,"contributionLevel":"FOURTH_QUARTILE","weekday":6}]}]},"commitContributionsByRepository":[{"repository":{"nameWithOwner":"nine7nine/wine-nspa-src","url":"https://github.com/nine7nine/wine-nspa-src"},"contributions":{"totalCount":1734}},{"repository":{"nameWithOwner":"nine7nine/Wine-NSPA","url":"https://github.com/nine7nine/Wine-NSPA"},"contributions":{"totalCount":339}}]}}}}"#;

    #[test]
    fn someones_year_is_read_and_told() {
        let a = activity(ACTIVITY_JSON).expect("an activity");
        assert_eq!((a.total, a.commits, a.prs, a.issues, a.reviews, a.repos), (3162, 3142, 5, 1, 0, 18));
        assert_eq!((a.weeks.len(), a.weeks[1][1].count, a.weeks[1][1].level, a.weeks[1][1].weekday), (2, 84, 4, 6));
        assert_eq!(a.top.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["nine7nine/wine-nspa-src", "nine7nine/Wine-NSPA"]);
        let words: Vec<String> = contributed(&a, 3).into_iter().map(|w| w.0).collect();
        assert_eq!(words.join(" "), "Contributed to nine7nine/wine-nspa-src, nine7nine/Wine-NSPA and 16 other repositories");
        let all = Activity { repos: 2, ..a.clone() };
        assert_eq!(contributed(&all, 3).into_iter().map(|w| w.0).collect::<Vec<_>>().join(" "), "Contributed to nine7nine/wine-nspa-src and nine7nine/Wine-NSPA");
        assert!(activity(r#"{"data":{"user":null}}"#).is_none(), "an organisation has none");
        let (best, longest, current) = streaks(&a);
        assert_eq!((best.map(|b| b.count), longest, current), (Some(84), 3, 3), "Nov 30, Dec 6 and 12 run on in the calendar's order");
        assert_eq!((thousands(3162), thousands(999), thousands(1_234_567)), ("3,162".to_string(), "999".to_string(), "1,234,567".to_string()));
        assert_eq!((share(3142, 3148), share(5, 3148), share(1, 3148), share(0, 3148)), ("100%".to_string(), "0.2%".to_string(), "<0.1%".to_string(), "0%".to_string()));
        let Ok(Data::List { owner, repos, cut, .. }) = list(LIST, "you", 30) else { panic!() };
        let s = Shown::new(Data::List { owner, repos, cut, activity: Some(a) });
        assert_eq!(s.links[3], "https://github.com/nine7nine/wine-nspa-src", "after the repositories");
        let said = s.reply();
        assert!(said.contains(" 3,162 contributions in the last year (3142 commits, 5 pull requests, 1 issue, 0 reviews), most to nine7nine/wine-nspa-src, nine7nine/Wine-NSPA."), "{said}");
    }

    #[test]
    fn both_draw_and_say_what_they_should() {
        let mut f = desk::test_fonts();
        let look = desk::Look::new(&crate::theme::palette(&crate::theme::Appearance::default()));
        let with_year = || {
            let Ok(Data::List { owner, repos, cut, .. }) = list(LIST, "you", 30) else { panic!() };
            Data::List { owner, repos, cut, activity: activity(ACTIVITY_JSON) }
        };
        for (data, want) in [
            (list(LIST, "you", 30).unwrap(), vec!["nine7nine", "crud-code", "Fork", "★ 3", "Open on GitHub"]),
            (
                with_year(),
                vec![
                    "Contributions",
                    "3,162 in the last year",
                    "Mon",
                    "Less",
                    "More",
                    "Best day 84 on",
                    "Longest streak",
                    "Contributed",
                    "nine7nine/wine-nspa-src",
                    "Commits",
                    "3,142 · 100%",
                    "Nov 29, 2026 – Dec 12, 2026",
                ],
            ),
            (
                detail(VIEW, Some(COMMITS), Some(RUNS)).unwrap(),
                vec![
                    "Public 4 stars, 0 forks, 1 watching",
                    "2 open issues",
                    "0 open pull requests",
                    "v0.4.0 released",
                    "MIT License, main branch",
                    "Languages",
                    "Rust 98.1%",
                    "Recent commits",
                    "6a0ce6f",
                    "Workflow runs",
                    "1 running",
                ],
            ),
        ] {
            let s = Shown::new(data);
            let mut d = Desk::new(&mut f, look, 1.0);
            let mut links = 0;
            let h = lay(&mut d, &s, 0.0, 0.0, 900.0, None, &mut |_, a| links += usize::from(matches!(a, crate::panel::Act::Link(_))));
            let t: Vec<String> = d.ops.iter().filter_map(|o| if let desk::Op::Text { s, .. } = o { Some(s.clone()) } else { None }).collect();
            let said = t.join(" ");
            for w in want {
                assert!(said.contains(w), "{w} in {t:?}");
            }
            assert!(!t.iter().any(|s| s == "Stars" || s == "Open issues"), "no figures in boxes: {t:?}");
            assert!(h > 100.0 && links >= 2, "{h} {links}");
        }
    }
}
