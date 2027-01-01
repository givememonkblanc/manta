//! `pado tidy` — put superseded versions away, in any folder.
//!
//! Agents told not to overwrite a document write a new file each time: `목록_v01`, `_v02` …
//! `_v17`, all left side by side where the person works. Nobody wrote a rule saying where files
//! go, so each session decides for itself. This module does two things without being told the
//! rules:
//!
//! - it finds **version chains** (files in one folder that differ only by a version marker),
//!   names the current one and proposes moving the rest into the archive folder next to them;
//! - it reads the **layout** the folder already has (siblings named `2024`, `2025`, `2026`, or
//!   `01. 계획`, `02. 집행`) and lists what does not follow it.
//!
//! `pado tidy` only prints the plan. `--apply` moves files — it never deletes or overwrites —
//! and writes a log so `--undo` can put everything back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::docs::DocsStore;

/// Folders that hold dependencies, builds or caches: never scanned for documents.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".manta-work",
    "node_modules",
    "target",
    "__pycache__",
    "dist",
    "vendor",
    "managed_components",
    "site-packages",
    ".cache",
    ".venv",
    "venv",
];
/// Names already used for "older versions go here".
const ARCHIVE_NAMES: &[&str] = &[
    "_이전버전",
    "이전버전",
    "_이전 버전",
    "_old",
    "old",
    "_archive",
    "archive",
    "_backup",
    "backup",
    "_bak",
];
const OLD_WORDS: &[&str] = &[
    "old",
    "bak",
    "backup",
    "copy",
    "orig",
    "이전",
    "이전버전",
    "사본",
    "복사본",
];
const NEW_WORDS: &[&str] = &[
    "final",
    "최종",
    "수정",
    "수정본",
    "완성",
    "제출",
    "제출본",
    "fix",
    "rev",
];
const WALK_LIMIT: usize = 300_000;
const ROWS: usize = 8;

#[derive(clap::Args, Debug, Clone)]
pub struct TidyArgs {
    /// Move the superseded versions into the archive folder (default: only show the plan)
    #[arg(long)]
    pub apply: bool,
    /// Put back what the last `--apply` in this folder moved
    #[arg(long, conflicts_with = "apply")]
    pub undo: bool,
    /// Name of the archive folder (default: the one already used here, else `_이전버전`)
    #[arg(long)]
    pub archive: Option<String>,
    /// Also move the chains whose current version could not be told from the names
    #[arg(long)]
    pub all: bool,
    /// Print the plan as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Chain {
    /// Folder holding the versions, relative to the root (`` for the root itself).
    pub dir: String,
    pub stem: String,
    pub current: String,
    pub older: Vec<String>,
    pub older_bytes: u64,
    /// Set when the names do not say which file is newer (`…_최종_수정` beside `…_v03_261210`):
    /// the other candidate. The current one was then picked by modification time, and the
    /// chain is left alone unless asked for.
    pub uncertain: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Layout {
    pub dir: String,
    /// The naming shape most sibling folders share, e.g. `YYYY` or `NN. name`.
    pub pattern: String,
    pub following: usize,
    pub strays: Vec<String>,
    pub loose_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    pub to: String,
}

/// `canonicalize` on Windows returns `\\\\?\\C:\\…`; show and store the ordinary form.
pub fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path,
    }
}

/// Version marker carried by a name token, if any: (class, number). Class 0 marks an older copy,
/// 1 a numbered version or date, 2 a "final"-type word.
fn marker(token: &str) -> Option<(u8, u64)> {
    let t = token.to_lowercase();
    if OLD_WORDS.contains(&t.as_str()) {
        return Some((0, 0));
    }
    if NEW_WORDS.contains(&t.as_str()) {
        return Some((2, 0));
    }
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if digits(&t) && (t.len() == 6 || t.len() == 8) {
        return Some((1, 0)); // a date: orders through `date`, not through the version number
    }
    for prefix in ["v", "ver", "rev", "r"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let num = rest.trim_end_matches(|c: char| c.is_ascii_lowercase());
            let tail = &rest[num.len()..];
            if digits(num) && num.len() <= 3 && tail.len() <= 1 {
                let sub = tail
                    .bytes()
                    .next()
                    .map(|b| (b - b'a' + 1) as u64)
                    .unwrap_or(0);
                return Some((1, num.parse::<u64>().unwrap_or(0) * 100 + sub));
            }
        }
    }
    None
}

/// What a file name says about its place in a chain.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    class: u8,
    version: u64,
    date: u64,
    mtime: u64,
}

/// `목록_v17_261229.xlsx` → (`목록.xlsx`, rank, true). The flag says a marker was found.
fn parse(name: &str, mtime: u64) -> (String, Rank, bool) {
    // `deck.html.bak` is an older copy of `deck.html`.
    let lower = name.to_lowercase();
    let (name, aside) = [".bak", ".orig", ".old", ".backup"]
        .iter()
        .find(|x| lower.ends_with(**x) && name.len() > x.len())
        .map(|x| (&name[..name.len() - x.len()], true))
        .unwrap_or((name, false));
    let (body, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 6 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut tokens: Vec<&str> = body
        .split(['_', '-', ' ', '(', ')', '[', ']'])
        .filter(|t| !t.is_empty())
        .collect();
    let mut rank = Rank {
        class: if aside { 0 } else { 1 },
        version: 0,
        date: 0,
        mtime,
    };
    let mut found = aside;
    while tokens.len() > 1 {
        let last = tokens[tokens.len() - 1];
        let Some((class, version)) = marker(last) else {
            break;
        };
        found = true;
        if last.chars().all(|c| c.is_ascii_digit()) {
            rank.date = rank.date.max(last.parse().unwrap_or(0));
        } else if class == 1 {
            rank.version = rank.version.max(version);
        } else if class == 0 {
            rank.class = 0;
        } else if rank.class != 0 {
            rank.class = 2;
        }
        tokens.pop();
    }
    (
        format!("{}{}", tokens.join(" ").to_lowercase(), ext.to_lowercase()),
        rank,
        found,
    )
}

fn is_archive(name: &str) -> bool {
    ARCHIVE_NAMES.contains(&name.to_lowercase().as_str())
}

fn skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || name.starts_with(".venv") || name.starts_with("build")
}

struct Entry {
    name: String,
    bytes: u64,
    mtime: u64,
}

/// Files per folder below `root`, leaving out dependency, build and archive folders.
fn walk(root: &Path) -> BTreeMap<PathBuf, Vec<Entry>> {
    let mut out: BTreeMap<PathBuf, Vec<Entry>> = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(meta) = e.metadata() else { continue };
            if e.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if meta.is_dir() {
                if !skip_dir(&name) && !is_archive(&name) {
                    stack.push(e.path());
                }
            } else {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.entry(dir.clone()).or_default().push(Entry {
                    name,
                    bytes: meta.len(),
                    mtime,
                });
                seen += 1;
                if seen >= WALK_LIMIT {
                    return out;
                }
            }
        }
    }
    out
}

/// Every group of files in one folder that differ only by a version marker.
pub fn chains(root: &Path) -> Vec<Chain> {
    let mut out = Vec::new();
    for (dir, files) in walk(root) {
        let mut groups: BTreeMap<String, Vec<(Rank, &Entry, bool)>> = BTreeMap::new();
        for f in &files {
            if f.name.starts_with('.') || f.name.starts_with("~$") {
                continue;
            }
            let (stem, rank, found) = parse(&f.name, f.mtime);
            groups.entry(stem).or_default().push((rank, f, found));
        }
        for (stem, mut members) in groups {
            if members.len() < 2 || !members.iter().any(|m| m.2) {
                continue;
            }
            members.sort_by(|a, b| a.0.cmp(&b.0));
            // A word like `최종` and a version number are two different scales. When the file the
            // words put on top is not also the highest number, the name cannot settle it.
            let top = members.len() - 1;
            let numbered = (0..members.len())
                .filter(|i| members[*i].0.class >= 1)
                .max_by_key(|i| (members[*i].0.version, members[*i].0.date));
            let mut uncertain = None;
            if let Some(n) = numbered
                && n != top
                && (members[n].0.version, members[n].0.date)
                    > (members[top].0.version, members[top].0.date)
            {
                uncertain = Some(members[n].1.name.clone());
                if members[n].0.mtime > members[top].0.mtime {
                    uncertain = Some(members[top].1.name.clone());
                    let newer = members.remove(n);
                    members.push(newer);
                }
            }
            let current = members.pop().map(|m| m.1.name.clone()).unwrap_or_default();
            out.push(Chain {
                dir: dir
                    .strip_prefix(root)
                    .unwrap_or(&dir)
                    .to_string_lossy()
                    .to_string(),
                stem,
                current,
                older_bytes: members.iter().map(|m| m.1.bytes).sum(),
                older: members.iter().map(|m| m.1.name.clone()).collect(),
                uncertain,
            });
        }
    }
    out.sort_by(|a, b| {
        b.older
            .len()
            .cmp(&a.older.len())
            .then(a.dir.cmp(&b.dir))
            .then(a.stem.cmp(&b.stem))
    });
    out
}

/// The naming shape of a folder: `YYYY`, `YYYYMM_…`, `YYMMDD_…`, `NN. name`, `NN_name`.
fn shape(name: &str) -> Option<&'static str> {
    let lead = name.chars().take_while(|c| c.is_ascii_digit()).count();
    let rest = &name[lead..];
    match (lead, rest) {
        (4, "") if name.starts_with("19") || name.starts_with("20") => Some("YYYY"),
        (6, r) if r.starts_with('_') && name.starts_with("20") => Some("YYYYMM_name"),
        (6, r) if r.starts_with('_') => Some("YYMMDD_name"),
        (8, r) if r.starts_with('_') => Some("YYYYMMDD_name"),
        (1..=3, r) if r.starts_with(". ") || r.starts_with('.') && r.len() > 1 => Some("NN. name"),
        (1..=3, r) if r.starts_with('_') || r.starts_with('-') => Some("NN_name"),
        _ => None,
    }
}

/// Folders whose children mostly share one naming shape, with the children that do not.
pub fn layouts(root: &Path, max_depth: usize) -> Vec<Layout> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let (mut dirs, mut files) = (Vec::new(), 0usize);
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if e.path().is_dir() {
                if !skip_dir(&name) && !is_archive(&name) && !name.starts_with('.') {
                    dirs.push(name);
                }
            } else if !name.starts_with('.') && !name.starts_with("~$") && name != "desktop.ini" {
                files += 1;
            }
        }
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for d in &dirs {
            if let Some(s) = shape(d) {
                *count.entry(s).or_default() += 1;
            }
        }
        if let Some((pattern, n)) = count.into_iter().max_by_key(|(_, n)| *n) {
            // A convention is visible once three siblings share it and they are not a small minority.
            if n >= 3 && n * 3 >= dirs.len() {
                let mut strays: Vec<String> = dirs
                    .iter()
                    .filter(|d| shape(d) != Some(pattern))
                    .cloned()
                    .collect();
                strays.sort();
                if !strays.is_empty() || files > 0 {
                    out.push(Layout {
                        dir: dir
                            .strip_prefix(root)
                            .unwrap_or(&dir)
                            .to_string_lossy()
                            .to_string(),
                        pattern: pattern.to_string(),
                        following: n,
                        strays,
                        loose_files: files,
                    });
                }
            }
        }
        if depth < max_depth {
            stack.extend(dirs.into_iter().map(|d| (dir.join(d), depth + 1)));
        }
    }
    out.sort_by(|a, b| {
        (b.strays.len() + b.loose_files)
            .cmp(&(a.strays.len() + a.loose_files))
            .then(a.dir.cmp(&b.dir))
    });
    out
}

/// The archive folder for versions in `dir`: the one asked for, else one that already exists in
/// that folder or in a folder above it (up to the root), else `_이전버전`.
fn archive_for(root: &Path, dir: &Path, asked: &Option<String>) -> String {
    if let Some(a) = asked {
        return a.clone();
    }
    let mut at = Some(dir);
    while let Some(d) = at {
        if let Ok(rd) = std::fs::read_dir(d) {
            let mut names: Vec<String> = rd
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| is_archive(n))
                .collect();
            names.sort_by_key(|n| ARCHIVE_NAMES.iter().position(|a| *a == n.to_lowercase()));
            if let Some(n) = names.into_iter().next() {
                return n;
            }
        }
        if d == root {
            break;
        }
        at = d.parent();
    }
    "_이전버전".to_string()
}

/// Files Git tracks under `root`, when it is a repository: those are versioned already and stay.
fn tracked(root: &Path) -> std::collections::HashSet<PathBuf> {
    std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split('\0')
                .filter(|s| !s.is_empty())
                .map(|s| root.join(s))
                .collect()
        })
        .unwrap_or_default()
}

/// The moves that would put every superseded version into the archive folder beside it.
pub fn plan(root: &Path, found: &[Chain], archive: &Option<String>, all: bool) -> Vec<Move> {
    let keep = tracked(root);
    let mut moves = Vec::new();
    for c in found.iter().filter(|c| all || c.uncertain.is_none()) {
        let dir = root.join(&c.dir);
        let name_of_archive = archive_for(root, &dir, archive);
        for name in &c.older {
            let from = dir.join(name);
            if keep.contains(&from) {
                continue;
            }
            let to = dir.join(&name_of_archive).join(name);
            moves.push(Move {
                from: from.to_string_lossy().to_string(),
                to: to.to_string_lossy().to_string(),
            });
        }
    }
    moves
}

fn log_dir(root: &Path) -> PathBuf {
    DocsStore::open().project_dir(root).join("tidy")
}

/// Moves each file unless something is already at the destination. Returns (done, skipped).
pub fn apply(moves: &[Move]) -> (Vec<Move>, Vec<Move>) {
    let (mut done, mut skipped) = (Vec::new(), Vec::new());
    for m in moves {
        let (from, to) = (Path::new(&m.from), Path::new(&m.to));
        let ok = !to.exists()
            && from.exists()
            && to
                .parent()
                .map(|p| std::fs::create_dir_all(p).is_ok())
                .unwrap_or(false)
            && std::fs::rename(from, to).is_ok();
        if ok {
            done.push(m.clone())
        } else {
            skipped.push(m.clone())
        }
    }
    (done, skipped)
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let (mut v, mut u) = (bytes as f64, 0);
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

/// The lines `pado drift` and `pado tidy` both print about versions and layout.
pub fn render(found: &[Chain], lay: &[Layout]) -> String {
    let mut s = String::new();
    let older: usize = found.iter().map(|c| c.older.len()).sum();
    let bytes: u64 = found.iter().map(|c| c.older_bytes).sum();
    s.push_str(&format!(
        "Version chains: {} document(s) kept in several versions, {} superseded file(s) still beside the current one ({})\n",
        found.len(),
        older,
        human(bytes)
    ));
    for c in found.iter().take(ROWS) {
        let dir = if c.dir.is_empty() { "." } else { &c.dir };
        s.push_str(&format!(
            "  x{:<3} {}{}\n",
            c.older.len() + 1,
            Path::new(dir).join(&c.current).display(),
            match &c.uncertain {
                Some(other) => format!("   ?? or is it `{other}`"),
                None => String::new(),
            }
        ));
    }
    if found.len() > ROWS {
        s.push_str(&format!("  ... and {} more\n", found.len() - ROWS));
    }
    let unsure = found.iter().filter(|c| c.uncertain.is_some()).count();
    if unsure > 0 {
        s.push_str(&format!(
            "  WARNING: {unsure} of these cannot be decided from the names (a word like `최종` beside a version number). The one modified last is shown as current. They are left alone unless you add `--all` — check them first.\n"
        ));
        for c in found
            .iter()
            .filter(|c| c.uncertain.is_some())
            .skip(ROWS.min(found.len()))
        {
            let dir = if c.dir.is_empty() { "." } else { &c.dir };
            s.push_str(&format!(
                "    {}   ?? or `{}`\n",
                Path::new(dir).join(&c.current).display(),
                c.uncertain.clone().unwrap_or_default()
            ));
        }
    }
    let strays: usize = lay.iter().map(|l| l.strays.len()).sum();
    let loose: usize = lay.iter().map(|l| l.loose_files).sum();
    s.push_str(&format!(
        "Layout: {} folder(s) organised by a naming pattern; {} subfolder(s) and {} loose file(s) do not follow it\n",
        lay.len(),
        strays,
        loose
    ));
    for l in lay.iter().take(ROWS) {
        let dir = if l.dir.is_empty() { "." } else { &l.dir };
        let mut names = l
            .strays
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if l.strays.len() > 5 {
            names.push_str(&format!(", +{}", l.strays.len() - 5));
        }
        s.push_str(&format!(
            "  {dir}: {} follow `{}`; {} loose file(s){}\n",
            l.following,
            l.pattern,
            l.loose_files,
            if names.is_empty() {
                String::new()
            } else {
                format!("; other: {names}")
            }
        ));
    }
    if lay.len() > ROWS {
        s.push_str(&format!("  ... and {} more\n", lay.len() - ROWS));
    }
    s
}

pub fn run(args: &TidyArgs, workspace: &Path) -> Result<bool> {
    let root = plain(
        workspace
            .canonicalize()
            .context("cannot open this folder")?,
    );
    let logs = log_dir(&root);
    if args.undo {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&logs)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "json"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        let Some(last) = files.pop() else {
            bail!("nothing to undo here")
        };
        let moves: Vec<Move> = serde_json::from_str(&std::fs::read_to_string(&last)?)?;
        let back: Vec<Move> = moves
            .iter()
            .rev()
            .map(|m| Move {
                from: m.to.clone(),
                to: m.from.clone(),
            })
            .collect();
        let (done, skipped) = apply(&back);
        // Archive folders that held nothing else were made by `--apply`; take them away again.
        for m in &done {
            if let Some(dir) = Path::new(&m.from).parent() {
                let _ = std::fs::remove_dir(dir);
            }
        }
        std::fs::rename(&last, last.with_extension("undone"))?;
        println!(
            "Put back {} file(s); {} could not be moved.",
            done.len(),
            skipped.len()
        );
        return Ok(skipped.is_empty());
    }
    let found = chains(&root);
    let moves = plan(&root, &found, &args.archive, args.all);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "root": root, "chains": found, "layout": layouts(&root, 4), "moves": moves,
            }))?
        );
        return Ok(true);
    }
    print!("{}", render(&found, &layouts(&root, 4)));
    if moves.is_empty() {
        println!("\nNothing to put away.");
        return Ok(true);
    }
    if !args.apply {
        println!(
            "\nPlan: move {} superseded file(s) into the archive folder beside each current one (`_이전버전/`, or the one already there). Nothing is deleted.\nRun `pado tidy --apply` to do it, `pado tidy --undo` to put them back.",
            moves.len()
        );
        return Ok(true);
    }
    let (done, skipped) = apply(&moves);
    if !done.is_empty() {
        std::fs::create_dir_all(&logs)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        std::fs::write(
            logs.join(format!("{stamp}.json")),
            serde_json::to_string_pretty(&done)?,
        )?;
        DocsStore::open().commit("tidy: moved superseded versions");
    }
    println!(
        "\nMoved {} file(s) into the archive folder beside each current one; {} left alone because something was already there. `pado tidy --undo` puts them back.",
        done.len(),
        skipped.len()
    );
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
        let dir = std::env::temp_dir().join(format!("manta-tidy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }
    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }

    #[test]
    fn names_are_ordered_by_version_then_date() {
        let r = |n: &str| parse(n, 0);
        assert_eq!(r("목록_v17_261229.xlsx").0, "목록.xlsx");
        assert!(r("목록_v17_261229.xlsx").1 > r("목록_v02_261228.xlsx").1);
        assert!(r("품의_v11_261223.hwpx").1 > r("품의.hwpx").1);
        assert!(r("보고서_최종.docx").1 > r("보고서_v3.docx").1);
        assert!(r("보고서.docx").1 > r("보고서_old.docx").1);
        assert_eq!(r("deck.html.bak").0, "deck.html");
        assert!(r("deck.html").1 > r("deck.html.bak").1 && r("deck.html.bak").2);
        assert!(r("build_v31b").1 > r("build_v31").1);
        assert!(!r("utf8.py").2 && !r("base64.py").2 && !r("page 2.md").2);
        assert_ne!(r("강조_v03_261229.png").0, r("부가세 강조_261228.png").0);
    }

    #[test]
    fn chains_plan_apply_and_undo() {
        let t = temp("chain");
        for n in [
            "목록_v01_261228.xlsx",
            "목록_v02_261228.xlsx",
            "목록_v17_261229.xlsx",
            "메모.txt",
        ] {
            touch(&t.0.join(n));
        }
        touch(&t.0.join("sub/계획서.hwpx"));
        touch(&t.0.join("sub/계획서_v02.hwpx"));
        touch(&t.0.join("node_modules/a_v1.js"));
        touch(&t.0.join("node_modules/a_v2.js"));
        let found = chains(&t.0);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].current.as_str(), found[0].older.len()),
            ("목록_v17_261229.xlsx", 2)
        );
        assert_eq!(
            (found[1].dir.as_str(), found[1].current.as_str()),
            ("sub", "계획서_v02.hwpx")
        );
        let moves = plan(&t.0, &found, &None, false);
        assert_eq!(moves.len(), 3);
        let (done, skipped) = apply(&moves);
        assert_eq!((done.len(), skipped.len()), (3, 0));
        assert!(t.0.join("_이전버전/목록_v01_261228.xlsx").exists());
        assert!(t.0.join("목록_v17_261229.xlsx").exists() && t.0.join("메모.txt").exists());
        assert!(t.0.join("sub/_이전버전/계획서.hwpx").exists());
        assert!(
            chains(&t.0).is_empty(),
            "archived files are not counted again"
        );
        let back: Vec<Move> = done
            .iter()
            .map(|m| Move {
                from: m.to.clone(),
                to: m.from.clone(),
            })
            .collect();
        assert_eq!(apply(&back).0.len(), 3);
        assert!(t.0.join("목록_v01_261228.xlsx").exists());
    }

    #[test]
    fn a_final_word_beside_a_higher_number_is_not_decided_by_the_name() {
        let t = temp("unsure");
        touch(&t.0.join("보고서_최종_수정.docx"));
        touch(&t.0.join("보고서_v03_261210.docx"));
        touch(&t.0.join("계획_v01.hwpx"));
        touch(&t.0.join("계획_v02_최종.hwpx"));
        let found = chains(&t.0);
        let report = found.iter().find(|c| c.stem.starts_with("보고서")).unwrap();
        assert!(report.uncertain.is_some(), "word vs number: flagged");
        let plan_ = found.iter().find(|c| c.stem.starts_with("계획")).unwrap();
        assert_eq!(
            (plan_.current.as_str(), &plan_.uncertain),
            ("계획_v02_최종.hwpx", &None)
        );
        assert_eq!(
            plan(&t.0, &found, &None, false).len(),
            1,
            "the uncertain chain is left alone"
        );
        assert_eq!(plan(&t.0, &found, &None, true).len(), 2);
        assert!(render(&found, &[]).contains("WARNING: 1 of these"));
    }

    #[test]
    fn apply_never_overwrites() {
        let t = temp("over");
        touch(&t.0.join("a_v1.txt"));
        touch(&t.0.join("a_v2.txt"));
        touch(&t.0.join("_old/a_v1.txt"));
        let moves = plan(&t.0, &chains(&t.0), &None, false);
        assert!(
            Path::new(&moves[0].to).ends_with("_old/a_v1.txt"),
            "reuses the archive folder already there"
        );
        let (done, skipped) = apply(&moves);
        assert_eq!((done.len(), skipped.len()), (0, 1));
        assert!(t.0.join("a_v1.txt").exists());
    }

    #[test]
    fn layout_is_read_from_what_is_there() {
        let t = temp("layout");
        for d in [
            "2022",
            "2023",
            "2024",
            "2025",
            "2026",
            "연구수당",
            "업무 태스크",
            "_이전버전",
        ] {
            std::fs::create_dir_all(t.0.join(d)).unwrap();
        }
        touch(&t.0.join("목록_v01.xlsx"));
        for d in ["01. 계획", "02. 집행", "16. GS인증", "사업비 자료"] {
            std::fs::create_dir_all(t.0.join("2026").join(d)).unwrap();
        }
        let l = layouts(&t.0, 3);
        let top = l.iter().find(|x| x.dir.is_empty()).unwrap();
        assert_eq!(
            (top.pattern.as_str(), top.following, top.loose_files),
            ("YYYY", 5, 1)
        );
        assert_eq!(
            top.strays,
            vec!["업무 태스크".to_string(), "연구수당".to_string()]
        );
        let y = l.iter().find(|x| x.dir == "2026").unwrap();
        assert_eq!(
            (y.pattern.as_str(), y.strays.clone()),
            ("NN. name", vec!["사업비 자료".to_string()])
        );
    }
}
