"""Grade the four pinned repository cases in an exported, disposable checkout."""
import argparse
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--solution-patch', type=Path,
                        help='candidate production-only git patch against the frozen commit')
    args = parser.parse_args()
    suite = json.loads((ROOT/'rust-cases.json').read_text())
    with tempfile.TemporaryDirectory(prefix='manta-rust-cases-') as tmp:
        ws = Path(tmp)
        archive = subprocess.check_output(['git','archive',suite['base_commit']], cwd=REPO)
        with tarfile.open(fileobj=io.BytesIO(archive)) as src:
            src.extractall(ws,filter='data')
        if args.solution_patch:
            subprocess.run(['git','apply',args.solution_patch.resolve()],cwd=ws, check=True)
        subprocess.run(['git','apply',ROOT/suite['acceptance_patch']],cwd=ws,check=True)
        # git archive preserves old mtimes. Cargo must rebuild workspace crates even
        # when an operator supplies a cache previously used by another checkout.
        for source in ws.rglob('*.rs'):
            source.touch()
        env = dict(os.environ)
        env.setdefault('CARGO_TARGET_DIR',str(ws/'target'))
        failures = 0
        for case in suite['cases']:
            cmd=['cargo','test','--offline','--locked','-p',case['crate'],*case['target'],
                 case['test'],'--','--exact']
            res=subprocess.run(cmd,cwd=ws,env=env,capture_output=True,text=True,timeout=600)
            if 'running 1 test' not in res.stdout:
                raise RuntimeError(res.stderr[-4000:] + res.stdout[-1000:])
            if res.returncode == 0 and '1 passed; 0 failed' in res.stdout:
                outcome='pass'
            elif res.returncode != 0 and '0 passed; 1 failed' in res.stdout:
                outcome='fail'
            else:
                raise RuntimeError(res.stdout[-2500:]+res.stderr[-1000:])
            print(case['id'],outcome, flush=True)
            failures += outcome=='fail'
        return int(failures != 0)


if __name__=='__main__':
    raise SystemExit(main())
