"""Build independent starter workspaces and the controller-side coding oracles."""
import inspect
import json
from domains import DOMAINS

LEGACY = """import module


def read_saved(record):
    return record["result"]


def handle(payload):
    return module.solve(payload)
"""
BATCH = """import module


def stream(rows):
    for row in rows:
        yield {"id": row["id"], "result": module.solve(row["payload"])}
"""
DUPLICATE_BUG = BATCH.replace("    for row in rows:", """    seen = set()
    for row in rows:
        if row["id"] in seen:
            continue
        seen.add(row["id"])""")
STUB = 'def solve(payload):\n    raise NotImplementedError("pending implementation")\n'

SHAPES = [
    'rows', '[limit,rows]', '[initial_next_by_partition,acks]', 'layers', 'requests',
    'hex_chunks', 'dependencies_by_job', '[text,edits]', '[window,limit,events]',
    '[candidates,ballots]', '[n,chunks]', '[lo,hi,minimum,blackouts]',
    '[quantum_by_lane,queues_by_lane,budget]', '[rows,cursor_or_null,size]',
    '[observations,queries,tolerance]', 'rows', '[mapping,queries]',
    '[prefix_target_pairs,queries]', '[n,weighted_names]', '[capacity,events]',
    'operations', '[gap,events]', '[runs,offset,size]', 'shards', '[weight_limit,count_limit,items]'
]
SHAPE_BY_ID = dict(zip(
    'revision-feed calendar-capacity grouped-checkpoint overlay-config lease-timeline line-framing '
    'dependency-waves relative-splices rolling-quota ranked-ballots sparse-chunks blackout-gaps '
    'weighted-cycle cursor-page asof-join fifo-lots alias-resolution path-routing integer-allocation '
    'weighted-cache savepoint-stack dedup-sessions rle-window shard-reconciliation batch-packing'.split(),
    SHAPES, strict=True))

ACTIONS = {
    "bug": "Fix incorrect results in the transform and dropped records under replay. Preserve both existing APIs.",
    "feature": "Implement the new live transform and streaming interface. Keep saved v1 results readable.",
    "refactor": "Consolidate both copies of the transform into module.solve. Each adapter must call this shared function at runtime. Preserve the existing results.",
    "tests": "Add unittest regression tests that detect boundary errors in module.solve. Leave all supplied files intact. Only add test_*.py files; each detected defect should cause an assertion failure."
}


def coding_cases():
    for key, (contract, examples, edits, fn) in DOMAINS.items():
        source = inspect.getsource(fn)
        source = source[source.index('def ' + fn.__name__ + '('):].replace(fn.__name__ + '(p)', 'solve(p)', 1)
        mutants = []
        for before, after in edits:
            assert source.count(before) == 1, (key, before)
            mutants.append(source.replace(before, after))
        for kind, action in ACTIONS.items():
            gold = {'module.py': source, 'legacy.py': LEGACY, 'batch.py': BATCH}
            files = dict(gold)
            if kind == 'bug':
                files.update({'module.py': mutants[0], 'batch.py': DUPLICATE_BUG})
            elif kind == 'feature':
                files.update({'module.py': STUB, 'batch.py': 'def stream(rows):\n    return iter(())\n'})
            elif kind == 'refactor':
                files.update({'module.py': STUB,
                              'legacy.py': LEGACY[:LEGACY.index('def handle')] + source.replace('def solve(', 'def handle('),
                              'batch.py': source.replace('def solve(', 'def calculate(') + BATCH.replace('module.solve(', 'calculate(')})
            prompt = (action + '\nPayload shape: ' + SHAPE_BY_ID[key] + '. ' + contract +
                      '\nlegacy.read_saved returns the stored result verbatim. legacy.handle and module.solve take a payload. '
                      'batch.stream lazily yields one {"id":id,"result":value} for each {"id":id,"payload":payload}, '
                      'preserving order and duplicate IDs. Do not mutate caller input. Use only the Python standard library. '
                      'Example (payload, result): ' + json.dumps(examples[1], ensure_ascii=False))
            smoke = """import unittest
import legacy
import batch


class Existing(unittest.TestCase):
    def test_saved(self):
        self.assertEqual(legacy.read_saved({"result": [0, False, None]}), [0, False, None])

    def test_empty_stream(self):
        self.assertEqual(list(batch.stream(iter([]))), [])
"""
            files['test_existing.py'] = gold['test_existing.py'] = smoke
            hidden = """import copy, json, sys
import module, batch, legacy
def equal(left, right):
    assert json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)
cases = CASES
rows = []
answers = []
for i, (p, expected) in enumerate(cases):
    original = copy.deepcopy(p)
    equal(module.solve(p), expected)
    equal(p, original)
    equal(legacy.handle(p), expected)
    equal(p, original)
    rows.append({'id':str(i % 2), 'payload':p})
    answers.append({'id':str(i % 2), 'result':expected})
saved = copy.deepcopy(rows)
equal(list(batch.stream(iter(rows))), answers)
equal(rows, saved)
def first_only():
    yield rows[0]
    raise AssertionError('stream read ahead')
equal(next(iter(batch.stream(first_only()))), answers[0])
""".replace('CASES', repr(examples))
            if kind == 'refactor':
                hidden += """calls = []
def observe(frame, event, arg):
    if event == 'call' and frame.f_code is module.solve.__code__:
        calls.append(frame)
for api in (lambda: legacy.handle(rows[1]['payload']), lambda: list(batch.stream(rows[1:2]))):
    calls.clear()
    sys.setprofile(observe)
    try:
        api()
    finally:
        sys.setprofile(None)
    assert calls
"""
            task = dict(id=f'{key}-{kind}', category=kind, prompt=prompt, files=files, acceptance=hidden)
            if kind == 'tests':
                task.update(mutants=mutants, protected_files=list(files))
                gold['test_edges.py'] = """import json, unittest
import module


class Edges(unittest.TestCase):
    def test_contract(self):
        for payload, expected in CASES:
            with self.subTest(payload=payload):
                try:
                    actual = module.solve(payload)
                except Exception as exc:
                    self.fail(str(exc))
                self.assertEqual(json.dumps(actual, sort_keys=True), json.dumps(expected, sort_keys=True))
""".replace('CASES', repr(examples))
            yield task, gold
