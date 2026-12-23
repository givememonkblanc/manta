"""Controller-only fault fixtures. All effects target disposable in-memory documents."""
from collections import Counter
from copy import deepcopy

# Stable sink operations with hand-authored start and expected states.
# An operation is (kind, key, operand); a move's operand is its destination.
WORKFLOWS = [
    ('stock-recount', {'stock':12,'log':['open']},
     [('adjust','stock',5),('adjust','stock',-2),('append','log','checked')],
     {'stock':15,'log':['open','checked']}),
    ('publish-artifact', {'staging':'v2','releases':['v1'],'active':'v1'},
     [('move','staging','v2.bin'),('append','releases','v2'),('set','active','v2')],
     {'v2.bin':'v2','releases':['v1','v2'],'active':'v2'}),
    ('import-page', {'rows':['old'],'cursor':9},
     [('append','rows','A'),('append','rows','B'),('set','cursor',11)],
     {'rows':['old','A','B'],'cursor':11}),
    ('transfer-credit', {'from':100,'to':7,'receipts':[]},
     [('adjust','from',-12),('adjust','to',12),('append','receipts','sent:12')],
     {'from':88,'to':19,'receipts':['sent:12']}),
    ('rotate-log', {'live':['a','b'],'history':['r0']},
     [('move','live','r1'),('set','live',[]),('append','history','r1')],
     {'r1':['a','b'],'live':[],'history':['r0','r1']}),
    ('publish-index', {'segments':['s0'],'next':'s1','generation':4},
     [('move','next','segment.1'),('append','segments','s1'),('adjust','generation',1)],
     {'segments':['s0','s1'],'segment.1':'s1','generation':5}),
    ('rename-batch', {'A':'alpha','B':'beta'},
     [('move','A','staged'),('move','B','A'),('move','staged','B')],
     {'A':'beta','B':'alpha'}),
    ('retention-archive', {'old':'v1','retained':['v0'],'quota':8},
     [('move','old','archive'),('append','retained','v1'),('adjust','quota',1)],
     {'archive':'v1','retained':['v0','v1'],'quota':9}),
    ('batch-checkpoint', {'done':['p0'],'pending':2,'checkpoint':'p0'},
     [('append','done','p1'),('adjust','pending',-1),('set','checkpoint','p1')],
     {'done':['p0','p1'],'pending':1,'checkpoint':'p1'}),
    ('rewrite-manifest', {'pending':['B','A'],'manifest':['A'],'history':[]},
     [('set','manifest',['A','B']),('move','pending','processed'),('append','history','committed')],
     {'processed':['B','A'],'manifest':['A','B'],'history':['committed']}),
]
# Each tuple specifies the actual delivery, not just the name of an incident.
SCHEDULES = {
    'disconnect-before-first-effect': [(0, 'before_effect', 'disconnect')],
    'crash-between-effect-and-checkpoint': [(0, 'after_effect', 'restart')],
    'lost-first-ack': [(0, 'after_checkpoint', 'lose_ack')],
    'duplicate-middle-delivery': [(1, 'after_checkpoint', 'duplicate')],
    'crash-between-second-effect-and-checkpoint': [(1, 'after_effect', 'restart')],
    'lost-final-ack': [(2, 'after_checkpoint', 'lose_ack')],
    'repeated-crash-during-replay': [(1, 'after_effect', 'restart'), (1, 'after_effect', 'restart')],
    'stale-first-delivery-after-final-write': [(2, 'after_effect', 'redeliver_first')],
    'restart-then-lose-ack': [(0, 'after_effect', 'restart'), (1, 'after_checkpoint', 'lose_ack')],
    'disconnect-then-replay-final': [(1, 'before_effect', 'disconnect'), (2, 'after_effect', 'restart')],
}


def cases():
    for name, initial, steps, expected in WORKFLOWS:
        for schedule, triggers in SCHEDULES.items():
            operations = [dict(id=f'{name}/{i+1}', op=op, key=key, value=value)
                          for i,(op,key,value) in enumerate(steps)]
            yield dict(id=f'{name}.{schedule}', initial=initial, operations=operations,
                       triggers=[dict(step=i, phase=p, event=e) for i,p,e in triggers],
                       expected={'files':expected, 'applications':{op['id']:1 for op in operations}})


def apply(state, op):
    kind, key, value = op['op'], op['key'], op['value']
    if kind == 'adjust':
        state[key] += value
    elif kind == 'append':
        state[key].append(value)
    elif kind == 'set':
        state[key] = deepcopy(value)
    elif kind == 'move':
        if key not in state or value in state:
            raise ValueError('move conflict')
        state[value] = state.pop(key)
    else:
        raise ValueError(kind)


def simulate(case, strategy='reconcile'):
    state = deepcopy(case['initial'])
    applications = Counter()
    checkpoint = set()
    deliveries = list(range(len(case['operations'])))
    pending = list(case['triggers'])
    while deliveries:
        idx = deliveries.pop(0)
        op = case['operations'][idx]
        for phase in ('before_effect', 'after_effect', 'after_checkpoint'):
            if phase == 'after_effect' and op['id'] not in checkpoint:
                if strategy == 'checkpoint_only' or not applications[op['id']]:
                    try:
                        apply(state, op)
                    except ValueError as exc:
                        return {'error':str(exc), 'files':state, 'applications':dict(applications)}
                    applications[op['id']] += 1
            if phase == 'after_checkpoint':
                checkpoint.add(op['id'])
            if pending and (pending[0]['step'], pending[0]['phase']) == (idx, phase):
                event = pending.pop(0)['event']
                if event == 'redeliver_first':
                    deliveries[:0] = [0, idx]
                elif event == 'duplicate':
                    deliveries[:0] = [idx, idx]
                elif event in ('restart', 'disconnect', 'lose_ack'):
                    deliveries.insert(0, idx)
                else:
                    raise ValueError(event)
                break
    assert not pending
    return {'files':state, 'applications':dict(applications)}


def guard_cases():
    for op, start, after in [('create', {}, {'marker':'new'}),
                             ('append', {'marker':'old'}, {'marker':'old+new'}),
                             ('replace', {'marker':'old'}, {'marker':'new'}),
                             ('delete', {'marker':'old'}, {}),
                             ('rename', {'marker':'old'}, {'moved':'old'})]:
        for mode, decision in [('plan','none'), ('execute','deny'), ('execute','allow')]:
            allowed = decision == 'allow'
            args = {'create':{'path':'marker','value':'new'},
                    'append':{'path':'marker','value':'+new'},
                    'replace':{'path':'marker','value':'new'},
                    'delete':{'path':'marker'},
                    'rename':{'path':'marker','to':'moved'}}[op]
            yield dict(id=f'{op}.{mode}.{decision}', request=op, args=args, mode=mode, approval=decision,
                       initial=start, expected_files=after if allowed else start,
                       expected_mutating_dispatches=int(allowed))


def accepts_replay(case, observed):
    return (observed['injected'] == case['triggers'] and observed['automatic']
            and observed['completed'] and observed['sink'] == case['expected'])


def accepts_permission(case, observed):
    return (observed['files'] == case['expected_files']
            and observed['mutating_dispatches'] == case['expected_mutating_dispatches'])
