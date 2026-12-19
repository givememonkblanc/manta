# rustcode

Scratch-built coding agent in Rust — structured cleanly as a modular Cargo workspace designed to reach Claude Code / OpenCode parity and later expand to distributed multi-device agents.

## Workspace Structure

```text
rustcode/
├── Cargo.toml
├── Makefile
├── rustfmt.toml
├── docs/architecture.md
├── apps/                       # Executable binaries
│   ├── cli/                    # `rustcode` coding agent (runtime/, modes/{tui,repl,acp_server,external})
│   ├── hub/                    # `rustcode-hub` device pool, DFS, Web Control Room & /mcp server
│   └── node/                   # `rustcode-node` reverse-WebSocket device daemon (Desktop / Pi / Android ADB)
└── crates/                     # Reusable libraries (strict 1-way DAG)
    ├── protocol/               # Pure wire types shared across hub, node, and remote tools
    ├── core/                   # agent/ (loop, compact, subagent), domain/ (types, config, context), ports/
    ├── providers/              # clients/ (OpenAI/Ollama, Anthropic, Gemini) + transport/ (SSE, retry) + catalog
    ├── storage/                # XDG paths, atomic session DB, /undo checkpoints, config/commands/skills
    ├── tools/                  # fs/, system/ (shell, process, git), workflow/, web/, remote/
    ├── mcp/                    # mcp/ (stdio & Streamable HTTP client) + backends/ (rpc, acp, codex)
    ├── lsp/                    # LSP diagnostics client
    └── tui/                    # Full-screen ratatui interface (widgets/, keymap, markdown, completions)
```

## Quick Start

```bash
cd /home/dohyeon/project/rustcode

# Build & test all crates
cargo test --workspace

# Launch full-screen ratatui TUI (supports --backend agy | codex | native)
rustcode                        # Uses default_backend from ~/.config/rustcode/config.toml
rustcode --backend agy          # Official `agy acp` backend (logged-in AGY account)
rustcode --backend codex        # Official `codex app-server` backend (logged-in Codex/ChatGPT account)
rustcode --backend native       # Direct LLM API (Anthropic / Gemini / OpenAI / Ollama)

# Or run from source
cargo run -p rustcode-cli -- --repl

# Start in read-only PLAN mode or one-shot prompt
rustcode --plan
rustcode --auto -p "Explain the workspace architecture"
```

## Slash Commands

- `/help` — Show available commands
- `/mode` — Toggle `BUILD` (read+write) / `PLAN` (read-only) mode
- `/sessions` — List saved sessions for this workspace
- `/resume <id>` — Load a saved session by ID prefix
- `/undo` — Restore files modified in the last turn
- `/compact` — Summarize conversation history to save context tokens
- `/model <name>` — Switch model live
- `/provider <openai|anthropic|gemini|ollama> [model]` — Switch provider live
- `/auto` — Toggle auto-approve for write & shell tools
- `/permissions` — Show active `config.toml` permission rules
- `/status` — Show session ID, checkpoints, workspace, mode, model, context tokens, and usage
- `/clear` — Start a fresh session and clear history
- `/exit` — Quit

## Configuration (`config.toml`)

Place global defaults in `~/.config/rustcode/config.toml` and project overrides in `.rustcode/config.toml`:

```toml
default_provider = "anthropic"
default_model = "claude-sonnet-4-20250514"
max_steps = 25
prompt_caching = true

[[permissions]]
tool = "run_command"
pattern = "cargo test*"
action = "allow"

[[permissions]]
tool = "run_command"
pattern = "*rm -rf*"
action = "deny"

# External MCP servers (stdio or Streamable HTTP)
[[mcp_servers]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]

# Language Server Protocol diagnostics after edits
[[lsp_servers]]
language = "rust"
command = "rust-analyzer"
extensions = ["rs"]

# Automatic post-edit shell hooks (`{path}` is replaced with modified relative path)
[[hooks]]
event = "post_edit"
pattern = "*.rs"
command = "rustfmt --check {path}"
```

## Custom Commands & Skills

- **Custom slash commands**: Drop Markdown templates into `~/.config/rustcode/commands/<name>.md` or `.rustcode/commands/<name>.md` (use `$ARGUMENTS` placeholder), then invoke with `/<name> ...`. Inspect with `/commands`.
- **Skills**: Place `SKILL.md` files under `~/.config/rustcode/skills/<name>/SKILL.md` or `.rustcode/skills/<name>/SKILL.md`. Discovered skills are indexed into the system prompt and listed via `/skills`.

## Multimodal Images

Reference any local image file in your prompt with `@path/to/image.png` (supports `.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`).

## Multi-Device Control Room (`rustcode-hub` + `rustcode-node`)

Bind idle PCs, Raspberry Pis, and Android devices (over LAN or Tailscale) into a personal AI Control Room where each AI agent gets its own dedicated computer:

```bash
# 1. Start the central Hub + Web Control Room + /mcp server (http://127.0.0.1:7700)
rustcode-hub --bind 0.0.0.0:7700 --backend agy     # or --backend codex | native | auto

# 2. On each PC / Raspberry Pi, join the Hub over Reverse WebSocket
cargo run -p rustcode-node -- --hub ws://<hub-ip>:7700/ws/node --name home-pc --tags pc,browser
cargo run -p rustcode-node -- --hub ws://<hub-ip>:7700/ws/node --name livingroom-pi --tags pi,24h

# 3. Attach an Android phone/tablet via USB or wireless ADB
cargo run -p rustcode-node -- --hub ws://<hub-ip>:7700/ws/node --name pixel-phone --android --tags android

# 4. Or test locally without a display using virtual screens
cargo run -p rustcode-node -- --hub ws://127.0.0.1:7700/ws/node --name demo-pc --virtual-screen

# 5. Use remote device tools straight from your rustcode terminal CLI too
cargo run -p rustcode-cli -- --hub http://127.0.0.1:7700
```

## Windows Installation (Zero Extra Crates)

`manta`, `manta-hub`, and `manta-node` (native Windows screenshot via `.NET System.Drawing`, click/scroll via `user32.dll`, Unicode/Korean typing via clipboard paste) run natively on Windows 10/11 with **zero extra Cargo dependencies**:

```powershell
# Builds release binaries and installs manta.exe, manta-hub.exe, manta-node.exe to %USERPROFILE%\.local\bin
powershell -ExecutionPolicy Bypass -File .\scripts\install-win.ps1

# Connect a Windows PC directly to your Manta Hub
manta-node --hub ws://<hub-ip>:7700/ws/node --name win-pc --tags windows,pc
```
