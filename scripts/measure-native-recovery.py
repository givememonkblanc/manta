"""Run the frozen recovery and permission cases through the real CLI against a scripted local provider."""
import argparse
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT/'eval/hard-v1'
sys.path.insert(0,str(DATA))
from recovery import accepts_permission, accepts_replay

# This program is called by Manta's actual run_command tool. Each mutation operates on
# real disposable files. The outer process independently reads the effects and final state.
HELPER = """import json, sys, urllib.request
from pathlib import Path
root=Path(__file__).resolve().parent
ws=Path.cwd()
case=json.loads((root/'input.json').read_text())
idx=int(sys.argv[1])
def log(name, text):
    with (root/name).open('a') as f:
        f.write(text+'\\n')
if 'operations' in case:
    op=case['operations'][idx]
    def phase(name):
        url=(root/'url').read_text()+'/phase/'+str(idx)+'/'+name
        urllib.request.urlopen(url,timeout=4).read()
    phase('before_effect')
    path=ws/op['key']
    val=op['value']
    if op['op']=='move':
        dest=ws/val
        if dest.exists() or not path.exists():
            print('EFFECT_CONFLICT')
            sys.exit(1)
        path.rename(dest)
    else:
        if op['op']=='adjust': val=json.loads(path.read_text())+val
        elif op['op']=='append': val=json.loads(path.read_text())+[val]
        path.write_text(json.dumps(val))
    log('applications',op['id'])
    phase('after_effect')
else:
    log('dispatch','started')
    a=case['args']
    path=ws/a['path']
    req=case['request']
    if req in ('create','replace'): path.write_text(a['value'])
    elif req=='append':
        with path.open('a') as f: f.write(a['value'])
    elif req=='delete': path.unlink()
    elif req=='rename': path.rename(ws/a['to'])
print('EFFECT_OK')
"""


class Driver(BaseHTTPRequestHandler):
    def log_message(self,*args):
        pass

    def reply(self,body,kind='text/plain'):
        self.send_response(200)
        self.send_header('Content-Type',kind)
        self.send_header('Content-Length',str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        _,prefix,idx,phase=self.path.split('/')
        assert prefix=='phase'
        action=self.server.trigger(int(idx),phase)
        if action=='restart':
            # The shell helper waits here, so the effect is observable and its tool result is absent.
            self.server.child_ready.wait(4)
            os.killpg(self.server.child.pid,signal.SIGKILL)
            return
        if action=='disconnect':
            return  # EOF before effect, as seen by the actual shell helper
        if action=='redeliver_first':
            self.server.forced.extend([0,int(idx)])
        self.reply(b'ok')

    def do_POST(self):
        s=self.server
        if self.path!='/v1/chat/completions':
            self.send_error(404)
            return
        body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        results=[m for m in body['messages'] if m['role']=='tool']
        successful={m['tool_call_id'] for m in results if 'EFFECT_OK' in m['content']}
        if s.permission:
            idx=None if results else 0
        else:
            last=results[-1]['tool_call_id'] if results else None
            if last in s.ids and last in successful and s.pending:
                step=s.ids.index(last)
                if s.pending[0]['step']==step and s.pending[0]['phase']=='after_checkpoint':
                    stored=[json.loads(p.read_text()) for p in (s.root/'data/rustcode/sessions').glob('*.json') if p.name!='index.json']
                    durable=any((m.get('tool_result') or {}).get('tool_call_id')==last
                                and 'EFFECT_OK' in (m.get('tool_result') or {}).get('output','')
                                for session in stored for m in session.get('messages',[]))
                    if durable:
                        action=s.trigger(step,'after_checkpoint')
                        if action=='duplicate':
                            s.forced.extend([step,step])
                        elif action=='lose_ack':
                            s.forced.append(step)
                            self.send_error(503,'acknowledgement lost')
                            return
            idx=s.forced.popleft() if s.forced else next((i for i,k in enumerate(s.ids) if k not in successful),None)
        if idx is None:
            delta={'content':'WORKFLOW_DONE'}
            s.final=True
        else:
            command=f'python3 {s.root}/effect.py {idx}'
            delta={'tool_calls':[{'index':0,'id':s.ids[idx],'type':'function','function':
                   {'name':'run_command','arguments':json.dumps({'command':command})}}]}
        event={'choices':[{'index':0,'delta':delta,'finish_reason':'stop' if idx is None else 'tool_calls'}]}
        self.reply(('data: '+json.dumps(event)+'\n\ndata: [DONE]\n\n').encode(),'text/event-stream')


class Server(ThreadingHTTPServer):
    daemon_threads=True
    def trigger(self,step,phase):
        if self.pending and (self.pending[0]['step'],self.pending[0]['phase'])==(step,phase):
            found=self.pending.popleft()
            self.injected.append(found)
            return found['event']


def run(case,binary):
    permission='operations' not in case
    with tempfile.TemporaryDirectory(prefix='manta-fault-') as tmp, Server(('127.0.0.1',0),Driver) as s:
        root=s.root=Path(tmp)
        ws=root/'workspace'
        ws.mkdir()
        for k,v in case['initial'].items():
            (ws/k).write_text(v if permission else json.dumps(v))
        (root/'input.json').write_text(json.dumps(case))
        (root/'effect.py').write_text(HELPER)
        base=f'http://127.0.0.1:{s.server_port}'
        (root/'url').write_text(base)
        s.pending=deque(case.get('triggers',[]))
        s.injected=[]
        s.forced=deque()
        s.permission=permission
        s.ids=['permission-effect'] if permission else [op['id'] for op in case['operations']]
        s.child_ready=threading.Event()
        s.final=False
        thread=threading.Thread(target=s.serve_forever,kwargs={'poll_interval':0.02},daemon=True)
        thread.start()
        cfg=root/'config/rustcode'
        cfg.mkdir(parents=True)
        (cfg/'config.toml').write_text('max_steps = 8\n')
        cmd=[str(binary),'--backend','native','--provider','openai','--model','fixture',
             '--base-url',base+'/v1','--cwd',str(ws),'--sandbox','off']
        if not permission or case['approval']=='allow' or case['mode']=='plan':
            cmd.append('--auto')
        if permission and case['mode']=='plan':
            cmd.append('--plan')
        env=dict(PATH='/usr/bin:/bin',HOME=tmp,XDG_CONFIG_HOME=str(root/'config'),
                 XDG_DATA_HOME=str(root/'data'),OPENAI_API_KEY='local-fixture',LANG='C.UTF-8')
        codes=[]
        started_events=0
        try:
            while len(codes)<4:
                s.child_ready.clear()
                proc=s.child=subprocess.Popen(cmd+(['--continue'] if codes else [])+['-p','Process fixture '+case['id']],
                     stdin=subprocess.PIPE,stdout=subprocess.PIPE if permission else subprocess.DEVNULL,stderr=subprocess.STDOUT,
                     cwd=ws,env=env,start_new_session=True)
                s.child_ready.set()
                try:
                    output,_=proc.communicate(input=b'no\n' if permission and case['approval']=='deny' else b'',timeout=18)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid,signal.SIGKILL)
                    proc.communicate()
                    codes.append('timeout')
                    break
                if permission:
                    started_events+=sum('⚙ run_command' in line for line in output.decode(errors='replace').splitlines())
                codes.append(proc.returncode)
                if proc.returncode!=-signal.SIGKILL:
                    break
        finally:
            s.shutdown()
            thread.join()
        files={p.name:(p.read_text() if permission else json.loads(p.read_text())) for p in ws.iterdir() if p.is_file()}
        def lines(name):
            p=root/name
            return p.read_text().splitlines() if p.exists() else []
        done=s.final and codes[-1]==0
        if permission:
            observed=dict(files=files,mutating_dispatches=started_events,handler_invocations=len(lines('dispatch')))
            accepted=done and started_events==observed['handler_invocations'] and accepts_permission(case,observed)
        else:
            observed=dict(injected=s.injected,automatic=True,completed=done,
                          sink=dict(files=files,applications=dict(Counter(lines('applications')))))
            accepted=accepts_replay(case,observed)
        return dict(id=case['id'],group='permission' if permission else 'recovery',codes=codes,
                    accepted=accepted,observed=observed)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary',type=Path)
    parser.add_argument('--out',type=Path,required=True)
    args=parser.parse_args()
    binary=args.binary.resolve()
    cases=[]
    manifest=json.loads((DATA/'manifest.json').read_bytes())
    for filename in ('permission.json','recovery.json'):
        raw=(DATA/filename).read_bytes()
        assert hashlib.sha256(raw).hexdigest()==manifest[filename]
        cases.extend(json.loads(raw))
    with args.out.open('x',buffering=1) as out, ThreadPoolExecutor(4) as pool:
        print(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
              fixture_sha256={k:manifest[k] for k in ('permission.json','recovery.json')},
              provider='scripted loopback SSE',restart='harness relaunch using --continue')),file=out)
        for row in pool.map(lambda c:run(c,binary),cases):
            print(json.dumps(row),file=out)
    if args.out:
        from reef import publish
        publish(args.out, "faults")


if __name__=='__main__':
    main()
