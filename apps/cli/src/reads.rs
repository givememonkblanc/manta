//! Read sets — what a session relied on, checked when its work is handed back.
//!
//! Two sessions can change different files and still break each other: one reads `tax.py` and
//! writes `cart.py` to fit the rate it found; the other changes the rate. No file was written
//! twice, Git merges cleanly, and the result is wrong. A database calls this a stale read and
//! validates the read set at commit; a submission is treated the same way here.
//!
//! - The **read set** is recorded as the session works: each file it read, with the version of
//!   the main line that file's content came from. The **write set** is what the branch changed.
//! - At `pado submit` every file read but not written is compared with the main line now. A file
//!   that changed is graded, because refusing on every change would stall large projects:
//!   comments and whitespace are ignored; documents and changes to code the submission does not
//!   use are noted; a changed definition that the submission's own files use must be looked at
//!   again. Reading the file again is that look — it refreshes the record.
//! - When a submission is accepted, the sessions that had read the files it changed are told at
//!   once, not when they try to submit.
//!
//! Definitions are found by their shape, line by line. `changed_symbols` is the one place to
//! replace with a real parser when function-level precision is wanted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::docs::DocsStore;

/// How much a changed file that was read matters to the submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Level {
    /// A definition changed that the submission's own files use: look again before handing in.
    Must,
    /// Changed, but nothing the submission uses could be tied to the change.
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub file: String,
    pub level: Level,
    /// Definitions in `file` that changed.
    pub symbols: Vec<String>,
    /// Files of the submission that use one of them.
    pub used_in: Vec<String>,
    /// The other direction: the submission changed these definitions, and `file` — new on the
    /// main line since — uses them.
    pub reverse: bool,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

fn slug(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn base_branch(root: &Path) -> Option<String> {
    ["main", "master", "trunk", "develop"]
        .into_iter()
        .find(|n| {
            git(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{n}"),
                ],
            )
            .is_some()
        })
        .map(str::to_string)
}

fn dir_for(root: &Path) -> PathBuf {
    DocsStore::open().project_dir(root).join("reads")
}

fn file_for(root: &Path, session: &str) -> PathBuf {
    dir_for(root).join(format!("{}.tsv", slug(session)))
}

/// Notes that `session`, working in the checkout at `root`, read `files`. Each is stored with
/// the main-line commit its content corresponds to (the checkout's merge base with the main
/// line), so that "has it changed since?" can be answered later.
/// `PADO_NO_READS` switches the read-set machinery off entirely — the control arm of a measurement.
fn off() -> bool {
    std::env::var_os("PADO_NO_READS").is_some()
}

pub fn record(root: &Path, session: &str, files: &[PathBuf]) {
    if off() || session.is_empty() || files.is_empty() {
        return;
    }
    let Some(base) = base_branch(root) else {
        return;
    };
    let Some(version) = git(root, &["merge-base", "HEAD", &base]).map(|s| s.trim().to_string())
    else {
        return;
    };
    let path = file_for(root, session);
    let fresh = !path.exists();
    let _ = std::fs::create_dir_all(dir_for(root));
    let mut text = String::new();
    if fresh {
        text.push_str(&format!("#root\t{}\n", root.display()));
    }
    for f in files {
        let Ok(rel) = f.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // Only files Git knows: generated and ignored files are nobody's dependency to track.
        if git(root, &["ls-files", "--error-unmatch", "--", &rel]).is_none() {
            continue;
        }
        text.push_str(&format!("{rel}\t{version}\n"));
    }
    if !text.is_empty() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

/// (root of the checkout, file → version last read) for one recorded session.
fn load(path: &Path) -> Option<(String, BTreeMap<String, String>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut root = String::new();
    let mut set = BTreeMap::new();
    for line in text.lines() {
        let Some((a, b)) = line.split_once('\t') else {
            continue;
        };
        if a == "#root" {
            root = b.to_string();
        } else {
            set.insert(a.to_string(), b.to_string());
        }
    }
    Some((root, set))
}

/// The read set of every session that worked in the checkout at `root`.
pub fn read_set(root: &Path) -> BTreeMap<String, String> {
    let me = root.to_string_lossy().to_string();
    let mut all = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(dir_for(root)) {
        for e in rd.flatten() {
            if let Some((r, set)) = load(&e.path())
                && r == me
            {
                all.extend(set);
            }
        }
    }
    all
}

fn is_doc(rel: &str) -> bool {
    [".md", ".txt", ".rst", ".adoc"]
        .iter()
        .any(|x| rel.to_lowercase().ends_with(x))
}

/// Lines that carry meaning: no blank lines, no comments, no leading or trailing space.
fn significant(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !["#", "//", "/*", "*", "--", ";"]
                    .iter()
                    .any(|c| l.starts_with(c))
        })
        .map(str::to_string)
        .collect()
}

/// The name a line defines, if it is a definition: a function, a type, a constant, a top-level
/// assignment. Recognised by shape across the usual languages.
fn defined(line: &str) -> Option<String> {
    let t = line.trim_start();
    let indent = line.len() - t.len();
    let mut rest = t;
    for skip in [
        "pub(crate) ",
        "pub ",
        "export default ",
        "export ",
        "async ",
        "static ",
        "public ",
        "private ",
        "protected ",
        "final ",
    ] {
        if let Some(r) = rest.strip_prefix(skip) {
            rest = r;
        }
    }
    let ident = |s: &str| -> Option<String> {
        let name: String = s
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        (name.len() >= 2 && !name.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .then_some(name)
    };
    for kw in [
        "def ",
        "class ",
        "fn ",
        "func ",
        "function ",
        "struct ",
        "enum ",
        "trait ",
        "interface ",
        "type ",
        "const ",
        "let ",
        "var ",
        "val ",
    ] {
        if let Some(r) = rest.strip_prefix(kw) {
            return ident(r.trim_start().trim_start_matches("mut "));
        }
    }
    // `NAME = value` or `NAME: type = value` at the top level
    if indent == 0 {
        let name = ident(rest)?;
        let after = rest[name.len()..].trim_start();
        if (after.starts_with('=') && !after.starts_with("==")) || after.starts_with(':') {
            return Some(name);
        }
    }
    None
}

/// The definitions of `new` (and of `old`, for removed ones) that a change touched: a line that
/// is not in the other version belongs to the nearest definition above it.
pub fn changed_symbols(old: &str, new: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for (this, other) in [(new, old), (old, new)] {
        let theirs: BTreeSet<&str> = other.lines().map(str::trim).collect();
        let mut current: Option<String> = None;
        for line in this.lines() {
            if let Some(name) = defined(line) {
                // a nested definition (a local variable) does not replace the enclosing one
                if line.starts_with(|c: char| !c.is_whitespace()) || current.is_none() {
                    current = Some(name.clone());
                }
                if !theirs.contains(line.trim()) {
                    out.insert(name);
                }
            }
            let t = line.trim();
            if !t.is_empty()
                && !theirs.contains(t)
                && let Some(c) = &current
            {
                out.insert(c.clone());
            }
        }
    }
    out.into_iter().collect()
}

fn uses(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    text.match_indices(name).any(|(i, _)| {
        let before = i == 0 || !word(bytes[i - 1]);
        let after = i + name.len() >= bytes.len() || !word(bytes[i + name.len()]);
        before && after
    })
}

/// Grades one read file that changed on the main line, given the texts of the files the
/// submission wrote.
pub fn grade(rel: &str, old: &str, new: &str, written: &[(String, String)]) -> Option<Stale> {
    if significant(old) == significant(new) {
        return None;
    }
    if is_doc(rel) {
        return Some(Stale {
            file: rel.to_string(),
            level: Level::Note,
            symbols: Vec::new(),
            used_in: Vec::new(),
            reverse: false,
        });
    }
    let symbols = changed_symbols(old, new);
    let hit: Vec<String> = symbols
        .iter()
        .filter(|s| written.iter().any(|(_, text)| uses(text, s)))
        .cloned()
        .collect();
    let used_in: Vec<String> = written
        .iter()
        .filter(|(_, text)| hit.iter().any(|s| uses(text, s)))
        .map(|(f, _)| f.clone())
        .collect();
    Some(Stale {
        file: rel.to_string(),
        level: if used_in.is_empty() {
            Level::Note
        } else {
            Level::Must
        },
        symbols: if hit.is_empty() { symbols } else { hit },
        used_in,
        reverse: false,
    })
}

/// Checks the read set of the checkout at `root` against the main line `base` as it is now.
pub fn validate(root: &Path, base: &str) -> Vec<Stale> {
    let reads = read_set(root);
    if reads.is_empty() {
        return Vec::new();
    }
    let Some(tip) = git(root, &["rev-parse", base]).map(|s| s.trim().to_string()) else {
        return Vec::new();
    };
    let fork = git(root, &["merge-base", "HEAD", base])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let written: Vec<(String, String)> =
        git(root, &["diff", "--name-only", &format!("{fork}..HEAD")])
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|f| {
                (
                    f.to_string(),
                    git(root, &["show", &format!("HEAD:{f}")]).unwrap_or_default(),
                )
            })
            .collect();
    let mut out = Vec::new();
    for (rel, version) in &reads {
        if written.iter().any(|(f, _)| f == rel) || *version == tip {
            continue; // a written file is Git's to merge; an unchanged version is current
        }
        let show = |rev: &str| git(root, &["show", &format!("{rev}:{rel}")]).unwrap_or_default();
        let (old, new) = (show(version), show(&tip));
        if old == new {
            continue;
        }
        if let Some(s) = grade(rel, &old, &new, &written) {
            out.push(s);
        }
    }
    // The other direction: a definition this submission changed may by now be used by code
    // that reached the main line after this work began — code its author never saw change.
    for (w, text) in &written {
        let since = reads.get(w).cloned().unwrap_or_else(|| fork.clone());
        let before = git(root, &["show", &format!("{since}:{w}")]).unwrap_or_default();
        let symbols = changed_symbols(&before, text);
        if symbols.is_empty() || since == tip {
            continue;
        }
        let arrived =
            git(root, &["diff", "--name-only", &format!("{since}..{tip}")]).unwrap_or_default();
        for g in arrived
            .lines()
            .filter(|g| !g.is_empty() && !written.iter().any(|(f, _)| f == g) && !is_doc(g))
        {
            if reads.get(g) == Some(&tip) {
                continue; // read at the current version: looked at
            }
            let theirs = git(root, &["show", &format!("{tip}:{g}")]).unwrap_or_default();
            let was = git(root, &["show", &format!("{since}:{g}")]).unwrap_or_default();
            // only uses that are new since this work began
            let hit: Vec<String> = symbols
                .iter()
                .filter(|s| uses(&theirs, s) && !uses(&was, s))
                .cloned()
                .collect();
            if !hit.is_empty() {
                out.push(Stale {
                    file: g.to_string(),
                    level: Level::Must,
                    symbols: hit,
                    used_in: vec![w.clone()],
                    reverse: true,
                });
            }
        }
    }
    out
}

/// Appends one line to the project's record of read-set events (for measuring how often the
/// check fires): time, kind, branch, file, symbols.
pub fn log(root: &Path, kind: &str, branch: &str, file: &str, symbols: &[String]) {
    let path = DocsStore::open().project_dir(root).join("reads.log");
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{t}\t{kind}\t{branch}\t{file}\t{}", symbols.join(","));
    }
}

fn notices_file(root: &Path, session: &str) -> PathBuf {
    DocsStore::open()
        .project_dir(root)
        .join("notices")
        .join(format!("{}.txt", slug(session)))
}

/// After a submission changed `files` on the main line: every other session of the project that
/// had read one of them gets a notice. Returns (session, checkout root, message) for each, so the
/// caller can also deliver it to a session it holds.
pub fn notify(
    main_root: &Path,
    from_root: &Path,
    files: &[String],
    what: &str,
) -> Vec<(String, String, String)> {
    let mut told = Vec::new();
    if off() {
        return told;
    }
    // The sessions that worked in the submitting checkout need no telling: it is their own change.
    let own: Vec<String> = std::fs::read_dir(dir_for(main_root))
        .map(|rd| {
            rd.flatten()
                .filter(|e| load(&e.path()).is_some_and(|(r, _)| r == from_root.to_string_lossy()))
                .filter_map(|e| {
                    e.path()
                        .file_stem()
                        .map(|n| n.to_string_lossy().to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let Ok(rd) = std::fs::read_dir(dir_for(main_root)) else {
        return told;
    };
    let from = from_root.to_string_lossy().to_string();
    for e in rd.flatten() {
        let Some((root, set)) = load(&e.path()) else {
            continue;
        };
        // only sessions still around: their checkout exists and they read something lately
        let recent = e
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|d| d.as_secs() < 6 * 3600);
        if root == from || !recent || !Path::new(&root).is_dir() {
            continue;
        }
        // Graded like a submission: a document, a comment or spacing is not worth an
        // interruption — only code whose meaning changed since this session read it.
        let hit: Vec<&String> = files
            .iter()
            .filter(|f| {
                set.get(*f).is_some_and(|version| {
                    if is_doc(f) {
                        return false;
                    }
                    let show = |rev: &str| {
                        git(main_root, &["show", &format!("{rev}:{f}")]).unwrap_or_default()
                    };
                    significant(&show(version)) != significant(&show("HEAD"))
                })
            })
            .collect();
        if hit.is_empty() {
            continue;
        }
        let session_probe = e
            .path()
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if own.contains(&session_probe) {
            continue;
        }
        let session = e
            .path()
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let msg = format!(
            "pado: the main line just changed {} — file(s) you read for your current work ({what}). Read them again now and check that what you are doing still holds; your submission will be checked against them.",
            hit.iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let path = notices_file(main_root, &session);
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{msg}");
        }
        log(
            main_root,
            "notice",
            what,
            &hit.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(","),
            &[],
        );
        told.push((session, root, msg));
    }
    told
}

/// Notices waiting for `session`, removed as they are taken.
pub fn take_notices(root: &Path, session: &str) -> Option<String> {
    if session.is_empty() {
        return None;
    }
    let path = notices_file(root, session);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_are_found_by_shape() {
        for (line, name) in [
            ("def shipping(total):", "shipping"),
            ("VAT = 0.10", "VAT"),
            ("pub fn merge_task(a: &Task) -> Task {", "merge_task"),
            ("export const LIMIT = 5", "LIMIT"),
            ("class Cart:", "Cart"),
            ("async function load() {", "load"),
            ("MAX_ITEMS: int = 3", "MAX_ITEMS"),
        ] {
            assert_eq!(defined(line).as_deref(), Some(name), "{line}");
        }
        for line in [
            "    return total * 2",
            "if x == 1:",
            "print(VAT)",
            "x == y",
            "# VAT = 3",
        ] {
            assert_eq!(defined(line), None, "{line}");
        }
    }

    #[test]
    fn a_change_is_tied_to_the_definition_it_sits_in() {
        let old =
            "VAT = 0.10\n\n\ndef rate():\n    return VAT\n\n\ndef label():\n    return 'tax'\n";
        assert_eq!(changed_symbols(old, &old.replace("0.10", "0.11")), ["VAT"]);
        assert_eq!(
            changed_symbols(old, &old.replace("'tax'", "'vat'")),
            ["label"]
        );
        assert_eq!(
            changed_symbols(old, &old.replace("def rate", "def rate_of")),
            ["rate", "rate_of"]
        );
    }

    #[test]
    fn changes_are_graded_not_all_refused() {
        let old = "# rates\nVAT = 0.10\n\n\ndef label():\n    return 'tax'\n";
        let cart = vec![(
            "cart.py".to_string(),
            "from tax import VAT\n\n\ndef total(x):\n    return x * (1 + VAT)\n".to_string(),
        )];
        // comments and spacing: not a change
        assert_eq!(
            grade(
                "tax.py",
                old,
                &old.replace("# rates", "# agreed rates"),
                &cart
            ),
            None
        );
        assert_eq!(
            grade("tax.py", old, &format!("{old}\n# trailing note\n"), &cart),
            None
        );
        // a definition the submission uses: must look again
        let s = grade("tax.py", old, &old.replace("0.10", "0.11"), &cart).unwrap();
        assert_eq!(
            (s.level, s.symbols, s.used_in),
            (
                Level::Must,
                vec!["VAT".to_string()],
                vec!["cart.py".to_string()]
            )
        );
        // a definition it does not use: noted, not refused
        assert_eq!(
            grade("tax.py", old, &old.replace("'tax'", "'vat'"), &cart)
                .unwrap()
                .level,
            Level::Note
        );
        // a document: noted
        assert_eq!(
            grade("README.md", "one", "two", &cart).unwrap().level,
            Level::Note
        );
        // `VAT` inside another word is not a use
        let other = vec![("x.py".to_string(), "PRIVATE = 1\nVATICAN = 2\n".to_string())];
        assert_eq!(
            grade("tax.py", old, &old.replace("0.10", "0.11"), &other)
                .unwrap()
                .level,
            Level::Note
        );
    }
}
