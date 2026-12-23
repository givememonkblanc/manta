"""Compare native graph scheduling with fixed read-only loopback inference, no device access."""
import argparse
from collections import Counter
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile
import threading
import time

# Three independent two-stage chains. No real model, tool side effects or network peers.
TASKS = [f"fixture-{stage}-{chain}" for stage in range(2) for chain in range(3)]
DELAY = 0.04


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        last = request["messages"][-1]
        task = last.get("content", "")
        run = self.server
        if task in TASKS:
            with run.lock:
                run.started.append(task)
                run.active += 1
                run.peak = max(run.peak, run.active)
                if task.startswith("fixture-1"):
                    assert task.replace("-1-", "-0-") in run.finished
            time.sleep(DELAY)
            with run.lock:
                run.active -= 1
                run.finished.append(task)
            delta = {"content": "evidence-" + task}
        elif last["role"] == "tool":
            rows = json.loads(task)
            run.correct = len(rows) == len(TASKS) and all(
                row["id"] == name and row["state"] == "completed" and "evidence-" + name in row["output"]
                for row, name in zip(rows, TASKS)
            )
            delta = {"content": "finished"}
        else:
            nodes = [{"id": name, "tool": "explore_subagent", "arguments": {"task": name},
                      "depends_on": [name.replace("-1-", "-0-")] if name.startswith("fixture-1") else []}
                     for name in TASKS]
            delta = {"tool_calls": [{"index": 0, "id": "batch", "type": "function",
                                     "function": {"name": "run_graph", "arguments": json.dumps({"nodes": nodes})}}]}
        data = {"choices": [{"index": 0, "delta": delta,
                             "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        event = ("data: " + json.dumps(data) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(event)))
        self.end_headers()
        self.wfile.write(event)


def measure(binary, run, width):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        cfg = root / "config/rustcode"
        cfg.mkdir(parents=True)
        (cfg / "config.toml").write_text(f"[budget]\nmax_parallel_reads={width}\n")
        ws = root / "ws"
        ws.mkdir()
        run.peak = run.active = 0
        run.correct = False
        run.started, run.finished = [], []
        start = time.monotonic()
        proc = subprocess.run([binary, "--plan", "--backend", "native", "--provider", "openai",
                               "--model", "fixture", "--base-url", f"http://127.0.0.1:{run.server_port}/v1",
                               "-p", "start"], capture_output=True, timeout=30, cwd=ws,
                              env=dict(HOME=tmp, XDG_CONFIG_HOME=str(root / "config"), PATH="/usr/bin:/bin",
                                       XDG_DATA_HOME=str(root / "data"), OPENAI_API_KEY="fixture"))
        elapsed = (time.monotonic() - start) * 1000
        if proc.returncode or not run.correct or Counter(run.started) != Counter(TASKS) or not 1 <= run.peak <= width:
            raise RuntimeError((proc.returncode, run.peak, run.started, proc.stderr[-400:], proc.stdout[-400:]))
        return round(elapsed, 2), run.peak


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rounds", type=int, default=20)
    args = parser.parse_args()
    binary = args.binary.resolve()
    results = {1: [], 3: []}
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.lock = threading.Lock()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for i in range(args.rounds + 1):
            for width in ([1, 3] if i % 2 == 0 else [3, 1]):
                sample = measure(binary, server, width)
                if i:
                    results[width].append(sample)
        server.shutdown()
    report = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
              "fixture": "loopback", "critical_path_delay_ms": 2 * DELAY * 1000, "rounds": args.rounds}
    for width, samples in results.items():
        values = sorted(t for t, _ in samples)
        report[str(width)] = {"p50_ms": statistics.median(values), "p95_ms": values[math.ceil(.95 * len(values)) - 1],
                              "peak": max(n for _, n in samples), "wrong_or_duplicate": 0, "samples_ms": values}
    print(json.dumps(report, indent=2))
