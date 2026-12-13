# Crud-Code

A desktop app for the official **Claude Code** CLI. Your personal and work accounts sit side by
side in tabs. Conversations are drawn terminal-style; everything around them is drawn like a
desktop app. Written in Rust on SDL3, with Vulkan (OpenGL as a fallback), on Wayland.

> Unofficial, third-party project — not affiliated with or endorsed by Anthropic. It runs your
> existing Claude Code installation through the official `claude` CLI.

## What it does

- **Two accounts, one window:** personal (`~/.claude`) and work (`~/.claude-work`) tabs, each
  with its own login.
- **Sandboxes:** each account sees as much of the computer as you choose (bubblewrap): only its
  own folders, everything but the other accounts, or everything.
- **Handoffs:** `/send` passes a message to another tab, across accounts, and you see it before
  it goes.
- **Launcher and sessions:**
  - recent folders from both accounts, and a folder browser;
  - sessions already running elsewhere;
  - a search of past conversations;
  - each account's plan usage.
- **Scratch chats:** each runs in a throwaway folder that's deleted on close, unless you `/keep`
  it.
- **Terminals:** the title bar's >_ is yours, in your home folder; each tab's >_ is its own, in
  its folder and its account's sandbox. A shell code block's >_ puts its command at that
  terminal's prompt, for you to run (sudo and the like).
- **Files:**
  - text files open to read, and to quote into a message;
  - a small editor with find and replace;
  - config files checked as you type, with Claude Code's own check of settings.json.
- **Panels:** Claude can show these in the conversation. Tables and reports copy cleanly into
  email and Teams. Each can be switched off in Settings → Built-in tools.
  - reports and tables
  - live processes
  - perf profiles
  - sanitizer logs
  - build, lint and test problems, from any compiler's or test runner's log; PowerShell scripts checked without running them (PSScriptAnalyzer, commands and parameters, Graph scopes)
  - git history, GitHub stats and files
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
scripts/check.sh          # rustfmt, clippy, the tests, then the tests under ASan and TSan
```

SDL3 comes with the source (`third_party/SDL`, with the patches in `patches/`) and is linked
statically, so a build needs CMake and a C compiler. The Vulkan shaders are committed already
compiled, and every other dependency (the terminals' alacritty_terminal included) is a Rust crate
that cargo fetches. On Arch:

```sh
sudo pacman -S --needed base-devel rust cmake pkgconf wayland libxkbcommon libglvnd dbus bubblewrap
```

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
