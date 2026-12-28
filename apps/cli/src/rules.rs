//! `manta rules` — project rules that agents check themselves, the way they use `git`.
//!
//! Coding agents each bring their own habits: where files go, what gets copied "just in case",
//! which directories appear. Nobody wants to police that by hand. The rules of a project live in
//! `.manta/rules.toml` in the repository; any agent (or a Git hook) runs `manta rules check` and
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

pub const RULES_FILE: &str = ".manta/rules.toml";
const APPROVALS_FILE: &str = ".manta/approvals.log";
const PROPOSALS_DIR: &str = ".manta/proposals";
const AGENTS_BEGIN: &str = "<!-- manta-rules:begin -->";
const AGENTS_END: &str = "<!-- manta-rules:end -->";

#[derive(Subcommand, Debug, Clone)]
pub enum RulesCommand {
    /// Create `.manta/rules.toml` from the current layout, install the Git hook and agent instructions
    Init,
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
    },
    /// Approve a proposal, or the rules file as it is now. Must be run by a person at a terminal
    Approve {
        /// Proposal file name under `.manta/proposals/`; the oldest one when omitted
        proposal: Option<String>,
        /// Accept the current contents of the rules file (after editing it by hand)
        #[arg(long)]
        current: bool,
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
        let set: RuleSet = toml::from_str(text).context("`.manta/rules.toml` is not valid")?;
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
        let header = "# Project rules. Agents read them with `manta rules show` and are checked with\n\
                      # `manta rules check`. To change a rule: `manta rules propose ...`, then a person runs\n\
                      # `manta rules approve`. Do not edit this file from an agent session.\n\n";
        format!(
            "{header}{}",
            toml::to_string_pretty(self).unwrap_or_default()
        )
    }

    /// File-layout violations among `changes`. Command rules are not run here.
    pub fn check_paths(&self, changes: &[Change]) -> Vec<Violation> {
        let mut out = Vec::new();
        // The rules of the project are themselves part of it.
        let is_own = |p: &str| p.starts_with(".manta/");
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
            if is_own(&change.path) {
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

    fn next_id(&self) -> String {
        let max = self
            .rules
            .iter()
            .filter_map(|r| r.id.strip_prefix('R')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("R{}", max + 1)
    }

    /// The rules as an agent should read them.
    pub fn render(&self) -> String {
        let mut out = String::from("Project rules (`.manta/rules.toml`)\n");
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
        }
        out.push_str(
            "\nCheck your work with `manta rules check` before committing. To change a rule, run \
             `manta rules propose --text \"...\" --reason \"...\"`; do not edit the rules file.\n",
        );
        out
    }
}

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
    for extra in [".manta/**", ".github/**", "*.md"] {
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
            },
            Rule {
                id: "R2".into(),
                text: "No stray copies, versions or scratch folders; change the file in place and let Git keep the history"
                    .into(),
                kind: RuleKind::PathsForbidden,
                paths: DEFAULT_FORBIDDEN.iter().map(|s| s.to_string()).collect(),
                run: None,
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

fn last_approved(root: &Path) -> Option<String> {
    let log = std::fs::read_to_string(root.join(APPROVALS_FILE)).ok()?;
    log.lines()
        .rev()
        .find_map(|l| l.split_whitespace().nth(1).map(str::to_string))
}

fn record_approval(root: &Path, rules_text: &str, what: &str) -> Result<()> {
    let who = git(root, &["config", "user.name"]).unwrap_or_default();
    let who = if who.trim().is_empty() {
        "unknown".to_string()
    } else {
        who.trim().replace(' ', "_")
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("{stamp} {} {who} {what}\n", fingerprint(rules_text));
    let path = root.join(APPROVALS_FILE);
    let mut log = std::fs::read_to_string(&path).unwrap_or_default();
    log.push_str(&line);
    std::fs::write(&path, log).with_context(|| format!("cannot write {APPROVALS_FILE}"))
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

fn load(root: &Path) -> Result<(RuleSet, String)> {
    let text = std::fs::read_to_string(root.join(RULES_FILE))
        .with_context(|| format!("no {RULES_FILE} here — run `manta rules init` first"))?;
    Ok((RuleSet::parse(&text)?, text))
}

/// The block written into AGENTS.md so every agent learns the routine without being told.
fn agents_block() -> String {
    format!(
        "{AGENTS_BEGIN}\n## Project rules (managed by `manta rules`)\n\n\
         This project has agreed rules in `.manta/rules.toml`. They apply to every person and every agent.\n\n\
         - Before you start: run `manta rules show` and follow what it prints.\n\
         - Before you commit: run `manta rules check`. Fix what it reports; do not work around it.\n\
         - Never edit `.manta/rules.toml` or `.manta/approvals.log`. If a rule is wrong or in your way, run\n  \
           `manta rules propose --text \"<the rule>\" --reason \"<why>\"` and tell the user; a person approves it.\n\
         - Do not create copies, versioned duplicates or scratch folders. Change files in place.\n\
         {AGENTS_END}\n"
    )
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

const HOOK: &str = "#!/bin/sh\n# Installed by `manta rules init`: keep commits within the project rules.\n\
                    if command -v manta >/dev/null 2>&1; then\n  manta rules check --staged || exit 1\nfi\n";

pub fn run(command: &RulesCommand, cwd: &Path) -> Result<bool> {
    let root = repo_root(cwd)?;
    match command {
        RulesCommand::Init => {
            let rules_path = root.join(RULES_FILE);
            if rules_path.exists() {
                bail!("{RULES_FILE} already exists");
            }
            let tracked: Vec<String> = git(&root, &["ls-files", "-z"])?
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect();
            let rules = infer_rules(&tracked);
            let text = rules.to_toml();
            std::fs::create_dir_all(root.join(".manta"))?;
            std::fs::write(&rules_path, &text)?;
            record_approval(&root, &text, "init")?;

            let agents = root.join("AGENTS.md");
            let merged = upsert_block(
                &std::fs::read_to_string(&agents).unwrap_or_default(),
                &agents_block(),
            );
            std::fs::write(&agents, merged)?;
            // Claude Code reads CLAUDE.md; point it at the same instructions.
            let claude = root.join("CLAUDE.md");
            match std::fs::read_to_string(&claude) {
                Ok(existing) => std::fs::write(&claude, upsert_block(&existing, &agents_block()))?,
                Err(_) => std::fs::write(&claude, "@AGENTS.md\n")?,
            }

            let hook = root.join(".git/hooks/pre-commit");
            let hook_note = if hook.exists() {
                "a pre-commit hook already exists; add `manta rules check --staged` to it yourself"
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
                "Created {RULES_FILE} with {} rules from the current layout.",
                rules.rules.len()
            );
            println!("Wrote agent instructions to AGENTS.md and CLAUDE.md; {hook_note}.");
            println!("Review the rules, then commit `.manta/`, AGENTS.md and CLAUDE.md.");
            Ok(true)
        }
        RulesCommand::Show => {
            print!("{}", load(&root)?.0.render());
            Ok(true)
        }
        RulesCommand::Check { staged, commands } => {
            let (rules, text) = load(&root)?;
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
            if last_approved(&root).is_some_and(|fp| fp != fingerprint(&text)) {
                violations.push(Violation {
                    rule: "rules".into(),
                    text: "The rules file changes only through an approved proposal".into(),
                    detail: format!(
                        "{RULES_FILE} was edited without approval. Restore it (`git checkout -- {RULES_FILE}`), or a person runs `manta rules approve --current`"
                    ),
                });
            }
            if *commands {
                for rule in rules.rules.iter().filter(|r| r.kind == RuleKind::Command) {
                    let run = rule.run.as_deref().unwrap_or("");
                    let ok = shell(run, &root).is_ok_and(|s| s.success());
                    if !ok {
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
                    "manta rules: ok ({} changed files checked against {} rules)",
                    changes.len(),
                    rules.rules.len()
                );
                return Ok(true);
            }
            println!("manta rules: {} violation(s)", violations.len());
            for v in &violations {
                println!("  [{}] {} — {}", v.rule, v.detail, v.text);
            }
            println!("Fix these, or propose a rule change with `manta rules propose`.");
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
        } => {
            let (rules, _) = load(&root)?;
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
                let rule = Rule {
                    id: id.clone().unwrap_or_else(|| rules.next_id()),
                    text: text.clone(),
                    kind,
                    paths: paths
                        .iter()
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect(),
                    run: run.clone(),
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
            let dir = root.join(PROPOSALS_DIR);
            std::fs::create_dir_all(&dir)?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let name = format!("{stamp}.toml");
            std::fs::write(dir.join(&name), toml::to_string_pretty(&proposal)?)?;
            println!(
                "Proposed as {PROPOSALS_DIR}/{name}. It takes effect only after a person runs `manta rules approve`."
            );
            Ok(true)
        }
        RulesCommand::Approve { proposal, current } => {
            if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
                bail!("`manta rules approve` must be run by a person in an interactive terminal");
            }
            let (mut rules, text) = load(&root)?;
            if *current {
                if !confirm(&format!("Accept {RULES_FILE} as it is now?"))? {
                    return Ok(false);
                }
                record_approval(&root, &text, "approved-current")?;
                println!("Approved.");
                return Ok(true);
            }
            let dir = root.join(PROPOSALS_DIR);
            let name = match proposal {
                Some(n) => n.clone(),
                None => {
                    let mut names: Vec<String> = std::fs::read_dir(&dir)
                        .map(|rd| {
                            rd.flatten()
                                .map(|e| e.file_name().to_string_lossy().to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    names.sort();
                    names.into_iter().next().context("there are no proposals")?
                }
            };
            let file = dir.join(Path::new(&name).file_name().context("bad proposal name")?);
            let prop: Proposal =
                toml::from_str(&std::fs::read_to_string(&file).context("proposal not found")?)?;
            println!("Proposal {name}\n  reason: {}", prop.reason);
            match (&prop.remove, &prop.rule) {
                (Some(id), _) => println!("  remove rule {id}"),
                (None, Some(r)) => println!(
                    "  rule [{}] {} ({:?}) {}",
                    r.id,
                    r.text,
                    r.kind,
                    r.paths.join(", ")
                ),
                _ => bail!("the proposal is empty"),
            }
            if !confirm("Approve this change?")? {
                println!("Left as a proposal.");
                return Ok(false);
            }
            let what = rules.apply(&prop)?;
            let new_text = rules.to_toml();
            std::fs::write(root.join(RULES_FILE), &new_text)?;
            record_approval(&root, &new_text, &what.replace(' ', "-"))?;
            std::fs::remove_file(&file)?;
            println!("Approved: {what}.");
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
        for expected in [
            "src/**",
            "tests/**",
            "README.md",
            "pyproject.toml",
            ".manta/**",
            "*.md",
        ] {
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
        // In place, inside the layout, root Markdown and the project's own records are all fine.
        for ok in [
            "src/feature.py",
            "`src/main.py`",
            "notes.md",
            ".manta/thoughts",
        ] {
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
        assert_eq!(rules.next_id(), "R3");
        let add = Proposal {
            reason: "type safety".into(),
            remove: None,
            rule: Some(Rule {
                id: "R3".into(),
                text: "모든 함수는 타입 힌트를 쓴다".into(),
                kind: RuleKind::Guideline,
                paths: vec![],
                run: None,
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
        let block = agents_block();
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

    #[test]
    fn rules_are_rendered_for_agents_with_the_routine() {
        let text = inferred().render();
        assert!(text.contains("[R1]") && text.contains("[R2]"));
        assert!(text.contains("manta rules check") && text.contains("manta rules propose"));
    }
}
