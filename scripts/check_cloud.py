"""Offline regression test with a uniquely named, disposable loopback deployment."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import uuid
from urllib.request import ProxyHandler, build_opener


def check(cli, docker, loopback):
    name = "qa-" + uuid.uuid4().hex[:14]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        subprocess.run(["git", "init", "-q"], cwd=tmp, check=True)
        (root / "dist").mkdir()
        index = root / "dist/index.html"
        index.write_text("first")
        if docker:
            (root / "Dockerfile").write_text(
                "FROM python:3.12-alpine\nCOPY dist /site\nWORKDIR /site\n"
                'CMD ["python3","-m","http.server","8080"]\n')
        subprocess.run(["git", "add", "."], cwd=tmp, check=True)
        subprocess.run(["git", "-c", "user.name=QA", "-c", "user.email=qa@example.invalid",
                        "commit", "-qm", "fixture"], cwd=tmp, check=True)
        args = ["--host", "manta-ci-loopback" if loopback else "local", "--name", name, "--port", str(port), "--probe", "/index.html",
                "--kind", "docker" if docker else "static"]

        def invoke(action, *other, reject=False):
            response = subprocess.run([cli, "cloud", action, *args, *other], cwd=root,
                                      capture_output=True, text=True, timeout=220)
            if reject:
                assert response.returncode != 0
                return
            if response.returncode:
                raise RuntimeError(response.stderr[-500:])
            return json.loads(response.stdout)

        def deploy():
            p = invoke("preview")
            result = invoke("deploy", "--digest", p["digest"], "--snapshot", p["snapshot"])
            assert result["accepted"] and result["digest"] == p["digest"], result
            return result

        def get():
            opener = build_opener(ProxyHandler({}))
            with opener.open(f"http://127.0.0.1:{port}/index.html", timeout=4) as response:
                return response.read().decode()

        def wait_event(event):
            for _ in range(90):
                data = invoke("status")
                if any(row["event"] == event for row in data.get("events", [])):
                    return data
                time.sleep(1)
            raise AssertionError(data)

        assert invoke("doctor")["state"] == "ready"
        preview = invoke("preview")
        index.write_text("changed")
        invoke("deploy", "--digest", preview["digest"], "--snapshot", preview["snapshot"], reject=True)
        index.write_text("first")
        try:
            deploy()
            assert get() == "first"
            index.write_text("second")
            result = deploy()
            assert get() == "second"
            if docker:
                cid = subprocess.check_output(["docker", "ps", "-q", "--filter",
                    "label=manta.release=" + result["active"]], text=True).strip()
                assert cid and "\n" not in cid
                subprocess.run(["docker", "stop", "-t", "1", cid], check=True)
                wait_event("recovered")
                assert get() == "second"
                assert invoke("rollback")["accepted"] and get() == "first"
            else:
                live = Path.home() / ".local/share/manta/cloud" / name / result["active"] / "files/index.html"
                # Windows may still have the file open for the preceding HTTP request.
                deadline = time.monotonic() + 3
                while True:
                    try:
                        live.rename(live.with_suffix(".offline"))
                        break
                    except PermissionError as error:
                        if getattr(error, "winerror", None) != 32 or time.monotonic() >= deadline:
                            raise
                        time.sleep(0.05)
                wait_event("automatic-rollback")
                assert get() == "first"
            print("Reviewed artifacts, two deployments, independent health checks and recovery passed", args[-1])
        finally:
            if (Path.home() / ".local/share/manta/cloud" / name / "owner").is_file():
                assert invoke("stop")["state"] == "stopped"
                assert invoke("remove")["state"] == "removed"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("cli", type=Path)
    parser.add_argument("--docker", action="store_true")
    parser.add_argument("--loopback-ssh", action="store_true")
    args = parser.parse_args()
    check(args.cli.resolve(), args.docker, args.loopback_ssh)
