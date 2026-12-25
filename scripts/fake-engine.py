#!/usr/bin/env python3
"""A stand-in for `claude -p --input-format stream-json …`, for snapshots and UI checks without
an account. Point Crud-Code at it with `--claude-bin scripts/fake-engine.py`; the first message
picks a scene by its first word:

  ask    two questions (a single choice with a preview, and a multi-select)
  ask1   one question
  tasks  a background shell task that keeps running, then a hook's output
  agents two agents at work in the background over FAKE_SLOW seconds, one of which starts an agent
         of its own and asks to write a file; what they say is sent only to a client that asked for
         it (forwardSubagentText), as the real one does. A message for one, as Crud-Code words
         it, is passed on
  slow   a command that runs FAKE_SLOW seconds (2 by default)
  quiet  a few words, then nothing for FAKE_SLOW seconds with no tool running (a stalled model)
  stream a long Markdown reply streamed a few words at a time over FAKE_SLOW seconds (as a real
         one comes: for what drawing a reply as it arrives costs)
  edit   an edit to a file (so /rewind has code to put back)
  code   a reply with a long one-line command and a PowerShell script in code blocks
  show P Claude showing folder P with Crud-Code's show_files (to browse)
  remote messages from elsewhere, as with Remote Control on: one typed in the Claude app, one
         from another session, and a permission request answered in the app
  fill N a reply that leaves N tokens in context (e.g. fill 105000), for the context meter
  (else) a short reply

It also answers /rewind's, /tasks', /btw's and /remote-control's requests as the real one does
(Remote Control is "available"; FAKE_RC_AUTO=1 says the account turns it on for every session).

get_context_usage gets a made-up breakdown in the real one's shape: four memory files (paths
under the config dir and the folder; they needn't exist) and a window of --autocompact's size
(else 200k) that compacts 33k before its end. Every other control request gets an empty success.
It reads and writes nothing but stdin and stdout.

`fake-engine.py agents --json` lists running sessions as `claude agents --json` does: the JSON in
FAKE_AGENTS, else in the file FAKE_AGENTS_FILE if it's there, else made-up ones (one if CLAUDE_CONFIG_DIR's last part starts with "w", as for a
work account; else two). FAKE_SESSION fixes this engine's session id (so a listed session can be
one of the tabs).

With FAKE_NO_RC=w, an account whose CLAUDE_CONFIG_DIR's last part starts with "w" doesn't have
Remote Control. FAKE_RC_STUCK=w: its Remote Control never connects; FAKE_RC_FAIL=w: it fails to.
"""
import json
import os
import sys
import threading
import time
import uuid

def arg(name):
    """The value after `name` on the command line, if it's there."""
    a = sys.argv
    return a[a.index(name) + 1] if name in a and a.index(name) + 1 < len(a) else None


# As Claude Code: a resumed conversation goes on under its own id (a fork gets a new one).
SESSION = os.environ.get("FAKE_SESSION") or ("--fork-session" not in sys.argv and arg("--resume")) or arg("--session-id") or str(uuid.uuid4())
LATE_INIT = bool(os.environ.get("FAKE_LATE_INIT"))


def this_account(var):
    """The account's config dir's last part starts with $var."""
    pre = os.environ.get(var)
    return bool(pre and os.path.basename(os.environ.get("CLAUDE_CONFIG_DIR", "").rstrip("/")).startswith(pre))


def rc_available():
    return not this_account("FAKE_NO_RC")


def agents():
    if os.environ.get("FAKE_AGENTS"):
        sys.stdout.write(os.environ["FAKE_AGENTS"] + "\n")
        return
    try:
        with open(os.environ.get("FAKE_AGENTS_FILE", "")) as f:
            sys.stdout.write(f.read() + "\n")
        return
    except OSError:
        pass
    now = int(time.time() * 1000)
    home = os.path.expanduser("~")
    work = os.path.basename(os.environ.get("CLAUDE_CONFIG_DIR", "").rstrip("/")).startswith("w")
    print(json.dumps([a for a in [
        {"pid": 4101, "cwd": home + "/src/docs-site", "kind": "interactive", "startedAt": now - 7 * 60_000,
         "sessionId": "0b5e6c1a-0000-4000-8000-000000000001", "name": "Rewrite the install guide", "status": "busy"},
        {"pid": 4102, "cwd": home + "/src/api", "kind": "background", "startedAt": now - 3 * 3_600_000,
         "sessionId": "0b5e6c1a-0000-4000-8000-000000000002", "name": "nightly flaky-test hunt", "status": "idle"},
        {"pid": 4103, "cwd": home + "/notes", "kind": "interactive", "startedAt": now - 2 * 86_400_000,
         "sessionId": "0b5e6c1a-0000-4000-8000-000000000003", "name": "", "status": "idle"},
    ] if (a["kind"] == "background") == work]))


LOCK = threading.Lock()

# The "slow" turn: its command runs FAKE_SLOW seconds; messages that arrive meanwhile wait (as
# Claude Code holds them for the model's next step) and are echoed when it takes them in.
SLOW = {"on": False, "stop": False, "waiting": []}


# Calls to Crud-Code's own tools waiting for its answer: request id → tool use id.
MCP_CALLS = {}


def out(o):
    with LOCK:
        sys.stdout.write(json.dumps(o) + "\n")
        sys.stdout.flush()


def slow_turn():
    tid = "toolu_fake_" + uuid.uuid4().hex[:8]
    SLOW.update(on=True, stop=False)
    out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
    assistant([{"type": "tool_use", "id": tid, "name": "Bash", "input": {"command": "cargo test", "description": "Run the tests"}}])

    def finish():
        end = time.time() + float(os.environ.get("FAKE_SLOW", "2"))
        while time.time() < end and not SLOW["stop"]:
            time.sleep(0.05)
        if SLOW["stop"]:
            SLOW["on"] = False
            out({"type": "result", "subtype": "error_during_execution", "is_error": True, "terminal_reason": "aborted_tools", "session_id": SESSION})
            return
        out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": "test result: ok. 12 passed"}]}})
        read = SLOW["waiting"]
        SLOW["waiting"] = []
        for m in read:
            out({"type": "user", "session_id": SESSION, "isReplay": True, "uuid": m["uuid"], "message": m["message"]})
        said = " ".join(m["message"]["content"] for m in read if isinstance(m["message"]["content"], str))
        assistant([{"type": "text", "text": "All 12 tests pass." + (f" (You said: {said})" if said else "")}])
        SLOW["on"] = False
        result("done")

    threading.Thread(target=finish, daemon=True).start()


def quiet_turn():
    """The "quiet" turn: a few words, then nothing for FAKE_SLOW seconds with no tool running (as
    when the model stalls), then the turn ends."""
    SLOW.update(on=True, stop=False)
    out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
    said = "Let me think about that."
    for w in said.split(" "):
        out({"type": "stream_event", "session_id": SESSION, "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": w + " "}}, "parent_tool_use_id": None})

    def finish():
        end = time.time() + float(os.environ.get("FAKE_SLOW", "2"))
        while time.time() < end and not SLOW["stop"]:
            time.sleep(0.05)
        SLOW["on"] = False
        if SLOW["stop"]:
            out({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": SESSION})
            return
        assistant([{"type": "text", "text": said}])
        result("done")

    threading.Thread(target=finish, daemon=True).start()


def stream_turn():
    """The "stream" turn: a long reply (headings, lists, code, a table), its words arriving a few
    at a time, about 40 a second, over FAKE_SLOW seconds; then the turn ends."""
    SLOW.update(on=True, stop=False)
    out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
    para = ("Drawing a reply as it arrives means its newest words are laid out again and again; "
            "what matters is that the rest of the conversation isn't, and that each frame does "
            "only what changed. ")
    parts = []
    for i in range(60):
        parts.append(f"## Part {i}\n\n" + para * 3 + "\n\n- a point with `code`\n- another point\n\n"
                     "```rust\nlet v: Vec<u32> = (0..10).map(|x| x * x).collect();\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n")
    words = "".join(parts).split(" ")

    def run():
        said = []
        end = time.time() + float(os.environ.get("FAKE_SLOW", "2"))
        for i in range(0, len(words), 3):
            if SLOW["stop"] or time.time() > end:
                break
            chunk = " ".join(words[i:i + 3]) + " "
            said.append(chunk)
            out({"type": "stream_event", "session_id": SESSION, "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": chunk}}, "parent_tool_use_id": None})
            time.sleep(0.075)
        SLOW["on"] = False
        if SLOW["stop"]:
            out({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": SESSION})
            return
        assistant([{"type": "text", "text": "".join(said)}])
        result("done")

    threading.Thread(target=run, daemon=True).start()


def ok(rid, body=None):
    out({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": body or {}}})


def assistant(content):
    out({"type": "assistant", "uuid": str(uuid.uuid4()), "session_id": SESSION,
         "message": {"role": "assistant", "model": "claude-fake-1", "content": content,
                     "usage": {"input_tokens": 1200, "output_tokens": 40, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}})


def result(text):
    out({"type": "result", "subtype": "success", "is_error": False, "result": text, "session_id": SESSION,
         "total_cost_usd": 0.001, "duration_ms": 900, "usage": {}})
    # Started with --prompt-suggestions: a guess at the next prompt, as the real one sends.
    if "--prompt-suggestions" in sys.argv:
        out({"type": "prompt_suggestion", "suggestion": "commit these changes", "uuid": str(uuid.uuid4()), "session_id": SESSION})


def system(subtype, **kw):
    out({"type": "system", "subtype": subtype, "session_id": SESSION, "uuid": str(uuid.uuid4()), **kw})


QUESTIONS = [
    {"question": "Which database should the cache use?", "header": "Database", "multiSelect": False, "options": [
        {"label": "SQLite (Recommended)", "description": "One file, no server; fine for one machine",
         "preview": "```toml\n[cache]\nkind = \"sqlite\"\npath = \"~/.cache/app/cache.db\"\n```"},
        {"label": "Redis", "description": "Shared between machines; needs a server running"},
        {"label": "In memory", "description": "Fastest; gone when the app closes"}]},
    {"question": "Which platforms should the first release support?", "header": "Platforms", "multiSelect": True, "options": [
        {"label": "Linux", "description": "x86-64 and arm64"},
        {"label": "Windows", "description": "10 and 11"},
        {"label": "macOS", "description": "Apple silicon only"}]},
]


def ask(questions, pending):
    tid = "toolu_fake_" + uuid.uuid4().hex[:8]
    assistant([{"type": "text", "text": "A couple of choices before I start."}])
    assistant([{"type": "tool_use", "id": tid, "name": "AskUserQuestion", "input": {"questions": questions}}])
    rid = "fake-" + uuid.uuid4().hex[:6]
    out({"type": "control_request", "request_id": rid, "request": {
        "subtype": "can_use_tool", "tool_name": "AskUserQuestion", "display_name": "AskUserQuestion",
        "input": {"questions": questions}, "tool_use_id": tid, "requires_user_interaction": True}})
    pending[rid] = tid


def answered(tid, resp):
    if resp.get("behavior") == "allow":
        answers = resp.get("updatedInput", {}).get("answers", {})
        pairs = ", ".join(f'"{q}"="{a}"' for q, a in answers.items())
        text = f"The user answered: {pairs}. Read the answers carefully."
        out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": tid, "content": text}]}})
        assistant([{"type": "text", "text": "Thanks — going with " + "; ".join(answers.values()) + "."}])
    else:
        out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": tid, "is_error": True, "content": resp.get("message", "denied")}]}})
        assistant([{"type": "text", "text": "No problem; tell me in chat when you know."}])
    result("done")


def tasks():
    tid = "toolu_fake_" + uuid.uuid4().hex[:8]
    system("hook_started", hook_id="h1", hook_name="UserPromptSubmit", hook_event="UserPromptSubmit")
    system("hook_response", hook_id="h1", hook_name="UserPromptSubmit", hook_event="UserPromptSubmit",
           output="lint: 0 problems\n", stdout="lint: 0 problems\n", stderr="", exit_code=0, outcome="success")
    assistant([{"type": "tool_use", "id": tid, "name": "Bash", "input": {
        "command": "cargo watch -x test", "description": "Run the tests on every change", "run_in_background": True}}])
    task = {"task_id": "bfake01", "run_id": "r1", "task_type": "local_bash", "description": "Run the tests on every change", "start_time": 1797029566106}
    system("background_tasks_changed", tasks=[task])
    system("task_started", task_id="bfake01", tool_use_id=tid, description=task["description"], is_backgrounded=True, task_type="local_bash")
    out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": tid, "content": "Command running in background with ID: bfake01."}]}})
    assistant([{"type": "text", "text": "The tests now run on every change, in the background."}])
    result("done")


def replayed(text, origin):
    """A message that came from elsewhere, as --replay-user-messages shows it."""
    out({"type": "user", "session_id": SESSION, "isReplay": True, "isSynthetic": origin.get("kind") == "peer", "origin": origin,
         "message": {"role": "user", "content": text}})


def turn(text):
    out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
    assistant([{"type": "text", "text": text}])
    result("done")


def remote():
    assistant([{"type": "text", "text": "ok"}])
    result("ok")
    replayed("how far along are the tests?", {"kind": "human"})
    turn("All 12 pass; I'm on the docs now.")
    replayed("Another Claude session sent a message: …", {"kind": "peer", "name": "laptop · effects", "body": "Can you share the cache TTL you settled on?"})
    turn("Sent it: five minutes.")
    out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
    tid = "toolu_fake_" + uuid.uuid4().hex[:8]
    assistant([{"type": "tool_use", "id": tid, "name": "Bash", "input": {"command": "cargo publish", "description": "Publish the crate"}}])
    rid = "fake-" + uuid.uuid4().hex[:6]
    out({"type": "control_request", "request_id": rid, "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "cargo publish"}, "tool_use_id": tid}})
    out({"type": "control_cancel_request", "request_id": rid})
    out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "is_error": True, "content": "The user doesn't want to proceed with this tool use."}]}})
    assistant([{"type": "text", "text": "Not publishing, then."}])
    result("done")


def leave_files():
    """Stand-in session files, as the real engine leaves them (only in a temp account)."""
    import os
    d = os.environ.get("CLAUDE_CONFIG_DIR", "")
    if not d.startswith("/tmp/"):
        return
    import re
    slug = re.sub(r"[^A-Za-z0-9]", "-", os.getcwd())
    for rel in [f"projects/{slug}/{SESSION}.jsonl", f"projects/{slug}/{SESSION}/tool-results/r.txt", f"projects/{slug}/memory/MEMORY.md", f"file-history/{SESSION}/f@v1", f"session-env/{SESSION}/env"]:
        p = os.path.join(d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write("fake\n")


def window():
    """--autocompact's size if it was given one, else a 200k model's."""
    a = sys.argv[1:]
    if "--autocompact" in a:
        v = a[a.index("--autocompact") + 1]
        if v != "auto":
            return int(v), "settings"
    return 200000, "model-default"


def context_usage(tokens):
    cfg = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.expanduser("~/.claude")
    cwd = os.getcwd()
    slug = "".join(c if c.isalnum() else "-" for c in cwd)
    size, source = window()
    mem = [{"path": f"{cfg}/CLAUDE.md", "type": "User", "tokens": 412},
           {"path": f"{cwd}/CLAUDE.md", "type": "Project", "tokens": 1830},
           {"path": f"{cwd}/docs/style.md", "type": "Project", "tokens": 640},
           {"path": f"{cfg}/projects/{slug}/memory/MEMORY.md", "type": "AutoMem", "tokens": 210}]
    used = max(tokens, 12622)
    return {"categories": [{"id": "system_prompt", "name": "System prompt", "tokens": 1933, "kind": "used"},
                           {"id": "system_tools", "name": "System tools", "tokens": 8572, "kind": "used"},
                           {"id": "memory_files", "name": "Memory files", "tokens": 3092, "kind": "used"},
                           {"id": "messages", "name": "Messages", "tokens": max(used - 13597, 0), "kind": "used"},
                           {"id": "free_space", "name": "Free space", "tokens": max(size - 33000 - used, 0), "kind": "free"}],
            "totalTokens": used, "maxTokens": size, "rawMaxTokens": size, "autocompactSource": source,
            "autoCompactThreshold": size - 33000, "isAutoCompactEnabled": True, "memoryFiles": mem}


# MCP servers, as mcp_status reports them.
MCP = [
    {"name": "github", "status": "connected", "scope": "user", "tools": [{"name": "create_issue"}, {"name": "list_prs"}, {"name": "get_pr"}]},
    {"name": "postgres", "status": "failed", "error": "Connection closed", "scope": "project"},
    {"name": "linear", "status": "needs-auth", "scope": "claudeai"},
]


# The "agents" scene: the agents at work, by id (as background_tasks_changed lists them), and
# every one there was.
AGENTS = {}
AGENTS_ALL = {}
# The client asked for what agents say (initialize's forwardSubagentText), not only their tools.
AGENTS_TEXT = {"on": False}
# Permission an agent waits for: request id → what gets the answer.
AGENT_ASKS = {}


def now():
    t = time.time()
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t)) + f".{int(t * 1000) % 1000:03d}Z"


class FakeAgent:
    """One of Claude's agents, as the engine tells of it."""

    def __init__(self, what, under=None):
        self.id, self.call, self.what, self.under = "a" + uuid.uuid4().hex[:16], "toolu_fake_" + uuid.uuid4().hex[:8], what, under
        self.began = time.time()
        AGENTS_ALL[self.id] = self

    def message(self, kind, content):
        out({"type": kind, "uuid": str(uuid.uuid4()), "session_id": SESSION, "parent_tool_use_id": self.call, "agent_id": self.id, "message": {"role": kind, "content": content}})

    def start(self, prompt, call=None):
        """Started by the call shown (another one than its first, when it's sent a message)."""
        call = call or self.call
        self.began = time.time()
        AGENTS[self.id] = {"task_id": self.id, "task_type": "local_agent", "subagent_type": "general-purpose", "description": self.what, "start_time": int(self.began * 1000)}
        system("background_tasks_changed", tasks=list(AGENTS.values()))
        kw = {"parent_task_id": self.under.id} if self.under else {}
        system("task_started", task_id=self.id, tool_use_id=call, description=self.what, subagent_type="general-purpose", is_backgrounded=True,
               spawn_depth=2 if self.under else 1, task_type="local_agent", prompt=prompt, written_at=now(), **kw)

    def says(self, text):
        if AGENTS_TEXT["on"]:
            self.message("assistant", [{"type": "text", "text": text}])

    def runs(self, name, given, got, doing, ask=False, wait=0.0, tid=None):
        """A tool call, what it's doing as the task's progress, and its result `wait` seconds on."""
        tid = tid or "toolu_fake_" + uuid.uuid4().hex[:8]
        self.message("assistant", [{"type": "tool_use", "id": tid, "name": name, "input": given}])
        system("task_progress", task_id=self.id, tool_use_id=self.call, description=doing, last_tool_name=name, written_at=now())
        no = False
        if ask:
            rid, answer = "fake-" + uuid.uuid4().hex[:6], threading.Event()
            AGENT_ASKS[rid] = said = {"answer": answer}
            out({"type": "control_request", "request_id": rid, "request": {"subtype": "can_use_tool", "tool_name": name, "input": given, "tool_use_id": tid, "agent_id": self.id}})
            answer.wait()
            no = said.get("behavior") != "allow"
        time.sleep(wait)
        self.message("user", [{"type": "tool_result", "tool_use_id": tid, "content": "Denied by user" if no else got, "is_error": no}])

    def ends(self, report):
        """Its report to whoever started it, and its end; Claude reads the report as a turn."""
        tid = "toolu_fake_" + uuid.uuid4().hex[:8]
        self.message("assistant", [{"type": "tool_use", "id": tid, "name": "SubagentHandback", "input": {"message": report}}])
        self.message("user", [{"type": "tool_result", "tool_use_id": tid, "content": "Report delivered."}])
        AGENTS.pop(self.id, None)
        system("task_updated", task_id=self.id, patch={"status": "completed", "end_time": int(time.time() * 1000)}, written_at=now())
        system("task_notification", task_id=self.id, tool_use_id=self.call, description=self.what, status="completed",
               summary="This agent's report was delivered to you as a message.", usage={"duration_ms": int((time.time() - self.began) * 1000)}, written_at=now())
        system("background_tasks_changed", tasks=list(AGENTS.values()))
        if not self.under:
            out({"type": "user", "isReplay": True, "uuid": str(uuid.uuid4()), "session_id": SESSION, "parent_tool_use_id": None,
                 "origin": {"kind": "peer", "from": self.id, "senderTaskId": self.id, "handback": True, "handbackReportText": report, "name": self.what, "body": "[Subagent hand-back] " + report},
                 "message": {"role": "user", "content": report}})
            out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
            assistant([{"type": "text", "text": f"“{self.what}” is back: {report}"}])
            result("done")


def agents_turn(home):
    """The "agents" turn: two started in the background, and the turn ends; they go on."""
    a, b = FakeAgent("Find the callers"), FakeAgent("Write the test")
    asked = {a: "Find every caller of parse_iso.", b: "Write a test for parse_iso."}
    for x, prompt in asked.items():
        assistant([{"type": "tool_use", "id": x.call, "name": "Agent", "input": {"description": x.what, "subagent_type": "general-purpose", "prompt": prompt, "run_in_background": True}}])
        x.start(prompt)
        out({"type": "user", "session_id": SESSION, "parent_tool_use_id": None, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": x.call, "content": f"Async agent launched successfully.\nagentId: {x.id}"}]}})
    assistant([{"type": "text", "text": "Two agents are on it; I'll tell you what they find."}])
    result("done")
    step = float(os.environ.get("FAKE_SLOW", "2")) / 4

    def callers():
        a.says("I'll search the sources first.")
        a.runs("Bash", {"command": "grep -rn parse_iso src", "description": "Find parse_iso"}, "src/protocol.rs:72:pub fn parse_iso\nsrc/history.rs:311: parse_iso(at)", "Running grep -rn parse_iso src", wait=step)
        c = FakeAgent("Read history.rs", under=a)
        a.runs("Agent", {"description": c.what, "prompt": "Read src/history.rs."}, "Async agent launched successfully.", "Read history.rs", tid=c.call)
        c.start("Read src/history.rs.")
        c.runs("Bash", {"command": "wc -l src/history.rs"}, "1702 src/history.rs", "Running wc -l src/history.rs", wait=step)
        c.ends("It parses each message's time.")
        a.says("One caller: **src/history.rs**, for a message's time.")
        a.ends("One caller, in src/history.rs.")

    def test():
        b.says("The test goes beside the function.")
        b.runs("Write", {"file_path": home + "/parse_test.rs", "content": "#[test]\nfn iso() {}\n"}, "File created successfully.", "Writing parse_test.rs", ask=True, wait=step)
        b.ends("The test is written.")

    for f in (callers, test):
        threading.Thread(target=f, daemon=True).start()


def pass_on(text):
    """A message for an agent, that Claude passes on with SendMessage: one at work answers, one
    that ended starts again with it."""
    x = next((a for i, a in AGENTS_ALL.items() if f"({i})" in text), None)
    said = text.split("\n\n", 1)[-1]
    if not x:
        assistant([{"type": "text", "text": "There's no such agent."}])
        result("done")
        return
    tid, again = "toolu_fake_" + uuid.uuid4().hex[:8], x.id not in AGENTS
    assistant([{"type": "tool_use", "id": tid, "name": "SendMessage", "input": {"to": x.id, "summary": "from the user", "message": said}}])
    if again:
        x.start(said, call=tid)
    out({"type": "user", "session_id": SESSION, "parent_tool_use_id": None, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": "Message sent."}]}})
    assistant([{"type": "text", "text": "Passed on."}])
    result("done")
    x.says(f"Got it: {said}")
    if again:
        threading.Timer(float(os.environ.get("FAKE_SLOW", "2")) / 4, x.ends, ["Done that too."]).start()


def main():
    pending = {}
    tokens = 0
    prompts = {}
    leave_files()

    def init():
        out({"type": "system", "subtype": "init", "session_id": SESSION, "model": "claude-fake-1", "cwd": ".",
             "permissionMode": sys.argv[sys.argv.index("--permission-mode") + 1] if "--permission-mode" in sys.argv else "default", "mcp_servers": [], "tools": [], "slash_commands": [],
             "capabilities": ["interrupt_cancel_queued_v1"]})

    # FAKE_LATE_INIT: only once the first message comes, as Claude Code does (its id unknown till then).
    late = LATE_INIT
    if not late:
        init()
    for line in sys.stdin:
        if late and '"type": "user"' in line.replace('"type":"user"', '"type": "user"'):
            late = False
            init()
        try:
            m = json.loads(line)
        except ValueError:
            continue
        t = m.get("type")
        if t == "control_request":
            sub = m["request"].get("subtype")
            if sub == "initialize":
                import os
                AGENTS_TEXT["on"] = m["request"].get("forwardSubagentText") is True
                ok(m["request_id"], {"commands": [], "models": [], "account": {"subscriptionType": os.environ.get("FAKE_PLAN", "Claude Max")}, "claude_code_version": "fake",
                                     "remote_control_available": rc_available(), "remote_control_auto_enable": os.environ.get("FAKE_RC_AUTO") == "1"})
            elif sub == "remote_control":
                if m["request"].get("enabled"):
                    system("bridge_state", state="ready")
                    ok(m["request_id"], {"session_url": "https://claude.ai/code/session_fake01", "bridge_session_id": "cse_fake01"})
                    if this_account("FAKE_RC_FAIL"):
                        system("bridge_state", state="failed", error="your organization has turned Remote Control off")
                    elif not this_account("FAKE_RC_STUCK"):
                        system("bridge_state", state="connected", bridge_epoch=1)
                else:
                    ok(m["request_id"])
            elif sub == "get_settings":
                import os
                cfg = os.environ.get("CLAUDE_CONFIG_DIR") or os.path.expanduser("~/.claude")
                try:
                    with open(os.path.join(cfg, "settings.json")) as f:
                        eff = json.load(f)
                except (OSError, ValueError):
                    eff = {}
                ok(m["request_id"], {"effective": eff, "sources": [{"source": "userSettings", "settings": eff}], "errors": []})
            elif sub == "get_context_usage":
                ok(m["request_id"], context_usage(tokens))
            elif sub == "get_task_output":
                ok(m["request_id"], {"output": "running 12 tests\ntest result: ok. 12 passed\n", "total_bytes": 44, "truncated": False})
            elif sub == "rewind_files" and m["request"].get("dry_run"):
                ok(m["request_id"], {"canRewind": True, "filesChanged": ["src/cache.rs", "src/main.rs"], "insertions": 12, "deletions": 3})
            elif sub == "rewind_files":
                ok(m["request_id"], {"canRewind": True, "skippedLinks": 0})
            elif sub == "rewind_conversation":
                u = m["request"].get("target_message_uuid")
                ok(m["request_id"], {"rewound": True, "targetMessageUuid": u, "prefillText": prompts.get(u, ""), "removedUserMessageUuids": [u]})
            elif sub == "side_question":
                ok(m["request_id"], {"response": "It reads the TTL from `CACHE_TTL`, falling back to 300 seconds.", "synthetic": False})
            elif sub == "interrupt":
                gone = [w["uuid"] for w in SLOW["waiting"]] if m["request"].get("cancel_queued") else []
                if m["request"].get("cancel_queued"):
                    SLOW["waiting"] = []
                ok(m["request_id"], {"still_queued": [], "cancelled": gone})
                SLOW["stop"] = True
            elif sub == "cancel_async_message":
                u = m["request"].get("message_uuid")
                hit = [w for w in SLOW["waiting"] if w["uuid"] == u]
                SLOW["waiting"] = [w for w in SLOW["waiting"] if w["uuid"] != u]
                ok(m["request_id"], {"cancelled": bool(hit)})
            elif sub == "get_usage":
                import datetime, os
                soon = lambda h: (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=h)).isoformat()
                five, week = (float(x) for x in os.environ.get("FAKE_USAGE", "42,67").split(","))
                ok(m["request_id"], {"subscription_type": "max", "rate_limits_available": True, "rate_limits": {
                    "five_hour": {"utilization": round(five), "utilization_precise": five, "resets_at": soon(2.3)},
                    "seven_day": {"utilization": round(week), "utilization_precise": week, "resets_at": soon(61)},
                    "seven_day_opus": None}})
            elif sub == "mcp_status":
                ok(m["request_id"], {"mcpServers": MCP})
            elif sub == "mcp_toggle":
                for srv in MCP:
                    if srv["name"] == m["request"].get("serverName"):
                        srv["status"] = "connected" if m["request"].get("enabled") else "disabled"
                        srv.pop("error", None)
                out({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"]}})
            elif sub == "mcp_reconnect":
                name = m["request"].get("serverName")
                if name == "postgres":
                    out({"type": "control_response", "response": {"subtype": "error", "request_id": m["request_id"], "error": "Connection closed"}})
                else:
                    ok(m["request_id"])
            elif sub == "mcp_authenticate":
                ok(m["request_id"], {"authUrl": "https://mcp.linear.app/authorize?client=fake", "requiresUserAction": True})
            elif sub == "stop_task":
                ok(m["request_id"])
                system("task_notification", task_id=m["request"].get("task_id"), status="stopped", summary="stopped", output_file="")
                system("background_tasks_changed", tasks=[])
            else:
                ok(m["request_id"])
        elif t == "control_response":
            r = m.get("response", {})
            call = MCP_CALLS.pop(r.get("request_id"), None)
            if call:
                # Crud-Code's answer to one of its own tools, called below ("crud …"): the result.
                rpc = r.get("response", {}).get("mcp_response", {}).get("result", {})
                said = "".join(c.get("text", "") for c in rpc.get("content", []))
                out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": [{"type": "text", "text": said}], "is_error": bool(rpc.get("isError"))}]}})
                assistant([{"type": "text", "text": "It's shown above."}])
                result("done")
                continue
            said = AGENT_ASKS.pop(r.get("request_id"), None)
            if said:
                said["behavior"] = r.get("response", {}).get("behavior")
                said["answer"].set()
                continue
            tid = pending.pop(r.get("request_id"), None)
            if tid:
                answered(tid, r.get("response", {}))
        elif t == "user" and SLOW["on"]:
            SLOW["waiting"].append(m)
        elif t == "user":
            c = m.get("message", {}).get("content")
            text = c if isinstance(c, str) else " ".join(p.get("text", "") for p in c if isinstance(p, dict))
            if m.get("uuid"):
                prompts[m["uuid"]] = text
            # (A task handed over by Crud-Code, or an answer it brings: the word is the task's own.)
            body = text.split("\n\n", 1)[1] if text.startswith("[") and "\n\n" in text else text
            word = (body.split() or [""])[0].lower()
            if word == "ask":
                ask(QUESTIONS, pending)
            elif word == "ask1":
                ask(QUESTIONS[:1], pending)
            elif word == "tasks":
                tasks()
            elif word == "agents":
                agents_turn(os.getcwd())
            elif text.startswith("I'm looking at your agent"):
                out({"type": "user", "session_id": SESSION, "isReplay": True, "uuid": m.get("uuid"), "message": m["message"]})
                pass_on(text)
            elif word == "limit":
                import time as _t
                out({"type": "rate_limit_event", "session_id": SESSION, "rate_limit_info": {"status": "rejected", "resetsAt": int(_t.time()) + 7200, "rateLimitType": "five_hour"}})
                out({"type": "result", "subtype": "success", "is_error": True, "result": "You've hit your limit · resets 5pm", "session_id": SESSION,
                     "duration_ms": 300, "total_cost_usd": 0, "usage": {}})
            elif word == "overage":
                # Past the plan's limit, going on on extra usage (a slow turn, to be stopped).
                import time as _t
                r = int(_t.time()) + 7200
                out({"type": "rate_limit_event", "session_id": SESSION, "rate_limit_info": {"status": "allowed", "resetsAt": r, "rateLimitType": "five_hour", "isUsingOverage": True,
                     "unifiedWindows": {"five_hour": {"utilization": 1.0, "resetsAt": r, "status": "allowed"}, "seven_day": {"utilization": 0.4, "resetsAt": r + 86400, "status": "allowed"}}}})
                slow_turn()
            elif word == "slow":
                slow_turn()
            elif word == "quiet":
                quiet_turn()
            elif word == "stream":
                stream_turn()
            elif word == "show":
                # Claude showing a folder (the rest of the message) with Crud-Code's show_files.
                tid = "toolu_show" + str(len(prompts))
                out({"type": "stream_event", "session_id": SESSION, "event": {"type": "message_start", "message": {}}, "parent_tool_use_id": None})
                assistant([{"type": "tool_use", "id": tid, "name": "mcp__crud__show_files", "input": {"paths": [text.split(None, 1)[1] if " " in text else "/"]}}])
                out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": [{"type": "text", "text": "Shown to the user."}]}]}})
                assistant([{"type": "text", "text": "It's open above."}])
                result("done")
            elif word == "crud":
                # "crud show_report {json}": Claude calling one of Crud-Code's own tools, as claude
                # does: the tool use, then the call to Crud-Code's server; its answer is the result.
                _, name, args = (text.split(None, 2) + ["", "{}"])[:3]
                tid = "toolu_crud" + str(len(prompts))
                assistant([{"type": "tool_use", "id": tid, "name": "mcp__crud__" + name, "input": json.loads(args)}])
                rid = "mcp_" + tid
                MCP_CALLS[rid] = tid
                out({"type": "control_request", "request_id": rid, "request": {"subtype": "mcp_message", "server_name": "crud", "message": {"jsonrpc": "2.0", "id": len(prompts), "method": "tools/call", "params": {"name": name, "arguments": json.loads(args)}}}})
            elif word == "remote":
                remote()
            elif word == "code":
                assistant([{"type": "text", "text": "Clean up old logs (a dry run first):\n\n```powershell\nGet-ChildItem -Path C:\\Logs -Recurse -Filter *.log | Where-Object { $_.LastWriteTime -lt (Get-Date).AddDays(-30) } | Remove-Item -WhatIf\n```\n\nAnd the script for the nightly job:\n\n```powershell\n$ErrorActionPreference = 'Stop'\nforeach ($f in Get-ChildItem C:\\Logs -Filter *.log) {\n    if ($f.Length -gt 1MB) {\n        Compress-Archive -Path $f.FullName -DestinationPath \"$($f.FullName).zip\" -Force\n        Remove-Item $f.FullName\n    }\n}\nWrite-Host 'done'\n```"}])
                result("done")
            elif word == "shell":
                assistant([{"type": "text", "text": "That needs root, so run it yourself:\n\n```bash\nsudo perf record -g --call-graph dwarf -o /tmp/perf.data -- ./target/release/bench\n```\n\nThen, to check what it caught:\n\n```console\n$ perf report -i /tmp/perf.data --stdio | head\n# Samples: 12K of event 'cycles'\n```"}])
                result("done")
            elif word == "paras":
                assistant([{"type": "text", "text": "No, that isn't confirmed. What we know is that the PC can't reach the server on port 445 and can't resolve the name. It could be:\n\n- **The firewall policy** (our side). That would be a policy change.\n- **The tunnel's selectors.** This is a tunnel change.\n\nDNS is a separate issue.\n\nA more accurate version:\n\n> Making it work would need network changes somewhere between the office and the datacenter, and possibly coordination with them.\n\nIf you want to say for sure, run the packet sniffer from earlier."}])
                result("done")
            elif word == "essay":
                parts = ["## How the cache works", ""]
                for i in range(1, 31):
                    parts.append(f"{i}. Step {i}: the request is checked against the cache; a miss goes to the origin." if i % 5 == 0 else f"{i}. Step {i}: nothing interesting happens here.")
                parts += ["", "That's the whole Cache story."]
                assistant([{"type": "text", "text": "\n".join(parts)}])
                result("done")
            elif word == "say":
                # "say <text>": that as Claude's reply (\\n for a new line).
                assistant([{"type": "text", "text": (text.split(None, 1) + [""])[1].replace("\\n", "\n")}])
                result("done")
            elif word == "fill":
                tokens = int((text.split() + ["150000"])[1])
                out({"type": "stream_event", "session_id": SESSION, "parent_tool_use_id": None,
                     "event": {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                               "usage": {"input_tokens": tokens - 300, "output_tokens": 300, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}}})
                assistant([{"type": "text", "text": f"The context now holds about {tokens} tokens."}])
                result("ok")
            elif word == "edit":
                tid = "toolu_fake_" + uuid.uuid4().hex[:8]
                assistant([{"type": "tool_use", "id": tid, "name": "Edit", "input": {"file_path": "src/cache.rs", "old_string": "let ttl = 60;", "new_string": "let ttl = 300;"}}])
                out({"type": "user", "session_id": SESSION, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": "The file was updated."}]}})
                assistant([{"type": "text", "text": "Raised the cache TTL to five minutes."}])
                result("done")
            else:
                assistant([{"type": "text", "text": "ok"}])
                result("ok")


if __name__ == "__main__":
    if sys.argv[1:2] == ["agents"]:
        agents()
    else:
        main()
