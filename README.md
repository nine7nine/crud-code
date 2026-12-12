# Crud-Code

A desktop app for the official **Claude Code** CLI, with your personal and work accounts side by
side in tabs. It drives `claude` in headless streaming mode. The conversation stays terminal-style,
with streaming markdown, diffs drawn like `git diff`, slash commands, `@`-file mentions and vim
editing. Everything around it (the new-tab launcher, the folder browser, settings) is drawn like a
desktop app. Written in Rust on SDL3.

Crud-Code started as **crud-cli**, a notcurses terminal front-end. That C version still lives in
`legacy/`; see [Legacy: crud-cli](#legacy-crud-cli) below.

> Unofficial, third-party project — not affiliated with or endorsed by Anthropic. It uses your
> existing Claude Code installation through the official `claude` CLI.

## Build and run

```sh
scripts/sdl.sh fetch      # once: the pinned, patched SDL3 source
cargo build --release     # → target/release/crud-code
```

```sh
crud-code [dir] [--account <name>] [-c | -r <name|id>] [--model <m>] [--pick] [--settings]
```

Started with no folder (from `packaging/crud-code.desktop`, or with `--pick`), the window opens on
the new-tab launcher.

## Accounts

Accounts are Claude Code logins, each with its own config directory (`CLAUDE_CONFIG_DIR`).
Personal is `~/.claude`; work is `~/.claude-work` if it exists. Settings → Accounts logs them in.

`~/.config/crud-code/config.json` can name more accounts and map folders to them; see
`src/config.rs`. If you used crud-cli, the first start copies `~/.config/crud-cli` and
`~/.local/state/crud-cli` over and leaves the old folders as they were.

**Sidebar.** Hidden until you want it: ☰ beside the tabs (or Ctrl+Shift+B) opens a list of
every session, to switch between them. Pills at its top pick what it lists:
- Tabs: your tabs, then "New session…".
- Devices: the Claude sessions running on this computer outside Crud-Code (a click opens a
  copy), then other devices' (a click starts a message to one), and any cloud ones found.

Other devices' sessions come from the same lookup as the Sessions page. While it runs it names
the accounts it's still waiting on, and afterwards the accounts it looked on. The sidebar is as
see-through as the window (Settings → Opacity).

Drag its edge to make it wider or narrower. Settings → Window → "Sidebar width" keeps a width
(type one, or take the one you dragged to). `--sidebar` starts with it open (`--sidebar devices` on Devices).

**One window.** Starting Crud-Code again opens what you asked for (a folder, a scratch chat, the
launcher) as a tab in the window you have, and brings it to the front. `--new-window` gives a
window of its own.

**New tabs.** Ctrl+T (or +) opens the launcher, which shows:
- recent folders from both accounts
- a filter that also takes a path
- a folder browser (Ctrl+O)
- the account picked from the folder mapping (Tab overrides it)

Ctrl+Shift+T opens the same folder on the other account.

**Sessions already running.** The launcher's "Devices" tab (Ctrl+Tab there) lists, under "This
computer", the Claude Code sessions running here on every account, in a terminal or in the
background. Claude Code's own `claude agents --json` supplies the list. Enter on one:
- If it's a Crud-Code tab, you go to that tab.
- Otherwise, a new tab opens with a copy of its conversation, to carry on here. The original
  keeps running where it is. (A session that hasn't said anything yet has nothing to copy.)

Under "Other devices", "Find sessions on your other devices" lists your Remote Control sessions
elsewhere (Ctrl+R looks again):
- Claude Code lists them only from a session with Remote Control on. So the lookup starts a
  small one on each account for a moment: unsaved, its only tool the session list, on Haiku.
- It signs in with your subscription, as tabs do, never an API key. A work account's runs in
  the work sandbox.
- Claude Code doesn't say which device each session is on, so they're listed together.

Enter on one starts a message to it. Only a Claude session with Remote Control on can reach
another device's, so you land in a tab on that account that has it on, or else a new scratch tab
with it turned on (it says why it's there), with the request started for you to finish. A
session whose device is offline can't be reached: it's listed last, dimmed, and Enter or a click
does nothing.

If the lookup finds any of your cloud sessions (Claude Code on the web), they show under "Cloud",
and Enter starts a message to one the same way. (claude.ai chats aren't Claude Code sessions:
Claude Code can't list them.)

Ctrl+R refreshes the list.

**Scratch chats.** For quick questions you don't want kept. "New scratch chat" sits at the top
of the launcher (or press Ctrl+Shift+N, or start with `--scratch`). It works on any account, and
its tab's dot is hollow:
- **Where it runs:** each chat gets a fresh folder of its own, so two open at once never share
  files, and a chat can't touch a project unless you point it at one.
- **Closing it:** deletes everything it left: its sessions, file checkpoints and leftovers, the
  engine's project folder for it, and the folder itself. A crash is cleaned up at the next start.
- **Keeping it:** `/keep [name]` keeps it (named after your first question unless you give a
  name). The launcher lists it by that name, to pick up where you left off.

**The work sandbox.** Work tabs run inside bubblewrap.
- **What they see:** the system read-only, their own folders, and your toolchains. They can't see
  the rest of your home folder, your other processes, or your keyring.
- **Signing:** commits are signed through your gpg-agent outside the sandbox, so the key never goes
  in.
- **GitHub:** work tabs use their own login (Settings → Work & handoffs → GitHub).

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

- **Tabs:** Ctrl+Tab and Alt+1…9 switch tabs, and Ctrl+Shift+W closes one. Drag tabs, or use
  Ctrl+Shift+PgUp/PgDn, to reorder them. Ctrl+Shift+B opens or closes the sidebar.
- **Copying:** selecting copies the text's own lines, so wrapped rows join back up. The
  markers and indents around text aren't copied ("⏺ ", "> ", "$ ", line numbers). A long
  command pastes into a terminal as the one line it is. Every code block has a **copy** button
  that copies its code exactly as written, tabs included.
- **Engine:** Ctrl+Shift+R restarts a tab's engine.
- **Settings:** Ctrl+, opens them.
- **Everything else:** `/help` lists the rest.

## Legacy: crud-cli

The original notcurses terminal front-end, in `legacy/`. It needs:
- the official `claude` CLI
- notcurses (core) with headers
- a C compiler, `make` and `pkg-config`

```sh
make -C legacy                                # → legacy/crud-cli
sudo make -C legacy install PREFIX=/usr       # → /usr/bin/crud-cli
crud-cli [options] [prompt]
```

| Flag | Description |
| --- | --- |
| `-c`, `--continue` | resume the most recent session in this directory |
| `-r`, `--resume [name\|id]` | resume a session by name/id (no arg: pick from a list) |
| `-n`, `--name <name>` | name this session (shown in the resume picker) |
| `--model <m>` | model alias (`opus`, `sonnet`, `haiku`, …) |
| `--effort <level>` | `low` · `medium` · `high` · `xhigh` · `max` |
| `--permission-mode <m>` | `default` · `acceptEdits` · `plan` · `bypassPermissions` |
| `--add-dir <dirs...>` | extra directories the engine may access |
| `--agent <agent>` | session agent |
| `--claude-bin <path>` | engine binary (else `$CRUD_CLAUDE_BIN`, else `claude`) |

## License

[MIT](LICENSE)
