"""Run the pinned suite in isolated workspaces. Retain per-attempt provider usage, never prompts or credentials."""
import argparse
from collections import Counter
import concurrent.futures
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
import random
from pathlib import Path
import secrets
import threading
from types import SimpleNamespace
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("measure", ROOT/"scripts/measure-coding.py")
measure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(measure)


ORDER_SEED = 20261220

def pair_order(tasks):
    rng = random.Random(ORDER_SEED)
    by_category = {}
    for task in tasks:
        by_category.setdefault(task["category"], []).append(task["id"])
    reference_first = set()
    for index, category in enumerate(sorted(by_category)):
        ids = sorted(by_category[category])
        rng.shuffle(ids)
        reference_first.update(ids[:(len(ids) + index % 2) // 2])
    return reference_first


class Relay(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        token = self.headers.get('Authorization', '').removeprefix('Bearer ')
        with self.server.lock:
            usage_log = self.server.active.get(token)
        if usage_log is None or self.path != '/v1/chat/completions':
            self.send_error(403)
            return
        conn = http.client.HTTPConnection(self.server.upstream.hostname, self.server.upstream.port, timeout=240)
        record = {'status':None, 'usage':None, 'done':False}
        usage_log.append(record)
        try:
            body = self.rfile.read(int(self.headers['Content-Length']))
            conn.request('POST', self.path, body, {'Content-Type':'application/json',
                         'Authorization':'Bearer '+self.server.key})
            upstream = conn.getresponse()
            record['status'] = upstream.status
            self.send_response(upstream.status)
            self.send_header('Content-Type', upstream.getheader('Content-Type','text/event-stream'))
            self.end_headers()
            for line in upstream:
                if line.startswith(b'data:'):
                    data = line[5:].strip()
                    if data == b'[DONE]':
                        record['done'] = True
                    elif data:
                        try:
                            usage = json.loads(data).get('usage')
                            if isinstance(usage,dict):
                                record['usage'] = {k:v for k,v in usage.items() if isinstance(v,(int,float,dict))}
                        except ValueError:
                            pass
                self.wfile.write(line)
                self.wfile.flush()
        except (OSError,http.client.HTTPException):
            record['transport_error'] = True
        finally:
            conn.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('reference','candidate','out'):
        parser.add_argument('--'+name,type=Path,required=True)
    parser.add_argument('--url',required=True)
    parser.add_argument('--model',required=True)
    parser.add_argument('--workers',type=int,choices=range(1,5),default=4)
    parser.add_argument('--smoke',action='store_true',
                        help='Run two tasks per category for local diagnosis only. Skip Reef publication.')
    args=parser.parse_args()
    suite=ROOT/'eval/hard-v1/coding.json'
    digest=lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
    binaries={k:getattr(args,k).resolve() for k in ('reference','candidate')}
    hashes={k:digest(p) for k,p in binaries.items()}
    assert len(set(hashes.values()))==2
    assert digest(suite)==json.loads((suite.parent/'manifest.json').read_bytes())[suite.name]
    tasks=json.loads(suite.read_bytes())
    if args.smoke:
        tasks=tasks[:8]
        if Counter(t["category"] for t in tasks) != {"bug":2,"feature":2,"refactor":2,"tests":2}:
            parser.error('the pinned smoke subset has changed')
    upstream=urlsplit(args.url)
    if upstream.scheme!='http' or upstream.hostname!='127.0.0.1':
        parser.error('expected a loopback HTTP tunnel')
    with ThreadingHTTPServer(('127.0.0.1',0),Relay) as server, args.out.open('x',buffering=1) as out:
        server.active={}
        server.lock=threading.Lock()
        server.upstream=upstream
        server.key=os.environ['OPENAI_API_KEY']
        threading.Thread(target=server.serve_forever,daemon=True).start()
        def emit(row):
            with server.lock:
                print(json.dumps(row),file=out,flush=True)
        emit(dict(model=args.model,binary_sha256=hashes,suite_sha256=digest(suite),workers=args.workers,
                  steps=20,seconds=240,isolation='bubblewrap',order='counterbalanced within category', order_seed=ORDER_SEED,
                  **({"scope":"smoke","task_ids":[t["id"] for t in tasks]} if args.smoke else {})))
        reference_first = pair_order(tasks)
        def pair(task):
            for label in (('reference','candidate') if task["id"] in reference_first else ('candidate','reference')):
                key=secrets.token_urlsafe(24)
                calls=[]
                with server.lock:
                    server.active[key]=calls
                settings=SimpleNamespace(steps=20,seconds=240,model=args.model,trial_key=key,
                        isolate=True,url=f'http://127.0.0.1:{server.server_port}/v1')
                try:
                    row=measure.one(binaries[label],label,task,settings)
                finally:
                    with server.lock:
                        del server.active[key]
                row['provider_calls']=calls
                emit(row)
        with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
            list(pool.map(pair,tasks))
        server.shutdown()
    if not args.smoke:
        from reef import publish
        publish(args.out, "coding")


if __name__=='__main__':
    main()
