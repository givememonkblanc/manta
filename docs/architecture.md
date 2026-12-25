# rustcode Monorepo Architecture

[Manta AI 에이전트 설계안 · 전체 구성, 제어 루프, DAG와 장애 복구](manta-agent-architecture.md)

## Standard Monorepo Layout (`apps/` + `crates/`)

```text
rustcode/
├── Cargo.toml                  # Workspace manifest
├── Makefile                    # Common dev/build/test/install targets
├── rustfmt.toml                # Consistent Rust formatting config
├── README.md
├── docs/
│   └── architecture.md
├── apps/                       # Thin executable binaries
│   ├── cli/                    # `rustcode` terminal coding agent (TUI + REPL + one-shot)
│   │   ├── src/{main,bootstrap,env,commands,tui_mode,repl_mode,repl}.rs
│   │   └── tests/{m1_e2e,m2_e2e,m4_e2e}.rs
│   ├── hub/                    # `manta-hub` device pool, shared DFS, AI chat & Control Room
│   │   ├── assets/index.html   # Embedded Control Room Web UI
│   │   ├── src/{main,lib,pool,files,chat}.rs + server/{mod,ws,api}.rs
│   │   └── tests/hub_node_e2e.rs
│   └── node/                   # `manta-node` lightweight device daemon (PC / Pi / Android ADB)
│       └── src/{main,lib,client}.rs + executor/{mod,desktop,android,virtual_screen}.rs
└── crates/                     # Pure reusable library crates (strict 1-way DAG)
    ├── protocol/               # Zero-dep wire types (DeviceCapabilities, NodeCommand, WS frames)
    ├── core/                   # Agent loop, traits, PLAN/BUILD mode, permissions, hooks, subagents
    │   └── src/agent/{mod,executor,compact,session,tests}.rs
    ├── providers/              # Streaming SSE adapters (OpenAI/Ollama, Anthropic, Gemini) + retry + cost
    ├── storage/                # XDG paths, atomic sessions, /undo checkpoints, config/commands/skills
    ├── tools/                  # Local coding tools (fs/, git, search, shell, process, todo, web) + remote/
    ├── mcp/                    # External MCP client (stdio + Streamable HTTP)
    ├── lsp/                    # LSP stdio client & post-edit diagnostics
    └── tui/                    # Full-screen ratatui UI (app, input, keymap, markdown, runner, widgets/)
```

## Dependency DAG

```text
    apps/cli                 apps/hub                 apps/node
  ┌────┴─────────────────────────┴─────┐                  │
  ▼                                    ▼                  ▼
crates/{tui,tools,mcp,lsp,providers,storage}       crates/protocol
  │                     │                                 ▲
  └──────────┬──────────┴─────────────────────────────────┘
             ▼
         crates/core
```

- `apps/cli` has **zero** dependency on `apps/hub` or `apps/node` (no Axum/WebSocket server bloat in the CLI binary).
- `apps/node` depends only on `crates/protocol` + WebSocket client (ultra-lightweight binary for Raspberry Pi / old PCs).
- `crates/core` has zero HTTP/DB/UI dependencies.

## `--verify` exit-code contract

For native one-shot runs (`manta -p ... --verify "<cmd>"`) the process exit code reports the
acceptance result, not just whether the agent process finished:

| Code | Meaning |
| ---: | --- |
| `0` | The acceptance command passed after the agent finished. |
| `10` | The acceptance command ran and still fails (repair attempts, step budget or "no observed repair" exhausted). |
| `11` | The run ended without a verified result (unresolved operations, cancellation). |
| `12` | The acceptance command could not run (denied by policy, spawn failure). |
| `2` | Invalid usage (for example `--verify` with `--plan`). |
| `1` | Any other failure (provider error, bad configuration, ...). |

The codes are asserted by `scripts/measure-verification-loop.py`, which `cargo test -p manta-cli --test m1_e2e` runs.
