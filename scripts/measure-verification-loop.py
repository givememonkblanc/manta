#!/usr/bin/env python3
"""Exercise the native one-shot acceptance loop with a scripted provider and a real check."""
import argparse
from contextlib import nullcontext
import hashlib
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import sys
import tempfile
import threading


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = body["messages"]
        failed = any(m["role"] == "tool" and "EXPECTED_READY" in m["content"] for m in messages)
        self.server.saw_failure |= failed
        first = self.server.requests == 0
        self.server.requests += 1
        repair = (self.server.case == "repair" and failed and
                  not any(m.get("tool_call_id") == "edit" for m in messages))
        bad_repair = self.server.case == "exhausted" and self.server.requests in (2, 4)
        if self.server.case in ("diagnostic", "shell-repair") and self.server.requests == 2:
            cmd = "pwd" if self.server.case == "diagnostic" else "printf ready > result.txt"
            delta = {"tool_calls": [{"index": 0, "id": "shell-step", "type": "function",
                     "function": {"name": "run_command", "arguments": json.dumps({"command": cmd})}}]}
        elif repair or bad_repair or (self.server.case.startswith("step-limit") and first):
            content = "ready" if self.server.case != "step-limit-fail" else "wrong"
            if bad_repair:
                content = f"wrong-{self.server.requests}"
            args = json.dumps({"path": "result.txt", "content": content})
            delta = {"tool_calls": [{"index": 0, "id": f"edit-{self.server.requests}" if bad_repair else "edit", "type": "function",
                     "function": {"name": "write_file", "arguments": args}}]}
        else:
            delta = {"content": "DRAFT_FINISHED" if first else "FINISHED"}
        event = {"choices": [{"index": 0, "delta": delta,
                 "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        payload = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


# Documented `--verify` exit-code contract: 0 verified, 10 check still failing,
# 11 unverified/incomplete, 12 acceptance command could not run, 2 usage error.
EXPECTED_EXIT = {"exhausted": 10, "no-repair": 10, "diagnostic": 10, "step-limit-fail": 10,
                 "deny": 12, "plan": 2}


def run(binary, case, checks_expected, success, check_reef=False):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        root = Path(tmp)
        ws = root / "workspace"
        ws.mkdir()
        cfg = root / "config/rustcode"
        cfg.mkdir(parents=True)
        config = "max_steps = 1\n" if case.startswith("step-limit") else "max_steps = 8\n"
        if case == "deny":
            config += '[[permissions]]\ntool = "run_command"\naction = "deny"\n'
        (cfg / "config.toml").write_text(config)
        if case == "already-valid":
            (ws / "result.txt").write_text("ready")
        outbox = root / "data/rustcode/reef-outbox"
        if check_reef:
            outbox.mkdir(parents=True)
        server.case, server.requests, server.saw_failure = case, 0, False
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        cli = [str(binary), "--backend", "native", "--provider", "openai", "--model", "fixture",
               "--base-url", f"http://127.0.0.1:{server.server_port}/v1", "--cwd", str(ws),
               "--sandbox", "off", "--auto", "-p", "Make result.txt contain ready."]
        if case != "unchecked-control":
            cli.extend(["--verify", "echo checked >> checks; grep -qx ready result.txt || { echo EXPECTED_READY; exit 7; }"])
        if case == "plan":
            cli.append("--plan")
        env = dict(PATH="/usr/bin:/bin", HOME=tmp, XDG_DATA_HOME=str(root / "data"),
                   XDG_CONFIG_HOME=str(root / "config"), OPENAI_API_KEY="local-fixture")
        try:
            proc = subprocess.run(cli, env=env, capture_output=True, text=True, timeout=30)
        finally:
            server.shutdown()
            worker.join()
        check_log = ws / "checks"
        count = len(check_log.read_text().splitlines()) if check_log.exists() else 0
        output = proc.stdout + proc.stderr
        ready = (ws / "result.txt").is_file() and (ws / "result.txt").read_text() == "ready"
        expected_exit = EXPECTED_EXIT.get(case, 0)
        passed = (proc.returncode == expected_exit and (proc.returncode == 0) == success
                  and count == checks_expected
                  and ready == (case in ("repair", "already-valid", "step-limit-pass", "shell-repair"))
                  and ("DRAFT_FINISHED" in output) == (case in ("unchecked-control", "already-valid"))
                  and (case != "repair" or server.saw_failure))
        if check_reef and case == "repair":
            [batch] = outbox.glob("*.json")
            raw = batch.read_text()
            trace = json.loads(raw)
            assert trace["backend"] == "native"
            assert [(s["phase"], s["result"]) for s in trace["spans"]] == [
                ("model", "ok"), ("verification", "failed"), ("model", "ok"),
                ("tool", "ok"), ("model", "ok"), ("verification", "ok"), ("turn", "ok"),
            ]
            assert all(secret not in raw for secret in ("result.txt", "EXPECTED_READY", "local-fixture", "FINISHED"))
        return dict(case=case, cli_exit=proc.returncode, checks=count, file_correct=ready,
                    model_saw_failure=server.saw_failure, accepted=passed)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--check-reef", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve()
    cases = [("unchecked-control", 0, True), ("repair", 2, True), ("already-valid", 1, True),
             ("exhausted", 3, False), ("no-repair", 1, False), ("diagnostic", 1, False), ("shell-repair", 2, True), ("step-limit-pass", 1, True), ("step-limit-fail", 1, False),
             ("deny", 0, False), ("plan", 0, False)]
    with args.out.open("x") if args.out else nullcontext(sys.stdout) as f:
        rows = [run(binary, *case, check_reef=args.check_reef) for case in cases]
        json.dump({"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                   "cases": rows}, f, indent=2)
        f.write("\n")
    if args.out:
        from reef import publish
        publish(args.out, "verification")
    raise SystemExit(0 if all(row["accepted"] for row in rows) else 1)
