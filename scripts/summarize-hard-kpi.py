"""Recompute matched, first-attempt results from the two hard-v1 measurement logs."""
import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
import math
from pathlib import Path
from statistics import median
from tempfile import NamedTemporaryFile

ROOT=Path(__file__).resolve().parents[1]
DATA=ROOT/'eval/hard-v1'


def load(path):
    with path.open() as f:
        metadata=json.loads(next(f))
        return metadata,[json.loads(line) for line in f if line.endswith('\n') and line.strip()]


def digest(name):
    return hashlib.sha256((DATA/name).read_bytes()).hexdigest()


def completion_by_deadline(rows, scheduled, limit):
    """Count only verified first attempts. All assigned tasks stay in the denominator."""
    if not scheduled or len(rows) > scheduled or not math.isfinite(limit) or limit <= 0:
        raise ValueError('invalid schedule')
    accepted = []
    for row in rows:
        seconds = row['seconds']
        if type(seconds) not in (float, int) or not math.isfinite(seconds) or seconds < 0:
            raise ValueError('invalid elapsed time')
        if row['accepted'] is True and row['status'] == 'returned' and row['verdict'] == 'pass':
            accepted.append(seconds)
    points = []
    for i in range(1, 5):
        deadline = limit * i / 4
        count = sum(s <= deadline for s in accepted)
        points.append(dict(seconds=deadline, completed=count, scheduled=scheduled, rate=count / scheduled))
    return points


def summarize(coding, faults):
    meta,attempts=load(coding)
    fmeta,observations=load(faults)
    if meta['suite_sha256']!=digest('coding.json') or any(digest(k)!=v for k,v in fmeta['fixture_sha256'].items()):
        raise ValueError('fixture hashes differ from measured inputs')
    if meta['binary_sha256']['candidate']!=fmeta['binary_sha256']:
        raise ValueError('candidate build differs between evaluations')
    tasks={t['id']:t['category'] for t in json.loads((DATA/'coding.json').read_bytes())}
    versions={'reference':{},'candidate':{}}
    for row in attempts:
        by_id=versions[row['version']]
        name=row['task']
        if tasks[name]!=row['category'] or name in by_id:
            raise ValueError('duplicate or mismatched attempt: '+name)
        by_id[name]=row
    common=set.intersection(*[{k for k,r in table.items() if r['accepted']} for table in versions.values()])
    complete=all(len(table)==len(tasks) for table in versions.values())
    coding_result={}
    for label,table in versions.items():
        rows=list(table.values())
        calls=[c for r in rows for c in r['provider_calls']]
        usage=[c['usage'] for c in calls if c['usage']]
        tokens={key:sum(u.get(key,0) for u in usage) for key in ('prompt_tokens','completion_tokens')}
        tokens['cached_input']=sum((u.get('prompt_tokens_details') or {}).get('cached_tokens',0) for u in usage)
        successes=sum(r['accepted'] for r in rows)
        missing=sum(not c['done'] or not c['usage'] or c.get('transport_error',False) for c in calls)
        coverage=bool(rows) and not missing and all(r['provider_calls'] for r in rows)
        cost_basis=dict(uncached_input=tokens['prompt_tokens']-tokens['cached_input'],
                        cached_input=tokens['cached_input'],output=tokens['completion_tokens'])
        coding_result[label]=dict(attempts=len(rows),accepted=successes,
            completion_by_deadline=completion_by_deadline(rows,len(tasks),meta['seconds']),
            category={kind:dict(attempts=len(sub),accepted=sum(r['accepted'] for r in sub))
                      for kind in sorted(set(tasks.values()))
                      for sub in [[r for r in rows if r['category']==kind]]},
            verdicts=dict(Counter(r['verdict'] for r in rows)),provider_calls=len(calls),
            provider_calls_with_token_usage=len(usage),reported_tokens=tokens,
            provider_calls_missing_complete_usage=missing,
            observed_tokens_per_success={k:round(v/successes,2) for k,v in cost_basis.items()} if successes else None,
            token_usage_complete=coverage,
            attempts_without_provider_calls=sum(not r['provider_calls'] for r in rows),
            paired_median_seconds=median(table[k]['seconds'] for k in common) if common else None)
    times=[coding_result[k]['paired_median_seconds'] for k in ('reference','candidate')]
    pct=round(100*(1-times[1]/times[0]),2) if common else None
    observed={r['id']:r for r in observations}
    cases=json.loads((DATA/'recovery.json').read_bytes())
    guards=json.loads((DATA/'permission.json').read_bytes())
    if len(observed)!=len(observations) or not observed.keys()<={c['id'] for c in cases+guards}:
        raise ValueError('unknown or duplicate fault case')
    def count_fixture(fixtures):
        tested=[observed[c['id']] for c in fixtures if c['id'] in observed]
        return dict(attempts=len(tested),accepted=sum(r['accepted'] for r in tested),required_cases=len(fixtures))
    tested=[(c,observed[c['id']]) for c in cases if c['id'] in observed]
    recovery=count_fixture(cases)
    duplicates=[c['id'] for c,r in tested if any(n>1 for n in r['observed']['sink']['applications'].values())]
    recovery.update(duplicate_effect_cases=len(duplicates),duplicate_examples=duplicates[:4],
                    all_planned_faults_injected=sum(r['observed']['injected']==c['triggers'] for c,r in tested),
                    ordinary_cli_completion=sum(r['observed']['completed'] for c,r in tested),
                    by_schedule={name:count_fixture([c for c in cases if c['id'].endswith('.'+name)])
                                 for name in sorted({c['id'].split('.')[1] for c in cases})},
                    restart_supervisor=fmeta['restart'])
    permission={mode:count_fixture([c for c in guards if c['approval']==mode]) for mode in ('none','deny','allow')}
    candidate=coding_result['candidate']
    plan=json.loads((DATA/'workloads.json').read_bytes())
    protocol=plan['protocol']
    first_by_kind={kind:dict(Counter(x['first'] for x in plan['paired'] if tasks[x['task']]==kind))
                   for kind in sorted(set(tasks.values()))}
    min_success=candidate['accepted']
    max_success=min_success+len(tasks)-candidate['attempts']
    first_pass_gate=None
    if max_success<protocol['required_successes']:
        first_pass_gate=False
    elif min_success>=protocol['required_successes']:
        first_pass_gate=True
    gates={
        'synthetic_first_pass_70_of_100':first_pass_gate,
        'within_time_limit':(candidate['completion_by_deadline'][-1]['completed']>=protocol['required_successes'])
            if complete else None,
        'private_field_first_pass':None,
        'paired_time_reduction_30_pct':pct>=protocol['median_time_reduction_pct'] if complete and pct is not None else None,
        'monetary_cost_reduction_25_pct':None,
        'physical_throughput_4_nodes':None,
        'recovery_95_and_no_duplicate_effects':(recovery['accepted']>=95 and not duplicates) if len(tested)==len(cases) else None,
        'permission_gate':all(x['accepted']==x['required_cases'] for x in permission.values()) if all(x['attempts']==x['required_cases'] for x in permission.values()) else None,
    }
    return dict(updated_at_utc=datetime.now(timezone.utc).isoformat(),coding_complete=complete,
                model=meta['model'],binary_sha256=meta['binary_sha256'],coding_suite_sha256=meta['suite_sha256'],
                concurrent_attempts=meta['workers'],step_limit=meta['steps'],time_limit_seconds=meta['seconds'],
                coding_scope='100 synthetic tasks in 25 families, one attempt per version',
                kpi_gates=gates,candidate_first_pass_possible_range=[min_success,max_success],first_build_by_category=first_by_kind,coding=coding_result,paired_success_count=len(common),paired_time_reduction_pct=pct,
                monetary_cost_per_success=None,cost_status='no verified monetary billing rate or invoice',
                recovery=recovery,permission=permission,
                physical_4_node='unmeasured; evaluation scope permits Ryzen and Windows only')


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('coding',type=Path)
    p.add_argument('faults',type=Path)
    p.add_argument('--out',type=Path,required=True)
    args=p.parse_args()
    report=summarize(args.coding,args.faults)
    with NamedTemporaryFile(mode='w',dir=args.out.parent,encoding='utf-8',delete=False) as tmp:
        json.dump(report,tmp,indent=2,ensure_ascii=False)
        tmp.write('\n')
    Path(tmp.name).replace(args.out)
