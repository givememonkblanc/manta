use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Component, Path};

#[derive(Debug, Default, Clone, clap::Args)]
pub struct Options {
    #[arg(
        long,
        requires = "publish",
        help = "Reuse a matching tracked analysis when its observed dependencies are unchanged"
    )]
    if_changed: bool,
    #[arg(long, help = "Record agent tool events and detect file dependencies")]
    track: bool,
    #[arg(
        long,
        conflicts_with = "write",
        help = "Save the analysis reply under this name"
    )]
    publish: Option<String>,
    #[arg(
        long,
        requires = "publish",
        help = "Declared input file relative to the worktree root (repeatable)"
    )]
    input: Vec<String>,
    #[arg(
        long = "use-artifact",
        help = "Include a checked analysis by name (repeatable)"
    )]
    reuse: Vec<String>,
}

impl Options {
    pub fn tracking(&self) -> bool {
        self.track
            || self.if_changed
            || (self.publish.is_some() && self.input.is_empty() && self.reuse.is_empty())
    }
}

pub struct Snapshot {
    signature: Option<String>,
    db: Connection,
    publish: Option<String>,
    previous: Option<i64>,
    files: BTreeMap<String, String>,
    parents: BTreeMap<String, i64>,
    pub context: BTreeMap<String, String>,
}

fn open(dir: &Path) -> Result<Connection> {
    let path = dir.join("artifacts.sqlite");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
    }
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS objects(hash TEXT PRIMARY KEY, body TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS revisions(
            id INTEGER PRIMARY KEY, name TEXT NOT NULL, session TEXT NOT NULL,
            turn INTEGER NOT NULL, hash TEXT NOT NULL REFERENCES objects(hash));
         CREATE INDEX IF NOT EXISTS by_name ON revisions(name,id);
         CREATE TABLE IF NOT EXISTS signatures(
            revision INTEGER PRIMARY KEY REFERENCES revisions, signature TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS inputs(
            owner INTEGER REFERENCES revisions, path TEXT, hash TEXT NOT NULL,
            PRIMARY KEY(owner,path));
         CREATE TABLE IF NOT EXISTS edges(
            owner INTEGER REFERENCES revisions, parent INTEGER REFERENCES revisions,
            PRIMARY KEY(owner,parent), CHECK(parent < owner));",
    )?;
    Ok(db)
}

pub(super) fn hash_file(root: &Path, name: &str) -> Result<String> {
    let relative = Path::new(name);
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(value) if value != ".git")),
        "expected a worktree-relative input file: {name}"
    );
    let path = root.join(relative);
    let resolved = path
        .canonicalize()
        .with_context(|| format!("missing input: {name}"))?;
    ensure!(
        resolved == root.canonicalize()?.join(relative) && resolved.is_file(),
        "expected a regular input without symlinks: {name}"
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(resolved)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn latest(db: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(db.query_row(
        "SELECT max(id) FROM revisions WHERE name=?1",
        [name],
        |row| row.get(0),
    )?)
}

fn check(
    db: &Connection,
    root: &Path,
    id: i64,
    publishing: Option<&str>,
) -> Result<Option<(&'static str, String)>> {
    let mut query = db.prepare(
        "WITH RECURSIVE chain(id) AS (
            SELECT ?1 UNION SELECT parent FROM edges JOIN chain ON owner=chain.id
         )
         SELECT r.id,r.name,i.path,i.hash FROM chain JOIN revisions r USING(id)
         LEFT JOIN inputs i ON i.owner=r.id ORDER BY r.id DESC",
    )?;
    let mut rows = query.query([id])?;
    while let Some(row) = rows.next()? {
        let revision: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        ensure!(
            publishing != Some(name.as_str()),
            "circular dependency on {name}"
        );
        if latest(db, &name)? != Some(revision) {
            return Ok(Some(("review", format!("{name} revision changed"))));
        }
        if let Some(path) = row.get::<_, Option<String>>(2)? {
            let hash: String = row.get(3)?;
            if hash_file(root, &path).ok() != Some(hash) {
                let status = if revision == id { "stale" } else { "review" };
                return Ok(Some((
                    status,
                    format!("{name} input changed or unavailable: {path}"),
                )));
            }
        }
    }
    Ok(None)
}

fn validate(db: &Connection, root: &Path, id: i64, publishing: Option<&str>) -> Result<()> {
    if let Some((state, reason)) = check(db, root, id, publishing)? {
        anyhow::bail!("{state}: {reason}");
    }
    Ok(())
}

pub fn prepare(root: &Path, dir: &Path, options: &Options) -> Result<Option<Snapshot>> {
    if options.publish.is_none() && options.reuse.is_empty() {
        return Ok(None);
    }
    for name in options.publish.iter().chain(&options.reuse) {
        ensure!(
            !name.trim().is_empty() && !name.contains(char::is_control),
            "invalid artifact name"
        );
    }
    let mut db = open(dir)?;
    let tx = db.transaction()?;
    let previous = match &options.publish {
        Some(name) => latest(&tx, name)?,
        None => None,
    };
    let mut files = BTreeMap::new();
    for path in &options.input {
        files.insert(path.clone(), hash_file(root, path)?);
    }
    let mut parents = BTreeMap::new();
    let mut context = BTreeMap::new();
    for name in &options.reuse {
        let id = latest(&tx, name)?.with_context(|| format!("unknown artifact: {name}"))?;
        validate(&tx, root, id, options.publish.as_deref())?;
        let (hash, body): (String, String) = tx.query_row(
            "SELECT hash,body FROM revisions JOIN objects USING(hash) WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        ensure!(
            format!("{:x}", Sha256::digest(&body)) == hash,
            "corrupt artifact: {name}"
        );
        parents.insert(name.clone(), id);
        context.insert(name.clone(), body);
    }
    tx.commit()?;
    Ok(Some(Snapshot {
        signature: None,
        db,
        publish: options.publish.clone(),
        previous,
        files,
        parents,
        context,
    }))
}

impl Snapshot {
    pub fn lookup(
        &mut self,
        root: &Path,
        options: &Options,
        engine: super::shared::Participant,
        model: Option<&str>,
        prompt: &str,
    ) -> Result<Option<(i64, String)>> {
        if !options.tracking() || self.publish.is_none() {
            return Ok(None);
        }
        let key = serde_json::to_vec(&(engine, model, prompt, &self.files, &self.parents))?;
        let signature = format!("{:x}", Sha256::digest(key));
        self.signature = Some(signature.clone());
        let Some(id) = self.previous.filter(|_| options.if_changed) else {
            return Ok(None);
        };
        let tx = self.db.transaction()?;
        let matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM signatures WHERE revision=?1 AND signature=?2)",
            params![id, signature],
            |row| row.get(0),
        )?;
        if !matches || check(&tx, root, id, None)?.is_some() {
            return Ok(None);
        }
        let (hash, body): (String, String) = tx.query_row(
            "SELECT hash,body FROM revisions JOIN objects USING(hash) WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        ensure!(
            format!("{:x}", Sha256::digest(&body)) == hash,
            "corrupt artifact revision {id}"
        );
        tx.commit()?;
        Ok(Some((id, body)))
    }

    pub fn observed(&mut self, events: &super::tool_events::Trace) -> Result<()> {
        if self.publish.is_some() {
            ensure!(
                events.uncertain.is_empty(),
                "incomplete dependencies: {:?}",
                events.uncertain
            );
            ensure!(
                events.writes.is_empty(),
                "working files changed during analysis"
            );
            for (name, hash) in &events.reads {
                self.files
                    .entry(name.clone())
                    .or_insert_with(|| hash.clone());
            }
            ensure!(
                !self.files.is_empty() || !self.parents.is_empty(),
                "no observed inputs, specify --input or --use-artifact"
            );
        }
        Ok(())
    }
    pub fn finish(mut self, root: &Path, session: &str, turn: usize, body: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in self.parents.values() {
            validate(&tx, root, *id, self.publish.as_deref())?;
        }
        if let Some(name) = self.publish {
            ensure!(
                latest(&tx, &name)? == self.previous,
                "another run published {name}"
            );
            for (path, hash) in &self.files {
                ensure!(
                    hash_file(root, path)? == *hash,
                    "input changed during execution: {path}"
                );
            }
            let hash = format!("{:x}", Sha256::digest(body));
            tx.execute(
                "INSERT OR IGNORE INTO objects VALUES (?1,?2)",
                params![hash, body],
            )?;
            tx.execute(
                "INSERT INTO revisions(name,session,turn,hash) VALUES (?1,?2,?3,?4)",
                params![name, session, turn, hash],
            )?;
            let owner = tx.last_insert_rowid();
            if let Some(signature) = self.signature {
                tx.execute(
                    "INSERT INTO signatures VALUES (?1,?2)",
                    params![owner, signature],
                )?;
            }
            for (path, hash) in self.files {
                tx.execute(
                    "INSERT INTO inputs VALUES (?1,?2,?3)",
                    params![owner, path, hash],
                )?;
            }
            for parent in self.parents.values() {
                tx.execute("INSERT INTO edges VALUES (?1,?2)", params![owner, parent])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub fn list(root: &Path, dir: &Path) -> Result<()> {
    if !dir.join("artifacts.sqlite").exists() {
        return Ok(());
    }
    let db = open(dir)?;
    let mut query = db.prepare("SELECT name,max(id) FROM revisions GROUP BY name ORDER BY name")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let id: i64 = row.get(1)?;
        let (state, reason) = check(&db, root, id, None)?.unwrap_or(("unchanged", String::new()));
        println!("{name}\t{id}\t{state}\t{reason}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_publishers_cannot_overwrite_a_new_revision() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("api"), "v1").unwrap();
        let options = Options {
            if_changed: false,
            track: false,
            publish: Some("analysis".into()),
            input: vec!["api".into()],
            reuse: Vec::new(),
        };
        let begin = || prepare(&root, &root, &options).unwrap().unwrap();
        let first = begin();
        let second = begin();
        first.finish(&root, "claude", 1, "first").unwrap();
        assert!(second.finish(&root, "codex", 1, "second").is_err());
        let consumer = Options {
            if_changed: false,
            track: false,
            reuse: vec!["analysis".into()],
            input: Vec::new(),
            publish: Some("design".into()),
        };
        let pending = prepare(&root, &root, &consumer).unwrap().unwrap();
        assert_eq!(pending.context["analysis"], "first");
        begin().finish(&root, "claude", 2, "new").unwrap();
        assert!(pending.finish(&root, "other", 1, "obsolete").is_err());
        assert_eq!(latest(&open(&root).unwrap(), "design").unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
