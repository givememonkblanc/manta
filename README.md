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
  <a href="#getting-started-choose-your-setup">Getting Started</a> ·
  <a href="#how-manta-compares">Compare</a> ·
  <a href="#native-tool-graphs-run_graph--crash-recovery">run_graph DAG</a> ·
  <a href="https://github.com/givememonkblanc/remora">Remora Gateway</a> ·
  <a href="docs/architecture.md">Architecture</a>
</p>

---

<p align="center">
  <img src="docs/manta-demo.gif" alt="Manta pure-Rust ratatui TUI demo: 1-click Remora link, unified /model picker, parallel run_graph tools, --verify tests, Plan/Build toggle, and Ctrl+R sessions" width="100%">
  <br>
  <sub>Authentic Manta <code>ratatui</code> TUI: 1-click Remora link, unified <code>/model</code> picker, parallel <code>run_graph</code> tool runs, <code>--verify</code> test gate, <code>Tab</code> Plan/Build mode, and <code>Ctrl+R</code> sessions. (<a href="https://github.com/givememonkblanc/manta/releases/download/v0.1.0/manta-tui-demo-16x9.mp4">Full HD 16:9 MP4</a>)</sub>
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

### Unified installer (Linux / macOS — Manta + Remora)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh
```

The installer installs **Manta** and asks whether to include **Remora** (recommended, default `Y`, `-43–50%` LLM bill) and **Ollama** (optional local models). You can also pass flags directly: `--no-remora`, `--with-ollama`, or `-y` for non-interactive defaults.

### Build from source (Rust 1.85+)

```sh
git clone https://github.com/givememonkblanc/manta.git
cd manta
cargo build --release --locked -p rustcode-cli
install -m 755 target/release/rustcode ~/.local/bin/manta
```

---

## Getting Started (Choose Your Setup)

Launch `manta` in any project folder — on first run (when no provider is configured), Manta automatically opens a **Setup & Login picker** instead of failing with a connection error:

### Path A — Recommended: Manta + Remora (43–50% cheaper API bills)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh
cd your-project
manta
```

On first launch, Manta automatically starts local Remora and shows a **one-click browser link** (`http://127.0.0.1:8343/console/t/...`). Open it (or type `/remora open`), paste an API key (**OpenAI, Gemini, Anthropic, DeepSeek, OpenRouter**, or add **Ollama**), and start coding immediately on `remora-gate`.

### Path B — No API Keys or External CLIs Needed (Native ChatGPT OAuth)

```sh
manta
# In the first-run setup screen (or type `/login chatgpt`):
# Select "Sign in with ChatGPT (OAuth)" — native PKCE browser login, no Codex CLI required!
# (Optional external CLIs: Codex CLI and Google AGY are also supported if installed.)
```

### Path C — Direct API Key or 100% Local Ollama

```sh
# In-TUI API key entry (saved locally with 0600 permissions)
manta   # -> select OpenAI / Anthropic / Gemini API key in the setup screen or `/login`

# Or via environment variable
export OPENAI_API_KEY="sk-..."      # or ANTHROPIC_API_KEY / GEMINI_API_KEY
manta

# 100% Local Ollama (auto-detected if running on localhost:11434)
manta --provider ollama --model qwen3-coder
```

### First 5 Things to Try Inside Manta

1. **Ask it to inspect or fix a real bug** — watch `run_graph` read multiple files in parallel.
2. **Press `Tab`** to toggle between `BUILD` (can edit/run) and `PLAN` (safe read-only).
3. **Run `/undo`** if you don't like an edit — Manta restores modified files from atomic checkpoints.
4. **Run `/model`** anytime to switch models mid-session without losing context.
5. **Run a verified one-shot fix** from your shell (exits `0` only when your tests actually pass):
   ```sh
   manta --auto -p "Fix the failing parser tests" --verify "cargo test -p rustcode-core --lib"
   ```

---

## Slash Commands & TUI Shortcuts

| Command | Action |
| --- | --- |
| `/remora [open]` | Issue a 60s one-click local Remora console link (+ clipboard copy / open browser) |
| `/model [id]` | Unified picker across `remora-gate`, Codex, AGY, direct APIs, and Ollama |
| `/login [target]` | Native ChatGPT OAuth (no CLI needed), API key storage (`0600`), or Codex/AGY OAuth (`Ctrl+O` / `Ctrl+Y`) |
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

Optional per-turn guardrails live in `~/.config/manta/config.toml` or `.manta/config.toml`:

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
- Project memory reloads from `.manta/memory.md` every turn.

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
