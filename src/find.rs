//! Another computer found again when its address changes (DHCP gave it another, or it's on
//! another network now): it's known by its Crud-Code id, not by where it was.
//!
//! - What's kept, per computer added (by the address it was added with): the id its Crud-Code
//!   said, and where it was found last (`seen.json` in Crud-Code's state folder).
//! - Its SSH key: at the address it was added with, ssh checks it against the user's known_hosts
//!   as always. Connected there, that same key is kept under the id (`crud-code-<id>`, in
//!   Crud-Code's own known_hosts), and an address found later is only taken with that key (ssh's
//!   HostKeyAlias): a computer that took its old address, or one answering for it, can't pass
//!   for it.
//! - Finding it: "where's <id>?" sent to the private networks this computer is on (a broadcast
//!   on each); Crud-Code there (its host, or a window) answers "here" with its SSH port: only to
//!   its own id, and only to private addresses. Nothing else about it is said.
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The port asked on (UDP).
pub const PORT: u16 = 47_391;

/// A computer added, as last seen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub id: String,
    /// Where it was found last (not the address it was added with), and its SSH port there.
    pub at: Option<(String, u16)>,
    /// It was reached there last time (try that first).
    pub there_last: bool,
}

fn dir() -> PathBuf {
    crate::config::state_dir().join("remote")
}

/// (One writer at a time: connections are made on their own threads.)
static SEEN: Mutex<()> = Mutex::new(());

fn read_seen(path: &Path) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// What's known of the computer added as `addr`.
pub fn seen(addr: &str) -> Option<Seen> {
    seen_in(&dir().join("seen.json"), addr)
}

fn seen_in(path: &Path, addr: &str) -> Option<Seen> {
    let all = read_seen(path);
    let v = all.get(addr)?;
    let id = v["id"].as_str().filter(|i| valid_id(i))?.to_string();
    let at = v["at"].as_str().filter(|a| a.parse::<IpAddr>().is_ok()).map(|a| (a.to_string(), v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(22)));
    Some(Seen { id, there_last: at.is_some() && v["there_last"] == true, at })
}

/// Note what the computer added as `addr` is now.
pub fn note(addr: &str, s: &Seen) {
    note_in(&dir().join("seen.json"), addr, s);
}

fn note_in(path: &Path, addr: &str, s: &Seen) {
    let _one = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_seen(path);
    let (at, port) = s.at.clone().map_or((Value::Null, Value::Null), |(a, p)| (json!(a), json!(p)));
    all.insert(addr.to_string(), json!({"id": s.id, "at": at, "port": port, "there_last": s.there_last}));
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = crate::settings::write_atomic(path, Value::Object(all).to_string().as_bytes());
}

/// An id as Crud-Code makes them (hex), so it's safe in ssh's options.
pub fn valid_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn alias(id: &str) -> String {
    format!("crud-code-{id}")
}

fn known_hosts() -> PathBuf {
    dir().join("known_hosts")
}

/// How ssh makes out `addr` (`ssh -G`, so ~/.ssh/config counts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Where ssh looks up its keys.
    pub key_files: Vec<String>,
    /// Through a jump host or a proxy command: not to be knocked on directly.
    pub proxied: bool,
}

pub fn target(addr: &str) -> Option<Target> {
    let o = Command::new("ssh").args(["-G", "--", addr]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| read_target(&String::from_utf8_lossy(&o.stdout)))
}

fn read_target(g: &str) -> Target {
    let mut t = Target { port: 22, ..Target::default() };
    for l in g.lines() {
        let (k, v) = l.split_once(' ').unwrap_or((l, ""));
        match k {
            "hostname" => t.host = v.trim().to_string(),
            "port" => t.port = v.trim().parse().unwrap_or(22),
            "user" => t.user = v.trim().to_string(),
            "userknownhostsfile" | "globalknownhostsfile" => t.key_files.extend(v.split_whitespace().map(|f| crate::config::expand(f).to_string_lossy().into_owned())),
            "proxyjump" | "proxycommand" if !v.trim().is_empty() && v.trim() != "none" => t.proxied = true,
            _ => {}
        }
    }
    t
}

/// The key ssh checked at `addr` (in the known_hosts files it uses there), kept for computer
/// `id`: what an address found for it later has to have.
pub fn keep_key(addr: &str, id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err("not an id".into());
    }
    let t = target(addr).ok_or("ssh -G didn't say")?;
    let name = if t.port == 22 { t.host.clone() } else { format!("[{}]:{}", t.host, t.port) };
    let mut keys = Vec::new();
    for f in t.key_files.iter().filter(|f| Path::new(f).is_file()) {
        if let Ok(o) = Command::new("ssh-keygen").args(["-F", &name, "-f", f]).stdin(Stdio::null()).stderr(Stdio::null()).output() {
            keys.extend(keys_in(&String::from_utf8_lossy(&o.stdout)));
        }
    }
    if keys.is_empty() {
        return Err(format!("no key for {name} in known_hosts"));
    }
    let _one = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let path = known_hosts();
    let had = std::fs::read_to_string(&path).unwrap_or_default();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::settings::write_atomic(&path, with_keys(&had, &alias(id), &keys).as_bytes()).map_err(|e| e.to_string())
}

/// The keys (type and key) in what `ssh-keygen -F` printed: not comments, revoked keys or CAs.
fn keys_in(found: &str) -> Vec<(String, String)> {
    found
        .lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with('@'))
        .filter_map(|l| {
            let mut w = l.split_whitespace().skip(1);
            let (kind, key) = (w.next()?, w.next()?);
            let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '.' | '@'));
            (ok(kind) && ok(key)).then(|| (kind.to_string(), key.to_string()))
        })
        .collect()
}

/// A known_hosts file with `name`'s keys as `keys` (its others as they were).
fn with_keys(had: &str, name: &str, keys: &[(String, String)]) -> String {
    let mut out: String = had.lines().filter(|l| l.split_whitespace().next() != Some(name)).map(|l| format!("{l}\n")).collect();
    for (kind, key) in keys {
        out.push_str(&format!("{name} {kind} {key}\n"));
    }
    out
}

/// ssh's options for computer `id` at an address it was found at: its key checked as kept.
pub fn found_opts(id: &str) -> Vec<String> {
    let file = known_hosts().to_string_lossy().replace('"', "");
    [
        "-o".into(),
        format!("HostKeyAlias={}", alias(id)),
        "-o".into(),
        format!("UserKnownHostsFile=\"{file}\""),
        "-o".into(),
        "GlobalKnownHostsFile=/dev/null".into(),
        "-o".into(),
        "StrictHostKeyChecking=yes".into(),
    ]
    .into_iter()
    .collect()
}

/// The address of `user` on the computer at `ip`, SSH on `port`.
pub fn address(user: &str, ip: &str, port: u16) -> String {
    let at = if user.is_empty() { String::new() } else { format!("{user}@") };
    match (port, ip.contains(':')) {
        (22, _) => format!("{at}{ip}"),
        (p, true) => format!("ssh://{at}[{ip}]:{p}"),
        (p, false) => format!("ssh://{at}{ip}:{p}"),
    }
}

/// Something answers on `host`'s `port` (a second at most): worth trying ssh there.
pub fn answers(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs;
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    addrs.take(2).any(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_millis(1200)).is_ok())
}

/// An address on a private network (or this computer): the only ones asked, and answered.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private() || v.is_loopback() || v.is_link_local() || (o[0] == 100 && (64..128).contains(&o[1]))
        }
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// The broadcast addresses of the private IPv4 networks this computer is on (`ip` says; not
/// containers' or VMs' own).
pub fn broadcasts() -> Vec<Ipv4Addr> {
    let Ok(o) = Command::new("ip").args(["-j", "-4", "addr", "show", "scope", "global"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    let Ok(Value::Array(ifs)) = serde_json::from_slice::<Value>(&o.stdout) else { return Vec::new() };
    let mut out = Vec::new();
    for i in ifs.iter().filter(|i| crate::host::net_kind(i["ifname"].as_str().unwrap_or("")).is_some()) {
        for a in i["addr_info"].as_array().into_iter().flatten() {
            let (Some(local), Some(b)) = (a["local"].as_str().and_then(|l| l.parse::<Ipv4Addr>().ok()), a["broadcast"].as_str().and_then(|b| b.parse::<Ipv4Addr>().ok())) else { continue };
            if private(IpAddr::V4(local)) && !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out
}

/// Where computer `id` is on the networks this one is on: each address it answered from, and
/// its SSH port there.
pub fn ask(id: &str) -> Vec<(String, u16)> {
    ask_on(id, &broadcasts(), PORT, Duration::from_millis(1200))
}

fn ask_on(id: &str, to: &[Ipv4Addr], port: u16, wait: Duration) -> Vec<(String, u16)> {
    let mut found = Vec::new();
    if to.is_empty() || !valid_id(id) {
        return found;
    }
    let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return found };
    let _ = s.set_broadcast(true);
    let q = json!({"crud-code": "where", "id": id}).to_string();
    for b in to {
        let _ = s.send_to(q.as_bytes(), (*b, port));
    }
    let end = Instant::now() + wait;
    let mut buf = [0u8; 512];
    while let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        let _ = s.set_read_timeout(Some(left));
        let Ok((n, from)) = s.recv_from(&mut buf) else { break };
        let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) else { continue };
        if v["crud-code"] == "here" && v["id"] == id && private(from.ip()) {
            let p = v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(22);
            let at = (from.ip().to_string(), p);
            if !found.contains(&at) {
                found.push(at);
            }
        }
    }
    found
}

/// Answer "where's <this computer's id>?" from now on (its host, and its windows: whichever runs).
pub fn answer() {
    if let Some(s) = listen(PORT) {
        std::thread::spawn(move || serve(&s, &crate::host::computer_id(), crate::host::sshd_port()));
    }
}

/// A UDP socket on `port` that the other Crud-Code programs here can be on too.
fn listen(port: u16) -> Option<UdpSocket> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, sockopt};
    let fd = rustix::net::socket_with(AddressFamily::INET, SocketType::DGRAM, SocketFlags::CLOEXEC, None).ok()?;
    sockopt::set_socket_reuseaddr(&fd, true).ok()?;
    sockopt::set_socket_reuseport(&fd, true).ok()?;
    rustix::net::bind(&fd, &SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))).ok()?;
    Some(UdpSocket::from(fd))
}

fn serve(s: &UdpSocket, id: &str, ssh_port: u16) {
    let mut buf = [0u8; 512];
    while let Ok((n, from)) = s.recv_from(&mut buf) {
        if !private(from.ip()) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) else { continue };
        if v["crud-code"] == "where" && v["id"] == id {
            let _ = s.send_to(json!({"crud-code": "here", "id": id, "port": ssh_port}).to_string().as_bytes(), from);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_is_found_by_its_id_only() {
        let s = listen(0).unwrap();
        let port = s.local_addr().unwrap().port();
        let id = "0123456789abcdef01234567";
        std::thread::spawn(move || serve(&s, id, 2222));
        let lo = [Ipv4Addr::LOCALHOST];
        assert_eq!(ask_on(id, &lo, port, Duration::from_millis(800)), [("127.0.0.1".to_string(), 2222)]);
        assert!(ask_on("ffffffffffffffffffffffff", &lo, port, Duration::from_millis(300)).is_empty(), "another id: no answer");
        assert!(ask_on("not an id", &lo, port, Duration::from_millis(300)).is_empty());
    }

    #[test]
    fn only_private_addresses_count() {
        for (ip, ok) in [
            ("192.168.1.28", true),
            ("10.106.131.95", true),
            ("172.20.0.1", true),
            ("100.101.2.3", true),
            ("127.0.0.1", true),
            ("8.8.8.8", false),
            ("100.200.0.1", false),
            ("fd7a::1", true),
            ("2001:db8::1", false),
        ] {
            assert_eq!(private(ip.parse().unwrap()), ok, "{ip}");
        }
    }

    #[test]
    fn its_key_is_kept_under_its_id_and_found_addresses_must_have_it() {
        let found = "# Host 192.168.1.28 found: line 4\n|1|abc=|def= ssh-ed25519 AAAAC3Nza+/1=\n@revoked * ssh-rsa BAD\n192.168.1.28 ecdsa-sha2-nistp256 AAAAE2V=\n";
        let keys = keys_in(found);
        assert_eq!(keys, [("ssh-ed25519".to_string(), "AAAAC3Nza+/1=".to_string()), ("ecdsa-sha2-nistp256".into(), "AAAAE2V=".into())]);
        let had = "crud-code-aa ssh-ed25519 OLD\nother ssh-rsa KEEP\n";
        assert_eq!(with_keys(had, "crud-code-aa", &keys), "other ssh-rsa KEEP\ncrud-code-aa ssh-ed25519 AAAAC3Nza+/1=\ncrud-code-aa ecdsa-sha2-nistp256 AAAAE2V=\n");
        let o = found_opts("0123456789abcdef01234567");
        assert!(o.contains(&"HostKeyAlias=crud-code-0123456789abcdef01234567".to_string()) && o.contains(&"StrictHostKeyChecking=yes".to_string()));
        let t = read_target("hostname 192.168.1.28\nport 2222\nuser ninez\nuserknownhostsfile ~/.ssh/known_hosts ~/.ssh/known_hosts2\nglobalknownhostsfile /etc/ssh/ssh_known_hosts\nproxyjump none\n");
        assert_eq!((t.host.as_str(), t.port, t.user.as_str(), t.key_files.len(), t.proxied), ("192.168.1.28", 2222, "ninez", 3, false));
        assert!(read_target("hostname h\nproxyjump gate\n").proxied);
        assert_eq!(address("ninez", "10.106.131.7", 22), "ninez@10.106.131.7");
        assert_eq!(address("ninez", "10.0.0.2", 2222), "ssh://ninez@10.0.0.2:2222");
        assert_eq!(address("", "fd7a::5", 2222), "ssh://[fd7a::5]:2222");
    }

    #[test]
    fn what_was_seen_is_kept_per_address() {
        let d = std::env::temp_dir().join(format!("crud-seen-{}", std::process::id()));
        let p = d.join("seen.json");
        assert_eq!(seen_in(&p, "ninez@192.168.1.28"), None);
        let s = Seen { id: "0123456789abcdef01234567".into(), at: Some(("10.106.131.7".into(), 22)), there_last: true };
        note_in(&p, "ninez@192.168.1.28", &s);
        note_in(&p, "other", &Seen { id: "ffffffffffffffffffffffff".into(), ..Seen::default() });
        assert_eq!(seen_in(&p, "ninez@192.168.1.28"), Some(s));
        assert_eq!(seen_in(&p, "other").map(|s| (s.at, s.there_last)), Some((None, false)));
        std::fs::write(&p, r#"{"x": {"id": "../../etc", "at": "not an ip"}}"#).unwrap();
        assert_eq!(seen_in(&p, "x"), None, "nothing unsafe taken from it");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
