//! show_system: this computer's state answered here (uptime, memory, disks, failed services, the
//! journal's errors, what could go from a disk), read from /proc and the system's own tools (df,
//! du, journalctl, systemctl) in the tab's sandbox, and shown as a report: the System area's engine.

use std::path::Path;

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__show_system";
const LIMIT: usize = 40;

pub fn definition() -> Value {
    json!({
        "name": "show_system",
        "description": "Answer questions about this Linux computer's state in Crud-Code, the app this conversation runs in, instead of running uptime, free, df, du, journalctl or systemctl yourself: one call reads them here and shows the answer to the user as a panel, and you get the facts back in short. Views: overview (uptime, load, memory, disks, failed services, this boot's errors); disk (filesystems, what could go under path (home if left out): caches, build folders, trash, the journal, and the biggest folders); journal (errors and warnings since a time, by service, with the latest; units narrows it, priority sets how bad); services (failed ones, system and user, or these units' state and latest log). The user sees the panel, so don't repeat it; answer from what you get back.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "view": {"type": "string", "enum": ["overview", "disk", "journal", "services"]},
                "path": {"type": "string", "description": "disk: the folder to look through (home if left out)."},
                "units": {"type": "array", "items": {"type": "string"}, "description": "journal, services: these units only (nginx.service, …)."},
                "since": {"type": "string", "description": "journal: since a date (2026-12-01) or how long ago (7d, 12h, 30min); left out: this boot."},
                "priority": {"type": "string", "enum": ["err", "warning", "notice", "info"], "description": "journal: this bad and worse (warning if left out)."},
                "limit": {"type": "integer", "description": "How many rows you get back at most (40 if left out)."}
            }
        }
    })
}

pub fn summary(input: &Value) -> String {
    let units = strings(input, "units");
    match view(input).as_str() {
        "disk" => input.get("path").and_then(Value::as_str).map(|p| crate::config::tilde(&crate::config::expand(p))).unwrap_or_else(|| "disks".into()),
        "journal" if !units.is_empty() => format!("journal: {}", units.join(", ")),
        "journal" => "the journal".into(),
        "services" if !units.is_empty() => units.join(", "),
        "services" => "services".into(),
        _ => "this computer".into(),
    }
}

fn view(input: &Value) -> String {
    match input.get("view").and_then(Value::as_str).map(str::trim) {
        Some(v) if !v.is_empty() => v.to_lowercase(),
        _ => "overview".into(),
    }
}

pub(crate) fn strings(input: &Value, k: &str) -> Vec<String> {
    input.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

pub fn run(input: &Value, cwd: &Path, sandbox: Option<&[String]>) -> (String, bool, Option<crate::report::Report>) {
    let limit = input.get("limit").and_then(Value::as_u64).map_or(LIMIT, |n| (n as usize).clamp(1, 300));
    let out = match view(input).as_str() {
        "overview" => overview(sandbox),
        "disk" => {
            let p = input.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty()).map(crate::config::expand).unwrap_or_else(crate::config::home);
            disk(&if p.is_absolute() { p } else { cwd.join(p) }, sandbox, limit)
        }
        "journal" => journal(input, sandbox, limit),
        "services" => services(&strings(input, "units"), sandbox),
        v => Err(format!("There's no view \u{201c}{v}\u{201d}: overview, disk, journal or services.")),
    };
    done(out)
}

/// A view's answer as the call's reply and its panel.
pub(crate) fn done(out: Result<(String, Value), String>) -> (String, bool, Option<crate::report::Report>) {
    match out {
        Ok((text, report)) => (format!("{text}\nShown to the user as a panel: don't repeat it; answer from this."), false, Some(crate::report::Report::new(&report))),
        Err(e) => (e, true, None),
    }
}

/// `prog` run here (in the sandbox, without the network), its output if any.
fn sh(prog: &str, args: &[&str], sandbox: Option<&[String]>, secs: u64) -> Result<String, String> {
    let (out, err, ok) = crate::packages::command(prog, args, sandbox, None, secs, &[], false)?;
    if !ok && out.trim().is_empty() {
        return Err(err.trim().lines().next().unwrap_or("it failed").to_string());
    }
    Ok(out)
}

fn n(k: usize, one: &str) -> String {
    format!("{k} {one}{}", if k == 1 { "" } else { "s" })
}

/// "3 days, 4 hours", "2 hours, 5 minutes", "40 seconds".
fn span(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    let p = |v: u64, w: &str| format!("{v} {w}{}", if v == 1 { "" } else { "s" });
    match (d, h, m) {
        (0, 0, 0) => p(secs, "second"),
        (0, 0, m) => p(m, "minute"),
        (0, h, m) => format!("{}, {}", p(h, "hour"), p(m, "minute")),
        (d, h, _) => format!("{}, {}", p(d, "day"), p(h, "hour")),
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

// ------------------------------------------------------------------------------- overview ---

struct Fs {
    target: String,
    size: u64,
    used: u64,
    avail: u64,
}

impl Fs {
    fn frac(&self) -> f64 {
        if self.size == 0 { 0.0 } else { self.used as f64 / (self.used + self.avail).max(1) as f64 }
    }
    fn status(&self) -> Option<&'static str> {
        match self.frac() {
            f if f >= 0.97 => Some("failed"),
            f if f >= 0.9 => Some("warning"),
            _ => None,
        }
    }
}

/// The filesystems with room to speak of (no tmpfs, overlays, squashfs or the like).
fn filesystems(sandbox: Option<&[String]>) -> Result<Vec<Fs>, String> {
    let out = sh("df", &["-B1", "--output=fstype,size,used,avail,target", "-x", "tmpfs", "-x", "devtmpfs", "-x", "efivarfs", "-x", "overlay", "-x", "squashfs", "-x", "ramfs"], sandbox, 15)?;
    let mut seen = std::collections::HashSet::new();
    let mut v: Vec<Fs> = out
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 5 || f[1] == "0" {
                return None;
            }
            Some(Fs { target: f[4..].join(" "), size: f[1].parse().ok()?, used: f[2].parse().ok()?, avail: f[3].parse().ok()? })
        })
        // One line per filesystem (a btrfs's subvolumes all say the same).
        .filter(|f| seen.insert((f.size, f.used)))
        .collect();
    v.sort_by(|a, b| a.target.cmp(&b.target));
    Ok(v)
}

fn fs_rows(fs: &[Fs]) -> Vec<Value> {
    fs.iter()
        .map(|f| {
            let used = json!({"text": format!("{} ({:.0}%)", crate::packages::size(f.used), f.frac() * 100.0), "bar": f.frac(), "status": f.status()});
            json!([f.target, crate::packages::size(f.size), used, crate::packages::size(f.avail)])
        })
        .collect()
}

fn meminfo() -> Vec<(String, u64)> {
    std::fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), v.split_whitespace().next()?.parse::<u64>().ok()? * 1024))
        })
        .collect()
}

/// Failed units: (system or user, name, description).
fn failed(sandbox: Option<&[String]>) -> Result<Vec<(&'static str, String, String)>, String> {
    let mut out = Vec::new();
    for (scope, extra) in [("system", None), ("user", Some("--user"))] {
        let mut args = vec!["list-units", "--state=failed", "--output=json", "--no-pager", "--all"];
        args.extend(extra);
        // One's own services may not be reachable (no user manager): the system's still count.
        let v: Value = match sh("systemctl", &args, sandbox, 10).map(|o| serde_json::from_str(&o)) {
            Ok(Ok(v)) => v,
            _ if scope == "user" => continue,
            Ok(Err(_)) => return Err("systemctl's list wasn't readable.".into()),
            Err(e) => return Err(e),
        };
        for u in v.as_array().into_iter().flatten() {
            let s = |k: &str| u.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            out.push((scope, s("unit"), s("description")));
        }
    }
    Ok(out)
}

fn overview(sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let up = std::fs::read_to_string("/proc/uptime").ok().and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0) as u64;
    let load: Vec<String> = std::fs::read_to_string("/proc/loadavg").unwrap_or_default().split_whitespace().take(3).map(str::to_string).collect();
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mem = meminfo();
    let get = |k: &str| mem.iter().find(|(n, _)| n == k).map_or(0, |e| e.1);
    let (total, avail, swap, swap_free) = (get("MemTotal"), get("MemAvailable"), get("SwapTotal"), get("SwapFree"));
    let used = total.saturating_sub(avail);
    let mfrac = if total > 0 { used as f64 / total as f64 } else { 0.0 };
    let fs = filesystems(sandbox);
    let failed = failed(sandbox);
    let errs = entries(&["-b", "-p", "err"], sandbox, 2000);

    let mut sections = Vec::new();
    let mut facts = Vec::new();
    let mut warn = mfrac >= 0.9;
    let mut bad = false;
    let mut rows = vec![json!(["Up", span(up)])];
    if load.len() == 3 {
        let l1: f64 = load[0].parse().unwrap_or(0.0);
        rows.push(json!(["Load", {"text": format!("{} · {} · {}  (1, 5, 15 minutes; {})", load[0], load[1], load[2], n(cores, "core")), "status": (l1 > cores as f64 * 1.5).then_some("warning")}]));
        facts.push(format!("load {} on {}", load[0], n(cores, "core")));
    }
    if total > 0 {
        rows.push(json!(["Memory", {"text": format!("{} of {} used", crate::packages::size(used), crate::packages::size(total)), "bar": mfrac, "status": (mfrac >= 0.9).then_some("warning")}]));
        facts.push(format!("memory {} of {} used", crate::packages::size(used), crate::packages::size(total)));
    }
    if swap > 0 {
        let su = swap.saturating_sub(swap_free);
        rows.push(json!(["Swap", {"text": format!("{} of {} used", crate::packages::size(su), crate::packages::size(swap)), "bar": su as f64 / swap as f64}]));
    }
    sections.push(json!({"title": "This computer", "columns": ["", ""], "rows": rows, "open": true}));
    let mut text = vec![format!("Up {}; {}.", span(up), facts.join(", "))];
    match &fs {
        Ok(fs) => {
            let full: Vec<&Fs> = fs.iter().filter(|f| f.status().is_some()).collect();
            warn |= !full.is_empty();
            bad |= fs.iter().any(|f| f.status() == Some("failed"));
            for f in &full {
                text.push(format!("{} is {:.0}% full ({} free).", f.target, f.frac() * 100.0, crate::packages::size(f.avail)));
            }
            sections.push(json!({"title": "Disks", "columns": ["Mounted on", "Size", "Used", "Free"], "rows": fs_rows(fs), "open": !full.is_empty()}));
        }
        Err(e) => text.push(format!("Disks: {e}")),
    }
    match &failed {
        Ok(f) if !f.is_empty() => {
            bad = true;
            text.push(format!("Failed: {}.", f.iter().map(|u| format!("{} ({})", u.1, u.0)).collect::<Vec<_>>().join(", ")));
            sections.push(json!({"title": "Failed services", "columns": ["Unit", "", "What it is"], "rows": f.iter().map(|u| json!([{"text": u.1, "status": "failed"}, u.0, u.2])).collect::<Vec<_>>(), "open": true}));
        }
        Ok(_) => text.push("No failed services.".into()),
        Err(e) => text.push(format!("Services: {e}")),
    }
    match &errs {
        Ok(es) if !es.is_empty() => {
            let by = by_unit(es);
            text.push(format!("{} this boot, most from {}.", n(es.len(), "error"), by.iter().take(3).map(|b| format!("{} ({})", b.0, b.1)).collect::<Vec<_>>().join(", ")));
            let rows: Vec<Value> = by.iter().take(15).map(|b| json!([b.0, b.1, line(&b.3)])).collect();
            sections.push(json!({"title": "Errors this boot", "columns": ["From", "Errors", "Latest"], "rows": rows}));
        }
        Ok(_) => text.push("No errors in this boot's journal.".into()),
        Err(e) => text.push(format!("Journal: {e}")),
    }
    let mut summary = vec![format!("Up {}", span(up))];
    summary.extend(facts);
    if let Ok(f) = &failed {
        summary.push(if f.is_empty() { "no failed services".into() } else { n(f.len(), "failed service") });
    }
    if let Ok(es) = &errs {
        summary.push(format!("{} this boot", n(es.len(), "error")));
    }
    let status = if bad {
        "failed"
    } else if warn {
        "warning"
    } else {
        "healthy"
    };
    Ok((text.join("\n"), json!({"status": status, "summary": summary.join(" · "), "sections": sections})))
}

// ----------------------------------------------------------------------------------- disk ---

fn disk(root: &Path, sandbox: Option<&[String]>, limit: usize) -> Result<(String, Value), String> {
    let mut sections = Vec::new();
    let mut text = Vec::new();
    let mut warn = false;
    if let Ok(fs) = filesystems(sandbox) {
        warn = fs.iter().any(|f| f.status().is_some());
        for f in fs.iter().filter(|f| f.status().is_some()) {
            text.push(format!("{} is {:.0}% full ({} free).", f.target, f.frac() * 100.0, crate::packages::size(f.avail)));
        }
        sections.push(json!({"title": "Filesystems", "columns": ["Mounted on", "Size", "Used", "Free"], "rows": fs_rows(&fs), "open": warn}));
    }
    let r = root.to_string_lossy().to_string();
    let out = sh("du", &["-x", "-B1", "-d", "3", &r], sandbox, 120)?;
    let mut dirs: Vec<(u64, String)> = out
        .lines()
        .filter_map(|l| {
            let (s, p) = l.split_once('\t')?;
            Some((s.trim().parse().ok()?, p.to_string()))
        })
        .collect();
    let total = dirs.iter().find(|d| d.1 == r).map_or(0, |d| d.0);
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
    // What could go: build folders beside what builds them, caches, trash.
    let home = crate::config::home();
    let kind = |p: &str| -> Option<&'static str> {
        let path = Path::new(p);
        let name = path.file_name()?.to_str()?;
        let beside = |f: &str| path.parent().is_some_and(|d| d.join(f).exists());
        Some(match name {
            "node_modules" => "Node packages",
            "target" if beside("Cargo.toml") => "Rust build",
            "build" | "builddir" if beside("meson.build") || beside("CMakeLists.txt") => "C/C++ build",
            "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | ".tox" => "Python caches",
            ".gradle" => "Gradle caches",
            ".cache" if path.parent() == Some(home.as_path()) => "Caches",
            "Trash" if p.ends_with(".local/share/Trash") => "Trash",
            _ => return None,
        })
    };
    let mut could: Vec<(u64, String, &str)> = Vec::new();
    for (s, p) in &dirs {
        if let Some(k) = kind(p)
            && !could.iter().any(|c| p.starts_with(&format!("{}/", c.1)))
        {
            could.push((*s, p.clone(), k));
        }
    }
    if let Ok(j) = sh("journalctl", &["--disk-usage"], sandbox, 10)
        && let Some(sz) = j.split("take up ").nth(1).and_then(|t| t.split_whitespace().next())
    {
        let bytes = parse_size(sz);
        if bytes > 0 {
            could.push((bytes, "the journal (journalctl --vacuum-time)".into(), "Logs"));
        }
    }
    could.sort_by_key(|c| std::cmp::Reverse(c.0));
    let gone: u64 = could.iter().map(|c| c.0).sum();
    if !could.is_empty() {
        let rows: Vec<Value> = could.iter().take(limit).map(|c| json!([crate::config::tilde(Path::new(&c.1)), c.2, crate::packages::size(c.0)])).collect();
        sections.push(json!({"title": "Could go", "columns": ["Where", "What", "Size"], "rows": rows, "open": true}));
        text.push(format!(
            "Could go: {} in all: {}.",
            crate::packages::size(gone),
            could.iter().take(8).map(|c| format!("{} {} ({})", crate::config::tilde(Path::new(&c.1)), crate::packages::size(c.0), c.2)).collect::<Vec<_>>().join(", ")
        ));
    }
    // The biggest folders, two levels down.
    let depth = |p: &str| p.strip_prefix(&r).map_or(0, |rest| rest.split('/').filter(|s| !s.is_empty()).count());
    let tops: Vec<&(u64, String)> = dirs.iter().filter(|d| depth(&d.1) == 1).take(12).collect();
    let node = |d: &(u64, String), kids: Vec<Value>| {
        let name = Path::new(&d.1).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        json!({"text": name, "value": crate::packages::size(d.0), "bar": if total > 0 { d.0 as f64 / total as f64 } else { 0.0 }, "children": kids})
    };
    let tree: Vec<Value> = tops
        .iter()
        .map(|t| {
            let kids: Vec<Value> = dirs.iter().filter(|d| depth(&d.1) == 2 && d.1.starts_with(&format!("{}/", t.1))).take(5).map(|d| node(d, Vec::new())).collect();
            node(t, kids)
        })
        .collect();
    if !tree.is_empty() {
        text.push(format!(
            "{} holds {}; the biggest: {}.",
            crate::config::tilde(root),
            crate::packages::size(total),
            tops.iter()
                .take(6)
                .map(|t| format!("{} {}", Path::new(&t.1).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), crate::packages::size(t.0)))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        sections.push(json!({"title": "Biggest folders", "tree": tree}));
    }
    let summary = format!("{} holds {} · {} could go", crate::config::tilde(root), crate::packages::size(total), crate::packages::size(gone));
    Ok((text.join("\n"), json!({"status": if warn { "warning" } else { "info" }, "summary": summary, "sections": sections})))
}

/// "1.2G", "512.0M", "36K" (journalctl's) in bytes.
fn parse_size(s: &str) -> u64 {
    let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
    let v: f64 = num.parse().unwrap_or(0.0);
    let k = match unit.chars().next() {
        Some('K') => 1024.0,
        Some('M') => 1024.0 * 1024.0,
        Some('G') => 1024.0 * 1024.0 * 1024.0,
        Some('T') => 1024.0f64.powi(4),
        _ => 1.0,
    };
    (v * k) as u64
}

// -------------------------------------------------------------------------------- journal ---

/// A journal entry: when (seconds), how bad (0 worst), from what, what it said.
struct Entry {
    at: i64,
    prio: u8,
    from: String,
    msg: String,
}

fn entries(args: &[&str], sandbox: Option<&[String]>, most: usize) -> Result<Vec<Entry>, String> {
    let most = most.to_string();
    let mut a = vec!["-o", "json", "--no-pager", "-n", &most, "--output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT,_SYSTEMD_USER_UNIT,SYSLOG_IDENTIFIER,_COMM"];
    a.extend_from_slice(args);
    let out = sh("journalctl", &a, sandbox, 30)?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
            let msg = match v.get("MESSAGE") {
                Some(Value::String(m)) => m.clone(),
                Some(Value::Array(b)) => String::from_utf8_lossy(&b.iter().filter_map(|x| x.as_u64().map(|n| n as u8)).collect::<Vec<u8>>()).into_owned(),
                _ => return None,
            };
            let from = s("_SYSTEMD_USER_UNIT").or_else(|| s("_SYSTEMD_UNIT")).or_else(|| s("SYSLOG_IDENTIFIER")).or_else(|| s("_COMM")).map_or_else(|| "kernel".into(), |u| unit_name(&u));
            let at = s("__REALTIME_TIMESTAMP").and_then(|t| t.parse::<i64>().ok()).map_or(0, |us| us / 1_000_000);
            Some(Entry { at, prio: s("PRIORITY").and_then(|p| p.parse().ok()).unwrap_or(6), from, msg: msg.trim().to_string() })
        })
        .collect())
}

/// A unit's name as people say it: `app-crud\x2dcode@4e8c….service` is crud-code.
fn unit_name(u: &str) -> String {
    let mut s = String::new();
    let mut rest = u;
    while let Some(i) = rest.find("\\x") {
        s.push_str(&rest[..i]);
        match rest.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                s.push(b as char);
                rest = &rest[i + 4..];
            }
            None => {
                s.push_str("\\x");
                rest = &rest[i + 2..];
            }
        }
    }
    s.push_str(rest);
    // D-Bus's activations: `dbus-:1.1-org.gnome.Nautilus@2.service` is org.gnome.Nautilus.
    if let Some(a) = s.strip_prefix("dbus-:").and_then(|a| a.split_once('-')) {
        return a.1.split('@').next().unwrap_or(a.1).to_string();
    }
    match s.strip_prefix("app-").and_then(|a| a.split_once('@')) {
        Some((name, _)) => name.to_string(),
        None => s,
    }
}

/// A message on one line, cut short for a row.
fn line(m: &str) -> String {
    let m = crate::report::clean(m.lines().next().unwrap_or(""));
    if m.chars().count() > 64 { format!("{}…", m.chars().take(63).collect::<String>()) } else { m }
}

/// Entries by where they're from: (from, errors and worse, warnings, the latest message, when),
/// the most errors first.
fn by_unit(es: &[Entry]) -> Vec<(String, usize, usize, String, i64)> {
    let mut by: Vec<(String, usize, usize, String, i64)> = Vec::new();
    for e in es {
        let i = match by.iter().position(|b| b.0 == e.from) {
            Some(i) => i,
            None => {
                by.push((e.from.clone(), 0, 0, String::new(), 0));
                by.len() - 1
            }
        };
        let b = &mut by[i];
        if e.prio <= 3 {
            b.1 += 1
        } else {
            b.2 += 1
        }
        if e.at >= b.4 {
            (b.3, b.4) = (e.msg.clone(), e.at);
        }
    }
    by.sort_by_key(|b| std::cmp::Reverse((b.1, b.2)));
    by
}

/// "7d", "12h", "30min", "2w" as journalctl's "-7d"…; a date as it is.
fn since_arg(s: &str) -> String {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    match (num.parse::<u64>(), unit.trim()) {
        (Ok(v), "w") => format!("-{}d", v * 7),
        (Ok(v), "d" | "h" | "min" | "m" | "s") => format!("-{v}{}", if unit.trim() == "m" { "min" } else { unit.trim() }),
        _ => s.to_string(),
    }
}

fn journal(input: &Value, sandbox: Option<&[String]>, limit: usize) -> Result<(String, Value), String> {
    let prio = input.get("priority").and_then(Value::as_str).filter(|p| ["err", "warning", "notice", "info"].contains(p)).unwrap_or("warning");
    let since = input.get("since").and_then(Value::as_str).map(since_arg).filter(|s| !s.is_empty());
    let units = strings(input, "units");
    let mut args: Vec<String> = vec!["-p".into(), prio.into()];
    match &since {
        Some(s) => args.extend(["--since".into(), s.clone()]),
        None => args.push("-b".into()),
    }
    for u in &units {
        args.extend(["-u".into(), u.clone()]);
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let es = entries(&a, sandbox, 3000)?;
    let when = since.as_deref().map_or("this boot".to_string(), |s| format!("since {}", s.trim_start_matches('-')));
    if es.is_empty() {
        let t = format!("Nothing at {prio} or worse {when}.");
        return Ok((t.clone(), json!({"status": "ok", "summary": t})));
    }
    let now = now();
    let by = by_unit(&es);
    let (errors, warnings) = (es.iter().filter(|e| e.prio <= 3).count(), es.iter().filter(|e| e.prio > 3).count());
    let rows: Vec<Value> = by.iter().take(limit).map(|b| json!([b.0, b.1, b.2, line(&b.3)])).collect();
    let latest: Vec<Value> =
        es.iter().rev().take(limit).map(|e| json!([{"text": e.from, "status": if e.prio <= 3 { "failed" } else { "warning" }}, crate::gitview::ago(e.at, now), line(&e.msg)])).collect();
    let sections = vec![
        json!({"title": "By where it's from", "columns": ["From", "Errors", "Warnings", "Latest"], "rows": rows, "open": true}),
        json!({"title": "Latest", "columns": ["From", "When", "Said"], "rows": latest}),
    ];
    let mut text = vec![format!("{} and {} {when}.", n(errors, "error"), n(warnings, "warning"))];
    text.extend(by.iter().take(12).map(|b| format!("{}: {} errors, {} warnings; latest {}: {}", b.0, b.1, b.2, crate::gitview::ago(b.4, now), b.3.chars().take(160).collect::<String>())));
    let summary = format!("{} · {} · {when}", n(errors, "error"), n(warnings, "warning"));
    Ok((text.join("\n"), json!({"status": if errors > 0 { "failed" } else { "warning" }, "summary": summary, "sections": sections})))
}

// ------------------------------------------------------------------------------- services ---

fn services(units: &[String], sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    if units.is_empty() {
        let f = failed(sandbox)?;
        let running = |extra: Option<&str>| -> usize {
            let mut a = vec!["list-units", "--type=service", "--state=running", "--output=json", "--no-pager"];
            a.extend(extra);
            sh("systemctl", &a, sandbox, 10).ok().and_then(|o| serde_json::from_str::<Value>(&o).ok()).and_then(|v| v.as_array().map(Vec::len)).unwrap_or(0)
        };
        let (sys, user) = (running(None), running(Some("--user")));
        let summary = format!("{} · {} running, {} of them yours", if f.is_empty() { "no failed services".to_string() } else { n(f.len(), "failed service") }, sys + user, user);
        let mut sections = Vec::new();
        if !f.is_empty() {
            sections.push(
                json!({"title": "Failed", "columns": ["Unit", "", "What it is"], "rows": f.iter().map(|u| json!([{"text": u.1, "status": "failed"}, u.0, u.2])).collect::<Vec<_>>(), "open": true}),
            );
        }
        let text = if f.is_empty() {
            format!("No failed services; {} running.", sys + user)
        } else {
            format!("Failed: {}.", f.iter().map(|u| format!("{} ({}): {}", u.1, u.0, u.2)).collect::<Vec<_>>().join("; "))
        };
        return Ok((text, json!({"status": if f.is_empty() { "healthy" } else { "failed" }, "summary": summary, "sections": sections})));
    }
    let now = now();
    let mut rows = Vec::new();
    let mut text = Vec::new();
    let mut sections = Vec::new();
    let mut bad = false;
    for u in units {
        let props = "-p Id,Description,LoadState,ActiveState,SubState,UnitFileState,ActiveEnterTimestamp,MainPID,MemoryCurrent,NRestarts";
        let args: Vec<&str> = std::iter::once("show").chain(props.split(' ')).chain([u.as_str()]).collect();
        let mut kv = parse_show(&sh("systemctl", &args, sandbox, 10).unwrap_or_default());
        let mut user = false;
        if kv.get("LoadState").is_none_or(|s| s == "not-found") {
            let a: Vec<&str> = ["--user"].into_iter().chain(args.iter().copied()).collect();
            kv = parse_show(&sh("systemctl", &a, sandbox, 10).unwrap_or_default());
            user = true;
        }
        let g = |k: &str| kv.get(k).cloned().unwrap_or_default();
        if g("LoadState") == "not-found" || g("LoadState").is_empty() {
            text.push(format!("{u}: no such unit."));
            rows.push(json!([u, {"text": "not found", "status": "missing"}, "", "", "", ""]));
            continue;
        }
        let state = format!("{} ({})", g("ActiveState"), g("SubState"));
        let st = match g("ActiveState").as_str() {
            "active" => "ok",
            "failed" => "failed",
            "activating" | "deactivating" | "reloading" => "running",
            _ => "skipped",
        };
        bad |= st == "failed";
        let mem = g("MemoryCurrent").parse::<u64>().ok().filter(|&m| m < u64::MAX / 2).map(crate::packages::size).unwrap_or_default();
        let since = jiff::fmt::strtime::parse("%a %Y-%m-%d %H:%M:%S %Z", g("ActiveEnterTimestamp"))
            .ok()
            .and_then(|t| t.to_timestamp().ok())
            .map(|t| crate::gitview::ago(t.as_second(), now))
            .unwrap_or_default();
        text.push(format!(
            "{} ({}): {state}, {}{}{}",
            g("Id"),
            g("Description"),
            g("UnitFileState"),
            if since.is_empty() { String::new() } else { format!(", since {since}") },
            if mem.is_empty() { String::new() } else { format!(", {mem}") }
        ));
        rows.push(json!([g("Id"), {"text": state, "status": st}, since, g("UnitFileState"), mem, g("NRestarts")]));
        let mut a = vec!["-n", "8"];
        if user {
            a.extend(["--user-unit", u.as_str()]);
        } else {
            a.extend(["-u", u.as_str()]);
        }
        if let Ok(es) = entries(&a, sandbox, 8)
            && !es.is_empty()
        {
            let lines: Vec<Value> = es
                .iter()
                .rev()
                .map(|e| json!([crate::gitview::ago(e.at, now), {"text": line(&e.msg), "status": if e.prio <= 3 { Some("failed") } else if e.prio == 4 { Some("warning") } else { None }}]))
                .collect();
            sections.push(json!({"title": format!("{} · its latest log", g("Id")), "columns": ["When", "Said"], "rows": lines}));
        }
    }
    sections.insert(0, json!({"title": "Units", "columns": ["Unit", "State", "Since", "Enabled", "Memory", "Restarts"], "rows": rows, "open": true}));
    Ok((text.join("\n"), json!({"status": if bad { "failed" } else { "info" }, "summary": units.join(", "), "sections": sections})))
}

fn parse_show(s: &str) -> std::collections::HashMap<String, String> {
    s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_sizes_and_spans_read_as_people_say_them() {
        assert_eq!(since_arg("7d"), "-7d");
        assert_eq!(since_arg("2w"), "-14d");
        assert_eq!(since_arg("30m"), "-30min");
        assert_eq!(since_arg("2026-12-01"), "2026-12-01");
        assert_eq!(parse_size("1.5G"), 1610612736);
        assert_eq!(parse_size("36K"), 36864);
        assert_eq!(span(3 * 86400 + 4 * 3600 + 60), "3 days, 4 hours");
        assert_eq!(span(3700), "1 hour, 1 minute");
        assert_eq!(span(42), "42 seconds");
        assert_eq!(unit_name("app-crud\\x2dcode@4e8c0cba3abe.service"), "crud-code");
        assert_eq!(unit_name("plasma-kwin_wayland.service"), "plasma-kwin_wayland.service");
        assert_eq!(unit_name("dbus-:1.1-org.gnome.Nautilus@2.service"), "org.gnome.Nautilus");
    }

    #[test]
    fn entries_group_by_where_theyre_from_the_most_errors_first() {
        let e = |at, prio, from: &str, msg: &str| Entry { at, prio, from: from.into(), msg: msg.into() };
        let es = [e(1, 3, "a.service", "boom"), e(2, 4, "b.service", "hm"), e(3, 3, "a.service", "boom again"), e(4, 4, "a.service", "meh")];
        let by = by_unit(&es);
        assert_eq!((by[0].0.as_str(), by[0].1, by[0].2, by[0].3.as_str()), ("a.service", 2, 1, "meh"));
        assert_eq!((by[1].0.as_str(), by[1].1, by[1].2), ("b.service", 0, 1));
    }
}
