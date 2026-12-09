#!/usr/bin/env python3
"""mftfind vs Everything - aligned full-disk filename search benchmark.

Both tools are NTFS MFT based. This script compares query latency and result
counts on the same drive with identical semantics (basename glob, no content
search). Everything must be running (use start-everything-admin.bat first).

Usage:
    python bench_vs_everything.py            # compare C:
    python bench_vs_everything.py D          # compare D:
"""
import os
import sys
import time
import statistics
import subprocess

ROOT = os.path.dirname(os.path.abspath(__file__))
MF = os.path.join(ROOT, "..", "target", "release", "mftfind.exe")
ES = os.path.join(ROOT, "everything", "es", "es.exe")
DRIVE = sys.argv[1].upper().rstrip(":\\") if len(sys.argv) > 1 else "C"
RUNS = 7  # 1 warmup + 6 timed


def run(cmd):
    t = time.perf_counter()
    p = subprocess.run(cmd, capture_output=True, timeout=120)
    ms = (time.perf_counter() - t) * 1000
    lines = [l for l in p.stdout.decode("utf-8", "replace").splitlines() if l.strip()]
    err = p.stderr.decode("utf-8", "replace").strip()
    return ms, lines, err


def preflight():
    for name, path in [("mftfind", MF), ("es.exe", ES)]:
        if not os.path.isfile(path):
            raise SystemExit(f"MISSING {name}: {path}")
    _, _, err = run([ES, "-version"])
    if "Error 8" in err or not err.strip():
        _, lines, _ = run([ES, "-n", "1", "*.rs"])
        if any("Error 8" in l for l in lines):
            raise SystemExit("Everything is not running. Run start-everything-admin.bat first (as admin).")
    # ensure mftfind index exists
    p = subprocess.run([MF, "find", "-d", DRIVE, "-n", "*.rs", "--limit", "1"],
                       capture_output=True)
    if b"find" in p.stderr.lower() and (b"build" in p.stderr.lower() or b"cache" in p.stderr.lower()):
        raise SystemExit(f"mftfind index for {DRIVE}: missing. Run build -d {DRIVE} as admin first.")


# (label, mftfind args, es query)
CASES = [
    ("basename *.rs", ["-n", "*.rs"], "*.rs"),
    ("basename *.docx", ["-n", "*.docx"], "*.docx"),
    ("substring mftfind", ["-n", "*mftfind*"], "*mftfind*"),
    ("path **/src/**/*.rs", ["-p", "**/src/**/*.rs"], "src\\**.rs"),
]

rows = []
for label, mfargs, esq in CASES:
    mft_ms, es_ms = [], []
    mf_count = es_count = 0
    # mftfind warmup
    run([MF, "find", "-d", DRIVE] + mfargs + ["--limit", "1"])
    for i in range(RUNS):
        m, lines, err = run([MF, "find", "-d", DRIVE] + mfargs)
        if i > 0:
            mft_ms.append(m)
        mf_count = len(lines)
        # es.exe: restrict to drive by prefix; -n large to get all, -s sort off
        e,elines,eerr = run([ES, "-n", "100000", f"{DRIVE}:\\{esq}"])
        if i > 0:
            es_ms.append(e)
        es_count = len(elines)
    rows.append((label, statistics.median(mft_ms), statistics.median(es_ms), mf_count, es_count))

print(f"\nDrive {DRIVE}:  (median of {RUNS-1} runs after warmup)")
print(f"{'case':<24} {'mftfind':>10} {'Everything':>12} {'ratio':>8} {'mf#':>8} {'es#':>8}")
print("-" * 72)
for label, m, e, mc, ec in rows:
    ratio = e / m if m else 0
    print(f"{label:<24} {m:>8.1f}ms {e:>10.1f}ms {ratio:>7.2f}x {mc:>8} {ec:>8}")
print("\nNote: result counts may differ (Everything indexes all NTFS volumes and may")
print("include hidden/system items; mftfind indexes one MFT snapshot per drive).")
