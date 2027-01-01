//! Foreground adapters. No account setup, provider override, shell interpolation
//! or discovery of credentials. Untrusted prompts are data, never CLI options.
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

macro_rules! engines {
    ($($variant:ident => ($key:literal, $label:literal, $help:literal $(, $alias:literal)?)),+ $(,)?) => {
        #[derive(Debug,Clone,Copy,PartialEq,Eq,ValueEnum,serde::Serialize,serde::Deserialize)]
        pub enum Worker {
            $(#[serde(rename=$key)] #[value(name=$key $(, alias=$alias)?)] $variant),+
        }
        impl Worker {
            pub fn name(self)->&'static str {match self {$(Self::$variant=>$key),+}}
            pub fn label(self)->&'static str {match self {$(Self::$variant=>$label),+}}
            pub fn reference(self)->&'static str {match self {$(Self::$variant=>$help),+}}
        }
    }
}
engines! {
    Codex=>("codex","Codex","exec --json | exec resume ID | fork ID | review"),
    Claude=>("claude","Claude Code","-p | --resume ID | --fork-session | import codex --dry-run | agents --json"),
    Opencode=>("opencode","OpenCode","run | run --session ID | export ID | import FILE | stats"),
    Agy=>("agy","Antigravity","-p | --conversation ID | usage --json | conversations compact --dry-run","antigravity"),
    Pi=>("pi","Pi","--print | --session ID | --fork ID | --mode rpc"),
    Hermes=>("hermes","Hermes Agent","chat -Q --query-file - | --resume ID | --in DIR --continue"),
    Openclaw=>("openclaw","OpenClaw","agent --session-id ID --message-file - | agent --json"),
    Dsh=>("dsh","DeepSeek Harness","--profile headless | --profile tui --resume ID","deepseek-harness"),
    Raycast=>("raycast","Raycast AI","Pado Ask extension | AI.ask (text only)"),
    Copilot=>("copilot","GitHub Copilot","-p | --resume=ID | instruction list --json"),
    Cursor=>("cursor-agent","Cursor CLI","--print | --mode=ask | --mode=plan | --resume=ID","cursor"),
    Kiro=>("kiro-cli","Kiro CLI","chat --no-interactive | chat --resume-id ID | chat --resume-picker","kiro"),
    Cline=>("cline","Cline","--json | history | schedule --help"),
    Aider=>("aider","Aider","--message-file FILE | --restore-chat-history | --no-auto-commits"),
    Gemini=>("gemini","Gemini CLI","-p | --list-sessions | --resume ID"),
    Goose=>("goose","goose","run -i - | session list --format json | session --resume --session-id ID"),
    Qwen=>("qwen","Qwen Code","-p | --output-format stream-json | --include-partial-messages"),
    Amp=>("amp","Amp","-x | --stream-json | threads continue -x"),
    Auggie=>("auggie","Auggie","--print | --mode stream | --mode json"),
    Crush=>("crush","Crush","run | run --session ID | run --continue"),
    Kilo=>("kilo","Kilo Code","run | run --session ID --fork | run --session ID --cloud-fork"),
    Kimi=>("kimi","Kimi Code","--prompt --stdin | --session ID | --continue"),
    Droid=>("droid","Factory Droid","exec | exec --session-id ID | exec --output-format stream-jsonrpc"),
    Openhands=>("openhands","OpenHands","--headless -t | --resume ID | acp"),
}

use Worker::*;

impl Worker {
    pub fn native(self) -> bool {
        matches!(self, Codex | Claude | Opencode | Agy)
    }
    pub fn review(self) -> bool {
        self.native() || matches!(self, Pi | Cursor | Droid)
    }
    pub fn requires_write(self) -> bool {
        !self.review() && self != Raycast
    }
    pub fn via_arg(self) -> bool {
        matches!(
            self,
            Copilot | Dsh | Aider | Droid | Openhands | Gemini | Qwen | Auggie | Cursor
        )
    }
    fn key(self) -> String {
        format!(
            "PADO_AGENT_{}",
            self.name().replace('-', "_").to_ascii_uppercase()
        )
    }

    // A trusted, explicit path also handles renamed executables and npm
    // entry points. Never pass a prompt through a .cmd or PowerShell shim.
    pub fn program(self) -> Option<PathBuf> {
        if let Some(path) = env::var_os(self.key()) {
            let path = PathBuf::from(path);
            return (path.is_absolute() && path.is_file()).then_some(path);
        }
        if self == Raycast {
            return None;
        }
        find(self.name())
    }
    pub fn installed(self) -> bool {
        self.program().is_some() || (self == Raycast && super::raycast::configured())
    }
    pub fn executable(self) -> Result<Command> {
        let path=self.program().with_context(||format!("{} unavailable. Install it on PATH or set {} to its absolute executable or Node script.",self.label(),self.key()))?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        ensure!(
            !matches!(&*ext, "bat" | "cmd" | "ps1"),
            "Use the native executable or its Node entry point, not a shell wrapper"
        );
        if matches!(&*ext, "js" | "mjs" | "cjs") {
            let mut cmd = Command::new(find("node").context("Node is not on PATH")?);
            cmd.arg(path);
            return Ok(cmd);
        }
        Ok(Command::new(path))
    }
    pub fn catalog(self) -> Value {
        let transport = match self {
            Codex | Claude => "jsonl",
            Opencode | Agy => "acp",
            Raycast => "extension",
            _ if self.via_arg() => "argv",
            _ => "stdin",
        };
        json!({"engine":self.name(),"label":self.label(),"installed":self.installed(),
            "managed":true,"transport":transport,"tracking":matches!(self,Codex|Claude),
            "team":self.native(),"verify":self.review(),"requiresWrite":self.requires_write(),
            "canWrite":self!=Raycast,"pathVariable":self.key()})
    }
    pub fn prepare(self, cmd: &mut Command, write: bool, input: &mut String) -> Result<()> {
        ensure!(
            write || !self.requires_write(),
            "{} uses its own permissions. Explicitly allow workspace access with --write",
            self.label()
        );
        ensure!(!write || self != Raycast, "Raycast supports text only");
        match self {
            Pi => {
                cmd.args(["--print", "--no-session"]);
                if !write {
                    cmd.args(["--no-extensions", "--tools", "read,grep,find,ls"]);
                }
            }
            Hermes => {
                cmd.args(["chat", "-Q", "--query-file", "-"]);
            }
            Openclaw => {
                cmd.args([
                    "agent",
                    "--session-id",
                    &uuid::Uuid::new_v4().to_string(),
                    "--message-file",
                    "-",
                ]);
            }
            Dsh => {
                cmd.args(["--profile", "headless"]);
            }
            Raycast => {}
            Copilot => {
                cmd.arg("-p");
            }
            Cursor => {
                cmd.arg("--print");
                if !write {
                    cmd.arg("--mode=ask");
                }
            }
            Kiro => {
                cmd.args(["chat", "--no-interactive"]);
            }
            Cline => {
                cmd.args(["--json", "--auto-approve", "false"]);
            }
            Aider => {
                cmd.args(["--no-auto-commits", "--message"]);
            }
            Gemini | Qwen => {
                cmd.arg("-p");
            }
            Goose => {
                cmd.args(["run", "--no-session", "-i", "-"]);
            }
            Amp => {
                cmd.arg("-x");
            }
            Auggie => {
                cmd.arg("--print");
            }
            Crush => {
                cmd.args(["run", "--quiet"]);
            }
            Kilo => {
                cmd.arg("run");
            }
            Kimi => {
                cmd.args(["--prompt", "--stdin"]);
            }
            Droid => {
                cmd.arg("exec");
                if write {
                    cmd.args(["--auto", "low"]);
                }
            }
            Openhands => {
                cmd.args(["--headless", "-t"]);
            }
            _ => anyhow::bail!("unexpected adapter"),
        }
        if self.via_arg() {
            // Prompt is one positional argument. Prefix prevents flag parsing
            // even when the original request starts with an option.
            ensure!(!input.contains('\0'), "prompt cannot contain NUL");
            let prompt = format!("Pado task:\n{input}");
            ensure!(
                !cfg!(windows) || prompt.encode_utf16().count() < 15000,
                "prompt too long for a Windows argument; shorten it or use a stdin agent"
            );
            cmd.arg(prompt);
            input.clear();
        }
        Ok(())
    }
}

fn find(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|dir| dir.join(format!("{name}{}", env::consts::EXE_SUFFIX)))
        .find(|p| is_file(p))
}
fn is_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}
