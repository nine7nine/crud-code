# Crud-Code

A desktop app for the official **Claude Code** CLI, with your personal and work accounts side by
side in tabs. It drives `claude` in headless streaming mode. The conversation stays terminal-style,
with streaming markdown, diffs drawn like `git diff`, slash commands, `@`-file mentions and vim
editing. Everything around it (the new-tab launcher, the folder browser, settings) is drawn like a
desktop app. Written in Rust on SDL3.

Crud-Code started as **crud-cli**, a notcurses terminal front-end in C. Everything it did is here
(its flags too); the C version is in the git history before it was removed.

> Unofficial, third-party project — not affiliated with or endorsed by Anthropic. It uses your
> existing Claude Code installation through the official `claude` CLI.

## Build and run

```sh
cargo build --release     # → target/release/crud-code
scripts/check.sh          # rustfmt, clippy (warnings fail), the tests, then the tests under
                          # AddressSanitizer + LeakSanitizer and ThreadSanitizer (nightly;
                          # SKIP_ASAN=1, SKIP_TSAN=1 skip them)
```

SDL3 comes with the source: `third_party/SDL` is the pinned release with our patches
(`patches/sdl-codename.patch`, then `patches/sdl-crud.patch`: Vulkan takes see-through windows),
built and linked statically, Wayland only. A build needs CMake and a C compiler for it;
`scripts/sdl.sh` remakes and checks the tree.

It draws with Vulkan (SDL's GPU API), or with OpenGL where Vulkan can't start; Settings →
Appearance → Graphics picks one, and says which is drawing. The Vulkan shaders are committed
compiled (`scripts/shaders.sh` remakes them with glslc), so a build needs no shader compiler.

Only x86-64-v3 CPUs and newer are supported (AVX2, FMA, BMI2: Intel since Haswell in 2013, AMD
since Zen in 2017). `.cargo/config.toml` builds for them, and so does the Arch package. Older
CPUs are out of scope.

```sh
crud-code [dir] [message…] [options]
```

| Option | What it does |
| --- | --- |
| `dir` | the folder to work in (else the current one) |
| `message…` | words after it are sent as the first message |
| `--account <name>` | which account (else the folder's, else the default) |
| `-c`, `--continue` | carry on the folder's most recent session |
| `-r`, `--resume <name\|id>` | resume a session by name or id |
| `-n`, `--name <name>` | name the session |
| `--model <m>` | model alias (`opus`, `sonnet`, `haiku`, …); else `$CRUD_MODEL` |
| `--effort <level>` | `low` · `medium` · `high` · `xhigh` · `max` |
| `--permission-mode <m>` | `default` · `acceptEdits` · `plan` · … |
| `--add-dir <dir>` | another folder Claude may work in (repeatable; the sandbox's rules apply) |
| `--agent <agent>` | the session's agent |
| `--scratch` | a scratch chat |
| `--pick` | the new-tab launcher |
| `--settings` | the settings |
| `--claude-bin <path>` | the `claude` to run (else `$CRUD_CLAUDE_BIN`, else `claude`) |
| `--new-window` | a window of its own, even with Crud-Code already running |

Started with no folder (from the menu entry, `packaging/crud-code.desktop`), the window opens on a
scratch chat on the default account, ready to type into; with `--pick`, on the new-tab launcher.
With Crud-Code already running, a start opens what it asked for in that window (with no folder:
the launcher, for another tab).

### Install on Arch Linux

```sh
cd packaging/arch
makepkg -si               # builds what's committed on the checked-out branch, then installs it
```

It installs `crud-code`, its menu entry and its icon. The `claude` CLI comes from Anthropic's own
installer.

## Accounts

Accounts are Claude Code logins, each with its own config directory (`CLAUDE_CONFIG_DIR`).
Personal is `~/.claude`; work is `~/.claude-work` if it exists. Settings → Accounts logs them in.

`~/.config/crud-code/config.json` can name more accounts and map folders to them; see
`src/config.rs`. If you used crud-cli, the first start copies `~/.config/crud-cli` and
`~/.local/state/crud-cli` over and leaves the old folders as they were.

**One window.** Starting Crud-Code again opens what you asked for (a folder, a scratch chat, the
launcher) as a tab in the window you have, and brings it to the front. `--new-window` gives a
window of its own.

**New tabs.** Ctrl+T (or +) opens the launcher, which shows:
- recent folders from both accounts
- a filter that also takes a path
- a folder browser (Ctrl+O)
- the account picked from the folder mapping (Tab overrides it)

Ctrl+Shift+T opens the same folder on the other account.

**Sessions already running.** The launcher's "Running" tab (Ctrl+Tab there) lists the Claude
Code sessions running on this computer, on every account, in a terminal or in the background.
Claude Code's own `claude agents --json` supplies the list. Enter on one:
- If it's a Crud-Code tab, you go to that tab.
- Otherwise, a new tab opens with a copy of its conversation, to carry on here. The original
  keeps running where it is. (A session that hasn't said anything yet has nothing to copy.)

Ctrl+R refreshes the list.

**Scratch chats.** For quick questions you don't want kept. "New scratch chat" sits at the top
of the launcher (or press Ctrl+Shift+N, or start with `--scratch`). It works on any account, and
its tab's dot is hollow:
- **Where it runs:** each chat gets a fresh folder of its own, so two open at once never share
  files, and a chat can't touch a project unless you point it at one.
- **Closing it:** deletes everything it left: its sessions, file checkpoints and leftovers, the
  engine's project folder for it, and the folder itself. A crash is cleaned up at the next start.
- **Keeping it:** `/keep [name]` keeps it under that name (with none: its `/rename` name, else
  `scratch-1`, `scratch-2`, …). The launcher lists it by that name, to pick up where you left off.

**Sandboxes.** Each account picks how much of this computer its Claude sees (Settings →
Sandbox & handoffs), using bubblewrap:
- **Only its own folders** (work accounts, unless you change it): the system read-only, the tab's
  folder, the account's folders, and your toolchains. Not the rest of your home folder, your
  other processes, or your keyring. Extra folders can be added, read-write or read-only.
- **Hides the other accounts:** everything but the other accounts' Claude folders and the folders
  mapped to them, and anything else you add to its list.
- **Sees everything** (personal accounts, unless you change it).
- **Signing:** a tab kept to its own folders signs commits through your gpg-agent outside the
  sandbox, so the key never goes in.
- **GitHub:** work tabs, and any tab kept to its own folders, use their own login (Settings →
  Sandbox & handoffs → GitHub).

**Sending between tabs.** `/send` sends a message from any tab to another one, on any account:
personal → work, work → personal, or between two tabs on the same account. The reply comes back
to the tab that sent it.
- `/send @work …`, `/send @personal …` or `/send @2 …` narrow where it goes: an account, or a tab
  by number. Typing `@` lists them. `/send` on its own sends your next message.
- You always see where it's going before it's sent. The reply is shown when it arrives, and
  Claude only gets it with your next message if you say so.
- In personal tabs, Claude can also hand a task to work with its `ask_work` tool. It has no way
  to send anything from work to personal: only you can.
- Every step is logged to `~/.local/state/crud-code/handoffs.jsonl`.

**Editing config files.** Settings → Files lists the files behind it all: Crud-Code's config.json,
and each account's settings.json, CLAUDE.md and settings.local.json. Edit opens one here:
- **Checked as you type:** JSON mistakes (where, in plain words), a key set twice, a setting name
  that looks misspelt ("modle": did you mean "model"?), and imports in CLAUDE.md that point at
  nothing.
- **Checked by Claude Code itself:** a moment after you stop typing, the settings are read by
  Claude Code, in a sandbox with no network and with every command in them replaced by `true`,
  so nothing in the file runs. It reports wrong types (one makes Claude Code ignore the whole
  file) and what it drops without a word, like a hook for an event that doesn't exist.
- **Saving:** broken JSON is never saved. You're asked first if Claude Code would ignore the file,
  or if the file changed on disk since you opened it (Claude Code writes settings.local.json
  itself). The old version is kept as `<file>.bak`; Load .bak brings it back into the editor.
- **Keys:** Ctrl+S saves, Ctrl+Z/Ctrl+Y undo and redo, F8 goes to the next problem,
  Ctrl+Shift+F formats JSON, Esc closes. Claude Code's own `.claude.json` is shown, never written.

**Nothing of Claude's on your commits.** Claude Code can add "Co-Authored-By: Claude" and a link
to the claude.ai session to the commits and pull requests Claude makes. Crud-Code keeps both off in
its tabs unless an account turns them on: Settings → Claude Code → Behaviour has a switch for each.
The switch writes your choice into that account's settings.json, so `claude` in a terminal follows
it too.

**Remote Control.** `/remote-control` in a tab turns on Claude Code's Remote Control for it:
- The tab shows up in the Claude app and on claude.ai/code, so you can carry on from your phone.
  What you type there, and the answers you give to its prompts, show in the tab too.
- Claude in the tab can list and message your sessions on other devices (and they can message
  it). Messages from elsewhere are marked with where they came from.
- An account with "Enable Remote Control for all sessions" on in Claude Code turns it on in
  every tab by itself. `/remote-control off` turns it off for that tab.
- Claude Code makes the connection; Crud-Code never handles your sign-in. While it's on, the
  conversation is also kept on claude.ai. Team and Enterprise plans need an Owner to allow it.

## Keys

- **Every key:** F1 (or Ctrl+/) shows them all on a page of their own, from anywhere, with the
  part for where you are first: the conversation, the Sessions page, Settings or the file editor.
  Typing goes into the search box in the title bar and narrows the list (`tab`, `ctrl+shift`,
  `paste`…). Esc, F1 again or Close goes back to where you were. `/keybindings` opens it too.
- **Pictures:** what a Read of an image or a screenshot tool returned, and pictures attached to
  a message, show as thumbnails in the conversation (PNG, JPEG, GIF's first frame, WebP: what
  Claude takes). Click one to see it whole; ← → go through the conversation's others, Esc goes
  back. A resumed transcript's pictures stay in the transcript, and those that arrive while it
  runs wait on disk: each is read when it comes into view, and let go once it hasn't been drawn
  for a minute.
- **A repository's history:** `/git` opens a page with the tab's repository as GitHub shows
  it: the commits newest first, by day (the subject, who and when, the short hash, the branches
  and tags there), and the one chosen beside them: its message, who and when, the files it
  changed with + − counts, then each file's changes with the old and new line numbers, coloured
  as code is in the conversation (a click on a file goes to its changes; ↑ ↓ the commits, n p
  the files). `/diff` opens it on the changes not committed yet, including files not added.
  Either takes a folder: `/git Github/crud-cli`, `/diff ~/work/api` (a path, or a name in the
  tab's folder or home). Or ask Claude ("show me the git history of crud-cli"): it opens the
  page for you with its `show_git` tool, and none of what the page shows is sent to it.
  Otherwise it all happens in Crud-Code, with no Claude. Git runs in the tab's sandbox (a work tab's) without
  the network, and none of the repository's own programs run (fsmonitor, hooks, an external
  diff, textconv, signature checks), so a repository Claude can write to can't make the page
  run anything outside it.
- **Themes and text colours:** Settings → Appearance picks the window's theme, and apart from
  it, the colours of the text and code (the conversation, a file opened to read, the git page):
  the theme's own, or Tokyo Night, Dracula, Gruvbox, Nord or Solarized Dark for dark themes, and
  Solarized Light, GitHub Light, Catppuccin Latte or Gruvbox Light for light ones. Each kind keeps
  its own choice, so going to a light theme never leaves light text on it. Contrast: Normal (the
  colours as they are), High (text at least 4.5 : 1 against the background) or Highest (7 : 1).
- **Files to read, here:** a text file (code, notes, configs) opens in Crud-Code to read, in the
  conversation's colours with line numbers: a file path clicked in the conversation (at its line,
  for `src/main.rs:42`), a text file clicked in the file browser, or `/open <file>` (its name is
  enough: found in this tab's folder, the folders under it, or home; `/open main.rs:42` for a
  line). Select lines and **Quote in message** puts them in your message with the file and line
  numbers, so Claude gets just those lines rather than reading the whole file. **Edit**
  (Ctrl+E) lets you change it; Ctrl+S saves, asking first if the file changed on disk since, and
  keeps the version before in Crud-Code's state folder (the last 100). Keys and credential files
  aren't opened here, and nothing of a file goes to Claude unless you quote it.
- **Reports:** when Claude sums up work (an overnight run, builds, tests, benchmarks, fixes),
  it can use Crud-Code's `show_report` tool rather than long Markdown. It's drawn as a panel in
  the conversation: a card with the status and summary, the key figures as tiles, then each
  section as a titled card of bullets (each with a ✓, ✗ or ! if it has one), tables (figures set
  right; cells with a status, a bar or a sparkline) and progress bars. It's drawn from what Claude
  sent, so a resumed conversation shows it again, and it costs about what the same thing in
  Markdown would. **Copy** under it puts it on the clipboard formatted for mail, Teams, ITGlue or
  a document (its figures as boxes, statuses as coloured pills, tables lined up), and
  **Markdown** copies it as Markdown.
- **Tables:** for a table (hosts, users, licences, versions, results, a comparison, or a CSV or
  TSV file) Claude uses Crud-Code's `show_table` tool rather than a Markdown table. It's drawn as
  a panel: figures set right, statuses (passed, failed, enabled, expired…) as coloured pills,
  percentages as bars, a totals row that adds sizes and durations in their own units, and any
  column sorted by a click on its name. **Copy** puts it on the clipboard formatted, as HTML with
  its styles inline, which keeps its look pasted into Outlook, Teams, ITGlue, a document or a
  spreadsheet (with lined-up plain text for what can't take that). **Markdown** copies it as a
  Markdown table. Both copy every row, in the order shown. A work tab reads its file inside its
  sandbox.
- **Running processes, live:** ask what's running or how much CPU or memory something takes
  ("how much is crud-code using?", "top 30 processes", "the real-time audio threads", "kernel
  threads by CPU") and Claude uses Crud-Code's `show_processes` tool rather than `ps` and `top`:
  a panel in the conversation with each one's CPU now (a bar of one core), memory (its share,
  PSS, so shared memory isn't counted twice), threads, scheduling (FIFO or RR priority, nice),
  user and age, the totals, and the last minute of CPU. Named processes come under their
  parents, with their children; otherwise it's a ranked list, as long as you asked for (up to
  100), by CPU, memory, threads, priority, newest, oldest or name, picked when shown so the
  rows stay put. Either can be only kernel threads (or none), only real-time ones, one user's,
  or those running, blocked or zombies; and it can list threads rather than processes (a real-time
  audio thread usually lives in an ordinary process). Crud-Code reads `/proc` itself (everyone's
  processes and the kernel's threads), every second while the panel is on screen and not at all
  when it isn't; **Stop** freezes it, **Resume** carries on. The pointer over one shows its
  command line. Claude hears the figures once, short. A work tab sees only the processes in its
  own sandbox.
- **Profiles:** after profiling something with `perf`, Claude hands the `perf.data` (or folded
  stacks from another profiler, or `perf script`'s saved output) to Crud-Code's `show_profile`
  tool rather than reading `perf report`. A flame graph in the conversation (each thread, then
  each function as wide as its time; the program's own frames red to orange, libraries amber, the
  kernel blue): a click on a frame zooms in, the path above it zooms back out, and the pointer
  over one shows its share. **Top functions** lists the hottest by their own time, with the time
  including what they call; a click on one shows it in the graph. Crud-Code runs `perf script`
  itself, inside a work tab's sandbox; Claude hears the hottest functions, short, not thousands of
  lines.
- **Sanitizer and Valgrind logs:** when a run under AddressSanitizer, LeakSanitizer,
  ThreadSanitizer, MemorySanitizer, UndefinedBehaviorSanitizer or Valgrind's Memcheck leaves a log,
  Claude hands its path to Crud-Code's `show_sanitizer` tool rather than reading it. The same problem
  reported again and again is shown once with a count (leaks with their bytes added up), worst
  first, in a panel: what it is, what more the sanitizer said, and where it happened, was freed
  and was allocated, in the program's own code (a Rust leak inside the standard library's
  generic code names the program's function it was for). A click on a problem shows its stacks,
  the runtime's and system's frames faint; **Show stacks** shows them all. A click on a place
  opens the file at that line. Claude gets back a short list of the distinct problems and where
  they are, not the log. A work tab's log is read inside its sandbox.
- **GitHub repositories:** ask about your GitHub, your repositories or one repository's stats
  and Claude uses Crud-Code's `show_github` tool rather than running `gh` itself. Your (or
  someone's) profile in a panel: the last year's contributions calendar (GitHub's greens; the
  pointer over a day says how many), what they were (commits, pull requests, issues, reviews),
  the repositories most contributed to, the best day and the streaks; then the repositories,
  latest first, each with its description, what it's forked from, its language, stars, forks
  and when it was last pushed to. Or one repository: its
  stars, forks, watchers, open issues and pull requests and latest release, its topics, a bar of
  its languages, its recent commits and its workflow runs (passed, failed or running). A click
  on a repository or commit opens it on GitHub. Claude hears a short summary. Crud-Code runs the
  GitHub CLI for it; a work tab runs it inside its sandbox, logged in as the work account
  (Settings), never with your own login.
- **Files and folders to look through:** ask Claude to show you a folder or some files ("show
  me my Downloads") and it uses Crud-Code's own `show_files` tool: a small file browser in the
  conversation. A path bar (a click on a folder in it goes there), then the folders and files,
  each with a preview or an icon in its kind's colour, its name, what it is and its size, in a
  strip that scrolls sideways (‹ ›, a trackpad, Shift+wheel). A click on a folder goes in; on a
  picture, shows it whole in Crud-Code (← → go through the others); on a text file, opens it to
  read here (below); on any other file, opens it in its usual app. It's always eight files
  tall, from the start and from folder to folder, so what's under it stays put. It's only for looking: nothing in it changes a
  file. Browsing happens in
  Crud-Code and nothing of it, nor the files' contents, goes to Claude, so it costs next to
  nothing (Claude always has the tool at hand: it isn't left for it to search for). `/files`
  opens one without asking Claude: this tab's folder, or one named as a path or just by name
  (`/files downloads`, `/files dow`: found in this tab's folder or home, any case). Anything
  else (`/files the invoices from March`) is for Claude to find, and it shows them. A photo's
  preview is the camera's own small copy when it has one; one shrunk is kept in the shared
  thumbnail cache, so it's quick the next time. A file Claude reads or writes that the conversation can't
  show as text (a PDF, an Office or LibreOffice document, an e-book, an SVG, a video, a font, a
  web page it wrote) gets one too. Previews come from
  the desktop's own thumbnailers, the ones GNOME's Files uses, so Crud-Code carries no renderers
  for them: the shared thumbnail cache first (KDE's Dolphin fills it too), else the thumbnailer
  for the file's type, run in a bubblewrap sandbox (no network, nothing of home but that file),
  its result kept in the cache for the file manager too. A file with no thumbnailer gets a card
  with what it is, its name and size. Pictures Crud-Code decodes itself (PNG, JPEG, GIF, WebP)
  are read straight from the file. On Linux for now; elsewhere, files other than those pictures
  get the card.
- **Tabs:** Ctrl+Tab and Alt+1…9 switch tabs, and Ctrl+Shift+W closes one. Drag tabs, or use
  Ctrl+Shift+PgUp/PgDn, to reorder them. When they don't all fit, they scroll along the bar (the
  wheel, or ‹ › at its ends, which count the tabs out of sight and light up when one of them
  needs you); the tab you're on is always in view.
- **Sidebar:** ☰ beside the tabs (or Ctrl+Shift+B) lists every tab, then the Claude sessions
  running on this computer outside Crud-Code (a click opens a copy in a new tab). The tabs go
  into ☰ and the window grows by the sidebar's width, so the conversation keeps its size; hidden,
  the window shrinks back. A maximized window can't grow, so there the conversation makes room.
  Drag its edge to make it wider or narrower; the width is kept for next time. Ctrl+Shift+B also
  puts the keyboard in it: ↑ ↓ choose, Enter opens, Delete closes a tab, Esc goes back to the
  conversation. It's the window's glass, tinted, as see-through as the rest.
- **Copying:** selecting copies the text's own lines, so wrapped rows join back up. The
  markers and indents around text aren't copied ("⏺ ", "> ", "$ ", line numbers). A long
  command pastes into a terminal as the one line it is. Every code block has a **copy** button
  that copies its code exactly as written, tabs included.
- **While Claude works:** what you send goes to Claude at once, and it reads it at its next step
  (after the command running now, say), the way Claude Code takes it. It shows dim at the end
  until then. ↑ takes back the last one to edit it, and Esc puts back whatever Claude hasn't
  read. If the turn ends first, Claude answers it in a turn of its own. Commands and handoff tasks
  still wait for the turn's end.
- **Search every conversation:** the Sessions page (Ctrl+T) has a "Search" tab that finds past
  conversations on every account by what was said in them (what you typed and what Claude wrote
  back; not tool output). Each result shows the words in context, its account and folder; Enter
  reopens it in a new tab (or goes to its tab, or opens a copy if it's running elsewhere). The
  first search reads every transcript, which takes a few seconds; after that only what's new.
- **When the plan's limit is reached:** the tab says when it resets. With Settings › Appearance ›
  "Carry on by itself when the plan's limit resets" on (it's off unless you turn it on), the tab
  sends "continue" a minute after the reset, and what was queued follows. That uses plan usage, as
  any message does. Esc in the tab, or sending something yourself, calls it off.
- **Plan usage on every account:** the Sessions page (Ctrl+T) has a "Plan usage" tab: each
  account's session and week limits, how much is used and when each resets, without a tab open on
  it. Checking starts each account's Claude Code for a moment (with its hooks and MCP servers
  off, and a work account's in its sandbox) and sends no prompt, so it uses none of the plan.
- **MCP servers:** `/mcp` lists this tab's servers with their state, tools and where each comes
  from. Enter reconnects one (or opens its sign-in page, or turns it back on); Space turns one off
  or on for the folder, which Claude Code remembers. `/mcp add …`, `/mcp remove …` and the other
  `claude mcp` subcommands run Claude Code's own, as this tab's engine runs (its account and
  sandbox), and the tab's engine restarts to pick up a change.
- **Worktree tabs:** `/worktree [name]` opens a new tab whose Claude works in a git worktree of
  the repository (Claude Code's own `--worktree`: `.claude/worktrees/<name>`, on branch
  `worktree-<name>`), so the folder itself is left alone. Its header shows how far it has gone
  (ahead of and behind the branch it came from, uncommitted changes). Closing the tab removes the
  worktree and its branch if nothing was done in it; otherwise it's kept, and the tab you're on
  says so. `/worktree list` shows them; `/worktree remove <name>` removes one (`--force` even with
  work in it).
- **Again, or another way:** `/retry` has Claude answer the last prompt again (asking first
  whether to undo what the last reply changed in the files). In `/rewind` (Esc Esc), "A new tab
  from before it" branches: a new tab with the conversation as it was before that prompt, the
  prompt in its input box to change, and this tab left as it is.
- **Dropping files:** drag a file or folder from your file manager onto a tab. Images (PNG, JPEG,
  GIF, WebP) are attached as a pasted image is; anything else goes in as an `@` mention. A tab
  kept to its own folders says when it can't see what you dropped (`/add-dir` lets it in).
  Dropping a folder on the Sessions page opens a tab there.
- **Engine:** Ctrl+Shift+R restarts a tab's engine.
- **Settings:** Ctrl+, opens them.
- **Sleep:** the computer doesn't go to sleep while a tab is working (a logind lock, as
  `systemd-inhibit` takes; a tab waiting for you doesn't count). The screen still locks and
  turns off. Settings → Appearance → Sleep turns it off.
- **Memory and context:** `/memory` lists the memory files Claude reads in this tab, with what
  each costs; Enter opens one in the file editor. `/context 150k` sets this tab's limit: from 100k the engine
  compacts within it; under that, you're told when it's passed, to `/compact`. The header meter
  turns red as the context nears where it compacts. Settings sets an account's default.
- **Status line:** an account's `statusLine` command (settings.json) runs here as in Claude
  Code, with the same JSON on stdin; its rows, colours kept, show under the input box. It runs in
  the account's sandbox. `/statusline <what to show>` has Claude set one up.
- **Claude Code's own screens:** `/hooks` and `/permissions` open settings.json in the file editor,
  `/theme` opens Appearance, `/release-notes` shows what's new in the version a tab runs, and
  `/logout` logs the tab's account out (after asking).
- **Continuing in a terminal:** Claude Code's own `claude --resume` list leaves out
  conversations that apps started, Crud-Code's included. `/terminal` copies the command that
  continues this tab's conversation there (`cd <folder> && claude --resume <id>`, with the
  account's config folder when it isn't `~/.claude`). Close the tab before running it.
- **Everything else:** `/help` lists the rest.

## License

[MIT](LICENSE)
