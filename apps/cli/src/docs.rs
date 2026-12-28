//! `manta docs` — the private home of everything written for and by agents.
//!
//! Rules, intent and thought records describe how a person or a company works and what they are
//! thinking. They cannot live in the code repository: a public repository would publish them,
//! and even a private one shares them with everyone who has the code. They are kept in a
//! separate folder in the user's data directory — never inside a project — and that folder is
//! its own Git repository, so every change is recorded and it can be synchronised to a private
//! remote (another computer over SSH, a private Git server) that the user chooses.
//!
//! Layout:
//! ```text
//! <data dir>/docs/
//!   global/                      rules that apply to every project of this user
//!   projects/<project key>/      one folder per project, keyed by its Git remote
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Subcommand;

#[derive(Subcommand, Debug, Clone)]
pub enum DocsCommand {
    /// Print where this project's agent documents are kept (never inside the project)
    Path {
        /// Print the global folder instead of this project's
        #[arg(long)]
        global: bool,
    },
    /// Show what is stored, whether a private remote is set, and unsynchronised changes
    Status,
    /// Set the private Git remote to synchronise with (an SSH path or a private repository URL)
    Remote {
        /// e.g. `me@other-pc:manta-docs.git` or `git@git.example.com:me/manta-docs.git`
        url: String,
    },
    /// Fetch and merge the private remote, then push local changes
    Sync,
    /// Move a `.manta/` folder out of this project into the private store
    Migrate,
    /// Record the current state of the private store in its history (used by tools that write
    /// documents there directly, such as Manta IDE)
    Commit {
        /// What changed
        #[arg(long, default_value = "update")]
        message: String,
    },
}

/// The private store: a Git repository outside every project.
#[derive(Debug, Clone)]
pub struct DocsStore {
    root: PathBuf,
}

impl DocsStore {
    pub fn open() -> Self {
        Self::at(rustcode_storage::AppPaths::resolve().data_dir.join("docs"))
    }

    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn global_dir(&self) -> PathBuf {
        self.root.join("global")
    }

    /// Folder for the project whose repository is at `repo`.
    pub fn project_dir(&self, repo: &Path) -> PathBuf {
        self.root.join("projects").join(project_key(repo))
    }

    /// Makes sure the store exists as a Git repository with a guard against being published.
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("cannot create {}", self.root.display()))?;
        if !self.root.join(".git").exists() {
            git(&self.root, &["init", "-q", "-b", "main"])?;
            // Commits must work even where the user never configured Git.
            if git(&self.root, &["config", "user.name"])
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                git(&self.root, &["config", "user.name", "manta"])?;
                git(&self.root, &["config", "user.email", "manta@localhost"])?;
            }
        }
        let readme = self.root.join("README.md");
        if !readme.exists() {
            std::fs::write(
                &readme,
                "# Manta agent documents (private)\n\n\
                 Rules, intent and records written for and by coding agents. This folder is deliberately kept\n\
                 outside every project. Do not push it to a public repository.\n",
            )?;
        }
        Ok(())
    }

    /// Records the current state of the store in its own history. Never fails the caller: the
    /// documents are already written, history is the extra.
    pub fn commit(&self, message: &str) {
        if self.ensure().is_err() {
            return;
        }
        let _ = git(&self.root, &["add", "-A"]);
        let dirty = git(&self.root, &["status", "--porcelain"])
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if dirty {
            let _ = git(&self.root, &["commit", "-q", "-m", message]);
        }
    }

    fn remote(&self) -> Option<String> {
        git(&self.root, &["remote", "get-url", "origin"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

/// A stable, readable folder name for a project. The same project cloned on another computer
/// gets the same key, because it is derived from the Git remote rather than the local path.
pub fn project_key(repo: &Path) -> String {
    let remote = git(repo, &["remote", "get-url", "origin"])
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if let Some(key) = key_from_remote(&remote) {
        return key;
    }
    // No remote: fall back to the folder name plus a short hash of its path. Every worktree of
    // a repository must map to the same project, so the path used is the main checkout's.
    let main = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()
    .map(|s| PathBuf::from(s.trim()))
    .and_then(|git_dir| git_dir.parent().map(Path::to_path_buf))
    .filter(|p| p.is_dir())
    .unwrap_or_else(|| repo.to_path_buf());
    let name = main
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    format!(
        "local-{}-{}",
        slug(name),
        short_hash(&main.to_string_lossy())
    )
}

/// `git@github.com:Owner/Repo.git`, `https://github.com/Owner/Repo` and
/// `ssh://git@github.com/Owner/Repo.git` all become `github.com-owner-repo`.
pub fn key_from_remote(remote: &str) -> Option<String> {
    let r = remote.trim().trim_end_matches('/');
    if r.is_empty() {
        return None;
    }
    let r = r.strip_suffix(".git").unwrap_or(r);
    let without_scheme = r.split_once("://").map(|(_, rest)| rest).unwrap_or(r);
    // Drop `user@` and turn the scp-style `host:path` into `host/path`.
    let without_user = without_scheme
        .rsplit_once('@')
        .map(|(_, rest)| rest)
        .unwrap_or(without_scheme);
    let path = without_user.replacen(':', "/", 1);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let key = slug(&parts.join("-"));
    (!key.is_empty()).then_some(key)
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn short_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", hash as u32)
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

fn repo_root(start: &Path) -> Result<PathBuf> {
    let top =
        git(start, &["rev-parse", "--show-toplevel"]).context("not inside a Git repository")?;
    Ok(PathBuf::from(top.trim()))
}

/// Remotes that would put private documents in front of other people.
pub fn looks_public(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    // A hosted repository can be private, but the user must not find out the hard way.
    ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"]
        .iter()
        .any(|h| u.contains(h))
}

/// Moves `<repo>/.manta/` into the private store. Returns what the person still has to do.
pub fn migrate(store: &DocsStore, repo: &Path) -> Result<Vec<String>> {
    let legacy = repo.join(".manta");
    if !legacy.is_dir() {
        bail!("there is no `.manta/` folder in this project");
    }
    let target = store.project_dir(repo);
    store.ensure()?;
    std::fs::create_dir_all(&target)?;
    let mut moved = 0usize;
    copy_tree(&legacy, &target, &mut moved)?;
    let tracked = git(repo, &["ls-files", "--", ".manta"])
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    std::fs::remove_dir_all(&legacy)?;
    store.commit(&format!(
        "migrate {} from its code repository",
        project_key(repo)
    ));

    let mut notes = vec![format!("Moved {moved} file(s) to {}", target.display())];
    if tracked {
        notes.push(
            "`.manta/` was committed in this repository. Run `git rm -r --cached .manta && git commit -m \"Remove agent documents\"`. \
             It is still in the history of earlier commits; if the repository is or was public, treat that content as published."
                .to_string(),
        );
    }
    Ok(notes)
}

fn copy_tree(from: &Path, to: &Path, count: &mut usize) -> Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            std::fs::create_dir_all(&dest)?;
            copy_tree(&entry.path(), &dest, count)?;
        } else if !dest.exists() {
            std::fs::copy(entry.path(), &dest)?;
            *count += 1;
        }
    }
    Ok(())
}

pub fn run(command: &DocsCommand, cwd: &Path) -> Result<bool> {
    let store = DocsStore::open();
    match command {
        DocsCommand::Path { global } => {
            let dir = if *global {
                store.global_dir()
            } else {
                store.project_dir(&repo_root(cwd)?)
            };
            println!("{}", dir.display());
            Ok(true)
        }
        DocsCommand::Status => {
            store.ensure()?;
            println!("Private store: {}", store.root().display());
            match store.remote() {
                Some(url) => println!("Remote: {url}"),
                None => println!(
                    "Remote: none — documents exist only on this computer (`manta docs remote <url>`)"
                ),
            }
            if let Ok(root) = repo_root(cwd) {
                let dir = store.project_dir(&root);
                let state = if dir.is_dir() {
                    ""
                } else {
                    " (nothing stored yet)"
                };
                println!("This project: {}{state}", dir.display());
                if root.join(".manta").is_dir() {
                    println!(
                        "Warning: this project still has a `.manta/` folder inside the code repository. Run `manta docs migrate`."
                    );
                }
            }
            let pending = git(store.root(), &["status", "--porcelain"]).unwrap_or_default();
            if !pending.trim().is_empty() {
                println!("Uncommitted changes: {}", pending.lines().count());
            }
            Ok(true)
        }
        DocsCommand::Remote { url } => {
            store.ensure()?;
            if looks_public(url) {
                println!(
                    "Note: {url} is a public hosting service. Make sure that repository is PRIVATE before `manta docs sync` — these documents contain your instructions and decisions."
                );
            }
            if store.remote().is_some() {
                git(store.root(), &["remote", "set-url", "origin", url])?;
            } else {
                git(store.root(), &["remote", "add", "origin", url])?;
            }
            println!("Remote set. Run `manta docs sync` to synchronise.");
            Ok(true)
        }
        DocsCommand::Sync => {
            store.ensure()?;
            let Some(url) = store.remote() else {
                bail!("no remote set — run `manta docs remote <url>` first");
            };
            store.commit("local changes before sync");
            // A brand-new remote has no branch yet; that is not an error.
            let fetched = git(store.root(), &["fetch", "-q", "origin", "main"]).is_ok();
            if fetched {
                git(store.root(), &["merge", "-q", "--allow-unrelated-histories", "-m", "sync", "origin/main"])
                    .context("the remote has conflicting changes; resolve them in the private store and run sync again")?;
            }
            git(store.root(), &["push", "-q", "-u", "origin", "main"])
                .with_context(|| format!("could not push to {url}"))?;
            println!("Synchronised with {url}.");
            Ok(true)
        }
        DocsCommand::Commit { message } => {
            store.commit(message);
            Ok(true)
        }
        DocsCommand::Migrate => {
            for note in migrate(&store, &repo_root(cwd)?)? {
                println!("{note}");
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("manta-docs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_repo(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]).unwrap();
        git(dir, &["config", "user.name", "t"]).unwrap();
        git(dir, &["config", "user.email", "t@e"]).unwrap();
    }

    #[test]
    fn the_same_project_gets_the_same_key_on_every_computer() {
        for remote in [
            "git@github.com:GiveMeMonkBlanc/Manta-IDE.git",
            "https://github.com/givememonkblanc/manta-ide",
            "https://github.com/givememonkblanc/manta-ide.git/",
            "ssh://git@github.com/givememonkblanc/manta-ide.git",
        ] {
            assert_eq!(
                key_from_remote(remote).as_deref(),
                Some("github.com-givememonkblanc-manta-ide"),
                "{remote}"
            );
        }
        assert_eq!(
            key_from_remote("me@build-box:work/as-system.git").as_deref(),
            Some("build-box-work-as-system")
        );
        assert_eq!(key_from_remote(""), None);
        assert_eq!(key_from_remote("nonsense"), None);
    }

    #[test]
    fn a_project_without_a_remote_is_keyed_by_its_folder_and_path() {
        let a = temp("local-a").join("demo");
        let b = temp("local-b").join("demo");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        init_repo(&a);
        init_repo(&b);
        let (ka, kb) = (project_key(&a), project_key(&b));
        assert!(
            ka.starts_with("local-demo-") && kb.starts_with("local-demo-"),
            "{ka} {kb}"
        );
        assert_ne!(
            ka, kb,
            "two different folders with the same name must not share documents"
        );
        assert_eq!(ka, project_key(&a));

        // A worktree of the same repository is the same project, wherever it is checked out.
        std::fs::write(a.join("f.txt"), "x").unwrap();
        git(&a, &["add", "-A"]).unwrap();
        git(&a, &["commit", "-qm", "init"]).unwrap();
        let wt = a.parent().unwrap().join("elsewhere");
        git(
            &a,
            &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()],
        )
        .unwrap();
        assert_eq!(
            project_key(&wt),
            ka,
            "worktrees share the project's documents"
        );
    }

    #[test]
    fn documents_are_stored_outside_the_project_and_every_change_is_recorded() {
        let repo = temp("repo");
        init_repo(&repo);
        let store = DocsStore::at(temp("store"));
        let dir = store.project_dir(&repo);
        assert!(
            !dir.starts_with(&repo),
            "the private store must never be inside the project"
        );
        assert!(dir.starts_with(store.root()));

        store.ensure().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "first").unwrap();
        store.commit("add rules");
        std::fs::write(dir.join("rules.toml"), "second").unwrap();
        store.commit("change rules");
        store.commit("nothing changed"); // no empty commits
        let log = git(store.root(), &["log", "--format=%s"]).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            vec!["change rules", "add rules"]
        );
        // The project itself is untouched.
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap().trim(), "");
    }

    #[test]
    fn migrate_moves_the_folder_out_and_warns_when_it_was_committed() {
        let repo = temp("migrate");
        init_repo(&repo);
        std::fs::create_dir_all(repo.join(".manta/thoughts")).unwrap();
        std::fs::write(repo.join(".manta/rules.toml"), "rules").unwrap();
        std::fs::write(repo.join(".manta/thoughts/a.md"), "note").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["commit", "-qm", "oops, committed agent documents"]).unwrap();

        let store = DocsStore::at(temp("migrate-store"));
        let notes = migrate(&store, &repo).unwrap();
        assert!(!repo.join(".manta").exists());
        let dir = store.project_dir(&repo);
        assert_eq!(
            std::fs::read_to_string(dir.join("rules.toml")).unwrap(),
            "rules"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("thoughts/a.md")).unwrap(),
            "note"
        );
        assert!(notes[0].starts_with("Moved 2 file(s)"), "{notes:?}");
        assert!(
            notes.iter().any(|n| n.contains("git rm -r --cached .manta")
                && n.contains("treat that content as published")),
            "{notes:?}"
        );
        assert!(migrate(&store, &repo).is_err(), "nothing left to migrate");
    }

    #[test]
    fn hosted_remotes_are_flagged_and_private_ones_are_not() {
        assert!(looks_public("git@github.com:me/manta-docs.git"));
        assert!(looks_public("https://gitlab.com/me/docs"));
        assert!(!looks_public("me@home-server:manta-docs.git"));
        assert!(!looks_public("/mnt/backup/manta-docs.git"));
    }

    #[test]
    fn sync_pushes_to_a_private_remote_and_pulls_on_another_computer() {
        let remote = temp("remote.git");
        git(&remote, &["init", "-q", "--bare", "-b", "main"]).unwrap();
        let url = remote.to_string_lossy().to_string();

        // Computer A writes a rule and synchronises.
        let a = DocsStore::at(temp("pc-a"));
        a.ensure().unwrap();
        std::fs::create_dir_all(a.global_dir()).unwrap();
        std::fs::write(a.global_dir().join("rules.toml"), "from A").unwrap();
        a.commit("rule from A");
        git(a.root(), &["remote", "add", "origin", &url]).unwrap();
        git(a.root(), &["push", "-q", "-u", "origin", "main"]).unwrap();

        // Computer B starts empty and gets it.
        let b = DocsStore::at(temp("pc-b"));
        b.ensure().unwrap();
        b.commit("initial");
        git(b.root(), &["remote", "add", "origin", &url]).unwrap();
        git(b.root(), &["fetch", "-q", "origin", "main"]).unwrap();
        git(
            b.root(),
            &[
                "merge",
                "-q",
                "--allow-unrelated-histories",
                "-m",
                "sync",
                "origin/main",
            ],
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(b.global_dir().join("rules.toml")).unwrap(),
            "from A"
        );
    }
}
