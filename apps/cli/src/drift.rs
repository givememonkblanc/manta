//! `pado drift` — where the work of a project has drifted apart.
//!
//! Sessions that run side by side avoid each other by copying: a new branch, a new worktree, a
//! folder with a suffix, a file with a version number. The copies are rarely brought back
//! together, so the project ends up with several versions that each hold work the others lack,
//! and nothing says which one is current. Git only shows part of this: a repository whose
//! branches are all merged can still carry a month of uncommitted changes, gigabytes of files it
//! never tracked and a dozen `build_v31b`-style variants.
//!
//! This command reads four things and prints them on one screen. It changes nothing.
//!
//! 1. branches that were never merged into the main line,
//! 2. work that Git does not hold: uncommitted changes, untracked and ignored folders,
//! 3. variants told apart only by their name, inside the project and next to it,
//! 4. worktrees of this repository that live elsewhere.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;

/// Folders and files are measured up to this many entries each; beyond it the size is a floor.
const WALK_LIMIT: u64 = 200_000;
/// How many rows each section prints before it says how many more there are.
const ROWS: usize = 8;

#[derive(clap::Args, Debug, Clone)]
pub struct DriftArgs {
    /// Print the report as JSON for other tools
    #[arg(long)]
    pub json: bool,
    /// Compare against this branch instead of the detected main line
    #[arg(long)]
    pub base: Option<String>,
    /// Skip measuring folder sizes (faster on very large projects)
    #[arg(long)]
    pub no_sizes: bool,
    /// Skip the scan for document versions and folder layout (faster: Git state only)
    #[arg(long)]
    pub no_docs: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    /// Commits only this branch has.
    pub ahead: u64,
    /// Commits the main line has that this branch lacks.
    pub behind: u64,
    pub files: u64,
    pub last_commit: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Loose {
    pub path: String,
    /// `untracked` or `ignored`.
    pub kind: String,
    pub bytes: u64,
    pub files: u64,
    /// The walk stopped at the limit, so `bytes` and `files` are a floor.
    pub capped: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Family {
    pub stem: String,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub branch: String,
    pub missing: bool,
    pub changes: u64,
    /// Lives under a temporary or cache folder that cleanup tools may delete.
    pub volatile: bool,
}

/// A repository inside the project that the project's own Git does not track. The two move
/// together in practice, yet nothing records which commit of one goes with which of the other.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Nested {
    pub path: String,
    pub current: String,
    pub head: String,
    pub base: String,
    pub branches: Vec<Branch>,
    pub changes: u64,
    pub unpushed: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Report {
    pub root: String,
    pub base: String,
    pub current: String,
    pub remote: bool,
    pub unpushed: Option<u64>,
    pub days_since_commit: Option<u64>,
    pub branches: Vec<Branch>,
    pub modified: u64,
    pub deleted: u64,
    pub untracked: u64,
    pub loose: Vec<Loose>,
    pub variants: Vec<Family>,
    pub siblings: Vec<String>,
    pub worktrees: Vec<Worktree>,
    /// False for a plain folder: sections 1, 2 and 4 do not apply.
    pub git: bool,
    pub chains: Vec<crate::tidy::Chain>,
    pub layout: Vec<crate::tidy::Layout>,
    /// Other repositories kept inside this one (a separately versioned frontend, a vendored tool).
    pub nested: Vec<Nested>,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .context("failed to run git")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The branch everything is expected to come back to: `main`, then `master`, then the current one.
fn detect_base(root: &Path, current: &str) -> String {
    for name in ["main", "master", "trunk", "develop"] {
        if git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ],
        )
        .is_ok()
        {
            return name.to_string();
        }
    }
    current.to_string()
}

fn unmerged_branches(root: &Path, base: &str) -> Vec<Branch> {
    let raw = git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)\t%(committerdate:short)",
            "refs/heads",
        ],
    )
    .unwrap_or_default();
    let mut out = Vec::new();
    for line in raw.lines() {
        let Some((name, date)) = line.split_once('\t') else {
            continue;
        };
        if name == base {
            continue;
        }
        let range = format!("{base}...{name}");
        let counts =
            git(root, &["rev-list", "--left-right", "--count", &range]).unwrap_or_default();
        let mut it = counts
            .split_whitespace()
            .filter_map(|n| n.parse::<u64>().ok());
        let (behind, ahead) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
        if ahead == 0 {
            continue;
        }
        let files = git(root, &["diff", "--name-only", &range])
            .map(|s| s.lines().count() as u64)
            .unwrap_or(0);
        out.push(Branch {
            name: name.to_string(),
            ahead,
            behind,
            files,
            last_commit: date.to_string(),
        });
    }
    out
}

/// Entries of `git status --porcelain=v1 -z`: (two status letters, path).
fn status_entries(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = raw.split('\0');
    while let Some(part) = parts.next() {
        if part.len() < 4 {
            continue;
        }
        let (code, path) = part.split_at(3);
        let code = code.trim().to_string();
        if code.starts_with('R') || code.starts_with('C') {
            parts.next(); // the original name of a rename or copy
        }
        out.push((code, path.to_string()));
    }
    out
}

/// Disk space and file count below `path`, without following links. Entries in `skip` (reported
/// on their own) are left out, a file with several hard links is counted once across the whole
/// survey (`seen`), and the walk stops at `WALK_LIMIT`.
fn measure(
    path: &Path,
    skip: &HashSet<PathBuf>,
    seen: &mut HashSet<(u64, u64)>,
) -> (u64, u64, bool) {
    let (mut bytes, mut files) = (0u64, 0u64);
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()).filter(|c| !skip.contains(c)));
            }
            continue;
        }
        #[cfg(unix)]
        let size = {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
                continue;
            }
            meta.blocks() * 512
        };
        #[cfg(not(unix))]
        let size = {
            let _ = &seen;
            meta.len()
        };
        bytes += size;
        files += 1;
        if files >= WALK_LIMIT {
            return (bytes, files, true);
        }
    }
    (bytes, files, false)
}

const VARIANT_WORDS: &[&str] = &[
    "old",
    "new",
    "bak",
    "backup",
    "backups",
    "copy",
    "final",
    "tmp",
    "temp",
    "test",
    "orig",
    "improved",
    "baseline",
    "deleted",
    "최종",
    "수정",
    "이전",
    "이전버전",
    "사본",
];

/// `v3`, `v31b`, `12`, `261207`, `fix1207`, `patch1208` and the words above mark a variant.
fn is_variant_token(t: &str) -> bool {
    let t = t.to_lowercase();
    if VARIANT_WORDS.contains(&t.as_str())
        || (!t.is_empty() && t.len() <= 8 && t.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    for prefix in ["v", "fix", "patch", "rev", "pre"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let digits = rest.trim_end_matches(|c: char| c.is_ascii_lowercase());
            let tail = rest.len() - digits.len();
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && tail <= 1 {
                return true;
            }
        }
    }
    false
}

/// The name with its variant markers removed, and whether anything was removed.
/// `build_moq_v31b` → (`build_moq`, true); `fix_quic2.py` → (`fix_quic.py`, true).
pub fn variant_stem(name: &str) -> (String, bool) {
    let (body, ext) = match name.rfind('.') {
        Some(i)
            if i > 0
                && name.len() - i <= 6
                && !name[i + 1..].chars().all(|c| c.is_ascii_digit()) =>
        {
            (&name[..i], &name[i..])
        }
        _ => (name, ""),
    };
    let mut tokens: Vec<&str> = body
        .split(['_', '-', ' ', '.', '(', ')'])
        .filter(|t| !t.is_empty())
        .collect();
    let mut stripped = false;
    while tokens.len() > 1 && is_variant_token(tokens[tokens.len() - 1]) {
        tokens.pop();
        stripped = true;
    }
    let mut stem = tokens.join("_").to_lowercase();
    // A number glued to the last word: `fix_quic2` is a variant of `fix_quic`.
    let trimmed = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() < stem.len()
        && trimmed.chars().last().is_some_and(|c| c.is_alphabetic())
        && trimmed.len() >= 4
    {
        stem = trimmed.to_string();
        stripped = true;
    }
    (format!("{stem}{}", ext.to_lowercase()), stripped)
}

/// Groups of names that differ only by a variant marker, or that share a dotted prefix
/// (`sdkconfig`, `sdkconfig.old`, `sdkconfig.prod`).
pub fn variant_families(names: &[String]) -> Vec<Family> {
    let mut by_stem: BTreeMap<String, (Vec<String>, bool)> = BTreeMap::new();
    for name in names {
        let (stem, stripped) = variant_stem(name);
        if stem.is_empty() || name.starts_with('.') {
            continue;
        }
        let e = by_stem.entry(stem).or_default();
        e.0.push(name.clone());
        e.1 |= stripped;
    }
    let mut out: Vec<Family> = by_stem
        .into_iter()
        .filter(|(_, (m, stripped))| m.len() >= 2 && *stripped)
        .map(|(stem, (members, _))| Family { stem, members })
        .collect();
    let taken: Vec<String> = out.iter().flat_map(|f| f.members.clone()).collect();
    let mut dotted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in names {
        if name.starts_with('.') || taken.contains(name) {
            continue;
        }
        let head = name.split('.').next().unwrap_or("");
        if head.len() >= 5 {
            dotted
                .entry(head.to_lowercase())
                .or_default()
                .push(name.clone());
        }
    }
    out.extend(
        dotted
            .into_iter()
            .filter(|(_, m)| m.len() >= 3)
            .map(|(stem, members)| Family { stem, members }),
    );
    out.sort_by(|a, b| {
        b.members
            .len()
            .cmp(&a.members.len())
            .then(a.stem.cmp(&b.stem))
    });
    out
}

fn name_tokens(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether a folder next to the project looks like another copy of it: `ai-spc` matches
/// `ts-ai-spc-submit-fix1207` and `aispc-backups`, but `tori` does not match `history`.
pub fn is_sibling_copy(project: &str, other: &str) -> bool {
    let mut key: Vec<String> = name_tokens(project);
    while key.len() > 1 && is_variant_token(&key[key.len() - 1]) {
        key.pop();
    }
    let key = key.concat();
    if key.len() < 4 {
        return false;
    }
    let tokens = name_tokens(other);
    (0..tokens.len()).any(|i| (i..tokens.len()).any(|j| tokens[i..=j].concat() == key))
}

fn volatile(path: &str) -> bool {
    let p = path.replace('\\', "/").to_lowercase();
    p.starts_with("/tmp/")
        || p.starts_with("/var/tmp/")
        || p.contains("/.cache/")
        || p.contains("/appdata/local/temp/")
        || p.contains("/scratchpad/")
}

/// Repositories found at the untracked or ignored paths of `root` (one level: the path itself).
fn nested_repos(root: &Path, paths: &[String]) -> Vec<Nested> {
    let mut out = Vec::new();
    for path in paths {
        let dir = root.join(path.trim_end_matches('/'));
        if !dir.join(".git").exists() {
            continue;
        }
        let current = git(&dir, &["branch", "--show-current"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let base = detect_base(&dir, &current);
        out.push(Nested {
            path: path.trim_end_matches('/').to_string(),
            head: git(&dir, &["rev-parse", "--short", "HEAD"])
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            branches: if base.is_empty() {
                Vec::new()
            } else {
                unmerged_branches(&dir, &base)
            },
            changes: git(&dir, &["status", "--porcelain=v1", "-z"])
                .map(|s| status_entries(&s).len() as u64)
                .unwrap_or(0),
            unpushed: git(&dir, &["rev-list", "--count", "@{u}..HEAD"])
                .ok()
                .and_then(|s| s.trim().parse().ok()),
            current,
            base,
        });
    }
    out
}

fn worktrees(root: &Path) -> Vec<Worktree> {
    let raw = git(root, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let here = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let mut path = String::new();
        let mut branch = String::from("(detached)");
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = p.to_string();
            } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                branch = b.to_string();
            }
        }
        if path.is_empty() {
            continue;
        }
        let dir = PathBuf::from(&path);
        if dir.canonicalize().map(|d| d == here).unwrap_or(false) {
            continue;
        }
        let missing = !dir.exists();
        let changes = if missing {
            0
        } else {
            git(&dir, &["status", "--porcelain=v1", "-z"])
                .map(|s| status_entries(&s).len() as u64)
                .unwrap_or(0)
        };
        out.push(Worktree {
            volatile: volatile(&path),
            path,
            branch,
            missing,
            changes,
        });
    }
    out
}

fn top_names(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Folders beside the project whose name says they are another copy of it.
fn sibling_copies(root: &Path) -> Vec<String> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
        return Vec::new();
    };
    let name = name.to_string_lossy().to_string();
    let mut sib: Vec<String> = std::fs::read_dir(parent)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| *n != name && is_sibling_copy(&name, n))
                .collect()
        })
        .unwrap_or_default();
    sib.sort();
    sib
}

pub fn survey(workspace: &Path, args: &DriftArgs) -> Result<Report> {
    let Ok(top) = git(workspace, &["rev-parse", "--show-toplevel"]) else {
        // A plain folder (documents, a shared drive): only names and versions can be read.
        let root = crate::tidy::plain(
            workspace
                .canonicalize()
                .context("cannot open this folder")?,
        );
        let mut r = Report {
            root: root.display().to_string(),
            ..Report::default()
        };
        r.variants = variant_families(&top_names(&root));
        r.siblings = sibling_copies(&root);
        r.chains = crate::tidy::chains(&root);
        r.layout = crate::tidy::layouts(&root, 4);
        return Ok(r);
    };
    let root = PathBuf::from(top.trim());
    let current = git(&root, &["branch", "--show-current"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let base = args
        .base
        .clone()
        .unwrap_or_else(|| detect_base(&root, &current));
    let mut r = Report {
        root: root.display().to_string(),
        current,
        git: true,
        remote: !git(&root, &["remote"])
            .unwrap_or_default()
            .trim()
            .is_empty(),
        ..Report::default()
    };
    r.unpushed = git(&root, &["rev-list", "--count", "@{u}..HEAD"])
        .ok()
        .and_then(|s| s.trim().parse().ok());
    r.days_since_commit = git(&root, &["log", "-1", "--format=%ct"])
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|t| now().saturating_sub(t) / 86_400);
    if !base.is_empty() {
        r.branches = unmerged_branches(&root, &base);
    }
    r.base = base;

    // Listing ignored folders means walking them; without sizes nobody needs the list.
    let mut status_args = vec!["status", "--porcelain=v1", "-z"];
    if !args.no_sizes {
        status_args.push("--ignored");
    }
    let status = git(&root, &status_args).unwrap_or_default();
    let mut found: Vec<(String, &str)> = Vec::new();
    for (code, path) in status_entries(&status) {
        match code.as_str() {
            "??" => {
                r.untracked += 1;
                found.push((path, "untracked"));
            }
            "!!" => found.push((path, "ignored")),
            c if c.contains('D') => r.deleted += 1,
            _ => r.modified += 1,
        }
    }
    // An ignored folder inside an untracked one is listed twice by Git; measure each once.
    let own: HashSet<PathBuf> = found
        .iter()
        .map(|(p, _)| root.join(p.trim_end_matches('/')))
        .collect();
    let mut seen = HashSet::new();
    let loose_paths: Vec<String> = found.iter().map(|(p, _)| p.clone()).collect();
    r.nested = nested_repos(&root, &loose_paths);
    for (path, kind) in found {
        let full = root.join(path.trim_end_matches('/'));
        let mut skip = own.clone();
        skip.remove(&full);
        let (bytes, files, capped) = if args.no_sizes {
            (0, 0, false)
        } else {
            measure(&full, &skip, &mut seen)
        };
        r.loose.push(Loose {
            path,
            kind: kind.to_string(),
            bytes,
            files,
            capped,
        });
    }
    r.loose
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));

    r.variants = variant_families(&top_names(&root));
    r.siblings = sibling_copies(&root);
    if !args.no_docs {
        r.chains = crate::tidy::chains(&root);
        r.layout = crate::tidy::layouts(&root, 4);
    }
    r.worktrees = worktrees(&root);
    Ok(r)
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes}B")
    } else {
        format!("{v:.1}{}", UNITS[u])
    }
}

fn more(total: usize) -> Option<String> {
    (total > ROWS).then(|| format!("  ... and {} more", total - ROWS))
}

pub fn render(r: &Report) -> String {
    let mut s = String::new();
    let mut line = |t: String| {
        s.push_str(&t);
        s.push('\n');
    };
    line(r.root.clone());
    if r.git {
        let mut head = format!("on `{}`", r.current);
        if r.current != r.base {
            head.push_str(&format!(" (main line: `{}`)", r.base));
        }
        if let Some(d) = r.days_since_commit {
            head.push_str(&format!(", last commit {d} day(s) ago"));
        }
        if !r.remote {
            head.push_str(", NO REMOTE: this is the only copy");
        } else if let Some(n) = r.unpushed.filter(|n| *n > 0) {
            head.push_str(&format!(", {n} commit(s) not pushed"));
        }
        line(head);

        line(format!(
            "\n1. Branches not merged into `{}`: {}",
            r.base,
            r.branches.len()
        ));
        for b in r.branches.iter().take(ROWS) {
            line(format!(
                "  {:<32} {:>4} commit(s) only here, lacks {:>4} from `{}`, {:>4} file(s) differ, last {}",
                b.name, b.ahead, b.behind, r.base, b.files, b.last_commit
            ));
            if let Some(why) = crate::hook::held(Path::new(&r.root), &b.name) {
                line(format!("      held on purpose: {why}"));
            }
        }
        more(r.branches.len()).map(&mut line);

        let ignored = r.loose.iter().filter(|l| l.kind == "ignored").count();
        line(format!(
            "\n2. Work Git does not hold: {} modified, {} deleted, {} untracked, {} ignored",
            r.modified, r.deleted, r.untracked, ignored
        ));
        for l in r.loose.iter().filter(|l| l.bytes >= 1024 * 1024).take(ROWS) {
            line(format!(
                "  {:>8}{} {:>7} file(s)  {:<9} {}",
                human(l.bytes),
                if l.capped { "+" } else { " " },
                l.files,
                l.kind,
                l.path
            ));
        }
        let big = r.loose.iter().filter(|l| l.bytes >= 1024 * 1024).count();
        more(big).map(&mut line);
        let total: u64 = r.loose.iter().map(|l| l.bytes).sum();
        if total > 0 {
            line(format!("  total outside Git: {}", human(total)));
        }
    } else {
        line("plain folder (not a Git repository): branches, uncommitted work and worktrees do not apply".to_string());
    }
    line(format!(
        "\n3. Variants told apart only by name: {} group(s) here, {} folder(s) next to the project",
        r.variants.len(),
        r.siblings.len()
    ));
    for f in r.variants.iter().take(ROWS) {
        line(format!(
            "  {} x{}: {}",
            f.stem,
            f.members.len(),
            f.members.join(", ")
        ));
    }
    more(r.variants.len()).map(&mut line);
    if !r.siblings.is_empty() {
        line(format!("  next to it: {}", r.siblings.join(", ")));
    }

    if r.git {
        line(format!("\n4. Worktrees elsewhere: {}", r.worktrees.len()));
        for w in r.worktrees.iter().take(ROWS) {
            let mut note = Vec::new();
            if w.missing {
                note.push("folder is gone".to_string());
            } else if w.changes > 0 {
                note.push(format!("{} uncommitted change(s)", w.changes));
            }
            if w.volatile {
                note.push("in a temporary/cache folder".to_string());
            }
            line(format!("  {} [{}] {}", w.path, w.branch, note.join(", ")));
        }
        more(r.worktrees.len()).map(&mut line);
    }
    line(String::new());
    s.push_str(&format!("5. {}", crate::tidy::render(&r.chains, &r.layout)));
    if !r.nested.is_empty() {
        s.push_str(&format!(
            "\n6. Repositories inside this one: {} (not tracked here, so nothing records which commit goes with which)\n",
            r.nested.len()
        ));
        for n in &r.nested {
            let mut note = format!("on `{}` at {}", n.current, n.head);
            if n.changes > 0 {
                note.push_str(&format!(", {} uncommitted change(s)", n.changes));
            }
            if let Some(u) = n.unpushed.filter(|u| *u > 0) {
                note.push_str(&format!(", {u} commit(s) not pushed"));
            }
            s.push_str(&format!(
                "  {}: {note}; {} branch(es) not merged into `{}`\n",
                n.path,
                n.branches.len(),
                n.base
            ));
            for b in n.branches.iter().take(ROWS) {
                let twin = r.branches.iter().any(|x| x.name == b.name);
                s.push_str(&format!(
                    "    {:<30} {:>4} commit(s) only here, lacks {:>4}{}\n",
                    b.name,
                    b.ahead,
                    b.behind,
                    if twin {
                        "  <- same name as a branch of this project: they belong together"
                    } else {
                        ""
                    }
                ));
            }
        }
    }
    s
}

/// Runs the survey and prints it. Read-only; always succeeds when the folder is a repository.
pub fn run(args: &DriftArgs, workspace: &Path) -> Result<bool> {
    let report = survey(workspace, args)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("manta-drift-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn sh(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn args() -> DriftArgs {
        DriftArgs {
            json: false,
            base: None,
            no_sizes: false,
            no_docs: false,
        }
    }

    #[test]
    fn stems_drop_version_markers() {
        assert_eq!(
            variant_stem("build_moq_unique_low_v31b"),
            ("build_moq_unique_low".into(), true)
        );
        assert_eq!(variant_stem("fix_quic2.py"), ("fix_quic.py".into(), true));
        assert_eq!(variant_stem("fix_quic.py"), ("fix_quic.py".into(), false));
        assert_eq!(
            variant_stem("ts-ai-spc-submit-fix1207"),
            ("ts_ai_spc_submit".into(), true)
        );
        assert_eq!(
            variant_stem("목록_v17_261229.xlsx"),
            ("목록.xlsx".into(), true)
        );
        assert_eq!(variant_stem("tests"), ("tests".into(), false));
        assert_eq!(variant_stem("src"), ("src".into(), false));
    }

    #[test]
    fn families_need_a_marker_or_a_shared_dotted_prefix() {
        let names = strs(&[
            "build_v13",
            "build_v14",
            "fix_quic.py",
            "fix_quic2.py",
            "fix_quic3.py",
            "src",
            "docs",
            "sdkconfig",
            "sdkconfig.old",
            "sdkconfig.prod",
            "README.md",
            "README.ko.md",
        ]);
        let f = variant_families(&names);
        let stems: Vec<&str> = f.iter().map(|x| x.stem.as_str()).collect();
        assert_eq!(stems, ["fix_quic.py", "sdkconfig", "build"]);
        assert_eq!(f[0].members.len(), 3);
    }

    #[test]
    fn sibling_copies_match_on_whole_name_parts() {
        assert!(is_sibling_copy("ai-spc", "ts-ai-spc-submit-fix1207"));
        assert!(is_sibling_copy("ai-spc", "aispc-backups"));
        assert!(is_sibling_copy("farm_vu", "farmvu-kpi"));
        assert!(is_sibling_copy("aiot_quic_baseline", "aiot_quic_improved"));
        assert!(is_sibling_copy("tori", "tori-new"));
        assert!(!is_sibling_copy("tori", "history"));
        assert!(!is_sibling_copy("ai-spc", "ai_science"));
        assert!(!is_sibling_copy("ms", "lms"));
    }

    #[test]
    fn status_entries_skip_the_old_name_of_a_rename() {
        let e = status_entries(" M a.rs\0R  new.rs\0old.rs\0?? dir/\0!! target/\0");
        assert_eq!(
            e,
            vec![
                ("M".to_string(), "a.rs".to_string()),
                ("R".to_string(), "new.rs".to_string()),
                ("??".to_string(), "dir/".to_string()),
                ("!!".to_string(), "target/".to_string()),
            ]
        );
    }

    #[test]
    fn survey_finds_all_four_kinds_of_drift() {
        let t = temp("survey");
        let repo = t.0.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "x\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "out/\nui/\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "first"]);
        // a branch that was never merged, and a main line that moved on
        sh(&repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.join("b.txt"), "feature\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "feature work"]);
        sh(&repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("c.txt"), "main\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "main work"]);
        // work Git does not hold
        std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::create_dir_all(repo.join("out")).unwrap();
        std::fs::write(repo.join("out/big.bin"), vec![7u8; 2 * 1024 * 1024]).unwrap();
        std::fs::write(repo.join("fix2.py"), "").unwrap();
        // name-only variants, inside and next to the project
        std::fs::create_dir_all(repo.join("build_v1")).unwrap();
        std::fs::create_dir_all(repo.join("build_v2")).unwrap();
        std::fs::create_dir_all(t.0.join("proj-backup")).unwrap();
        std::fs::create_dir_all(t.0.join("unrelated")).unwrap();
        // a worktree elsewhere
        let wt = t.0.join("wt");
        sh(
            &repo,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "feature"],
        );
        std::fs::write(wt.join("b.txt"), "dirty\n").unwrap();

        // a separately versioned repository inside, ignored by the outer one, with its own split
        let inner = repo.join("ui");
        std::fs::create_dir_all(&inner).unwrap();
        sh(&inner, &["init", "-q", "-b", "main"]);
        std::fs::write(inner.join("x"), "1").unwrap();
        sh(&inner, &["add", "."]);
        sh(&inner, &["commit", "-q", "-m", "ui"]);
        sh(&inner, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(inner.join("y"), "2").unwrap();
        sh(&inner, &["add", "."]);
        sh(&inner, &["commit", "-q", "-m", "ui feature"]);
        sh(&inner, &["checkout", "-q", "main"]);

        let r = survey(&repo, &args()).unwrap();
        assert_eq!(r.base, "main");
        assert!(!r.remote);
        assert_eq!(r.branches.len(), 1);
        assert_eq!(
            (
                r.branches[0].ahead,
                r.branches[0].behind,
                r.branches[0].files
            ),
            (1, 1, 1)
        );
        assert_eq!((r.modified, r.deleted), (1, 1));
        let out = r.loose.iter().find(|l| l.path == "out/").unwrap();
        assert_eq!((out.kind.as_str(), out.files), ("ignored", 1));
        assert!(out.bytes >= 2 * 1024 * 1024);
        assert!(
            r.variants
                .iter()
                .any(|f| f.stem == "build" && f.members.len() == 2)
        );
        assert_eq!(r.siblings, strs(&["proj-backup"]));
        assert_eq!(r.nested.len(), 1);
        assert_eq!(
            (r.nested[0].path.as_str(), r.nested[0].branches.len()),
            ("ui", 1)
        );
        assert!(render(&r).contains("same name as a branch of this project"));
        assert_eq!(r.worktrees.len(), 1);
        assert_eq!(
            (r.worktrees[0].branch.as_str(), r.worktrees[0].changes),
            ("feature", 1)
        );
        let text = render(&r);
        assert!(text.contains("NO REMOTE"));
        assert!(text.contains("1 commit(s) only here"));
    }
}
