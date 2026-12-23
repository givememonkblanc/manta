"""Local native CLI replay. Measure HTTP bytes and evidence visibility, not LLM quality."""
import argparse
import hashlib
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import tempfile
import threading

FACT = "보정계수 SENSOR_GAIN = 0.7319"
LIMIT = 8192


def call(name, **args):
    return {"tool_calls": [{"index": 0, "id": name, "type": "function",
                            "function": {"name": name, "arguments": json.dumps(args)}}]}


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        run = self.server
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        run.sizes.append(len(raw))
        messages = json.loads(raw)["messages"]
        last = messages[-1]
        if last["content"] == "scoped child task":
            run.child = messages
            delta = {"content": "Child finished."}
        elif last["role"] == "tool":
            delta = {"content": "Recorded."}
        elif last["content"] == "read calibration":
            delta = call("read_file", path="sensor.txt")
        elif last["content"] == "delegate":
            delta = call("explore_subagent", task="scoped child task")
        elif last["content"] == "보정계수 SENSOR_GAIN 확인":
            run.final = messages
            delta = {"content": "Replay finished."}
        else:
            delta = {"content": "irrelevant observation " * 85}
        event = {"choices": [{"index": 0, "delta": delta,
                              "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        data = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def replay(binary, limit):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as run:
        root = Path(tmp)
        ws = root / "ws"
        (ws / ".rustcode").mkdir(parents=True)
        (ws / ".rustcode/memory.md").write_text("PRIVATE_WORKSPACE_MEMORY")
        pad = "normal sample, no anomalies\n" * 170
        (ws / "sensor.txt").write_text(pad + FACT + "\n" + pad)
        cfg = root / "config/rustcode/config.toml"
        cfg.parent.mkdir(parents=True)
        if limit:
            cfg.write_text(f"[budget]\nmax_context_tokens={limit}\n")
        env = dict(PATH="/usr/bin:/bin", HOME=tmp, XDG_CONFIG_HOME=str(root / "config"),
                   XDG_DATA_HOME=str(root / "data"), OPENAI_API_KEY="fixture")
        cli = [str(binary), "--backend", "native", "--provider", "openai", "--plan",
               "--model", "fixture", "--base-url", f"http://127.0.0.1:{run.server_port}/v1"]
        run.sizes, run.child, run.final = [], [], []
        thread = threading.Thread(target=run.serve_forever, daemon=True)
        thread.start()
        prompts = ["PRIVATE_GOAL", "read calibration", "delegate"]
        prompts.extend(f"note {i}" for i in range(4, 100))
        prompts.append("보정계수 SENSOR_GAIN 확인")
        try:
            for i, prompt in enumerate(prompts):
                cmd = cli + (["--continue"] if i else []) + ["-p", prompt]
                result = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, timeout=30)
                if result.returncode:
                    raise RuntimeError((i, result.stderr[-500:]))
            if limit:
                cfg.write_text("[budget]\nmax_context_tokens=1\n")
                count = len(run.sizes)
                blocked = subprocess.run(cli + ["-p", "oversize"], cwd=ws, env=env,
                                         capture_output=True, timeout=30)
                assert blocked.returncode and len(run.sizes) == count
                assert b"Context budget exceeded" in blocked.stderr, blocked.stderr[-500:]
        finally:
            run.shutdown()
            thread.join()
        assert len(run.sizes) == 103 and run.final and run.child, len(run.sizes)
        assert "PRIVATE_" not in json.dumps(run.child) and "sensor.txt" not in json.dumps(run.child)
        assert "PRIVATE_WORKSPACE_MEMORY" in run.final[0]["content"]
        assert run.final[1]["content"] == "PRIVATE_GOAL"
        sessions_dir = root / "data/manta/sessions"
        if not sessions_dir.exists():
            sessions_dir = root / "data/rustcode/sessions"
        snapshots = sessions_dir.glob("*.json")
        saved = next(json.loads(p.read_bytes())["messages"] for p in snapshots
                     if p.name != "index.json" and "PRIVATE_GOAL" in p.read_text())
        assert sum(m["role"] == "user" for m in saved) == 100
        assert any(m["role"] == "tool" and FACT in m["content"] and len(m["content"]) > 9000
                   for m in saved)
        found = any(m["role"] == "tool" and FACT in m["content"] for m in run.final)
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        return dict(binary_sha256=digest, configured_limit=limit,
                    turns=len(prompts), requests=len(run.sizes),
                    total_http_body_bytes=sum(run.sizes), final_http_body_bytes=run.sizes[-1],
                    fact_visible=found, child_isolated=True, full_read_saved=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--reference", type=Path)
    args = parser.parse_args()
    report = {}
    if args.reference:
        report["reference"] = replay(args.reference.resolve(), None)
        report["default"] = replay(args.binary.resolve(), None)
        assert report["default"]["fact_visible"]
    report["bounded"] = replay(args.binary.resolve(), LIMIT)
    print(json.dumps(report, indent=2))
    assert report["bounded"]["fact_visible"]
