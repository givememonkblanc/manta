//! `pado rules` — project rules that agents check themselves, the way they use `git`.
//!
//! Coding agents each bring their own habits: where files go, what gets copied "just in case",
//! which directories appear. Nobody wants to police that by hand. The rules of a project live in
//! `.manta/rules.toml` in the repository; any agent (or a Git hook) runs `pado rules check` and
//! gets a pass or a list of violations. Agents may *propose* a rule change; only a person at a
//! terminal can approve one. Everything is plain text under Git, so rules are shared, versioned
//! and reviewed like code.

use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

/// How messages refer to a project's rules. They are stored in the private documents store
/// (`pado docs path`), never inside the project.
pub const RULES_FILE: &str = "the project rules";
const RULES_NAME: &str = "rules.toml";
const APPROVALS_NAME: &str = "approvals.log";
const PROPOSALS_NAME: &str = "proposals";
const AGENTS_BEGIN: &str = "<!-- manta-rules:begin -->";
const AGENTS_END: &str = "<!-- manta-rules:end -->";

#[derive(Subcommand, Debug, Clone)]
pub enum RulesCommand {
    /// Create `.manta/rules.toml` from the current layout, install the Git hook and agent instructions
    Init,
    /// Connect every installed agent (Claude Code, Codex, OpenCode, Antigravity) to `pado rules`
    /// once per computer, so nobody has to write AGENTS.md / CLAUDE.md files by hand
    Setup {
        /// Only print what would be changed
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the rules (what an agent reads before starting work)
    Show,
    /// Check changed files against the rules; exits 1 when something is violated
    Check {
        /// Check only what is staged for commit (used by the Git hook)
        #[arg(long)]
        staged: bool,
        /// Also run the rules that carry a command
        #[arg(long)]
        commands: bool,
    },
    /// Propose a new or changed rule. Agents use this instead of editing the rules file
    Propose {
        /// The rule, in one sentence
        #[arg(long)]
        text: String,
        /// Why the rule should change
        #[arg(long)]
        reason: String,
        /// guideline (default), paths-allowed, paths-forbidden or command
        #[arg(long, default_value = "guideline")]
        kind: String,
        /// Comma-separated glob patterns, for the two `paths-*` kinds
        #[arg(long, value_delimiter = ',')]
        paths: Vec<String>,
        /// Command to run, for kind `command`
        #[arg(long)]
        run: Option<String>,
        /// Id of an existing rule to replace; omitted for a new rule
        #[arg(long)]
        id: Option<String>,
        /// Remove the rule named by --id instead of replacing it
        #[arg(long)]
        remove: bool,
        /// Why the rule exists; agents use it to judge cases the rule did not foresee
        #[arg(long)]
        why: Option<String>,
        /// A rule for every project on this computer instead of this project
        #[arg(long)]
        global: bool,
    },
    /// Approve a proposal, or the rules file as it is now. Must be run by a person at a terminal
    Approve {
        /// Proposal file name under `.manta/proposals/`; the oldest one when omitted
        proposal: Option<String>,
        /// Accept the current contents of the rules file (after editing it by hand)
        #[arg(long)]
        current: bool,
        /// Approve every pending proposal, project and global, after showing them
        #[arg(long)]
        all: bool,
        /// Act on the global rules instead of this project's
        #[arg(long)]
        global: bool,
        /// Skip the terminal confirmation. For Manta IDE, where the person approved by clicking;
        /// agents must never pass this
        #[arg(long, requires = "via")]
        yes: bool,
        /// Which tool the person approved in, recorded with the approval (e.g. `ide`)
        #[arg(long)]
        via: Option<String>,
    },
    /// Discard a proposal without applying it
    Reject {
        /// Proposal file name
        proposal: String,
        /// The proposal is for the global rules
        #[arg(long)]
        global: bool,
    },
    /// Everything a viewer needs in one JSON document: rules, pending proposals, other sessions
    Status {
        /// Print JSON (the only format)
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleKind {
    /// Told to every agent; not machine-checked.
    Guideline,
    /// New files must match one of `paths`.
    PathsAllowed,
    /// No changed file may match any of `paths`.
    PathsForbidden,
    /// `run` must exit 0 (checked with `--commands`).
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub text: String,
    pub kind: RuleKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Why the rule exists. A rule with its reason can be applied to situations it did not
    /// foresee; a bare rule can only be obeyed or broken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSet {
    #[serde(default, rename = "rule")]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Proposal {
    reason: String,
    #[serde(default)]
    remove: Option<String>,
    #[serde(default)]
    rule: Option<Rule>,
}

/// A changed file as Git reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// Newly created (untracked or added), as opposed to modified.
    pub new: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub rule: String,
    pub text: String,
    pub detail: String,
}

impl RuleSet {
    pub fn parse(text: &str) -> Result<Self> {
        let set: RuleSet = toml::from_str(text).context("the rules file is not valid")?;
        let mut seen = BTreeSet::new();
        for rule in &set.rules {
            if rule.id.trim().is_empty() {
                bail!("a rule has no id");
            }
            if !seen.insert(rule.id.as_str()) {
                bail!("rule id `{}` is used twice", rule.id);
            }
            if matches!(rule.kind, RuleKind::PathsAllowed | RuleKind::PathsForbidden) {
                build_globs(&rule.paths)
                    .with_context(|| format!("rule `{}` has a bad pattern", rule.id))?;
            }
            if rule.kind == RuleKind::Command && rule.run.as_deref().unwrap_or("").trim().is_empty()
            {
                bail!("rule `{}` is a command rule without `run`", rule.id);
            }
        }
        Ok(set)
    }

    pub fn to_toml(&self) -> String {
        let header = "# Project rules. Agents read them with `pado rules show` and are checked with\n\
                      # `pado rules check`. To change a rule: `pado rules propose ...`, then a person runs\n\
                      # `pado rules approve`. Do not edit this file from an agent session.\n\n";
        format!(
            "{header}{}",
            toml::to_string_pretty(self).unwrap_or_default()
        )
    }

    /// File-layout violations among `changes`. Command rules are not run here.
    pub fn check_paths(&self, changes: &[Change]) -> Vec<Violation> {
        let mut out = Vec::new();
        // Agent documents belong in the private store. Finding them in the code repository is
        // a leak about to happen, whatever the project's own rules say.
        let is_agent_doc = |p: &str| p == ".manta" || p.starts_with(".manta/");
        let allowed: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.kind == RuleKind::PathsAllowed)
            .collect();
        let allowed_any = build_globs(
            &allowed
                .iter()
                .flat_map(|r| r.paths.clone())
                .collect::<Vec<_>>(),
        )
        .ok();
        for change in changes {
            if is_agent_doc(&change.path) {
                out.push(Violation {
                    rule: "private".into(),
                    text: "Agent documents are private and are never committed with the code"
                        .into(),
                    detail: format!(
                        "`{}` is inside the code repository; run `pado docs migrate`",
                        change.path
                    ),
                });
                continue;
            }
            for rule in self
                .rules
                .iter()
                .filter(|r| r.kind == RuleKind::PathsForbidden)
            {
                if build_globs(&rule.paths).is_ok_and(|g| g.is_match(&change.path)) {
                    out.push(Violation {
                        rule: rule.id.clone(),
                        text: rule.text.clone(),
                        detail: format!("`{}` matches a forbidden pattern", change.path),
                    });
                }
            }
            if change.new
                && !allowed.is_empty()
                && !allowed_any
                    .as_ref()
                    .is_some_and(|g| g.is_match(&change.path))
            {
                let first = allowed[0];
                out.push(Violation {
                    rule: first.id.clone(),
                    text: first.text.clone(),
                    detail: format!("new file `{}` is outside the agreed layout", change.path),
                });
            }
        }
        out
    }

    /// Applies an approved proposal.
    fn apply(&mut self, proposal: &Proposal) -> Result<String> {
        if let Some(id) = &proposal.remove {
            let before = self.rules.len();
            self.rules.retain(|r| &r.id != id);
            if self.rules.len() == before {
                bail!("there is no rule `{id}` to remove");
            }
            return Ok(format!("removed {id}"));
        }
        let rule = proposal
            .rule
            .clone()
            .context("the proposal contains no rule")?;
        match self.rules.iter_mut().find(|r| r.id == rule.id) {
            Some(existing) => {
                *existing = rule.clone();
                Ok(format!("changed {}", rule.id))
            }
            None => {
                self.rules.push(rule.clone());
                Ok(format!("added {}", rule.id))
            }
        }
    }

    /// Next free id with the given prefix (`R` for project rules, `G` for global ones).
    fn next_id(&self, prefix: &str) -> String {
        let max = self
            .rules
            .iter()
            .filter_map(|r| r.id.strip_prefix(prefix)?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{prefix}{}", max + 1)
    }

    /// The rules as an agent should read them.
    /// The rules as an agent should read them. `title` names where they come from.
    pub fn render(&self, title: &str) -> String {
        let mut out = format!("{title}\n");
        if self.rules.is_empty() {
            out.push_str("- (none yet)\n");
        }
        for rule in &self.rules {
            let how = match rule.kind {
                RuleKind::Guideline => "guideline".to_string(),
                RuleKind::PathsAllowed => {
                    format!("new files only under: {}", rule.paths.join(", "))
                }
                RuleKind::PathsForbidden => format!("never create: {}", rule.paths.join(", ")),
                RuleKind::Command => format!("must pass: {}", rule.run.as_deref().unwrap_or("")),
            };
            out.push_str(&format!("- [{}] {} ({how})\n", rule.id, rule.text));
            if let Some(why) = rule.why.as_deref().filter(|w| !w.trim().is_empty()) {
                out.push_str(&format!("    why: {}\n", why.trim()));
            }
        }
        out
    }
}

/// What every agent is told after the rules themselves.
const ROUTINE: &str = "\nRoutine: check your work with `pado rules check` before committing. When the user states a \
lasting preference or rule (\"from now on…\", \"always…\", \"never…\"), record it with \
`pado rules propose --text \"<the rule>\" --why \"<the reason>\" --reason \"<what the user said>\"` — add \
`--global` if it is about how they work everywhere, not about this project — and tell them to run \
`pado rules approve`. Never edit the rules files yourself. If a rule does not fit the situation, follow \
its `why`, say what you did, and propose a change.\n\
\nBefore you change anything in a Git project, run `pado task start --title \"<what>\" --intent \"<what is \
wanted>\" --agent <your name>`. It gives you your own folder on your own branch, cut from the current main line: \
read, edit and run commands only there, by that path, so sessions never share a working folder. `pado task list` \
shows what else is open and where — look there first when asked to continue or bring over earlier work. (Only a \
trivial change the user wants directly on the main line may skip this.)\n\
\nWork is not done until the main line has it. Commit each finished piece and run `pado submit` right away — \
small and often. When the task is finished, `pado submit --done` (add `--check \"<the project's test command>\"` \
when there is one): it puts the work on the main line, writes the receipt and removes your folder. On `stale \
base`, run `pado submit --rebase`; on a conflict, resolve it keeping what both sides intended and submit again. \
Never leave finished work on a side branch, and never copy files across instead.\n\
\nBefore you finish, run `pado drift`. Whatever you created — a branch, a worktree, a copied folder, a \
build or data folder — must be merged into the main line, removed, or left with a `pado note` saying why it \
stays. Do not make a variant by renaming (`_v2`, `-fix`, `-new`, `.bak`): commit instead. To bring work over \
from another branch or copy, move its commits (merge or cherry-pick); never rebuild it from scratch unless \
the user says so — rebuilding throws away work that was already paid for and checked.\n\
\nDocuments in a folder without Git: look at how the folders there are already named and filed \
(`pado drift` prints the pattern) and put a new file where that pattern says — never at the top of an \
organised folder, and do not invent a new folder name when one fits. When you save a new version, run \
`pado tidy --apply` so only the current one stays in view; older ones go to the archive folder beside it.\n\
\nRules of engagement. You may do on your own: read anything; change files inside your task and its area; \
run builds and tests; anything you can undo; and whatever the person asked for in so many words in this \
conversation (say what cannot be undone before you do it). You must ask first — `pado approval request --title \"<what>\" \
--detail \"<what you propose, why, what happens if approved or rejected>\"`, then stop that part until \
`pado approval show <id>` says approved — before you: delete files or folders you did not create in this \
session; rewrite history, force-push or reset; tag, release, deploy or publish; merge, rebase or delete a \
branch that existed before this session; change files outside your task's area or in a project other than the one this session started in; use a device or port another \
session holds; send anything outside this computer (mail, messages, uploads); install system packages or \
change configuration in the home folder. Report at once, without being asked: tests failing on the main \
line, data that looks lost, a secret found in a file, disk nearly full.\n\
\nWhen a piece of work is done, or the user changed direction, record it with `pado note add --title \"...\" \
--intent \"<what they wanted>\" --decision \"<what is settled; say whether the user decided it or you chose it>\" \
--reversed \"<what was given up>\" --open \"<what is still undecided>\" --agent <your name>` (repeat a flag for \
several items). The next session, in any agent, starts from these records instead of from this conversation.\n";

fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for p in patterns {
        builder.add(Glob::new(p.trim()).with_context(|| format!("bad pattern `{p}`"))?);
    }
    Ok(builder.build()?)
}

/// Files that look like stray copies and scratch space — the usual agent sprawl.
const DEFAULT_FORBIDDEN: &[&str] = &[
    "**/*.bak",
    "**/*.orig",
    "**/*_old.*",
    "**/*_backup.*",
    "**/*-copy.*",
    "**/* copy.*",
    "**/*_v[0-9].*",
    "**/*_v[0-9][0-9].*",
    "**/*_final.*",
    "**/*_new.*",
    "**/backup/**",
    "**/backups/**",
    "**/tmp/**",
    "**/temp/**",
];

/// Builds the first rule set from what the repository already contains: the existing top-level
/// folders and files become the agreed layout.
pub fn infer_rules(tracked: &[String]) -> RuleSet {
    let mut dirs = BTreeSet::new();
    let mut root_files = BTreeSet::new();
    for path in tracked {
        match path.split_once('/') {
            Some((dir, _)) => {
                dirs.insert(format!("{dir}/**"));
            }
            None => {
                root_files.insert(path.clone());
            }
        }
    }
    let mut allowed: Vec<String> = dirs.into_iter().collect();
    allowed.extend(root_files);
    for extra in [".github/**", "*.md"] {
        if !allowed.iter().any(|a| a == extra) {
            allowed.push(extra.to_string());
        }
    }
    RuleSet {
        rules: vec![
            Rule {
                id: "R1".into(),
                text: "New files go into the existing layout; a new top-level folder or root file needs a rule change"
                    .into(),
                kind: RuleKind::PathsAllowed,
                paths: allowed,
                run: None,
                why: None,
            },
            Rule {
                id: "R2".into(),
                text: "No stray copies, versions or scratch folders; change the file in place and let Git keep the history"
                    .into(),
                kind: RuleKind::PathsForbidden,
                paths: DEFAULT_FORBIDDEN.iter().map(|s| s.to_string()).collect(),
                run: None,
                why: None,
            },
        ],
    }
}

/// Parses `git status --porcelain=v1 -z` / `git diff --name-status -z` style output.
pub fn parse_status_z(raw: &str, name_status: bool) -> Vec<Change> {
    let mut out = Vec::new();
    let mut parts = raw.split('\0').filter(|p| !p.is_empty());
    while let Some(entry) = parts.next() {
        let (code, path) = if name_status {
            // `<status>\0<path>` (renames/copies: `<R|C>NNN\0<old>\0<new>`).
            let Some(path) = parts.next() else { break };
            if entry.starts_with('R') || entry.starts_with('C') {
                let Some(new_path) = parts.next() else { break };
                (entry.chars().next().unwrap_or(' '), new_path)
            } else {
                (entry.chars().next().unwrap_or(' '), path)
            }
        } else {
            if entry.len() < 4 {
                continue;
            }
            let (xy, path) = entry.split_at(3);
            let (x, y) = (xy.as_bytes()[0] as char, xy.as_bytes()[1] as char);
            if x == 'R' || x == 'C' {
                parts.next(); // the original name follows a rename
            }
            let code = if x == '?' || x == 'A' || y == 'A' || x == 'R' || x == 'C' {
                'A' // a renamed or copied file is new at its path
            } else if x == 'D' || y == 'D' {
                'D'
            } else {
                'M'
            };
            (code, path)
        };
        if code == 'D' {
            continue;
        }
        out.push(Change {
            path: path.replace('\\', "/"),
            new: matches!(code, 'A' | 'R' | 'C' | '?'),
        });
    }
    out
}

/// A small stable fingerprint of the rules file, to notice edits that nobody approved. It is
/// tamper-evidence for honest mistakes, not a security boundary.
pub fn fingerprint(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Where one set of rules lives: a project's `.manta/` folder, or the per-user folder that
/// applies to every project on this computer.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    /// Git repository the rules belong to; `None` for the global store.
    repo: Option<PathBuf>,
    /// The private store the folder is part of; changes are recorded in its history.
    docs: crate::docs::DocsStore,
}

impl Store {
    /// A project's rules. They live in the private documents store, keyed by the project, and
    /// never inside the code repository — a public repository must not publish them.
    pub fn project(repo: &Path) -> Self {
        Self::project_in(&crate::docs::DocsStore::open(), repo)
    }

    pub fn project_in(docs: &crate::docs::DocsStore, repo: &Path) -> Self {
        Self {
            dir: docs.project_dir(repo),
            repo: Some(repo.to_path_buf()),
            docs: docs.clone(),
        }
    }

    pub fn global() -> Self {
        Self::global_in(&crate::docs::DocsStore::open())
    }

    pub fn global_in(docs: &crate::docs::DocsStore) -> Self {
        Self {
            dir: docs.global_dir(),
            repo: None,
            docs: docs.clone(),
        }
    }

    fn is_global(&self) -> bool {
        self.repo.is_none()
    }

    fn label(&self) -> String {
        if self.is_global() {
            "Global rules — every project on this computer".to_string()
        } else {
            "Project rules".to_string()
        }
    }

    fn rules_path(&self) -> PathBuf {
        self.dir.join(RULES_NAME)
    }

    fn proposals_dir(&self) -> PathBuf {
        self.dir.join(PROPOSALS_NAME)
    }

    fn exists(&self) -> bool {
        self.rules_path().is_file()
    }

    fn load(&self) -> Result<(RuleSet, String)> {
        let text = std::fs::read_to_string(self.rules_path()).with_context(|| {
            if self.is_global() {
                "no global rules yet — run `pado rules setup` first".to_string()
            } else {
                "this project has no rules yet — run `pado rules init` first".to_string()
            }
        })?;
        Ok((RuleSet::parse(&text)?, text))
    }

    fn save(&self, rules: &RuleSet, what: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let text = rules.to_toml();
        std::fs::write(self.rules_path(), &text)?;
        self.record_approval(&text, what)?;
        self.docs.commit(&format!("rules: {what}"));
        Ok(())
    }

    fn last_approved(&self) -> Option<String> {
        let log = std::fs::read_to_string(self.dir.join(APPROVALS_NAME)).ok()?;
        log.lines()
            .rev()
            .find_map(|l| l.split_whitespace().nth(1).map(str::to_string))
    }

    fn record_approval(&self, rules_text: &str, what: &str) -> Result<()> {
        let who = self
            .repo
            .as_deref()
            .and_then(|r| git(r, &["config", "user.name"]).ok())
            .or_else(|| git(Path::new("."), &["config", "--global", "user.name"]).ok())
            .unwrap_or_default();
        let who = if who.trim().is_empty() {
            "unknown".to_string()
        } else {
            who.trim().replace(' ', "_")
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let path = self.dir.join(APPROVALS_NAME);
        let mut log = std::fs::read_to_string(&path).unwrap_or_default();
        log.push_str(&format!(
            "{stamp} {} {who} {what}\n",
            fingerprint(rules_text)
        ));
        std::fs::write(&path, log).with_context(|| format!("cannot write {}", path.display()))
    }

    /// The rules file was edited without going through `approve`.
    fn tampered(&self, text: &str) -> bool {
        self.last_approved()
            .is_some_and(|fp| fp != fingerprint(text))
    }

    fn pending(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.proposals_dir())
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "toml"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .context("failed to run git")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn repo_root(start: &Path) -> Result<PathBuf> {
    let top =
        git(start, &["rev-parse", "--show-toplevel"]).context("not inside a Git repository")?;
    Ok(PathBuf::from(top.trim()))
}

/// The block written once into each agent's own global instruction file. It only points at
/// `pado rules`, so the rules themselves never have to be copied into four different files.
fn global_block() -> String {
    format!(
        "{AGENTS_BEGIN}\n## Rules (managed by `pado rules` — do not edit this block)\n\n\
         The user keeps their working rules in one place instead of in this file.\n\n\
         - At the start of every task, run `pado rules show` in the project folder and follow what it prints.\n  \
           It lists the rules for every project on this computer and, if there are any, the rules of this project.\n\
         - When the user states a lasting preference or rule, record it with `pado rules propose` as that\n  \
           output explains, instead of asking them to edit an instruction file.\n\
         - Before editing files in a project, declare the work with `pado claim start` (the output of\n  \
           `pado rules show` explains how), so other sessions on the same project can see it.\n\
         {AGENTS_END}\n"
    )
}

/// Each agent's global instruction file, relative to the home folder, with the folder whose
/// presence means that agent is installed.
const AGENT_GLOBAL_FILES: &[(&str, &str, &str)] = &[
    ("Claude Code", ".claude", ".claude/CLAUDE.md"),
    ("Codex", ".codex", ".codex/AGENTS.md"),
    ("OpenCode", ".config/opencode", ".config/opencode/AGENTS.md"),
    ("Antigravity", ".gemini", ".gemini/AGENTS.md"),
];

/// Connects every installed agent under `home` to `pado rules`. Returns one line per agent.
pub fn setup_agents(home: &Path, dry_run: bool) -> Result<Vec<String>> {
    let mut report = Vec::new();
    for (name, marker, file) in AGENT_GLOBAL_FILES {
        if !home.join(marker).is_dir() {
            report.push(format!("{name}: not installed, skipped"));
            continue;
        }
        let path = home.join(file);
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let merged = upsert_block(&existing, &global_block());
        if merged == existing {
            report.push(format!("{name}: already connected ({})", path.display()));
            continue;
        }
        if !dry_run {
            std::fs::write(&path, merged)
                .with_context(|| format!("cannot write {}", path.display()))?;
        }
        let verb = if dry_run {
            "would connect"
        } else {
            "connected"
        };
        let kept = if existing.trim().is_empty() {
            ""
        } else {
            ", existing text kept"
        };
        report.push(format!("{name}: {verb} ({}{kept})", path.display()));
    }
    Ok(report)
}

/// Inserts or refreshes the managed block, leaving the rest of the file alone.
pub fn upsert_block(existing: &str, block: &str) -> String {
    if let (Some(a), Some(b)) = (existing.find(AGENTS_BEGIN), existing.find(AGENTS_END))
        && a < b
    {
        let end = b + AGENTS_END.len();
        let tail = existing[end..]
            .strip_prefix('\n')
            .unwrap_or(&existing[end..]);
        return format!("{}{block}{tail}", &existing[..a]);
    }
    if existing.trim().is_empty() {
        block.to_string()
    } else {
        format!("{}\n\n{block}", existing.trim_end())
    }
}

const HOOK: &str = "#!/bin/sh\n# Installed by `pado rules init`: keep commits within the project rules.\n\
                    if command -v manta >/dev/null 2>&1; then\n  pado rules check --staged || exit 1\nfi\n";

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .context("cannot find the home folder")
}

fn describe(prop: &Proposal) -> String {
    match (&prop.remove, &prop.rule) {
        (Some(id), _) => format!("remove rule {id}"),
        (None, Some(r)) => {
            let extra = if r.paths.is_empty() {
                String::new()
            } else {
                format!(" [{}]", r.paths.join(", "))
            };
            format!("[{}] {} ({:?}){extra}", r.id, r.text, r.kind)
        }
        _ => "(empty)".to_string(),
    }
}

/// Applies one proposal file to its store. The caller has already asked the person.
fn apply_proposal(store: &Store, file: &Path) -> Result<String> {
    let prop: Proposal =
        toml::from_str(&std::fs::read_to_string(file).context("proposal not found")?)?;
    let mut rules = if store.exists() {
        store.load()?.0
    } else {
        RuleSet::default()
    };
    let what = rules.apply(&prop)?;
    store.save(&rules, &what.replace(' ', "-"))?;
    std::fs::remove_file(file)?;
    Ok(what)
}

pub fn run(command: &RulesCommand, cwd: &Path) -> Result<bool> {
    let global = Store::global();
    // Most commands also work outside a repository, on the global rules alone.
    let project = repo_root(cwd).ok().map(|root| Store::project(&root));
    match command {
        RulesCommand::Setup { dry_run } => {
            if !global.exists() && !dry_run {
                global.save(&RuleSet::default(), "setup")?;
            }
            for line in setup_agents(&home_dir()?, *dry_run)? {
                println!("{line}");
            }
            println!(
                "Global rules: {}. Tell any agent a lasting rule and it will propose it; approve with `pado rules approve --all`.",
                global.rules_path().display()
            );
            Ok(true)
        }
        RulesCommand::Init => {
            let store = project.context("not inside a Git repository")?;
            let root = store.repo.clone().unwrap();
            if store.exists() {
                bail!(
                    "this project already has rules ({})",
                    store.rules_path().display()
                );
            }
            let tracked: Vec<String> = git(&root, &["ls-files", "-z"])?
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect();
            let rules = infer_rules(&tracked);
            store.save(&rules, "init")?;

            let hook = root.join(".git/hooks/pre-commit");
            let hook_note = if hook.exists() {
                "a pre-commit hook already exists; add `pado rules check --staged` to it yourself"
                    .to_string()
            } else if std::fs::create_dir_all(hook.parent().unwrap()).is_ok()
                && std::fs::write(&hook, HOOK).is_ok()
            {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755));
                }
                "installed .git/hooks/pre-commit".to_string()
            } else {
                "could not install the pre-commit hook".to_string()
            };
            println!(
                "Created {} rules for this project from its current layout; {hook_note}.",
                rules.rules.len()
            );
            println!(
                "They are stored privately in {} — nothing was added to the code repository.",
                store.dir.display()
            );
            println!(
                "Agents find them through `pado rules show`; run `pado rules setup` once if you have not yet."
            );
            Ok(true)
        }
        RulesCommand::Show => {
            // Global first, then the project: the same order an agent should weigh them in
            // when they disagree (the project is more specific).
            let mut shown = false;
            for store in [Some(&global), project.as_ref()].into_iter().flatten() {
                if !store.exists() {
                    continue;
                }
                if shown {
                    println!();
                }
                print!("{}", store.load()?.0.render(&store.label()));
                let pending = store.pending().len();
                if pending > 0 {
                    println!(
                        "  ({pending} proposed change(s) waiting for a person: `pado rules approve --all`)"
                    );
                }
                shown = true;
            }
            if !shown {
                println!(
                    "No rules yet. `pado rules setup` creates global rules; `pado rules init` creates this project's."
                );
            }
            print!("{ROUTINE}");
            if let Some(repo) = project.as_ref().and_then(|p| p.repo.as_deref()) {
                // Where the project stands: the trail left by earlier sessions.
                if let Some(trail) = crate::notes::summary_for(repo) {
                    print!("\n{trail}");
                }
                // Other sessions on the same project, so nobody discovers them at merge time.
                if let Some(summary) = crate::claims::summary_for(repo) {
                    print!("\n{summary}");
                }
            }
            Ok(true)
        }
        RulesCommand::Check { staged, commands } => {
            let store = project.context("not inside a Git repository")?;
            let root = store.repo.clone().unwrap();
            // A project without its own rules is still held to the global ones.
            let (rules, text) = if store.exists() {
                store.load()?
            } else {
                (RuleSet::default(), String::new())
            };
            let raw = if *staged {
                git(&root, &["diff", "--cached", "--name-status", "-z"])?
            } else {
                git(
                    &root,
                    &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
                )?
            };
            let changes = parse_status_z(&raw, *staged);
            let mut violations = rules.check_paths(&changes);
            let mut checked = rules.rules.len();
            // Global rules with patterns or commands apply in every project too.
            let global_rules = if global.exists() {
                Some(global.load()?.0)
            } else {
                None
            };
            if let Some(g) = &global_rules {
                violations.extend(g.check_paths(&changes));
                checked += g.rules.len();
            }
            if store.exists() && store.tampered(&text) {
                violations.push(Violation {
                    rule: "rules".into(),
                    text: "The rules file changes only through an approved proposal".into(),
                    detail: format!(
                        "{RULES_FILE} were edited without approval. Restore the file from the private store's history, or a person runs `pado rules approve --current`"
                    ),
                });
            }
            if *commands {
                let all = rules
                    .rules
                    .iter()
                    .chain(global_rules.iter().flat_map(|g| g.rules.iter()));
                for rule in all.filter(|r| r.kind == RuleKind::Command) {
                    let run = rule.run.as_deref().unwrap_or("");
                    if !shell(run, &root).is_ok_and(|s| s.success()) {
                        violations.push(Violation {
                            rule: rule.id.clone(),
                            text: rule.text.clone(),
                            detail: format!("`{run}` did not pass"),
                        });
                    }
                }
            }
            if violations.is_empty() {
                println!(
                    "pado rules: ok ({} changed files checked against {checked} rules)",
                    changes.len()
                );
                return Ok(true);
            }
            println!("pado rules: {} violation(s)", violations.len());
            for v in &violations {
                println!("  [{}] {} — {}", v.rule, v.detail, v.text);
            }
            println!("Fix these, or propose a rule change with `pado rules propose`.");
            Ok(false)
        }
        RulesCommand::Propose {
            text,
            reason,
            kind,
            paths,
            run,
            id,
            remove,
            why,
            global: to_global,
        } => {
            let store = if *to_global {
                global.clone()
            } else {
                project.context(
                    "not inside a Git repository (use --global for a rule that applies everywhere)",
                )?
            };
            let rules = if store.exists() {
                store.load()?.0
            } else {
                RuleSet::default()
            };
            let proposal = if *remove {
                let id = id.clone().context("--remove needs --id")?;
                Proposal {
                    reason: reason.clone(),
                    remove: Some(id),
                    rule: None,
                }
            } else {
                let kind = match kind.as_str() {
                    "guideline" => RuleKind::Guideline,
                    "paths-allowed" => RuleKind::PathsAllowed,
                    "paths-forbidden" => RuleKind::PathsForbidden,
                    "command" => RuleKind::Command,
                    other => bail!("unknown kind `{other}`"),
                };
                let prefix = if store.is_global() { "G" } else { "R" };
                let rule = Rule {
                    id: id.clone().unwrap_or_else(|| rules.next_id(prefix)),
                    text: text.clone(),
                    kind,
                    paths: paths
                        .iter()
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect(),
                    run: run.clone(),
                    why: why.clone().filter(|w| !w.trim().is_empty()),
                };
                // Reject what could never be approved, while the proposer is still here to fix it.
                RuleSet::parse(
                    &RuleSet {
                        rules: vec![rule.clone()],
                    }
                    .to_toml(),
                )?;
                Proposal {
                    reason: reason.clone(),
                    remove: None,
                    rule: Some(rule),
                }
            };
            let dir = store.proposals_dir();
            std::fs::create_dir_all(&dir)?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let file = dir.join(format!("{stamp}.toml"));
            std::fs::write(&file, toml::to_string_pretty(&proposal)?)?;
            store.docs.commit("rules: proposal");
            let scope = if store.is_global() {
                "global"
            } else {
                "project"
            };
            println!(
                "Proposed ({scope}): {}. It takes effect only after a person runs `pado rules approve --all`.",
                describe(&proposal)
            );
            Ok(true)
        }
        RulesCommand::Status { .. } => {
            let scope_json = |store: &Store, name: &str| -> serde_json::Value {
                let rules = if store.exists() {
                    store.load().map(|(r, _)| r).unwrap_or_default()
                } else {
                    RuleSet::default()
                };
                let pending: Vec<serde_json::Value> = store
                    .pending()
                    .iter()
                    .filter_map(|file| {
                        let prop: Proposal =
                            toml::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
                        Some(serde_json::json!({
                            "scope": name,
                            "file": file.file_name()?.to_string_lossy(),
                            "reason": prop.reason,
                            "summary": describe(&prop),
                            "remove": prop.remove,
                            "rule": prop.rule,
                        }))
                    })
                    .collect();
                serde_json::json!({ "exists": store.exists(), "rules": rules.rules, "pending": pending })
            };
            let mut out = serde_json::json!({ "global": scope_json(&global, "global") });
            if let Some(store) = &project {
                out["project"] = scope_json(store, "project");
                if let Some(repo) = store.repo.as_deref() {
                    out["sessions"] = crate::claims::snapshot_json(repo);
                }
            }
            println!("{out}");
            Ok(true)
        }
        RulesCommand::Reject {
            proposal,
            global: on_global,
        } => {
            let store = if *on_global {
                global.clone()
            } else {
                project.context("not inside a Git repository (use --global)")?
            };
            let file = store.proposals_dir().join(
                Path::new(proposal)
                    .file_name()
                    .context("bad proposal name")?,
            );
            std::fs::remove_file(&file).context("proposal not found")?;
            store.docs.commit("rules: proposal rejected");
            println!("Rejected.");
            Ok(true)
        }
        RulesCommand::Approve {
            proposal,
            current,
            all,
            global: on_global,
            yes,
            via,
        } => {
            // Approval belongs to a person. Without `--yes` that means an interactive terminal;
            // with it, a tool (Manta IDE) vouches that the person clicked, and says who it is.
            if *yes {
                let via = via.as_deref().unwrap_or("tool");
                let store = if *on_global {
                    global.clone()
                } else {
                    project.context("not inside a Git repository (use --global)")?
                };
                let name = proposal
                    .as_deref()
                    .context("--yes needs the proposal file name")?;
                let file = store
                    .proposals_dir()
                    .join(Path::new(name).file_name().context("bad proposal name")?);
                let what = apply_proposal(&store, &file)?;
                store.docs.commit(&format!("rules: approved via {via}"));
                println!("Approved via {via}: {what}.");
                return Ok(true);
            }
            if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
                bail!("`pado rules approve` must be run by a person in an interactive terminal");
            }
            let own = if *on_global {
                Some(global.clone())
            } else {
                project.clone()
            };
            if *current {
                let store = own.context("not inside a Git repository (use --global)")?;
                let (_, text) = store.load()?;
                if !confirm(&format!(
                    "Accept {} as it is now?",
                    store.rules_path().display()
                ))? {
                    return Ok(false);
                }
                store.record_approval(&text, "approved-current")?;
                println!("Approved.");
                return Ok(true);
            }
            if *all {
                let mut any = false;
                for store in [Some(global.clone()), project.clone()]
                    .into_iter()
                    .flatten()
                {
                    for file in store.pending() {
                        let prop: Proposal = toml::from_str(&std::fs::read_to_string(&file)?)?;
                        let scope = if store.is_global() {
                            "global"
                        } else {
                            "project"
                        };
                        println!("{scope}: {}\n  reason: {}", describe(&prop), prop.reason);
                        any = true;
                        if confirm("Approve?")? {
                            println!("  approved: {}", apply_proposal(&store, &file)?);
                        } else {
                            println!("  left as a proposal");
                        }
                    }
                }
                if !any {
                    println!("There are no proposals.");
                }
                return Ok(true);
            }
            let store = own.context("not inside a Git repository (use --global)")?;
            let file = match proposal {
                Some(n) => store
                    .proposals_dir()
                    .join(Path::new(n).file_name().context("bad proposal name")?),
                None => store
                    .pending()
                    .into_iter()
                    .next()
                    .context("there are no proposals")?,
            };
            let prop: Proposal =
                toml::from_str(&std::fs::read_to_string(&file).context("proposal not found")?)?;
            println!("{}\n  reason: {}", describe(&prop), prop.reason);
            if !confirm("Approve this change?")? {
                println!("Left as a proposal.");
                return Ok(false);
            }
            println!("Approved: {}.", apply_proposal(&store, &file)?);
            Ok(true)
        }
    }
}

fn confirm(question: &str) -> Result<bool> {
    use std::io::Write;
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn shell(command: &str, cwd: &Path) -> Result<std::process::ExitStatus> {
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    Ok(c.current_dir(cwd).status()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, new: bool) -> Change {
        Change {
            path: path.into(),
            new,
        }
    }

    fn inferred() -> RuleSet {
        infer_rules(&[
            "src/main.py".into(),
            "src/util/io.py".into(),
            "tests/test_main.py".into(),
            "README.md".into(),
            "pyproject.toml".into(),
        ])
    }

    #[test]
    fn the_existing_layout_becomes_the_agreed_layout() {
        let rules = inferred();
        let allowed = &rules.rules[0].paths;
        for expected in ["src/**", "tests/**", "README.md", "pyproject.toml", "*.md"] {
            assert!(
                allowed.iter().any(|p| p == expected),
                "missing {expected} in {allowed:?}"
            );
        }
        assert_eq!(
            RuleSet::parse(&rules.to_toml()).unwrap(),
            rules,
            "the file round-trips"
        );
    }

    #[test]
    fn new_files_outside_the_layout_and_stray_copies_are_reported() {
        let rules = inferred();
        let violations = rules.check_paths(&[
            change("src/feature.py", true),
            change("scripts/oneoff.py", true),
            change("src/main_v2.py", true),
            change("src/main.py.bak", true),
            change("backup/main.py", true),
            change("src/main.py", false),
            change("notes.md", true),
            change(".manta/thoughts/20261229-000000-0000.md", true),
        ]);
        let details: Vec<&str> = violations.iter().map(|v| v.detail.as_str()).collect();
        assert!(
            details
                .iter()
                .any(|d| d.contains("`scripts/oneoff.py` is outside")),
            "{details:?}"
        );
        assert!(
            details
                .iter()
                .any(|d| d.contains("`src/main_v2.py` matches a forbidden")),
            "{details:?}"
        );
        assert!(
            details
                .iter()
                .any(|d| d.contains("`src/main.py.bak` matches a forbidden")),
            "{details:?}"
        );
        assert!(
            details
                .iter()
                .any(|d| d.contains("`backup/main.py` matches a forbidden")),
            "{details:?}"
        );
        // Agent documents must never sit inside the code repository.
        assert!(
            violations
                .iter()
                .any(|v| v.rule == "private" && v.detail.contains(".manta/thoughts")),
            "{details:?}"
        );
        // In place, inside the layout and root Markdown are all fine.
        for ok in ["src/feature.py", "`src/main.py`", "notes.md"] {
            assert!(
                !details.iter().any(|d| d.contains(ok)
                    && !d.contains("main.py.bak")
                    && !d.contains("main_v2")),
                "{ok}: {details:?}"
            );
        }
    }

    #[test]
    fn modifying_a_file_outside_the_layout_is_not_a_layout_violation() {
        // Only *new* files are held to the layout; old ones may predate the rules.
        assert!(
            inferred()
                .check_paths(&[change("legacy/old.py", false)])
                .is_empty()
        );
    }

    #[test]
    fn git_status_output_is_parsed_including_untracked_renames_and_deletes() {
        let raw = "?? scripts/new file.py\0 M src/main.py\0A  src/added.py\0R  src/renamed.py\0src/original.py\0 D gone.py\0";
        assert_eq!(
            parse_status_z(raw, false),
            vec![
                change("scripts/new file.py", true),
                change("src/main.py", false),
                change("src/added.py", true),
                change("src/renamed.py", true)
            ]
        );
        let staged = "A\0src/added.py\0M\0src/main.py\0R100\0old.py\0src/new.py\0D\0gone.py\0";
        assert_eq!(
            parse_status_z(staged, true),
            vec![
                change("src/added.py", true),
                change("src/main.py", false),
                change("src/new.py", true)
            ]
        );
    }

    #[test]
    fn bad_rule_files_are_rejected_with_a_reason() {
        let dup = "[[rule]]\nid='R1'\ntext='a'\nkind='guideline'\n[[rule]]\nid='R1'\ntext='b'\nkind='guideline'\n";
        assert!(
            RuleSet::parse(dup)
                .unwrap_err()
                .to_string()
                .contains("used twice")
        );
        let no_run = "[[rule]]\nid='R1'\ntext='a'\nkind='command'\n";
        assert!(
            RuleSet::parse(no_run)
                .unwrap_err()
                .to_string()
                .contains("without `run`")
        );
        let bad_glob = "[[rule]]\nid='R1'\ntext='a'\nkind='paths-forbidden'\npaths=['[']\n";
        assert!(RuleSet::parse(bad_glob).is_err());
        assert!(RuleSet::parse("not toml =").is_err());
    }

    #[test]
    fn proposals_add_change_and_remove_rules_only_when_applied() {
        let mut rules = inferred();
        assert_eq!(rules.next_id("R"), "R3");
        assert_eq!(rules.next_id("G"), "G1");
        let add = Proposal {
            reason: "type safety".into(),
            remove: None,
            rule: Some(Rule {
                id: "R3".into(),
                text: "모든 함수는 타입 힌트를 쓴다".into(),
                kind: RuleKind::Guideline,
                paths: vec![],
                run: None,
                why: None,
            }),
        };
        assert_eq!(rules.apply(&add).unwrap(), "added R3");
        let change_rule = Proposal {
            reason: "scripts are needed".into(),
            remove: None,
            rule: Some(Rule {
                id: "R1".into(),
                text: "layout".into(),
                kind: RuleKind::PathsAllowed,
                paths: vec!["src/**".into(), "scripts/**".into()],
                run: None,
                why: None,
            }),
        };
        assert_eq!(rules.apply(&change_rule).unwrap(), "changed R1");
        assert!(
            rules
                .check_paths(&[change("scripts/oneoff.py", true)])
                .is_empty()
        );
        let remove = Proposal {
            reason: "obsolete".into(),
            remove: Some("R3".into()),
            rule: None,
        };
        assert_eq!(rules.apply(&remove).unwrap(), "removed R3");
        assert!(
            rules.apply(&remove).is_err(),
            "removing a missing rule is an error, not a silent no-op"
        );
        assert_eq!(rules.rules.len(), 2);
    }

    #[test]
    fn the_fingerprint_notices_edits_but_not_line_ending_changes() {
        let text = inferred().to_toml();
        assert_eq!(fingerprint(&text), fingerprint(&text.replace('\n', "\r\n")));
        assert_ne!(
            fingerprint(&text),
            fingerprint(&text.replace("src/**", "src/**\", \"anything/**"))
        );
    }

    #[test]
    fn agent_instructions_are_inserted_once_and_refreshed_in_place() {
        let block = global_block();
        let first = upsert_block("# My project\n\nExisting notes.\n", &block);
        assert!(first.starts_with("# My project\n\nExisting notes.\n\n<!-- manta-rules:begin -->"));
        let second = upsert_block(&first, &block);
        assert_eq!(
            first, second,
            "running init again does not duplicate the block"
        );
        assert_eq!(upsert_block("", &block), block);
        let with_tail = format!("intro\n\n{block}after\n");
        assert_eq!(
            upsert_block(
                &with_tail,
                "<!-- manta-rules:begin -->\nNEW\n<!-- manta-rules:end -->\n"
            ),
            "intro\n\n<!-- manta-rules:begin -->\nNEW\n<!-- manta-rules:end -->\nafter\n"
        );
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("manta-rules-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// One command connects every installed agent; nobody writes AGENTS.md files by hand.
    #[test]
    fn setup_connects_installed_agents_and_leaves_their_own_text_alone() {
        let home = temp("setup");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".claude/CLAUDE.md"),
            "# My notes\n\nAnswer in Korean.\n",
        )
        .unwrap();

        let dry = setup_agents(&home, true).unwrap();
        assert!(
            dry.iter()
                .any(|l| l.starts_with("Claude Code: would connect")),
            "{dry:?}"
        );
        assert!(
            !home.join(".codex/AGENTS.md").exists(),
            "a dry run writes nothing"
        );

        let report = setup_agents(&home, false).unwrap();
        assert!(
            report.iter().any(
                |l| l.starts_with("Claude Code: connected") && l.contains("existing text kept")
            ),
            "{report:?}"
        );
        assert!(
            report.iter().any(|l| l.starts_with("Codex: connected")),
            "{report:?}"
        );
        assert!(
            report
                .iter()
                .any(|l| l == "OpenCode: not installed, skipped"),
            "{report:?}"
        );
        assert!(
            report
                .iter()
                .any(|l| l == "Antigravity: not installed, skipped"),
            "{report:?}"
        );
        assert!(
            !home.join(".gemini").exists(),
            "folders of agents that are not installed are not created"
        );

        let claude = std::fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap();
        assert!(
            claude.starts_with("# My notes\n\nAnswer in Korean.\n"),
            "{claude}"
        );
        assert!(claude.contains("pado rules show"));
        let codex = std::fs::read_to_string(home.join(".codex/AGENTS.md")).unwrap();
        assert!(codex.starts_with(AGENTS_BEGIN) && codex.contains("pado rules propose"));

        // Running it again changes nothing.
        let again = setup_agents(&home, false).unwrap();
        assert!(
            again
                .iter()
                .any(|l| l.starts_with("Claude Code: already connected")),
            "{again:?}"
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap(),
            claude
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_global_proposal_becomes_a_rule_only_when_applied_and_is_then_fingerprinted() {
        let cfg = temp("global");
        let docs = crate::docs::DocsStore::at(cfg.clone());
        let store = Store::global_in(&docs);
        assert!(!store.exists() && store.is_global());
        let proposals = store.proposals_dir();
        std::fs::create_dir_all(&proposals).unwrap();
        let prop = Proposal {
            reason: "the user said: always answer in Korean".into(),
            remove: None,
            rule: Some(Rule {
                id: "G1".into(),
                text: "답변은 한국어로 한다".into(),
                kind: RuleKind::Guideline,
                paths: vec![],
                run: None,
                why: Some("사용자가 한국어로 읽는다".into()),
            }),
        };
        let file = proposals.join("1.toml");
        std::fs::write(&file, toml::to_string_pretty(&prop).unwrap()).unwrap();
        assert_eq!(store.pending(), vec![file.clone()]);
        assert!(
            !store.exists(),
            "proposing does not create or change the rules"
        );

        assert_eq!(apply_proposal(&store, &file).unwrap(), "added G1");
        assert!(store.pending().is_empty());
        let (rules, text) = store.load().unwrap();
        assert_eq!(
            rules.rules[0].why.as_deref(),
            Some("사용자가 한국어로 읽는다")
        );
        assert!(!store.tampered(&text));
        // A hand edit that nobody approved is noticed.
        std::fs::write(store.rules_path(), text.replace("한국어", "영어")).unwrap();
        assert!(store.tampered(&std::fs::read_to_string(store.rules_path()).unwrap()));
        assert!(store.label().starts_with("Global rules"));
        // Every accepted change is in the private store's own history.
        let log = std::process::Command::new("git")
            .args(["log", "--format=%s"])
            .current_dir(docs.root())
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&log.stdout).contains("rules: added-G1"));

        // A project's rules are kept in the same private store, never inside the project.
        let repo = temp("project-repo");
        let project = Store::project_in(&docs, &repo);
        assert!(!project.rules_path().starts_with(&repo));
        assert!(project.rules_path().starts_with(docs.root()));
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&cfg);
    }

    #[test]
    fn rules_are_rendered_for_agents_with_the_routine() {
        let mut rules = inferred();
        rules.rules[1].why = Some("nobody can tell which copy is the real one".into());
        let text = rules.render("Project rules");
        assert!(text.starts_with("Project rules\n"));
        assert!(text.contains("[R1]") && text.contains("[R2]"));
        assert!(text.contains("    why: nobody can tell which copy is the real one"));
        assert!(
            RuleSet::default()
                .render("Global rules")
                .contains("(none yet)")
        );
        assert!(
            ROUTINE.contains("pado rules check")
                && ROUTINE.contains("pado rules propose")
                && ROUTINE.contains("--global")
                && ROUTINE.contains("pado drift")
                && ROUTINE.contains("cherry-pick")
                && ROUTINE.contains("pado tidy --apply")
                && ROUTINE.contains("pado submit --rebase")
                && ROUTINE.contains("pado task start")
                && ROUTINE.contains("Rules of engagement")
                && ROUTINE.contains("pado approval request")
        );
    }
}
