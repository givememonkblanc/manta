"""One independent supervisor per service, running on the destination machine."""
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent
STATUS = ROOT / "status.json"


def read(path):
    return json.loads(path.read_text(encoding="utf8")) if path.exists() else {}


def lock():
    handle = (ROOT / "running").open("a+b")
    if os.name == "nt":
        import msvcrt
        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return handle


def docker(*args):
    return subprocess.run(["docker", *args], capture_output=True, timeout=15, text=True)


class Service:
    def __init__(self):
        self.state = read(STATUS)
        self.child = None
        self.container = None
        self.config = {}
        self.failures = 0
        self.restarts = []

    def save(self, state=None, event=None):
        if state:
            self.state["state"] = state
        if event:
            events = self.state.get("events", [])
            self.state["events"] = (events + [{"time": int(time.time()), "event": event}])[-20:]
        self.state["checked"] = int(time.time())
        self.state["worker"] = self.child.pid if self.child else None
        tmp = ROOT / "status.tmp"
        tmp.write_text(json.dumps(self.state), encoding="utf8")
        # Windows readers may briefly hold the destination without FILE_SHARE_DELETE.
        for attempt in range(100):
            try:
                os.replace(tmp, STATUS)
                break
            except PermissionError:
                if attempt == 99:
                    raise
                time.sleep(0.02)

    def probe(self):
        try:
            if self.child and self.child.poll() is not None:
                return False
            if self.container:
                check = docker("inspect", "-f", "{{.State.Running}}", self.container)
                if check.returncode or check.stdout.strip() != "true":
                    return False
            if not self.child and not self.container:
                return False
            conn = http.client.HTTPConnection("127.0.0.1", self.config["port"], timeout=2)
            try:
                probe = self.config["probe"]
                if self.config["kind"] == "static" and probe == "/":
                    probe = "/index.html"
                conn.request("GET", probe)
                return 200 <= conn.getresponse().status < 300
            finally:
                conn.close()
        except (OSError, http.client.HTTPException, subprocess.TimeoutExpired):
            return False

    def stop(self):
        if self.child and self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.child.kill()
                self.child.wait()
        if self.container:
            docker("rm", "-f", self.container)
        self.container = self.child = None

    def launch(self, release):
        self.stop()
        self.config = read(ROOT / release / "config.json")
        port = str(self.config["port"])
        self.state.update(port=int(port), probe=self.config["probe"])
        self.save("starting", "start")
        if self.config["kind"] == "static":
            self.child = subprocess.Popen([sys.executable, "-I", "-m", "http.server", port,
                "--bind", "127.0.0.1"], cwd=ROOT / release / "files", stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        else:
            binding = "127.0.0.1:" + port + ":" + str(self.config["internal"])
            run = docker("run", "-d", "--restart", "unless-stopped", "--cap-drop=ALL",
                         "--security-opt=no-new-privileges", "--pids-limit=256",
                         "--label", "manta.release=" + release, "-p", binding, self.config["image"])
            if run.returncode:
                return False
            self.container = run.stdout.strip()
        deadline = time.monotonic() + 16
        while time.monotonic() < deadline:
            time.sleep(0.4)
            if self.child and self.child.poll() is not None:
                break
            if self.probe():
                self.state.update(active=release, digest=self.config["digest"])
                self.failures = 0
                return True
            self.save()
        self.stop()
        return False

    def switch(self, request):
        action = request["action"]
        old = self.state.get("active")
        self.restarts.clear()
        if action == "stop":
            self.stop()
            self.state["ticket"] = request["ticket"]
            self.save("stopped", "stop")
            return False
        target = request.get("release") or self.state.get("previous")
        if target and self.launch(target):
            self.state["previous"] = old
            result = "healthy" if action == "deploy" else "restored"
        elif old and self.launch(old):
            result = "rejected"
        else:
            result = "incident"
        self.state.update(ticket=request["ticket"], accepted=result in ("healthy", "restored"))
        self.save(result, result)
        return True

    def tick(self):
        if self.probe():
            self.failures = 0
            self.save("healthy")
            return
        self.failures += 1
        self.save("degraded", "probe-failed")
        if self.failures < 3:
            return
        self.restarts = [at for at in self.restarts if time.time() - at < 300]
        if len(self.restarts) < 2:
            self.restarts.append(time.time())
            self.save("recovering", "restart")
            if self.launch(self.state["active"]):
                self.save("healthy", "recovered")
                return
        previous = self.state.get("previous")
        if previous and self.launch(previous):
            self.state["previous"] = None
            self.save("restored", "automatic-rollback")
        else:
            self.save("incident", "recovery-paused")

    def watch(self):
        while True:
            request = read(ROOT / "request.json")
            if request and request["ticket"] != self.state.get("ticket"):
                if not self.switch(request):
                    return
            elif self.state.get("active") and self.state.get("state") != "incident":
                self.tick()
            else:
                self.save()
            time.sleep(2)


if __name__ == "__main__":
    lease = lock()
    service = Service()
    try:
        service.watch()
    finally:
        service.stop()
