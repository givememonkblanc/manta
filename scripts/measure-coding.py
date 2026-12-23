"""Paired native CLI evaluation with independent acceptance checks in fresh workspaces."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def isolated(root, cwd, binary=None):
    command = ["bwrap", "--die-with-parent", "--unshare-pid", "--unshare-ipc", "--unshare-uts",
               "--ro-bind", "/usr", "/usr", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
               "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib",
               "--symlink", "usr/lib64", "/lib64", "--ro-bind-try", "/etc/alternatives", "/etc/alternatives",
               "--bind", str(root), str(root), "--chdir", str(cwd)]
    if binary is None:
        return command + ["--unshare-net"]
    return command + ["--ro-bind", str(binary), "/manta"]


def verify(task, ws, isolate=False):
    def python(folder):
        prefix = isolated(folder, folder) if isolate else []
        return prefix + [sys.executable, "-B"]

    def check(*args):
        return subprocess.run(python(ws) + list(args), cwd=ws, timeout=12,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0
    # Run the pristine regression even if the model adds cases to the visible suite.
    if not check("-c", task["files"]["test_existing.py"] + "\nunittest.main()"):
        return "original_regression_failed"
    if not check("-m", "unittest", "discover", "-s", "."):
        return "workspace_tests_failed"
    if not check("-c", task["acceptance"]):
        return "hidden_acceptance_failed"
    if not task.get("mutants"):
        return "pass"
    if task.get("protected_files"):
        allowed = set(task["protected_files"])
        for path in ws.iterdir():
            if path.name not in allowed | {".git", "__pycache__"} and not (path.is_file() and path.match("test_*.py")):
                return "unexpected_workspace_file"
    for name in task.get("protected_files", ("module.py", "test_existing.py")):
        if (ws / name).read_text() != task["files"][name]:
            return "protected_file_changed"
    # Run only added tests against each fixture mutation so the supplied test cannot win credit.
    with tempfile.TemporaryDirectory() as tmp:
        variant = Path(tmp) / "case"
        shutil.copytree(ws, variant, ignore=shutil.ignore_patterns(".git", "__pycache__"))
        (variant / "test_existing.py").unlink()
        for mutant in task["mutants"]:
            (variant / "module.py").write_text(mutant)
            r = subprocess.run(python(variant) + ["-m", "unittest", "discover"], cwd=variant,
                               capture_output=True, text=True, timeout=12)
            if r.returncode != 1 or not re.search(r"FAILED \(failures=[1-9]", r.stderr):
                return "mutant_survived_or_tests_errored"
    return "pass"


def one(binary, label, task, args):
    with tempfile.TemporaryDirectory(prefix="manta-trial-") as tmp:
        root = Path(tmp)
        ws = root / "workspace"
        ws.mkdir()
        for name, contents in task["files"].items():
            (ws / name).write_text(contents)
        subprocess.run(["git", "init", "-q", ws], check=True)
        cfg = root / "config" / "rustcode"
        cfg.mkdir(parents=True)
        (cfg / "config.toml").write_text(f"max_steps = {args.steps}\n")
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
                   NO_COLOR="1", PYTHONDONTWRITEBYTECODE="1")
        cmd = [binary, "--backend", "native", "--provider", "openai", "--model", args.model,
               "--base-url", args.url, "--auto", "--cwd", ws, "-p", task["prompt"]]
        isolate = getattr(args, "isolate", False)
        if isolate:
            env = {k: env[k] for k in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "NO_COLOR", "PYTHONDONTWRITEBYTECODE")}
            env.update(PATH="/usr/bin:/bin", HOME=str(root), LANG="C.UTF-8", OPENAI_API_KEY=args.trial_key)
            cmd = isolated(root, ws, binary) + ["/manta", "--sandbox", "off", *cmd[1:]]
        started = time.monotonic()
        with subprocess.Popen(cmd, cwd=ws, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, stdin=subprocess.DEVNULL,
                              start_new_session=True) as proc:
            try:
                output = proc.communicate(timeout=args.seconds)[0]
                status = "returned" if proc.returncode == 0 else "cli_failed"
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                output = proc.communicate()[0]
                status = "timeout"
        seconds = time.monotonic() - started
        try:
            verdict = verify(task, ws, isolate) if status == "returned" else status
        except (OSError, subprocess.TimeoutExpired, UnicodeError):
            verdict = "acceptance_infrastructure_error"
        matches = re.findall(r"tokens: (\d+) in / (\d+) out", output)
        usage = [int(n) for n in matches[-1]] if matches else None
        return dict(task=task["id"], category=task["category"], version=label, status=status,
                    verdict=verdict, accepted=verdict == "pass", seconds=round(seconds, 3), reported_in_out_tokens=usage)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--suite", type=Path, required=True)
    p.add_argument("--reference", type=Path, required=True)
    p.add_argument("--candidate", type=Path, required=True)
    p.add_argument("--model", required=True)
    p.add_argument("--url", required=True)
    p.add_argument("--steps", type=int, default=10)
    p.add_argument("--seconds", type=int, default=180)
    args = p.parse_args()
    tasks = json.loads(args.suite.read_bytes())
    versions = [("reference", args.reference.resolve()), ("candidate", args.candidate.resolve())]
    if args.reference.samefile(args.candidate) or versions[0][1].read_bytes() == versions[1][1].read_bytes():
        p.error("reference and candidate must be distinct builds")
    print(json.dumps(dict(model=args.model, suite_sha256=hashlib.sha256(args.suite.read_bytes()).hexdigest(),
                          steps=args.steps, timeout_seconds=args.seconds,
                          binary_sha256={k:hashlib.sha256(v.read_bytes()).hexdigest() for k,v in versions})), flush=True)
    for i, task in enumerate(tasks):
        for label, binary in (versions if i % 2 == 0 else versions[::-1]):
            print(json.dumps(one(binary, label, task, args)), flush=True)
