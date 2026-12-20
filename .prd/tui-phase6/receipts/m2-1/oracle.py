"""Compare Rust with fx v0.0.20's TypeScript oracle without running fx.

Usage from the repo root: python3 -I .prd/tui-phase6/receipts/m2-1/oracle.py <fx-checkout>
Requires an existing local fx checkout, Bun and rustc. No dependency installs.
"""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

PIN = "1da8221cafc4df7893d5afd78ede6b93f1413837"
HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]


def check(checkout, out):
    # Pin the actual imported files even if the working tree is on another tag.
    files = ["fuzzy_match/cases/edge.json", "drivers/lib/tlc.ts", "drivers/lib/context.ts"]
    for name in ["binary", "cases", "lib", "mutations", "oracle", "tlc-cases"]:
        files.append(f"drivers/fuzzy_match/{name}.ts")
    for name in files:
        rel = "tests/tla/" + name
        data = subprocess.check_output(["git", "-C", checkout, "show", f"{PIN}:{rel}"])
        (out / rel).parent.mkdir(parents=True, exist_ok=True)
        (out / rel).write_bytes(data)

    shutil.copyfile(HERE / "queries.ts", out / "queries.ts")
    shutil.copyfile(HERE / "probe.rs", out / "probe.rs")
    shutil.copyfile(ROOT / "src/tui/fuzzy_match.rs", out / "matcher.rs")
    # Loading binary.ts only reads its fixture tables. No target helpers or
    # session APIs run, and the driver's scratch space stays inside this one.
    env = {"PATH": os.environ["PATH"], "HOME": str(out), "FX_TLA_OUT": str(out)}
    data = subprocess.check_output(["bun", "--no-install", "queries.ts"], cwd=out, env=env)
    print("oracle input and expected answers", hashlib.sha256(data).hexdigest(), flush=True)
    subprocess.run(["rustc", "--edition", "2021", "probe.rs", "-o", "probe"], cwd=out, check=True)
    subprocess.run([out / "probe"], cwd=out, input=data, check=True)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    with tempfile.TemporaryDirectory(prefix="m2-1-") as work:
        check(sys.argv[1], Path(work))
