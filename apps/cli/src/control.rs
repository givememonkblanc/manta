//! One command surface for terminal users and Desktop. Desktop keeps the child
//! handle so cancellation cannot leave a proxy's worker editing the worktree.
#[path = "discovery.rs"]
mod discovery;
#[path = "raycast.rs"]
pub mod raycast;
#[path = "workers.rs"]
pub mod workers;
use super::{Engine, artifacts, shared};
use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use workers::Worker;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Stage {
    Plan,
    Build,
    Fix,
    Verify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    Turn,
    Start,
    Switch,
    Resume,
    ResumeWith,
    Verify(Option<Check>),
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Check {
    NodeTest,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Action {
    /// List the engines and their native Desktop transports
    Catalog,
    /// Show saved and active foreground work in this worktree
    List,
    /// Search local --help. Pipe other tools' help through --stdin.
    Commands {
        agent: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        stdin: bool,
    },
    /// Produce a launch decision for an IDE that owns the child process
    Route {
        #[arg(long, value_enum)]
        stage: Stage,
        #[arg(long, required = true, value_delimiter = ',')]
        ready: Vec<Engine>,
        #[arg(long)]
        preferred: Option<Engine>,
        #[arg(long)]
        fallback: Option<Engine>,
        #[arg(long)]
        builder: Option<Engine>,
    },
    /// Work on one new goal. Prompts can be read from stdin with -
    Start {
        id: String,
        #[arg(long)]
        engine: Worker,
        #[arg(long)]
        write: bool,
        message: String,
    },
    /// Continue on the last worker, preserving the original goal
    Resume {
        id: String,
        /// Fail if the most recent worker changed since selecting the job
        #[arg(long)]
        engine: Option<Worker>,
        #[arg(long)]
        write: bool,
        #[arg(default_value = "Continue the remaining work.")]
        message: String,
    },
    /// Hand the same files and compact context to another provider
    Switch {
        id: String,
        #[arg(long)]
        engine: Worker,
        #[arg(long)]
        write: bool,
        #[arg(default_value = "Continue the remaining work.")]
        message: String,
    },
    /// Request a clean independent review. Does not apply changes
    Verify {
        id: String,
        #[arg(long)]
        engine: Worker,
        /// Run a local test suite before review. Only for trusted projects.
        #[arg(long)]
        check: Option<Check>,
    },
    /// Show observed worktree boundaries without worker narratives
    Evidence { id: String },
    /// Show the current foreground turn, without prompts or credentials
    Status { id: String },
    /// Request cancellation of the currently running turn only
    Stop { id: String },
    /// Print the bounded handoff packet. Never edits provider history
    Compact { id: String },
    /// Import a Pado compact packet from stdin into a new session
    Import { id: String },
}

impl Engine {
    fn transport(self) -> &'static str {
        match self {
            Self::Opencode | Self::Agy => "acp",
            _ => "jsonl",
        }
    }
}

fn choose(
    stage: Stage,
    ready: &[Engine],
    preferred: Option<Engine>,
    fallback: Option<Engine>,
    builder: Option<Engine>,
) -> Option<Engine> {
    let first = ready.first().copied();
    match stage {
        Stage::Plan => first,
        Stage::Verify => ready
            .iter()
            .copied()
            .find(|e| Some(*e) != builder)
            .or(first),
        Stage::Build | Stage::Fix => {
            let other = if preferred == Some(Engine::Opencode) {
                Engine::Codex
            } else {
                Engine::Opencode
            };
            [preferred, fallback, Some(other)]
                .into_iter()
                .flatten()
                .find(|e| ready.contains(e))
                .or(first)
        }
    }
}

fn route(engine: Engine, stage: Stage) -> Value {
    let read = matches!(stage, Stage::Plan | Stage::Verify);
    let args = match engine {
        Engine::Codex => vec![
            "exec",
            "--json",
            "--skip-git-repo-check",
            "-s",
            if read { "read-only" } else { "workspace-write" },
            "-",
        ],
        Engine::Claude => {
            let mut args = vec![
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-mode",
                if read { "plan" } else { "acceptEdits" },
            ];
            if read {
                args.extend([
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--disable-slash-commands",
                ]);
            }
            args
        }
        Engine::Opencode => vec!["acp", "--print-logs", "--log-level", "ERROR"],
        Engine::Agy if read => vec!["acp", "--include-default-customizations=false"],
        Engine::Agy => vec!["acp"],
    };
    json!({"protocol":1,"engine":engine,"transport":engine.transport(),"args":args,"readOnly":read})
}

pub fn run(action: &Action, cwd: &Path) -> Result<bool> {
    use Action::*;
    let opts = artifacts::Options::default();
    match action {
        List => shared::list(cwd)?,
        Catalog => println!("{}", discovery::catalog()),
        Commands {
            agent,
            query,
            stdin,
        } => println!("{}", discovery::search(agent, query, *stdin)?),
        Route {
            stage,
            ready,
            preferred,
            fallback,
            builder,
        } => {
            let worker = choose(*stage, ready, *preferred, *fallback, *builder)
                .context("no eligible worker")?;
            println!("{}", route(worker, *stage));
        }
        Start {
            id,
            engine,
            write,
            message,
        } => shared::turn(
            cwd,
            id,
            *engine,
            None,
            *write,
            message,
            &opts,
            Intent::Start,
        )?,
        Switch {
            id,
            engine,
            write,
            message,
        } => shared::turn(
            cwd,
            id,
            *engine,
            None,
            *write,
            message,
            &opts,
            Intent::Switch,
        )?,
        Resume {
            id,
            write,
            message,
            engine,
        } => shared::turn(
            cwd,
            id,
            engine.unwrap_or(Worker::Codex),
            None,
            *write,
            message,
            &opts,
            if engine.is_some() {
                Intent::ResumeWith
            } else {
                Intent::Resume
            },
        )?,
        Evidence { id } => shared::observations(cwd, id)?,
        Verify { id, engine, check } => shared::turn(
            cwd,
            id,
            *engine,
            None,
            false,
            "Review the original goal against the current files and diff. Apply worker-specific instructions only to their own turn. Return only JSON with decision (pass, revise or blocked) and evidence (a nonempty array of concrete finding strings). Block if required evidence is missing.",
            &opts,
            Intent::Verify(*check),
        )?,
        Status { id } | Stop { id } => status(cwd, id, matches!(action, Stop { .. }))?,
        Compact { id } => shared::compact(cwd, id)?,
        Import { id } => shared::import(cwd, id)?,
    }
    Ok(true)
}

// PID-free cancellation. The live runner holds the session lock. A random,
// single-use marker cannot terminate a later turn or a process outside Pado.
pub struct Active {
    state: PathBuf,
    cancel: PathBuf,
}
impl Active {
    pub fn begin(path: &Path, engine: Worker, write: bool, intent: Intent) -> Result<Self> {
        let token = uuid::Uuid::new_v4();
        let state = path.with_extension("running");
        let cancel = path.with_extension(format!("stop-{token}"));
        let info = json!({
            "token": token.to_string(),
            "engine": engine,
            "write": write,
            "action": match intent { Intent::Verify(_) => "Verify".to_owned(), _ => format!("{intent:?}") }
        });
        fs::write(&state, info.to_string())?;
        Ok(Self { state, cancel })
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.exists()
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.state);
        let _ = fs::remove_file(&self.cancel);
    }
}
fn status(cwd: &Path, id: &str, stop: bool) -> Result<()> {
    let (_, path) = shared::location(cwd, id)?;
    let file = fs::File::open(&path).context("unknown session")?;
    if file.try_lock_shared().is_ok() {
        ensure!(!stop, "no active turn");
        println!("{}", json!({"id":id,"running":false}));
        return Ok(());
    }
    let state: Value = serde_json::from_slice(
        &fs::read(path.with_extension("running")).context("turn is starting or closing")?,
    )?;
    let token = uuid::Uuid::parse_str(state["token"].as_str().context("invalid state")?)?;
    if stop {
        fs::write(path.with_extension(format!("stop-{token}")), b"")?;
    }
    println!(
        "{}",
        json!({"id":id,"running":true,"engine":state["engine"],"action":state["action"],"write":state["write"],"stopRequested":stop})
    );
    Ok(())
}

pub fn command(engine: Worker, write: bool, track: bool, input: &mut String) -> Result<Command> {
    ensure!(
        !track || matches!(engine, Worker::Codex | Worker::Claude),
        "dependency tracking requires Claude or Codex"
    );
    let mut cmd = engine.executable()?;
    match engine {
        Worker::Claude => {
            cmd.args([
                "-p",
                "--no-session-persistence",
                "--output-format",
                if track { "stream-json" } else { "text" },
                "--permission-mode",
                if write { "acceptEdits" } else { "plan" },
            ]);
            if track {
                cmd.arg("--verbose");
            }
        }
        Worker::Codex => {
            cmd.args([
                "exec",
                "--ephemeral",
                "--sandbox",
                if write {
                    "workspace-write"
                } else {
                    "read-only"
                },
            ]);
            if track {
                cmd.arg("--json");
            }
            cmd.arg("-");
        }
        Worker::Opencode | Worker::Agy => {
            ensure!(!track, "this engine does not support dependency tracking");
            if engine == Worker::Agy {
                cmd.args([
                    "--mode",
                    if write { "accept-edits" } else { "plan" },
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--disable-slash-commands",
                    "-p=",
                ]);
            } else {
                cmd.args([
                    "run",
                    "--format",
                    "json",
                    "--agent",
                    if write { "build" } else { "plan" },
                ]);
            }
        }
        _ => engine.prepare(&mut cmd, write, input)?,
    }
    Ok(cmd)
}

pub fn reply(engine: Worker, raw: String) -> Result<String> {
    if engine == Worker::Cline {
        let mut answer = None;
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            let e: Value = serde_json::from_str(line)?;
            ensure!(
                e["type"] != "error"
                    && e["success"] != false
                    && e["is_error"] != true
                    && e["error"].is_null(),
                "Cline reported failure"
            );
            if e["type"] == "run_result" {
                answer = e["text"].as_str().map(str::to_owned);
            }
        }
        return answer.context("missing Cline final result");
    }
    if !matches!(engine, Worker::Agy | Worker::Opencode) {
        return Ok(raw);
    }
    let mut text = String::new();
    let mut complete = false;
    for line in raw.lines().filter(|s| !s.trim().is_empty()) {
        let e: Value = serde_json::from_str(line).context("invalid provider response")?;
        if engine == Worker::Agy {
            if e["event"] == "result" {
                let r = &e["result"];
                ensure!(
                    r["status"] == "SUCCESS"
                        && r["denied_actions"].as_array().is_none_or(Vec::is_empty),
                    "Antigravity failed or denied an action"
                );
                text = r["response"].as_str().unwrap_or_default().to_owned();
                complete = true;
            }
        } else {
            match e["type"].as_str() {
                Some("error") => anyhow::bail!("OpenCode returned an error"),
                Some("text") => text.push_str(e["part"]["text"].as_str().unwrap_or_default()),
                Some("step_finish") => complete = e["part"]["reason"] == "stop",
                Some("tool_use") if e["part"]["state"]["status"] == "error" => {
                    anyhow::bail!("OpenCode tool failed")
                }
                _ => {}
            }
        }
    }
    ensure!(
        complete && !text.trim().is_empty(),
        "provider did not finish"
    );
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roles_and_availability() {
        use Engine::*;
        for engine in [Codex, Claude, Opencode, Agy] {
            assert_eq!(route(engine, Stage::Verify)["readOnly"], true);
            assert_eq!(route(engine, Stage::Build)["readOnly"], false);
            assert!(!route(engine, Stage::Verify).to_string().contains("resume"));
        }
        assert_eq!(
            choose(
                Stage::Build,
                &[Opencode, Agy],
                Some(Claude),
                Some(Agy),
                None
            ),
            Some(Agy)
        );
        assert_eq!(
            choose(Stage::Verify, &[Codex, Agy], None, None, Some(Codex)),
            Some(Agy)
        );
        assert_eq!(choose(Stage::Fix, &[], Some(Codex), None, None), None);
    }
    #[test]
    fn never_accept_partial_output_or_denied_tools() {
        assert!(reply(Worker::Agy,r#"{"event":"result","result":{"status":"SUCCESS","response":"done","denied_actions":[{}]}}"#.into()).is_err());
        let message = r#"{"type":"text","part":{"text":"ok"}}"#;
        assert!(reply(Worker::Opencode, message.into()).is_err());
        assert_eq!(
            reply(
                Worker::Opencode,
                format!(
                    "{message}\n{}",
                    r#"{"type":"step_finish","part":{"reason":"stop"}}"#
                )
            )
            .unwrap(),
            "ok"
        );
    }
}
