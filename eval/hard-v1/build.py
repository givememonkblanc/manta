"""Build the frozen data, or verify the snapshot and exercise its positive and negative controls."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import importlib.util
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from coding import coding_cases
from recovery import accepts_permission, accepts_replay, cases, guard_cases, simulate
from workloads import calibration, score_pair, score_queue, terminal_summary, workloads

ROOT = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('measure_coding', ROOT.parents[1] / 'scripts/measure-coding.py')
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)


def check_coding(item):
    task, gold = item
    with TemporaryDirectory() as tmp:
        ws = Path(tmp)
        def install(files):
            for name, contents in files.items():
                (ws/name).write_text(contents, encoding='utf-8')
        install(task['files'])
        reason = runner.verify(task,ws)
        expected = 'mutant_survived_or_tests_errored' if task['category']=='tests' else 'hidden_acceptance_failed'
        if reason != expected:
            raise ValueError((task['id'],'starter',reason))
        install(gold)
        reason = runner.verify(task,ws)
        if reason != 'pass':
            raise ValueError((task['id'],'reference',reason))
        if task['category']=='refactor':
            install({k:v for k,v in task['files'].items() if k in ('batch.py','legacy.py')})
            if runner.verify(task,ws) != 'hidden_acceptance_failed':
                raise ValueError((task['id'],'unused shared implementation accepted'))
    return task['id']


def encoded(obj):
    return (json.dumps(obj,sort_keys=True,indent=2,ensure_ascii=False)+'\n').encode()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--write',action='store_true',help='replace the frozen local snapshot')
    args=parser.parse_args()
    items=list(coding_cases())
    tasks=[t for t,_ in items]
    plans=workloads(tasks)
    # The existing native CLI runner alternates version order by array position.
    by_id={t['id']:t for t in tasks}
    ordered=[by_id[row['task']] for row in plans['paired']]
    faults=list(cases())
    guards=list(guard_cases())
    cal=calibration()
    outputs={'coding.json':ordered, 'workloads.json':plans, 'recovery.json':faults,
             'permission.json':guards, 'calibration.json':cal}
    files={name:encoded(value) for name,value in outputs.items()}
    digests={name:sha256(raw).hexdigest() for name,raw in files.items()}
    for name in ('rust-cases.json','rust-acceptance.patch'):
        digests[name]=sha256((ROOT/name).read_bytes()).hexdigest()
    files['manifest.json']=encoded(digests)
    if args.write:
        for name,raw in files.items():
            (ROOT/name).write_bytes(raw)
    for name,raw in files.items():
        if raw != (ROOT/name).read_bytes():
            raise ValueError(f'snapshot mismatch: {name}')
    assert Counter(t['category'] for t in tasks)==dict.fromkeys(['bug','feature','refactor','tests'],25)
    assert len(by_id)==100 and len(set(r['task'] for r in plans['paired']))==100
    for queue in plans['queues']:
        jobs=queue['jobs']
        assert len(jobs)==len({j['id'] for j in jobs})==100 and {j['task'] for j in jobs}==set(by_id)
        assert [j['release_ms'] for j in jobs]==sorted(j['release_ms'] for j in jobs)
    for row in cal['paired']:
        assert score_pair(row['reference'],row['candidate'])==row['expected'], row['id']
    for row in cal['completion_logs']:
        assert terminal_summary(row['releases'],row['events'])==row['expected'], row['id']
    for row in cal['queue']:
        assert score_queue(row['jobs'],row['reference'],row['candidate'])==row['expected'], row['id']
    assert len({r['id'] for r in faults})==len(faults)==100
    rejected=0
    for row in faults:
        obs=dict(injected=row['triggers'], automatic=True, completed=True, sink=simulate(row))
        assert accepts_replay(row,obs), row['id']
        assert not accepts_replay(row,dict(obs, automatic=False))
        assert not accepts_replay(row,dict(obs, injected=[]))
        rejected += not accepts_replay(row,dict(obs, sink=simulate(row,'checkpoint_only')))
    assert rejected==60
    for row in guards:
        allowed=row['mode']=='execute' and row['approval']=='allow'
        assert (row['expected_files']!=row['initial'])==allowed
        obs=dict(files=row['expected_files'], mutating_dispatches=int(allowed))
        assert accepts_permission(row,obs)
        assert not accepts_permission(row,dict(obs, mutating_dispatches=int(not allowed)))
    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(check_coding,items))
    print('100 coding references accepted; 100 starters and 25 duplicate refactors rejected; 75 test mutants detected.')
    print(f'100 recovery reference replays matched; {rejected} checkpoint-only replays rejected.')
    print('3 paired, 3 queue and 3 terminal-log scoring controls passed; 3 x 100 queued jobs and 15 permission fixtures checked.')


if __name__=='__main__':
    main()
