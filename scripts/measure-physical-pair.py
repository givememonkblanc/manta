"""Run identical Manta core regression jobs on one Ryzen and one Windows Tailscale peer."""
import argparse
import asyncio
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import tempfile
import time
from datetime import datetime, timedelta, timezone
from http import HTTPStatus
from urllib.request import Request, urlopen
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

from websockets.legacy.client import connect
from websockets.legacy.server import WebSocketServerProtocol, serve

ROLES = ("ryzen", "windows")
OS = {"ryzen": "linux", "windows": "windows"}
COMMAND = {"ryzen": "./manta-core-tests agent::tests:: --test-threads=1",
           "windows": "manta-core-tests.exe agent::tests:: --test-threads=1"}


def archive(role, directory, address):
    endpoint = f"ws://{address}/ws/node"
    alive = f"http://{address}/alive"
    if role == "ryzen":
        launcher = f'''#!/bin/sh
set -eu
cd "$(dirname "$0")"
chmod +x manta-node manta-core-tests
export RUSTCODE_HUB_TOKEN=""
./manta-node --virtual-screen --name ryzen --hub {endpoint} --cwd "$PWD" &
node=$!
trap 'kill "$node" 2>/dev/null || true' EXIT
trap 'exit 1' INT TERM
while kill -0 "$node" 2>/dev/null; do
  sleep 5
  curl -fsS --max-time 4 {alive} >/dev/null || break
done
'''
        filename = "start.sh"
        ext = ""
    else:
        launcher = f'''@echo off
cd /d "%~dp0"
set "RUSTCODE_HUB_TOKEN="
powershell.exe -NoProfile -Command "$p=Start-Process -FilePath .\\manta-node.exe -ArgumentList '--virtual-screen','--name','windows','--hub','{endpoint}' -PassThru -NoNewWindow; try {{ while (-not $p.WaitForExit(5000)) {{ try {{ $null=Invoke-WebRequest -UseBasicParsing -TimeoutSec 4 '{alive}' }} catch {{ break }} }} }} finally {{ if (-not $p.HasExited) {{ $p.Kill() }} }}"
'''
        filename = "start.cmd"
        launcher = launcher.replace("\n", "\r\n")
        ext = ".exe"
    buf = io.BytesIO()
    with ZipFile(buf, "w", ZIP_DEFLATED) as z:
        for name in ("manta-node", "manta-core-tests"):
            z.write(directory / role / (name + ext), name + ext)
        entry = ZipInfo(filename)
        entry.create_system = 3
        entry.external_attr = 0o100755 << 16
        z.writestr(entry, launcher)
    return buf.getvalue()


async def run(args):
    if len({args.bind, args.ryzen, args.windows}) != 3:
        raise ValueError("Controller and both peers must have distinct addresses")
    peers = {args.ryzen: "ryzen", args.windows: "windows"}
    address = f"{args.bind}:{args.port}"
    bundles = {role: archive(role, args.artifacts, address) for role in ROLES}
    expected = subprocess.check_output([args.artifacts / "ryzen/manta-core-tests", "agent::tests::", "--list"], text=True)
    names = [s.removesuffix(": test") for s in expected.splitlines() if s.endswith(": test")]
    if not names:
        raise RuntimeError("No core regression tests found")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        loopback = f"127.0.0.1:{sock.getsockname()[1]}"
    token = secrets.token_urlsafe(32)
    connected = {}
    bundle_sha = {role: hashlib.sha256(data).hexdigest() for role, data in bundles.items()}
    state = dict(status="starting", connected=[], devices={}, rounds=[], tests=names, bundle_sha256=bundle_sha,
                 scope="Manta core regression jobs; physical nodes; no LLM calls",
                 expires_at=(datetime.now(timezone.utc) + timedelta(seconds=args.timeout)).isoformat())

    def save():
        args.output.parent.mkdir(parents=True, exist_ok=True)
        scratch = args.output.with_suffix(".tmp")
        scratch.write_text(json.dumps(state, indent=2) + "\n")
        scratch.replace(args.output)

    class Endpoint(WebSocketServerProtocol):
        async def process_request(self, path, headers):
            role = peers.get(self.remote_address[0])
            if role is None:
                return HTTPStatus.FORBIDDEN, [], b"Not an enrolled device\n"
            if path == "/alive":
                return HTTPStatus.OK, [], b"ready\n"
            if path == f"/{role}.zip":
                return HTTPStatus.OK, [("Content-Type", "application/zip")], bundles[role]
            if path != "/ws/node":
                return HTTPStatus.NOT_FOUND, [], b"Unknown resource\n"
            return None

    async def relay(client):
        role = peers[client.remote_address[0]]
        first = await asyncio.wait_for(client.recv(), 6)
        msg = json.loads(first)
        caps = msg.get("capabilities", {})
        if (msg.get("type") != "register" or caps.get("name") != role or
                caps.get("os") != OS[role] or role in connected):
            await client.close(1008, "Unexpected node identity")
            return
        async with connect(f"ws://{loopback}/ws/node", extra_headers={"Authorization": "Bearer " + token}) as hub:
            await hub.send(first)
            ack = await asyncio.wait_for(hub.recv(), 5)
            if json.loads(ack).get("type") != "registered":
                raise RuntimeError("Missing hub registration")
            await client.send(ack)
            connected[role] = caps["node_id"]
            state["devices"][role] = {"os": caps["os"], "arch": caps.get("arch"), "peer": client.remote_address[0]}
            state["connected"] = sorted(connected)
            save()

            async def to_hub():
                async for frame in client:
                    if json.loads(frame).get("type") not in ("heartbeat", "command_response"):
                        return
                    await hub.send(frame)

            async def to_node():
                async for frame in hub:
                    message = json.loads(frame)
                    if message.get("type") == "command_request" and message["command"] == {
                            "action": "shell", "command": COMMAND[role], "timeout_secs": 30}:
                        await client.send(frame)
                    elif message.get("type") == "ping":
                        await client.send(frame)
                    else:
                        return

            tasks = [asyncio.create_task(coro()) for coro in (to_hub, to_node)]
            try:
                await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            finally:
                for task in tasks:
                    task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)
                connected.pop(role, None)
                state["connected"] = sorted(connected)
                save()

    def job(role, node_id):
        body = json.dumps(dict(action="shell", command=COMMAND[role], timeout_secs=30)).encode()
        req = Request(f"http://{loopback}/api/devices/{node_id}/command", data=body,
                      headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        with urlopen(req, timeout=40) as response:
            result = json.load(response)
        lines = set(result["output"].splitlines())
        return result["ok"] and all(f"test {name} ... ok" in lines for name in names)

    async def measure(hub):
        state["status"] = "waiting_for_nodes"
        save()
        while len(connected) != 2:
            if hub.returncode is not None:
                raise RuntimeError("Hub exited")
            await asyncio.sleep(0.25)
        nodes = connected.copy()
        if not all(await asyncio.gather(*(asyncio.to_thread(job, r, nodes[r]) for r in ROLES))):
            raise RuntimeError("A node failed its regression warmup")
        state["status"] = "measuring"
        save()
        # Rotate order to reduce warm-cache and background-load bias.
        for config in ("ryzen", "windows", "pair", "windows", "pair", "ryzen", "pair", "ryzen", "windows"):
            roles = ROLES if config == "pair" else (config,)
            remaining = iter(range(args.jobs))
            async def lane(role):
                passed = attempted = 0
                for _ in remaining:
                    attempted += 1
                    passed += await asyncio.to_thread(job, role, nodes[role])
                return {"attempted": attempted, "passed": passed}
            started = time.perf_counter()
            counts = dict(zip(roles, await asyncio.gather(*(lane(r) for r in roles))))
            elapsed = time.perf_counter() - started
            passed = sum(c["passed"] for c in counts.values())
            state["rounds"].append(dict(configuration=config, counts=counts, seconds=elapsed,
                                        passed_per_second=passed / elapsed))
            save()
        medians = {k: statistics.median(r["passed_per_second"] for r in state["rounds"]
                                        if r["configuration"] == k) for k in (*ROLES, "pair")}
        state.update(status="complete", median_passed_per_second=medians,
                     speedup_over_faster_single=medians["pair"] / max(medians[r] for r in ROLES))

    with tempfile.TemporaryDirectory() as shared:
        hub = await asyncio.create_subprocess_exec(str(args.hub), "--bind", loopback, "--backend", "native",
                "--shared-dir", shared, env=dict(os.environ, RUSTCODE_HUB_TOKEN=token))
        try:
            async with serve(relay, args.bind, args.port, create_protocol=Endpoint, max_size=256 * 1024):
                try:
                    await asyncio.wait_for(measure(hub), timeout=args.timeout)
                finally:
                    # Close upstream first so registered nodes leave before the gateway drains.
                    with contextlib.suppress(ProcessLookupError):
                        hub.terminate()
                    await hub.wait()
        except asyncio.TimeoutError:
            state["status"] = "expired"
            raise SystemExit("Physical-pair benchmark expired")
        except Exception as err:
            state.update(status="failed", error=str(err))
            raise
        finally:
            with contextlib.suppress(ProcessLookupError):
                hub.terminate()
            await hub.wait()
            save()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bind", "ryzen", "windows"):
        parser.add_argument("--" + name, required=True)
    for name in ("hub", "artifacts", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--port", type=int, default=17791)
    parser.add_argument("--timeout", type=int, default=7200)
    parser.add_argument("--jobs", type=int, default=24)
    opt = parser.parse_args()
    if opt.jobs < 2 or opt.timeout <= 0:
        parser.error("at least two jobs and a positive timeout are required")
    asyncio.run(run(opt))
