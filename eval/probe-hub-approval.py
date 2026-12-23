"""Exercise actual Hub HTTP and WebSocket boundaries using a virtual node (Python websockets)."""
import asyncio
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import websockets


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if body["messages"][-1]["content"] == "type test":
            args = {"device": "pc", "text": "fixture-only"}
            delta = {"tool_calls": [{"index": 0, "type": "function", "id": "repeat-id",
                                      "function": {"name": "device_type", "arguments": json.dumps(args)}}]}
        else:
            delta = {"content": "finished"}
        row = {"choices": [{"index": 0, "delta": delta,
                            "finish_reason": "tool_calls" if "tool_calls" in delta else "stop"}]}
        event = ("data: " + json.dumps(row) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(event)))
        self.end_headers()
        self.wfile.write(event)


async def probe(address):
    def api(payload=None, path="approvals", token="fixture"):
        url = "http://" + address + "/api/chat" + ("/" + path if path else "")
        req = Request(url, None if payload is None else json.dumps(payload).encode(),
                      {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        try:
            with urlopen(req, timeout=15) as response:
                return response.status, json.loads(response.read() or b"null")
        except HTTPError as error:
            return error.code, None

    assert (await asyncio.to_thread(api, token="invalid"))[0] == 401
    async with websockets.connect("ws://" + address + "/ws/node?token=fixture") as node:
        info = dict(node_id="pc", name="pc", kind="virtual", os="mock", arch="mock", tags=[],
                    screen_width=1, screen_height=1, has_screen=True, has_shell=False)
        await node.send(json.dumps(dict(type="register", capabilities=info)))
        assert json.loads(await node.recv())["type"] == "registered"
        for allow in (False, True):
            chat = asyncio.create_task(asyncio.to_thread(api, {"device": "pc", "message": "type test"}, ""))
            for _ in range(200):
                status, pending = await asyncio.to_thread(api)
                assert status == 200
                if pending:
                    break
                assert not chat.done(), chat.result()
                await asyncio.sleep(.025)
            [request] = pending
            assert request["node"] == "pc" and request["call"]["arguments"]["text"] == "fixture-only"
            answer = {"id": request["id"], "allow": allow}
            assert (await asyncio.to_thread(api, answer))[0] == 204
            assert (await asyncio.to_thread(api, answer))[0] == 409
            if allow:
                command = json.loads(await asyncio.wait_for(node.recv(), 5))
                assert command["command"] == {"action": "type_text", "text": "fixture-only"}
                await node.send(json.dumps(dict(type="command_response", request_id=command["request_id"],
                                                result=dict(ok=True, output="fixture"))))
            assert (await asyncio.wait_for(chat, 5))[0] == 200
            assert (await asyncio.to_thread(api))[1] == []
            print("allow" if allow else "deny", "and reject duplicate decision PASS")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as model:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{sock.getsockname()[1]}"
        threading.Thread(target=model.serve_forever, daemon=True).start()
        cmd = [str(Path(sys.argv[1]).resolve()), "--bind", address, "--backend", "native", "--provider", "openai",
               "--base-url", f"http://127.0.0.1:{model.server_port}/v1", "--model", "fixture", "--token", "fixture"]
        p = subprocess.Popen(cmd, cwd=tmp, env=dict(HOME=tmp, PATH="/usr/bin:/bin", OPENAI_API_KEY="fixture"),
                             stdout=subprocess.PIPE)
        try:
            assert b"listening" in p.stdout.readline()
            asyncio.run(asyncio.wait_for(probe(address), 30))
        finally:
            p.terminate()
            p.wait(timeout=5)
            model.shutdown()
