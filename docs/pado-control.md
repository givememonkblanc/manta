# Pado control

Use `pado control` or `manta control` from a trusted Git worktree. Sessions use the per-worktree Git directory. They are independent from the tmux-backed `pado session start` interface. All four managed agents run in the foreground, including on Windows. Each needs its own installed CLI and account.

## One task, several agents

```sh
pado control catalog
pado control commands claude import
pado control start inbox --engine codex --write "Add a task filter and a regression test"
pado control status inbox
pado control stop inbox
pado control switch inbox --engine agy --write "Continue from the partially edited files"
pado control resume inbox --write "Handle empty filters too"
pado control verify inbox --engine codex
pado session history inbox
```

Use a second terminal in the same worktree for status and stop. Wait for the first process to exit before switching. Choose from `codex`, `claude`, `opencode` and `agy`. Omit `--write` for the provider's planning or read-only mode. These modes vary by provider. Existing user permissions, hooks and external tools still apply. Pass a single dash as the request to read stdin. A switch sends context to the selected provider and can consume its quota.

A verification uses a separate invocation and a different engine from the last worker. It receives the original goal, current changes and available interruption fingerprints. It does not receive builder reports. The standalone command returns a review verdict. It never submits, commits or merges. Run the project's tests separately. Desktop runs its own checks and requires both checks and review to pass.

## Transfer and privacy

`pado control compact inbox` emits a Pado JSON packet with the original request and up to three recent worker turns. Reports and requests in that window are shortened. It preserves the original history. Inspect it for sensitive content before sharing. Only transfer to trusted providers. Pipe it to `pado control import new-id` to create a new session. Existing IDs cannot be overwritten. Imported history is treated as unverified. Transfer files separately if changing worktrees. This format contains no proprietary provider checkpoint, model state, credentials from configuration or automatically copied files. User text and agent replies may themselves contain secrets.

The worktree-local history retains requests and replies. A requested interruption records path, length and SHA-256 for up to 32 modified or untracked regular files up to 1 MiB each when readable. A stop is scoped to one active invocation. It cannot undo external effects. Inspect partial work before resuming.

## Discovery and Desktop

`catalog` distinguishes managed adapters from help-only tools found on PATH. `commands` searches the chosen executable's top-level help. For a different program or a specific subcommand, supply help as text, for example `codex exec --help | pado control commands codex sandbox --stdin`. No discovered option is executed. Interactive slash commands absent from CLI help will not be listed. Discovery can miss wrappers such as .cmd.

Desktop calls `control route` for each team stage, passing only enabled and non-exhausted providers. Pado returns the selected engine, transport and explicit argument vector. Desktop validates the permissions, owns the child process for cancellation, and parses JSONL or ACP events. Desktop keeps its own interrupted worktree journal. Use Desktop controls for those jobs. Use `control status` and `control stop` for foreground CLI turns. Dependency tracking for `session turn --track` is limited to Claude and Codex.
