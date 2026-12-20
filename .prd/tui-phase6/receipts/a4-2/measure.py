"""Measure xfx's production CLI on two synthetic, isolated catalogs."""

import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parents[4]
SAMPLE = REPO / "tests/fixtures/preview-14ad04202fe5/sessions/1793710290481-2a1da65de6e48718"


def stamp(path):
    meta = path.stat()
    return {
        "device": meta.st_dev,
        "inode": meta.st_ino,
        "bytes": meta.st_size,
        "modified": divmod(meta.st_mtime_ns, 10**9),
        "changed": divmod(meta.st_ctime_ns, 10**9),
    }


def prepare(home, work, n):
    sessions = home / ".xfx/sessions"
    sessions.mkdir(parents=True)
    template = json.loads((SAMPLE / "session.json").read_text().replace("@WS_A@", str(work)))
    events = (SAMPLE / "events.jsonl").read_text().replace("@WS_A@", str(work))
    index = bytearray()
    for i in range(n):
        name = f"{1793710290481 + i:013d}-{i:016x}"
        folder = sessions / name
        folder.mkdir()
        log = folder / "events.jsonl"
        manifest = folder / "session.json"
        body = events.replace(SAMPLE.name, name).encode()
        log.write_bytes(body)
        row = dict(template, id=name, event_log_bytes=len(body), event_log_sha256=hashlib.sha256(body).hexdigest())
        manifest.write_text(json.dumps(row))
        # Fixture encoding is independent of the writer. tests/sessions.rs
        # checks actual publications and invalidation against real writes.
        fields = ("id", "created_at_ms", "updated_at_ms", "workspace_root", "origin_workspace_root", "history_turns", "title")
        put = {"stamp": {"manifest": stamp(manifest), "log": stamp(log)}, "summary": {key: row[key] for key in fields}}
        payload = json.dumps(put, separators=(",", ":"), ensure_ascii=False).encode()
        index.extend(b'{"sha256":"' + hashlib.sha256(payload).hexdigest().encode() + b'","put":' + payload + b'}\n')
    return index


def measure(binary, root, n):
    home, work = root / "home", root / "work"
    work.mkdir()
    index = prepare(home, work, n)
    path = home / ".xfx/index.jsonl"
    env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8"}
    seen = None
    # Alternate order, so a change in load does not systematically favor
    # the second measurement. Prime both paths once before taking medians.
    times = {"plain": [], "indexed": []}
    for cycle in range(9):
        for label in (("plain", "indexed") if cycle % 2 == 0 else ("indexed", "plain")):
            if label == "indexed":
                path.write_bytes(index)
            elif path.exists():
                path.unlink()
            start = time.perf_counter()
            proc = subprocess.run(
                [binary, "sessions", "--all", "--json", "--limit", "200"],
                cwd=work, env=env, capture_output=True, check=True, timeout=45,
            )
            elapsed = (time.perf_counter() - start) * 1000
            data = json.loads(proc.stdout)
            ids = [s["id"] for s in data["sessions"]]
            assert data["count"] == 200 and data["has_more"] and not data["skipped_invalid"]
            assert data["truncated"] == (n > 5000)
            assert ids == [f"{1793710290481 + j:013d}-{j:016x}" for j in range(n - 1, n - 201, -1)]
            assert seen is None or seen == proc.stdout
            seen = proc.stdout
            assert (path.read_bytes() == index) if label == "indexed" else not path.exists()
            if cycle:
                times[label].append(round(elapsed, 2))
    for label, samples in times.items():
        print(n, label, samples, "median_ms", round(statistics.median(samples), 2))
    assert statistics.median(times["indexed"]) < 500


if __name__ == "__main__":
    os.umask(0o077)
    exe = Path(sys.argv[1]).resolve(strict=True)
    print("binary_sha256", hashlib.sha256(exe.read_bytes()).hexdigest())
    for size in (5000, 5010):
        with tempfile.TemporaryDirectory(prefix="catalog-") as scratch:
            measure(exe, Path(scratch), size)
