//! Offline adapter test. No provider account, DNS or external connection.
#![cfg(unix)]
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    thread,
};

#[test]
fn foreground_shares_cover_private_and_restricted_links() {
    let dir = std::env::temp_dir().join(format!("share-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    for (tool, script) in [
        (
            "tailscale",
            r#"#!/bin/sh
if [ "$1" = "status" ]; then echo '{"BackendState":"Running","Peer":{}}'; exit; fi
if [ "$2" = "status" ]; then echo '{}'; exit; fi
[ "$1" = "serve" ] && [ "$2" = "--https=443" ] || exit 2
echo 'https://desktop.demo.ts.net/'
exec /bin/sleep 20
"#,
        ),
        (
            "cloudflared",
            r#"#!/bin/sh
[ "$1" = "tunnel" ] && [ "$5" = "--allowed-mail" ] && [ "$6" = "test@example.invalid" ] || exit 2
echo 'https://demo.trycloudflare.com' >&2
echo 'Registered tunnel connection' >&2
exec /bin/sleep 20
"#,
        ),
    ] {
        let path = dir.join(tool);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port().to_string();
    let reader = server.try_clone().unwrap();
    let listener = thread::spawn(move || {
        for mut stream in reader.incoming().take(2).flatten() {
            let _ = stream.read(&mut [0; 512]).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        }
    });
    for op in ["private", "quick"] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_manta"));
        cmd.env("PATH", &dir)
            .args(["share", op, "--confirm", "--port", &port]);
        if op == "quick" {
            cmd.args(["--email", "test@example.invalid"]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        let result: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(result["provider"], op);
        assert_eq!(result["restricted"], op == "quick");
        assert!(!line.contains("example.invalid"));
    }
    listener.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}
