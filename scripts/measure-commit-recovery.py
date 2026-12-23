#!/usr/bin/env python3
"""Exercise native --continue after killing a cooperating local command (POSIX)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        results = [m for m in req["messages"] if m["role"] == "tool"]
        if not self.server.resumed:
            command = ("echo $$ > child.pid && printf 'applied\\n' >> effects && " + self.server.commit +
                       " && touch ready && sleep 90")
            args = {"command": command, "commit_receipt": "committed"}
            if self.server.graph:
                delta = self.tool_call("operation", "run_graph", {"nodes": [
                    {"id": "next", "tool": "write_file", "arguments": {"path": "next", "content": "done"},
                     "depends_on": ["commit"]},
                    {"id": "commit", "tool": "run_command", "arguments": args, "depends_on": ["first"]},
                    {"id": "first", "tool": "run_command", "arguments": {"command": "echo first >> starts"}},
                ]})
            else:
                delta = self.tool_call("operation", "run_command", args)
        elif self.server.graph and not self.server.responses:
            assert results[-1]["tool_call_id"] == "operation"
            states = {row["id"]: row for row in json.loads(results[-1]["content"])}
            assert states["first"]["state"] == "completed" and states["next"]["state"] == "not_started"
            self.server.verified = states["commit"]["state"] == "completed"
            delta = self.tool_call("resume", "run_graph", {"resume_from": states["next"]["resume_from"]})
        elif self.server.graph:
            assert results[-1]["tool_call_id"] == "resume"
            output = results[-1]["content"]
            if self.server.verified:
                rows = json.loads(output)
                self.server.residual_ok = [(r["id"], r["state"]) for r in rows] == [("next", "completed")]
            else:
                self.server.residual_ok = "unconfirmed outcome" in output
            delta = {"content": "Finished." if self.server.verified else "Unknown effect. Stopped."}
        elif not self.server.responses:
            assert results[-1]["tool_call_id"] == "operation"
            self.server.verified = results[-1]["content"].startswith("Verified the recorded postcondition")
            if self.server.verified:
                delta = self.tool_call("next", "write_file", {"path": "next", "content": "done"})
            else:
                delta = {"content": "Outcome unknown. Stopped."}
        else:
            delta = {"content": "Finished."}
        if self.server.resumed:
            self.server.responses += 1
        event = {"choices": [{"index": 0, "delta": delta,
                              "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        payload = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    @staticmethod
    def tool_call(call_id, name, args):
        return {"tool_calls": [{"index": 0, "id": call_id, "type": "function",
                                "function": {"name": name, "arguments": json.dumps(args)}}]}


def run_case(binary, scenario, commit, graph=False):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        root = Path(tmp)
        ws = root / "workspace"
        ws.mkdir()
        server.graph = graph
        server.residual_ok = False
        server.resumed = False
        server.responses = 0
        server.verified = None
        server.commit = commit
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        env = dict(PATH="/usr/bin:/bin", HOME=tmp, XDG_DATA_HOME=str(root / "data"),
                   XDG_CONFIG_HOME=str(root / "config"), OPENAI_API_KEY="local-fixture")
        cli = [str(binary), "--backend", "native", "--provider", "openai", "--model", "fixture",
               "--base-url", f"http://127.0.0.1:{server.server_port}/v1", "--sandbox", "off",
               "--cwd", str(ws), "--auto"]
        try:
            with subprocess.Popen(cli + ["-p", "process operation"], env=env, start_new_session=True,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
                try:
                    deadline = time.monotonic() + 25
                    while not (ws / "ready").exists():
                        if proc.poll() is not None or time.monotonic() >= deadline:
                            raise RuntimeError(f"{scenario}: command never reached its commit boundary")
                        time.sleep(0.02)
                finally:
                    if proc.poll() is None:
                        os.killpg(proc.pid, signal.SIGKILL)
                    # run_command creates its own group for shell-tree cancellation.
                    child_pid = ws / "child.pid"
                    if child_pid.exists():
                        try:
                            os.killpg(int(child_pid.read_text()), signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                killed = proc.wait(timeout=5)
            server.resumed = True
            result = subprocess.run(cli + ["--continue", "-p", "continue"], env=env,
                                    capture_output=True, timeout=25)
            count = (ws / "effects").read_text().splitlines().count("applied")
            next_step = (ws / "next").exists() and (ws / "next").read_text() == "done"
            expected = scenario == "committed"
            accepted = (killed == -signal.SIGKILL and result.returncode == 0 and count == 1
                        and server.verified is expected and next_step == expected)
            if graph:
                accepted = (accepted and server.residual_ok and server.responses == 2
                            and (ws / "starts").read_text().splitlines() == ["first"])
            return dict(case=scenario, first_exit=killed, resume_exit=result.returncode,
                        applications=count, verified=server.verified, next_step=next_step, accepted=accepted)
        finally:
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--graph", action="store_true", help="Kill the middle node and resume a saved DAG")
    args = parser.parse_args()
    binary = args.binary.resolve()
    cases = {"committed": """printf %s "$MANTA_COMMIT_TOKEN" > committed""",
             "missing": "true", "wrong-token": "printf %s 00000000-0000-0000-0000-000000000000 > committed"}
    with args.out.open("x") as f:
        rows = [run_case(binary, scenario, commit, args.graph) for scenario, commit in cases.items()]
        json.dump({"graph": args.graph, "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "cases": rows}, f, indent=2)
        f.write("\n")
    if args.out and not args.graph:
        from reef import publish
        publish(args.out, "commit")
    raise SystemExit(0 if all(row["accepted"] for row in rows) else 1)
