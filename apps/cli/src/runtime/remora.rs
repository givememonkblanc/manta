use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use rustcode_storage::AppPaths;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

pub const REMORA_CONSOLE_URL: &str = "http://127.0.0.1:8343/console?page=connect";
const REMORA_RELEASE_BASE: &str =
    "https://github.com/givememonkblanc/remora/releases/latest/download";

pub fn remora_release_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        _ => None,
    }
}

fn find_expected_sha256(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == asset && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

async fn compute_file_sha256(path: &Path) -> Result<Option<String>> {
    for (cmd, args) in [("sha256sum", &[][..]), ("shasum", &["-a", "256"][..])] {
        if !super::model_picker::command_exists(cmd) {
            continue;
        }
        let out = tokio::process::Command::new(cmd)
            .args(args)
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .await?;
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(hash) = stdout.split_whitespace().next() {
                return Ok(Some(hash.to_ascii_lowercase()));
            }
        }
    }
    Ok(None)
}

/// Downloads and verifies the latest official Remora release binary into `~/.local/bin/remora`.
pub async fn install_remora_binary() -> Result<PathBuf> {
    if let Some(existing) = find_remora_binary() {
        return Ok(existing);
    }
    let target = remora_release_target().with_context(|| {
        format!(
            "No prebuilt Remora binary for {}/{} — build from https://github.com/givememonkblanc/remora",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .context("Cannot determine HOME directory for ~/.local/bin/remora")?;
    let install_dir = home.join(".local").join("bin");
    fs::create_dir_all(&install_dir)
        .with_context(|| format!("create {}", install_dir.display()))?;

    let asset = format!("remora-{target}.tar.gz");
    let asset_url = format!("{REMORA_RELEASE_BASE}/{asset}");
    let sums_url = format!("{REMORA_RELEASE_BASE}/SHA256SUMS");

    let tmp = std::env::temp_dir().join(format!("manta-remora-install-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp)?;
    let archive_path = tmp.join(&asset);
    let sums_path = tmp.join("SHA256SUMS");

    let result: Result<PathBuf> = async {
        let dl = tokio::process::Command::new("curl")
            .args(["-fsSL", &asset_url, "-o"])
            .arg(&archive_path)
            .stdin(Stdio::null())
            .output()
            .await
            .context("Failed to execute `curl` to download Remora")?;
        anyhow::ensure!(
            dl.status.success(),
            "Failed to download Remora ({asset_url}): {}",
            String::from_utf8_lossy(&dl.stderr).trim()
        );

        let sums_dl = tokio::process::Command::new("curl")
            .args(["-fsSL", &sums_url, "-o"])
            .arg(&sums_path)
            .stdin(Stdio::null())
            .output()
            .await;
        if let Ok(out) = sums_dl
            && out.status.success()
            && let Ok(sums_text) = fs::read_to_string(&sums_path)
            && let Some(expected) = find_expected_sha256(&sums_text, &asset)
            && let Some(actual) = compute_file_sha256(&archive_path).await?
        {
            anyhow::ensure!(
                actual == expected,
                "Remora SHA-256 verification failed (expected {expected}, got {actual})"
            );
        }

        let untar = tokio::process::Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&tmp)
            .stdin(Stdio::null())
            .output()
            .await
            .context("Failed to execute `tar` to extract Remora")?;
        anyhow::ensure!(
            untar.status.success(),
            "Failed to extract Remora archive: {}",
            String::from_utf8_lossy(&untar.stderr).trim()
        );

        let extracted = tmp.join("remora");
        anyhow::ensure!(extracted.is_file(), "Remora binary missing from archive");

        let dest = install_dir.join("remora");
        let staged = install_dir.join(format!(".remora.tmp.{}", Uuid::new_v4().simple()));
        fs::copy(&extracted, &staged)
            .with_context(|| format!("copy Remora to {}", staged.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&staged, &dest)
            .with_context(|| format!("install Remora at {}", dest.display()))?;
        Ok(dest)
    }
    .await;

    let _ = fs::remove_dir_all(&tmp);
    result
}

#[derive(Debug, Clone)]
pub struct RemoraConsoleInfo {
    pub url: String,
    pub one_time: bool,
    pub started_now: bool,
    pub has_models: bool,
}

pub fn remora_dir(paths: &AppPaths) -> PathBuf {
    paths.config_dir.with_file_name("remora")
}

pub fn find_remora_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("remora");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let local_bin = home.join(".local").join("bin").join("remora");
    local_bin.is_file().then_some(local_bin)
}

fn write_secret_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}

fn ensure_key_file(path: &Path) -> Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let key = format!("{}{}\n", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    write_secret_file(path, &key)
}

/// Ensures `~/.config/remora/router.json` and local operator/manta keys exist without
/// overwriting an existing installation.
pub fn ensure_remora_config(paths: &AppPaths) -> Result<PathBuf> {
    let dir = remora_dir(paths);
    let cfg_path = dir.join("router.json");
    if cfg_path.is_file() {
        return Ok(cfg_path);
    }
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }

    let op_key = dir.join("operator.key");
    let manta_key = dir.join("manta.key");
    ensure_key_file(&op_key)?;
    ensure_key_file(&manta_key)?;

    let state_dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join(".local").join("state").join("remora"))
        .unwrap_or_else(|| paths.data_dir.with_file_name("remora"));
    fs::create_dir_all(&state_dir)?;
    let state_file = state_dir.join("ledger.sqlite");

    let doc = json!({
        "port": 8343,
        "tokenFile": op_key,
        "stateFile": state_file,
        "customerKeyFiles": {
            "manta": manta_key,
        },
        "models": [],
        "aliases": {},
        "rules": {}
    });
    write_secret_file(
        &cfg_path,
        &format!("{}\n", serde_json::to_string_pretty(&doc)?),
    )?;
    Ok(cfg_path)
}

fn decode_chunked(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some((len_hex, after)) = rest.split_once("\r\n") {
        let Ok(len) = usize::from_str_radix(len_hex.trim().split(';').next().unwrap_or(""), 16)
        else {
            break;
        };
        if len == 0 || after.len() < len {
            break;
        }
        out.push_str(&after[..len]);
        rest = after[len..].strip_prefix("\r\n").unwrap_or(&after[len..]);
    }
    out
}

fn parse_http_response(raw: &str) -> Option<(u16, String)> {
    let (head, body) = raw.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let decoded = if chunked {
        decode_chunked(body)
    } else {
        body.to_owned()
    };
    Some((status, decoded))
}

async fn loopback_http(method: &str, path: &str, bearer: Option<&str>) -> Option<(u16, String)> {
    let mut stream = tokio::time::timeout(
        Duration::from_millis(450),
        TcpStream::connect("127.0.0.1:8343"),
    )
    .await
    .ok()?
    .ok()?;
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:8343\r\nConnection: close\r\nContent-Length: 0\r\n"
    );
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    tokio::time::timeout(Duration::from_millis(450), stream.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_millis(600), stream.read_to_end(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    parse_http_response(&text)
}

fn read_local_key(dir: &Path, file: &str) -> Option<String> {
    let key = fs::read_to_string(dir.join(file)).ok()?;
    let key = key.trim();
    (key.len() >= 24 && key.bytes().all(|b| b.is_ascii_graphic())).then(|| key.to_owned())
}

/// Ensures local Remora is reachable (starting it in the background if installed) and
/// returns a short-lived one-click console URL when the local operator key is present.
pub async fn prepare_remora_console(paths: &AppPaths) -> std::result::Result<RemoraConsoleInfo, String> {
    let mut started_now = false;
    let healthy = loopback_http("GET", "/healthz", None)
        .await
        .is_some_and(|(code, _)| code == 200);

    if !healthy {
        let Some(bin) = find_remora_binary() else {
            return Err(
                "Remora가 실행 중이 아니며 `remora` 바이너리를 찾지 못했습니다 (`PATH` 또는 `~/.local/bin/remora`).".into(),
            );
        };
        let cfg_path = ensure_remora_config(paths)
            .map_err(|e| format!("Remora 초기 설정 생성 실패: {e:#}"))?;
        Command::new(&bin)
            .arg("route")
            .arg(&cfg_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Remora 자동 시작 실패 ({}): {e}", bin.display()))?;
        let mut ready = false;
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if loopback_http("GET", "/healthz", None)
                .await
                .is_some_and(|(code, _)| code == 200)
            {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err("Remora 서버가 127.0.0.1:8343 에서 응답하지 않습니다.".into());
        }
        started_now = true;
    }

    let dir = remora_dir(paths);
    let op_key = read_local_key(&dir, "operator.key");
    let manta_key = read_local_key(&dir, "manta.key");

    let has_models = if let Some(tok) = manta_key.as_deref().or(op_key.as_deref()) {
        loopback_http("GET", "/v1/models", Some(tok))
            .await
            .filter(|(code, _)| *code == 200)
            .and_then(|(_, body)| serde_json::from_str::<Value>(&body).ok())
            .and_then(|v| v["data"].as_array().map(|a| !a.is_empty()))
            .unwrap_or(false)
    } else {
        false
    };

    if let Some(tok) = op_key.as_deref()
        && let Some((200, body)) = loopback_http("POST", "/admin/login-link", Some(tok)).await
        && let Ok(val) = serde_json::from_str::<Value>(&body)
        && let Some(url) = val["url"].as_str()
    {
        return Ok(RemoraConsoleInfo {
            url: url.to_owned(),
            one_time: true,
            started_now,
            has_models,
        });
    }

    Ok(RemoraConsoleInfo {
        url: REMORA_CONSOLE_URL.to_owned(),
        one_time: false,
        started_now,
        has_models,
    })
}

pub fn format_console_notice(info: &RemoraConsoleInfo) -> String {
    let started = if info.started_now {
        " (started locally)"
    } else {
        ""
    };
    let ttl = if info.one_time {
        " · 60s link"
    } else {
        ""
    };
    if !info.has_models {
        format!(
            "Remora setup{started}: connect an API key in `/login` or open the console{ttl}\n{}",
            info.url
        )
    } else {
        format!(
            "Remora Console{started}{ttl}: {}",
            info.url
        )
    }
}

fn form_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn loopback_post_form(
    path: &str,
    body: &str,
    cookie: Option<&str>,
) -> Option<(u16, String, String)> {
    let mut stream = tokio::time::timeout(
        Duration::from_millis(450),
        TcpStream::connect("127.0.0.1:8343"),
    )
    .await
    .ok()?
    .ok()?;
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8343\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: {c}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    tokio::time::timeout(Duration::from_millis(600), stream.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_millis(1200), stream.read_to_end(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    let (head, resp_body) = text.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    Some((status, head.to_owned(), resp_body.to_owned()))
}

/// Syncs an API key saved in Manta `/login` directly into the local Remora router
/// so users do not need to open a browser just to paste their key twice.
pub async fn sync_api_key_to_remora(paths: &AppPaths, provider: &str, api_key: &str) -> bool {
    let prov = provider.trim().to_ascii_lowercase();
    if !matches!(prov.as_str(), "openai" | "anthropic" | "gemini") || api_key.trim().is_empty() {
        return false;
    }
    if !super::model_picker::remora_is_reachable().await {
        return false;
    }
    let dir = remora_dir(paths);
    let Some(op_key) = read_local_key(&dir, "operator.key") else {
        return false;
    };
    let login_body = format!("token={}", form_encode(&op_key));
    let Some((login_status, login_head, _)) =
        loopback_post_form("/console/login", &login_body, None).await
    else {
        return false;
    };
    if !(200..400).contains(&login_status) {
        return false;
    }
    let cookie = login_head.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("set-cookie:") {
            let val = line.split_once(':')?.1.trim();
            Some(val.split(';').next()?.trim().to_owned())
        } else {
            None
        }
    });
    let Some(cookie) = cookie else {
        return false;
    };
    let body = format!(
        "provider={}&api_key={}",
        form_encode(&prov),
        form_encode(api_key.trim())
    );
    loopback_post_form("/console/providers", &body, Some(&cookie))
        .await
        .is_some_and(|(code, _, _)| (200..400).contains(&code))
}

pub async fn open_or_copy_remora_console(
    paths: &AppPaths,
    open_browser: bool,
) -> std::result::Result<String, String> {
    let mut installed_msg = None;
    if find_remora_binary().is_none()
        && !super::model_picker::remora_is_reachable().await
    {
        let bin = install_remora_binary()
            .await
            .map_err(|e| format!("Remora auto-install failed: {e:#}"))?;
        installed_msg = Some(format!("Installed Remora ({}).", bin.display()));
    }
    let info = prepare_remora_console(paths).await?;
    let mut notes = Vec::new();
    if let Some(m) = installed_msg {
        notes.push(m);
    }
    notes.push(format_console_notice(&info));
    if open_browser {
        match crate::runtime::doctor::open_url_in_browser(&info.url) {
            Ok(_) => notes.push("Opened in browser (link also copied).".to_string()),
            Err(_) => {
                if crate::runtime::doctor::copy_to_clipboard(&info.url).is_ok() {
                    notes.push("Link copied to clipboard — paste in your browser.".to_string());
                }
            }
        }
    } else if crate::runtime::doctor::copy_to_clipboard(&info.url).is_ok() {
        notes.push("Link copied to clipboard.".to_string());
    }
    Ok(notes.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_remora_config_bootstraps_once_with_0600_keys() {
        let base = std::env::temp_dir().join(format!("manta-remora-boot-{}", Uuid::new_v4()));
        let paths = AppPaths {
            config_dir: base.join("rustcode"),
            data_dir: base.join("data"),
        };
        let cfg_path = ensure_remora_config(&paths).unwrap();
        assert!(cfg_path.is_file());
        let doc: Value = serde_json::from_slice(&fs::read(&cfg_path).unwrap()).unwrap();
        assert_eq!(doc["port"], 8343);
        assert_eq!(doc["models"].as_array().unwrap().len(), 0);
        assert!(doc["customerKeyFiles"]["manta"].is_string());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = remora_dir(&paths);
            for name in ["operator.key", "manta.key", "router.json"] {
                let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }

        // Calling again must preserve existing config verbatim.
        fs::write(&cfg_path, "{\"port\":8343,\"sentinel\":true}\n").unwrap();
        let second = ensure_remora_config(&paths).unwrap();
        assert_eq!(second, cfg_path);
        assert!(fs::read_to_string(&cfg_path).unwrap().contains("sentinel"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_http_response_handles_plain_and_chunked() {
        let plain = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        assert_eq!(
            parse_http_response(plain),
            Some((200, "{\"ok\":true}".to_owned()))
        );
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nb\r\n{\"ok\":true}\r\n0\r\n\r\n";
        assert_eq!(
            parse_http_response(chunked),
            Some((200, "{\"ok\":true}".to_owned()))
        );
    }

    #[test]
    fn parses_expected_sha256_for_remora_asset() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  remora-x86_64-unknown-linux-gnu.tar.gz\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  remora-aarch64-apple-darwin.tar.gz\n";
        assert_eq!(
            find_expected_sha256(sums, "remora-x86_64-unknown-linux-gnu.tar.gz").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(find_expected_sha256(sums, "other.tar.gz"), None);
    }
}
