//! show_network: this computer's network and a domain's answered here (addresses, the route out,
//! what's listening and what's connected, a domain's records and certificate), from ip, ss, dig and
//! openssl in the tab's sandbox (with the network), shown as a report: the Network area's engine.

use serde_json::{Value, json};

pub const TOOL: &str = "mcp__crud__show_network";
const LIMIT: usize = 40;

pub fn definition() -> Value {
    json!({
        "name": "show_network",
        "description": "Answer questions about this computer's network, or a domain's, in Crud-Code, the app this conversation runs in, instead of running ip, ss, dig, host or openssl yourself: one call reads them here and shows the answer to the user as a panel, and you get the facts back in short. Views: overview (interfaces and addresses, the route out, DNS servers, how much is listening and connected); ports (what's listening: open to the network or this computer only, by which program); connections (established ones, by program); domain (a domain's A, AAAA, MX, NS, TXT and CAA records, its mail's SPF and DMARC, and its certificate's issuer, names and expiry). The user sees the panel, so don't repeat it; answer from what you get back.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "view": {"type": "string", "enum": ["overview", "ports", "connections", "domain"]},
                "domain": {"type": "string", "description": "domain: the domain (example.com)."},
                "limit": {"type": "integer", "description": "How many rows you get back at most (40 if left out)."}
            }
        }
    })
}

pub fn summary(input: &Value) -> String {
    match (view(input).as_str(), input.get("domain").and_then(Value::as_str)) {
        (_, Some(d)) if !d.trim().is_empty() => d.trim().to_string(),
        ("ports", _) => "listening ports".into(),
        ("connections", _) => "connections".into(),
        _ => "this computer".into(),
    }
}

fn view(input: &Value) -> String {
    match input.get("view").and_then(Value::as_str).map(str::trim) {
        Some(v) if !v.is_empty() => v.to_lowercase(),
        _ if input.get("domain").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()) => "domain".into(),
        _ => "overview".into(),
    }
}

pub fn run(input: &Value, sandbox: Option<&[String]>) -> (String, bool, Option<crate::report::Report>) {
    let limit = input.get("limit").and_then(Value::as_u64).map_or(LIMIT, |n| (n as usize).clamp(1, 300));
    crate::system::done(match view(input).as_str() {
        "overview" => overview(sandbox),
        "ports" => ports(sandbox, limit),
        "connections" => connections(sandbox, limit),
        "domain" => domain(input.get("domain").and_then(Value::as_str).unwrap_or(""), sandbox),
        v => Err(format!("There's no view \u{201c}{v}\u{201d}: overview, ports, connections or domain.")),
    })
}

/// `prog` run here with the network, its output if any.
fn sh(prog: &str, args: &[&str], sandbox: Option<&[String]>, secs: u64) -> Result<String, String> {
    let (out, err, ok) = crate::packages::command(prog, args, sandbox, None, secs, &[], true)?;
    if !ok && out.trim().is_empty() {
        return Err(err.trim().lines().next().unwrap_or("it failed").to_string());
    }
    Ok(out)
}

fn n(k: usize, one: &str) -> String {
    format!("{k} {one}{}", if k == 1 { "" } else { "s" })
}

// ------------------------------------------------------------------------------------ ss ---

/// A socket as ss says it: tcp or udp, its address and port here, the other end's, the program.
struct Sock {
    proto: String,
    host: String,
    port: String,
    peer: String,
    prog: String,
}

/// "192.168.1.8%wlan0:68", "[::1]:631", "*:22" → ("192.168.1.8", "68")…
fn split(a: &str) -> (String, String) {
    let (h, p) = a.rsplit_once(':').unwrap_or((a, ""));
    let h = h.trim_start_matches('[').trim_end_matches(']');
    (h.split('%').next().unwrap_or(h).to_string(), p.to_string())
}

/// `users:(("sshd",pid=1,fd=3),…)` → "sshd" (or "" when it isn't one's own).
fn program(f: &[&str]) -> String {
    let p = f.iter().find(|x| x.starts_with("users:")).copied().unwrap_or("");
    p.split('"').nth(1).unwrap_or("").to_string()
}

fn socks(out: &str, listening: bool) -> Vec<Sock> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            // Listening: netid, state, queues, here, peer; established (-t, one state): queues, here, peer.
            let (proto, at) = if listening { (f.first()?.to_string(), 4) } else { ("tcp".to_string(), 2) };
            let (host, port) = split(f.get(at)?);
            Some(Sock { proto, host, port, peer: f.get(at + 1)?.to_string(), prog: program(&f) })
        })
        .collect()
}

/// Only this computer can reach it.
fn local(host: &str) -> bool {
    host.starts_with("127.") || host == "::1" || host == "localhost"
}

fn ports(sandbox: Option<&[String]>, limit: usize) -> Result<(String, Value), String> {
    let mut ss = socks(&sh("ss", &["-tulnpH"], sandbox, 10)?, true);
    ss.sort_by_key(|s| (local(&s.host), s.port.parse::<u32>().unwrap_or(0)));
    ss.dedup_by(|a, b| a.proto == b.proto && a.port == b.port && a.prog == b.prog && local(&a.host) == local(&b.host));
    let (open, mine): (Vec<&Sock>, Vec<&Sock>) = ss.iter().partition(|s| !local(&s.host));
    let row = |s: &&Sock| {
        json!([
            s.port,
            s.proto,
            if s.host == "*" || s.host == "0.0.0.0" || s.host == "::" { "every address".to_string() } else { s.host.clone() },
            if s.prog.is_empty() { "not yours to see".to_string() } else { s.prog.clone() }
        ])
    };
    let cols = ["Port", "", "On", "Program"];
    let mut sections = Vec::new();
    if !open.is_empty() {
        sections.push(json!({"title": "Open to the network", "columns": cols, "rows": open.iter().take(limit).map(row).collect::<Vec<_>>(), "open": true}));
    }
    if !mine.is_empty() {
        sections.push(json!({"title": "This computer only", "columns": cols, "rows": mine.iter().take(limit).map(row).collect::<Vec<_>>()}));
    }
    let say = |v: &[&Sock]| {
        v.iter().take(limit).map(|s| format!("{}/{} on {}{}", s.port, s.proto, s.host, if s.prog.is_empty() { String::new() } else { format!(" ({})", s.prog) })).collect::<Vec<_>>().join(", ")
    };
    let mut text = vec![format!("{} open to the network, {} for this computer only.", n(open.len(), "port"), mine.len())];
    if !open.is_empty() {
        text.push(format!("Open: {}.", say(&open)));
    }
    if !mine.is_empty() {
        text.push(format!("This computer only: {}.", say(&mine)));
    }
    let summary = format!("{} open to the network · {} this computer only", n(open.len(), "port"), mine.len());
    Ok((text.join("\n"), json!({"status": "info", "summary": summary, "sections": sections})))
}

fn connections(sandbox: Option<&[String]>, limit: usize) -> Result<(String, Value), String> {
    let ss = socks(&sh("ss", &["-tnpH", "state", "established"], sandbox, 10)?, false);
    // By program, then by where to.
    let mut by: Vec<(String, Vec<(String, usize)>)> = Vec::new();
    for s in &ss {
        let p = if s.prog.is_empty() { "not yours to see".to_string() } else { s.prog.clone() };
        let i = by.iter().position(|b| b.0 == p).unwrap_or_else(|| {
            by.push((p, Vec::new()));
            by.len() - 1
        });
        let to = s.peer.clone();
        match by[i].1.iter_mut().find(|t| t.0 == to) {
            Some(t) => t.1 += 1,
            None => by[i].1.push((to, 1)),
        }
    }
    let total = |b: &(String, Vec<(String, usize)>)| b.1.iter().map(|t| t.1).sum::<usize>();
    by.sort_by_key(|b| std::cmp::Reverse(total(b)));
    let tree: Vec<Value> = by
        .iter()
        .take(limit)
        .map(|b| {
            let mut to = b.1.clone();
            to.sort_by_key(|t| std::cmp::Reverse(t.1));
            let kids: Vec<Value> = to.iter().take(12).map(|t| json!({"text": t.0, "value": if t.1 > 1 { t.1.to_string() } else { String::new() }})).collect();
            json!({"text": b.0, "value": total(b).to_string(), "children": kids})
        })
        .collect();
    let text = std::iter::once(format!("{} established, from {}.", n(ss.len(), "connection"), n(by.len(), "program")))
        .chain(by.iter().take(limit).map(|b| format!("{} ({}): {}", b.0, total(b), b.1.iter().take(6).map(|t| t.0.as_str()).collect::<Vec<_>>().join(", "))))
        .collect::<Vec<_>>()
        .join("\n");
    let summary = format!("{} · {}", n(ss.len(), "connection"), n(by.len(), "program"));
    let sections = if tree.is_empty() { Vec::new() } else { vec![json!({"title": "By program", "tree": tree, "open": true})] };
    Ok((text, json!({"status": "info", "summary": summary, "sections": sections})))
}

// ------------------------------------------------------------------------------ overview ---

fn overview(sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let addrs: Value = serde_json::from_str(&sh("ip", &["-j", "addr"], sandbox, 10)?).map_err(|_| "ip's addresses weren't readable.".to_string())?;
    let route: Value = sh("ip", &["-j", "route", "show", "default"], sandbox, 10).ok().and_then(|o| serde_json::from_str(&o).ok()).unwrap_or(Value::Null);
    let dns: Vec<String> = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default().lines().filter_map(|l| l.trim().strip_prefix("nameserver")).map(|s| s.trim().to_string()).collect();
    let mut rows = Vec::new();
    let mut text = Vec::new();
    for i in addrs.as_array().into_iter().flatten() {
        let s = |k: &str| i.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let name = s("ifname");
        if name == "lo" {
            continue;
        }
        let a: Vec<String> = i
            .get("addr_info")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|a| a.get("scope").and_then(Value::as_str) != Some("link"))
            .filter_map(|a| Some(format!("{}/{}", a.get("local")?.as_str()?, a.get("prefixlen")?)))
            .collect();
        let up = s("operstate");
        let st = match up.as_str() {
            "UP" => "up",
            "DOWN" => "down",
            _ => "info",
        };
        if a.is_empty() && st != "up" {
            continue;
        }
        text.push(format!("{name}: {} ({}){}", up.to_lowercase(), s("address"), if a.is_empty() { String::new() } else { format!(", {}", a.join(", ")) }));
        rows.push(json!([name, {"text": up.to_lowercase(), "status": st}, a.join("  "), s("address")]));
    }
    let mut sections = vec![json!({"title": "Interfaces", "columns": ["", "", "Addresses", "Hardware"], "rows": rows, "open": true})];
    let mut out = Vec::new();
    for r in route.as_array().into_iter().flatten() {
        let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        out.push(json!(["Route out", format!("through {} on {}", s("gateway"), s("dev"))]));
        text.push(format!("Default route through {} on {}.", s("gateway"), s("dev")));
    }
    if out.is_empty() {
        text.push("No default route: this computer isn't reaching other networks.".into());
        out.push(json!(["Route out", {"text": "none", "status": "warning"}]));
    }
    out.push(json!(["DNS", dns.join(", ")]));
    text.push(format!("DNS servers: {}.", dns.join(", ")));
    let listening = sh("ss", &["-tulnH"], sandbox, 10).map(|o| socks(&o, true)).unwrap_or_default();
    let open = listening.iter().filter(|s| !local(&s.host)).count();
    let conns = sh("ss", &["-tnH", "state", "established"], sandbox, 10).map(|o| o.lines().count()).unwrap_or(0);
    out.push(json!(["Listening", format!("{} open to the network, {} this computer only", n(open, "port"), listening.len() - open)]));
    out.push(json!(["Connected", n(conns, "connection")]));
    text.push(format!("{} open to the network, {} this computer only; {} established.", n(open, "port"), listening.len() - open, n(conns, "connection")));
    sections.push(json!({"title": "Out and in", "columns": ["", ""], "rows": out, "open": true}));
    let summary = format!("{} · {} open · {}", n(rows.len(), "interface"), n(open, "port"), n(conns, "connection"));
    Ok((text.join("\n"), json!({"status": if route.as_array().is_some_and(|r| !r.is_empty()) { "info" } else { "warning" }, "summary": summary, "sections": sections})))
}

// -------------------------------------------------------------------------------- domain ---

fn domain(d: &str, sandbox: Option<&[String]>) -> Result<(String, Value), String> {
    let d = d.trim().trim_end_matches('.').to_lowercase();
    let d = d.strip_prefix("https://").or_else(|| d.strip_prefix("http://")).unwrap_or(&d).split('/').next().unwrap_or("").to_string();
    if d.is_empty() || d.len() > 253 || !d.contains('.') || d.starts_with(['-', '.']) || !d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return Err("Give a domain such as example.com.".into());
    }
    let dig = crate::sandbox::which("dig").is_some();
    let look = |kind: &str, name: &str| -> Vec<String> {
        let out = if dig { sh("dig", &["+short", "+time=3", "+tries=1", kind, name], sandbox, 12) } else { sh("host", &["-W", "3", "-t", kind, name], sandbox, 12) };
        out.unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .map(|l| {
                // host's "example.com has address 1.2.3.4" → "1.2.3.4".
                let l = if dig { l } else { l.rsplit_once(if kind == "TXT" { " text " } else { " " }).map_or(l, |x| x.1) };
                l.trim_matches('"').replace("\" \"", "").to_string()
            })
            .filter(|l| !l.contains("not found") && !l.contains("has no"))
            .collect()
    };
    let mut rows = Vec::new();
    let mut text = Vec::new();
    let mut found = 0;
    let mut recs = std::collections::HashMap::new();
    for kind in ["A", "AAAA", "MX", "NS", "TXT", "CAA"] {
        let v = look(kind, &d);
        found += v.len();
        if !v.is_empty() {
            text.push(format!("{kind}: {}", v.join("; ")));
        }
        for (i, r) in v.iter().enumerate() {
            rows.push(json!([if i == 0 { kind } else { "" }, r]));
        }
        recs.insert(kind, v);
    }
    if found == 0 {
        return Err(format!("{d} has no records here (it may not exist, or DNS isn't reachable)."));
    }
    let mut sections = vec![json!({"title": "Records", "columns": ["", ""], "rows": rows, "open": true})];
    let mut warn = false;
    // Mail: SPF and DMARC when it takes mail.
    if !recs["MX"].is_empty() {
        let spf = recs["TXT"].iter().find(|t| t.starts_with("v=spf1")).cloned();
        let dmarc = look("TXT", &format!("_dmarc.{d}")).into_iter().find(|t| t.starts_with("v=DMARC1"));
        warn |= spf.is_none() || dmarc.is_none();
        let say = |v: &Option<String>| v.clone().map_or(json!({"text": "none", "status": "warning"}), |s| json!(s));
        text.push(format!("Mail: SPF {}; DMARC {}.", spf.as_deref().unwrap_or("none"), dmarc.as_deref().unwrap_or("none")));
        sections.push(json!({"title": "Mail", "columns": ["", ""], "rows": [["SPF", say(&spf)], ["DMARC", say(&dmarc)]], "open": spf.is_none() || dmarc.is_none()}));
    }
    // The certificate on 443.
    let mut status = "ok";
    if !recs["A"].is_empty() || !recs["AAAA"].is_empty() {
        let script = "openssl s_client -connect \"$1:443\" -servername \"$1\" </dev/null 2>/dev/null | openssl x509 -noout -subject -issuer -enddate -ext subjectAltName 2>/dev/null";
        let out = sh("sh", &["-c", script, "sh", &d], sandbox, 15).unwrap_or_default();
        let field = |k: &str| out.lines().find_map(|l| l.trim().strip_prefix(k)).map(|s| s.trim().trim_start_matches('=').trim().to_string());
        match field("notAfter") {
            Some(end) => {
                let left = jiff::fmt::strtime::parse("%b %d %H:%M:%S %Y GMT", end.split_whitespace().collect::<Vec<_>>().join(" "))
                    .ok()
                    .and_then(|t| t.to_datetime().ok())
                    .and_then(|t| t.to_zoned(jiff::tz::TimeZone::UTC).ok())
                    .map(|z| (z.timestamp().as_second() - jiff::Timestamp::now().as_second()) / 86400);
                let (st, said) = match left {
                    Some(l) if l < 0 => ("expired", format!("expired {} ago", n((-l) as usize, "day"))),
                    Some(l) if l < 21 => ("expiring", format!("{} left", n(l as usize, "day"))),
                    Some(l) => ("ok", format!("{} left", n(l as usize, "day"))),
                    None => ("info", end.clone()),
                };
                if st == "expired" {
                    status = "failed";
                } else if st == "expiring" {
                    warn = true;
                }
                let issuer = field("issuer").map(|i| i.split(", ").find_map(|p| p.strip_prefix("O = ").or_else(|| p.strip_prefix("O="))).unwrap_or(&i).to_string()).unwrap_or_default();
                let names: Vec<String> = out
                    .lines()
                    .skip_while(|l| !l.contains("Subject Alternative Name"))
                    .nth(1)
                    .unwrap_or("")
                    .split(',')
                    .map(|s| s.trim().trim_start_matches("DNS:").to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                text.push(format!("Certificate: from {issuer}, ends {end} ({said}); names {}.", names.join(", ")));
                sections.push(json!({"title": "Certificate", "columns": ["", ""], "rows": [["Ends", {"text": format!("{end} ({said})"), "status": st}], ["From", issuer], ["Names", names.join(", ")]], "open": st != "ok"}));
            }
            None => text.push("No certificate on port 443 (or it couldn't be reached).".into()),
        }
    }
    if warn && status == "ok" {
        status = "warning";
    }
    let summary = format!("{} · {}", d, n(found, "record"));
    Ok((text.join("\n"), json!({"status": status, "summary": summary, "sections": sections})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ss_lines_read_as_sockets() {
        let l = socks("tcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\nudp UNCONN 0 0 192.168.1.8%wlan0:68 0.0.0.0:*\ntcp LISTEN 0 4096 [::1]:631 [::]:*", true);
        assert_eq!((l[0].proto.as_str(), l[0].host.as_str(), l[0].port.as_str(), l[0].prog.as_str()), ("tcp", "0.0.0.0", "22", "sshd"));
        assert_eq!((l[1].host.as_str(), l[1].port.as_str(), l[1].prog.as_str()), ("192.168.1.8", "68", ""));
        assert!(local(&l[2].host) && !local(&l[0].host));
        let c = socks("0 0 192.168.1.8:55794 34.107.243.93:443 users:((\"firefox\",pid=9,fd=75))", false);
        assert_eq!((c[0].peer.as_str(), c[0].prog.as_str()), ("34.107.243.93:443", "firefox"));
    }

    #[test]
    fn a_domain_is_only_a_domain() {
        for bad in ["", "localhost", "-x.com", "a;rm -rf.com", "a b.com", "$(x).com"] {
            assert!(domain(bad, None).is_err(), "{bad}");
        }
    }
}
