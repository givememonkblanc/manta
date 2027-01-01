//! `pado` — configuration management for work done by agents.
//!
//! Git keeps the history of files. It does not keep track of the things that go wrong when many
//! agent sessions work on one project: work left on side branches, copies told apart by name,
//! documents in seventeen versions, nobody knowing which state is current. `pado` is the small
//! tool for that, used by agents themselves and by the harness around them:
//!
//! - `pado task` — work that outlives sessions, each in its own folder and branch;
//! - `pado submit` — hand finished work back to the main line, now;
//! - `pado drift` — where a project's work has drifted apart;
//! - `pado tidy` — put superseded document versions away;
//! - `pado hook` — the same routine, enforced by the agent programs;
//! - `pado web` — all of it, per project, in a browser;
//! - `pado rules`, `pado note`, `pado claim`, `pado docs` — rules, the trail of intent, who is
//!   working on what, and the private store all of this lives in.
//!
//! It needs no model and no configuration. The `manta` program carries the same commands.

#[path = "claims.rs"]
mod claims;
#[path = "docs.rs"]
mod docs;
#[path = "drift.rs"]
mod drift;
#[path = "handover.rs"]
mod handover;
#[path = "hook.rs"]
mod hook;
#[path = "notes.rs"]
mod notes;
#[path = "reads.rs"]
mod reads;
#[path = "res.rs"]
mod res;
#[path = "rules.rs"]
mod rules;
#[path = "session.rs"]
mod session;
#[path = "submit.rs"]
mod submit;
#[path = "sync.rs"]
mod sync;
#[path = "task.rs"]
mod task;
#[path = "tidy.rs"]
mod tidy;
#[path = "web.rs"]
mod web;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "pado",
    version,
    about = "Control agents, hand off work and verify results"
)]
struct Cli {
    /// Run as if started in this folder
    #[arg(long, global = true)]
    cwd: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Cross-agent execution, handoff and independent review
    #[command(subcommand)]
    Control(session::control::Action),
    /// What the person does: give an order; pado assigns a session to it. new, list, dispatch
    Order {
        #[command(subcommand)]
        command: session::OrderCommand,
    },
    /// The one door sessions come through: start (project, task, engine and mode required), list, show, send, stop
    Session {
        #[command(subcommand)]
        command: session::SessionCommand,
    },
    /// Work that outlives sessions: start (own folder and branch), list, show, drop, gc, log
    Task {
        #[command(subcommand)]
        command: task::TaskCommand,
    },
    /// Hand finished work back to the main line: refuses a stale base, runs the checks, fast-forwards
    Submit(submit::SubmitArgs),
    /// Where the project's work has drifted apart: unmerged branches, work outside Git, name-only variants
    Drift(drift::DriftArgs),
    /// Put superseded versions (`_v01` … `_v17`) into the archive folder beside the current one
    Tidy(tidy::TidyArgs),
    /// Devices, ports and containers on this computer, and who holds what: list, hold, release
    Res {
        #[command(subcommand)]
        command: res::ResCommand,
    },
    /// Where things are reached (SSH hosts, tailnet, added addresses): list, add, remove
    Access {
        #[command(subcommand)]
        command: res::AccessCommand,
    },
    /// Decisions agents ask the person for: request, list, show, decide
    Approval {
        #[command(subcommand)]
        command: res::ApprovalCommand,
    },
    /// How this project is run: trunk, gated or release
    Method {
        #[command(subcommand)]
        command: res::MethodCommand,
    },
    /// Merge another computer's records into ours without conflicts (a folder, or `user@host`)
    Sync(sync::SyncArgs),
    /// The projects on this computer in a browser: tasks, what was accepted, drift, records, rules
    Web(web::WebArgs),
    /// One answer of the web page's data on standard output, for programs (`/api/home`, `/api/orders`, …)
    Api(web::ApiArgs),
    /// The work is finished: commit, put it on the main line, close the task, record what was decided — one command
    Finish(handover::HandArgs),
    /// Stopping before it is finished: commit, put the piece on the main line, and leave the next session what it needs
    Handover(handover::HandArgs),
    /// What has been handed over in this project, as a starting session reads it
    HandoverList,
    /// Commands the agent programs call by themselves: session-start, stop, install
    Hook {
        #[command(subcommand)]
        command: hook::HookCommand,
    },
    /// Project rules that agents check themselves: init, show, check, propose, approve
    Rules {
        #[command(subcommand)]
        command: rules::RulesCommand,
    },
    /// Record how the intent moved (what was wanted, decided, given up), or read the recent trail
    Note {
        #[command(subcommand)]
        command: notes::NoteCommand,
    },
    /// Tell other sessions what this one is working on, and see theirs
    Claim {
        #[command(subcommand)]
        command: claims::ClaimCommand,
    },
    /// The private store for agent documents: path, status, remote, sync, migrate
    Docs {
        #[command(subcommand)]
        command: docs::DocsCommand,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cwd = match cli.cwd {
        Some(p) => p,
        None => std::env::current_dir().context("Failed to determine current directory")?,
    };
    let ok = match &cli.command {
        Commands::Control(action) => session::control::run(action,&cwd)?,
        Commands::Order { command } => session::run_order(command, &cwd)?,
        Commands::Session { command } => session::run(command, &cwd)?,
        Commands::Task { command } => task::run(command, &cwd)?,
        Commands::Submit(args) => submit::run(args, &cwd)?,
        Commands::Drift(args) => drift::run(args, &cwd)?,
        Commands::Tidy(args) => tidy::run(args, &cwd)?,
        Commands::Res { command } => res::run_res(command, &cwd)?,
        Commands::Access { command } => res::run_access(command, &cwd)?,
        Commands::Approval { command } => res::run_approval(command, &cwd)?,
        Commands::Method { command } => res::run_method(command, &cwd)?,
        Commands::Sync(args) => sync::run(args, &cwd)?,
        Commands::Web(args) => web::run(args, &cwd)?,
        Commands::Api(args) => web::api(args)?,
        Commands::Finish(args) => handover::run(args, &cwd, true)?,
        Commands::Handover(args) => handover::run(args, &cwd, false)?,
        Commands::HandoverList => handover::list(&cwd)?,
        Commands::Hook { command } => hook::run(command, &cwd)?,
        Commands::Rules { command } => rules::run(command, &cwd)?,
        Commands::Note { command } => notes::run(command, &cwd)?,
        Commands::Claim { command } => claims::run(command, &cwd)?,
        Commands::Docs { command } => docs::run(command, &cwd)?,
    };
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}
