"""Compare one and four local Manta nodes running identical Rust integration-test jobs."""
import concurrent.futures
import contextlib
import hashlib
import json
import os
from pathlib import Path
import secrets
import shlex
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
JOBS = 24


def artifacts():
    paths = {}
    commands = [
        ["cargo", "build", "--locked", "--bin", "rustcode-hub", "--bin", "rustcode-node"],
        ["cargo", "test", "--locked", "--workspace", "--no-run"],
    ]
    for command in commands:
        result = subprocess.run(command + ["--message-format=json"], cwd=ROOT,
                                capture_output=True, text=True, check=True)
        for line in result.stdout.splitlines():
            item = json.loads(line)
            if item.get("reason") == "compiler-artifact" and item.get("executable"):
                name = item["target"]["name"]
                if name == "m1_e2e" or not item["profile"]["test"]:
                    paths[name] = Path(item["executable"])
    return paths


def benchmark():
    paths = artifacts()
    tests = paths["m1_e2e"]
    test_list = subprocess.check_output([tests, "--list"], text=True).splitlines()
    names = [line.removesuffix(": test") for line in test_list if line.endswith(": test")]
    if not names:
        raise RuntimeError("Empty integration test executable")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{sock.getsockname()[1]}"
    token = secrets.token_hex(32)
    env = dict(os.environ, RUSTCODE_HUB_TOKEN=token, TOKIO_WORKER_THREADS="2")

    def api(route, data=None):
        body = None if data is None else json.dumps(data).encode()
        req = urllib.request.Request(f"http://{address}/api/{route}", data=body, headers={
            "Authorization": f"Bearer {token}", "Content-Type": "application/json",
        })
        with urllib.request.urlopen(req, timeout=40) as response:
            return json.load(response)

    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        processes = []

        def launch(cmd):
            proc = subprocess.Popen(cmd, env=env, cwd=tmp, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL)
            processes.append(proc)
            def stop():
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            stack.callback(stop)

        launch([paths["rustcode-hub"], "--bind", address, "--backend", "native",
                "--shared-dir", str(Path(tmp) / "shared")])
        for i in range(4):
            launch([paths["rustcode-node"], "--hub", f"ws://{address}/ws/node",
                    "--name", f"bench-{i}", "--cwd", tmp, "--virtual-screen"])

        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if any(p.poll() is not None for p in processes):
                raise RuntimeError("Benchmark server or node exited during startup")
            try:
                nodes = sorted(d["capabilities"]["node_id"] for d in api("devices"))
                if len(nodes) == 4:
                    break
            except OSError:
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("Four benchmark nodes did not register")

        def run_job(node):
            result = api(f"devices/{node}/command", {
                "action": "shell", "command": shlex.quote(str(tests)), "timeout_secs": 30,
            })
            return result["ok"] and all(f"test {name} ... ok" in result["output"] for name in names)

        for node in nodes:
            if not run_job(node):
                raise RuntimeError("Warmup failed")

        rounds = []
        for width in (1, 4, 4, 1, 1, 4):
            start = time.perf_counter()
            def run_lane(node):
                return sum(run_job(node) for _ in range(JOBS // width))
            with concurrent.futures.ThreadPoolExecutor(width) as executor:
                passed = sum(executor.map(run_lane, nodes[:width]))
            elapsed = time.perf_counter() - start
            rounds.append(dict(nodes=width, jobs=JOBS, passed=passed, seconds=elapsed,
                               passed_per_second=passed / elapsed))
    medians = {n: statistics.median(r["passed_per_second"] for r in rounds if r["nodes"] == n)
               for n in (1, 4)}
    digests = {}
    for k in ("m1_e2e", "rustcode-hub", "rustcode-node"):
        with paths[k].open("rb") as f:
            digests[k] = hashlib.file_digest(f, "sha256").hexdigest()
    return dict(scope="single-host virtual nodes; integration-test jobs; no model calls",
                workload=names, sha256=digests, rounds=rounds,
                median_passed_per_second=medians, speedup=medians[4] / medians[1])


if __name__ == "__main__":
    print(json.dumps(benchmark(), indent=2))
