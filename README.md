# Manta

[![CI](https://github.com/givememonkblanc/manta/actions/workflows/ci.yml/badge.svg)](https://github.com/givememonkblanc/manta/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

**A scratch-built Rust coding agent with a full-screen TUI, parallel DAG tool execution (`run_graph`), verified repair loops (`--verify`), and native zero-config cost routing via [Remora](https://github.com/givememonkblanc/remora).**

- **Zero-config Remora onboarding**: on first launch, Manta auto-starts local [Remora](https://github.com/givememonkblanc/remora) and gives you a one-click browser link (`/remora` / `/remora open`) to connect OpenAI, Gemini, Anthropic, or Ollama API keys — cutting coding API bills by **43–50%** via `remora-gate`.
- **One TUI for every backend**: switch live via `/model` across **Remora (`remora-gate`)**, **OpenAI Codex (`codex app-server`)**, **Google AGY (`agy acp`)**, **direct APIs** (Anthropic / OpenAI / Gemini), and **local Ollama** — with automatic context handoff and clipboard-safe in-TUI OAuth login (`Ctrl+O` open / `Ctrl+Y` copy).
- **Parallel DAG tool execution (`run_graph`)**: execute up to 16 tool calls as a dependency graph with contiguous parallel reads, write barriers, atomic journal ledgers, and crash-resumable checkpoints.
- **Self-healing verification (`--verify`)**: run a real test/build command as the completion gate and automatically feed failures back into the agent until tests actually pass.
- **Built in pure Rust**: single native binary, `ratatui` full-screen interface, LSP code intelligence, MCP client + ACP stdio server, and optional multi-device Hub/Node control.

[Remora Routing Gateway](https://github.com/givememonkblanc/remora) · [Architecture](docs/architecture.md) · [Agent Design](docs/manta-agent-architecture.md)

---

## Install (10 seconds)

### Prebuilt binary (Linux / macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh
```

### Build from source (Rust 1.85+)

```sh
git clone https://github.com/givememonkblanc/manta.git
cd manta
cargo build --release --locked -p rustcode-cli
install -m 755 target/release/rustcode ~/.local/bin/manta
```

---

## Quick Start

```sh
# 1. Launch full-screen TUI (auto-connects local Remora if installed)
manta

# Inside Manta:
#   /remora        -> Issue 60s one-click console link & copy to clipboard
#   /remora open   -> Open Remora console in your browser to add API keys
#   /model         -> Switch between remora-gate, Codex, AGY, API providers, Ollama
#   /resume        -> Fuzzy-pick or resume any saved session for this workspace

# 2. Or use a specific backend directly
manta --backend native --provider openai --model gpt-5.4
manta --backend codex       # Official `codex app-server`
manta --backend agy         # Official `agy acp`

# 3. Verified one-shot repair loop (exits 0 only when tests pass)
manta --auto -p "Fix the failing parser tests" --verify "cargo test -p rustcode-core --lib"

# 4. Read-only planning mode or lightweight line REPL
manta --plan
manta --repl
```

---

## Slash Commands & TUI Shortcuts

| Command | Action |
| --- | --- |
| `/remora [open]` | Issue a 60s one-click local Remora console link (+ clipboard copy / open browser) |
| `/model [id]` | Unified picker across `remora-gate`, Codex, AGY, direct APIs, and Ollama |
| `/login [target]` | Sign in to Codex/AGY in-TUI (`Ctrl+O` open URL, `Ctrl+Y` copy) or save API keys (`0600`) |
| `/mode [plan\|build]` | Toggle `BUILD` (read+write) / `PLAN` (read-only) mode (`Tab`) |
| `/resume [id]` | Open interactive session picker (`Ctrl+R`) or resume by ID prefix |
| `/undo` / `/redo` | Roll back the last turn and restore modified files from checkpoints |
| `/compact` | Summarize conversation history to reclaim context budget |
| `/fork` | Branch the current session into a new session ID |
| `/select` / `/copy` | Select a message/code/tool block (`Ctrl+E`) or copy last response to clipboard |
| `/mouse` | Toggle mouse capture (OFF = native terminal drag-select, ON = wheel scroll) |
| `/doctor` | Inspect auth, providers, Remora health, and workspace diagnostics |

---

## Workspace Structure

```text
manta/
├── Cargo.toml
├── Makefile
├── docs/architecture.md
├── apps/                       # Executable binaries
│   ├── cli/                    # `manta` coding agent (runtime/, modes/{tui,repl,acp_server,external})
│   ├── hub/                    # `manta-hub` device pool, DFS, Web Control Room & /mcp server
│   └── node/                   # `manta-node` reverse-WebSocket device daemon (Desktop / Pi / Android ADB)
└── crates/                     # Reusable libraries (strict 1-way DAG)
    ├── protocol/               # Pure wire types shared across hub, node, and remote tools
    ├── core/                   # agent/ (loop, graph, verify, compact, subagent), domain/, ports/
    ├── providers/              # clients/ (OpenAI/Ollama, Anthropic, Gemini) + SSE/retry + catalog
    ├── storage/                # XDG paths, atomic session DB, /undo checkpoints, skills/commands
    ├── tools/                  # fs/, system/ (shell, process, git), workflow/, web/, remote/
    ├── mcp/                    # mcp/ (stdio & Streamable HTTP client) + backends/ (rpc, acp, codex)
    ├── lsp/                    # LSP diagnostics & symbol navigation client
    └── tui/                    # Full-screen ratatui UI (widgets/, keymap, markdown, completions)
```

---

## Verified One-Shot Runs (`--verify`)

`manta --backend native -p "Fix the failing core tests" --verify "cargo test -p rustcode-core --lib"` uses the supplied command as the completion check. Manta runs it in the workspace with the normal shell approval, permission policy, and sandbox. A nonzero exit feeds the output back into the conversation for repair (up to three checks total within the step budget).

If the final model call finishes a successful tool batch, Core can still run the verification command within remaining tool and time limits and produce a concise confirmation without another model call.

## Native Tool Graphs (`run_graph`) & Crash Recovery

When tools are available, the model can submit a dependency DAG of up to 16 nodes in one response:

```json
{
  "nodes": [
    {"id": "source", "tool": "read_file", "arguments": {"path": "src/lib.rs"}},
    {"id": "manifest", "tool": "read_file", "arguments": {"path": "Cargo.toml"}},
    {"id": "test", "tool": "run_command", "arguments": {"command": "cargo test --lib"}, "depends_on": ["source", "manifest"]}
  ]
}
```

- **Validated before dispatch**: cycles, unknown dependencies, duplicate IDs, and mode-disallowed tools reject the whole graph up front.
- **Parallel reads, safe write barriers**: independent reads execute concurrently as soon as prerequisites finish; writes and approval prompts act as barriers.
- **Atomic checkpoint resume**: failed or interrupted graphs return a checkpoint UUID so the model can resume with `{"resume_from": "<checkpoint>"}` without replaying completed branches.
- **Artifact integrity**: downstream nodes using `"file_from": "<producer>"` verify path and SHA-256 content before executing.
- **Commit receipts**: cooperating `run_command` tools can publish `MANTA_COMMIT_TOKEN` to confirm side effects across process crashes.

## Loop Limits & Context Engineering

Optional per-turn guardrails live in `~/.config/rustcode/config.toml` or `.rustcode/config.toml`:

```toml
default_provider = "remora"
default_model = "remora-gate"

[budget]
timeout_secs = 180
max_model_attempts = 24
max_tool_calls = 60
max_tokens = 80000
max_parallel_reads = 4
max_context_tokens = 32000
```

- Core enforces `budget.max_context_tokens` on every request (including retries, subagents, and synthesis) while keeping the system prompt, goal/compacted checkpoint, active steering, and relevant tool excerpts.
- Repeated identical failing operations stop after three attempts; identical read-only loops warn after two cycles and stop after three.
- Project memory reloads from `.rustcode/memory.md` every turn.

## Development & Probes

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings

# Isolated Linux harness probes
python3 -B eval/probe-agent-guardrails.py target/debug/rustcode
python3 -B eval/probe-graph-compaction.py target/debug/rustcode
python3 -B eval/probe-context.py target/debug/rustcode
```

Licensed under [Apache-2.0](LICENSE).
