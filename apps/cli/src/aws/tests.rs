use super::*;
use std::{cell::RefCell, fs, process::Command};

const ACCOUNT: &str = "123456789012";
struct Mock {
    project: String,
    release: RefCell<Option<Release>>,
    writes: RefCell<Vec<String>>,
    dns_busy: bool,
}
impl Api for Mock {
    fn call(&self, _: &str, op: &str, input: Value) -> Result<Value> {
        Ok(match op {
            "get-caller-identity" => json!({"Account":ACCOUNT}),
            "describe-stacks" => {
                let mut data = json!({"StackStatus":"CREATE_COMPLETE","StackId":"arn:stack","Tags":[
                    {"Key":"ManagedBy","Value":"manta-v1"},{"Key":"MantaProject","Value":self.project}]});
                if input["StackName"] == "manta-files-tasks" {
                    data["Outputs"] =
                        json!([{"OutputKey":"Bucket","OutputValue":"private-artifacts"}]);
                } else if let Some(rel) = self.release.borrow().as_ref() {
                    data["Outputs"] = json!([{"OutputKey":"Database","OutputValue":"db-original"},
                        {"OutputKey":"Release","OutputValue":serde_json::to_string(rel)?}]);
                } else {
                    return Ok(json!({"Stacks":[]}));
                }
                json!({"Stacks":[data]})
            }
            "describe-managed-prefix-lists" => {
                json!({"PrefixLists":[{"PrefixListId":"pl-11111111"}]})
            }
            "list-hosted-zones" => {
                json!({"HostedZones":[{"Name":"example.org.","Config":{"PrivateZone":false},"Id":"/hostedzone/Z1"}]})
            }
            "list-resource-record-sets" => {
                if self.dns_busy {
                    json!({"ResourceRecordSets":[{"Name":"tasks.example.org.","Type":"A"}]})
                } else {
                    json!({"ResourceRecordSets":[]})
                }
            }
            "describe-db-snapshots" => json!({"DBSnapshots":[
                {"DBInstanceIdentifier":"db-original","DBSnapshotIdentifier":"rds:night","Engine":"postgres","Encrypted":true,"Status":"available","SnapshotType":"automated"},
                {"DBInstanceIdentifier":"db-other","DBSnapshotIdentifier":"other","Engine":"postgres","Encrypted":true,"Status":"available","SnapshotType":"manual"}]}),
            "create-db-snapshot" => {
                self.writes.borrow_mut().push(op.into());
                json!({})
            }
            "create-stack" | "update-stack" => {
                self.writes.borrow_mut().push(op.into());
                let t: Value = serde_json::from_str(text(&input, "TemplateBody")?)?;
                let rel: Release = serde_json::from_str(text(&t["Outputs"]["Release"], "Value")?)?;
                let r = &t["Resources"];
                let db = &r[&rel.db_key];
                assert_eq!(db["DeletionPolicy"], "Retain");
                assert_eq!(db["Properties"]["PubliclyAccessible"], false);
                assert_eq!(db["Properties"]["BackupRetentionPeriod"], 7);
                assert_eq!(r["Dns"]["Properties"]["HostedZoneId"], "Z1");
                assert_eq!(
                    r["Edge"]["Properties"]["DistributionConfig"]["DefaultCacheBehavior"]["ViewerProtocolPolicy"],
                    "redirect-to-https"
                );
                assert!(r[format!("Server{}", rel.id)]["CreationPolicy"].is_object());
                if !rel.restore.is_empty() {
                    assert_eq!(db["Properties"]["DBSnapshotIdentifier"], "rds:night");
                    assert!(db["Properties"]["MasterUserPassword"].is_null());
                }
                self.release.replace(Some(rel));
                json!({})
            }
            _ => bail!("unexpected {op}"),
        })
    }
    fn upload(&self, bucket: &str, key: &str, bytes: &[u8], account: &str) -> Result<()> {
        assert_eq!(account, ACCOUNT);
        assert_eq!(bucket, "private-artifacts");
        assert_eq!(key, format!("{}.json", hash(bytes)));
        self.writes.borrow_mut().push("upload".into());
        Ok(())
    }
}

fn args() -> Args {
    Args {
        action: "plan".into(),
        name: "tasks".into(),
        profile: "default".into(),
        kind: "docker".into(),
        domain: "tasks.example.org".into(),
        folder: "dist".into(),
        internal: 8080,
        probe: "/".into(),
        postgres: true,
        account: Some(ACCOUNT.into()),
        approve: None,
        backup_id: None,
    }
}

#[test]
fn account_release_and_recovery_are_bound_to_the_review() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("manta-aws-{}", Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let file = dir.join("Dockerfile");
    fs::write(&file, "FROM scratch")?;
    for cmd in [
        vec!["init", "-q"],
        vec!["add", "Dockerfile"],
        vec![
            "-c",
            "user.name=QA",
            "-c",
            "user.email=qa@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "demo",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&dir)
                .args(cmd)
                .status()?
                .success()
        );
    }
    let mut api = Mock {
        project: hash(git(&dir, &["rev-list", "--max-parents=0", "HEAD"])?),
        release: RefCell::new(None),
        writes: RefCell::new(vec![]),
        dns_busy: true,
    };
    let mut a = args();
    assert!(execute(&api, &a, &dir).is_err());
    api.dns_busy = false;
    let plan = execute(&api, &a, &dir)?;
    a.approve = Some(text(&plan, "digest")?.into());
    a.action = "apply".into();
    fs::write(&file, "FROM changed")?;
    assert!(execute(&api, &a, &dir).is_err());
    fs::write(&file, "FROM scratch")?;
    a.account = Some("000000000000".into());
    assert!(execute(&api, &a, &dir).is_err());
    assert!(api.writes.borrow().is_empty());
    a.account = Some(ACCOUNT.into());
    execute(&api, &a, &dir)?;
    let before = api.release.borrow().clone().unwrap();
    assert!(execute(&api, &a, &dir).is_err());
    a.action = "status".into();
    assert_eq!(
        execute(&api, &a, &dir)?["backups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    a.action = "backup".into();
    assert!(execute(&api, &a, &dir).is_err());
    a.approve = Some("db-original".into());
    execute(&api, &a, &dir)?;
    a.action = "restore-plan".into();
    a.backup_id = Some("other".into());
    assert!(execute(&api, &a, &dir).is_err());
    a.backup_id = Some("rds:night".into());
    a.approve = Some(text(&execute(&api, &a, &dir)?, "digest")?.into());
    a.action = "restore".into();
    execute(&api, &a, &dir)?;
    let after = api.release.borrow().clone().unwrap();
    assert_ne!(before.db_key, after.db_key);
    assert_eq!(before.bundle, after.bundle);
    assert_eq!(
        &*api.writes.borrow(),
        &[
            "upload",
            "create-stack",
            "create-db-snapshot",
            "update-stack"
        ]
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn reject_shell_metacharacters_and_ambiguous_names() {
    let mut a = args();
    for path in ["//other", "/foo'", "/\n", "/$(echo)"] {
        a.probe = path.into();
        assert!(a.validate().is_err());
    }
    assert!(!valid_domain("evil..org"));
    assert!(!valid_domain("bad'host.org"));
    assert!(valid_domain("manta.example.com"));
    assert_eq!(
        stack::store()["Resources"]["Artifacts"]["Properties"]["PublicAccessBlockConfiguration"]["BlockPublicPolicy"],
        true
    );
}
