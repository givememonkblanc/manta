"""Publish completed Manta evaluations as metadata-only batches in the user's Reef outbox."""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import uuid


def publish(path, suite):
    base = os.getenv("XDG_DATA_HOME") or os.getenv("LOCALAPPDATA") or Path.home() / ".local/share"
    outbox = Path(base) / "rustcode/reef-outbox"
    if not outbox.is_dir():
        return
    try:
        raw = path.read_bytes()
        trace = str(uuid.uuid5(uuid.NAMESPACE_URL, "manta/" + suite + "/" + hashlib.sha256(raw).hexdigest()))
        at = path.stat().st_mtime_ns // 1_000_000
        spans = []

        def score(metric, passed, total, threshold=100):
            if not total:
                raise ValueError("empty evaluation")
            spans.append(dict(phase="kpi", metric=metric, passed=passed, total=total,
                              result="ok" if passed * 100 >= threshold * total else "failed",
                              ms=0, at=at, build=build))

        if suite in ("coding", "faults"):
            header, *rows = map(json.loads, raw.splitlines())
            build = header["binary_sha256"]
            if suite == "coding":
                build = build["candidate"]
                cases = [r for r in rows if r["version"] == "candidate"]
                if len({r["task"] for r in cases}) != 100 or len(cases) != 100:
                    raise ValueError("incomplete coding suite")
                score("coding", sum(r["accepted"] for r in cases), len(cases), 70)
            else:
                cases = [r for r in rows if r["group"] == "recovery"]
                guards = [r for r in rows if r["group"] == "permission"]
                if len(cases) != 100 or len(guards) != 15 or len({r["id"] for r in rows}) != 115:
                    raise ValueError("incomplete fault suite")
                score("recovery", sum(r["accepted"] for r in cases), len(cases), 95)
                score("permission", sum(r["accepted"] for r in guards), len(guards))
                duplicates = sum(any(n > 1 for n in r["observed"]["sink"]["applications"].values()) for r in cases)
                score("duplicate_free", len(cases) - duplicates, len(cases))
        else:
            report = json.loads(raw)
            build = report["binary_sha256"]
            cases = report["cases"]
            score(suite, sum(r["accepted"] for r in cases), len(cases))

        with tempfile.NamedTemporaryFile("w", dir=outbox, delete=False) as tmp:
            json.dump(dict(trace=trace, backend="eval", spans=spans), tmp)
        os.replace(tmp.name, outbox / (trace + ".json"))
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Reef KPI export failed: {error}", file=sys.stderr)


if __name__ == "__main__":
    import argparse
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("suite", choices=["coding", "faults", "verification", "commit"])
    args.add_argument("path", type=Path)
    options = args.parse_args()
    publish(options.path, options.suite)
