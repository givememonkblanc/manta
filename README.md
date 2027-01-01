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

<h3 align="center">The Rust agent runtime at the core of the Manta AI stack.</h3>

<p align="center">
  One fast native binary (<code>manta</code>, <code>manta-hub</code>, <code>manta-node</code>) built from scratch in Rust — powering the open-source <strong>Manta</strong> ecosystem across model routing (<strong>Remora</strong>), parallel worktree editing (<strong>Manta IDE</strong>), personal &amp; office assistants (<strong>Fin</strong>, <strong>Manta 365</strong>), and multi-device control. Use any model: <strong>OpenAI</strong>, <strong>Anthropic</strong>, <strong>Gemini</strong>, <strong>ChatGPT sign-in</strong>, <strong>Ollama</strong>, or <strong>Remora</strong>.
</p>

<p align="center">
  <a href="#the-manta-ai-stack">Manta Stack</a> ·
  <a href="#install-10-seconds">Install</a> ·
  <a href="#getting-started-choose-your-setup">Getting Started</a> ·
  <a href="#native-tool-graphs-run_graph--crash-recovery">run_graph DAG</a> ·
  <a href="https://github.com/givememonkblanc/manta-ide">Manta IDE</a> ·
  <a href="https://github.com/givememonkblanc/remora">Remora</a> ·
  <a href="docs/architecture.md">Architecture</a>
</p>

---

<p align="center">
  <img src="docs/manta-demo.gif" alt="Manta pure-Rust ratatui TUI demo: 1-click Remora link, unified /model picker, parallel run_graph tools, Plan/Build toggle, and Ctrl+R sessions" width="100%">
  <br>
  <sub>Authentic Manta <code>ratatui</code> TUI: 1-click Remora link, unified <code>/model</code> picker, parallel <code>run_graph</code> tool execution, <code>Tab</code> Plan/Build mode, and <code>Ctrl+R</code> sessions. (<a href="https://github.com/givememonkblanc/manta/releases/download/v0.1.0/manta-tui-demo-16x9.mp4">Full HD 16:9 MP4</a>)</sub>
</p>

---

## The Manta AI Stack

Manta is built layer by layer so you can inspect and own every part of an AI workflow — from model routing to agent execution, desktop apps, and edge devices:

| Layer | Components | Role |
| --- | --- | --- |
| **01 · Routing &amp; Inference** | **[Remora](https://github.com/givememonkblanc/remora)** · Manta Serve | Single-binary OpenAI/Anthropic gateway, cost routing, failover &amp; local model serving |
| **02 · Agent Core &amp; Devices** | **Manta CLI / Core** (this repo) · `manta-hub` / `manta-node` | Pure-Rust agent runtime, `run_graph` parallel DAG, `/undo` checkpoints &amp; multi-device control |
| **03 · Workspace &amp; Apps** | **[Manta IDE](https://github.com/givememonkblanc/manta-ide)** · Fin · Manta 365 · HAPI | Git-worktree desktop IDE, approval-based assistant, local document office &amp; remote sessions |
| **04 · Ops, Eval &amp; Edge** | Reef · Coral · Arena · Manta MCU | Execution tracing, dataset/tool-call evaluation &amp; ESP32-S3 edge agent policies |

---

## Why Manta Core

- **Pure Rust single binary**: Instant startup with a full-screen `ratatui` TUI, REPL, headless `-p`, and ACP server modes — no Node or Python runtime required.
- **Native parallel tool graphs (`run_graph`)**: Execute up to 16 tool nodes with concurrent reads, write barriers, and atomic checkpoint resume after crashes.
- **No model lock-in**: Switch mid-session with `/model` across **Remora**, **OpenAI**, **Anthropic**, **Gemini**, **ChatGPT OAuth**, and local **Ollama**.
- **Safe iteration**: Toggle read-only `PLAN` / `BUILD` modes with `Tab`, restore modified files via per-turn `/undo` checkpoints, and optionally attach a `--verify "<cmd>"` test check.
- **Multi-device execution**: Pair `manta-hub` and `manta-node` to run tasks across PCs, Raspberry Pis, and Android devices from one agent session.

---

## Quick Start

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh

# Linux x64 with Manta IDE and its verified CLI + Pado
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh -s -- --with-ide
# Windows from this checkout (PowerShell)
# ./scripts/install-win.ps1 -WithIDE
cd your-project
manta
```

Run `manta` with no arguments for the full-screen TUI (first launch opens an interactive setup picker), or run a one-shot prompt from any script:

```sh
manta -p "Explain the architecture of this crate"
manta --auto -p "Fix the failing tests" --verify "cargo test"
```

---

## Install (10 seconds)

### Unified installer (Linux / macOS — Manta + Remora)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/manta/main/install.sh | sh
```

The installer installs **Manta** only. Add **Remora** (optional cost router) with `--with-remora` and **Ollama** (optional local models) with `--with-ollama`. Use `-y` for non-interactive defaults.

### Build from source (Rust 1.85+)

```sh
git clone https://github.com/givememonkblanc/manta.git
cd manta
cargo build --release --locked -p manta-cli
install -m 755 target/release/manta ~/.local/bin/manta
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

## Pado agent control

Use [Pado control](docs/pado-control.md) to start a goal, stop a foreground worker and switch engines in the same Git worktree. 24 adapters can share one Pado goal using each tool’s own login. Raycast supports text through the companion extension. Run `pado control catalog` to see installed tools and `pado control commands codex resume` to search local help.

### Project management

Git keeps the history of files. It does not keep track of what goes wrong when many agent sessions work on one project: finished work left on side branches, copies told apart only by name, documents in seventeen versions, nobody knowing which state is current. **Pado** (파도, "wave") is the small tool for that. Agents run it themselves and the agent programs call it at fixed points; people only approve.

`pado` is its own program — no model, no configuration, a fraction of the size of `manta` — and every `pado <command>` below also works as `manta <command>`.

| | |
|---|---|
| `pado order` | what the person does: give an order; pado assigns and closes the session |
| `pado task` | work that outlives sessions, each in its own folder and branch |
| `pado submit` | hand finished work back to the main line, now |
| `pado drift` | where a project's work has drifted apart |
| `pado tidy` | put superseded document versions away |
| `pado hook` | the same routine, enforced by Claude Code, Codex, Antigravity and OpenCode |
| `pado approval` | a decision an agent asks the person for, and waits on |
| `pado res` · `access` | the hardware, ports and containers sessions share, and where things are reached |
| `pado method` | how the project is run: `trunk`, `gated` or `release` |
| `pado sync` | merge another computer's records into ours, without conflicts |
| `pado web` | all of it in a browser: orders, approvals, who is at work, resources |
| `pado rules` · `note` · `claim` · `docs` | rules, the trail of intent, who is on what, and the private store behind it all |

### Sharing analysis across engines

`pado session turn` runs one request in the current Git worktree. Reusing the conversation ID sends the original goal and a bounded window of recent worker turns to the selected engine. Use a fresh ID and an explicit artifact to pass just the analysis. Check that the selected provider may receive the data before switching engines.

```sh
pado session turn inspect --engine claude --publish schema --input schema.sql "List the tables and columns in schema.sql"
pado session turn design --engine codex --use-artifact schema --publish lookup "Draft a lookup query using the schema"
pado session artifacts
pado session history design --after 0
```

Use `--model` to select an engine-specific model and `-` as the request to read stdin. Editing requires `--write`. Publication is limited to analysis mode. Repeat `--input` for regular files relative to the worktree root and `--use-artifact` for upstream analyses. Include requirement files when a decision depends on them.

Without `--input` or `--use-artifact`, a published analysis records the files the engine was seen reading; `--track` adds that record to any turn. Only a Claude `Read` call and a shell command that is nothing but `cat` with literal paths inside the worktree count as a read. Any other tool call — a pipeline, `sed`, `grep`, a script, a failed or unanswered call, a file outside the worktree — leaves the dependencies unknown, and so does a file changed during the turn: the reply stays in the conversation and is not published. Declare the inputs with `--input` in that case. In the 40 recorded sessions this was measured on, 42 of 1,411 turns that used tools without editing would have passed, so expect to declare inputs. `--if-changed` returns the latest revision without calling the engine when the engine, model, full prompt, declared inputs and every recorded dependency are the same as when it was published.

Pado checks declared dependencies before the call and again before publication. `unchanged` means declared inputs still match, `stale` identifies a changed or missing direct input, and `review` identifies an affected downstream result. Refresh dependencies first and publish dependent analyses again after reviewing them. Previously saved chat text is still historical and can contain obsolete claims. An engine can read undeclared files, and a successful process can return incorrect analysis.

The worktree's Git directory holds plaintext JSONL conversations and a local SQLite database under `pado-sessions/`. Identical artifact bodies share storage within SQLite. Each revision retains its source session, turn and input versions. Journals remain independent of the database. A failed publication can leave a completed turn in the journal. Removing the worktree can remove this history.

### Orders, not sessions (`pado order`, `pado session`)

A person does not open sessions; a person gives orders. An order says what is wanted, why, what done looks like, what is off limits, where the work may reach, which agent carries it out and with what permissions — and cannot be given without the first three.

```sh
pado order new --title "Shipping fee" --intent "free above 30000" --done-when "shipping(30000)==0 verified and on main" \
               --not "do not change total()" --area "cart.py" --engine claude --mode build
pado order list       # waiting · running · needs you · done
pado session show pado-<id>              # what the session's screen shows
pado session send pado-<id> "..."        # say something to it
```

Pado assigns a session to a waiting order as soon as one is free, at most seven at a time (the span one person directs), holds it in tmux so it can be watched and spoken to whatever agent it is, and closes it when the order is done. `pado session start` is the same door for opening a session by hand: it refuses without a project, an order, an engine and a mode. On the site, **Orders** has the form, the queue, each session's screen, buttons to answer a permission prompt, and a box to speak to the session.

### What the work relied on (read-set validation)

Two sessions can change different files and still break each other: one reads `tax.py` and writes `cart.py` to fit the rate it found, the other changes the rate. Git merges that cleanly. A submission is therefore checked like a database transaction — against what it **read**, not only what it wrote.

- A hook records each file a session reads, with the version of the main line that content came from (the read set). The write set is what the branch changed.
- At `pado submit`, every file read but not written is compared with the main line now, and graded so that large projects do not stall: comments and whitespace are ignored; documents, and changed code the submission does not use, are noted and pass; **a changed definition that the submission's own files use is refused** until the session reads that file again. The other direction is checked too: a definition the submission changed, now used by code that reached the main line meanwhile.
- When a submission is accepted, sessions that had read what it changed are told at once — on their next tool call, at the end of their turn, or straight into the session if pado holds it — rather than at their own submit.
- Validation and the fast-forward happen under the project's submission lock, and the fast-forward itself fails if the main line is not what was validated.

Reads are seen through the agents' read tools and file names in shell commands; a program that opens files by itself is not seen. Definitions are found by their shape, line by line — one function to replace with a parser for function-level precision.

Holds on devices and ports are leases: they end by themselves (`--minutes`, two hours by default) and carry a token that grows with each grant.

### Several computers, no conflicts (`pado sync`)

Each computer writes its own copy of the store, and they meet in no particular order. So that meeting never needs a person, every kind of record merges by a rule that gives the same result whichever side merges into which, however often (a state-based CRDT):

| record | rule |
|---|---|
| ledgers, notes, added addresses | only grow: the union of both sides |
| orders and tasks | only move forward: the copy further along wins (planned < active < submitted < done), receipts are united |
| approvals | a decision beats waiting; of two decisions the earlier one stands, and a tie goes to the refusal |
| places and holds | belong to one computer: its own copy is the truth, and a released hold is marked released, not deleted, so the release travels |
| claims on files, session baselines | one computer's running sessions only: not replicated |

```sh
pado sync ryzen395@100.83.134.111          # fetch that computer's records over SSH and merge them into ours
pado sync ryzen395@100.83.134.111 --push   # and hand ours over for it to merge the same way
pado sync /mnt/backup/pado-store           # or merge a copy in a folder
```

Source code is deliberately not merged this way: text can be joined without conflict and still be broken code. Code meets at `pado submit`, in order.

### The site (`pado web`)

`pado web` serves a groupware-style portal on this computer (`http://127.0.0.1:7420/`; another address needs `--token`): a headline in plain sentences, the person's own share (approvals waiting, with approve and reject buttons), work, who is at work, resources, board and rules, contacts, journal — and project pages underneath. Every screen shows the commands that produce it; the only thing it writes is the person's decision.

- **Dashboard** — projects, work in progress across them, and what needs a person.
- **Project** — *Overview* with the four things sessions have to coordinate (work in progress, branches, hardware, access); *Tasks*, the work breakdown with owner, due date, state and what reached the main line; *Branches*, everything `pado drift` finds plus the ledger; *Hardware* and *Access*; *Rules*, including how the project is run; *Records*, the trail of intent.
- **This computer** — serial devices, GPUs, containers and listening ports grouped by the folder that started them, read live; SSH hosts and tailnet computers.

```sh
pado task plan --title "Fix three defects" --owner dohyeon --due 2026-12-31   # put work on the plan
pado task plan --title "DB patch" --parent <id> --owner codex                   # break it down
pado task start --id <id>                                                       # take it: own folder and branch
pado res hold /dev/ttyUSB0 --why "flashing firmware" --agent claude             # a device is yours for now
pado access add tta-server --kind url --target http://host:8767 --note "do not modify"   # addresses only, never secrets
pado method set gated                                                           # sessions are told at start
```

### Project rules for agents (`pado rules`)

Coding agents each bring their own habits: stray copies, `_v2` files, new top-level folders. `pado rules` keeps a project's agreements in a private store **outside the code repository** and lets every agent — Claude Code, Codex, Antigravity, OpenCode, Manta — check itself the way it uses `git`. No model or API key is involved.

```sh
pado rules setup     # once per computer: connect Claude Code, Codex, OpenCode and Antigravity to `pado rules`
pado rules init      # once per project: derive rules from the current layout; install a local pre-commit hook
pado rules show      # what an agent reads before starting (global rules, then the project's)
pado rules check     # exit 1 with a list when changed files break a rule (add --staged in hooks, --commands to run command rules)
pado rules propose --text "커밋 메시지는 한국어로 쓴다" --why "팀원들이 읽기 쉽다" --reason "the user said so" --global
pado rules approve --all   # a person at a terminal reviews and accepts pending proposals
```

**You do not write AGENTS.md or CLAUDE.md yourself.** `setup` adds one short block to each installed agent's own global instruction file (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.config/opencode/AGENTS.md`, `~/.gemini/AGENTS.md`), keeping whatever is already there. The block only tells the agent to run `pado rules show`, so the rules live in one place: the private documents store described below. From then on you just say a rule in conversation — "from now on, commit messages in Korean" — and the agent files it as a proposal with the reason; you approve it once and every agent in every project follows it.

Each rule can carry a `why`, which agents use to judge situations the rule did not foresee. Rules are one of four kinds: `guideline` (told to agents, not checked), `paths-allowed` (new files must fit the agreed layout), `paths-forbidden` (no copies, versions or scratch folders), and `command` (a check that must pass). Agents cannot change the rules: they propose, a person approves, and an unapproved edit of the rules file is itself reported by `check`. The approval step and the hook stop honest mistakes; they are not a security boundary — protect the branch on your Git server if you need one.

### Agent documents are private (`pado docs`)

Rules and records describe how you work and what you decided. They are not code and must not be published with it, so Manta never writes them into a project. They live in a separate folder in your data directory, which is its own Git repository: every change is recorded, and you can synchronise it with a private remote of your choice.

```sh
pado docs path            # where this project's documents are (add --global for your own rules)
pado docs status          # what is stored, the remote, anything not yet synchronised
pado docs remote me@other-pc:manta-docs.git   # an SSH path or a private repository
pado docs sync            # merge the remote, then push
pado docs migrate         # move a `.manta/` folder out of a project into the private store
```

A project is identified by its Git remote, so the same project on another computer finds the same documents after `pado docs sync`. `pado rules check` reports a `.manta/` folder found inside a code repository as a violation.

### Sessions that can see each other (`pado claim`)

Several agent sessions often work on one project at the same time. Each avoids the others by making its own folder or branch, which only postpones the collision: two sessions edit the same file, or build the same thing twice, and nobody notices until the merge. A claim is a short note — which area, with what intent — kept in the private store, where every session on the project can read it.

```sh
pado claim start --intent "add engine selection" --paths "native/agent/**,src/shared/types.ts" --agent claude
pado claim list     # what other sessions are doing here
pado claim check    # exit 1 when the files changed here overlap with another session's
pado claim done     # withdraw the claim
```

`start` reports overlapping work and registers the claim anyway: sessions do work side by side, and the two pieces of work meet at `pado submit`, where the one that falls behind re-applies on top of the other. Other Git worktrees of the same repository are inspected directly, so uncommitted work by a session that never claimed anything is reported too. `pado rules show` lists the other sessions, and the routine it prints tells agents to claim before editing — nobody has to run these by hand. Claims not refreshed for 12 hours are shown as stale.

### The trail of intent (`pado note`)

In agent-driven work the rules hardly change; the intent changes all the time, and that trail normally lives in one session's transcript and nowhere else. A note is what a session leaves behind when a piece of work is done or the direction has turned.

```sh
pado note add --title "divide 추가" --intent "나눗셈 함수 추가" \
  --decision "0으로 나누면 ValueError (사용자 결정)" --reversed "None을 돌려주는 안" --open "곱셈 함수는 다음에" --agent claude
pado note list      # the recent trail: what was wanted, decided, given up, and what is still open
```

Notes are Markdown files in the private store (the same format Manta IDE shows as a timeline), with the commits made since the previous note attached. `pado rules show` prints the recent trail, so a new session — in any agent — starts from it without being told: in a trial, one agent recorded that a design had been reversed and one item deferred, and a different agent, given only "continue", read the trail and did the deferred item.

### Where the work has drifted apart (`pado drift`)

Sessions that run side by side avoid each other by copying — a branch, a worktree, a folder with a suffix, a file with a version number — and the copies are rarely brought back together. Later one version is shipped and the work done in the others is missing, and nothing says which is current. Git shows only part of this: a repository whose branches are all merged can still carry a month of uncommitted changes and gigabytes it never tracked.

```sh
pado drift          # one screen, read-only
pado drift --json   # the same report for other tools
```

It lists (1) branches never merged into the main line, with what each side lacks, (2) work Git does not hold — uncommitted changes and the largest untracked and ignored folders, (3) variants told apart only by name (`build_v31b`, `fix_quic2.py`, `sdkconfig.old`) and look-alike folders next to the project, and (4) worktrees elsewhere, including ones in temporary folders or already gone. It also says when the repository has no remote.

### The task, not the session (`pado task`)

A session ends; its work should not end with it. A task is a small record in the private store — what is wanted, the branch, the folder, the computer, the state — that outlives every session and reads the same to every agent.

```sh
pado task start --title "Add shipping fee" --intent "free above 30000" --agent claude
#   → its own folder (`.manta-work/<id>`, hidden from Git) on its own branch, cut from the current main line;
#     dependency folders such as `.venv` and `node_modules` are linked in (`--link data,frontend` for more)
pado submit --done   # from that folder: onto the main line, receipt written, folder and branch removed
pado task list       # what is still open, and where the work is (computer, folder, branch, what is unsubmitted)
pado task log        # the ledger: what was accepted when, which commits, which checks — written by manta, not the agent
pado task drop <id> --reason "..."   # give a task up; a folder holding work that is nowhere else is kept
pado task gc         # remove folders of tasks whose work is on the main line
```

Two sessions started at the same moment **in the same folder**, on the same file, with nothing prepared: each started its own task, both pieces of work reached the main line (the second resolving the conflict with the first), both folders and branches were gone afterwards, and the ledger held two entries.

A task is given as an order, not as steps: what is wanted (`--intent`), what done looks like (`--done-when`), what must not be touched (`--not`, repeatable) and where the work may reach (`--area`, glob patterns). The guard refuses an edit outside the task's area, and an edit in a project other than the one the session was started in; both send the agent to `pado approval request`. Every session also reads the **rules of engagement**: what it may do alone (read, change its own area, build and test, anything undoable, what the person asked for in so many words) and what needs approval first (deleting what it did not create, rewriting history, releasing, touching branches that existed before, crossing its area or project, held devices, sending anything out, system or home configuration). `pado approval approve <id>` / `reject <id>` decide a request, as do the buttons on the site.

### Handing work back (`pado submit`)

Parallel sessions on separate branches are fine; branches that are never brought back are not. The rule that prevents it is simple — one accepted head per project, submit each finished piece at once, accept only work built on the current head, and whoever fell behind re-applies and resubmits:

```sh
pado submit                       # refuses a stale base, runs `pado rules check`, fast-forwards the main line
pado submit --rebase              # re-apply this branch on the new head first; conflicts are reported and nothing changes
pado submit --check "cargo test"  # extra commands that must pass before acceptance (repeatable)
pado submit --cleanup             # afterwards remove the branch and its worktree
```

The main line only ever moves by fast-forward: no merge commits, no rewriting. When the main line is checked out in another folder, that checkout is moved forward too (and the submission is refused if uncommitted work there would be overwritten). One submission runs at a time per project. Exit code 2 means "re-apply and submit again"; the routine tells agents to do exactly that rather than start over or copy files.

### Enforced by the harness (`pado hook`)

A routine in a prompt works when the agent follows it; a system has to work when it does not. Claude Code, Codex and Antigravity call commands at fixed points of a session, and OpenCode loads plugins; `pado hook install` registers the same two checks with all four (`--agent claude|codex|agy|opencode` for one, `--project` to write into the project instead of the home folder; Codex asks you to trust new hooks once with `/hooks`):

- **session start** — the rules and routine are put into the session's context, whether or not anyone told the agent to read them;
- **stop** — when a turn is about to end with commits on a side branch that the main line lacks, or with uncommitted changes, the turn does not end: the agent is sent back to `pado submit`, or to `pado submit --hold "<reason>"`, which records why the work must wait (shown by `pado drift`; it covers the current state only). A session answers only for what it added: commits and changes that were already there when it started are left to `pado drift`.

- **before an edit** (all four agents, each through its own tool hook) — sessions share a folder; what must not happen is two of them writing the same file at once. A file belongs to the session that last edited it (the claim lapses after 30 minutes); another session that wants it is told to read it again and work elsewhere first, or to take a task folder so the two changes meet in order at `pado submit`. A starting session is told who else is at work in the folder and on which files. `pado hook guard warn` only records what would have been refused (the default), `enforce` refuses, `off` disables; `pado hook guard` shows the record. Edits made through shell commands are not seen.

In a trial, two sessions were started at the same time in two worktrees with prompts that never mentioned Manta; both features reached the main line, the second one resolving the conflict with the first. Without the hooks, the same prompts left both features on their branches.

### Documents and plain folders (`pado tidy`)

Much agent work is not code: reports, spreadsheets, submissions on a shared drive. Told not to overwrite, an agent writes `목록_v01` … `_v17` side by side, and with no stated filing rule each session files things its own way. `pado drift` works in a plain folder too, and `pado tidy` cleans up without being told the rules:

```sh
pado tidy            # the plan: which files are superseded, what does not follow the folder's own naming pattern
pado tidy --apply    # move superseded versions into the archive folder beside the current one (never deletes, never overwrites)
pado tidy --undo     # put back what the last --apply moved
```

The current version is picked from the name (version number, date, words like `최종`/`final`, `.bak`) and then the modification time. The archive folder is the one already used nearby (`_이전버전`, `_old`, `archive` …), else `_이전버전`. Files tracked by Git are left alone. The layout is read from what is there: where most sibling folders are named `2024`, `2025`, `2026` or `01. 계획`, `02. 집행`, the ones that are not — and loose files beside them — are listed.

## Slash Commands & TUI Shortcuts

| Command | Action |
| --- | --- |
| `/remora [open]` | Issue a 60s one-click local Remora console link (+ clipboard copy / open browser) |
| `/model [id]` | Unified picker across `remora-gate`, Codex, AGY, direct APIs, and Ollama |
| `/login [target]` | Native ChatGPT OAuth (no CLI needed), API key storage (`0600`), or Codex/AGY OAuth (`Ctrl+O` / `Ctrl+Y`) |
| `/mode [plan\|build]` | Toggle `BUILD` (read+write) / `PLAN` (read-only) mode (`Tab`) |
| `/resume [id]` | Open interactive session picker (`Ctrl+R`) or resume by ID prefix |
| `/undo` / `/redo` | Roll back the last turn and restore modified files from checkpoints |
| `/compact` | Replace older turns with your requests, the files involved and a checkpoint of the work |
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

`manta --backend native -p "Fix the failing core tests" --verify "cargo test -p rustcode-core --lib"` uses the supplied command as the completion check. Manta runs it in the workspace with normal shell approval, permission policy, and sandbox. Nonzero exits feed back into the conversation for repair (up to three checks total within the step budget). The full exit-code specification lives in [docs/architecture.md](docs/architecture.md#--verify-exit-code-contract).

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
- Compaction (`/compact`, or automatic from about 120,000 tokens) keeps the last two turns as they are. From older turns it keeps your requests word for word, every file changed with a file tool, and the last 20 files read or changed, all taken from the messages rather than written by the model. The model adds one checkpoint for the new stretch only; earlier checkpoints are never summarized again. The result is capped at about 56 KB, and whatever is left out is counted in the text. Files changed by shell commands are not tracked. The removed messages are saved unencrypted in `archive/<session>.jsonl` next to the session files and are not deleted automatically.
- Repeated identical failing operations stop after three attempts; identical read-only loops warn after two cycles and stop after three.
- Project memory reloads from `.manta/memory.md` every turn.

## Development & Probes

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings

# Isolated Linux harness probes
python3 -B eval/probe-agent-guardrails.py target/debug/manta
python3 -B eval/probe-graph-compaction.py target/debug/manta
python3 -B eval/probe-context.py target/debug/manta
```

Licensed under [Apache-2.0](LICENSE).

---

<p align="center">
  <strong>Manta Ecosystem</strong>
  <br>
  <strong>Manta CLI</strong> ·
  <a href="https://github.com/givememonkblanc/manta-ide">Manta IDE</a> ·
  <a href="https://github.com/givememonkblanc/remora">Remora</a> ·
  <a href="https://github.com/givememonkblanc/fin">Fin</a> ·
  <a href="https://github.com/givememonkblanc/manta-lab">Manta Lab</a> ·
  Manta Train (private)
</p>

### Manta IDE compatibility

The CLI and Desktop have separate release versions. Run `manta ide-info` for JSON
containing the CLI package version, integration protocol and capabilities. Keep
protocol 1 compatible with existing consumers. Coordinate a breaking change in
both repositories before dropping the old contract.

The desktop CI job builds this checkout against the default branch of
[givememonkblanc/manta-ide](https://github.com/givememonkblanc/manta-ide).
Run the same offline check with Python 3 and Git using
`python3 scripts/check_ide.py /path/to/manta-desktop /path/to/manta`.
It exercises ACP initialization and the native bridge in a temporary profile.
No provider login is required. After checks pass, update the IDE's CLI lock
to the tested commit. A CLI release tag must match the workspace version.


### From project brief to operations

Run `manta delivery` in a Git worktree to preview the JSON plan without running any project scripts.
The IDE uses the same output to show commands for approval and to invalidate a reviewed build
when HEAD or non-ignored source files change. Ignored build outputs and external services are
outside this fingerprint. Use immutable release artifacts in your deploy script.

Manta discovers package scripts named `test`, `test:stress`, `test:security`, `test:adversarial`,
`build`, `fix`, `deploy`, `health` and `rollback`. Cargo projects get test and build defaults.
Any project can override these in a root `.manta-delivery.json`. Use exit code zero for success.
Keep credentials outside this file. Only run commands you have reviewed in trusted projects.

```json
{
  "spec": "Task owners can close a task. Other users can only read it.",
  "target": "Local preview",
  "commands": {
    "qa": "node checks.mjs acceptance",
    "stress": "node checks.mjs load",
    "security": "node checks.mjs permissions",
    "review": "node checks.mjs counterexamples",
    "build": "node release.mjs build",
    "fix": "node repair.mjs",
    "deploy": "node release.mjs publish",
    "health": "node release.mjs status",
    "rollback": "node release.mjs restore"
  }
}
```

These are example project-owned commands. Keep stress and negative tests on controlled fixtures.
Make health checks read-only and short-lived. Deploy and rollback must return after the change.

### Supervised deployment

`manta delivery` recommends a static site, Docker service, desktop bundle or manual review
from project files. Check the evidence and any database warning before choosing a host.

Use a dedicated, trusted Linux account with Python 3.10+ and a verified SSH alias.
Manta uses the existing SSH client in batch mode and requires a known host key.
Docker projects also need a running Docker Engine and permission to build images.
For a local trial use `--host local` with Python 3 on PATH.

```sh
manta cloud doctor --host staging --name board --port 18080
manta cloud preview --host staging --name board --folder dist --port 18080
# Review every listed file. Substitute the two values from preview below.
manta cloud deploy --host staging --name board --folder dist --port 18080 --snapshot SOURCE --digest DIGEST
manta cloud status --host staging --name board
manta cloud rollback --host staging --name board
manta cloud stop --host staging --name board
manta cloud remove --host staging --name board
```

Use `--kind docker --internal 8080 --probe /health` on both preview and deploy for an HTTP
container. Docker bundles contain Git-tracked working files, including local edits.
The Docker ignore file only affects the build, not SSH transfer. Static bundles send
the chosen build directory, including ignored files. Review paths and contents for
secrets. Common credential filenames and symlinks are rejected. Limit 5,000 files / 32 MiB.
Use an application-specific output folder. One name owns one service on the host.

The destination runs an independent Python supervisor under
`~/.local/share/manta/cloud/<name>`. It probes loopback HTTP every two seconds, tries
a restart after three consecutive failures and can restore a previous healthy release.
Recovery pauses on repeated failures without a working fallback. Status shows the last
20 events and heartbeat. Rollouts can briefly interrupt service. Stop leaves release
files intact. Remove after stop deletes that service's data and attempts to remove its images.

Only loopback is published. Provide a production ingress and TLS separately. Use a dedicated
account whose processes survive SSH logout. A reboot, host outage or loss of the supervisor
itself requires a new deployment. Database migrations, data rollback and off-host alerting
are outside the supervisor. Build and serve only trusted code. No cloud accounts are created.

## Managed AWS hosting

[Deploy a private server with a public HTTPS endpoint, recover after reboot and restore PostgreSQL](docs/managed-aws.md) using `manta aws`. AWS charges apply after approval.

## Share a running HTTP app

Run `manta share tools` to check the optional providers. The Windows IDE includes
cloudflared. Install Tailscale and sign in on your devices for private access.
`manta share peers` returns online device names and addresses. Enable Serve and
HTTPS in the tailnet first. Existing Serve or Funnel rules are left alone.

```sh
manta share private --port 3000 --confirm
manta share quick --port 3000 --confirm --email visitor@example.org
```

Enter or close stdin to stop. Both commands require an HTTP app on 127.0.0.1
and keep running for up to an hour. Stop sharing before changing apps on the port.
Private mode uses foreground Tailscale Serve on HTTPS port 443. Quick mode
publishes a temporary URL on the Internet. Omitting --email allows anyone with
the URL to reach the entire app. Use cloudflared 2026.9.2 or later for email PINs.
Do not expose admin consoles, development credentials, local files or sensitive
data. Quick Tunnels do not support SSE and are intended for demos.

## Publish static files to Cloudflare Workers

Install Node and a current global Wrangler 4. Run these in a committed worktree.

```sh
manta share preview --folder dist --name my-site
manta share login
manta share accounts
manta share preview --folder dist --name my-site --account "$ACCOUNT"
manta share publish --folder dist --name my-site --account "$ACCOUNT" --digest "$DIGEST" --snapshot "$SNAPSHOT"
```

The first preview is an offline Wrangler dry run. Review the account-bound
preview and use its digest and snapshot for publication. This creates or replaces
the named Worker. Use a dedicated name. The static upload uses a temporary
config, excludes project hooks, and rejects hidden files. Only static builds
with an index.html are supported. No application server or database is uploaded.
Provider limits and charges apply. Check the Workers dashboard for custom
domains, traffic and removal.
