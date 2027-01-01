# Crud-Code

A desktop app for the official **Claude Code** CLI. Your personal and work accounts sit side by
side in tabs. Conversations are drawn terminal-style; everything around them is drawn like a
desktop app. Written in Rust on SDL3, with OpenGL (or Vulkan), on Wayland.

> Unofficial, third-party project — not affiliated with or endorsed by Anthropic. It runs your
> existing Claude Code installation through the official `claude` CLI.

## What it does

- **Two accounts, one window:** personal (`~/.claude`) and work (`~/.claude-work`) tabs, each
  with its own login.
- **Sandboxes:** each account sees as much of the computer as you choose (bubblewrap): only its
  own folders, everything but the other accounts, or everything. Kept to its own folders, an
  account has a home of its own, so what it logs into stays logged in, apart from yours; the links
  its programs open (`az login`, `gcloud auth login`…) and their windows come out through
  Crud-Code, asked about in the tab or terminal first. An account's tabs and terminals share one
  kernel keyring, `/tmp` and `/run/user` (a vault unlocked in its terminal is unlocked for its
  Claude), and `sudo` in them asks, then runs outside in a terminal of its own.
- **Handoffs:** `/send` passes a message to another tab, across accounts, and you see it before
  it goes. Claude can ask any other open tab of its account by name (`ask_tab`), on this computer
  or another one's host, with files: on another computer they're copied into the tab's folder
  (`.crud-inbox/`, ignored by git) over Crud-Code's own link. A file dropped on another
  computer's tab is copied there the same way.
- **Launcher and sessions:**
  - recent folders from both accounts, and a folder browser;
  - every past session by name, last used first (where it opens; Settings → Behaviour can turn
    it off);
  - sessions already running elsewhere;
  - a search of past conversations.
- **Scratch chats:** each runs in a throwaway folder that's deleted on close, unless you `/keep`
  it. Claude can hand a task to one and get its answer back.
- **Agents' chats** (off at first; Settings → Behaviour): what each of Claude's agents reads,
  writes and says goes to a chat of its own, and the main one stays Claude's. Rows under the input
  box switch between them, as does `/tasks`; what you type in an agent's chat Claude passes on to it.
- **Folded commands** (off at first; Settings → Behaviour): each command Claude runs in two rows,
  opened with a click, and an arrow to fold and open it instead of the dot.
- **Other computers:** tabs that run on another of your computers over SSH and keep running when
  this one closes or loses its connection. Their files, git, terminals and panels are that
  computer's. Crud-Code finds a computer again when its address changes.
- **Terminals:** the title bar's >_ is yours, in your home folder; each tab's >_ is its own, in
  its folder and its account's sandbox. A shell code block's >_ puts its command at that
  terminal's prompt, for you to run (sudo and the like).
- **Files:**
  - text files open to read, and to quote into a message;
  - a small editor with find and replace;
  - config files checked as you type, with Claude Code's own check of settings.json;
  - PDFs open in Crud-Edit where it's installed, and Claude gets its tools: a sandboxed tab's
    paths are checked against its sandbox, and it works only on the documents inside it.
- **Panels:** Claude can show these in the conversation. Tables and reports copy cleanly into
  email and Teams. Each can be switched off in Settings → Built-in tools.
  - reports, tables and trees
  - live processes, perf profiles and sanitizer logs
  - build, lint and test problems, from any compiler's or test runner's log; PowerShell scripts checked without running them (PSScriptAnalyzer, commands and parameters, Graph scopes)
  - git history, GitHub stats and files
  - Arch packages, the system (disks, the journal, services), the network, a JSON file's shape
  - this computer's own documentation (man pages, C and C++ headers, PowerShell help), looked up
    before searching online; `/man <page>` shows a man page
- **Project memory:** a map of the project's files kept in memory. Claude gets a short card of it
  at the start and after a compaction, and `lookup` gives where a name is with its code, a file's
  outline or a document's section in one call (in other projects the conversation names, too).
  `/map` shows it.
- **Commands that open panels without asking Claude:** `/ps`, `/system`, `/net`, `/pkg`, and
  `/check`, which runs the folder's checks and shows what failed.
- **Macros:** named sequences in Settings → Macros, each with its own steps; `/crud <name> [args]`
  runs one. A step is shell lines (in a terminal of the macro's own), a prompt (a message or a
  /command, as typed in the tab), or a tab to go to.
- **Plan usage:** each account's 5-hour and weekly use, and whether its extra usage is on (with
  its cap), in Settings → Plan usage, read from Claude Code's own cache. A tab stops at the plan's
  limit rather than going on on extra usage, unless that account is allowed to there.
- **Nothing of Claude's on your commits:** Co-Authored-By lines and session links stay off unless
  an account turns them on.
- **The rest of Claude Code:** Remote Control, worktree tabs, `/mcp`, `/memory`, the status line,
  and the slash commands.

F1 (or Ctrl+/) shows every key; `/help` lists the commands.

## Install

On Arch Linux:

```sh
cd packaging/arch && makepkg -si
```

You need an x86-64-v3 CPU (Intel Haswell or AMD Zen, or newer) and Wayland. The `claude` CLI
comes from Anthropic's own installer.

## Build

```sh
cargo build --release     # target/release/crud-code
scripts/check.sh          # rustfmt, clippy, the tests (--sanitizers: again under ASan and TSan)
```

SDL3 comes with the source (`third_party/SDL`, with the patches in `patches/`) and is linked
statically, so a build needs CMake and a C compiler. The Vulkan shaders are committed already
compiled, and every other dependency (the terminals' alacritty_terminal included) is a Rust crate
that cargo fetches.

## Run

```sh
crud-code [dir] [message…] [options]
```

| Option | What it does |
| --- | --- |
| `--account <name>` | which account (else the folder's, else the default) |
| `-c`, `-r <name\|id>` | carry on the folder's last session, or resume one |
| `--model`, `--effort`, `--permission-mode` | as in `claude` |
| `--scratch`, `--pick`, `--settings` | open a scratch chat, the launcher, or the settings |
| `--new-window` | a window of its own (otherwise it opens in the one that's running) |

`crud-code --help` lists every option. Accounts and folder mappings live in
`~/.config/crud-code/config.json`; `src/config.rs` describes them.

## License

[MIT](LICENSE)
