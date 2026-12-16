//! Language servers for Claude Code's LSP tool: which plugins give one (read from the
//! marketplaces Claude Code keeps on this computer, so nothing here goes out of date), whether an
//! account has them, and whether their program is there for its tabs (inside its sandbox, for a
//! sandboxed one). Claude finds definitions and references through them instead of reading
//! files to look.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{self, Account, Config};

/// A plugin that gives a language server.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    /// Its id: name@marketplace.
    pub id: String,
    /// The programs it starts.
    pub programs: Vec<String>,
    /// The file endings it's for (".rs").
    pub endings: Vec<String>,
}

/// How a program stands for an account's tabs.
#[derive(Clone, Debug, PartialEq)]
pub enum Reach {
    Here,
    /// On this computer, but its sandbox doesn't let it in (the path that's out of reach).
    Sandboxed(PathBuf),
    Missing,
}

/// How a language server stands for one account.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub server: Server,
    pub installed: bool,
    pub enabled: bool,
    /// Each program, and how it stands.
    pub programs: Vec<(String, Reach)>,
}

impl Standing {
    pub fn works(&self) -> bool {
        self.installed && self.enabled && self.programs.iter().all(|(_, r)| *r == Reach::Here)
    }
}

/// The language-server plugins in the marketplaces under these Claude folders.
pub fn catalogue(dirs: &[PathBuf]) -> Vec<Server> {
    let mut out: Vec<Server> = Vec::new();
    for d in dirs {
        let Ok(mkts) = std::fs::read_dir(d.join("plugins").join("marketplaces")) else { continue };
        for m in mkts.flatten() {
            let mkt = m.file_name().to_string_lossy().into_owned();
            let Ok(plugins) = std::fs::read_dir(m.path().join("plugins")) else { continue };
            for p in plugins.flatten() {
                let Some(s) = read_server(&p.path().join(".claude-plugin").join("plugin.json"), &mkt) else { continue };
                if !out.iter().any(|o| o.id == s.id) {
                    out.push(s);
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn read_server(manifest: &Path, mkt: &str) -> Option<Server> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(manifest).ok()?).ok()?;
    let servers = v.get("lspServers")?.as_object()?;
    let name = v["name"].as_str()?;
    let mut s = Server { id: format!("{name}@{mkt}"), programs: Vec::new(), endings: Vec::new() };
    for sv in servers.values() {
        if let Some(c) = sv["command"].as_str().filter(|c| !c.is_empty())
            && !s.programs.iter().any(|p| p == c)
        {
            s.programs.push(c.to_string());
        }
        for e in sv["extensionToLanguage"].as_object().into_iter().flat_map(|m| m.keys()) {
            if !s.endings.contains(e) {
                s.endings.push(e.clone());
            }
        }
    }
    (!s.programs.is_empty()).then_some(s)
}

/// The plugins installed for the account whose Claude folder is `dir`.
pub fn installed(dir: &Path) -> Vec<String> {
    let v: Value = std::fs::read_to_string(dir.join("plugins").join("installed_plugins.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v["plugins"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}

/// The marketplaces the account whose Claude folder is `dir` knows, by name.
pub fn marketplaces(dir: &Path) -> Vec<String> {
    let v: Value = std::fs::read_to_string(dir.join("plugins").join("known_marketplaces.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}

/// Where marketplace `name` comes from, as `claude plugin marketplace add` takes it, from any of
/// these Claude folders that knows it.
pub fn source(dirs: &[PathBuf], name: &str) -> Option<String> {
    dirs.iter().find_map(|d| {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(d.join("plugins").join("known_marketplaces.json")).ok()?).ok()?;
        let s = &v[name]["source"];
        s["repo"].as_str().or_else(|| s["url"].as_str()).or_else(|| s["path"].as_str()).map(String::from)
    })
}

/// Whether `program` is there for `account`'s tabs: on the PATH, and inside its sandbox if it
/// has one (a link followed to what it points at, as rustup's are).
pub fn reach(cfg: &Config, account: &Account, program: &str) -> Reach {
    let Some(at) = crate::sandbox::which(program) else { return Reach::Missing };
    let Some(p) = crate::sandbox::policy(cfg, account, &account.dir(), &[]) else { return Reach::Here };
    let (home, uid) = (config::home(), crate::sandbox::uid());
    let real = std::fs::canonicalize(&at).unwrap_or(at.clone());
    // rustup standing in for the program: its toolchains too.
    let toolchains = real.file_name().is_some_and(|n| n == "rustup").then(|| std::env::var_os("RUSTUP_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".rustup")));
    match [Some(at), Some(real), toolchains].into_iter().flatten().find(|x| !p.sees(x, &home, uid)) {
        Some(out) => Reach::Sandboxed(out),
        None => Reach::Here,
    }
}

/// The language servers that matter for `account` (its Claude folder `dir`; `dirs`: every
/// account's, for the marketplaces): those it has, and those whose program is on this computer
/// (so it could have them).
pub fn standing(cfg: &Config, account: &Account, dir: &Path, dirs: &[PathBuf]) -> Vec<Standing> {
    let has = installed(dir);
    let on: Value = std::fs::read_to_string(dir.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    catalogue(dirs)
        .into_iter()
        .filter_map(|server| {
            let installed = has.contains(&server.id);
            let programs: Vec<(String, Reach)> = server.programs.iter().map(|p| (p.clone(), reach(cfg, account, p))).collect();
            if !installed && programs.iter().any(|(_, r)| *r == Reach::Missing) {
                return None;
            }
            let enabled = on["enabledPlugins"][&server.id].as_bool().unwrap_or(installed);
            Some(Standing { server, installed, enabled, programs })
        })
        .collect()
}

/// In words, for Claude and Settings: "on", or what's wrong.
pub fn say(s: &Standing) -> String {
    if !s.installed {
        return "not installed for this account (its program is on this computer)".into();
    }
    if !s.enabled {
        return "installed but switched off".into();
    }
    let wrong: Vec<String> = s
        .programs
        .iter()
        .filter_map(|(p, r)| match r {
            Reach::Here => None,
            Reach::Missing => Some(format!("{p} isn't on the PATH")),
            Reach::Sandboxed(at) => Some(format!("{p} is out of this account's sandbox ({})", config::tilde(at))),
        })
        .collect();
    if wrong.is_empty() { "on".into() } else { wrong.join("; ") }
}

/// The commands that install plugin `id` for the account whose Claude folder is `dir` (its
/// marketplace added first if it doesn't know it), for a terminal where the user sees them run.
pub fn install_script(bin: &str, dirs: &[PathBuf], dir: &Path, id: &str) -> Option<String> {
    let q = crate::platform::sh_quote;
    let mkt = id.split_once('@')?.1;
    let mut s = String::new();
    if !marketplaces(dir).iter().any(|m| m == mkt) {
        s.push_str(&format!("{} plugin marketplace add {} && ", q(bin), q(&source(dirs, mkt)?)));
    }
    s.push_str(&format!("{} plugin install {}", q(bin), q(id)));
    Some(s)
}

/// A C or C++ folder with no compile_commands.json where clangd looks (the folder, build/,
/// builddir/): clangd guesses its flags then.
pub fn no_compile_commands(dir: &Path) -> bool {
    let c_like = ["CMakeLists.txt", "meson.build", "Makefile", "configure.ac"].iter().any(|f| dir.join(f).is_file())
        && std::fs::read_dir(dir).into_iter().flatten().flatten().chain(std::fs::read_dir(dir.join("src")).into_iter().flatten().flatten()).any(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            [".c", ".cc", ".cpp", ".cxx", ".h", ".hpp"].iter().any(|x| n.ends_with(x))
        });
    c_like && !["", "build", "builddir"].iter().any(|d| dir.join(d).join("compile_commands.json").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_read_from_the_marketplaces_and_their_programs_found() {
        let d = std::env::temp_dir().join(format!("crud-lsp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let man = d.join("plugins/marketplaces/official/plugins/sh-lsp/.claude-plugin");
        std::fs::create_dir_all(&man).unwrap();
        let body = r#"{"name": "sh-lsp", "lspServers": {"sh": {"command": "sh", "extensionToLanguage": {".sh": "shell"}}}}"#;
        std::fs::write(man.join("plugin.json"), body).unwrap();
        let other = d.join("plugins/marketplaces/official/plugins/plain/.claude-plugin");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("plugin.json"), r#"{"name": "plain"}"#).unwrap();
        std::fs::write(d.join("plugins/known_marketplaces.json"), r#"{"official": {"source": {"source": "github", "repo": "someone/plugins"}}}"#).unwrap();
        let cat = catalogue(std::slice::from_ref(&d));
        assert_eq!(cat, vec![Server { id: "sh-lsp@official".into(), programs: vec!["sh".into()], endings: vec![".sh".into()] }]);
        assert_eq!(source(std::slice::from_ref(&d), "official").as_deref(), Some("someone/plugins"));
        // Installing for an account that doesn't know the marketplace adds it first.
        let fresh = d.join("fresh");
        let s = install_script("claude", std::slice::from_ref(&d), &fresh, "sh-lsp@official").unwrap();
        assert_eq!(s, "'claude' plugin marketplace add 'someone/plugins' && 'claude' plugin install 'sh-lsp@official'");
        let s = install_script("claude", std::slice::from_ref(&d), &d, "sh-lsp@official").unwrap();
        assert!(!s.contains("marketplace add"), "{s}");
        // A C project with no compile_commands.json, then with one.
        let c = d.join("proj");
        std::fs::create_dir_all(c.join("build")).unwrap();
        std::fs::write(c.join("CMakeLists.txt"), "").unwrap();
        std::fs::write(c.join("main.c"), "").unwrap();
        assert!(no_compile_commands(&c));
        std::fs::write(c.join("build/compile_commands.json"), "[]").unwrap();
        assert!(!no_compile_commands(&c));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_program_out_of_the_sandbox_is_told_apart() {
        let s = |programs: Vec<(String, Reach)>| Standing { server: Server { id: "x@y".into(), programs: vec![], endings: vec![] }, installed: true, enabled: true, programs };
        assert_eq!(say(&s(vec![("ra".into(), Reach::Here)])), "on");
        assert!(say(&s(vec![("ra".into(), Reach::Sandboxed("/h/.rustup/ra".into()))])).contains("out of this account's sandbox"));
        assert!(say(&s(vec![("ra".into(), Reach::Missing)])).contains("isn't on the PATH"));
        assert!(!s(vec![("ra".into(), Reach::Missing)]).works());
    }
}
