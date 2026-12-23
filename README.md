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
cd rustcode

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

## Verified one-shot runs

`rustcode --backend native -p "Fix the failing core tests" --verify "cargo test -p rustcode-core --lib"` uses the supplied command as the completion check. Manta runs it in the workspace with the normal shell approval, permission policy and sandbox. A nonzero command exit feeds the output back into the same conversation for a repair, with up to three checks total and the configured model step limit. A permission rejection, a repeated completion claim without a successful mutation and a change in readable, non-ignored workspace file contents or paths, or a failed final check exits unsuccessfully. Choose a repeatable command that tests the requested outcome.

If the last available model call finishes a successful tool batch, Core can still run the supplied check within the remaining tool and time limits. A successful check produces a short confirmation without another model call. A failed or denied last batch, pending steering, or an unsuccessful check prevents this completion path.

## Native tool graphs and failure handling

The native CLI and ACP agent offer `run_graph` when tools are available. The model can submit one graph of up to 16 nodes in a response when the arguments are known in advance. For example, a test can depend on two file reads.

```json
{
  "nodes": [
    {"id":"source", "tool":"read_file", "arguments":{"path":"src/lib.rs"}},
    {"id":"manifest", "tool":"read_file", "arguments":{"path":"Cargo.toml"}},
    {"id":"test", "tool":"run_command", "arguments":{"command":"cargo test --lib"}, "depends_on":["source","manifest"]}
  ]
}
```

Core validates the graph before dispatch and journals the individual calls and results in dependency order for recovery. The model sees its original graph request with one result containing the outcome of each node, including after a session reload. Cycles, unknown dependencies, duplicate IDs, nesting and tools unavailable in the current mode reject the whole graph. Each node uses the normal permission and journal checks. A read starts as soon as its own prerequisites finish within a contiguous read segment. Writes and approval prompts are barriers. A failed node blocks its descendants while independent branches continue. The journal retains dependency order even when reads finish out of order.

### Continuing a graph

When a graph fails, its result identifies the failed and blocked nodes. After fixing a failed read, the model can call `run_graph` with just `{"resume_from":"<checkpoint ID from the result>"}`. Core loads the saved plan, removes completed branches and rechecks the read prerequisites of unfinished work. Every remaining node goes through the current mode, permission and approval checks. Each checkpoint can be consumed once. Core rejects unknown, ambiguous and consumed checkpoints. Checkpoints survive compaction and process restarts. New results carry a Core-generated checkpoint UUID. A unique original provider ID remains usable for compatibility.

For a completed read-only graph, pass `{"resume_from":"<checkpoint>","changed_inputs":["sdk"]}` to refresh the named inputs and their descendants. The caller declares the changed inputs. This operation refuses graphs with side effects. To inspect a file produced by a `write_file` node named `make`, use `{"id":"inspect","tool":"read_file","arguments":{},"depends_on":["make"],"file_from":"make"}`. Core binds the path and SHA-256 of the proposed content before dispatch. The consumer checks the bytes it actually reads, up to 4 MiB. A mismatched artifact blocks its downstream branch.

The file store keeps a separate `ledger` in the same atomic snapshot as the transcript. It includes plan revisions, per-node receipts, operation and attempt UUIDs, output hashes, budget usage and the last outcome. A session lock and a comparison with the loaded history prevent competing native writers. The transcript and plans may contain private tool arguments. Keep the session directory private.

Native turns report `turn_finished` for an ordinary answer, `verified` for successful operator verification, `incomplete` for unresolved work or exhausted limits, and `unknown_effect` for an unconfirmed mutation. Check the outcome separately from process exit status. ACP includes it in `_meta.manta` on successful prompt responses.

Native ACP sends `session/request_permission` for required approvals. Explicit Ask rules require a real decision even under automatic mode. Native Hub chat requests individual approvals through the control room. API clients can read pending calls at `GET /api/chat/approvals` and submit `{"id":"<request UUID>","allow":true}` to the same endpoint via POST. Approvals expire after 120 seconds. Use the Hub's bearer authentication on shared networks. A native chat lease expires on reconnect or release.

Before dispatching a mutation, Core saves the full plan together with the dispatched prefix. After interruption, a verified file change or commit receipt lets the model resume the unstarted tail. A refusal, a failed mutation or an unconfirmed effect prevents automatic replay. Inspect the outcome before planning new work. Within a turn Core also rejects a fresh graph that repeats a dispatched mutation from a failed graph, even when the model changes node IDs or order.

### Loop limits

Optional runtime limits belong in the global or trusted project configuration. These example values apply to one native turn, including nested agents, HTTP retries and operator verification.

```toml
[budget]
timeout_secs = 180
max_model_attempts = 24
max_tool_calls = 60
max_tokens = 80000
max_parallel_reads = 4
max_context_tokens = 32000
```

The default parallel read limit is eight per read segment. The estimated input limit defaults to 120,000 tokens. The remaining limits are opt-in. Token usage depends on provider reports. A response can exceed the token limit before Core receives the usage report and stops further work. Tool admission can charge a cached or rejected request. Run `python3 -B eval/probe-agent-guardrails.py target/debug/rustcode` and `python3 -B eval/probe-graph-compaction.py target/debug/rustcode` on Linux for isolated acceptance checks.

### Context engineering

Native Core applies `budget.max_context_tokens` to each request, including retries, nested agents, summaries and final synthesis. Allow room for model output when setting this value. The estimate uses UTF-8 bytes divided by four, framing allowances, tool schemas and 512 tokens per image. Actual provider counts vary. The separate `max_tokens` limit tracks reported usage across the turn.

Core keeps the system prompt, first goal or compacted checkpoint, current instructions and steering. It searches prior tool results for matching terms, keeps excerpts with their original tool roles and removes low-scoring older turns as needed. Ties favor newer turns. Graph results keep their node envelopes. If the protected input still exceeds the limit, the request fails before inference. Selection leaves the saved transcript intact. Explicit or automatic compaction still replaces earlier history with a summary and can lose details.

Native CLI refreshes project memory from `.rustcode/memory.md` each turn. It scans up to 1 MiB and supplies up to 16,000 bytes of excerpts. Subagents inherit the input limit and start with their own instructions and task. They can still receive data through the delegated task or permitted workspace tools.

Run `python3 -B eval/probe-context.py target/debug/rustcode` for a local 100-turn replay. Pass `--reference PATH` to compare an earlier executable with the current defaults and an 8,192-token input budget. The fixture checks evidence visibility and measures HTTP body bytes. It does not score real model responses.

### Loop behavior

When an OpenAI or Anthropic tool call has an invalid name or malformed JSON arguments, Core discards the batch before dispatch. It can request one correction per turn within the shared budget. Reef records the failed request and its reported usage. The retry message omits the raw arguments.

Core adds temporary guidance as a limit approaches. At that point, Build mode can suggest a focused check if the latest batch edited a file without a later successful command. A command exit alone cannot establish that tests ran. Only a user-supplied `--verify` check can produce the `verified` outcome.

Each failed operation gets a separate counter keyed by tool and arguments within the turn. Matching success clears that counter. Unrelated successes and regenerated call IDs do not. Dependency skips do not count as failed attempts. The third failed attempt stops the turn. Core also warns after two identical read-only cycles of up to eight steps and stops after three. A changed result breaks the cycle. The overall step limit still applies. Use `--verify` for a required completion check.

To exercise a middle-node process kill with valid, missing and incorrect commit receipts on POSIX, run `python3 scripts/measure-commit-recovery.py target/release/rustcode --graph --out graph-recovery.json`. This separate test uses a cooperating command. The frozen fault suite uses ordinary commands without receipts.

## Resuming interrupted native tasks

After a group containing a write or command finishes, Manta saves its calls and results before contacting the model again. Start with `rustcode --backend native --resume <id>` to continue from that saved history. If the last tool stopped before its result was saved, the native agent can verify a `write_file` or `edit_file` against the expected full file contents before the next model request. This requires permission to inspect the target and applies to file operations without post-edit listeners.

A cooperating `run_command` can supply an optional `commit_receipt` argument pointing to a new file in the workspace. Manta passes a fresh `MANTA_COMMIT_TOKEN` to that command. The application must publish exactly the token bytes, without a newline, when its entire operation has committed. A matching receipt lets Manta continue after interruption. A missing or mismatched receipt leaves the outcome unknown. If the effect and the receipt are written separately, a crash between them still requires inspection. Ordinary shell commands retain their existing interface.

The Hub retries an interrupted screenshot once when the same node reconnects within the original deadline. For shell and input commands, a disconnect before acknowledgement leaves the outcome unknown. Check the device state before issuing the command again.

## Local Reef telemetry

Create a private `reef-outbox` directory under Manta's user data directory to enable collection. On Linux the default is `~/.local/share/rustcode/reef-outbox`. Set Reef's `LLMOPS_MANTA_INBOX` to its absolute path and restart Reef. Move the directory away to stop new exports. Each finished turn writes a local batch. Reef imports it into SQLite and removes the batch after commit. While Reef is offline, batches stay on disk.

Version 2 batches include the native outcome, shared budget counters, graph checkpoint lineage through operation and attempt UUIDs, queue wait and a separate blocked result. Upgrade the Reef receiver before enabling v2 exports. Older unversioned batches remain readable.

Native requests record the model, reported token counts, duration, tool activity, verification and interrupted-work checks. External AGY and Codex sessions report usage per turn when supplied. Prompts, responses, tool arguments, outputs and workspace paths stay out of the telemetry. Completed hard-pair, fault, verification and commit runs with output files also export KPI summaries. To import an existing result, run `python3 -B scripts/reef.py faults <report.jsonl>` with the matching suite (`coding`, `faults`, `verification` or `commit`).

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
rustcode-hub --bind 127.0.0.1:7700 --backend agy     # or --backend codex | native | auto

# For LAN/Tailscale, set RUSTCODE_HUB_TOKEN on the Hub and nodes and bind the Hub to its network address.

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
