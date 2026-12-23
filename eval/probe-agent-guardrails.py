"""Native CLI / ACP regression harness. No real API, board or credentials required."""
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
        run = self.server
        run.calls += 1
        if run.case in ("review", "review-graph", "review-normal") and run.calls == 2:
            system = body["messages"][0]["content"]
            run.review = "latest file edit" in system
            if run.case == "review-normal":
                run.reminded = "Model steps remaining" in system
        if run.case == "check-last":
            run.reminded = "Model steps remaining (including this response): 1" in body["messages"][0]["content"]
        if run.case == "retry" and run.calls == 1:
            self.send_response(429)
            self.send_header("Retry-After", "0.5")
            self.end_headers()
            return
        if run.case.startswith("invalid") and run.calls == 2:
            run.corrected = "discarded before execution" in body["messages"][-1]["content"]
        delta = {"content": "Done"}
        if run.calls == 1 and run.case != "verification":
            name, args = "write_file", {"path": "item", "content": "approved"}
            if run.case in ("artifact", "changed-artifact"):
                nodes = [{"id": "make", "tool": name, "arguments": args},
                         {"id": "consume", "tool": "read_file", "arguments": {},
                          "file_from": "make", "depends_on": ["make"]},
                         {"id": "follow", "tool": name, "arguments": {"path": "tail", "content": "ok"},
                          "depends_on": ["consume"]}]
                if run.case == "changed-artifact":
                    nodes.insert(1, {"id": "replace", "tool": name,
                                     "arguments": {"path": "item", "content": "replaced"}})
                name, args = "run_graph", {"nodes": nodes}
            elif run.case == "review-graph":
                name, args = "run_graph", {"nodes": [
                    {"id": "write", "tool": name, "arguments": args},
                    {"id": "check", "tool": "run_command", "arguments": {"command": "grep -qx approved item"},
                     "depends_on": ["write"]}]}
            elif run.case == "child":
                name, args = "explore_subagent", {"task": "inspect"}
            elif run.case == "timeout":
                name, args = "run_command", {"command": "printf x >> item; sleep 5", "timeout_secs": 1}
            delta = {"tool_calls": [{"index": 0, "id": "call", "type": "function",
                                      "function": {"name": name, "arguments": json.dumps(args)}}]}
        if run.case.startswith("invalid") and (run.calls == 1 or run.case in ("invalid-repeat", "invalid-name", "invalid-type")):
            # Even the well-formed prefix must be discarded. No raw arguments in logs.
            delta = {"tool_calls": [
                {"index": 0, "id": "first", "type": "function",
                 "function": {"name": "write_file", "arguments": json.dumps({"path": "tail", "content": "bad"})}},
                {"index": 1, "id": "second", "type": "function",
                 "function": {"name": "write_file", "arguments": '{"path":"secret-raw"'}}]}
            if run.case == "invalid-type":
                delta["tool_calls"][1]["function"]["arguments"] = ["secret-raw"]
            if run.case == "invalid-name":
                delta["tool_calls"][1]["function"]["name"] = ""
                delta["tool_calls"][1]["function"]["arguments"] = json.dumps({"path": "item", "content": "bad"})
        elif run.case == "invalid-repair" and run.calls == 2:
            delta = {"tool_calls": [{"index": 0, "id": "fixed", "type": "function",
                     "function": {"name": "write_file", "arguments": json.dumps({"path": "item", "content": "approved"})}}]}
        event = {"choices": [{"index": 0, "delta": delta,
                              "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        if run.case in ("tokens", "check-tokens") or run.case.startswith("invalid"):
            event["usage"] = {"prompt_tokens": 4, "completion_tokens": 6, "total_tokens": 10}
        data = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def acp(cli, env, ws, case):
    proc = subprocess.Popen(cli + ["--acp"], cwd=ws, env=env, text=True,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    timer = threading.Timer(20, proc.kill)
    timer.start()
    approvals = []

    def send(**msg):
        print(json.dumps(dict(jsonrpc="2.0", **msg)), file=proc.stdin, flush=True)

    def rpc(i, method, **params):
        send(id=i, method=method, params=params)
        while True:
            msg = json.loads(proc.stdout.readline())
            if msg.get("id") == i:
                assert "error" not in msg, msg
                return msg["result"]
            if msg.get("method") != "session/request_permission":
                continue
            approvals.append(msg["id"])
            assert msg["params"]["sessionId"] == sid
            assert msg["params"]["toolCall"]["rawInput"] == {"path": "item", "content": "approved"}
            if case == "changed":
                (ws / "item").write_text("other")
            if case == "cancel":
                send(method="session/cancel", params={"sessionId": sid})
            option = "reject_once" if case == "reject" else "allow_once"
            answer = {"outcome": {"outcome": "selected", "optionId": option}}
            send(id="unrelated", result=answer)
            send(id=msg["id"], result=answer)

    try:
        rpc(1, "initialize", protocolVersion=1, clientCapabilities={})
        sid = rpc(2, "session/new", cwd=str(ws), mcpServers=[])["sessionId"]
        result = rpc(3, "session/prompt", sessionId=sid, prompt=[{"type": "text", "text": "test"}])
        assert result["stopReason"] == ("cancelled" if case == "cancel" else "end_turn")
        assert len(approvals) == 1
    finally:
        proc.stdin.close()
        proc.wait(timeout=21)
        timer.cancel()


def run(binary, server, case, budget):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        ws = root / "ws"
        ws.mkdir()
        cfg = root / "config/rustcode"
        cfg.mkdir(parents=True)
        outbox = root / "data/rustcode/reef-outbox"
        outbox.mkdir(parents=True)
        server.case, server.calls, server.corrected = case, 0, False
        server.review, server.reminded = None, False
        interactive = case in ("allow", "reject", "changed", "cancel")
        config = f"[budget]\n{budget}\n" if budget else ""
        if case in ("review", "review-graph"):
            config = "max_steps=3\n"
        if interactive or case in ("ask-auto", "denied-final"):
            config += '[[permissions]]\ntool="write_file"\naction="ask"\n'
        (cfg / "config.toml").write_text(config)
        env = dict(PATH="/usr/bin:/bin", HOME=tmp, XDG_CONFIG_HOME=str(root / "config"),
                   XDG_DATA_HOME=str(root / "data"), OPENAI_API_KEY="fixture")
        cli = [str(binary), "--backend", "native", "--provider", "openai", "--model", "fixture",
               "--base-url", f"http://127.0.0.1:{server.server_port}/v1", "--cwd", str(ws)]
        final_check = case.startswith("check-")
        if interactive:
            acp(cli, env, ws, case)
        else:
            if case == "denied-final":
                cli.extend(["--verify", "true"])
            if case == "verification":
                cli.extend(["--verify", "printf check > item"])
            if final_check:
                cli.extend(["--verify", "exit 7" if case == "check-fail" else "grep -qx approved item"])
            proc = subprocess.run(cli + ["--auto", "-p", "test"], cwd=ws, env=env, capture_output=True, timeout=20)
            assert b"secret-raw" not in proc.stderr + proc.stdout
            failure = (bool(budget) and not final_check) or case in ("invalid-repeat", "invalid-name", "invalid-type", "check-fail")
            assert (proc.returncode != 0) == failure, (case, proc.stderr, proc.stdout)
        item = ws / "item"
        expected = {"invalid-repair": "approved", "allow": "approved", "changed": "other", "artifact": "approved",
                    "changed-artifact": "replaced", "timeout": "x"}.get(case)
        if final_check or case in ("review", "review-graph", "review-normal"):
            expected = "approved"
        assert (item.read_text() if item.exists() else None) == expected, case
        assert (ws / "tail").exists() == (case == "artifact")
        [file] = outbox.glob("*.json")
        batch = json.loads(file.read_bytes())
        last = batch["spans"][-1]
        assert batch["version"] == 2 and last["phase"] == "turn"
        expected_state = ("verified" if case in ("check-last", "check-tokens") else
                          "turn_finished" if case in ("allow", "artifact", "invalid-repair", "review", "review-graph", "review-normal") else
                          "unknown_effect" if case == "timeout" else "incomplete")
        assert last["outcome"] == expected_state, (case, last)
        if case in ("review", "review-graph", "review-normal"):
            assert server.calls == 2 and server.review == (case == "review"), case
        if case == "review-normal":
            assert not server.reminded
        if case == "check-last":
            assert server.reminded
        if final_check:
            assert server.calls == 1 and last["usage"]["tool_calls"] == 2, last
            assert not last["usage"].get("stopped"), last
            assert [s["result"] for s in batch["spans"] if s["phase"] == "verification"] == [
                "failed" if case == "check-fail" else "ok"]
        elif case == "denied-final":
            assert server.calls == 1 and not any(s["phase"] == "verification" for s in batch["spans"])
        elif budget:
            assert last["usage"]["stopped"], (case, last)
        if case.startswith("invalid"):
            expected_calls = {"invalid-repair": 3, "invalid-repeat": 2, "invalid-name": 2, "invalid-type": 2, "invalid-budget": 1}[case]
            assert server.calls == expected_calls and server.corrected == (expected_calls > 1)
            assert last["usage"]["tokens"] == 10 * expected_calls, last
            assert batch["spans"][0]["result"] == "failed"
            assert "secret-raw" not in file.read_text()
        if case in ("child", "retry"):
            assert server.calls == 1, case
        if case == "changed-artifact":
            assert any(s["result"] == "blocked" and "graph" in s for s in batch["spans"])
        assert "approved" not in file.read_text()
        print(case, last["outcome"], "PASS", flush=True)


CASES = dict.fromkeys((
    "review", "review-graph", "review-normal", "invalid-repair", "invalid-repeat", "invalid-name", "invalid-type",
    "allow", "reject", "changed", "cancel", "ask-auto", "timeout", "artifact", "changed-artifact",
), "")
CASES.update({
    "denied-final": "max_model_attempts=1",
    "check-last": "max_model_attempts=1",
    "check-fail": "max_model_attempts=1",
    "check-tokens": "max_tokens=10",
    "invalid-budget": "max_model_attempts=1",
    "tools": "max_tool_calls=0",
    "verification": "max_tool_calls=0",
    "deadline": "timeout_secs=0",
    "tokens": "max_tokens=1",
    "retry": "max_model_attempts=1",
    "child": "max_model_attempts=1",
})


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for case, limit in CASES.items():
            run(Path(sys.argv[1]).resolve(), server, case, limit)
        server.shutdown()
