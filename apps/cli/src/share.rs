//! Only foreground tunnels. The desktop keeps stdin open for the lifetime of the share.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, Instant},
};

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    #[arg(value_parser=["tools","peers","private","quick","login","accounts","preview","publish"])]
    action: String,
    /// Only the selected local HTTP port will be forwarded
    #[arg(long)]
    port: Option<u16>,
    /// Restrict a Quick Tunnel to a single email using Cloudflare's one-time PIN
    #[arg(long)]
    email: Option<String>,
    /// Explicit permission for a foreground share. Press Enter to stop.
    #[arg(long)]
    confirm: bool,
    #[arg(long, default_value = "dist")]
    folder: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    account: Option<String>,
    #[arg(long)]
    digest: Option<String>,
    #[arg(long)]
    snapshot: Option<String>,
}

fn find(tool: &str) -> Option<PathBuf> {
    let exe = format!("{tool}{}", env::consts::EXE_SUFFIX);
    let mut dirs = Vec::new();
    if let Ok(bin) = env::current_exe() {
        dirs.push(bin.with_file_name("providers"));
    }
    if cfg!(windows)
        && let Some(root) = env::var_os("ProgramFiles")
    {
        let root = PathBuf::from(root);
        for sub in ["Tailscale", "cloudflared", "nodejs"] {
            dirs.push(root.join(sub));
        }
    }
    dirs.extend(
        env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute()),
    );
    dirs.into_iter()
        .map(|dir| dir.join(&exe))
        .find(|p| p.is_file())
}

fn command(path: PathBuf) -> Command {
    let mut cmd = Command::new(path);
    cmd.current_dir(env::temp_dir()).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn tailscale() -> Result<Command> {
    Ok(command(find("tailscale").context("TAILSCALE_MISSING")?))
}

fn tail_json(args: &[&str]) -> Result<Value> {
    let out = tailscale()?
        .args(args)
        .output()
        .context("TAILSCALE_OFFLINE")?;
    serde_json::from_slice(&out.stdout).context("TAILSCALE_OFFLINE")
}
fn hostname(s: &str) -> bool {
    s.len() <= 128
        && s.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn devices(data: &Value) -> Result<Value> {
    ensure!(data["BackendState"] == "Running", "TAILSCALE_OFFLINE");
    let mut peers = Vec::new();
    if let Some(map) = data["Peer"].as_object() {
        for peer in map.values() {
            if peer["Online"] != true {
                continue;
            }
            let dns = peer["DNSName"]
                .as_str()
                .unwrap_or_default()
                .trim_end_matches('.');
            let ip = peer["TailscaleIPs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|ip| {
                    ip.parse::<std::net::Ipv4Addr>()
                        .is_ok_and(|a| a.octets()[0] == 100 && (64..128).contains(&a.octets()[1]))
                });
            let addr = if hostname(dns) && dns.ends_with(".ts.net") {
                dns
            } else if let Some(addr) = ip {
                addr
            } else {
                continue;
            };
            let label = peer["HostName"]
                .as_str()
                .filter(|s| hostname(s))
                .unwrap_or(addr);
            peers.push(json!({"alias":addr,"name":label.chars().take(40).collect::<String>()}));
        }
    }
    peers.sort_by(|a, b| a["alias"].as_str().cmp(&b["alias"].as_str()));
    Ok(json!({"peers":peers}))
}

fn allowed_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        && domain.contains('.')
        && hostname(domain)
}
fn endpoint(line: &str, suffix: &str) -> Option<String> {
    for after in line.split("https://").skip(1) {
        let host = after
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '|' | '\x1b'))
            .next()?;
        if hostname(host) && host.ends_with(suffix) {
            return Some(format!("https://{host}"));
        }
    }
    None
}

fn http(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_secs(2);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    if stream.set_read_timeout(Some(timeout)).is_err()
        || stream.set_write_timeout(Some(timeout)).is_err()
    {
        return false;
    }
    let mut head = [0u8; 5];
    write!(
        stream,
        "HEAD / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .is_ok()
        && stream.read_exact(&mut head).is_ok()
        && &head == b"HTTP/"
}
enum Event {
    Stop,
    Line(String),
}
fn read_lines(pipe: impl Read + Send + 'static, tx: Sender<Event>) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if tx.send(Event::Line(line)).is_err() {
                break;
            }
        }
    });
}
struct Tunnel(Child);
impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(a: &Args) -> Result<()> {
    ensure!(a.confirm, "Explicit --confirm required");
    let port = a.port.filter(|p| *p >= 1024).context("Invalid HTTP port")?;
    let private = a.action == "private";
    let dest = format!("http://127.0.0.1:{port}");
    ensure!(http(port), "APP_OFFLINE");
    let mut cmd = if private {
        ensure!(a.email.is_none(), "Private sharing does not use email");
        devices(&tail_json(&["status", "--json"])?)?;
        let current = tail_json(&["serve", "status", "--json"])?;
        ensure!(
            current.is_null() || current.as_object().is_some_and(|o| o.is_empty()),
            "TAILSCALE_BUSY"
        );
        let mut cmd = tailscale()?;
        cmd.args(["serve", "--https=443", &dest]);
        cmd
    } else {
        let mut cmd = command(find("cloudflared").context("CLOUDFLARED_MISSING")?);
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("TUNNEL_")
            {
                cmd.env_remove(key);
            }
        }
        cmd.args(["tunnel", "--no-autoupdate", "--url", &dest]);
        if let Some(email) = &a.email {
            ensure!(allowed_email(email), "Invalid email");
            cmd.args(["--allowed-mail", email]);
        }
        cmd
    };
    let mut tunnel = Tunnel(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?);
    let (tx, rx) = mpsc::channel();
    read_lines(tunnel.0.stdout.take().unwrap(), tx.clone());
    read_lines(tunnel.0.stderr.take().unwrap(), tx.clone());
    let interrupt = tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = interrupt.send(Event::Stop);
        }
    });
    thread::spawn(move || {
        let _ = io::stdin().read(&mut [0u8; 1]);
        let _ = tx.send(Event::Stop);
    });
    let start = Instant::now();
    let mut next_probe = Instant::now() + Duration::from_secs(3);
    let mut published = false;
    let mut connected = private;
    let mut url = None;
    loop {
        ensure!(
            tunnel.0.try_wait()?.is_none(),
            "{}",
            if private {
                "TAILSCALE_SERVE_FAILED"
            } else {
                "QUICK_FAILED"
            }
        );
        if start.elapsed() >= Duration::from_secs(3600) {
            break;
        }
        if !published && start.elapsed() > Duration::from_secs(45) {
            bail!("TUNNEL_TIMEOUT")
        }
        if Instant::now() >= next_probe {
            ensure!(
                TcpStream::connect_timeout(
                    &SocketAddr::from(([127, 0, 0, 1], port)),
                    Duration::from_secs(1)
                )
                .is_ok(),
                "APP_OFFLINE"
            );
            next_probe = Instant::now() + Duration::from_secs(3);
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Event::Line(line)) if !published => {
                if private && line.contains("https://login.tailscale.com/") {
                    bail!("TAILSCALE_ENABLE_SERVE")
                }
                if line.contains("Registered tunnel connection") {
                    connected = true;
                }
                if url.is_none() {
                    url = endpoint(
                        &line,
                        if private {
                            ".ts.net"
                        } else {
                            ".trycloudflare.com"
                        },
                    );
                }
                if connected && let Some(link) = &url {
                    println!(
                        "{}",
                        json!({"state":"active","provider":a.action,"port":port,"url":link,"restricted":a.email.is_some()})
                    );
                    io::stdout().flush()?;
                    published = true;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// Never run the project's Wrangler config, plugins, .env or build hooks.
struct Stage(PathBuf);
impl Stage {
    fn new() -> Result<Self> {
        let path = env::temp_dir().join(format!("manta-workers-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
    fn wrangler(&self) -> Result<Command> {
        let mut cmd = wrangler().context("WRANGLER_MISSING")?;
        cmd.current_dir(&self.0)
            .env("WRANGLER_SEND_METRICS", "false")
            .env("WRANGLER_LOG", "log")
            .env("NO_COLOR", "1")
            .env_remove("CLOUDFLARE_ACCOUNT_ID")
            .env_remove("CLOUDFLARE_API_BASE_URL")
            .env_remove("CF_API_BASE_URL")
            .env_remove("NODE_OPTIONS")
            .env_remove("WRANGLER_DOTENV_PATH")
            .env("CLOUDFLARE_LOAD_DEV_VARS_FROM_DOT_ENV", "false");
        Ok(cmd)
    }
    fn accounts(&self) -> Result<Vec<Value>> {
        let out = self.wrangler()?.args(["whoami", "--json"]).output()?;
        let v = serde_json::from_slice::<Value>(&out.stdout).unwrap_or(Value::Null);
        if v["loggedIn"] == false {
            return Ok(vec![]);
        }
        ensure!(
            out.status.success() && v["loggedIn"] == true,
            "WORKERS_AUTH"
        );
        Ok(v["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let id = a["id"].as_str()?;
                (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| json!({"name":a["name"],"id":id}))
            })
            .collect())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wrangler() -> Option<Command> {
    if let Some(exe) = find("wrangler") {
        return Some(command(exe));
    }
    // Windows npm's .cmd shim requires cmd.exe. Invoke Node with the JS entry point directly.
    let node = find("node")?;
    let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(appdata) = env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }
    if let Some(home) = env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(home).join(".bun/install/global"));
    }
    for dir in dirs {
        let entry = dir.join("node_modules/wrangler/bin/wrangler.js");
        if entry.is_file() {
            let mut cmd = command(node);
            cmd.arg(entry);
            return Some(cmd);
        }
    }
    None
}

fn workers(root: &Path, a: &Args) -> Result<Value> {
    let stage = Stage::new()?;
    if a.action == "login" {
        ensure!(
            stage.wrangler()?.arg("login").output()?.status.success(),
            "WORKERS_AUTH"
        );
    }
    if matches!(a.action.as_str(), "accounts" | "login") {
        return Ok(json!({"accounts":stage.accounts()?}));
    }
    let name = a.name.as_deref().context("Missing Worker name")?;
    ensure!(
        (1..=63).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !name.starts_with('-')
            && !name.ends_with('-'),
        "Invalid Worker name"
    );
    if let Some(id) = a.account.as_deref() {
        ensure!(
            stage.accounts()?.iter().any(|acc| acc["id"] == id),
            "WORKERS_AUTH"
        );
    }
    let head = String::from_utf8(crate::delivery::git(
        root,
        &["rev-parse", "--verify", "HEAD"],
    )?)?;
    let source = crate::delivery::snapshot(root, head.trim())?;
    let files = crate::cloud::files(root, "static", &a.folder)?;
    let config = json!({"name":name,"compatibility_date":"2026-01-01","workers_dev":true,"assets":{"directory":"./public"}});
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(&config, &a.account, &source, &files))?)
    );
    let preview = a.action == "preview";
    if !preview {
        ensure!(
            a.account.is_some()
                && a.digest.as_deref() == Some(&digest)
                && a.snapshot.as_deref() == Some(&source),
            "STALE"
        );
    }
    let mut names = Vec::new();
    for item in files.as_array().context("Invalid assets")? {
        let file = item[0].as_str().context("Missing path")?;
        ensure!(
            !file.split('/').any(|s| s.starts_with('.')),
            "Hidden files are not publishable: {file}"
        );
        let path = stage.0.join("public").join(file);
        fs::create_dir_all(path.parent().context("Bad asset path")?)?;
        fs::write(
            path,
            STANDARD.decode(item[1].as_str().context("Bad asset")?)?,
        )?;
        names.push(file);
    }
    fs::write(stage.0.join("wrangler.json"), serde_json::to_vec(&config)?)?;
    let mut cmd = stage.wrangler()?;
    cmd.args(["deploy", "--config", "wrangler.json"])
        .env("CI", "true");
    if preview {
        cmd.arg("--dry-run");
    }
    if let Some(account) = &a.account {
        cmd.env("CLOUDFLARE_ACCOUNT_ID", account);
    }
    let out = cmd.output()?;
    ensure!(out.status.success(), "WORKERS_DEPLOY_FAILED");
    if preview {
        Ok(
            json!({"state":"review","snapshot":source,"digest":digest,"files":names,"account":a.account}),
        )
    } else {
        let url = endpoint(&String::from_utf8_lossy(&out.stdout), ".workers.dev");
        Ok(json!({"state":"published","url":url,"name":name,"account":a.account}))
    }
}
pub fn run(a: &Args, root: &Path) -> Result<()> {
    let result = match a.action.as_str() {
        "tools" => {
            json!({"tailscale":find("tailscale").is_some(),"quick":find("cloudflared").is_some(),"workers":wrangler().is_some()})
        }
        "peers" => devices(&tail_json(&["status", "--json"])?)?,
        "private" | "quick" => return serve(a),
        "login" | "accounts" | "preview" | "publish" => workers(root, a)?,
        _ => bail!("Unsupported provider"),
    };
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_provider_urls_are_returned() {
        assert_eq!(
            endpoint(
                " | https://abc-123.trycloudflare.com |",
                ".trycloudflare.com"
            )
            .as_deref(),
            Some("https://abc-123.trycloudflare.com")
        );
        assert!(
            endpoint(
                "https://x.trycloudflare.com.evil.example",
                ".trycloudflare.com"
            )
            .is_none()
        );
        assert!(endpoint("https://bad@device.net.ts.net", ".ts.net").is_none());
        assert_eq!(
            endpoint("https://device.net.ts.net/", ".ts.net").as_deref(),
            Some("https://device.net.ts.net")
        );
    }
    #[test]
    fn email_restrictions_cannot_expand_access() {
        assert!(allowed_email("alice+test@example.org"));
        for invalid in [
            "*@example.org",
            "a@b.org,c@d.org",
            "x@a..net",
            "--bad",
            "x\n@b.com",
        ] {
            assert!(!allowed_email(invalid))
        }
    }
    #[test]
    fn peers_only_include_online_hosts_and_no_identities() {
        let data = json!({"BackendState":"Running","Peer":{
            "a":{"Online":true,"HostName":"dev","DNSName":"dev.team.ts.net.","UserID":12,"OS":"windows"},
            "b":{"Online":false,"DNSName":"other.team.ts.net."},
            "c":{"Online":true,"DNSName":"bad host","TailscaleIPs":["10.0.0.2"]},
            "d":{"Online":true,"TailscaleIPs":["100.80.9.1"]}}});
        assert_eq!(
            devices(&data).unwrap(),
            json!({"peers":[{"alias":"100.80.9.1","name":"100.80.9.1"},{"alias":"dev.team.ts.net","name":"dev"}]})
        );
        assert!(devices(&json!({"BackendState":"NeedsLogin"})).is_err());
    }
}
