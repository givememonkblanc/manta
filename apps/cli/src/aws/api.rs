use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{env, fs, io::Write, path::PathBuf, process::Command};
use uuid::Uuid;

pub trait Api {
    fn call(&self, service: &str, op: &str, input: Value) -> Result<Value>;
    fn upload(&self, bucket: &str, key: &str, content: &[u8], account: &str) -> Result<()>;
}

pub struct Cli<'a>(pub &'a str);

struct Temp(PathBuf);
impl Temp {
    fn new(bytes: &[u8]) -> Result<Self> {
        let path = env::temp_dir().join(format!("manta-{}.json", Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        let item = Self(path);
        file.write_all(bytes)?;
        Ok(item)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Cli<'_> {
    fn command(&self) -> Result<Command> {
        let exe = if cfg!(windows) { "aws.exe" } else { "aws" };
        let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
        if cfg!(windows)
            && let Some(p) = env::var_os("ProgramFiles")
        {
            dirs.insert(0, PathBuf::from(p).join("Amazon/AWSCLIV2"));
        }
        let bin = dirs
            .into_iter()
            .filter(|p| p.is_absolute())
            .map(|p| p.join(exe))
            .find(|p| p.is_file())
            .context("Install AWS CLI v2, then sign in with an AWS profile")?;
        let mut c = Command::new(bin);
        c.current_dir(env::temp_dir())
            .args([
                "--profile",
                self.0,
                "--region",
                "us-east-1",
                "--no-cli-pager",
                "--output",
                "json",
            ])
            .env("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true")
            .env("AWS_CLI_AUTO_PROMPT", "off")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env_remove("AWS_ENDPOINT_URL");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x08000000);
        }
        Ok(c)
    }
    pub fn login(&self) -> Result<()> {
        let result = self.command()?.arg("login").output()?;
        ensure!(
            result.status.success(),
            "Sign in using aws login --profile {} in a terminal (recent AWS CLI v2 required)",
            self.0
        );
        Ok(())
    }
}
impl Api for Cli<'_> {
    fn call(&self, service: &str, op: &str, input: Value) -> Result<Value> {
        let data = Temp::new(&serde_json::to_vec(&input)?)?;
        let out = self
            .command()?
            .args([service, op, "--cli-input-json"])
            .arg(format!("file://{}", data.0.display()))
            .output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            if op == "describe-stacks"
                && err.contains("ValidationError")
                && err.contains("does not exist")
            {
                return Ok(json!({"Stacks":[]}));
            }
            let reason = if err.contains("AccessDenied") {
                "check IAM permissions"
            } else if err.contains("No updates are to be performed") {
                "no changes"
            } else if err.contains("ExpiredToken") || service == "sts" {
                "sign in again or check the profile"
            } else if err.contains("ValidationError") {
                "AWS rejected this resource configuration"
            } else {
                "check permissions, session and AWS console events"
            };
            bail!("AWS {service} {op} failed ({reason})")
        }
        if out.stdout.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_slice(&out.stdout)?)
        }
    }
    fn upload(&self, bucket: &str, key: &str, content: &[u8], account: &str) -> Result<()> {
        let file = Temp::new(content)?;
        let out = self
            .command()?
            .args([
                "s3api",
                "put-object",
                "--expected-bucket-owner",
                account,
                "--bucket",
                bucket,
                "--key",
                key,
                "--server-side-encryption",
                "AES256",
                "--body",
            ])
            .arg(&file.0)
            .output()?;
        ensure!(
            out.status.success(),
            "Cannot upload the reviewed release to private S3"
        );
        Ok(())
    }
}
