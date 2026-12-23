<p align="center">
  <img src="docs/brand/social.png" alt="Manta — Scratch-built Rust coding agent" width="100%">
</p>

<p align="center">
  <a href="https://github.com/givememonkblanc/manta/actions/workflows/ci.yml"><img src="https://github.com/givememonkblanc/manta/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/givememonkblanc/manta/releases"><img src="https://img.shields.io/github/v/release/givememonkblanc/manta?include_prereleases&label=release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/Rust-ratatui%20TUI-orange.svg" alt="Rust">
  <a href="https://github.com/givememonkblanc/manta/stargazers"><img src="https://img.shields.io/github/stars/givememonkblanc/manta?style=social" alt="GitHub stars"></a>
</p>

<h3 align="center">Scratch-built Rust coding agent with parallel DAG tool graphs, verified repair loops, and native 43–50% cost routing.</h3>

<p align="center">
  One fast native TUI across <strong>Remora (<code>remora-gate</code>)</strong>, <strong>OpenAI Codex</strong>, <strong>Google AGY</strong>, <strong>direct APIs</strong>, and <strong>Ollama</strong> — engineered from the ground up with <code>run_graph</code> parallel execution, atomic crash recovery, and <code>--verify</code> acceptance loops.
</p>

<p align="center">
  <a href="#install-10-seconds">Install</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#how-manta-compares">Compare</a> ·
  <a href="#native-tool-graphs-run_graph--crash-recovery">run_graph DAG</a> ·
  <a href="https://github.com/givememonkblanc/remora">Remora Gateway</a> ·
  <a href="docs/architecture.md">Architecture</a>
</p>

---

<p align="center">
  <img src="docs/manta-demo.gif" alt="Manta live coding agent session with Remora failover and verified traces" width="100%">
  <br>
  <sub>Manta Core executing through local Remora failover with deterministic traces and verifiable checkpoints. (<a href="https://github.com/givememonkblanc/manta/releases/tag/v0.1.0">Full HD narrated demo in Releases</a>)</sub>
</p>

---

## How Manta Compares

| Capability | **Manta** | Claude Code | OpenCode | Aider |
| --- | :---: | :---: | :---: | :---: |
| Pure Rust single binary (`ratatui` TUI, instant startup) | **Yes** | No (Node) | No (TS/Go) | No (Python) |
| Native 1-click **[Remora](https://github.com/givememonkblanc/remora)** multi-tier cost router (`-43–50%` API bill) | **Yes** | No | Via proxy | Via proxy |
| Parallel DAG tool execution (`run_graph`, up to 16 nodes + crash resume) | **Yes** | No | No | No |
| Built-in `--verify "<cmd>"` self-healing completion gate | **Yes** | Manual | Manual | Test mode |
| Unified `/model` across Remora, Codex (`app-server`), AGY (`acp`), API & Ollama | **Yes** | Anthropic only | Multi-API | Multi-API |
| Atomic file checkpoints + `/undo` / `/redo` + ACP stdio server | **Yes** | Partial | Partial | Git undo |
| Multi-device Hub/Node control (`manta-hub` / `manta-node`) | **Yes** | No | No | No |

---

## Install (10 seconds)

### Prebuilt binary (Linux / macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh
```

*(Recommended: install **[Remora](https://github.com/givememonkblanc/remora)** too so `manta` auto-routes routine turns to cheap/local models and cuts your API bill by 43–50%)*

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/remora/main/install.sh | sh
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
# 1. Launch full-screen TUI (auto-starts local Remora & prints 1-click console link)
manta

# Inside Manta:
#   /remora        -> Issue 60s one-click console link & copy to clipboard
#   /remora open   -> Open Remora console in browser to paste API keys (0600 local files)
#   /model         -> Switch live across remora-gate, Codex, AGY, OpenAI, Anthropic, Gemini, Ollama
#   /resume        -> Fuzzy-pick or resume any saved session for this workspace

# 2. Or use a specific backend directly
manta --backend native --provider openai --model gpt-5.4
manta --backend codex       # Official `codex app-server`
manta --backend agy         # Official `agy acp`

# 3. Verified one-shot repair loop (exits 0 only when tests actually pass)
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
| `/login [target]` | In-TUI OAuth for Codex/AGY (`Ctrl+O` open URL, `Ctrl+Y` copy) or save API keys (`0600`) |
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

`manta --backend native -p "Fix the failing core tests" --verify "cargo test -p rustcode-core --lib"` uses the supplied command as the completion check. Manta runs it in the workspace with normal shell approval, permission policy, and sandbox. Nonzero exits feed back into the conversation for repair (up to three checks total within the step budget).

If the final model call finishes a successful tool batch, Core still runs the verification command within remaining limits and produces a concise confirmation without another model call.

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

- Core enforces `budget.max_context_tokens` on every request (including retries, subagents, and synthesis) while preserving the system prompt, goal/compacted checkpoint, active steering, and relevant tool excerpts.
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

---

<p align="center">
  <sub>If Manta + Remora speeds up your workflow or cuts your LLM bill, drop a ⭐ on both repos!</sub>
</p>
