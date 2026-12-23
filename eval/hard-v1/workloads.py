"""Frozen work assignments and synthetic observations with hand-computed answers."""
from fractions import Fraction
from statistics import median


def workloads(tasks):
    # Interleave families so one domain's four related workspaces never run back to back.
    ids = [tasks[(i * 37) % 100]['id'] for i in range(100)]
    paired = [dict(task=t, first='reference' if i % 2 == 0 else 'candidate')
              for i,t in enumerate(ids)]
    queues = []
    for mode, stride in [('burst',1), ('staggered',13), ('late-wave',29)]:
        jobs = []
        for i in range(100):
            release = {'burst':0, 'staggered':i//5*1000, 'late-wave':30000 if i >= 75 else 0}[mode]
            jobs.append(dict(id=f'{mode}-{i:03d}', task=ids[(i*stride)%100], release_ms=release))
        queues.append(dict(id=mode, jobs=jobs))
    return dict(paired=paired, queues=queues,
                protocol=dict(attempts_per_build=1, max_steps=20, timeout_seconds=240,
                              required_successes=70, median_time_reduction_pct=30, cost_reduction_pct=25,
                              physical_node_counts=[1,4], global_concurrent_model_calls=4,
                              minimum_throughput_ratio=3, maximum_success_drop_pp=2))


def calibration():
    # Costs are synthetic microcredits for whole attempts, including failures and retries.
    def attempts(costs, times, passed):
        return [dict(id=letter, elapsed_ms=t, cost=c, accepted=a)
                for letter,t,c,a in zip('ABCDE',times,costs,passed,strict=True)]
    base = attempts([30,20,40,10,20],[100,300,700,110,20],[True,True,True,False,False])
    candidate = attempts([20,15,10,5,10],[70,210,500,25,400],[True,True,False,True,False])
    return dict(paired=[
        dict(id='asymmetric-success', reference=base, candidate=candidate,
             expected={'time_reduction_pct':30,'cost_reduction_pct':50}),
        dict(id='unbilled-failed-call', reference=base,
             candidate=[dict(r,cost=None) if r['id']=='E' else r for r in candidate],
             expected={'time_reduction_pct':30,'cost_reduction_pct':None}),
        dict(id='zero-success', reference=base, candidate=[dict(r,accepted=False) for r in candidate],
             expected={'time_reduction_pct':None,'cost_reduction_pct':None})],
        completion_logs=[
            dict(id='duplicate-terminal-delivery', releases={'a':0,'b':200,'c':900},
                 events=[['b',500,'pass'],['a',650,'fail'],['b',500,'pass'],['c',1400,'timeout']],
                 expected=[1,1400]),
            dict(id='missing-late-job',releases={'a':0,'b':900},events=[['a',300,'pass']],expected=None),
            dict(id='conflicting-terminal-results',releases={'a':0},events=[['a',500,'pass'],['a',600,'fail']],expected=None)],
        queue=[
            dict(id='exact-limits', jobs=100, reference=[100,500000], candidate=[98,160000],
                 expected={'ratio':3.0625,'drop_pp':2,'pass':True}),
            dict(id='fast-but-more-failures', jobs=100, reference=[100,500000], candidate=[95,125000],
                 expected={'ratio':3.8,'drop_pp':5,'pass':False}),
            dict(id='success-but-slow', jobs=100, reference=[100,500000], candidate=[100,200000],
                 expected={'ratio':2.5,'drop_pp':0,'pass':False})])


def score_pair(baseline, candidate):
    ref = {r['id']:r for r in baseline}
    cand = {r['id']:r for r in candidate}
    if len(ref) != len(baseline) or len(cand) != len(candidate) or ref.keys() != cand.keys():
        raise ValueError('paired attempts must cover identical IDs exactly once')
    both = [i for i in ref if ref[i]['accepted'] and cand[i]['accepted']]
    def cost(rows):
        passed = sum(r['accepted'] for r in rows)
        if passed and all(r['cost'] is not None for r in rows):
            return Fraction(sum(r['cost'] for r in rows),passed)
    def reduction(a,b):
        return float(100*(1-Fraction(b)/Fraction(a))) if a and b is not None else None
    timing = reduction(median([ref[i]['elapsed_ms'] for i in both]),
                       median([cand[i]['elapsed_ms'] for i in both])) if both else None
    return dict(time_reduction_pct=timing, cost_reduction_pct=reduction(cost(baseline),cost(candidate)))


def score_queue(jobs, reference, candidate):
    passed1,time1 = reference
    passed4,time4 = candidate
    ratio = Fraction(passed4*time1,passed1*time4)
    drop = Fraction(100*(passed1-passed4),jobs)
    return {'ratio':float(ratio),'drop_pp':float(drop),'pass':ratio >= 3 and drop <= 2}


def terminal_summary(releases, events):
    terminal = {}
    for job,end_ms,outcome in events:
        if job not in releases or end_ms < releases[job] or outcome not in ('pass','fail','timeout'):
            return None
        result = (end_ms,outcome)
        if job in terminal and terminal[job] != result:
            return None
        terminal[job] = result
    if terminal.keys() != releases.keys() or not terminal:
        return None
    return [sum(outcome=='pass' for _,outcome in terminal.values()),max(end for end,_ in terminal.values())]
