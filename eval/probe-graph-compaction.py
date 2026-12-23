"""Compare the same read-only graph resume with and without history compaction."""
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        run = self.server
        if not body.get("tools"):
            run.summaries += 1
            # Even a summary that retains the exact ID cannot replace structured state.
            delta = {"content": "Checkpoint cp is unfinished. Resume cp after repairing gate."}
        elif run.step == 0:
            args = {"nodes": [
                {"id": "gate", "tool": "read_file", "arguments": {"path": "gate"}},
                {"id": "tail", "tool": "read_file", "arguments": {"path": "tail"},
                 "depends_on": ["gate"]},
            ]}
            delta = graph("cp", args)
        elif run.step == 1:
            delta = {"content": "Waiting for gate."}
        elif run.step in (2, 3):
            delta = {"content": "x" * run.padding}
        elif run.step == 4:
            delta = graph("continue-cp", {"resume_from": "cp"})
        else:
            results = [m for m in body["messages"] if m.get("tool_call_id") == "continue-cp"]
            run.outcome = results[-1]["content"]
            delta = {"content": "Probe finished."}
        if body.get("tools"):
            run.step += 1
        event = {"choices": [{"index": 0, "delta": delta,
                              "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        data = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def graph(call_id, args):
    return {"tool_calls": [{"index": 0, "id": call_id, "type": "function",
                            "function": {"name": "run_graph", "arguments": json.dumps(args)}}]}


def probe(binary, padding):
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as run:
        run.step = run.summaries = 0
        run.padding, run.outcome = padding, None
        root = Path(tmp)
        ws = root / "ws"
        ws.mkdir()
        (ws / "tail").write_text("TAIL_EVIDENCE")
        env = dict(HOME=tmp, XDG_CONFIG_HOME=str(root / "cfg"), XDG_DATA_HOME=str(root / "data"),
                   PATH="/usr/bin:/bin", OPENAI_API_KEY="fixture")
        cli = [str(binary), "--backend", "native", "--plan", "--provider", "openai",
               "--base-url", f"http://127.0.0.1:{run.server_port}/v1", "--model", "fixture"]
        thread = threading.Thread(target=run.serve_forever, daemon=True)
        thread.start()
        records = []
        try:
            for index, prompt in enumerate(["start", "note one", "note two", "resume cp"]):
                if index == 3:
                    (ws / "gate").write_text("GATE_EVIDENCE")
                cmd = cli + (["--continue"] if index else []) + ["-p", prompt]
                proc = subprocess.run(cmd, cwd=ws, env=env, capture_output=True, timeout=40)
                if proc.returncode:
                    raise RuntimeError(proc.stderr[-400:])
                sessions_dir = (root / "data/manta/sessions")
                if not sessions_dir.exists():
                    sessions_dir = (root / "data/rustcode/sessions")
                [session] = [p for p in sessions_dir.glob("*.json")
                             if p.name != "index.json"]
                snapshot = json.loads(session.read_bytes())
                history = snapshot["messages"]
                records.append(sum((m.get("graph_request") or {}).get("id") == "cp" for m in history))
        finally:
            run.shutdown()
            thread.join()
        if run.step != 6 or run.outcome is None:
            raise RuntimeError("unexpected provider dialogue")
        ledger = snapshot["ledger"]
        original, resumed = ledger["graphs"]
        assert ledger["outcome"] == "turn_finished" and original["run_id"] == resumed["run_id"]
        assert original["plan_rev"] < resumed["plan_rev"]
        for a, b in zip(original["nodes"], resumed["nodes"], strict=True):
            assert a["operation_id"] == b["operation_id"] and a["attempt_id"] != b["attempt_id"]
            assert b["state"] == "completed" and len(b["output_sha256"]) == 64
        missing = "unknown graph checkpoint" in run.outcome
        rows = [] if missing else json.loads(run.outcome)
        completed = [r["id"] for r in rows if r.get("state") == "completed"]
        return dict(padding_bytes_per_note=padding, summary_calls=run.summaries,
                    saved_cp_after_each_turn=records, unknown_checkpoint=missing, completed=completed, cli_exit=proc.returncode,
                    tail_evidence="TAIL_EVIDENCE" in run.outcome)


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    cases = [probe(binary, n) for n in (16, 250_000)]
    print(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                          cases=cases), indent=2))
    if (cases[0]["summary_calls"] or not cases[1]["summary_calls"] or
            any(c["completed"] != ["gate", "tail"] or not c["tail_evidence"] for c in cases)):
        raise SystemExit("Control or compaction precondition failed")
