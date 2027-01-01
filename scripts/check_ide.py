"""Exercise the packaged CLI and real Manta Desktop bridge, offline and without a user profile."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from urllib.request import build_opener, ProxyHandler, Request


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check(root, desktop, cli):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "MANTA_", "PADO_"))}
    for key in ("HOME", "USERPROFILE", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME",
                "LOCALAPPDATA", "APPDATA", "MANTA_WEBVIEW_DATA_DIR"):
        env[key] = str(root / key)
        Path(env[key]).mkdir()
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0",
               GIT_AUTHOR_NAME="Test", GIT_COMMITTER_NAME="Test",
               GIT_AUTHOR_EMAIL="qa@example.invalid", GIT_COMMITTER_EMAIL="qa@example.invalid")
    repo = root / "sample project"
    repo.mkdir()

    def run(*args, data=None):
        return subprocess.run(args, cwd=repo, env=env, check=True, input=data,
                              stdout=subprocess.PIPE, encoding="utf-8", timeout=30).stdout

    run("git", "init", "-q", "-b", "main")
    run("git", "commit", "-q", "--allow-empty", "-m", "initial")
    info = json.loads(run(cli, "ide-info"))
    require(info["protocol"] == 1 and run(cli, "--version").strip() == "manta " + info["version"],
            "Unexpected IDE protocol or package version")
    require({"docs", "rules", "task", "acp", "codex", "history"} <= set(info["capabilities"]), "Missing CLI feature")
    pado = cli.with_name("pado" + cli.suffix)
    hello = json.loads(run(pado, "api", "/api/hello"))
    require(hello["version"] == info["version"], "Pado and CLI versions differ")
    plan = json.loads(run(cli, "delivery"))
    profile = repo / ".manta-delivery.json"
    profile.write_text(json.dumps({"commands": {"qa": "exit 1"}}), encoding="utf-8")
    changed = json.loads(run(cli, "delivery"))
    require(changed["snapshot"] != plan["snapshot"] and changed["commands"]["qa"] == "exit 1",
            "Untracked delivery settings did not change the review fingerprint")
    profile.unlink()
    require(json.loads(run(cli, "delivery")) == plan, "Reading a plan changed the worktree")
    run(cli, "task", "--help")
    run(cli, "--backend", "codex", "--help")
    init = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}
    reply = json.loads(run(cli, "--backend", "native", "acp", data=json.dumps(init) + "\n"))
    require(reply["id"] == 1 and reply["result"]["protocolVersion"] == 1, "ACP initialization failed")

    require(reply["result"]["agentInfo"]["version"] == info["version"], "ACP version drift")

    # Match the IDE's CLI lookup order. Verify the running process uses this copy, not a PATH fallback.
    shell = shutil.copy2(desktop, root / desktop.name)
    bindir = root / "resources" / "bin"
    bindir.mkdir(parents=True)
    shutil.copy2(cli, bindir / ("manta.exe" if os.name == "nt" else "manta"))
    shutil.copy2(pado, bindir / pado.name)
    store = Path(run(cli, "docs", "path").strip()).resolve()
    require(root in store.parents and repo not in store.parents and repo != store, "Unsafe private store")
    with (root / "server.log").open("wb") as output:
        proc = subprocess.Popen([shell, "--headless", "--config", root / "profile"],
                                cwd=root, env=env, stdout=output)
        try:
            deadline = time.monotonic() + 20
            while True:
                lines = (root / "server.log").read_text(encoding="utf-8").splitlines()
                values = dict(line.split("=", 1) for line in lines if line.startswith("MANTA_DESKTOP_") and "=" in line)
                if values.get("MANTA_DESKTOP_TOKEN"):
                    break
                require(proc.poll() is None and time.monotonic() < deadline, "Desktop did not start")
                time.sleep(0.1)
            opener = build_opener(ProxyHandler({}))

            def rpc(method, *args, scoped=True):
                url = values["MANTA_DESKTOP_URL"] + "rpc/" + method
                payload = [str(repo), *args] if scoped else list(args)
                req = Request(url, json.dumps(payload).encode(),
                              {"Authorization": "Bearer " + values["MANTA_DESKTOP_TOKEN"],
                               "Content-Type": "application/json"})
                with opener.open(req, timeout=20) as response:
                    result = json.load(response)
                require(not result.get("error"), f"{method}: {result.get('error')}")
                return result["result"]

            require(rpc("pado", "/api/history", "root=" + str(repo), scoped=False) == [],
                    "Unexpected history for an unregistered checkout")
            require(rpc("docsList", "") == [], "Expected an empty private store")
            note = "검토 완료 · Manta\n"
            rpc("docsWrite", "check.md", note)
            require((store / "check.md").read_text(encoding="utf-8") == note, "CLI and IDE stores differ")
            require(rpc("docsRead", "check.md")["content"] == note, "Note round-trip failed")
            require(any(item["name"] == "check.md" for item in rpc("docsList", "")), "Missing note")
            project = store
            (project / "places").mkdir(parents=True, exist_ok=True)
            (project / "places" / hello["host"]).write_text(str(repo), encoding="utf-8")
            event = dict(time=123, branch="work", base="main", commits=2, task="Review")
            private = dict(event, host=hello["host"], head="abc", checks=["private output"])
            (project / "ledger.jsonl").write_text(json.dumps(private), encoding="utf-8")
            require(rpc("pado", "/api/history", "root=" + str(repo), scoped=False) == [event],
                    "Missing acceptance or leaked private fields")
            require(rpc("pado", "/api/history", "root=" + str(root), scoped=False) == [],
                    "History leaked across projects")
            rules = rpc("rulesStatus")
            require(all(isinstance(rules[k]["pending"], list) for k in ("global", "project")), "Bad rules status")
            require(not run("git", "status", "--porcelain"), "IDE wrote private files into the project")
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=10)
    print(f"Manta {info['version']} + Desktop: ACP, private documents, rules and Git isolation passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("desktop", type=Path)
    parser.add_argument("cli", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="manta-ide-") as directory:
        check(Path(directory).resolve(), args.desktop.resolve(), args.cli.resolve())
