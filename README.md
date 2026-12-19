# agyx (`tern-agy`)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024%20(%3E%3D1.85)-orange)](https://www.rust-lang.org/)
[![Protocol: TSP](https://img.shields.io/badge/Tern-Surface%20Protocol-0ea5e9)](https://docs.stencil.so/tern/)
[![Protocol: ACP v1](https://img.shields.io/badge/ACP-v1-10b981)](https://agentclientprotocol.com/)

A native [Tern](https://docs.stencil.so/tern/) terminal frontend for the official Antigravity CLI (`agy`), built in Rust with [`tern-sdk`](https://github.com/stencil-hq/tern-sdk) and [`agent-client-protocol`](https://agentclientprotocol.com/) (ACP v1).

Inside Tern, `agyx` spawns `agy acp --sandbox` over stdio and renders streaming responses, collapsible reasoning traces, task plans, syntax-highlighted diffs, clickable tool inspectors, interactive follow-up forms, and explicit safety approvals natively through the **Tern Surface Protocol (TSP)**. Outside Tern, `agyx` automatically delegates to the official `agy` CLI with your flags preserved.

> **Third-party notice:** `agyx` is an independent open-source frontend, not an official Google or Stencil product. Authentication, credentials, model routing, tool execution, and Google API traffic stay entirely inside the official `agy` binary. Using this frontend does not bypass account limits, quotas, or existing Antigravity permission rules.

---

## How It Works & Tern Integration

```text
Tern Pane (TSP + OSC 2 / 9 / 5522 / 7501)
   ▲
   │  tern-sdk (native UI tree, semantic tokens, keyboard/mouse events)
   ▼
agyx (Rust binary)
   ▲
   │  ACP v1 over stdio JSON-RPC (agent-client-protocol)
   ▼
agy acp --sandbox (official Antigravity CLI subprocess)
```

`agyx` follows Tern Surface App conventions so it behaves like a first-class Tern citizen:

- **Native Surface UI (`tern-sdk`)**: Uses Tern semantic kinds, theme tokens, overlays, and the 4-page `<prefs>` modal (`EDIT`, `UNDO`, and `SEND` surface features) rather than a custom style system.
- **Program Status (`OSC 7501`)**: Emits live `idle`, `working`, `blocked` (`permission` / `question` / `auth`), `done`, and `error` status updates to Tern's tabs and session sidebars.
- **Dynamic Pane Title (`OSC 2`)**: Syncs the Tern tab/pane title in priority order (`/rename` label → ACP session title → first user prompt → `Antigravity · <workspace>`) and clears it cleanly on exit.
- **Rich Clipboard Paste (`OSC 5522`)**: Enables unsolicited paste events so `Cmd+V` / `Ctrl+Shift+V` delivers screenshots, images (up to 10 MiB), file URI lists, and text directly through Tern, with local clipboard fallback (`arboard` / `wl-clipboard` / `xclip`).
- **Attention Notifications (`OSC 9` + Desktop)**: Sends terminal attention alerts and desktop notifications (`osascript` on macOS, `notify-send` on Linux) when long turns (`>= 8s`) finish or approvals await (toggleable in `/settings`).
- **Tern Splits (`tern open`)**: Opens files from tool cards directly in a right-hand Tern split (`tern open --split right`) when the `tern` CLI is on `PATH`.
- **Tern Restart & Session Restore**: Persists each `TERN_PANE` → ACP session binding under `~/.local/state/agyx/pane-sessions/`. Supports `-r`/`--resume <id>`, `--restore [id]`, and automatic restore when relaunched in an interrupted Tern pane (or automatically across Tern session daemon restarts with the bundled [`tern-plugin/agyx-restore`](tern-plugin/agyx-restore) host plugin).
- **Automatic Non-Tern Fallback**: When launched in any terminal without Tern Surface Protocol support, `agyx` transparently execs the official `agy` CLI forwarding `--cwd`, `--add-dir`, `--agent`, `--model`, `--mode`, `--effort`, `--sandbox`/`--no-sandbox`, `-c`/`--conversation`, and initial prompt.

---

## Requirements

- **[Tern](https://docs.stencil.so/tern/)** terminal with Surface Protocol support *(optional for non-Tern fallback; `tern` on `PATH` enables `Open in split`)*
- **Official Antigravity CLI (`agy`)** on `PATH` with `agy acp` support
- **Rust toolchain `>= 1.85`** (Rust edition 2024) for building from source
- **Linux clipboard tools (optional)**: `wl-clipboard` (Wayland) or `xclip` (X11) for local clipboard fallback

---

## Installation

### Homebrew (macOS & Linux)

```sh
brew install nanyuantingfeng/tap/agyx
```

### Shell Installer (prebuilt binary)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nanyuantingfeng/tern-agy/releases/latest/download/agyx-installer.sh | sh
```

### Build from Source

Clone this repository and install with Cargo into `~/.cargo/bin`:

```sh
git clone https://github.com/nanyuantingfeng/tern-agy.git
cd tern-agy
cargo install --path . --locked
```

> Note: The repository is named `tern-agy` and compiles the `agyx` executable.

### Auto-Restore Across Tern Daemon Restarts (Optional Plugin)

Tern automatically relaunches `omp` and built-in `tern acp` panes after a session daemon restart, while standalone shell commands return to an idle shell. To have Tern automatically relaunch `agyx` panes into their previous ACP session after a daemon restart or crash, link or install the bundled host plugin:

```sh
# From a local clone:
tern plugin link ./tern-plugin/agyx-restore

# Or directly from GitHub:
tern plugin install github.com/nanyuantingfeng/tern-agy/tern-plugin/agyx-restore
```

If you configure `agyx` as a Tern Agent Block command (`Settings › Agents › Default`), `agyx` also auto-restores interrupted pane sessions natively via `TERN_PANE` without extra flags. Pass `--new` to force a fresh session.

### First-Time Setup

1. Verify local prerequisites (`agy` binary, Tern environment detection):

   ```sh
   agyx --doctor
   ```

2. Sign in once through the official `agy` CLI (or run `/account` / `/login` inside `agyx`):

   ```sh
   agy acp --login
   ```

3. Start inside any project directory in Tern:

   ```sh
   agyx
   ```

<details>
<summary>Troubleshooting</summary>

- **`agyx: command not found`**: Ensure `~/.cargo/bin` (or Homebrew's `bin` directory) is on your `PATH`:
  ```sh
  export PATH="$HOME/.cargo/bin:$PATH"
  ```
- **Authentication required / session disconnected**: Run `agy acp --login` in your shell, or open `/account` (or `/login`) inside `agyx` to trigger the official terminal sign-in flow.
- **Inspect environment as JSON**: Run `agyx --doctor --json` to check detected `agy` version, resolved `cwd`, and Tern environment variables (`TERM_PROGRAM` / `TERN_SESSION_ID`).
- **Native UI does not open (falls back to `agy`)**: Confirm you launched `agyx` inside a Tern pane that supports the Tern Surface Protocol.
- **Image paste on macOS & Linux**: Inside Tern, `Cmd+V` / `Ctrl+Shift+V` uses OSC 5522 directly. `Ctrl+V`, `Alt+V`, and `/paste-image` read from the system clipboard via `arboard` (and `wl-clipboard` / `xclip` on Linux). Pasting a local image file path also auto-attaches the image.

</details>

---

## Usage

```sh
agyx                                           # Start a new interactive session in the current folder
agyx -c                                        # Resume the most recent session in this workspace
agyx --resume <session-id>                     # Load a specific ACP session (-r / --conversation)
agyx --restore                                 # Restore this Tern pane's last session
agyx --new                                     # Force a fresh session (skip Tern pane auto-restore)
agyx --cwd /path/to/repo --add-dir ../shared   # Primary workspace + extra workspace roots
agyx --model gemini-4-hydrogen --thinking high --mode plan
agyx "Summarize recent changes in src/"        # Start interactively with an initial prompt
agyx --doctor                                  # Check agy and Tern prerequisites
```

### Core Workflows

- **Streaming Transcript & Tool Activity**: Multi-stage connection progress, collapsible reasoning blocks, task plans, unified/split diffs, inline image previews, and clickable `Inspect` / `Open in split` actions on tool steps.
- **Keyboard-First Composer, Steering & Batch Queue**: Press `/` for local commands and ACP-advertised workflows/skills, press `@` to attach files, directories (with `Tab` drill-down), or images, press `Enter` while busy to queue follow-ups (delivered together as a single batch by default, or one-by-one in `/settings`), press `Alt+Enter` (or click `Steer`) to interrupt the active turn and immediately redirect the agent, and switch model, reasoning effort, or mode directly from the dock bar.
- **Explicit Tool Approvals**: Permission prompts render commands and diffs inline. Use `Tab` / `Shift+Tab` to select, `Ctrl+Y` to approve, and `Ctrl+N` to deny — `Enter` never approves a tool call. When the backend only offers `AllowOnce`, `agyx` also offers session-scoped `Always allow (session)` and safe command/tool-prefix rules (all sent using the server's real `allow` option ID and clearable anytime in `/permissions`).
- **Interactive Follow-Ups**: ACP `elicitation/create` requests open in a native modal supporting single-select, multi-select, boolean, text, number/integer inputs, and validated external URL prompts (`https://` or `localhost`).
- **Workspace Sessions & Search**: Browse, filter, resume, start, or close workspace sessions in `/sessions`; set local display labels with `/rename`; search the current transcript with `/find` (`Ctrl+F`); export transcripts to Markdown or JSON with `/export`.
- **Usage, Quota & Preferences**: Inspect ACP context token usage, official `agy /usage` quota tables, and active runtime details in `/usage` (`Overview`, `Details`, `Raw report`). Customize appearance, diff layout, frame rate cap, reduced motion, sandbox mode, and remembered model defaults in `/settings`.

---

## Reference

<details>
<summary>CLI Flags</summary>

| Flag / Argument | Description |
| --- | --- |
| `--cwd <dir>` | Set primary agent workspace directory (defaults to current directory) |
| `--add-dir <dir>` | Attach an additional workspace root (repeatable) |
| `--agy <executable>` | Override official `agy` executable path (defaults to `agy` on `PATH`) |
| `--agent <name>` | Select a custom `agy` agent profile passed to `agy acp` |
| `--model <id\|label>` | Apply initial ACP model option after connecting |
| `--mode <id\|label>` | Apply initial ACP session mode option (default: `auto`) |
| `--thinking`, `--effort <level>` | Apply initial ACP reasoning effort level |
| `--append-system-prompt <text>` | Append instructions via ACP session metadata when supported |
| `--sandbox` / `--no-sandbox` | Override saved `/settings` `--sandbox` flag for `agy acp` |
| `--max-fps <5-60>` | Cap native streaming frame rate (default: `25`) |
| `--motion <auto\|full\|reduced>` | Override animation preference (`reduce` alias accepted) |
| `-c`, `--continue` | Resume or load the most recent conversation in this workspace |
| `-r`, `--resume <id>`, `--conversation <id>` | Resume or load a specific ACP conversation ID on startup |
| `--restore [id]` | Restore a specific ACP conversation ID, or the current Tern pane's last session |
| `--new` | Force a fresh conversation even if the current Tern pane was interrupted |
| `-i`, `--prompt-interactive <prompt>`, `[PROMPT]` | Submit an initial prompt automatically once connected |
| `--doctor [--json]` | Verify local `agy` and Tern prerequisites without login or model calls |
| `-V`, `--version` | Print installed `agyx` version |
| `-h`, `--help` | Show CLI usage help |

</details>

<details>
<summary>Slash Commands</summary>

Type `/` in the composer to filter both local frontend commands and any workflows or skills advertised by your `agy` session.

| Command | Aliases | Behavior |
| --- | --- | --- |
| `/model [id\|label]` | `/models` | Switch active ACP model |
| `/effort [level]` | `/thinking` | Switch reasoning effort (`low`, `medium`, `high`, `xhigh`, `max`) |
| `/mode [mode]` | — | Switch execution mode (`auto`, `default`, `accept-edits`, `plan`) |
| `/usage` | `/quota`, `/context`, `/ctx`, `/status` | View context usage, official account quota, and runtime details |
| `/account` | — | Sign in, switch accounts via official login, or check quota |
| `/login` | — | Open official sign-in options (works while disconnected) |
| `/switch-account` | `/reauth` | Confirm logout and switch account via official login |
| `/settings` | `/config`, `/preferences`, `/prefs` | Open 4-page `<prefs>` modal (`Appearance & UI`, `Session & Model`, `Permissions & Sandbox`, `Keybindings`) |
| `/permissions` | — | Inspect active mode, sandbox status, ACP capabilities, and session allow rules |
| `/sessions` | `/resume`, `/conversation`, `/switch` | Browse, filter, resume, create, or close workspace sessions |
| `/new` | `/clear` | Start a new ACP conversation |
| `/rename [name]` | — | Set or clear a local display name for the current conversation |
| `/find [query]` | `/search` | Search messages, thoughts, tools, and diffs in the current conversation |
| `/queue` | `/queued` | Inspect, reorder, pull into draft, or drop queued follow-up prompts |
| `/paste-image` | `/clip` | Attach an image or screenshot from the system clipboard |
| `/export [file.md\|json]` | — | Export the current transcript as Markdown or JSON inside the workspace |
| `/expand` | — | Expand all thought and tool cards |
| `/collapse` | — | Collapse all thought and tool cards |
| `/keys` | `/shortcuts`, `/hotkeys` | Show keyboard shortcuts reference |
| `/help` | `/commands`, `/palette` | Browse all local commands, workflows, and skills |
| `/exit` | `/quit` | Close `agyx` and shut down its `agy` subprocess cleanly |

</details>

<details>
<summary>Keyboard Shortcuts</summary>

**Composer & Editing**
- `Enter`: Send prompt (or queue while busy; selects highlighted `/` or `@` completion)
- `Shift+Enter`: Insert newline
- `Tab`: Complete `/` command into composer, or drill into `@dir/` directory (auto-attaches files)
- `Ctrl+A` / `Ctrl+E` (or `Cmd+Left` / `Cmd+Right`): Line start / end
- `Ctrl+Left` / `Ctrl+Right` or `Alt+B` / `Alt+F`: Jump by word
- `Ctrl+W`, `Ctrl+U`, `Ctrl+K`: Delete word / to line start / to line end
- `Ctrl+Z`: Undo composer edit
- `Up` / `Down`: Move across wrapped lines, or cycle prompt history on first/last row
- `Cmd+V` / `Ctrl+Shift+V` (via Tern OSC 5522) or `Ctrl+V` / `Alt+V`: Paste clipboard image or text

**Navigation, Search & Modals**
- `Ctrl+F`: Open `/find` transcript search
- `PgUp` / `PgDn`: Scroll transcript or active overlay
- `Tab` / `Shift+Tab` or `Alt+1..4`: Switch pages inside `/settings`
- `Left` / `Right` or `1` / `2` / `3`: Switch tabs inside `/usage`
- `Esc`: Close open modal/autocomplete; cancel active turn when no modal is open; clear draft when idle
- `Ctrl+C`: Cancel active turn, or exit cleanly when idle
- `Ctrl+Q` / `Cmd+Q`: Quit cleanly

**Tool Approvals (highest priority when active)**
- `Tab` / `Shift+Tab`: Cycle approval choices
- `Ctrl+Y`: Approve selected allow choice
- `Ctrl+N`: Deny active permission request
- `Enter`: Intentionally ignored during active permission prompts

</details>

---

## Platform Support

| Platform | Status | Notes |
| --- | --- | --- |
| macOS (`darwin`) | Supported | Native Rust binary with OSC 5522, `arboard`, and `osascript` notifications |
| Linux (`x86_64` / `arm64`) | Supported | Native Rust binary with OSC 5522, `wl-clipboard`/`xclip`, and `notify-send` |
| Windows (WSL2) | Supported | Run inside WSL2 Linux with Rust, `agy`, and Tern |
| Windows (native) | Unsupported | Depends on Unix terminal/process conventions and POSIX shell helpers |

---

## Trust Boundary, Capabilities & Local State

- **Subprocess boundary**: `agyx` launches `agy acp --sandbox` by default (override with `--no-sandbox` or `/settings`). Requesting `--sandbox` does not verify that OS-level kernel containment is available or enforced on your host.
- **Minimal ACP v1 capabilities**: During `initialize`, `agyx` advertises only implemented client capabilities (`auth.terminal`, `elicitation.form`, `elicitation.url`, `session.compaction`, boolean `config_options`, `session.notices`). It explicitly disables client filesystem (`read_text_file: false`, `write_text_file: false`) and `terminal: false` RPC servers so all workspace I/O stays inside `agy`.
- **Zero credential storage**: `agyx` stores no tokens, OAuth state, or account data. Terminal login validation permits only the official `agy --login` invocation with no environment overrides. Signing in or out affects `agy`'s shared authentication across CLI, Desktop, and IDE integrations.
- **Explicit permissions & cancellation**: Every permission answer sends a server-provided `optionId`. Cancelling a turn or shutting down resolves all pending permission and elicitation requests as cancelled. Existing Antigravity permission rules inside `agy` still apply.
- **Local XDG state (`0700` dir / `0600` files)**: Stored under `$XDG_STATE_HOME/agyx/` (default `~/.local/state/agyx/`):
  - `prefs.json`: Local UI preferences, frame cap, motion setting, sandbox toggle, and remembered model/thinking defaults.
  - `session-names/`: SHA-256 keyed local `/rename` labels scoped to `(cwd, session_id)`.

---

## Development & Verification

Run the full check suite before committing changes:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
./target/release/agyx --doctor
```

For UI changes, also verify rendering inside a live Tern surface. See [AGENTS.md](AGENTS.md) for project conventions and trust-boundary rules.

### Module Overview

- **ACP & Backend**: `src/acp.rs`, `src/auth.rs`, `src/permissions.rs`, `src/reports.rs` — ACP v1 stdio client, official login validation, session approval rules, and `/usage` report parsing.
- **Tern Integration**: `src/tern_window.rs`, `src/clipboard_5522.rs`, `src/styles.rs`, `src/brand_logo.rs` — OSC 2/9/7501 emitters, `tern open` splits, OSC 5522 clipboard protocol, surface theme CSS, and inline brand asset.
- **State & Workspace**: `src/model.rs`, `src/state.rs`, `src/session_state.rs`, `src/draft.rs`, `src/files.rs`, `src/context_budget.rs`, `src/prefs.rs`, `src/session_names.rs` — Transcript model, multi-session LRU state, UTF-16 draft editor, `@file` indexing, context budget estimation, and XDG stores.
- **CLI & UI**: `src/main.rs`, `src/cli_args.rs`, `src/commands.rs`, `src/follow_up.rs`, `src/app.rs`, `src/ui.rs`, `src/ui_transcript.rs`, `src/ui_composer.rs`, `src/ui_panels.rs`, `src/ui_format.rs` — Argument parsing, command catalog, event loop, and Tern Surface Protocol views.

---

## License

Licensed under the [MIT License](LICENSE).
