//! Managed AWS releases. No AWS keys in project files, the renderer, CLI arguments or receipts.
mod api;
mod stack;
#[cfg(test)]
mod tests;

use super::delivery::{git, snapshot};
use anyhow::{Context, Result, bail, ensure};
use api::{Api, Cli};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use uuid::Uuid;

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    #[arg(value_parser=["login","connect","plan","apply","status","backup","restore-plan","restore","example"])]
    action: String,
    #[arg(long, default_value = "default")]
    profile: String,
    #[arg(long, default_value = "my-app")]
    name: String,
    #[arg(long, default_value = "")]
    domain: String,
    #[arg(long,default_value="static",value_parser=["static","docker"])]
    kind: String,
    #[arg(long, default_value = "dist")]
    folder: String,
    #[arg(long, default_value_t = 8080)]
    internal: u16,
    #[arg(long, default_value = "/")]
    probe: String,
    #[arg(long)]
    postgres: bool,
    /// Expected 12-digit AWS account returned by connect
    #[arg(long)]
    account: Option<String>,
    /// Approval digest from plan or restore-plan
    #[arg(long)]
    approve: Option<String>,
    #[arg(long)]
    backup_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub(super) struct Release {
    name: String,
    kind: String,
    port: u16,
    probe: String,
    domain: String,
    zone: String,
    bucket: String,
    prefix: String,
    bundle: String,
    id: String,
    db_key: String,
    restore: String,
}

fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("AWS did not return {key}"))
}
fn safe(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.as_bytes().contains(&b))
}
fn label(s: &str) -> bool {
    s.len() <= 63
        && safe(s, "-")
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s == s.to_ascii_lowercase()
}
fn valid_domain(s: &str) -> bool {
    s.is_empty() || (s.len() <= 253 && s.contains('.') && s.split('.').all(label))
}
fn valid_probe(s: &str) -> bool {
    s.starts_with('/') && !s.starts_with("//") && s.len() <= 200 && safe(s, "/-_.")
}
impl Args {
    fn validate(&self) -> Result<()> {
        ensure!(
            safe(&self.profile, "-_.@")
                && !self.profile.starts_with('-')
                && self.profile.len() <= 100,
            "Invalid AWS profile"
        );
        ensure!(
            label(&self.name) && self.name.len() <= 32 && !self.name.contains("--"),
            "Use a lowercase service name up to 32 characters"
        );
        ensure!(
            valid_domain(&self.domain) && self.domain.len() <= 64,
            "Use a DNS name in a public Route 53 zone (up to 64 characters)"
        );
        ensure!(
            valid_probe(&self.probe) && self.internal != 0,
            "Invalid health path or container port"
        );
        ensure!(
            !self.postgres || self.kind == "docker",
            "PostgreSQL needs a Docker service that uses DATABASE_URL"
        );
        Ok(())
    }
}

impl Release {
    // Never interpolate arbitrary stack output in startup scripts.
    fn validate(&self, name: &str) -> Result<()> {
        ensure!(
            self.name == name
                && label(name)
                && valid_probe(&self.probe)
                && self.port > 0
                && matches!(self.kind.as_str(), "docker" | "static")
                && label(&self.bucket)
                && self.bundle.len() == 64
                && self.bundle.bytes().all(|b| b.is_ascii_hexdigit())
                && safe(&self.id, "")
                && self.id.len() == 16
                && valid_domain(&self.domain)
                && (self.domain.is_empty() || safe(&self.zone, ""))
                && safe(&self.prefix, "-")
                && (self.db_key.is_empty()
                    || (self.db_key.starts_with("Database") && safe(&self.db_key, "")))
                && (self.restore.is_empty() || safe(&self.restore, "-:")),
            "Invalid managed release metadata"
        );
        Ok(())
    }
}

fn output(s: &Value, key: &str) -> Option<String> {
    s["Outputs"]
        .as_array()?
        .iter()
        .find(|x| x["OutputKey"] == key)?["OutputValue"]
        .as_str()
        .map(String::from)
}

fn lookup(api: &impl Api, name: &str, project: &str) -> Result<Value> {
    let data = api.call(
        "cloudformation",
        "describe-stacks",
        json!({"StackName":name}),
    )?;
    let s = &data["Stacks"][0];
    if !s.is_null() {
        let tags = s["Tags"].as_array().context("Unmanaged stack")?;
        ensure!(
            tags.contains(&json!({"Key":"MantaProject","Value":project}))
                && tags.contains(&json!({"Key":"ManagedBy","Value":"manta-v1"})),
            "Name in use by another project. Choose a new name."
        );
    }
    Ok(s.clone())
}
fn stable(state: &str) -> bool {
    matches!(
        state,
        "CREATE_COMPLETE" | "UPDATE_COMPLETE" | "UPDATE_ROLLBACK_COMPLETE"
    )
}
fn submit(
    api: &impl Api,
    name: &str,
    current: &Value,
    project: &str,
    template: Value,
) -> Result<Value> {
    let mut input = json!({"StackName":name,"TemplateBody":serde_json::to_string(&template)?,
        "Capabilities":["CAPABILITY_IAM"],"Tags":[{"Key":"MantaProject","Value":project},{"Key":"ManagedBy","Value":"manta-v1"}]});
    let op = if current.is_null() {
        "create-stack"
    } else {
        input["StackName"] = json!(text(current, "StackId")?);
        "update-stack"
    };
    api.call("cloudformation", op, input)
}
fn storage(api: &impl Api, name: &str, project: &str) -> Result<String> {
    let mut stack = lookup(api, name, project)?;
    if stack.is_null() {
        submit(api, name, &stack, project, stack::store())?;
    }
    for _ in 0..60 {
        if let Some(bucket) = output(&stack, "Bucket")
            && stable(text(&stack, "StackStatus")?)
        {
            ensure!(label(&bucket), "Invalid storage bucket");
            return Ok(bucket);
        }
        ensure!(
            stack.is_null() || stack["StackStatus"] == "CREATE_IN_PROGRESS",
            "Check the artifact stack in CloudFormation"
        );
        std::thread::sleep(Duration::from_secs(2));
        stack = lookup(api, name, project)?;
    }
    bail!("Storage creation pending. Re-check the stack before retrying.")
}

fn hosted_zone(api: &impl Api, domain: &str) -> Result<String> {
    if domain.is_empty() {
        return Ok(String::new());
    }
    let data = api.call("route53", "list-hosted-zones", json!({}))?;
    let mut zones = Vec::new();
    for z in data["HostedZones"]
        .as_array()
        .context("Route 53 zones unavailable")?
    {
        let zone = text(z, "Name")?.trim_end_matches('.');
        if z["Config"]["PrivateZone"] == false
            && (domain == zone || domain.ends_with(&format!(".{zone}")))
        {
            zones.push((
                zone.len(),
                text(z, "Id")?.trim_start_matches("/hostedzone/"),
            ));
        }
    }
    zones.sort_unstable_by_key(|z| std::cmp::Reverse(z.0));
    let (len, id) = *zones
        .first()
        .context("Use an existing public Route 53 zone or leave the domain empty")?;
    ensure!(
        zones.get(1).is_none_or(|z| z.0 != len),
        "Ambiguous public DNS zones"
    );
    let records = api.call(
        "route53",
        "list-resource-record-sets",
        json!({"HostedZoneId":id}),
    )?;
    ensure!(
        !records["ResourceRecordSets"]
            .as_array()
            .context("Missing DNS records")?
            .iter()
            .any(|r| r["Name"]
                .as_str()
                .is_some_and(|s| s.trim_end_matches('.').eq_ignore_ascii_case(domain))
                && matches!(r["Type"].as_str(), Some("A" | "AAAA" | "CNAME"))),
        "An address already exists at this name. Use a new DNS name."
    );
    Ok(id.into())
}

fn backups(api: &impl Api, db: &str) -> Result<Vec<Value>> {
    let reply = api.call(
        "rds",
        "describe-db-snapshots",
        json!({"DBInstanceIdentifier":db}),
    )?;
    let mut rows:Vec<_>=reply["DBSnapshots"].as_array().context("Missing PostgreSQL backups")?.iter()
        .filter(|s|s["DBInstanceIdentifier"]==db && s["Engine"]=="postgres" && s["Encrypted"]==true &&
            matches!(s["SnapshotType"].as_str(),Some("automated"|"manual")))
        .map(|s|json!({"id":s["DBSnapshotIdentifier"],"at":s["SnapshotCreateTime"],"state":s["Status"]})).collect();
    rows.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    Ok(rows)
}

fn review(a: &Args, root: &Path) -> Result<(String, Vec<u8>, Vec<String>)> {
    let head = String::from_utf8(git(root, &["rev-parse", "--verify", "HEAD"])?)?;
    let source = snapshot(root, head.trim())?;
    let files = super::cloud::files(root, &a.kind, &a.folder)?;
    let names = files
        .as_array()
        .context("Missing files")?
        .iter()
        .map(|x| x[0].as_str().unwrap().to_owned())
        .collect();
    Ok((source, serde_json::to_vec(&files)?, names))
}

fn execute(api: &impl Api, a: &Args, root: &Path) -> Result<Value> {
    a.validate()?;
    if a.action == "example" {
        let sample = Release {
            name: a.name.clone(),
            kind: a.kind.clone(),
            port: if a.kind == "static" { 80 } else { a.internal },
            probe: a.probe.clone(),
            domain: a.domain.clone(),
            zone: "Z1234567890ABCDE".into(),
            bucket: "example-manta-files".into(),
            prefix: "pl-12345678".into(),
            bundle: hash("example"),
            id: "0123456789abcdef".into(),
            db_key: if a.postgres {
                "Database".into()
            } else {
                String::new()
            },
            restore: a.backup_id.clone().unwrap_or_default(),
        };
        sample.validate(&a.name)?;
        return Ok(stack::service(&sample));
    }
    let identity = api.call("sts", "get-caller-identity", json!({}))?;
    let account = text(&identity, "Account")?;
    ensure!(
        account.len() == 12 && account.bytes().all(|c| c.is_ascii_digit()),
        "Invalid AWS identity"
    );
    if matches!(a.action.as_str(), "login" | "connect") {
        return Ok(json!({"account":account,"state":"connected","region":"us-east-1"}));
    }
    ensure!(
        a.account.as_deref() == Some(account),
        "AWS account changed. Connect again."
    );
    let project = hash(git(root, &["rev-list", "--max-parents=0", "HEAD"])?);
    let name = format!("manta-web-{}", a.name);
    let store = format!("manta-files-{}", a.name);
    let current = lookup(api, &name, &project)?;
    let state = current["StackStatus"].as_str().unwrap_or("absent");
    let database = output(&current, "Database");
    let deployed = output(&current, "Release")
        .map(|data| serde_json::from_str::<Release>(&data))
        .transpose()?;
    if let Some(rel) = &deployed {
        rel.validate(&a.name)?;
    }
    if a.action == "status" {
        let mut status = json!({"state":state,"account":account,"stack":name,"server":output(&current,"Server"),
            "host":output(&current,"Host"),"database":database});
        if let Some(db) = &database
            && stable(state)
        {
            status["backups"] = json!(backups(api, db)?);
        }
        return Ok(status);
    }
    ensure!(
        current.is_null() || stable(state),
        "Stack {name} is {state}. Check its AWS events."
    );
    ensure!(
        current.is_null() || deployed.is_some(),
        "Cannot read the managed release"
    );
    if a.action == "backup" {
        let db = database.context("No managed database")?;
        ensure!(
            a.approve.as_deref() == Some(&db),
            "Confirm the current database ID"
        );
        let id = format!("manta-{}-{}", a.name, Uuid::new_v4().simple());
        api.call(
            "rds",
            "create-db-snapshot",
            json!({"DBInstanceIdentifier":db,"DBSnapshotIdentifier":id}),
        )?;
        return Ok(json!({"state":"backup-requested","backupId":id}));
    }
    let restore = matches!(a.action.as_str(), "restore-plan" | "restore");
    let mut files = Vec::new();
    let mut bytes = Vec::new();
    let mut source = String::new();
    let mut rel = deployed.clone().unwrap_or_default();
    if restore {
        let db = database.context("No managed database")?;
        let target = a
            .backup_id
            .as_deref()
            .context("Choose an available backup")?;
        ensure!(
            backups(api, &db)?
                .iter()
                .any(|x| x["state"] == "available" && x["id"] == target),
            "Use an available backup from this database"
        );
        rel.restore = target.into();
        rel.db_key = format!("Database{}", &hash(format!("{db}/{target}"))[..16]);
    } else {
        (source, bytes, files) = review(a, root)?;
        if deployed.is_some() {
            ensure!(
                rel.domain == a.domain
                    && matches!(
                        (rel.db_key.is_empty(), a.postgres),
                        (true, false) | (false, true)
                    ),
                "A redeploy cannot change the domain or remove/add the database. Choose another service name."
            );
        } else {
            rel.zone = hosted_zone(api, &a.domain)?;
            rel.domain = a.domain.clone();
            if a.postgres {
                rel.db_key = "Database".into();
            }
            let res=api.call("ec2","describe-managed-prefix-lists",json!({"Filters":[{"Name":"prefix-list-name","Values":["com.amazonaws.global.cloudfront.origin-facing"]}]}))?;
            rel.prefix = text(&res["PrefixLists"][0], "PrefixListId")?.into();
        }
        rel.name = a.name.clone();
        rel.kind = a.kind.clone();
        rel.probe = a.probe.clone();
        rel.port = if a.kind == "static" { 80 } else { a.internal };
        rel.bundle = hash(&bytes);
    }
    let storage_state = lookup(api, &store, &project)?;
    if let Some(old) = &deployed {
        ensure!(
            output(&storage_state, "Bucket").as_ref() == Some(&old.bucket),
            "Release bucket mismatch"
        );
    }
    let digest = hash(serde_json::to_vec(&json!([
        account,
        a.profile,
        project,
        restore,
        source,
        rel,
        stack::revision(),
        current["StackId"],
        current["LastUpdatedTime"],
        storage_state["StackId"]
    ]))?);
    if matches!(a.action.as_str(), "plan" | "restore-plan") {
        return Ok(
            json!({"state":"review","digest":digest,"snapshot":source,"files":files,"account":account,
            "stack":name,"region":"us-east-1","domain":rel.domain,"postgres":!rel.db_key.is_empty(),
            "backupId":rel.restore,"existing":deployed.is_some()}),
        );
    }
    ensure!(
        matches!(a.action.as_str(), "restore" | "apply") && a.approve.as_deref() == Some(&digest),
        "Review again. Source, account, service or backup changed."
    );
    rel.id = digest[..16].into();
    if !restore {
        rel.bucket = storage(api, &store, &project)?;
    }
    rel.validate(&a.name)?;
    if !restore {
        api.upload(
            &rel.bucket,
            &format!("{}.json", rel.bundle),
            &bytes,
            account,
        )?;
    }
    submit(api, &name, &current, &project, stack::service(&rel))?;
    Ok(json!({"state":"submitted","stack":name,"account":account,"release":rel.id}))
}

pub fn run(args: &Args, root: &Path) -> Result<()> {
    args.validate()?;
    let api = Cli(&args.profile);
    if args.action == "login" {
        api.login()?;
    }
    let result = execute(&api, args, root)?;
    println!("{result}");
    Ok(())
}
