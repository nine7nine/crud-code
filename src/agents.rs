//! The agents Claude hands work to (its Agent tool), as the engine tells of them: what each is
//! asked and is doing, how it ended, and its work as a conversation of its own.
//!
//! Claude Code names an agent on everything it does: `agent_id` (the id of its task), and
//! `parent_tool_use_id`, the call that started it. One that has ended starts again when Claude
//! sends it a message: a new `task_started` from another call (SendMessage's), but the agent's
//! own messages still name the first one. So an agent is known by its id, else by its first call.

use serde_json::Value;

use crate::session::{Block, Kind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
    /// Stopped by the user, or gone with its engine.
    Stopped,
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub id: String,
    /// The call that first started it: what its messages name as their parent.
    pub tool_use: String,
    /// "general-purpose", "Explore", …
    pub kind: String,
    pub description: String,
    /// The agent that started it, if Claude itself didn't.
    pub under: Option<String>,
    pub state: State,
    /// What it's doing now, as the engine words it ("Running cargo test").
    pub doing: String,
    /// When it last started, and when it ended (unix milliseconds).
    pub started: i64,
    pub ended: Option<i64>,
    /// Its conversation: what it was asked, and (Session::agent_views) what it does and says.
    pub blocks: Vec<Block>,
    /// What the user typed to it that Claude hasn't passed on yet.
    pub waiting: Vec<Relay>,
}

/// A message for an agent, which Claude is asked to pass on.
#[derive(Clone, Debug)]
pub struct Relay {
    pub text: String,
    /// The message that asks Claude to, and whether it has read that.
    pub uuid: String,
    pub read: bool,
}

/// How long an agent that ended stays in the rows under the prompt (as Claude Code keeps one that
/// failed).
pub const LINGER_MS: i64 = 30_000;

/// A conversation's agents, in the order they first started.
#[derive(Default)]
pub struct Agents {
    pub list: Vec<Agent>,
}

impl Agents {
    /// A `system` message of the engine's: an agent's start, what it's doing, or its end.
    pub fn system(&mut self, subtype: &str, raw: &Value) {
        let text = |k: &str| raw.get(k).and_then(Value::as_str).unwrap_or("");
        let id = text("task_id");
        let known = self.list.iter().position(|a| a.id == id);
        // (When the engine wrote it: a tab's log is read again by each window that opens it.)
        let at = || text("written_at").parse::<jiff::Timestamp>().map_or_else(|_| now_ms(), |t| t.as_millisecond());
        match (subtype, known) {
            ("task_started", _) if !id.is_empty() && text("task_type").ends_with("agent") => {
                let i = known.unwrap_or_else(|| {
                    self.list.push(Agent {
                        id: id.into(),
                        tool_use: text("tool_use_id").into(),
                        kind: text("subagent_type").into(),
                        description: text("description").into(),
                        under: raw.get("parent_task_id").and_then(Value::as_str).map(String::from),
                        state: State::Running,
                        doing: String::new(),
                        started: 0,
                        ended: None,
                        blocks: Vec::new(),
                        waiting: Vec::new(),
                    });
                    self.list.len() - 1
                });
                let a = &mut self.list[i];
                (a.state, a.started, a.ended) = (State::Running, at(), None);
                // What it's asked, unless it was shown when it was sent (SendMessage's call).
                let prompt = text("prompt");
                if !prompt.is_empty() && a.blocks.iter().rfind(|b| b.kind == Kind::User).is_none_or(|b| b.text != prompt) {
                    let mut b = Block::new(Kind::User, prompt);
                    b.at = Some(a.started / 1000);
                    a.blocks.push(b);
                }
            }
            ("task_progress", Some(i)) => self.list[i].doing = text("description").into(),
            ("task_notification", Some(i)) => self.list[i].end(text("status"), at()),
            ("task_updated", Some(i)) => {
                let patch = &raw["patch"];
                let ended = patch.get("end_time").and_then(Value::as_i64).unwrap_or_else(at);
                self.list[i].end(patch.get("status").and_then(Value::as_str).unwrap_or(""), ended)
            }
            _ => {}
        }
    }

    /// The agent a message is of: by its id, else by the call that first started it.
    pub fn find(&self, agent: Option<&str>, parent: Option<&str>) -> Option<usize> {
        let by_id = agent.and_then(|id| self.list.iter().position(|a| a.id == id));
        by_id.or_else(|| parent.and_then(|p| self.list.iter().position(|a| a.tool_use == p)))
    }

    /// Those in the rows under the prompt, and how far in each is: as they started, each one's
    /// own agents under it. One that ended stays a while (and as long as its chat is shown).
    pub fn rows(&self, showing: Option<&str>, now_ms: i64) -> Vec<(&Agent, usize)> {
        fn add<'a>(all: &'a Agents, a: &'a Agent, depth: usize, on: &dyn Fn(&Agent) -> bool, out: &mut Vec<(&'a Agent, usize)>) {
            if on(a) {
                out.push((a, depth));
            }
            for inner in all.list.iter().filter(|x| x.under.as_deref() == Some(a.id.as_str())) {
                add(all, inner, depth + usize::from(on(a)), on, out);
            }
        }
        let on = |a: &Agent| a.ended.is_none_or(|t| now_ms - t < LINGER_MS) || showing == Some(a.id.as_str());
        let mut out = Vec::new();
        for a in self.list.iter().filter(|a| a.under.as_deref().is_none_or(|u| self.get(u).is_none())) {
            add(self, a, 0, &on, &mut out);
        }
        out
    }

    pub fn get(&self, id: &str) -> Option<&Agent> {
        self.list.iter().find(|a| a.id == id)
    }

    /// The engine they ran in stopped (or was started again): what was running isn't any more.
    pub fn engine_gone(&mut self, now_ms: i64) {
        for a in &mut self.list {
            if a.state == State::Running {
                a.end("stopped", now_ms);
            }
        }
    }
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Done => "finished",
            State::Failed => "failed",
            State::Stopped => "stopped",
        }
    }
}

impl Agent {
    /// What it's called: its task in a few words, else what kind it is.
    pub fn name(&self) -> &str {
        if self.description.is_empty() { &self.kind } else { &self.description }
    }

    /// How long it has been at it, or was (milliseconds).
    pub fn millis(&self, now_ms: i64) -> i64 {
        (self.ended.unwrap_or(now_ms) - self.started).max(0)
    }

    /// The engine says it's `status`: over, unless that's no end ("running", or nothing).
    fn end(&mut self, status: &str, at: i64) {
        self.state = match status {
            "completed" => State::Done,
            "failed" => State::Failed,
            "stopped" | "killed" => State::Stopped,
            _ => return,
        };
        // (Told again, as an engine started again does: it ended when it did.)
        self.ended = self.ended.or(Some(at));
        self.doing.clear();
    }
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // (As Claude Code 2.1.354 sends them.)
    fn started(id: &str, call: &str, prompt: &str) -> Value {
        json!({"task_id": id, "tool_use_id": call, "description": "alpha probe", "subagent_type": "general-purpose", "is_backgrounded": true, "spawn_depth": 1,
            "task_type": "local_agent", "prompt": prompt, "written_at": "2026-12-24T05:28:47.218Z"})
    }

    fn ended(id: &str, status: &str) -> Value {
        json!({"task_id": id, "tool_use_id": "call1", "description": "alpha probe", "status": status, "summary": "…", "written_at": "2026-12-24T05:29:37.005Z"})
    }

    #[test]
    fn an_agent_is_followed_from_start_to_end() {
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Run four commands."));
        let it = a.get("a1").unwrap();
        assert_eq!((it.tool_use.as_str(), it.kind.as_str(), it.description.as_str()), ("call1", "general-purpose", "alpha probe"));
        assert_eq!((it.state, it.under.as_deref(), it.ended), (State::Running, None, None));
        assert_eq!(it.started, 1_798_090_127_218, "when the engine said, not when it was read: a host's log is read later");
        // Its conversation starts with what it was asked.
        assert_eq!(it.blocks.iter().map(|b| (b.kind, b.text.as_str())).collect::<Vec<_>>(), [(Kind::User, "Run four commands.")]);
        a.system("task_progress", &json!({"task_id": "a1", "tool_use_id": "call1", "description": "Running echo a1", "last_tool_name": "Bash"}));
        assert_eq!(a.get("a1").unwrap().doing, "Running echo a1");
        // By its id, else by the call that started it.
        assert_eq!((a.find(Some("a1"), None), a.find(None, Some("call1")), a.find(Some("a1"), Some("other"))), (Some(0), Some(0), Some(0)));
        assert_eq!((a.find(Some("a2"), None), a.find(None, Some("call2")), a.find(None, None)), (None, None, None));
        a.system("task_notification", &ended("a1", "completed"));
        let it = a.get("a1").unwrap();
        assert_eq!((it.state, it.ended, it.doing.as_str()), (State::Done, Some(1_798_090_177_005), ""));
    }

    #[test]
    fn a_finished_agent_sent_a_message_is_the_same_one_again() {
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Run four commands."));
        a.system("task_notification", &ended("a1", "completed"));
        a.system("task_started", &started("a1", "call2", "One more."));
        assert_eq!(a.list.len(), 1);
        let it = a.get("a1").unwrap();
        assert_eq!((it.state, it.ended), (State::Running, None));
        assert_eq!(it.blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["Run four commands.", "One more."]);
        // What it does still names the call that first started it.
        assert_eq!(a.find(None, Some("call1")), Some(0));
        // Shown already, as Claude's message to it: not twice.
        a.system("task_notification", &ended("a1", "completed"));
        a.list[0].blocks.push(Block::new(Kind::User, "And another."));
        a.list[0].blocks.push(Block::new(Kind::Sys, "said meanwhile"));
        a.system("task_started", &started("a1", "call3", "And another."));
        assert_eq!(a.get("a1").unwrap().blocks.len(), 4);
    }

    #[test]
    fn an_agents_own_agent_knows_who_started_it() {
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Start another."));
        let mut inner = started("a2", "call2", "Run echo.");
        inner["parent_task_id"] = json!("a1");
        a.system("task_started", &inner);
        assert_eq!(a.get("a2").unwrap().under.as_deref(), Some("a1"));
    }

    #[test]
    fn commands_are_not_agents() {
        let mut a = Agents::default();
        let bash = json!({"task_id": "b1", "tool_use_id": "call1", "description": "sleep 8", "is_backgrounded": false, "owned_by_subagent": true, "parent_task_id": "a1", "task_type": "local_bash"});
        a.system("task_started", &bash);
        a.system("task_progress", &bash);
        a.system("task_notification", &ended("b1", "completed"));
        a.system("api_retry", &json!({"attempt": 1}));
        assert!(a.list.is_empty());
    }

    #[test]
    fn an_agent_that_failed_or_was_stopped_says_so() {
        for (said, state) in [("completed", State::Done), ("failed", State::Failed), ("stopped", State::Stopped), ("killed", State::Stopped)] {
            let mut a = Agents::default();
            a.system("task_started", &started("a1", "call1", "Go."));
            a.system("task_notification", &ended("a1", said));
            assert_eq!(a.get("a1").unwrap().state, state, "{said}");
            // (task_updated says it too, sometimes alone.)
            let mut a = Agents::default();
            a.system("task_started", &started("a1", "call1", "Go."));
            a.system("task_updated", &json!({"task_id": "a1", "patch": {"status": said, "end_time": 1_798_090_176_999_i64}}));
            let it = a.get("a1").unwrap();
            assert_eq!((it.state, it.ended), (state, Some(1_798_090_176_999)), "{said}");
        }
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Go."));
        a.system("task_updated", &json!({"task_id": "a1", "patch": {"is_backgrounded": true}}));
        assert_eq!(a.get("a1").unwrap().state, State::Running, "still at work");
    }

    /// The rows, each agent's id and how far in it is.
    fn rows<'a>(a: &'a Agents, showing: Option<&str>, now: i64) -> Vec<(&'a str, usize)> {
        a.rows(showing, now).into_iter().map(|(x, depth)| (x.id.as_str(), depth)).collect()
    }

    #[test]
    fn rows_are_agents_as_they_started_nested_under_theirs() {
        let mut a = Agents::default();
        assert!(rows(&a, None, 0).is_empty());
        for (id, under) in [("a1", None), ("a2", None), ("a3", Some("a1")), ("a4", Some("a3")), ("a5", Some("gone"))] {
            let mut v = started(id, &format!("call-{id}"), "Go.");
            v["parent_task_id"] = json!(under);
            a.system("task_started", &v);
        }
        assert_eq!(rows(&a, None, 1_798_090_130_000), [("a1", 0), ("a3", 1), ("a4", 2), ("a2", 0), ("a5", 0)]);
    }

    #[test]
    fn an_ended_agent_leaves_the_rows_after_a_while_unless_shown() {
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Go."));
        let mut inner = started("a2", "call2", "Go.");
        inner["parent_task_id"] = json!("a1");
        a.system("task_started", &inner);
        a.system("task_notification", &ended("a1", "completed"));
        let end = 1_798_090_177_005;
        assert_eq!(rows(&a, None, end + LINGER_MS - 1), [("a1", 0), ("a2", 1)]);
        assert_eq!(rows(&a, None, end + LINGER_MS), [("a2", 0)], "its own agent goes on, no longer under it");
        assert_eq!(rows(&a, Some("a1"), end + LINGER_MS), [("a1", 0), ("a2", 1)]);
        // How long each has been at it: to its end, else until now.
        assert_eq!((a.get("a1").unwrap().millis(end + 9000), a.get("a2").unwrap().millis(end)), (49_787, 49_787));
    }

    #[test]
    fn agents_go_with_their_engine() {
        let mut a = Agents::default();
        a.system("task_started", &started("a1", "call1", "Go."));
        a.system("task_started", &started("a2", "call2", "Go."));
        a.system("task_notification", &ended("a2", "completed"));
        a.engine_gone(1_798_090_200_000);
        assert_eq!(a.list.iter().map(|x| (x.state, x.ended)).collect::<Vec<_>>(), [(State::Stopped, Some(1_798_090_200_000)), (State::Done, Some(1_798_090_177_005))]);
        // A new engine, resumed, tells of that again as its next turn starts: it's no later for it.
        a.system("task_notification", &json!({"task_id": "a1", "status": "stopped", "written_at": "2026-12-24T05:40:00Z"}));
        assert_eq!((a.list[0].state, a.list[0].ended), (State::Stopped, Some(1_798_090_200_000)));
    }
}
