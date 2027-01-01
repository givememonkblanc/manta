# Pado control

Use `pado control` or `manta control` from a trusted Git worktree. Sessions use the per-worktree Git directory. They are independent from the tmux-backed `pado session start` interface. Foreground work uses your local agents on Windows, macOS or Linux, subject to each provider's platform support.

## One task, several agents

```sh
pado control catalog
pado control commands claude import
pado control start inbox --engine codex --write "Add a task filter and a regression test"
pado control status inbox
pado control stop inbox
pado control switch inbox --engine agy --write "Continue from the partially edited files"
pado control resume inbox --write "Handle empty filters too"
pado control evidence inbox
pado control verify inbox --engine codex
# Trusted Node projects only
pado control verify inbox --engine codex --check node-test
pado session history inbox
```

Use a second terminal in the same worktree for status and stop. Wait for the first process to exit before switching. Omit `--write` for agents with a planning or read-only mode. These modes vary by provider. Existing user permissions, hooks and external tools still apply. Pass a single dash as the request to read stdin. A switch sends context to the selected provider and can consume its quota.

A verification uses a separate invocation and a different engine from the last worker. It receives the original goal, current changes and local observations. The review prompt excludes worker reports. The standalone command returns a review verdict. It never submits, commits or merges. By default Pado runs no project tests. In trusted Node projects, opt into local code execution with `--check node-test`. Pado runs `node --test` and sends counts and exit status to the reviewer. A failed run, no passing tests, or a changed worktree invalidates approval. The reviewer cannot supply the test command.

Review decisions are `pass`, `revise` or `blocked`. Pado accepts a JSON document or a single JSON code fence. Evidence can be a finding string, a list, or named fields with nonempty string leaves. The result contains a list of findings (6,000 bytes combined including labels and separators). Invalid evidence blocks approval. Desktop runs its own checks and requires both checks and review to pass.

## Transfer and privacy

`pado control compact inbox` emits a Pado JSON packet with the original request and up to three recent worker turns. Reports and requests in that window are shortened. It preserves the original history. Inspect it for sensitive content before sharing. Only transfer to trusted providers. Pipe it to `pado control import new-id` to create a new session. Existing IDs cannot be overwritten. Imported history is treated as unverified. Transfer files separately if changing worktrees. This format contains no proprietary provider checkpoint, model state, credentials from configuration or automatically copied files. User text and agent replies may themselves contain secrets.

The worktree-local history retains requests and replies. For each local worker invocation Pado records HEAD and up to 32 changed, staged or untracked readable regular files (path, length and SHA-256, at most 1 MiB each) before and after the attempt, including failed and stopped attempts. `pado control evidence ID` displays bounded observations for the last six workers. Missing files and limits can make coverage incomplete. A dirty file absent from the previous snapshot may have been clean. Old interruption fingerprints still work. Imported reports and cached turns have no local execution proof.

Pado compares each saved digest with the current prefix and also tests for an insertion at the previous handoff boundary. A matching byte range indicates exactly which current bytes can be omitted to reproduce the historical digest. For optional `HANDOFF-` markers with eight hexadecimal digits, Pado checks whether markers in the transmitted portion of the previous reply appear in the next reply. The review packet contains flags only. This is local, mutable history. It cannot establish authorship, prove exclusive access, or certify every intermediate edit. A stop is scoped to one active invocation. It cannot undo external effects. Inspect partial work before resuming.

## Existing logins and agent selection

Sign into the selected product in its own CLI first. Pado starts that local executable in the chosen Git worktree with the current environment. It never runs provider setup, rewrites the account, or moves tokens between providers. Check the CLI's own billing settings. An API key already configured there can take precedence over a subscription. A subscription to one product does not entitle other products to use its models.

Use `pado control catalog` to see the 24 adapters and `pado control list` for local jobs. Installation detection does not test authentication. The command search returns local help for installed tools and labeled reference examples otherwise. For a nonstandard install set the listed `pathVariable` in the parent process to an absolute executable path or a Node entry point ending in .js, .cjs or .mjs. For example, point `PADO_AGENT_PI` to the official Pi CLI JavaScript entry point. On Windows use a native .exe or the Node entry point behind an npm wrapper. Pado never feeds prompts to cmd files. Restart Desktop after changing the environment.

| Adapter IDs | Execution policy |
| --- | --- |
| codex, claude, agy, opencode | Native Desktop team adapters and foreground commands. Restricted mode for planning or review |
| pi, cursor-agent, droid | Foreground commands with a restricted review mode. With write access, Droid requests its low automation tier |
| hermes, openclaw, dsh, copilot, kiro-cli, cline, aider, gemini, goose, qwen, amp, auggie, crush, kilo, kimi, openhands | Foreground commands require explicit `--write` because permissions depend on the installed product. This is consent to workspace access. A CLI can still refuse tool calls |
| raycast | Text tasks via the [Pado extension](https://github.com/givememonkblanc/manta-ide/tree/main/integrations/raycast). The extension uses Raycast AI and does not edit local files |

Use the same Pado ID when you change tools. A switch sends the goal and recent turns and uses the files in this worktree. Native session IDs, authentication, provider memory and project files are not exported. The agent runs in the foreground until it exits. A successful process with a nonempty reply is a completed turn. Use tests and independent review to check the result. Stop targets the attached process. Remote operations, detached tools and already submitted Raycast requests may continue.

```sh
pado control start feature --engine pi "Plan an inventory filter"
pado control switch feature --engine codex --write "Implement the filter and test it"
pado control list
pado control resume feature --engine codex --write "Also support empty input"
pado control verify feature --engine pi
```

Review the destination before switching. CLI prompts for transports marked `argv` are visible to processes that can inspect command lines. Use a stdin agent for sensitive or long inputs. Omit secrets from all task messages. The verify flag indicates a provider-specific restrictive mode and file change checks, not an OS sandbox. A different CLI may still use the same underlying model.

Use `python scripts/check_harnesses.py target/debug/pado` after building the CLI to exercise all adapter paths with local Node fixtures. This checks process arguments, UTF-8, history and handoff without spending tokens. It cannot prove account access or that an installed third-party version implements every flag.

## Discovery and Desktop

`catalog` reports per-agent capabilities. `commands` searches the chosen executable's top-level help. For a different program or a specific subcommand, supply help as text, for example `codex exec --help | pado control commands codex sandbox --stdin`. No discovered option is executed. Interactive slash commands absent from CLI help will not be listed. Discovery can miss wrappers such as .cmd.

Desktop calls `control route` for each team stage, passing only enabled and non-exhausted providers. Pado returns the selected engine, transport and explicit argument vector. Desktop validates the permissions, owns the child process for cancellation, and parses JSONL or ACP events. Desktop keeps its own interrupted worktree journal. Use Desktop controls for those jobs. Use `control status` and `control stop` for foreground CLI turns. Dependency tracking for `session turn --track` is limited to Claude and Codex.
