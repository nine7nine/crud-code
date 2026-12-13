//! show_problems on a PowerShell script, module or manifest, checked without running it: what
//! PowerShell's parser says, PSScriptAnalyzer's findings, commands and parameters the modules
//! installed here don't have, and the Microsoft Graph permissions its Graph commands need (least
//! privileged) against what Connect-MgGraph asks for. Crud-Code knows none of that itself: pwsh is
//! asked (check.ps1, in the tab's sandbox, three questions at once), so the checks follow the
//! modules as they're updated, and one that's missing is said to be.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::*;

const SCRIPT: &str = include_str!("check.ps1");
/// What starts check.ps1's answer (a script's own output can't be mistaken for it).
const MARK: &str = "\u{1}CRUD-JSON ";
const MOST_TIME: Duration = Duration::from_secs(120);
/// Connect-MgGraph's ways of signing in as an app (its permissions are the app's, not scopes).
const APP_SIGN_IN: [&str; 7] = ["CertificateThumbprint", "CertificateSubjectName", "CertificateName", "Certificate", "ClientSecretCredential", "Identity", "EnvironmentVariable"];

/// A script, module or manifest: checked, not read as a log.
pub fn is_script(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ps1" | "psm1" | "psd1"))
}

/// check.ps1, asked `mode` about `path` (inside the sandbox, without the network): its answer.
fn ask(path: &Path, mode: &str, sandbox: Option<&[String]>) -> Result<Value, String> {
    let script = format!("$Path = '{}'; $Mode = '{mode}'\n{SCRIPT}", path.to_string_lossy().replace('\'', "''"));
    let pwsh = ["-NoProfile", "-NonInteractive", "-NoLogo", "-Command", &script];
    let mut cmd = match sandbox {
        None => {
            let mut c = Command::new("pwsh");
            c.args(pwsh);
            if let Some(dir) = path.parent() {
                c.current_dir(dir);
            }
            c
        }
        Some(args) => {
            let mut c = Command::new("bwrap");
            c.args(args).args(["--unshare-net", "--", "pwsh"]).args(pwsh);
            c
        }
    };
    cmd.env("NO_COLOR", "1").env("POWERSHELL_TELEMETRY_OPTOUT", "1").env("POWERSHELL_UPDATECHECK", "Off").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    crate::platform::die_with_parent(&mut cmd);
    let not_here = "PowerShell (pwsh) isn't installed here, so the script can't be checked.".to_string();
    let mut child = cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { not_here.clone() } else { format!("Couldn't run pwsh: {e}.") })?;
    let read = |s: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut s) = s {
                let _ = s.by_ref().take(32 << 20).read_to_end(&mut v);
            }
            v
        })
    };
    let out = read(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let deadline = Instant::now() + MOST_TIME;
    let done = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if !done {
        return Err(format!("pwsh didn't finish in {} s.", MOST_TIME.as_secs()));
    }
    let out = String::from_utf8_lossy(&out);
    match out.lines().rev().find_map(|l| l.strip_prefix(MARK)) {
        Some(j) => serde_json::from_str(j).map_err(|e| format!("pwsh's answer couldn't be read: {e}.")),
        None => {
            let err = String::from_utf8_lossy(&err);
            if err.contains("execvp pwsh") {
                return Err(not_here);
            }
            let said = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it said nothing");
            Err(format!("pwsh couldn't check it: {}", cut(said, 300)))
        }
    }
}

fn num(v: &Value, k: &str) -> u32 {
    v[k].as_u64().unwrap_or(0) as u32
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// A line of the script as drawn: tabs as four spaces.
fn shown(s: &str) -> String {
    s.replace('\t', "    ")
}

/// Its line, and under it what's meant marked ("~~~"), as compilers show them.
fn excerpt(src: &[&str], line: u32, col: u32, end_line: u32, end_col: u32) -> Vec<Line> {
    let Some(text) = line.checked_sub(1).and_then(|k| src.get(k as usize)) else { return Vec::new() };
    let w = line.to_string().len().max(3);
    let chars: Vec<char> = text.chars().collect();
    let start = (col.max(1) - 1) as usize;
    let end = if end_line == line && end_col > col { (end_col - 1) as usize } else { chars.len() };
    let width = |cs: &[char]| cs.iter().map(|c| if *c == '\t' { 4 } else { 1 }).sum::<usize>();
    let start = start.min(chars.len());
    let lead = width(&chars[..start]);
    let marks = width(&chars[start..end.clamp(start, chars.len())]).max(1);
    vec![
        Line { text: format!("{line:>w$} | {}", shown(text.trim_end())), place: None, code: true },
        Line { text: format!("{:>w$} | {}{}", "", " ".repeat(lead), "~".repeat(marks.min(200))), place: None, code: true },
    ]
}

/// Check `path` (a script, module or manifest): what's wrong in it, with the places in it.
pub fn check(path: &Path, sandbox: Option<&[String]>) -> Result<Found, String> {
    let (parsed, analyzed, graph) = std::thread::scope(|s| {
        let a = s.spawn(|| ask(path, "analyze", sandbox));
        let g = s.spawn(|| ask(path, "graph", sandbox));
        let p = ask(path, "parse", sandbox);
        (p, a.join().unwrap_or_else(|_| Err("the check failed".into())), g.join().unwrap_or_else(|_| Err("the check failed".into())))
    });
    let parsed = parsed?;
    if parsed["missing"].as_bool() == Some(true) {
        return Err(format!("Not found: {}.", path.display()));
    }
    if let Some(why) = parsed["failed"].as_str() {
        return Err(format!("PowerShell couldn't check it: {why}"));
    }
    let text = parsed["source"].as_str().unwrap_or("");
    let src: Vec<&str> = text.lines().collect();
    let file = path.to_string_lossy().into_owned();
    let at = |line: u32, col: u32| Some(Place { file: file.clone(), line: Some(line), col: (col > 0).then_some(col) });
    let mut found = Found { path: crate::config::tilde(path), tools: vec![Tool::PowerShell.short().to_string()], ..Found::default() };
    let mut out: Vec<Problem> = Vec::new();

    // PowerShell's parser.
    let parse = parsed["parse"].as_array().cloned().unwrap_or_default();
    for e in &parse {
        let (l, c) = (num(e, "line"), num(e, "col"));
        let mut p = Problem::new(Sev::Error, Tool::PowerShell, e["msg"].as_str().unwrap_or("").trim());
        p.code = e["id"].as_str().map(str::to_string);
        p.at = at(l, c);
        p.lines = excerpt(&src, l, c, num(e, "end_line"), num(e, "end_col"));
        out.push(p);
    }

    // Its commands: those not found here (together), and parameters they don't have.
    let commands = parsed["commands"].as_array().cloned().unwrap_or_default();
    let made: Vec<String> = strs(&parsed["dynamic"]);
    let mut missing: Vec<(String, Vec<(u32, u32)>)> = Vec::new();
    let mut unloadable: Vec<String> = Vec::new();
    for c in &commands {
        let name = c["name"].as_str().unwrap_or("");
        let (l, col) = (num(c, "line"), num(c, "col"));
        match c["kind"].as_str() {
            Some("missing") => match missing.iter_mut().find(|m| m.0.eq_ignore_ascii_case(name)) {
                Some(m) => m.1.push((l, col)),
                None => missing.push((name.to_string(), vec![(l, col)])),
            },
            Some("unloadable") => {
                let module = c["module"].as_str().filter(|m| !m.is_empty()).unwrap_or(name);
                if !unloadable.iter().any(|u| u == module) {
                    unloadable.push(module.to_string());
                    let mut p = Problem::new(Sev::Note, Tool::PowerShell, format!("{module} couldn't be loaded here, so {name}'s parameters weren't checked: {}", c["why"].as_str().unwrap_or("")));
                    p.at = at(l, col);
                    out.push(p);
                }
            }
            _ => {}
        }
        for b in c["bad"].as_array().into_iter().flatten() {
            let pn = b["name"].as_str().unwrap_or("");
            let matches = strs(&b["matches"]);
            let choices = strs(&c["choices"]);
            let (sev, msg) = if matches.len() > 1 {
                (Sev::Error, format!("-{pn} could be any of {}'s {}", name, matches.iter().map(|m| format!("-{m}")).collect::<Vec<_>>().join(", ")))
            } else {
                let refs: Vec<&str> = choices.iter().map(String::as_str).collect();
                let near = crate::filecheck::near_key(pn, &refs).map(|n| format!(" (did you mean -{n}?)")).unwrap_or_default();
                // (One that takes parameters of its own for some drives may take it.)
                let sev = if c["dynamic"].as_bool() == Some(true) { Sev::Warning } else { Sev::Error };
                (sev, format!("{name} has no parameter -{pn}{near}"))
            };
            let (bl, bc) = (num(b, "line"), num(b, "col"));
            let mut p = Problem::new(sev, Tool::PowerShell, msg);
            p.code = Some("parameter".into());
            p.at = at(bl, bc);
            p.lines = excerpt(&src, bl, bc, bl, bc + num(b, "len"));
            out.push(p);
        }
    }
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|m| m.0.as_str()).collect();
        let (sev, why) = if made.is_empty() {
            (Sev::Warning, "no command, function or alias of that name is in the modules installed here".to_string())
        } else {
            (Sev::Note, format!("not in the modules installed here; {} may make them when it connects, so they can't be checked", made.join(" or ")))
        };
        let one = missing.len() == 1;
        let mut p = Problem::new(sev, Tool::PowerShell, format!("{} {}: {why}", if one { "Not found:" } else { "Not found here:" }, names.join(", ")));
        p.code = Some("not found".into());
        let (fl, fc) = missing[0].1[0];
        p.at = at(fl, fc);
        for (name, places) in &missing {
            for &(l, c) in places {
                let text = src.get(l.saturating_sub(1) as usize).map(|t| shown(t.trim())).unwrap_or_default();
                p.lines.push(Line { text: format!("{name}: {}", cut(&text, 120)), place: at(l, c), code: false });
            }
        }
        out.push(p);
    }

    // PSScriptAnalyzer.
    match analyzed {
        Ok(a) if a["absent"].as_bool() == Some(true) => found.notes.push("PSScriptAnalyzer isn't installed here (Install-Module PSScriptAnalyzer), so its rules weren't checked.".into()),
        Ok(a) if a["failed"].is_string() => found.notes.push(format!("PSScriptAnalyzer couldn't run: {}", a["failed"].as_str().unwrap_or(""))),
        Ok(a) => {
            found.tools.push(Tool::ScriptAnalyzer.short().to_string());
            if let Some(s) = a["settings"].as_str() {
                found.notes.push(format!("PSScriptAnalyzer used the settings in {}.", crate::config::tilde(Path::new(s))));
            }
            for f in a["found"].as_array().into_iter().flatten() {
                // (The parser's errors are said once, by the parser.)
                let sev = match f["sev"].as_str().unwrap_or("") {
                    "ParseError" => continue,
                    "Error" => Sev::Error,
                    "Warning" => Sev::Warning,
                    _ => Sev::Note,
                };
                let (l, c) = (num(f, "line"), num(f, "col"));
                let mut p = Problem::new(sev, Tool::ScriptAnalyzer, f["msg"].as_str().unwrap_or("").trim());
                p.code = f["rule"].as_str().map(str::to_string);
                p.at = at(l, c);
                p.lines = excerpt(&src, l, c, num(f, "end_line"), num(f, "end_col"));
                if let Some(fix) = f["fix"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                    let first = fix.lines().next().unwrap_or("");
                    p.lines.push(Line { text: format!("fix: {}{}", cut(first, 200), if fix.lines().count() > 1 { " …" } else { "" }), place: None, code: false });
                }
                out.push(p);
            }
        }
        Err(e) => found.notes.push(format!("PSScriptAnalyzer couldn't run: {e}")),
    }

    // Microsoft Graph.
    let invoke = commands.iter().any(|c| c["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("Invoke-MgGraphRequest")));
    match graph {
        Ok(g) => {
            if !g["calls"].as_array().is_none_or(Vec::is_empty) {
                if g["absent"].as_bool() != Some(true) && !g["failed"].is_string() {
                    found.tools.push(Tool::Graph.short().to_string());
                }
                graph_needs(&g, &at, invoke || !made.is_empty(), &mut out, &mut found.notes);
            }
        }
        Err(e) => found.notes.push(format!("The Graph permissions couldn't be checked: {e}")),
    }

    // In the file's order; what's in no place last.
    out.sort_by_key(|p| p.at.as_ref().map_or((u32::MAX, 0), |a| (a.line.unwrap_or(0), a.col.unwrap_or(0))));
    found.problems = out;
    Ok(found)
}

/// One Graph command's call and what it needs.
struct Need {
    name: String,
    line: u32,
    col: u32,
    /// Least privileged (any one does).
    least: Vec<String>,
    /// Any of these does.
    any: Vec<String>,
    /// Of `least`, those an admin must consent to.
    admin: Vec<String>,
}

/// "{user-id}" → "UserId": the parameter a path's id is given by.
fn id_param(seg: &str) -> Option<String> {
    let inner = seg.strip_prefix('{')?.strip_suffix('}')?;
    Some(inner.split('-').filter(|w| !w.is_empty()).map(|w| w[..1].to_uppercase() + &w[1..]).collect())
}

/// The permissions its Graph commands need (from Find-MgGraphCommand, for the call's form: the
/// one whose ids it's given), against what Connect-MgGraph asks for. `open`: it may call Graph in
/// ways not seen (Invoke-MgGraphRequest), so no scope is said to be unneeded.
fn graph_needs(g: &Value, at: &dyn Fn(u32, u32) -> Option<Place>, open: bool, out: &mut Vec<Problem>, notes: &mut Vec<String>) {
    let connects = g["connects"].as_array().cloned().unwrap_or_default();
    let app = connects.iter().any(|c| strs(&c["used"]).iter().any(|u| APP_SIGN_IN.iter().any(|a| a.eq_ignore_ascii_case(u))));
    let token = connects.iter().any(|c| strs(&c["used"]).iter().any(|u| u.eq_ignore_ascii_case("AccessToken")));
    let kind = if app { "Application" } else { "DelegatedWork" };
    let asked: Vec<String> = connects.iter().filter(|c| c["has_scopes"].as_bool() == Some(true)).flat_map(|c| strs(&c["scopes"])).collect();
    let asked_at = connects.iter().find(|c| c["has_scopes"].as_bool() == Some(true)).or(connects.first()).map(|c| num(c, "line"));
    if g["absent"].as_bool() == Some(true) {
        notes.push("Find-MgGraphCommand (Microsoft.Graph.Authentication) isn't installed here, so the Graph permissions weren't checked.".into());
        return;
    }
    if let Some(why) = g["failed"].as_str() {
        notes.push(format!("The Graph permissions couldn't be checked: {why}"));
        return;
    }
    let found = g["found"].as_array().cloned().unwrap_or_default();
    let mut needs: Vec<Need> = Vec::new();
    let mut unlisted: Vec<String> = Vec::new();
    for c in g["calls"].as_array().into_iter().flatten() {
        let name = c["name"].as_str().unwrap_or("").to_string();
        let used = strs(&c["used"]);
        let forms: Vec<&Value> = found.iter().filter(|f| f["command"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&name))).collect();
        // The form called: the one with most of its ids given (then the fewest ids).
        let form = forms.iter().max_by_key(|f| {
            let ids: Vec<String> = f["uri"].as_str().unwrap_or("").split('/').filter_map(id_param).collect();
            let given = ids.iter().filter(|id| used.iter().any(|u| u.len() >= 2 && id.to_lowercase().starts_with(&u.to_lowercase()))).count();
            (given, std::cmp::Reverse(ids.len()))
        });
        let perms: Vec<&Value> = form.map(|f| f["perms"].as_array().into_iter().flatten().filter(|p| p["type"].as_str() == Some(kind)).collect()).unwrap_or_default();
        if perms.is_empty() {
            if !unlisted.contains(&name) {
                unlisted.push(name);
            }
            continue;
        }
        let pick = |least: bool| -> Vec<String> {
            let mut v: Vec<String> = Vec::new();
            for p in &perms {
                let n = p["name"].as_str().unwrap_or("").to_string();
                if (!least || p["least"].as_bool() == Some(true)) && !n.is_empty() && !v.contains(&n) {
                    v.push(n);
                }
            }
            v
        };
        let mut least = pick(true);
        if least.is_empty() {
            least = pick(false).into_iter().take(1).collect();
        }
        let admin = perms.iter().filter(|p| p["least"].as_bool() == Some(true) && p["admin"].as_bool() == Some(true)).filter_map(|p| p["name"].as_str()).map(str::to_string).collect();
        needs.push(Need { name, line: num(c, "line"), col: num(c, "col"), least, any: pick(false), admin });
    }
    let has = |v: &[String], s: &str| v.iter().any(|x| x.eq_ignore_ascii_case(s));
    // The fewest least-privileged ones that do for all: one each, shared where they can be.
    let mut want: Vec<String> = Vec::new();
    for n in &needs {
        if !n.least.iter().any(|l| has(&want, l)) {
            want.push(n.least[0].clone());
        }
    }
    let how = if app { "application permissions" } else { "delegated scopes" };
    let consent: Vec<&String> = want.iter().filter(|w| needs.iter().any(|n| has(&n.admin, w))).collect();
    let mut summary = if want.is_empty() {
        format!("No {how} are listed for its Graph commands")
    } else {
        format!(
            "Its Graph commands need {} ({how}, least privileged{})",
            want.join(", "),
            if consent.is_empty() { String::new() } else { format!("; admin consent for {}", consent.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
        )
    };
    if !asked.is_empty() && !app {
        summary.push_str(&format!("; Connect-MgGraph asks for {}", asked.join(", ")));
    } else if connects.is_empty() && !want.is_empty() {
        summary.push_str(&format!(": Connect-MgGraph -Scopes {} asks for them", want.iter().map(|w| format!("'{w}'")).collect::<Vec<_>>().join(",")));
    }
    let mut p = Problem::new(Sev::Note, Tool::Graph, summary.clone());
    p.at = asked_at.and_then(|l| at(l, 0));
    // A line a command (at its first call), with what it needs; its forms that need other
    // permissions, a line each.
    let mut listed: Vec<(&str, &[String])> = Vec::new();
    for n in &needs {
        let same = |m: &Need| m.name.eq_ignore_ascii_case(&n.name) && m.least == n.least;
        if listed.iter().any(|(name, least)| name.eq_ignore_ascii_case(&n.name) && *least == n.least.as_slice()) {
            continue;
        }
        listed.push((&n.name, &n.least));
        let calls = needs.iter().filter(|m| same(m)).count();
        let times = if calls > 1 { format!(" (×{calls})") } else { String::new() };
        p.lines.push(Line { text: format!("{}{times}: {}", n.name, n.least.join(" or ")), place: at(n.line, n.col), code: false });
    }
    if !unlisted.is_empty() {
        p.lines.push(Line { text: format!("No {how} listed for: {}", unlisted.join(", ")), place: None, code: false });
    }
    out.push(p);
    if app || token || asked.is_empty() {
        return;
    }
    // A call no scope asked for covers.
    let mut told: Vec<String> = Vec::new();
    for n in &needs {
        if n.any.iter().any(|a| has(&asked, a)) || has(&told, &n.name) {
            continue;
        }
        told.push(n.name.clone());
        let mut p = Problem::new(Sev::Warning, Tool::Graph, format!("{} needs {}, which Connect-MgGraph (line {}) doesn't ask for", n.name, n.least.join(" or "), asked_at.unwrap_or(0)));
        p.code = Some("scope".into());
        p.at = at(n.line, n.col);
        p.count = needs.iter().filter(|m| m.name == n.name).count();
        out.push(p);
    }
    if open || !unlisted.is_empty() {
        return;
    }
    // Scopes asked for that nothing needs, or that are more than what needs them does.
    for s in &asked {
        let users: Vec<&Need> = needs.iter().filter(|n| has(&n.any, s)).collect();
        let msg = if users.is_empty() {
            format!("{s} is asked for, but none of its Graph commands needs it")
        } else if users.iter().all(|n| !has(&n.least, s)) {
            let mut instead: Vec<String> = Vec::new();
            for n in &users {
                if !n.least.iter().any(|l| has(&instead, l) || has(&asked, l)) {
                    instead.push(n.least[0].clone());
                }
            }
            if instead.is_empty() {
                format!("{s} is more than its commands need: the other scopes asked for do")
            } else {
                format!("{s} is more than its commands need: {} would do", instead.join(", "))
            }
        } else {
            continue;
        };
        let mut p = Problem::new(Sev::Note, Tool::Graph, msg);
        p.code = Some("least privilege".into());
        p.at = asked_at.and_then(|l| at(l, 0));
        out.push(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn perm(name: &str, least: bool, admin: bool) -> Value {
        json!({"name": name, "type": "DelegatedWork", "least": least, "admin": admin})
    }

    /// What Find-MgGraphCommand says of two commands (Get-MgUser's two forms).
    fn listed() -> Value {
        json!([
            {"command": "Get-MgUser", "uri": "/users", "perms": [perm("User.ReadBasic.All", true, false), perm("User.Read.All", false, true), perm("Directory.Read.All", false, true)]},
            {"command": "Get-MgUser", "uri": "/users/{user-id}", "perms": [perm("User.Read", true, false), perm("User.Read.All", false, true)]},
            {"command": "Get-MgGroupMember", "uri": "/groups/{group-id}/members", "perms": [perm("GroupMember.ReadBasic.All", true, false), perm("GroupMember.Read.All", false, true), perm("Directory.Read.All", false, true)]},
        ])
    }

    fn needs(g: Value, open: bool) -> (Vec<Problem>, Vec<String>) {
        let at = |l: u32, c: u32| Some(Place { file: "/p/x.ps1".into(), line: Some(l), col: (c > 0).then_some(c) });
        let (mut out, mut notes) = (Vec::new(), Vec::new());
        graph_needs(&g, &at, open, &mut out, &mut notes);
        (out, notes)
    }

    #[test]
    fn graph_scopes_least_privileged_against_what_is_asked_for() {
        let calls = json!([
            {"name": "Get-MgUser", "line": 3, "col": 1, "used": ["All"]},
            {"name": "Get-MgGroupMember", "line": 4, "col": 1, "used": ["GroupId"]},
            {"name": "Get-MgGroupMember", "line": 9, "col": 5, "used": ["GroupId", "All"]},
            {"name": "Get-MgUser", "line": 11, "col": 1, "used": ["UserId"]},
        ]);
        let connects = json!([{"line": 2, "used": ["Scopes"], "has_scopes": true, "scopes": ["User.Read.All", "Directory.ReadWrite.All"]}]);
        let (out, notes) = needs(json!({"calls": calls, "connects": connects, "found": listed()}), false);
        assert!(notes.is_empty());
        // What they need, least privileged: a list's and a user's own form, and the group's.
        let sum = &out[0];
        assert_eq!((sum.sev, sum.at.as_ref().unwrap().line), (Sev::Note, Some(2)));
        assert!(sum.msg.starts_with("Its Graph commands need User.ReadBasic.All, GroupMember.ReadBasic.All, User.Read (delegated scopes"), "{}", sum.msg);
        assert_eq!(
            sum.lines.iter().map(|l| (l.text.as_str(), l.place.as_ref().unwrap().line.unwrap())).collect::<Vec<_>>(),
            [("Get-MgUser: User.ReadBasic.All", 3), ("Get-MgGroupMember (×2): GroupMember.ReadBasic.All", 4), ("Get-MgUser: User.Read", 11)]
        );
        // Get-MgGroupMember: nothing asked for covers it (once, counted).
        let miss: Vec<&Problem> = out.iter().filter(|p| p.sev == Sev::Warning).collect();
        assert_eq!(miss.len(), 1);
        assert_eq!(
            (miss[0].msg.as_str(), miss[0].count, miss[0].at.as_ref().unwrap().line),
            ("Get-MgGroupMember needs GroupMember.ReadBasic.All, which Connect-MgGraph (line 2) doesn't ask for", 2, Some(4))
        );
        // One asked for that nothing needs; one more than what needs it.
        let said: Vec<&str> = out.iter().filter(|p| p.code.as_deref() == Some("least privilege")).map(|p| p.msg.as_str()).collect();
        assert_eq!(said, ["User.Read.All is more than its commands need: User.ReadBasic.All, User.Read would do", "Directory.ReadWrite.All is asked for, but none of its Graph commands needs it"]);
        // Graph called in ways not seen: nothing's said to be unneeded.
        let (open, _) = needs(json!({"calls": calls, "connects": connects, "found": listed()}), true);
        assert!(!open.iter().any(|p| p.code.as_deref() == Some("least privilege")));
        // Signed in as an app: its permissions are the app's, so none are said to be missing.
        let app = json!([{"line": 2, "used": ["ClientId", "TenantId", "CertificateThumbprint"], "has_scopes": false, "scopes": []}]);
        let (out, _) = needs(json!({"calls": calls, "connects": app, "found": listed()}), false);
        assert_eq!(out.len(), 1);
        assert!(out[0].msg.starts_with("No application permissions are listed"), "{}", out[0].msg);
        // No Connect-MgGraph: what to ask for.
        let (out, _) = needs(json!({"calls": calls, "connects": [], "found": listed()}), false);
        assert!(out[0].msg.ends_with(": Connect-MgGraph -Scopes 'User.ReadBasic.All','GroupMember.ReadBasic.All','User.Read' asks for them"), "{}", out[0].msg);
        assert_eq!(out[0].at, None);
        // Find-MgGraphCommand missing, or failing: said, not guessed.
        let (out, notes) = needs(json!({"calls": calls, "absent": true}), false);
        assert!(out.is_empty() && notes[0].contains("isn't installed here"));
        let (out, notes) = needs(json!({"calls": calls, "failed": "Find-MgGraphCommand failed: Read-only file system"}), false);
        assert!(out.is_empty() && notes[0].ends_with("Read-only file system"));
    }

    #[test]
    fn the_line_with_what_is_meant_marked() {
        let src = ["Get-Thing -Al", "\tGet-ChildItem -Recursive ."];
        let l = excerpt(&src, 2, 16, 2, 26);
        assert_eq!(l[0].text, "  2 |     Get-ChildItem -Recursive .");
        assert_eq!(l[1].text, "    |                   ~~~~~~~~~~", "a tab is four spaces, as it's shown");
        // Past its end, or to another line: held to the line.
        assert_eq!(excerpt(&src, 1, 40, 1, 50)[1].text, "    |              ~");
        assert_eq!(excerpt(&src, 1, 11, 3, 1)[1].text, "    |           ~~~");
        assert!(excerpt(&src, 9, 1, 9, 2).is_empty());
    }

    #[test]
    fn it_checks_a_script_without_running_it() {
        if crate::sandbox::which("pwsh").is_none() {
            eprintln!("pwsh isn't installed: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("crud-pwsh-check.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ran = dir.join("ran");
        let script = dir.join("x.ps1");
        let body = format!(
            "New-Item -ItemType File -Path '{}' | Out-Null\nfunction Get-Mine {{ param($a) $a }}\nGet-Mine -a 1\nGet-ChildItem -Recursive .\nGet-NoSuchThing -Name x\nGet-NoSuchThing\nWrite-Output 'x' -NoEnumerat\n",
            ran.display()
        );
        std::fs::write(&script, body).unwrap();
        let broken = dir.join("broken.psm1");
        std::fs::write(&broken, "function Test-It {\n    param([string]$Name\n}\n").unwrap();
        let found = check(&script, None).expect("checked");
        assert!(!ran.exists(), "it was run");
        let msgs: Vec<(Sev, &str)> = found.problems.iter().map(|p| (p.sev, p.msg.as_str())).collect();
        assert!(msgs.contains(&(Sev::Warning, "Get-ChildItem has no parameter -Recursive (did you mean -Recurse?)")), "{msgs:?}");
        assert!(msgs.contains(&(Sev::Warning, "Not found: Get-NoSuchThing: no command, function or alias of that name is in the modules installed here")), "{msgs:?}");
        let nf = found.problems.iter().find(|p| p.code.as_deref() == Some("not found")).unwrap();
        assert_eq!((nf.at.as_ref().unwrap().line, nf.lines.len()), (Some(5), 2), "one, with both its places");
        // Its own function, and a parameter's unique start, are fine.
        assert!(!msgs.iter().any(|m| m.1.contains("Get-Mine") || m.1.contains("NoEnumerat")), "{msgs:?}");
        let p = found.problems.iter().find(|p| p.msg.contains("-Recursive")).unwrap();
        assert_eq!(p.lines[1].text.trim_start(), "|               ~~~~~~~~~~");
        // A syntax error, from PowerShell's parser, in a module.
        let b = check(&broken, None).expect("checked");
        assert!(b.problems.iter().any(|p| p.sev == Sev::Error && p.code.as_deref() == Some("MissingEndParenthesisInFunctionParameterList") && p.at.as_ref().unwrap().line == Some(2)));
        assert!(check(&dir.join("nope.ps1"), None).unwrap_err().starts_with("Not found"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
