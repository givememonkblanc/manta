"""Sent to the target over the SSH stdin channel. All paths are user-scoped."""
import base64
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import socket
import subprocess
import sys
import time
import uuid


def write(path, data):
    tmp = path.with_suffix(".new")
    tmp.write_text(json.dumps(data), encoding="utf8")
    for attempt in range(100):
        try:
            os.replace(tmp, path)
            break
        except PermissionError:
            if attempt == 99:
                raise
            time.sleep(0.02)


def read(path):
    return json.loads(path.read_text(encoding="utf8")) if path.exists() else {}


def main(request):
    os.umask(0o077)
    action = request["action"]
    name = request["name"]
    root = Path.home() / ".local/share/manta/cloud" / name
    marker = root / "owner"
    if action == "doctor":
        docker = None
        if request["kind"] == "docker":
            try:
                docker = subprocess.run(["docker", "info"], capture_output=True, timeout=10).returncode == 0
            except (OSError, subprocess.TimeoutExpired):
                docker = False
        existing = marker.is_file() and not root.is_symlink() and marker.read_text() == "manta-cloud-v1"
        previous = read(root / "status.json") if existing else {}
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", request["port"]))
                free = True
            except OSError:
                free = False
        usable = (not root.exists() and free) or (existing and previous.get("port") == request["port"])
        ready = sys.version_info >= (3, 10) and usable and docker is not False
        return {"state": "ready" if ready else "blocked", "existing": existing, "portFree": free,
                "portUsable": usable, "python": sys.version.split()[0], "docker": docker,
                "space": shutil.disk_usage(Path.home()).free // 1048576}
    if action == "deploy" and not root.exists():
        root.mkdir(parents=True)
        marker.write_text("manta-cloud-v1")
    if root.is_symlink() or not marker.is_file() or marker.read_text() != "manta-cloud-v1":
        raise ValueError("No Manta deployment with this name")
    guard = root / "changing"
    if action != "status":
        try:
            guard.mkdir()
        except FileExistsError:
            raise ValueError("Another deployment is changing this service")
    try:
        status = root / "status.json"
        last = read(status)
        alive = time.time() - last.get("checked", 0) < 25 and last.get("state") != "stopped"
        if action == "status":
            if not alive and last.get("state") != "stopped":
                last["state"] = "offline"
            return last
        if action == "remove":
            if last.get("state") != "stopped":
                raise ValueError("Stop the service before removing data")
            for item in root.glob("release-*/config.json"):
                image = read(item).get("image")
                if image:
                    subprocess.run(["docker", "image", "rm", image], capture_output=True, timeout=30)
            for attempt in range(60):
                try:
                    shutil.rmtree(root)
                    break
                except PermissionError:
                    if attempt == 59:
                        raise
                    time.sleep(0.1)
            return {"state": "removed"}
        ticket = uuid.uuid4().hex
        event = {"action": action, "ticket": ticket}
        script = root / "watch.py"
        if action == "deploy":
            config = request["config"]
            if last.get("port") and last["port"] != config["port"]:
                raise ValueError("Use a new service name to change the port")
            release = root / ("release-" + ticket)
            files = release / "files"
            files.mkdir(parents=True)
            try:
                for rel, encoded, executable in request["files"]:
                    path = PurePosixPath(rel)
                    if path.is_absolute() or ".." in path.parts or "\\" in rel or ":" in rel:
                        raise ValueError("Invalid bundle path")
                    target = files / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(base64.b64decode(encoded, validate=True))
                    if executable:
                        target.chmod(0o700)
                config["digest"] = request["digest"]
                if config["kind"] == "docker":
                    config["image"] = "manta-cloud-" + ticket + ":app"
                    subprocess.run(["docker", "build", "--tag", config["image"], "."],
                                   cwd=files, check=True, capture_output=True, timeout=600)
                write(release / "config.json", config)
            except Exception:
                shutil.rmtree(release)
                raise
            event["release"] = release.name
            script.write_text(request["worker"], encoding="utf8")
        elif action == "rollback" and not last.get("previous"):
            raise ValueError("No previous healthy release")
        elif action == "stop" and last.get("state") == "stopped":
            return last
        elif not alive:
            raise ValueError("Supervisor is offline. Redeploy the service first.")
        write(root / "request.json", event)
        if not alive:
            flags = 0
            if os.name == "nt":
                flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
            subprocess.Popen([sys.executable, "-I", str(script)], cwd=root,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             start_new_session=os.name != "nt", creationflags=flags, close_fds=True)
        for _ in range(500):
            data = read(status)
            if data.get("ticket") == ticket:
                return data
            time.sleep(0.2)
        raise TimeoutError("No confirmation. Inspect status before retrying.")
    finally:
        if action != "status" and guard.exists():
            guard.rmdir()


try:
    print(json.dumps(main(req)))  # noqa: F821 - supplied by the transport
except Exception as error:
    sys.exit(str(error))
