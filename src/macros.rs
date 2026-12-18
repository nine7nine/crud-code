//! Macros: saved steps that `/crud <name> [args]` runs in order, so a workflow you'd otherwise
//! describe to Claude each time is one line (Settings › Macros keeps them, in Crud-Code's config
//! as `macros`). A step is one of:
//!
//! - **run** (Shell in Settings): shell lines in the macro's own terminal (one per macro and tab, kept for its next
//!   run too, so what a step sets — a venv, an unlocked password store's session — the next one
//!   has). `$1`…`$9` and `$@` are the macro's arguments. The step ends when its last command
//!   does; one that fails (not exit 0) stops the macro. A password it asks for is typed there.
//! - **type** (Prompt): a line as typed in the tab: a message to Claude (the next step waits for its
//!   reply), or a command, Crud-Code's or Claude Code's. `$1`…`$9` and `$@` are put in.
//! - **tab**: the open tab with that account and folder, else a new one there; the later steps go
//!   to it. No folder: a new scratch chat; no account: the current tab's.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Macro {
    pub name: String,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Run(String),
    Type(String),
    Tab {
        #[serde(default)]
        account: String,
        #[serde(default)]
        folder: String,
    },
}

impl Step {
    /// The kinds, as Settings shows them (in `kind()`'s order).
    pub const KINDS: [&'static str; 3] = ["Shell", "Prompt", "Tab"];

    pub fn kind(&self) -> usize {
        match self {
            Step::Run(_) => 0,
            Step::Type(_) => 1,
            Step::Tab { .. } => 2,
        }
    }

    /// The same step as kind `k`, keeping its text where it can (a run's as a typed line's).
    pub fn as_kind(&self, k: usize) -> Step {
        match (self, k) {
            (Step::Run(t) | Step::Type(t), 0) => Step::Run(t.clone()),
            (Step::Run(t) | Step::Type(t), 1) => Step::Type(t.clone()),
            (Step::Tab { .. }, 2) => self.clone(),
            (_, 0) => Step::Run(String::new()),
            (_, 1) => Step::Type(String::new()),
            _ => Step::Tab { account: String::new(), folder: String::new() },
        }
    }

    /// How it reads in a list: `shell: …`, `prompt: …`, `tab: work in ~/x`.
    pub fn summary(&self) -> String {
        match self {
            Step::Run(t) => format!("shell: {t}"),
            Step::Type(t) => format!("prompt: {t}"),
            Step::Tab { account, folder } => {
                let who = if account.is_empty() { "this tab's account".to_string() } else { account.clone() };
                if folder.trim().is_empty() { format!("tab: a scratch chat on {who}") } else { format!("tab: {who} in {folder}") }
            }
        }
    }
}

/// The config's `macros`: one that doesn't read (or has no name) is left out, not the whole
/// config.
pub fn parse(list: &[Value]) -> Vec<Macro> {
    list.iter().filter_map(|m| serde_json::from_value::<Macro>(m.clone()).ok()).filter(|m| name_ok(&m.name)).collect()
}

/// A name `/crud` can take: one word.
pub fn name_ok(n: &str) -> bool {
    !n.is_empty() && !n.chars().any(char::is_whitespace)
}

/// A line's words as a shell splits them: '…' as is, "…" with \" and \\, a backslash before
/// any other character.
pub fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut any = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            '\'' => {
                any = true;
                for c in it.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    cur.push(c);
                }
            }
            '"' => {
                any = true;
                while let Some(c) = it.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(it.peek(), Some('"' | '\\')) => cur.extend(it.next()),
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                any = true;
                cur.extend(it.next());
            }
            c => {
                any = true;
                cur.push(c);
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// `$1`…`$9` and `$@` in a typed line: the arguments (`$@` all of them, spaced; one not given,
/// nothing). `$$` is a `$`; any other `$` stays.
pub fn fill(s: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some(d @ '1'..='9') => {
                it.next();
                let n = d as usize - '1' as usize;
                out.push_str(args.get(n).map_or("", String::as_str));
            }
            Some('@') => {
                it.next();
                out.push_str(&args.join(" "));
            }
            Some('$') => {
                it.next();
                out.push('$');
            }
            _ => out.push('$'),
        }
    }
    out
}

/// A word as a shell takes it whole: in single quotes (a ' inside as '\''; fish also reads a
/// backslash inside, so it's doubled there).
pub fn quote(s: &str, fish: bool) -> String {
    let s = if fish { s.replace('\\', "\\\\") } else { s.to_string() };
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What a run step types into its terminal: the arguments set (when it uses any), its lines,
/// then a line that tells the window it's done and how (a title the terminal reads, `token` and
/// the exit status; see `mark`).
pub fn script(lines: &str, args: &[String], token: &str, fish: bool) -> String {
    let mut s = String::new();
    if lines.contains('$') {
        let words: Vec<String> = args.iter().map(|a| quote(a, fish)).collect();
        s.push_str(if fish { "set argv" } else { "set --" });
        for w in &words {
            s.push(' ');
            s.push_str(w);
        }
        s.push('\n');
    }
    s.push_str(lines.trim_end());
    s.push('\n');
    if fish {
        s.push_str(&format!(" printf '\\e]2;{MARK}{token}:%d\\a' $status"));
    } else {
        s.push_str(&format!(" printf '\\033]2;{MARK}{token}:%d\\007' $?"));
    }
    s
}

/// A run step's end, as its terminal's title: `crud-macro:<token>:<exit status>`.
const MARK: &str = "crud-macro:";

/// A title that's a run step's end: its token and exit status.
pub fn mark(title: &str) -> Option<(String, i32)> {
    let (token, rc) = title.strip_prefix(MARK)?.rsplit_once(':')?;
    Some((token.to_string(), rc.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn macros_read_from_the_config_leave_out_the_ones_that_dont() {
        let list = [
            json!({"name": "cw", "steps": [{"tab": {"account": "work", "folder": "~/x"}}, {"run": "bw unlock"}, {"type": "/check"}]}),
            json!({"name": "two words", "steps": []}),
            json!({"name": "bad", "steps": [{"jump": "x"}]}),
            json!({"steps": []}),
            json!({"name": "empty"}),
        ];
        let m = parse(&list);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].steps, vec![Step::Tab { account: "work".into(), folder: "~/x".into() }, Step::Run("bw unlock".into()), Step::Type("/check".into())]);
        assert_eq!(m[1], Macro { name: "empty".into(), steps: vec![] });
        // Written back as read.
        assert_eq!(serde_json::to_value(&m[0]).unwrap(), list[0]);
    }

    #[test]
    fn arguments_split_as_a_shell_would() {
        assert_eq!(words(r#"cw "two words" 'it''s' a\ b  "q\"x" """#), vec!["cw", "two words", "its", "a b", "q\"x", ""]);
        assert_eq!(words("  "), Vec::<String>::new());
    }

    #[test]
    fn a_typed_line_gets_the_arguments() {
        let args = vec!["a".to_string(), "b c".to_string()];
        assert_eq!(fill("look at $1 and $2, $3.", &args), "look at a and b c, .");
        assert_eq!(fill("all: $@; cost $$5; $HOME $", &args), "all: a b c; cost $5; $HOME $");
    }

    #[test]
    fn a_run_step_sets_its_arguments_and_says_when_its_done() {
        let args = vec!["it's".to_string(), "x".to_string()];
        assert_eq!(script("echo $1\n", &args, "7.2", false), "set -- 'it'\\''s' 'x'\necho $1\n printf '\\033]2;crud-macro:7.2:%d\\007' $?");
        assert_eq!(script("make", &args, "1.1", false), "make\n printf '\\033]2;crud-macro:1.1:%d\\007' $?");
        assert_eq!(script("echo $argv[1]", &["a\\b".to_string()], "1.1", true), "set argv 'a\\\\b'\necho $argv[1]\n printf '\\e]2;crud-macro:1.1:%d\\a' $status");
        assert_eq!(mark("crud-macro:7.2:0"), Some(("7.2".into(), 0)));
        assert_eq!(mark("crud-macro:7.2:127"), Some(("7.2".into(), 127)));
        assert_eq!(mark("user@host: ~"), None);
        assert_eq!(mark("crud-macro:7.2:"), None);
    }

    #[test]
    fn a_step_changes_kind_keeping_its_text() {
        let s = Step::Run("make".into());
        assert_eq!(s.as_kind(1), Step::Type("make".into()));
        assert_eq!(s.as_kind(2), Step::Tab { account: String::new(), folder: String::new() });
        let t = Step::Tab { account: "work".into(), folder: "~/x".into() };
        assert_eq!(t.as_kind(0), Step::Run(String::new()));
        assert_eq!(t.as_kind(2), t);
    }
}
