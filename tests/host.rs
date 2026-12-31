//! The host's contract with windows, end to end: a real `crud-code --host` (the fake engine
//! standing in for Claude Code, reporting a session's id only when its first message comes, as
//! Claude Code does) spoken to over its socket, as a window does. Each test has its own home,
//! config and runtime folders; nothing outside them is touched.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_crud-code");

/// A transcript of one exchange, as Claude Code saves it.
fn transcript(said: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({"type": "user", "uuid": "u1", "parentUuid": null, "message": {"role": "user", "content": said}}),
        json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1", "message": {"role": "assistant", "content": [{"type": "text", "text": "noted"}]}})
    )
}

struct Rig {
    root: PathBuf,
    proj: PathBuf,
    /// The program the host runs from (a copy, for an update to replace).
    exe: PathBuf,
    host: Option<Child>,
}

impl Rig {
    /// None: no python3 to run the fake engine with.
    fn new(name: &str) -> Option<Rig> {
        if Command::new("python3").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().map_or(true, |s| !s.success()) {
            eprintln!("skipped: no python3 for the fake engine");
            return None;
        }
        let root = std::env::temp_dir().join(format!("crud-host-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let proj = home.join("proj");
        for d in [proj.clone(), home.join(".claude"), root.join("run")] {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Two saved conversations in the folder.
        let slug: String = proj.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let saved = home.join(".claude/projects").join(slug);
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(saved.join("abc.jsonl"), transcript("the first")).unwrap();
        let named = json!({"type": "custom-title", "customTitle": "The second one", "sessionId": "def"});
        std::fs::write(saved.join("def.jsonl"), format!("{}{named}\n", transcript("the second"))).unwrap();
        let exe = root.join("crud-code");
        std::fs::copy(BIN, &exe).unwrap();
        Some(Rig { root, proj, exe, host: None })
    }

    fn env<'a>(&self, c: &'a mut Command) -> &'a mut Command {
        let home = self.root.join("home");
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-engine.py");
        c.env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("CRUD_CLAUDE_BIN", fake)
            .env("FAKE_LATE_INIT", "1")
            .env("FAKE_AGENTS_FILE", self.root.join("agents.json"))
            .env_remove("CLAUDE_CONFIG_DIR")
    }

    fn start(&mut self) {
        let mut c = Command::new(&self.exe);
        self.env(&mut c).arg("--host").stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(self.root.join("host.err")).unwrap());
        // (The copy just written can be "busy" a moment: a test running alongside may have
        // forked while it was open, and that child holds it until it execs.)
        let mut tries = 0;
        self.host = Some(loop {
            match c.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 100 => tries += 1,
                r => break r.unwrap(),
            }
            std::thread::sleep(Duration::from_millis(20));
        });
        let until = Instant::now() + Duration::from_secs(20);
        while self.socket().is_none() {
            assert!(Instant::now() < until, "the host didn't start: {}", self.said());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn socket(&self) -> Option<PathBuf> {
        std::fs::read_dir(self.root.join("run/crud-code")).ok()?.flatten().map(|e| e.path()).find(|p| p.to_string_lossy().ends_with(".host.sock") && UnixStream::connect(p).is_ok())
    }

    /// What the host said on stderr.
    fn said(&self) -> String {
        std::fs::read_to_string(self.root.join("host.err")).unwrap_or_default()
    }

    /// A window's connection, greeted.
    fn window(&self) -> (Conn, Value) {
        self.window_saying(json!({"op": "hello", "tells": true}))
    }

    /// A window from before tabs told it things (crate::ipc): it can't show a handoff's questions.
    fn window_from_before(&self) -> (Conn, Value) {
        self.window_saying(json!({"op": "hello"}))
    }

    fn window_saying(&self, hello: Value) -> (Conn, Value) {
        let s = UnixStream::connect(self.socket().expect("the host's socket")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut c = Conn { r: BufReader::new(s.try_clone().unwrap()), w: s, n: 0 };
        let hello = c.ask(hello);
        (c, hello)
    }

    /// Crud-Code updated here: the host's program replaced, as a package manager does.
    fn update(&self) {
        let new = self.root.join("crud-code.new");
        std::fs::copy(BIN, &new).unwrap();
        std::fs::rename(&new, &self.exe).unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(p) = self.socket()
            && let Ok(mut s) = UnixStream::connect(p)
        {
            let _ = s.write_all(b"{\"op\":\"stop\"}\n");
        }
        if let Some(mut h) = self.host.take() {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && h.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = h.kill();
            let _ = h.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Conn {
    r: BufReader<UnixStream>,
    w: UnixStream,
    n: u64,
}

impl Conn {
    fn send(&mut self, v: Value) {
        self.w.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    /// The next line, or None once the host has gone.
    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.r.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    /// The first line `f` takes (what came before it let go).
    fn until(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            match self.next() {
                Some(v) if f(&v) => return v,
                Some(_) => {}
                None => panic!("the host went before {what}"),
            }
        }
    }

    /// Lines until both `f` and `g` have taken one (in either order, or the same line).
    fn both(&mut self, what: &str, f: impl Fn(&Value) -> bool, g: impl Fn(&Value) -> bool) {
        let (mut a, mut b) = (false, false);
        while !(a && b) {
            let v = self.next().unwrap_or_else(|| panic!("the host went before {what}"));
            (a, b) = (a || f(&v), b || g(&v));
        }
    }

    fn ask(&mut self, mut v: Value) -> Value {
        self.n += 1;
        let id = 1000 + self.n;
        v["id"] = json!(id);
        let op = v["op"].as_str().unwrap_or("").to_string();
        self.send(v);
        self.until(&format!("its answer to {op}"), |r| r["re"] == id)
    }

    /// Its tabs, as the host lists them.
    fn tabs(&mut self) -> Vec<Value> {
        self.ask(json!({"op": "list"}))["tabs"].as_array().cloned().unwrap_or_default()
    }
}

/// A user's message, as a window sends it.
fn message(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
}

#[test]
fn a_resumed_tab_is_on_its_conversation_at_once() {
    let Some(mut rig) = Rig::new("resume") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let made = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc"}));
    let tab = made["tab"].as_u64().expect("a tab");
    assert_eq!(made["info"]["session"], "abc", "its conversation before the engine says so");
    // /resume in a window: the conversation it's on now, before its first message (what
    // "Running on this computer" is matched with).
    w.send(json!({"op": "restart", "tab": tab, "resume": "def"}));
    let t = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert_eq!(t["session"], "def");
    assert!(t["pid"].as_u64().is_some_and(|p| p > 0), "its engine's process: {t}");
    // A copy has an id of its own, said when its first message comes.
    w.send(json!({"op": "restart", "tab": tab, "resume": "def", "fork": true}));
    let t = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert_eq!(t["session"], "", "not the conversation it was copied from");
}

#[test]
fn a_branch_is_worked_out_off_the_loop_and_answered() {
    let Some(mut rig) = Rig::new("branch") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    // From before the first prompt: a fresh start.
    let made = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc", "before": "u1"}));
    assert!(made["tab"].as_u64().is_some(), "a tab: {made}");
    let gone = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc", "before": "nope"}));
    assert_eq!(gone["ev"], "error", "a prompt that isn't saved: {gone}");
}

#[test]
fn a_new_tab_and_a_copy_run_under_ids_known_at_once() {
    let Some(mut rig) = Rig::new("ids") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    w.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let listed = |w: &mut Conn| w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    let answered = |w: &mut Conn| {
        w.send(json!({"op": "send", "tab": tab, "line": message("hello")}));
        w.until("an answer", |v| v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["o"]["type"] == "result")));
    };
    // Before its first message: no conversation to resume yet, but the id it runs under (what
    // "Running on this computer" knows it by) is there.
    let t = listed(&mut w);
    let runs_as = t["runs_as"].as_str().unwrap_or("").to_string();
    assert_eq!((t["session"].as_str(), runs_as.len()), (Some(""), 36), "{t}");
    answered(&mut w);
    assert_eq!(listed(&mut w)["session"], runs_as.as_str(), "the engine runs under the id it was given");
    // A copy: an id of its own, known at once too.
    w.send(json!({"op": "restart", "tab": tab, "resume": "def", "fork": true}));
    let t = listed(&mut w);
    let copy = t["runs_as"].as_str().unwrap_or("").to_string();
    assert!(copy.len() == 36 && copy != runs_as, "{t}");
    answered(&mut w);
    assert_eq!(listed(&mut w)["session"], copy.as_str());
    // Resumed as itself: under its own.
    w.send(json!({"op": "restart", "tab": tab, "resume": "def"}));
    assert_eq!(listed(&mut w)["runs_as"], "def");
}

#[test]
fn a_panel_typed_in_a_window_is_worked_out_by_the_host() {
    let Some(mut rig) = Rig::new("tool") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    w.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let file = rig.proj.join("shape.json");
    std::fs::write(&file, r#"{"a": [1, 2], "b": {"c": true}}"#).unwrap();
    let args = json!({"path": file});
    assert_eq!(w.ask(json!({"op": "tool", "tab": tab, "name": "show_json", "args": args}))["ev"], "tool");
    // Shared with the tab's windows as Claude's panels are: under the same key.
    let key = format!("show_json\n{args}");
    w.until("the panel", |v| v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["panel"] == key.as_str() && e["wire"].is_object())));
    // /check: run where the tab runs, and shown as show_problems shows it.
    let cmd = "echo 'src/lib.rs:7:3: error: expected one thing' >&2; exit 2";
    assert_eq!(w.ask(json!({"op": "check", "tab": tab, "cmd": cmd}))["ev"], "check");
    let key = format!("show_problems\n{}", json!({"check": cmd}));
    let shared = w.until("the check's panel", |v| v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["panel"] == key.as_str())));
    let wire = shared["lines"].as_array().unwrap().iter().find(|e| e["panel"] == key.as_str()).unwrap()["wire"].to_string();
    assert!(wire.contains("expected one thing"), "{wire}");
    let no = w.ask(json!({"op": "tool", "tab": tab, "name": "rm", "args": {}}));
    assert_eq!((no["ev"].as_str(), no["error"].as_str()), (Some("error"), Some("no tool \"rm\"")));
    // `!` and `#`: in the tab's folder, where it runs.
    let ran = w.ask(json!({"op": "bang", "tab": tab, "cmd": "pwd; ls shape.json"}));
    assert_eq!((ran["ev"].as_str(), ran["ok"].as_bool(), ran["out"].as_str()), (Some("bang"), Some(true), Some(format!("{}\nshape.json\n", rig.proj.display()).as_str())));
    assert_eq!(w.ask(json!({"op": "memory", "tab": tab, "note": "run the tests first"}))["ev"], "ok");
    assert_eq!(std::fs::read_to_string(rig.proj.join("CLAUDE.md")).unwrap(), "- run the tests first\n");
    // /hooks in a window: the account's settings.json here, saved here.
    let set = w.ask(json!({"op": "settings", "tab": tab}));
    assert!(set["path"].as_str().is_some_and(|p| p.ends_with("/settings.json")), "{set}");
    let f = rig.proj.join("settings.json");
    let saved = w.ask(json!({"op": "save", "tab": tab, "path": f, "text": "{}", "was": null}));
    assert_eq!((saved["ev"].as_str(), std::fs::read_to_string(&f).unwrap().as_str()), (Some("saved"), "{}"));
    assert_eq!(w.ask(json!({"op": "save", "tab": tab, "path": f, "text": "{\"a\":1}", "was": null}))["changed"], true);
}

#[test]
fn a_windows_worktree_tab_is_made_listed_and_tidied_by_the_host() {
    let Some(mut rig) = Rig::new("worktree") else { return };
    let git = |dir: &Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success(), "git {args:?}");
    git(&rig.proj, &["init", "-q", "-b", "main"]);
    git(&rig.proj, &["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "one"]);
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    // Each made by its tab's engine (`claude --worktree`; made here as Claude Code makes it), the
    // tab working in it; one left as it was, one with work in it.
    let mut made = Vec::new();
    for name in ["quiet", "busy"] {
        let new = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "worktree": name}));
        let path = rig.proj.join(".claude/worktrees").join(name);
        assert_eq!(new["info"]["cwd"].as_str(), Some(path.to_string_lossy().as_ref()), "{new}");
        git(&rig.proj, &["worktree", "add", "-q", "-b", &format!("worktree-{name}"), &path.to_string_lossy()]);
        made.push((new["tab"].as_u64().unwrap(), path));
    }
    std::fs::write(made[1].1.join("new.txt"), "work").unwrap();
    let listed = w.ask(json!({"op": "worktrees", "tab": tab}));
    assert!(listed["text"].as_str().is_some_and(|t| t.contains("⑂ quiet · even with main") && t.contains("⑂ busy")), "{listed}");
    let busy = w.ask(json!({"op": "worktree_remove", "tab": tab, "name": "quiet"}));
    assert_eq!(busy["note"].as_str(), Some("A tab is working in “quiet”: close it first."));
    // Ended: the one left as it was goes; the other's kept, and said.
    let closed = w.ask(json!({"op": "close", "tab": made[0].0}));
    assert_eq!((closed["ev"].as_str(), closed["note"].is_null()), (Some("closed"), true), "{closed}");
    assert!(!made[0].1.exists());
    let closed = w.ask(json!({"op": "close", "tab": made[1].0}));
    assert!(closed["note"].as_str().is_some_and(|n| n.starts_with("⑂ Kept the worktree “busy”")), "{closed}");
    assert!(made[1].1.exists());
    let gone = w.ask(json!({"op": "worktree_remove", "tab": tab, "name": "busy", "force": true}));
    assert_eq!(gone["note"].as_str(), Some("⑂ Removed the worktree “busy” and its branch worktree-busy."));
    assert!(!made[1].1.exists());
    // Not a repository: said so.
    let no = w.ask(json!({"op": "new", "account": "", "cwd": rig.root, "worktree": "x"}));
    assert_eq!(no["ev"], "error");
}

#[test]
fn running_sessions_that_are_tabs_are_known_before_their_first_message() {
    let Some(mut rig) = Rig::new("running") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    let runs_as = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap()["runs_as"].as_str().unwrap_or("").to_string();
    assert_eq!(runs_as.len(), 36);
    // What `claude agents` lists: this tab, by the id it runs under, and another session.
    let live = |id: &str, pid: u32| json!({"pid": pid, "sessionId": id, "name": "", "cwd": rig.proj, "kind": "interactive", "status": "idle", "startedAt": 1});
    std::fs::write(rig.root.join("agents.json"), json!([live(&runs_as, 7), live("someone-else", 8)]).to_string()).unwrap();
    let r = w.ask(json!({"op": "running"}));
    let said: Vec<(&str, Option<u64>)> = r["live"].as_array().unwrap().iter().zip(r["tabs"].as_array().unwrap()).map(|(l, t)| (l["session"].as_str().unwrap_or(""), t.as_u64())).collect();
    assert!(!said.is_empty() && said.iter().all(|&(s, t)| t == (s == runs_as).then_some(tab)), "{r}");
}

#[test]
fn past_conversations_are_listed_for_the_new_tab_page() {
    let Some(mut rig) = Rig::new("past") else { return };
    let id = "00000000-0000-4000-8000-000000000001";
    let saved = std::fs::read_dir(rig.root.join("home/.claude/projects")).unwrap().next().unwrap().unwrap().path();
    let said = json!({"type": "user", "uuid": "u1", "parentUuid": null, "cwd": rig.proj, "message": {"role": "user", "content": "the third"}});
    std::fs::write(saved.join(format!("{id}.jsonl")), format!("{said}\n")).unwrap();
    rig.start();
    let (mut w, _) = rig.window();
    let r = w.ask(json!({"op": "past"}));
    assert_eq!(r["ev"], "past", "{r}");
    let past: Vec<_> = r["past"].as_array().unwrap().iter().map(|p| (p["id"].as_str().unwrap(), p["label"].as_str().unwrap(), p["cwd"].as_str().unwrap())).collect();
    assert_eq!(past, [(id, "the third", rig.proj.to_str().unwrap())]);
    // A tab's own list (/resume) is another question, its folder's only.
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    let r = w.ask(json!({"op": "sessions", "tab": tab}));
    assert!(r.get("past").is_none() && r["ev"] != "error", "{r}");
}

#[test]
fn a_tab_resumed_in_one_window_is_switched_in_every_window() {
    let Some(mut rig) = Rig::new("switch") else { return };
    rig.start();
    let (mut a, _) = rig.window();
    let (mut b, _) = rig.window();
    let tab = a.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc"}))["tab"].as_u64().unwrap();
    a.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    b.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    a.send(json!({"op": "send", "tab": tab, "line": message("are you there?")}));
    a.until("an answer", |v| v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["o"]["type"] == "result")));
    // /resume in the first window: the other one is told to show the conversation resumed
    // (the first shows it already).
    a.send(json!({"op": "restart", "tab": tab, "resume": "def"}));
    b.until("the switch", |v| v["ev"] == "switched" && v["tab"] == tab);
    a.send(json!({"op": "list", "id": 1}));
    let before = std::iter::from_fn(|| a.next()).take_while(|v| v["re"] != 1).find(|v| v["ev"] == "switched");
    assert_eq!(before, None, "the window that resumed isn't told to read it again");
    let t = b.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert_eq!((t["session"].as_str(), t["named"].as_str()), (Some("def"), Some("The second one")));
    // A window opening the tab now: the conversation resumed, not the last one's lines.
    let (mut c, _) = rig.window();
    let hist = c.ask(json!({"op": "history", "tab": tab}));
    assert!(hist["text"].as_str().is_some_and(|t| t.contains("the second")), "{hist}");
    let log = c.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    assert!(!log.to_string().contains("are you there?"), "{log}");
    // /clear: a new conversation, with nothing before it.
    a.send(json!({"op": "restart", "tab": tab, "resume": null}));
    b.until("the switch to a new one", |v| v["ev"] == "switched" && v["tab"] == tab);
    let t = b.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert_eq!((t["resumed"].as_bool(), t["named"].as_str()), (Some(false), None), "{t}");
    assert_eq!(c.ask(json!({"op": "history", "tab": tab}))["text"], "");
}

#[test]
fn every_question_about_a_tab_is_answered_by_its_host() {
    let Some(mut rig) = Rig::new("place") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc"}))["tab"].as_u64().unwrap();
    // (Each as place.rs asks it; what the answers hold is tested there, both ways.)
    let mut ask = |q: Value| {
        let mut q = q;
        q["tab"] = json!(tab);
        let a = w.ask(q.clone());
        assert!(a["unknown"].is_null() && a["ev"] != "error", "{q} → {a}");
        a
    };
    assert_eq!(ask(json!({"op": "sessions"}))["list"].as_array().map(Vec::len), Some(2));
    assert_eq!(ask(json!({"op": "sessions", "session": "def"}))["list"].as_array().map(|l| (l.len(), l[0]["name"].clone())), Some((1, json!("The second one"))));
    assert!(ask(json!({"op": "history", "session": "def"}))["text"].as_str().is_some_and(|t| t.contains("the second")));
    assert_eq!(ask(json!({"op": "prompts"}))["ev"], "prompts");
    assert_eq!(ask(json!({"op": "notes"}))["ev"], "notes");
    assert_eq!(ask(json!({"op": "export", "name": "out.md", "text": "# out"}))["ev"], "ok");
    assert_eq!(ask(json!({"op": "read", "path": "out.md"}))["text"], "# out");
    assert_eq!(ask(json!({"op": "read", "path": "."}))["folder"], true);
    assert!(ask(json!({"op": "ls", "path": rig.proj, "files": true}))["entries"].as_array().is_some_and(|e| e.iter().any(|e| e[0] == "out.md")));
    assert_eq!(ask(json!({"op": "mcp", "args": ["list"]}))["ev"], "mcp");
    assert_eq!(ask(json!({"op": "logout"}))["ev"], "logout");
    assert_eq!(ask(json!({"op": "rename", "name": "Renamed there"}))["ev"], "ok");
    let t = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert_eq!(t["named"], "Renamed there", "the tab takes the name");
}

#[test]
fn what_a_host_doesnt_know_is_answered_at_once() {
    let Some(mut rig) = Rig::new("unknown") else { return };
    rig.start();
    let (mut w, _) = rig.window();
    let asked = Instant::now();
    let r = w.ask(json!({"op": "something-newer"}));
    assert_eq!((r["ev"].as_str(), r["unknown"].as_str()), (Some("error"), Some("something-newer")));
    assert!(asked.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_tab_ended_is_gone_for_every_window() {
    let Some(mut rig) = Rig::new("end") else { return };
    rig.start();
    let (mut a, _) = rig.window();
    let (mut b, _) = rig.window();
    let tab = a.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    a.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    // Ended from the other window: this one is told.
    let closed = b.ask(json!({"op": "close", "tab": tab}));
    assert_eq!(closed["ev"], "closed");
    a.until("the tab's end", |v| v["ev"] == "gone" && v["tab"] == tab);
    assert!(b.tabs().iter().all(|t| t["tab"] != tab));
}

#[test]
fn an_update_hands_the_tabs_to_the_new_host() {
    let Some(mut rig) = Rig::new("update") else { return };
    rig.start();
    let (mut a, hello) = rig.window();
    let made = a.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc"}));
    let tab = made["tab"].as_u64().unwrap();
    a.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let a_conn = hello["conn"].as_u64().unwrap();
    let answered = |c: &mut Conn, rig: &Rig, when: &str| loop {
        match c.next() {
            Some(v) if v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["o"]["type"] == "result")) => break,
            Some(_) => {}
            None => panic!("no answer {when}: {}", rig.said()),
        }
    };
    a.send(json!({"op": "send", "tab": tab, "line": message("are you there?")}));
    answered(&mut a, &rig, "before the update");
    // Remote Control turned on from the window: the host knows, and turns it on again after.
    let bridged = |l: &Value| l["lines"].as_array().is_some_and(|l| l.iter().any(|e| e["o"]["subtype"] == "bridge_state" && e["o"]["state"] == "connected"));
    a.send(json!({"op": "send", "tab": tab, "line": {"type": "control_request", "request_id": "rc1", "request": {"subtype": "remote_control", "enabled": true}}}));
    a.until("Remote Control on", |v| v["ev"] == "log" && bridged(v));
    rig.update();
    // The old host lets its windows go once it hands over (its tabs idle).
    let until = Instant::now() + Duration::from_secs(30);
    while a.next().is_some() {
        assert!(Instant::now() < until, "no hand-over: {}", rig.said());
    }
    assert!(rig.said().contains("handing over"), "{}", rig.said());
    // A window coming back finds the same host: its tabs, numbers and conversations.
    let (mut b, again) = rig.window();
    assert_eq!(again["boot"], hello["boot"], "the same host to the windows (they re-attach)");
    assert!(again["conn"].as_u64().unwrap() > a_conn, "connections numbered on (a window knows its own by theirs)");
    let t = b.tabs().into_iter().find(|t| t["tab"] == tab).expect("its tab carried on");
    assert_eq!(t["session"], "abc");
    // And it goes on working: a message sent is answered.
    b.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    b.until("Remote Control on again", |v| v["ev"] == "log" && bridged(v));
    b.send(json!({"op": "send", "tab": tab, "line": message("still there?")}));
    answered(&mut b, &rig, "after the hand-over");
    // A newer host doesn't need a newer window's help to know it was updated: it said so.
    assert!(rig.said().contains("carrying on with 1 tabs"), "{}", rig.said());
}

/// The `tell` entries in a log line for tab `tab` (crate::ipc's events, as windows get them).
fn told(v: &Value, tab: u64) -> Vec<Value> {
    if v["ev"] != "log" || v["tab"].as_u64() != Some(tab) {
        return Vec::new();
    }
    v["lines"].as_array().into_iter().flatten().filter_map(|e| e.get("tell").cloned()).collect()
}

/// What a log line for tab `tab` says was sent to its engine: each user message's text.
fn sent(v: &Value, tab: u64) -> Vec<String> {
    if v["ev"] != "log" || v["tab"].as_u64() != Some(tab) {
        return Vec::new();
    }
    let text = |c: &Value| c.as_str().map(String::from).or_else(|| Some(c.as_array()?.iter().filter_map(|p| p["text"].as_str()).collect()));
    v["lines"].as_array().into_iter().flatten().filter(|e| e["i"]["type"] == "user").filter_map(|e| text(&e["i"]["message"]["content"])).collect()
}

/// A tool's result in a log line for tab `tab`: its text.
fn tool_result(v: &Value, tab: u64) -> Option<String> {
    if v["ev"] != "log" || v["tab"].as_u64() != Some(tab) {
        return None;
    }
    v["lines"].as_array()?.iter().find_map(|e| {
        let c = e["o"]["message"]["content"].as_array()?.iter().find(|c| c["type"] == "tool_result")?;
        Some(c["content"][0]["text"].as_str()?.to_string())
    })
}

#[test]
fn a_host_tabs_handoffs_are_handed_over_there_and_asked_in_its_windows() {
    let Some(mut rig) = Rig::new("handoff") else { return };
    // Personal and work (its sandbox off: bubblewrap isn't what's tested), a folder mapped to work.
    let home = rig.root.join("home");
    for d in [home.join(".claude-work"), home.join("work"), home.join(".config/crud-code")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let cfg = json!({"accounts": {"personal": {"config_dir": null}, "work": {"config_dir": "~/.claude-work"}}, "folders": {"~/work": "work"}, "sandbox": {"accounts": {"work": {"mode": "off"}}}});
    std::fs::write(home.join(".config/crud-code/config.json"), cfg.to_string()).unwrap();
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "personal", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    w.ask(json!({"op": "attach", "tab": tab, "from": 0}));

    // ask_scratch: a scratch tab opened here (the window's told, to open it too), its answer back
    // under its name.
    w.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_scratch {"task": "count the logs", "topic": "Log count"}"#)}));
    let line = w.until("the scratch tab opened", |v| told(v, tab).iter().any(|e| e.get("Opened").is_some()));
    let scratch = told(&line, tab).iter().find_map(|e| e["Opened"].as_u64()).unwrap();
    let said = w.until("the scratch tab's answer", |v| tool_result(v, tab).is_some());
    assert_eq!(tool_result(&said, tab).unwrap(), "[Scratch tab “Log count”]\n\nok");
    let tabs = w.tabs();
    let s = tabs.iter().find(|t| t["tab"].as_u64() == Some(scratch)).expect("the scratch tab");
    assert_eq!((s["scratch"].as_bool(), s["account"].as_str(), s["title"].as_str()), (Some(true), Some("personal"), Some("Log count")));

    // In the background: answered once handed over; its answer comes later as a message.
    let (handed, answer) =
        (|t: &str| t.starts_with("Handed over to scratch tab “Log count”"), "[The answer from scratch tab “Log count”, to the task handed over in the background (“count them again”)]\n\nok");
    w.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_scratch {"task": "count them again", "tab": "Log count", "background": true}"#)}));
    w.both("handed over, then its answer", |v| tool_result(v, tab).is_some_and(|t| handed(&t)), |v| sent(v, tab).iter().any(|t| t == answer));
    // Waited on, until the user says not to (Ctrl+B in the window).
    w.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_scratch {"task": "slow", "tab": "Log count"}"#)}));
    w.until("waited on", |v| told(v, tab).iter().any(|e| e["Note"][1].as_str().is_some_and(|n| n.ends_with("(ctrl+b: don't wait)"))));
    assert_eq!(w.ask(json!({"op": "background", "tab": tab}))["moved"], true);
    w.both(
        "handed over, then its slow answer",
        |v| tool_result(v, tab).is_some_and(|t| handed(&t)),
        |v| sent(v, tab).iter().any(|t| t.starts_with("[The answer from scratch tab “Log count”, to the task handed over in the background (“slow”)]")),
    );
    assert_eq!(w.ask(json!({"op": "background", "tab": tab}))["moved"], false);

    // ask_work: asked in the window (where to, then whether its answer goes back), answered there.
    w.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_work {"task": "check the build"}"#)}));
    let line = w.until("the question where to", |v| told(v, tab).iter().any(|e| e["Ask"].is_object()));
    let ask = told(&line, tab).into_iter().find(|e| e["Ask"].is_object()).unwrap()["Ask"].clone();
    assert_eq!(ask["kind"], "Out");
    assert_eq!(ask["options"], json!(["Send to a new work tab in ~/work", "Send to a new work scratch tab", "Don't send it"]));
    assert!(w.tabs().iter().any(|t| t["tab"].as_u64() == Some(tab) && t["asks"] == true), "the sidebar says it waits");
    let id = ask["id"].clone();
    let sent = w.ask(json!({"op": "handoff", "tab": tab, "handoff": id, "choice": 0, "show": true}));
    let to = sent["show"].as_u64().unwrap_or_else(|| panic!("the work tab, to show: {sent}"));
    assert_eq!((sent["info"]["account"].as_str(), sent["info"]["cwd"].as_str()), (Some("work"), Some(home.join("work").to_str().unwrap())));
    let line = w.until("work's answer, to let back", |v| told(v, tab).iter().any(|e| e["Ask"]["kind"] == "Back"));
    let back = told(&line, tab).into_iter().find(|e| e["Ask"]["kind"] == "Back").unwrap()["Ask"].clone();
    assert_eq!(back["body"], "ok");
    w.ask(json!({"op": "handoff", "tab": tab, "handoff": back["id"], "choice": 0, "show": false}));
    let said = w.until("work's answer", |v| tool_result(v, tab).is_some());
    assert_eq!(tool_result(&said, tab).unwrap(), "ok");
    assert!(w.tabs().iter().any(|t| t["tab"].as_u64() == Some(to) && t["account"] == "work"));
    assert!(w.tabs().iter().any(|t| t["tab"].as_u64() == Some(tab) && t["asks"] == false));

    // Shown only in a window from before (Crud-Code updated, that window not restarted yet): it
    // can't show ask_work's questions, so Claude's told why at once. ask_scratch asks nothing.
    drop(w);
    let (mut old, _) = rig.window_from_before();
    old.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    old.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_work {"task": "check it again"}"#)}));
    let said = old.until("why not", |v| tool_result(v, tab).is_some_and(|t| t.starts_with("Crud-Code was updated")));
    assert!(tool_result(&said, tab).unwrap().contains("Restart Crud-Code"));
    old.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_scratch {"task": "count them again", "tab": "Log count"}"#)}));
    let said = old.until("the scratch tab's second answer", |v| tool_result(v, tab).is_some_and(|t| t.starts_with("[Scratch")));
    assert_eq!(tool_result(&said, tab).unwrap(), "[Scratch tab “Log count”]\n\nok");

    // Crud-Code updated here: the host hands over, and the scratch tab keeps its name (what
    // ask_scratch's `tab` goes by).
    rig.update();
    let until = Instant::now() + Duration::from_secs(30);
    while old.next().is_some() {
        assert!(Instant::now() < until, "no hand-over: {}", rig.said());
    }
    let (mut w, _) = rig.window();
    let s = w.tabs().into_iter().find(|t| t["tab"].as_u64() == Some(scratch)).expect("the scratch tab carried on");
    assert_eq!((s["title"].as_str(), s["topic"].as_str()), (Some("Log count"), Some("Log count")));
    // A window coming back after its link went: what it missed is new to it (the tab opened for a
    // handoff opens there too), not from before it opened the tab.
    let from = w.ask(json!({"op": "attach", "tab": tab, "from": 0}))["lines"].as_array().map_or(0, |l| l.len() as u64);
    let again = w.ask(json!({"op": "attach", "tab": tab, "from": from.max(1)}));
    assert_eq!(again["old"], false);
}

#[test]
fn a_host_tabs_question_is_in_every_window_showing_it_until_one_answers() {
    let Some(mut rig) = Rig::new("handoff-windows") else { return };
    let home = rig.root.join("home");
    for d in [home.join(".claude-work"), home.join(".config/crud-code")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let cfg = json!({"accounts": {"personal": {"config_dir": null}, "work": {"config_dir": "~/.claude-work"}}, "sandbox": {"accounts": {"work": {"mode": "off"}}}});
    std::fs::write(home.join(".config/crud-code/config.json"), cfg.to_string()).unwrap();
    rig.start();
    let (mut a, _) = rig.window();
    let (mut b, _) = rig.window();
    let tab = a.ask(json!({"op": "new", "account": "personal", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    a.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    b.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let asked = |v: &Value| told(v, tab).into_iter().find(|e| e["Ask"].is_object()).map(|e| e["Ask"].clone());
    let gone = |v: &Value| told(v, tab).iter().any(|e| e.get("Ask").is_some_and(Value::is_null));
    let work_tabs = |w: &mut Conn| w.tabs().iter().filter(|t| t["account"] == "work").count();

    // Asked in both windows.
    a.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_work {"task": "check the build"}"#)}));
    let q = asked(&a.until("the question, in one", |v| asked(v).is_some())).unwrap();
    assert_eq!(asked(&b.until("the question, in the other", |v| asked(v).is_some())).unwrap()["id"], q["id"]);
    // A window opening the tab now: the question's waiting there too.
    let (mut c, _) = rig.window();
    let old = c.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    assert_eq!(old["old"], true);
    assert_eq!(asked(&old).map(|q| q["id"].clone()), Some(q["id"].clone()));
    // One says no: gone from every window, and Claude's told.
    b.ask(json!({"op": "handoff", "tab": tab, "handoff": q["id"], "choice": 2, "show": false}));
    // (Claude's told in the same line as the question going, when the host is slow, or later.)
    let line = a.until("the question gone", gone);
    c.until("the question gone, in the late one", gone);
    let said = if tool_result(&line, tab).is_some() { line } else { a.until("Claude told", |v| tool_result(v, tab).is_some()) };
    assert_eq!(tool_result(&said, tab).unwrap(), "The user declined to send this task to the work session.");
    // The other window's answer, too late, does nothing.
    assert!(a.ask(json!({"op": "handoff", "tab": tab, "handoff": q["id"], "choice": 0, "show": true}))["show"].is_null());
    assert_eq!(work_tabs(&mut a), 0);

    // Its engine started again while it's asked: the question goes with the call.
    a.send(json!({"op": "send", "tab": tab, "line": message(r#"crud ask_work {"task": "again"}"#)}));
    let q = asked(&a.until("the second question", |v| asked(v).is_some_and(|q| q["body"] == "again"))).unwrap();
    a.send(json!({"op": "restart", "tab": tab, "resume": null, "fork": false}));
    let line = a.until("the question gone with the engine", gone);
    assert!(told(&line, tab).iter().any(|e| e["Note"][1].as_str().is_some_and(|n| n.starts_with("⇄ handoff cancelled (the engine started again)"))), "{line}");
    assert!(a.tabs().iter().any(|t| t["tab"].as_u64() == Some(tab) && t["asks"] == false));
    // Answered from a window that hadn't heard: nothing goes.
    a.ask(json!({"op": "handoff", "tab": tab, "handoff": q["id"], "choice": 0, "show": true}));
    assert_eq!(work_tabs(&mut a), 0);
}

#[test]
fn ask_tab_reaches_a_tab_here_with_its_files_and_hands_one_it_hasnt_to_the_window() {
    let Some(mut rig) = Rig::new("ask-tab") else { return };
    let home = rig.root.join("home");
    let other = home.join("teams");
    std::fs::create_dir_all(&other).unwrap();
    let log = rig.proj.join("net.log");
    std::fs::write(&log, "GET / 200\n".repeat(1000)).unwrap();
    rig.start();
    let (mut w, _) = rig.window();
    let a = w.ask(json!({"op": "new", "account": "personal", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    let b = w.ask(json!({"op": "new", "account": "personal", "cwd": other}))["tab"].as_u64().unwrap();
    w.ask(json!({"op": "attach", "tab": a, "from": 0}));
    w.ask(json!({"op": "attach", "tab": b, "from": 0}));

    // A tab here, by its name: the task goes there with its file (the same computer: as it is),
    // and its answer comes straight back.
    let call = json!({"tab": "Teams", "task": "what does the log say?", "files": [log]});
    w.send(json!({"op": "send", "tab": a, "line": message(&format!("crud ask_tab {call}"))}));
    let task = w.until("the task in the other tab", |v| sent(v, b).iter().any(|t| t.contains("what does the log say?")));
    let task = sent(&task, b).into_iter().find(|t| t.contains("what does the log say?")).unwrap();
    assert!(task.starts_with("[A task from my “proj” Claude Code tab"), "{task}");
    assert!(task.ends_with(&format!("Files sent with it:\n- {} (10 KB)", log.display())), "{task}");
    let said = w.until("its answer", |v| tool_result(v, a).is_some());
    assert_eq!(tool_result(&said, a).unwrap(), "ok");

    // One it doesn't have: handed to the window showing the tab that asked, which may.
    let call = json!({"tab": "teams-sdl-cef@Arch", "task": "and this one?", "files": [log]});
    w.send(json!({"op": "send", "tab": a, "line": message(&format!("crud ask_tab {call}"))}));
    let ask = w.until("the call handed to the window", |v| v["ev"] == "ask_tab");
    assert_eq!(ask["tab"].as_u64(), Some(a));
    let c = &ask["call"];
    assert_eq!((c["tab"].as_str(), c["task"].as_str(), c["files"].clone()), (Some("teams-sdl-cef@Arch"), Some("and this one?"), json!([log])));
    // The window has its files read there (a piece; past the end: its size alone)...
    let got = w.ask(json!({"op": "get", "tab": a, "path": log, "at": 0}));
    assert_eq!((got["ev"].as_str(), got["size"].as_u64(), got["data"].as_str().map(str::len)), (Some("got"), Some(10_000), Some(13_336)));
    let size = w.ask(json!({"op": "get", "tab": a, "path": log, "at": u64::MAX}));
    assert_eq!((size["size"].as_u64(), size["data"].as_str()), (Some(10_000), Some("")));
    assert!(w.ask(json!({"op": "get", "tab": a, "path": home.join("nothing"), "at": 0}))["error"].as_str().unwrap().ends_with("not found"));
    // ... and put into another tab's folder (into its inbox, which git leaves alone).
    let put = w.ask(json!({"op": "put", "tab": b, "name": "net.log", "at": 0, "data": got["data"]}));
    let inbox = other.join(".crud-inbox");
    assert_eq!(put["path"].as_str(), inbox.join("net.log").to_str());
    assert_eq!(std::fs::read(inbox.join("net.log")).unwrap(), std::fs::read(&log).unwrap());
    assert_eq!(std::fs::read_to_string(inbox.join(".gitignore")).unwrap(), "*\n");
    assert_eq!(w.ask(json!({"op": "put", "tab": b, "name": "../out", "at": 0, "data": "eA=="}))["ev"], "error");
    // Its answer goes back through the host, as the call's result.
    let rpc = json!({"jsonrpc": "2.0", "id": c["rpc_id"], "result": {"content": [{"type": "text", "text": "it's fine"}], "isError": false}});
    let reply = json!({"type": "control_response", "response": {"subtype": "success", "request_id": c["request_id"], "response": {"mcp_response": rpc}}});
    w.send(json!({"op": "send", "tab": a, "line": reply}));
    let said = w.until("the window's answer", |v| tool_result(v, a).is_some());
    assert_eq!(tool_result(&said, a).unwrap(), "it's fine");

    // Shown only in a window from before: no window to hand it to, so Claude's told why.
    drop(w);
    let (mut old, _) = rig.window_from_before();
    old.ask(json!({"op": "attach", "tab": a, "from": 0}));
    old.send(json!({"op": "send", "tab": a, "line": message(r#"crud ask_tab {"tab": "elsewhere", "task": "x"}"#)}));
    let said = old.until("why not", |v| tool_result(v, a).is_some_and(|t| t.starts_with("No tab named “elsewhere”")));
    let why = tool_result(&said, a).unwrap();
    assert!(why.contains("Open ones: “teams”") && why.ends_with("and none is.)"), "{why}");
}

#[test]
fn a_window_opened_late_has_its_agents_chats() {
    let Some(mut rig) = Rig::new("agents") else { return };
    let cfg = rig.root.join("home/.config/crud-code");
    std::fs::create_dir_all(&cfg).unwrap();
    rig.start();
    let (mut a, _) = rig.window();
    let tab = a.ask(json!({"op": "new", "account": "", "cwd": rig.proj}))["tab"].as_u64().unwrap();
    // The setting is turned on there with the tab open: its engine's next start takes it.
    std::fs::write(cfg.join("config.json"), r#"{"agent_views": true}"#).unwrap();
    a.send(json!({"op": "restart", "tab": tab, "resume": null, "fork": false}));
    a.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    a.send(json!({"op": "send", "tab": tab, "line": message("agents")}));
    let line = |v: &Value, f: &dyn Fn(&Value) -> bool| v["ev"] == "log" && v["lines"].as_array().is_some_and(|l| l.iter().any(|e| f(&e["o"])));
    // One asks to write a file, saying which agent it is; allowed, both go on to their reports.
    let asks = a.until("the agent's question", |v| line(v, &|o| o["request"]["subtype"] == "can_use_tool"));
    let asked = asks["lines"].as_array().unwrap().iter().find(|e| e["o"]["request"]["subtype"] == "can_use_tool").unwrap()["o"].clone();
    assert!(asked["request"]["agent_id"].as_str().is_some_and(|id| !id.is_empty()));
    a.send(json!({"op": "send", "tab": tab, "line": {"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": {"behavior": "allow"}}}}));
    let back = |v: &Value, what: &str| line(v, &|o| o["origin"]["handback"] == true && o["origin"]["name"] == what);
    a.both("both reports", |v| back(v, "Find the callers"), |v| back(v, "Write the test"));
    // A window that opens the tab now is sent all of it: who the agents are, what each did, and
    // what it said (asked of the engine because this computer's agent_views is on).
    let (mut b, _) = rig.window();
    let log = b.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let lines: Vec<&Value> = log["lines"].as_array().unwrap().iter().map(|e| &e["o"]).collect();
    let started: Vec<(&str, &str)> = lines.iter().filter(|o| o["subtype"] == "task_started").map(|o| (o["task_id"].as_str().unwrap(), o["description"].as_str().unwrap())).collect();
    assert_eq!(started.iter().map(|s| s.1).collect::<Vec<_>>(), ["Find the callers", "Write the test", "Read history.rs"]);
    for (id, what) in started {
        let did = |kind: &str| lines.iter().any(|o| o["agent_id"] == id && o["message"]["content"][0]["type"] == kind);
        assert!(did("tool_use") && did("tool_result"), "{what}");
        assert_eq!(did("text"), what != "Read history.rs", "{what}: what it says");
    }
}

/// A tab's log entries in a line from its host (a log event, or an attach's answer).
fn entries(v: &Value, tab: u64) -> Vec<Value> {
    if v["ev"] == "log" && v["tab"].as_u64() != Some(tab) {
        return Vec::new();
    }
    v["lines"].as_array().cloned().unwrap_or_default()
}

/// A conversation another program has (a Claude Code in a terminal): a host tab resumed on it
/// follows it rather than starting a second Claude on it, its windows sent what it says as
/// it's written, and once that program ends the tab carries on with it.
#[test]
fn a_conversation_running_elsewhere_is_followed_not_run_twice() {
    let Some(mut rig) = Rig::new("elsewhere") else { return };
    let out = Command::new("sh").args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"]).output().unwrap();
    let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    let home = rig.root.join("home");
    std::fs::create_dir_all(home.join(".claude/sessions")).unwrap();
    std::fs::write(home.join(format!(".claude/sessions/{pid}.json")), json!({"pid": pid, "sessionId": "abc", "entrypoint": "cli", "kind": "interactive"}).to_string()).unwrap();
    rig.start();
    let (mut w, _) = rig.window();
    let tab = w.ask(json!({"op": "new", "account": "", "cwd": rig.proj, "resume": "abc"}))["tab"].as_u64().unwrap();
    let log = w.ask(json!({"op": "attach", "tab": tab, "from": 0}));
    let watching = |v: &Value| entries(v, tab).iter().any(|e| e["watch"]["pid"].as_u64() == Some(pid as u64));
    if !watching(&log) {
        w.until("it said it's following", watching);
    }
    let t = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
    assert!(t["pid"].as_u64().is_none_or(|p| p == 0), "no engine of its own: {t}");
    // What it says next, sent as it's written.
    let saved = std::fs::read_dir(home.join(".claude/projects")).unwrap().next().unwrap().unwrap().path().join("abc.jsonl");
    let said = json!({"type": "assistant", "uuid": "a2", "parentUuid": "a1", "message": {"role": "assistant", "content": [{"type": "text", "text": "and more"}]}});
    let mut f = std::fs::OpenOptions::new().append(true).open(&saved).unwrap();
    f.write_all(format!("{said}\n").as_bytes()).unwrap();
    w.until("the line it wrote", |v| entries(v, tab).iter().any(|e| e["w"].as_array().is_some_and(|w| w.iter().any(|l| l[1].as_str().is_some_and(|s| s.contains("and more"))))));
    // It ends there: following stops and the tab's engine starts on it.
    let _ = Command::new("kill").arg(pid.to_string()).status();
    w.until("following stopped", |v| entries(v, tab).iter().any(|e| e.get("watch").is_some_and(Value::is_null)));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let t = w.tabs().into_iter().find(|t| t["tab"] == tab).unwrap();
        if t["pid"].as_u64().is_some_and(|p| p > 0) {
            assert_eq!(t["session"], "abc");
            break;
        }
        assert!(std::time::Instant::now() < end, "its engine started: {t}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
