//! One-shot Raycast extension mailbox. Only a UUID goes in the deep link.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

fn link() -> Option<String> {
    let url = std::env::var("PADO_RAYCAST_DEEPLINK").ok()?;
    let path = url.strip_prefix("raycast://extensions/")?;
    let parts: Vec<_> = path.split('/').collect();
    (parts.len() == 3
        && parts[1..] == ["pado", "ask"]
        && parts.iter().all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }))
    .then_some(url)
}
pub fn configured() -> bool {
    link().is_some()
}
struct Mailbox(PathBuf);
impl Drop for Mailbox {
    fn drop(&mut self) {
        for name in ["request", "claimed", "answer", "pending", "failed"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}
pub fn ask(input: &str, active: &super::Active) -> Result<String> {
    let link=link().context("Install integrations/raycast and set PADO_RAYCAST_DEEPLINK to the copied raycast://extensions/<author>/pado/ask URL")?;
    let id = uuid::Uuid::new_v4().to_string();
    let dir = std::env::home_dir()
        .context("missing home")?
        .join(".pado")
        .join("raycast");
    fs::create_dir_all(&dir)?;
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let path = dir.join(&id);
    builder.create(&path)?;
    let m = Mailbox(path);
    fs::write(m.0.join("request"), input)?;
    let url = format!("{link}?context=%7B%22id%22%3A%22{id}%22%7D");
    let mut opener = if cfg!(windows) {
        let mut cmd = Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").context("missing Windows directory")?)
                .join("System32")
                .join("rundll32.exe"),
        );
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    } else if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else {
        bail!("Raycast requires macOS or Windows")
    };
    ensure!(
        opener.arg(url).status()?.success(),
        "Raycast could not open the extension"
    );
    let start = Instant::now();
    loop {
        ensure!(!active.cancelled(), "Raycast wait cancelled");
        ensure!(
            start.elapsed() < Duration::from_secs(180),
            "Raycast timed out"
        );
        ensure!(
            !m.0.join("failed").exists(),
            "Raycast AI failed. Check the extension and subscription"
        );
        let output = m.0.join("answer");
        if output.is_file() {
            ensure!(
                fs::symlink_metadata(&output)?.is_file() && output.metadata()?.len() <= 1048576,
                "invalid response file"
            );
            return Ok(fs::read_to_string(output)?);
        }
        std::thread::sleep(Duration::from_millis(180));
    }
}
